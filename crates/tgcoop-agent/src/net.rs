//! The network between players' agents: direct TCP (LAN, VPN, port forwarding, and the
//! automated tests on one machine). Steam P2P will be a second transport beside it.
//!
//! The ordering logic is `tgcoop_core::session` (pure, unit-tested); this module only
//! moves its messages and carries out its effects:
//! - `Apply` goes to the main-thread queue in `control` (applied inside history_process);
//! - captured local steps and undo/redo come in through [`local_entry`].
//!
//! Configuration: `TGCOOP_NET` = `host:<port>` or `join:<host>:<port>`; `TGCOOP_NAME`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::value::RawValue;
use tgcoop_core::proto::{self, Entry, HistoryAction, Msg, PlayerId};
use tgcoop_core::session::{self, Effect};

use crate::{control, log};

pub const NET_ENV: &str = "TGCOOP_NET";
pub const NAME_ENV: &str = "TGCOOP_NAME";
/// Longest line accepted from a peer (one step with many edits is a few hundred KB).
const MAX_LINE: usize = 16 << 20;

enum Role {
    Host {
        session: Mutex<session::Host>,
        clients: Mutex<HashMap<PlayerId, TcpStream>>,
        next_player: AtomicU32,
    },
    Client {
        session: Mutex<session::Client>,
        host: Mutex<Option<TcpStream>>,
    },
}

struct Net {
    role: Role,
    build: String,
}

static NET: OnceLock<Arc<Net>> = OnceLock::new();
static DIVERGED: AtomicBool = AtomicBool::new(false);

/// `build` is the identity peers must share (the executable's ELF build id).
pub(crate) fn start(build: String) {
    let Some(spec) = std::env::var(NET_ENV).ok() else { return };
    let result = if let Some(port) = spec.strip_prefix("host:") {
        start_host(port, build)
    } else if let Some(addr) = spec.strip_prefix("join:") {
        start_client(addr, build)
    } else {
        Err(format!("{NET_ENV}={spec}: expected host:<port> or join:<addr>"))
    };
    if let Err(e) = result {
        log::line(&format!("network not started: {e}"));
    }
}

pub fn role_name() -> &'static str {
    match NET.get().map(|n| &n.role) {
        Some(Role::Host { .. }) => "host",
        Some(Role::Client { .. }) => "client",
        None => "offline",
    }
}

pub fn diverged() -> bool {
    DIVERGED.load(Ordering::Relaxed)
}

pub fn peers() -> usize {
    match NET.get().map(|n| &n.role) {
        Some(Role::Host { clients, .. }) => clients.lock().unwrap().len(),
        Some(Role::Client { host, .. }) => usize::from(host.lock().unwrap().is_some()),
        None => 0,
    }
}

/// A local entry happened (a captured step, or an undo/redo the local player made).
pub(crate) fn local_entry(entry: Entry) {
    let Some(net) = NET.get() else { return };
    let effects = match &net.role {
        Role::Host { session, .. } => session.lock().unwrap().local(entry),
        Role::Client { session, .. } => session.lock().unwrap().local(entry),
    };
    carry_out(net, effects);
}

pub(crate) fn local_step(json: &[u8]) {
    let Ok(text) = std::str::from_utf8(json) else { return };
    let Ok(raw) = RawValue::from_string(text.to_owned()) else { return };
    local_entry(Entry::Step { step: raw });
}

fn carry_out(net: &Net, effects: Vec<Effect>) {
    for e in effects {
        match e {
            Effect::Apply(Entry::Step { step }) => control::enqueue_remote_step(step.get().as_bytes().to_vec()),
            Effect::Apply(Entry::Action { action }) => control::enqueue_remote_action(action),
            Effect::Rollback { actions, cut_future } => {
                log::line(&format!("rolling back {} local entries that lost a race", actions.len()));
                control::enqueue_rollback(actions, cut_future);
            }
            Effect::Send(to, msg) => send_to(net, to, &msg),
            Effect::Broadcast(msg) => broadcast(net, &msg),
            Effect::Diverged(why) => {
                DIVERGED.store(true, Ordering::Relaxed);
                log::line(&format!("session DIVERGED: {why}; this game no longer follows the host"));
            }
        }
    }
}

fn write_msg(stream: &TcpStream, msg: &Msg) -> std::io::Result<()> {
    let mut s = stream;
    s.write_all(msg.to_line().as_bytes())
}

fn send_to(net: &Net, to: PlayerId, msg: &Msg) {
    match &net.role {
        Role::Host { clients, .. } => {
            if let Some(s) = clients.lock().unwrap().get(&to) {
                let _ = write_msg(s, msg);
            }
        }
        Role::Client { host, .. } => {
            if let Some(s) = host.lock().unwrap().as_ref() {
                let _ = write_msg(s, msg);
            }
        }
    }
}

fn broadcast(net: &Net, msg: &Msg) {
    if let Role::Host { clients, .. } = &net.role {
        let mut dead = Vec::new();
        for (id, s) in clients.lock().unwrap().iter() {
            if write_msg(s, msg).is_err() {
                dead.push(*id);
            }
        }
        for id in dead {
            clients.lock().unwrap().remove(&id);
            log::line(&format!("player {id} dropped (write failed)"));
        }
    }
}

fn read_lines(stream: TcpStream, mut on_msg: impl FnMut(Msg) -> bool) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        match (&mut reader).take(MAX_LINE as u64).read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        match Msg::from_line(&line) {
            Ok(m) => {
                if !on_msg(m) {
                    return;
                }
            }
            Err(e) => log::line(&format!("bad message from peer: {e}")),
        }
    }
}

fn start_host(port: &str, build: String) -> Result<(), String> {
    let listener = TcpListener::bind(format!("0.0.0.0:{port}")).map_err(|e| format!("listen on {port}: {e}"))?;
    let net = Arc::new(Net {
        role: Role::Host {
            session: Mutex::new(session::Host::new()),
            clients: Mutex::new(HashMap::new()),
            next_player: AtomicU32::new(1),
        },
        build,
    });
    NET.set(net.clone()).map_err(|_| "network already started")?;
    log::line(&format!("hosting on port {port}"));
    std::thread::Builder::new()
        .name("tgcoop-host".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let net = net.clone();
                std::thread::spawn(move || host_connection(&net, stream));
            }
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn host_connection(net: &Net, stream: TcpStream) {
    let Role::Host { session, clients, next_player } = &net.role else { return };
    let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    let Ok(reader) = stream.try_clone() else { return };
    let mut player: Option<PlayerId> = None;
    read_lines(reader, |msg| match (player, msg) {
        (None, Msg::Hello { protocol, build, name, .. }) => {
            if let Err(reason) = proto::check_hello(protocol, &build, &net.build) {
                let _ = write_msg(&stream, &Msg::Reject { reason: reason.clone() });
                log::line(&format!("refused {name} from {peer}: {reason}"));
                return false;
            }
            let id = next_player.fetch_add(1, Ordering::SeqCst);
            let next_seq = session.lock().unwrap().next_seq();
            let _ = write_msg(&stream, &Msg::Welcome { player: id, next_seq });
            if let Ok(w) = stream.try_clone() {
                clients.lock().unwrap().insert(id, w);
            }
            player = Some(id);
            log::line(&format!("player {id} ({name}) joined from {peer}"));
            true
        }
        (Some(id), Msg::Propose { local_seq, based_on, entry }) => {
            let effects = session.lock().unwrap().proposed(id, local_seq, based_on, entry);
            carry_out(net, effects);
            true
        }
        (Some(id), Msg::RolledBack { .. }) => {
            session.lock().unwrap().rolled_back(id);
            true
        }
        (Some(_), Msg::Ping) => write_msg(&stream, &Msg::Pong).is_ok(),
        (Some(_), _) => true,
        (None, _) => false,
    });
    if let Some(id) = player {
        clients.lock().unwrap().remove(&id);
        log::line(&format!("player {id} left"));
    }
}

fn start_client(addr: &str, build: String) -> Result<(), String> {
    let net = Arc::new(Net {
        role: Role::Client {
            session: Mutex::new(session::Client::new()),
            host: Mutex::new(None),
        },
        build: build.clone(),
    });
    NET.set(net.clone()).map_err(|_| "network already started")?;
    let addr = addr.to_owned();
    std::thread::Builder::new()
        .name("tgcoop-client".into())
        .spawn(move || client_loop(&net, &addr, &build))
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn client_loop(net: &Net, addr: &str, build: &str) {
    let Role::Client { session, host } = &net.role else { return };
    // The host's game may still be starting: retry for a while.
    let stream = (0..120).find_map(|_| {
        TcpStream::connect(addr).ok().or_else(|| {
            std::thread::sleep(Duration::from_millis(500));
            None
        })
    });
    let Some(stream) = stream else {
        return log::line(&format!("could not reach the host at {addr}"));
    };
    let name = std::env::var(NAME_ENV).unwrap_or_else(|_| "player".into());
    let hello = Msg::Hello {
        protocol: proto::PROTOCOL,
        agent: tgcoop_core::VERSION.into(),
        build: build.into(),
        name,
    };
    if write_msg(&stream, &hello).is_err() {
        return;
    }
    *host.lock().unwrap() = stream.try_clone().ok();
    log::line(&format!("connected to the host at {addr}"));
    read_lines(stream, |msg| {
        if let Msg::Reject { reason } = &msg {
            log::line(&format!("the host refused us: {reason}"));
            return false;
        }
        if let Msg::Welcome { player, next_seq } = &msg {
            log::line(&format!("joined as player {player} (next entry {next_seq})"));
        }
        let effects = session.lock().unwrap().received(msg);
        carry_out(net, effects);
        true
    });
    *host.lock().unwrap() = None;
    log::line("disconnected from the host");
}

/// Maps a local undo/redo to a session entry.
pub(crate) fn local_action(action: HistoryAction) {
    local_entry(Entry::Action { action });
}
