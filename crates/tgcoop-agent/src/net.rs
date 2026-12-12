//! The network between players' agents, over Steam (invites, relayed peer-to-peer
//! messages) or direct TCP (LAN, VPN, and the automated tests on one machine).
//!
//! The ordering logic is `tgcoop_core::session` (pure, unit-tested); this module moves its
//! messages and carries out its effects:
//! - `Apply` goes to the job queue in `control` (run on the game's history thread);
//! - the local player's entries come from `history` ([`local_entries`]), on that thread.
//!
//! Roles: an agent starts idle and joinable. It becomes the **host** when another
//! player's first `Hello` arrives, and a **client** when its player accepts an invite
//! (or `tgcoop join`, or the environment says so).
//!
//! Joining: a client without the host's glade gets a copy of it (built from the host's
//! live chain on the host's history thread, at a known point of the order), installs it
//! as a new glade, and asks `tgcoop` to restart the game into it (`TGCOOP_RELAUNCH`);
//! the restarted game resumes the session from that point (`TGCOOP_RESUME`). While a
//! session runs, nothing is sent or applied unless the session's glade is the one open.
//!
//! Configuration (environment): `TGCOOP_NET` = `host:<port>` | `join:<host>:<port>` (TCP);
//! `TGCOOP_JOIN_STEAM` = the host's Steam id; `TGCOOP_RESUME`, `TGCOOP_RELAUNCH` (set by
//! `tgcoop`); `TGCOOP_NAME`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use tgcoop_core::proto::{self, Entry, HistoryAction, Member, Msg, PlayerId, Resume};
use tgcoop_core::session::{self, Effect};

use crate::apply::{self, HistoryView};
use crate::{control, glade, log, steam};

pub const NET_ENV: &str = "TGCOOP_NET";
pub const NAME_ENV: &str = "TGCOOP_NAME";
pub const JOIN_STEAM_ENV: &str = "TGCOOP_JOIN_STEAM";
pub const RESUME_ENV: &str = "TGCOOP_RESUME";
pub const RELAUNCH_ENV: &str = "TGCOOP_RELAUNCH";
/// Longest line accepted from a TCP peer (a glade part is ~350 KB of base64).
const MAX_LINE: usize = 16 << 20;
/// How long a restarted game may take to show the host's glade before giving up.
const RESUME_DEADLINE: Duration = Duration::from_secs(300);

/// Where a message goes.
#[derive(Clone)]
enum Link {
    Tcp(mpsc::Sender<String>),
    Steam(u64),
}

impl Link {
    fn send(&self, msg: &Msg) {
        match self {
            Link::Tcp(tx) => {
                let _ = tx.send(msg.to_line());
            }
            Link::Steam(peer) => {
                if let Err(e) = steam::send(*peer, msg.to_line().as_bytes()) {
                    log::line(&format!("sending to {peer} failed: {e}"));
                }
            }
        }
    }
}

/// Who a message came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Tcp(u64),
    Steam(u64),
}

/// What a restarted game needs to pick up the session: written by the agent that
/// received the glade, read by `tgcoop`, handed to the restarted game.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumeInfo {
    pub session: String,
    pub next_seq: u64,
    /// The installed glade (folder name).
    pub glade: String,
    pub chain_len: usize,
    pub chain_index: i32,
    pub host_name: String,
    pub steam_host: Option<u64>,
    pub tcp_host: Option<String>,
}

struct Player {
    key: Key,
    link: Link,
    name: String,
}

struct HostState {
    session: session::Host,
    /// The session's glade: chosen when the first player joins.
    glade: Option<String>,
    players: HashMap<PlayerId, Player>,
    next_player: PlayerId,
    /// Players waiting for a copy of the glade.
    waiting: Vec<(Key, Link, String)>,
    /// The members the players were last told about (`Msg::Players`).
    told: Vec<Member>,
    /// When each player (or joiner) was last heard from (the heartbeat).
    heard: HashMap<Key, Instant>,
}

enum Phase {
    /// Said hello; waiting for the glade or the welcome.
    Hello,
    Downloading { files: Vec<(String, Vec<u8>)>, bytes: u64 },
    /// The glade arrived: installed (and the game restarted into it) as soon as the game
    /// shows where its glades live.
    Installing { files: Vec<(String, Vec<u8>)>, info: ResumeInfo, since: Instant },
    /// Restarted into the host's glade: waiting until the game shows the copy's chain.
    Resuming { info: ResumeInfo, since: Instant },
    Live { glade: String },
    Over,
}

struct ClientState {
    session: session::Client,
    host_key: Key,
    host: Link,
    host_name: String,
    phase: Phase,
    /// Who else is in the session, as the host last said.
    members: Vec<Member>,
    /// When the host was last heard from (the heartbeat).
    heard: Instant,
}

enum State {
    Idle,
    Host(HostState),
    Client(ClientState),
}

static NET: Mutex<State> = Mutex::new(State::Idle);
static BINARY_BUILD: OnceLock<String> = OnceLock::new();
static TCP_HOSTING: AtomicBool = AtomicBool::new(false);
static DIVERGED: AtomicBool = AtomicBool::new(false);
static NEXT_TCP: AtomicU64 = AtomicU64::new(1);
/// A Steam host to say hello to once Steam is ready (from the environment).
static PENDING_STEAM_JOIN: Mutex<Option<(u64, Option<ResumeInfo>)>> = Mutex::new(None);
static STEAM_STARTED: AtomicBool = AtomicBool::new(false);

/// `binary_build` is the executable's own build id, used when Steam's is not known.
pub(crate) fn start(binary_build: String) {
    let _ = BINARY_BUILD.set(binary_build);
    std::thread::Builder::new()
        .name("tgcoop-heartbeat".into())
        .spawn(|| {
            loop {
                std::thread::sleep(PING_EVERY);
                heartbeat();
            }
        })
        .ok();
    let resume: Option<ResumeInfo> = std::env::var(RESUME_ENV).ok().and_then(|s| match serde_json::from_str(&s) {
        Ok(r) => Some(r),
        Err(e) => {
            log::line(&format!("{RESUME_ENV} is not valid: {e}"));
            None
        }
    });
    if let Ok(spec) = std::env::var(NET_ENV) {
        let result = if let Some(port) = spec.strip_prefix("host:") {
            start_tcp_host(port)
        } else if let Some(addr) = spec.strip_prefix("join:") {
            start_tcp_client(addr.to_owned(), resume.clone());
            Ok(())
        } else {
            Err(format!("{NET_ENV}={spec}: expected host:<port> or join:<addr>"))
        };
        if let Err(e) = result {
            log::line(&format!("network not started: {e}"));
        }
        return;
    }
    let steam_host = std::env::var(JOIN_STEAM_ENV).ok().and_then(|s| s.parse::<u64>().ok());
    match (steam_host, resume) {
        (Some(h), r) => *PENDING_STEAM_JOIN.lock().unwrap() = Some((h, r)),
        (None, Some(r)) if r.steam_host.is_some() => {
            *PENDING_STEAM_JOIN.lock().unwrap() = Some((r.steam_host.unwrap_or_default(), Some(r)));
        }
        _ => {}
    }
}

/// Every frame, on the game's main loop: brings Steam up once the game has, and installs
/// a received glade once the game shows where its glades live.
pub(crate) fn on_frame(steam_slot: Option<usize>) {
    finish_install();
    watch_session_glade();
    tell_members();
    if STEAM_STARTED.load(Ordering::Relaxed) {
        return;
    }
    if !steam::try_init(steam_slot) {
        return;
    }
    STEAM_STARTED.store(true, Ordering::Relaxed);
    if std::env::var_os(NET_ENV).is_some() {
        return; // TCP session: Steam only says who we are
    }
    std::thread::Builder::new().name("tgcoop-steam".into()).spawn(steam_loop).ok();
    let pending = PENDING_STEAM_JOIN.lock().unwrap().take();
    match pending {
        Some((host, resume)) => connect_steam(host, resume),
        None => {
            steam::set_joinable(true);
            log::line(&format!(
                "joinable through Steam: friends can join from the friends list or be invited (Steam id {})",
                steam::my_id()
            ));
        }
    }
}

fn steam_loop() {
    loop {
        for (peer, bytes) in steam::receive() {
            match std::str::from_utf8(&bytes).map_err(|e| e.to_string()).and_then(|t| Msg::from_line(t).map_err(|e| e.to_string())) {
                Ok(msg) => on_message(Key::Steam(peer), Link::Steam(peer), msg),
                Err(e) => log::line(&format!("bad message from {peer}: {e}")),
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The local player accepted an invite (or asked to join) `host`'s game.
pub fn join_steam(host: u64) {
    if !steam::ready() {
        *PENDING_STEAM_JOIN.lock().unwrap() = Some((host, None));
        return;
    }
    connect_steam(host, None);
}

fn connect_steam(host: u64, resume: Option<ResumeInfo>) {
    if host == steam::my_id() {
        return log::line("that invite is our own game");
    }
    {
        let st = NET.lock().unwrap();
        match &*st {
            State::Host(h) if !h.players.is_empty() || !h.waiting.is_empty() => {
                return log::line("not joining: other players are in this game's session");
            }
            State::Client(c) if matches!(c.phase, Phase::Live { .. }) => {
                return log::line("not joining: already in a session");
            }
            State::Client(c) if matches!(c.phase, Phase::Installing { .. }) => {
                return log::line("not joining now: the host's glade is being installed");
            }
            // Joining that did not finish (the host left meanwhile, or this is the same
            // host's new invite): start over.
            State::Client(c) if !matches!(c.phase, Phase::Over) => {
                log::line(&format!("starting over: the join of {}'s game did not finish", c.host_name));
            }
            _ => {}
        }
    }
    steam::set_joinable(false);
    let name = steam::friend_name(host);
    log::line(&format!("joining {name} ({host}) through Steam"));
    begin_client(Key::Steam(host), Link::Steam(host), name, resume);
}

/// Becomes a client of `host` and says hello.
fn begin_client(key: Key, link: Link, host_name: String, resume: Option<ResumeInfo>) {
    let phase = match &resume {
        Some(info) => Phase::Resuming { info: info.clone(), since: Instant::now() },
        None => Phase::Hello,
    };
    let hello = Msg::Hello {
        protocol: proto::PROTOCOL,
        agent: tgcoop_core::VERSION.into(),
        build: build(),
        name: my_name(),
        resume: resume.map(|r| Resume { session: r.session, next_seq: r.next_seq }),
    };
    let mut st = NET.lock().unwrap();
    *st = State::Client(ClientState { session: session::Client::new(), host_key: key, host: link.clone(), host_name, phase, members: Vec::new(), heard: Instant::now() });
    link.send(&hello);
}

/// The main menu shows the Invite button: Steam is up and this game is not a guest in
/// someone else's session.
/// The Invite button shows whenever Steam is up: a player in another's session invites
/// friends into that session (the invite names the host).
pub fn show_invite_button() -> bool {
    steam::ready()
}

/// For how long, after someone in the session opened an invite, the host also accepts
/// players who are not its own Steam friends (friends of a player).
const INVITE_WINDOW: Duration = Duration::from_secs(10 * 60);
static INVITE_OPENED: Mutex<Option<Instant>> = Mutex::new(None);

pub fn invite_window_open() -> bool {
    INVITE_OPENED.lock().unwrap().is_some_and(|t| t.elapsed() < INVITE_WINDOW)
}

fn open_invite_window(why: &str) {
    *INVITE_OPENED.lock().unwrap() = Some(Instant::now());
    log::line(&format!("{why}: for {} minutes this game also accepts players who are not its Steam friends", INVITE_WINDOW.as_secs() / 60));
}

/// The game whose session an invite from here leads to: the host's when this game plays
/// in another's session over Steam, else this one.
pub fn invite_target() -> u64 {
    match &*NET.lock().unwrap() {
        State::Client(c) if matches!(c.phase, Phase::Live { .. }) => match c.host_key {
            Key::Steam(h) => h,
            Key::Tcp(_) => steam::my_id(),
        },
        _ => steam::my_id(),
    }
}

/// The Invite button was pressed: a player in a session tells its host (who then accepts
/// their friends for a while); a host opens that window itself.
pub fn on_invite_pressed() {
    let st = NET.lock().unwrap();
    match &*st {
        State::Client(c) if matches!(c.phase, Phase::Live { .. }) => {
            c.host.send(&Msg::Inviting);
            log::line(&format!("inviting friends into {}'s session", c.host_name));
        }
        _ => {
            drop(st);
            open_invite_window("this game invites friends");
        }
    }
}

/// Steam says the connection with `peer` is gone (2026-12-10: the host closed its game
/// while this one restarted to follow it, and this game stayed "joining" for good: no
/// Invite button, and the host's next invite refused as "already in a session").
/// The game is quitting: a player says Bye to its host; a host tells its players the
/// session ended (they keep the shared glade).
pub(crate) fn on_game_exit() {
    let st = NET.lock().unwrap();
    match &*st {
        State::Client(c) if matches!(c.phase, Phase::Live { .. } | Phase::Resuming { .. } | Phase::Hello) => {
            c.host.send(&Msg::Bye);
            log::line(&format!("the game is quitting: told {} (Bye)", c.host_name));
        }
        State::Host(h) if !h.players.is_empty() || !h.waiting.is_empty() => {
            let reason = "the host closed the game: the session ended; the shared glade is yours to keep";
            for p in h.players.values() {
                p.link.send(&Msg::Reject { reason: reason.into() });
            }
            for (_, link, _) in &h.waiting {
                link.send(&Msg::Reject { reason: reason.into() });
            }
            log::line("the game is quitting: the players were told the session ended");
        }
        _ => {}
    }
}

pub(crate) fn peer_lost(peer: u64) {
    on_disconnect(Key::Steam(peer));
    if matches!(&*NET.lock().unwrap(), State::Client(c) if matches!(c.phase, Phase::Over)) {
        steam::set_joinable(true);
    }
}

/// Steam accepts a session request from this peer: the host this game is joining.
pub fn accepts_peer(peer: u64) -> bool {
    matches!(&*NET.lock().unwrap(), State::Client(c) if c.host_key == Key::Steam(peer))
}

fn build() -> String {
    match steam::build_id() {
        Some(b) => format!("steam-build-{b}"),
        None => BINARY_BUILD.get().cloned().unwrap_or_default(),
    }
}

fn my_name() -> String {
    std::env::var(NAME_ENV)
        .ok()
        .or_else(|| Some(steam::my_name()).filter(|n| !n.is_empty()))
        .unwrap_or_else(|| "player".into())
}

fn random_id() -> String {
    glade::new_uuid()
}

// ---- messages ---------------------------------------------------------------------------

fn on_message(key: Key, link: Link, msg: Msg) {
    let mut st = NET.lock().unwrap();
    if matches!(*st, State::Idle) {
        let may_host = matches!(key, Key::Steam(_)) || TCP_HOSTING.load(Ordering::Relaxed);
        if !(may_host && matches!(msg, Msg::Hello { .. })) {
            return;
        }
        *st = State::Host(HostState {
            session: session::Host::new(random_id()),
            glade: None,
            players: HashMap::new(),
            next_player: 1,
            waiting: Vec::new(),
            told: Vec::new(),
            heard: HashMap::new(),
        });
        log::line("hosting: a player wants to join this game");
    }
    match &mut *st {
        State::Host(h) => {
            h.heard.insert(key, Instant::now());
            host_message(h, key, link, msg)
        }
        State::Client(c) if c.host_key == key => {
            c.heard = Instant::now();
            client_message(c, msg)
        }
        _ => {}
    }
}

fn host_message(h: &mut HostState, key: Key, link: Link, msg: Msg) {
    let mut player = h.players.iter().find(|(_, p)| p.key == key).map(|(id, _)| *id);
    // A Hello from someone already in the session: their game restarted (a crash, or they
    // closed it) and they join again. The old membership ends; this one starts fresh.
    if let (Some(id), Msg::Hello { name, .. }) = (player, &msg) {
        log::line(&format!("player {id} ({name}) is back: their game restarted; ending the old membership"));
        h.players.remove(&id);
        h.session.leave(id);
        player = None;
    }
    match (player, msg) {
        (None, Msg::Hello { protocol, build: theirs, name, resume, .. }) => {
            if let Err(reason) = proto::check_hello(protocol, &theirs, &build()) {
                log::line(&format!("refused {name}: {reason}"));
                return link.send(&Msg::Reject { reason });
            }
            match resume {
                None => {
                    if !h.waiting.iter().any(|(k, _, _)| *k == key) {
                        log::line(&format!("{name} is joining: copying the glade for them"));
                        h.waiting.push((key, link, name));
                    }
                }
                Some(r) => {
                    if h.glade.is_none() {
                        return link.send(&Msg::Reject { reason: "the host's session has ended: join again".into() });
                    }
                    let id = h.next_player;
                    match h.session.admit(id, &r, &my_name()) {
                        Ok(msgs) => {
                            h.next_player += 1;
                            let backlog = msgs.len() - 1;
                            for m in &msgs {
                                link.send(m);
                            }
                            log::line(&format!("player {id} ({name}) is in the session ({backlog} entries to catch up)"));
                            crate::overlay::notify("joined", &name);
                            h.players.insert(id, Player { key, link, name });
                        }
                        Err(reason) => {
                            log::line(&format!("refused {name}: {reason}"));
                            link.send(&Msg::Reject { reason });
                        }
                    }
                }
            }
        }
        (Some(id), Msg::Propose { local_seq, based_on, entry }) => {
            let fx = h.session.proposed(id, local_seq, based_on, entry);
            carry_out_host(h, fx);
        }
        (Some(id), Msg::RolledBack { .. }) => h.session.rolled_back(id),
        (Some(id), Msg::Inviting) => {
            let name = h.players.get(&id).map(|p| p.name.clone()).unwrap_or_default();
            open_invite_window(&format!("player {id} ({name}) invites friends"));
        }
        (Some(id), Msg::Bye) => {
            if let Some(p) = h.players.remove(&id) {
                log::line(&format!("player {id} ({}) left the session (another glade, or the game closed)", p.name));
                crate::overlay::notify("left", &p.name);
            }
            h.session.leave(id);
        }
        // The heartbeat: players and joiners alike.
        (_, Msg::Ping) => link.send(&Msg::Pong),
        // A player who was to follow into the new glade does not (Follow the host: No).
        (None, Msg::Bye) => {
            let before = h.waiting.len();
            h.waiting.retain(|(k, _, _)| *k != key);
            if h.waiting.len() < before {
                log::line("a player does not follow into the new glade (their choice): left the session");
            }
        }
        _ => {}
    }
}

fn client_message(c: &mut ClientState, msg: Msg) {
    match msg {
        Msg::Moving { host_name }
            if matches!(c.phase, Phase::Live { .. } | Phase::Resuming { .. }) && !crate::settings_tab::settings().follow_host =>
        {
            // The player's choice (Settings > Co-op > Follow the host: No): stay here.
            log::line(&format!("{host_name} opened another glade: not following (Follow the host is off); this glade is kept"));
            control::drop_remote_jobs();
            c.host.send(&Msg::Bye);
            c.phase = Phase::Over;
            steam::set_joinable(true);
        }
        Msg::Moving { host_name } if matches!(c.phase, Phase::Live { .. } | Phase::Resuming { .. }) => {
            log::line(&format!("{host_name} opened another glade: following (this glade is kept)"));
            let dropped = control::drop_remote_jobs();
            if dropped > 0 {
                log::line(&format!("dropped {dropped} queued entries of the old session"));
            }
            c.session = session::Client::new();
            c.members.clear();
            c.phase = Phase::Hello;
        }
        Msg::Pong => {}
        Msg::Players { members } => {
            // Others joining and leaving (not on the first word: those were already there).
            if !c.members.is_empty() {
                let me = c.session.player();
                let live = |m: &&Member| !m.joining && Some(m.player) != me;
                for m in members.iter().filter(live) {
                    if !c.members.iter().filter(live).any(|o| o.player == m.player) {
                        crate::overlay::notify("joined", &m.name);
                    }
                }
                for o in c.members.iter().filter(live) {
                    if !members.iter().filter(live).any(|m| m.player == o.player) {
                        crate::overlay::notify("left", &o.name);
                    }
                }
            }
            c.members = members;
        }
        Msg::Reject { reason } => {
            log::line(&format!("the host refused: {reason}"));
            if matches!(c.phase, Phase::Live { .. } | Phase::Resuming { .. }) {
                crate::overlay::notify("session_over", "");
            }
            c.phase = Phase::Over;
            // Free again: friends can join this game, and a new invite works.
            steam::set_joinable(true);
        }
        Msg::GladePart { path, offset, data } => {
            if matches!(c.phase, Phase::Hello) {
                c.phase = Phase::Downloading { files: Vec::new(), bytes: 0 };
                log::line(&format!("receiving {}'s glade", c.host_name));
            }
            let Phase::Downloading { files, bytes } = &mut c.phase else { return };
            let Ok(chunk) = base64::engine::general_purpose::STANDARD.decode(data) else {
                log::line("a glade part was not base64");
                c.phase = Phase::Over;
                return;
            };
            let at = files.iter().position(|(n, _)| *n == path).unwrap_or_else(|| {
                files.push((path.clone(), Vec::new()));
                files.len() - 1
            });
            if files[at].1.len() as u64 != offset {
                log::line(&format!("glade part of {path} out of order (at {offset}, have {})", files[at].1.len()));
                c.phase = Phase::Over;
                return;
            }
            *bytes += chunk.len() as u64;
            files[at].1.extend_from_slice(&chunk);
        }
        Msg::GladeDone { session, base_seq, bytes: total, chain_len, chain_index, host_name } => {
            let Phase::Downloading { files, bytes } = std::mem::replace(&mut c.phase, Phase::Over) else {
                return log::line("the host finished a glade we were not receiving");
            };
            if bytes != total {
                return log::line(&format!("the glade arrived incomplete ({bytes} of {total} bytes)"));
            }
            let (steam_host, tcp_host) = match c.host_key {
                Key::Steam(id) => (Some(id), None),
                Key::Tcp(_) => (None, std::env::var(NET_ENV).ok().and_then(|s| s.strip_prefix("join:").map(str::to_owned))),
            };
            log::line(&format!("{host_name}'s glade arrived ({bytes} bytes)"));
            let info = ResumeInfo {
                session,
                next_seq: base_seq,
                glade: String::new(),
                chain_len: chain_len as usize,
                chain_index: chain_index as i32,
                host_name,
                steam_host,
                tcp_host,
            };
            c.phase = Phase::Installing { files, info, since: Instant::now() };
        }
        other => {
            if let Msg::Welcome { player, next_seq, host_name, .. } = &other {
                log::line(&format!("welcomed by {host_name} as player {player} (resuming at entry {next_seq})"));
            }
            let fx = c.session.received(other);
            carry_out_client(c, fx);
        }
    }
}

/// How long a received glade waits for the game to open one of its own (which shows
/// where glades live) before the platform's default folder is used.
const INSTALL_WAIT: Duration = Duration::from_secs(60);

/// How long the game's open glade must have been open before the agent has the game open
/// another (a received glade). A fresh game builds its first glade in its first frames; a
/// load asked for then panicked the game, twice of two (2026-12-12, test copies with a new
/// profile: `collision/world.rs:2500` in the stairs system, the game's frame 18).
const SETTLE_FRAMES: u64 = 180;
const SETTLE_TIME: Duration = Duration::from_secs(3);
/// The open glade, the agent's frame count and the time when it was first seen open.
static OPEN_SINCE: Mutex<Option<(String, u64, Instant)>> = Mutex::new(None);

/// The game's open glade once it has been open a while (`SETTLE_FRAMES` and `SETTLE_TIME`).
/// Called every frame, so a glade open long before a join counts from when it opened.
fn settled_open_glade() -> Option<glade::OpenGlade> {
    let open = glade::open_glade();
    let mut since = OPEN_SINCE.lock().unwrap();
    let Some(g) = open else {
        *since = None;
        return None;
    };
    let now = crate::frame::frames();
    match &*since {
        Some((id, at, t)) if *id == g.id => (now.saturating_sub(*at) >= SETTLE_FRAMES && t.elapsed() >= SETTLE_TIME).then_some(g),
        _ => {
            *since = Some((g.id.clone(), now, Instant::now()));
            None
        }
    }
}

/// Installs a received glade and has the game open it, once the game shows where its glades
/// live (an open glade that has settled, or after a wait, Steam's user id).
fn finish_install() {
    let settled = settled_open_glade();
    let mut st = NET.lock().unwrap();
    let State::Client(c) = &mut *st else { return };
    let Phase::Installing { since, .. } = &c.phase else { return };
    let root = match settled {
        Some(g) => g.root,
        None if glade::open_glade().is_none() && since.elapsed() > INSTALL_WAIT && steam::my_id() != 0 => {
            match glade::default_root(steam::my_id()) {
                Some(r) => r,
                None => return,
            }
        }
        None => return,
    };
    let Phase::Installing { files, mut info, .. } = std::mem::replace(&mut c.phase, Phase::Over) else { return };
    let (key, link) = (c.host_key, c.host.clone());
    drop(st);
    let result = if crate::commander::available() {
        install_and_open(&root, &files, &mut info).map(|()| begin_client(key, link, info.host_name.clone(), Some(info)))
    } else {
        install_and_restart(&root, &files, &mut info)
    };
    if let Err(e) = result {
        log::line(&format!("could not join: {e}"));
    }
}

/// Installs the host's glade and has the game open it now, with its own LoadSession
/// command, as its Load menu does: no restart (players took the restart for a crash).
fn install_and_open(root: &std::path::Path, files: &[(String, Vec<u8>)], info: &mut ResumeInfo) -> Result<(), String> {
    info.glade = glade::install(root, files)?;
    crate::commander::request_load(&info.glade)?;
    log::line(&format!("{}'s glade is installed; opening it (no restart)", info.host_name));
    Ok(())
}

fn install_and_restart(root: &std::path::Path, files: &[(String, Vec<u8>)], info: &mut ResumeInfo) -> Result<(), String> {
    info.glade = glade::install(root, files)?;
    let path = std::env::var_os(RELAUNCH_ENV).ok_or("the game was not started by tgcoop, which restarts it into the glade")?;
    std::fs::write(&path, serde_json::to_vec_pretty(&info).map_err(|e| e.to_string())?)
        .map_err(|e| format!("{}: {e}", std::path::Path::new(&path).display()))?;
    log::line(&format!("{}'s glade is installed; restarting the game into it", info.host_name));
    crate::request_quit();
    Ok(())
}

fn carry_out_host(h: &mut HostState, effects: Vec<Effect>) {
    for e in effects {
        match e {
            Effect::Apply(Entry::Step { step }) => control::enqueue_remote_step(step.get().as_bytes().to_vec()),
            Effect::Apply(Entry::Action { action }) => control::enqueue_remote_action(action),
            Effect::Broadcast(m) => {
                for p in h.players.values() {
                    p.link.send(&m);
                }
            }
            Effect::Send(to, m) => {
                if let Some(p) = h.players.get(&to) {
                    p.link.send(&m);
                }
            }
            Effect::Rollback { .. } => {}
            Effect::Diverged(why) => diverge(&why),
        }
    }
}

fn carry_out_client(c: &mut ClientState, effects: Vec<Effect>) {
    for e in effects {
        match e {
            Effect::Apply(Entry::Step { step }) => control::enqueue_remote_step(step.get().as_bytes().to_vec()),
            Effect::Apply(Entry::Action { action }) => control::enqueue_remote_action(action),
            Effect::Rollback { actions, cut_future } => {
                log::line(&format!("rolling back {} local entries that lost a race", actions.len()));
                control::enqueue_rollback(actions, cut_future);
            }
            Effect::Send(_, m) | Effect::Broadcast(m) => c.host.send(&m),
            Effect::Diverged(why) => diverge(&why),
        }
    }
}

/// How long the open glade may differ from the session's before the session ends (the game
/// closes and reopens files around a load).
const AWAY_GRACE: Duration = Duration::from_millis(2500);
static AWAY_SINCE: Mutex<Option<Instant>> = Mutex::new(None);
/// How long a divergence waits for a glade change that would explain it.
const DIVERGE_GRACE: Duration = Duration::from_secs(5);
static DIVERGED_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// A session lives in one glade.
/// - The host opens another glade: the session moves with it. Every player is told
///   (`Moving`), keeps the glade they were in (their game saves it when it restarts), and
///   gets a copy of the new one, as when joining.
/// - A player opens another glade: they leave the session (`Bye`); a new invite brings them
///   back.
/// - The host's history stops matching the session: the session ends, the players are told.
///
/// Queued entries of the old session are dropped: they must never reach another glade
/// (2026-12-10: the host loaded another glade, its steps from there reached the joiner and
/// broke the joiner's copy).
fn watch_session_glade() {
    let open = glade::open_glade().map(|g| g.id);
    let mut st = NET.lock().unwrap();
    let session_glade = match &*st {
        State::Host(h) => h.glade.clone(),
        State::Client(c) => match &c.phase {
            Phase::Live { glade } => Some(glade.clone()),
            _ => None,
        },
        State::Idle => None,
    };
    let Some(session_glade) = session_glade else {
        *AWAY_SINCE.lock().unwrap() = None;
        return;
    };
    let away = open.as_deref() != Some(session_glade.as_str());
    let div = diverged();
    if !away && !div {
        *AWAY_SINCE.lock().unwrap() = None;
        *DIVERGED_AT.lock().unwrap() = None;
        return;
    }
    // Loading another glade empties the history before the game's log says so: a
    // divergence is a glade change if the open glade changes soon after.
    let moved = if away {
        // The new glade has to be open a while (the host copies it at a settled point).
        let mut since = AWAY_SINCE.lock().unwrap();
        let t = *since.get_or_insert_with(Instant::now);
        if t.elapsed() < AWAY_GRACE || open.is_none() {
            return;
        }
        true
    } else {
        let mut at = DIVERGED_AT.lock().unwrap();
        if at.get_or_insert_with(Instant::now).elapsed() < DIVERGE_GRACE {
            return;
        }
        false
    };
    *AWAY_SINCE.lock().unwrap() = None;
    *DIVERGED_AT.lock().unwrap() = None;
    let dropped = control::drop_remote_jobs();
    if dropped > 0 {
        log::line(&format!("dropped {dropped} queued entries of the old session"));
    }
    match &mut *st {
        State::Host(h) if !moved => {
            let reason = "the host's game stopped matching the session: the session ended; join again to play together";
            for p in h.players.values() {
                p.link.send(&Msg::Reject { reason: reason.into() });
            }
            log::line("session ended: this game's history stopped matching it; the players were told");
            *st = State::Idle;
        }
        State::Host(h) if !crate::settings_tab::settings().share_glades => {
            // The host's choice (Settings > Co-op > Share my glades: No): the session stays
            // behind; the players keep the shared glade.
            let reason = "the host opened another glade and does not share it: the session ended; the shared glade is yours to keep";
            for p in h.players.values() {
                p.link.send(&Msg::Reject { reason: reason.into() });
            }
            for (_, link, _) in &h.waiting {
                link.send(&Msg::Reject { reason: reason.into() });
            }
            log::line(&format!(
                "glade {} is open now: the session ended there (Share my glades is off); the players were told",
                open.as_deref().unwrap_or("?")
            ));
            *st = State::Idle;
        }
        State::Host(h) => {
            let players: Vec<(Key, Link, String)> = h.players.drain().map(|(_, p)| (p.key, p.link, p.name)).collect();
            if players.is_empty() && h.waiting.is_empty() {
                *st = State::Idle;
            } else {
                for (_, link, _) in &players {
                    link.send(&Msg::Moving { host_name: my_name() });
                }
                let mut waiting = std::mem::take(&mut h.waiting);
                waiting.extend(players);
                log::line(&format!(
                    "glade {} is open now: the session moves there; {} player(s) follow",
                    open.as_deref().unwrap_or("?"),
                    waiting.len()
                ));
                *h = HostState {
                    session: session::Host::new(random_id()),
                    glade: None,
                    players: HashMap::new(),
                    next_player: 1,
                    waiting,
                    told: Vec::new(),
                    heard: std::mem::take(&mut h.heard),
                };
            }
        }
        State::Client(c) => {
            if !moved {
                log::line(&format!("left {}'s session: this game's history stopped matching it", c.host_name));
            } else {
                log::line(&format!("left {}'s session: another glade was opened (a new invite brings you back)", c.host_name));
            }
            c.host.send(&Msg::Bye);
            c.phase = Phase::Over;
            steam::set_joinable(true);
        }
        State::Idle => {}
    }
    DIVERGED.store(false, Ordering::Relaxed);
}

fn diverge(why: &str) {
    DIVERGED.store(true, Ordering::Relaxed);
    log::line(&format!("session DIVERGED: {why}; this game no longer follows the session"));
}

/// How often a player says it is there (`Ping`; the host answers `Pong`).
const PING_EVERY: Duration = Duration::from_secs(5);
/// Silence after which the other side is taken as gone: a host whose game crashed or whose
/// connection dropped says nothing (live, 2026-12-11: a player's game still showed the session
/// "live" 20 minutes after the host had gone). Long enough for a large glade in Steam's
/// send queue ahead of the answer (a 940 KB glade took 4 s).
const SILENT_AFTER: Duration = Duration::from_secs(30);

/// Every `PING_EVERY`: a player pings its host and leaves a host that has been silent for
/// `SILENT_AFTER`; a host lets go of the players and joiners silent that long.
fn heartbeat() {
    let mut st = NET.lock().unwrap();
    let mut host_lost = false;
    match &mut *st {
        State::Client(c) if !matches!(c.phase, Phase::Over) => {
            if c.heard.elapsed() > SILENT_AFTER {
                log::line(&format!(
                    "{} is not answering (nothing for {} s): left the session; this glade is kept",
                    c.host_name,
                    SILENT_AFTER.as_secs()
                ));
                crate::overlay::notify("host_lost", &c.host_name);
                c.phase = Phase::Over;
                host_lost = true;
            } else {
                c.host.send(&Msg::Ping);
            }
        }
        State::Host(h) => {
            let silent = |heard: &HashMap<Key, Instant>, key: &Key| heard.get(key).is_none_or(|t| t.elapsed() > SILENT_AFTER);
            let gone: Vec<PlayerId> = h.players.iter().filter(|(_, p)| silent(&h.heard, &p.key)).map(|(id, _)| *id).collect();
            for id in gone {
                if let Some(p) = h.players.remove(&id) {
                    log::line(&format!("player {id} ({}) is not answering (nothing for {} s): left", p.name, SILENT_AFTER.as_secs()));
                    crate::overlay::notify("player_lost", &p.name);
                    h.heard.remove(&p.key);
                }
                h.session.leave(id);
            }
            let heard = &h.heard;
            h.waiting.retain(|(key, _, name)| {
                let keep = !silent(heard, key);
                if !keep {
                    log::line(&format!("{name} is not answering while joining: left"));
                }
                keep
            });
        }
        _ => {}
    }
    drop(st);
    if host_lost {
        control::drop_remote_jobs();
        steam::set_joinable(true);
    }
}

fn on_disconnect(key: Key) {
    let mut st = NET.lock().unwrap();
    match &mut *st {
        State::Host(h) => {
            h.waiting.retain(|(k, _, _)| *k != key);
            if let Some(id) = h.players.iter().find(|(_, p)| p.key == key).map(|(id, _)| *id) {
                let name = h.players.remove(&id).map(|p| p.name).unwrap_or_default();
                log::line(&format!("player {id} ({name}) left"));
                crate::overlay::notify("left", &name);
            }
        }
        State::Client(c) if c.host_key == key => {
            if !matches!(c.phase, Phase::Over) {
                log::line("disconnected from the host");
                crate::overlay::notify("host_lost", &c.host_name);
            }
            c.phase = Phase::Over;
        }
        _ => {}
    }
}

// ---- the game's history thread -----------------------------------------------------------

/// The session follows this game's history now: a session runs and its glade is open.
pub fn tracking() -> bool {
    let st = NET.lock().unwrap();
    let open = || glade::open_glade().map(|g| g.id);
    match &*st {
        State::Host(h) => h.glade.is_some() && open() == h.glade,
        State::Client(c) => matches!(&c.phase, Phase::Live { glade } if open().as_ref() == Some(glade)),
        State::Idle => false,
    }
}

/// Session work that must happen on the game's history thread, once per
/// `history_process`: the host copies its glade for joiners; a restarted client checks
/// that the game shows the host's copy. True when a session starts following this
/// game's history from its current state.
pub(crate) fn on_main(history: *mut u8, view: HistoryView) -> bool {
    let mut st = NET.lock().unwrap();
    match &mut *st {
        State::Host(h) if !h.waiting.is_empty() => host_copy_glade(h, history, view),
        State::Client(c) => {
            let Phase::Resuming { info, since } = &c.phase else { return false };
            let open = glade::open_glade().map(|g| g.id);
            let shows_copy = open.as_deref() == Some(info.glade.as_str())
                && view.chain_len == info.chain_len
                && view.chain_index == info.chain_index
                && !view.recording
                && view.pending == 0;
            if shows_copy && c.session.player().is_some() {
                log::line(&format!("in {}'s glade: the session is live", info.host_name));
                c.phase = Phase::Live { glade: info.glade.clone() };
                // Friends who join through this player's profile join the whole session.
                if let Key::Steam(h) = c.host_key {
                    steam::set_connect(Some(h));
                }
                return true;
            }
            if since.elapsed() > RESUME_DEADLINE {
                log::line(&format!(
                    "the game did not show {}'s glade as copied (open {open:?}, chain {}/{}, expected {}/{}): leaving the session",
                    info.host_name, view.chain_len, view.chain_index, info.chain_len, info.chain_index
                ));
                c.phase = Phase::Over;
            }
            false
        }
        _ => false,
    }
}

/// Copies the open glade for the waiting players, at the current point of the order.
fn host_copy_glade(h: &mut HostState, history: *mut u8, view: HistoryView) -> bool {
    if view.recording || view.pending > 0 || !control::queue_is_empty() {
        return false; // only at a settled point: every ordered entry is in the chain
    }
    let Some(open) = glade::open_glade() else { return false };
    if let Some(g) = &h.glade
        && *g != open.id
    {
        for (_, link, name) in h.waiting.drain(..) {
            log::line(&format!("refused {name}: the host has another glade open than the session's"));
            link.send(&Msg::Reject { reason: "the host has another glade open now".into() });
        }
        return false;
    }
    let started = h.glade.is_none();
    let t0 = Instant::now();
    let mut steps = Vec::with_capacity(view.chain_len);
    for i in 0..view.chain_len {
        // SAFETY: the history thread's own History, for this call.
        match unsafe { apply::step_json(history, i) } {
            Ok(s) => steps.push(s),
            Err(e) => {
                log::line(&format!("cannot copy the glade: {e}"));
                for (_, link, _) in h.waiting.drain(..) {
                    link.send(&Msg::Reject { reason: format!("the host could not copy the glade: {e}") });
                }
                return false;
            }
        }
    }
    let history_json = match glade::copy_history_json(&open.folder(), &steps, view.chain_index) {
        Ok(j) => j,
        Err(e) => {
            log::line(&format!("cannot copy the glade: {e}"));
            return false;
        }
    };
    let mut files = vec![("history.json".to_owned(), history_json)];
    for name in glade::EXTRA_FILES {
        if let Ok(b) = std::fs::read(open.folder().join(name)) {
            files.push(((*name).to_owned(), b));
        }
    }
    let base_seq = h.session.next_seq();
    let done = Msg::GladeDone {
        session: h.session.id().to_owned(),
        base_seq,
        bytes: files.iter().map(|(_, b)| b.len() as u64).sum(),
        chain_len: view.chain_len as u64,
        chain_index: i64::from(view.chain_index),
        host_name: my_name(),
    };
    h.glade = Some(open.id.clone());
    let joiners: Vec<(Link, String)> = h.waiting.drain(..).map(|(_, l, n)| (l, n)).collect();
    log::line(&format!(
        "copied glade {} ({} steps, entry {base_seq}) in {} ms for {}",
        open.id,
        view.chain_len,
        t0.elapsed().as_millis(),
        joiners.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(", ")
    ));
    std::thread::spawn(move || {
        for (link, name) in joiners {
            send_glade(&link, &files, &done);
            log::line(&format!("sent the glade to {name}"));
        }
    });
    started
}

fn send_glade(link: &Link, files: &[(String, Vec<u8>)], done: &Msg) {
    for (name, bytes) in files {
        let mut offset = 0usize;
        loop {
            let end = (offset + proto::GLADE_PART_BYTES).min(bytes.len());
            link.send(&Msg::GladePart {
                path: name.clone(),
                offset: offset as u64,
                data: base64::engine::general_purpose::STANDARD.encode(&bytes[offset..end]),
            });
            offset = end;
            if offset >= bytes.len() {
                break;
            }
        }
    }
    link.send(done);
}

/// The local player's entries, in order (from `history`, on the history thread). Sent only
/// while this game shows the session's glade and still follows the session.
pub(crate) fn local_entries(entries: Vec<Entry>) {
    if diverged() {
        return;
    }
    let open = glade::open_glade().map(|g| g.id);
    let mut st = NET.lock().unwrap();
    let in_session_glade = match &*st {
        State::Host(h) => h.glade.is_some() && open == h.glade,
        State::Client(c) => matches!(&c.phase, Phase::Live { glade } if open.as_ref() == Some(glade)),
        State::Idle => false,
    };
    if !in_session_glade {
        return;
    }
    for entry in entries {
        match &mut *st {
            State::Host(h) => {
                let fx = h.session.local(entry);
                carry_out_host(h, fx);
            }
            State::Client(c) if matches!(c.phase, Phase::Live { .. }) => {
                let fx = c.session.local(entry);
                carry_out_client(c, fx);
            }
            _ => {}
        }
    }
}

/// A change of the local chain that is no undo, redo or new step: the session can no
/// longer be trusted to match.
pub(crate) fn local_unclassified(why: String) {
    diverge(&format!("local history change not understood: {why}"));
}

pub(crate) fn local_step(json: &[u8]) {
    let Ok(text) = std::str::from_utf8(json) else { return };
    let Ok(raw) = RawValue::from_string(text.to_owned()) else { return };
    local_entries(vec![Entry::Step { step: raw }]);
}

pub(crate) fn local_action(action: HistoryAction) {
    local_entries(vec![Entry::Action { action }]);
}

// ---- status -----------------------------------------------------------------------------

pub fn diverged() -> bool {
    DIVERGED.load(Ordering::Relaxed)
}

/// Who is in the session, as this game knows it: (name, role), the host first. A player
/// knows the host and itself; the host knows everyone.
/// Who is in the host's session besides the host: the players by number, then those
/// still receiving the glade.
fn members(h: &HostState) -> Vec<Member> {
    let mut out: Vec<Member> =
        h.players.iter().map(|(id, p)| Member { player: *id, name: p.name.clone(), joining: false }).collect();
    out.sort_by_key(|m| m.player);
    out.extend(h.waiting.iter().map(|(_, _, name)| Member { player: 0, name: name.clone(), joining: true }));
    out
}

/// Every frame: a host tells its players who is in the session when that changed.
fn tell_members() {
    let mut st = NET.lock().unwrap();
    let State::Host(h) = &mut *st else { return };
    let now = members(h);
    if now == h.told {
        return;
    }
    let msg = Msg::Players { members: now.clone() };
    for p in h.players.values() {
        p.link.send(&msg);
    }
    h.told = now;
}

/// Who is in the session, for the player list: the host first. Empty outside a session.
pub fn roster() -> Vec<(String, Role)> {
    match &*NET.lock().unwrap() {
        State::Host(h) if !h.players.is_empty() || !h.waiting.is_empty() => {
            let mut out = vec![(my_name(), Role::YouHost)];
            out.extend(members(h).into_iter().map(|m| (m.name, if m.joining { Role::Joining } else { Role::Player })));
            out
        }
        State::Client(c) if !matches!(c.phase, Phase::Over) => {
            let mut out = vec![(c.host_name.clone(), Role::Host)];
            let me = match c.phase {
                Phase::Live { .. } => c.session.player(),
                _ => None,
            };
            let Some(me) = me else {
                out.push((my_name(), Role::YouJoining));
                return out;
            };
            let mut listed = false;
            for m in &c.members {
                if !m.joining && m.player == me {
                    out.push((my_name(), Role::You));
                    listed = true;
                } else {
                    out.push((m.name.clone(), if m.joining { Role::Joining } else { Role::Player }));
                }
            }
            if !listed {
                // Not told yet (or an older host): after the players numbered before me.
                let at = 1 + c.members.iter().filter(|m| !m.joining && m.player < me).count();
                out.insert(at, (my_name(), Role::You));
            }
            out
        }
        _ => Vec::new(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Host,
    YouHost,
    You,
    YouJoining,
    Player,
    Joining,
}

pub fn status() -> serde_json::Value {
    use serde_json::json;
    let tracking = tracking();
    let st = NET.lock().unwrap();
    let steam = json!({
        "ready": steam::ready(),
        "id": steam::ready().then(|| steam::my_id().to_string()),
        "name": steam::ready().then(steam::my_name),
        "build": steam::build_id(),
    });
    let open = glade::open_glade().map(|g| g.id);
    let base = match &*st {
        State::Idle => json!({"role": "offline", "peers": 0}),
        State::Host(h) => json!({
            "role": "host",
            "session": h.session.id(),
            "glade": h.glade,
            "entries": h.session.next_seq(),
            "peers": h.players.len(),
            "players": h.players.iter().map(|(id, p)| json!({"id": id, "name": p.name})).collect::<Vec<_>>(),
            "joining": h.waiting.iter().map(|(_, _, n)| n.clone()).collect::<Vec<_>>(),
        }),
        State::Client(c) => json!({
            "role": "client",
            "host": c.host_name,
            "phase": match &c.phase {
                Phase::Hello => "hello", Phase::Downloading { .. } => "receiving-glade",
                Phase::Installing { .. } => "installing-glade",
                Phase::Resuming { .. } => "resuming", Phase::Live { .. } => "live", Phase::Over => "over",
            },
            "peers": usize::from(matches!(c.phase, Phase::Live { .. })),
            "player": c.session.player(),
            "in_flight": c.session.in_flight(),
        }),
    };
    let mut v = base;
    v["diverged"] = json!(diverged());
    v["tracking"] = json!(tracking);
    v["open_glade"] = json!(open);
    v["steam"] = steam;
    v
}

// ---- TCP --------------------------------------------------------------------------------

fn start_tcp_host(port: &str) -> Result<(), String> {
    let listener = TcpListener::bind(format!("0.0.0.0:{port}")).map_err(|e| format!("listen on {port}: {e}"))?;
    TCP_HOSTING.store(true, Ordering::Relaxed);
    log::line(&format!("hosting on TCP port {port}"));
    std::thread::Builder::new()
        .name("tgcoop-tcp-host".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let key = Key::Tcp(NEXT_TCP.fetch_add(1, Ordering::Relaxed));
                std::thread::spawn(move || tcp_connection(key, stream));
            }
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Reads a TCP peer's lines until it goes; its writes go through a writer thread.
fn tcp_connection(key: Key, stream: TcpStream) {
    let Ok(writer) = stream.try_clone() else { return };
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut w = writer;
        for line in rx {
            if w.write_all(line.as_bytes()).is_err() {
                break;
            }
        }
    });
    let link = Link::Tcp(tx);
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        match (&mut reader).take(MAX_LINE as u64).read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        match Msg::from_line(&line) {
            Ok(m) => on_message(key, link.clone(), m),
            Err(e) => log::line(&format!("bad message from a TCP peer: {e}")),
        }
    }
    on_disconnect(key);
}

fn start_tcp_client(addr: String, resume: Option<ResumeInfo>) {
    std::thread::Builder::new()
        .name("tgcoop-tcp-client".into())
        .spawn(move || {
            // The host's game may still be starting: retry for a while.
            let stream = (0..240).find_map(|_| {
                TcpStream::connect(&addr).ok().or_else(|| {
                    std::thread::sleep(Duration::from_millis(500));
                    None
                })
            });
            let Some(stream) = stream else {
                return log::line(&format!("could not reach the host at {addr}"));
            };
            log::line(&format!("connected to the host at {addr}"));
            let key = Key::Tcp(0);
            let Ok(writer) = stream.try_clone() else { return };
            let (tx, rx) = mpsc::channel::<String>();
            std::thread::spawn(move || {
                let mut w = writer;
                for line in rx {
                    if w.write_all(line.as_bytes()).is_err() {
                        break;
                    }
                }
            });
            // The build identity is Steam's build id once Steam is up (the host's is): wait
            // for it, so both sides name the build the same way.
            let t0 = Instant::now();
            while !steam::ready() && t0.elapsed() < Duration::from_secs(120) {
                std::thread::sleep(Duration::from_millis(200));
            }
            let host_name = resume.as_ref().map(|r| r.host_name.clone()).unwrap_or_else(|| addr.clone());
            begin_client(key, Link::Tcp(tx.clone()), host_name, resume);
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                match (&mut reader).take(MAX_LINE as u64).read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                match Msg::from_line(&line) {
                    Ok(m) => on_message(key, Link::Tcp(tx.clone()), m),
                    Err(e) => log::line(&format!("bad message from the host: {e}")),
                }
            }
            on_disconnect(key);
        })
        .ok();
}
