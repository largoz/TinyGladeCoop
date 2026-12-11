//! Local control channel and the main-thread job queue.
//!
//! Control channel: a TCP listener on 127.0.0.1 with an ephemeral port; its port and a
//! random token are written to the file named by `TGCOOP_CONTROL`. One JSON request per
//! connection, one JSON line back:
//!
//! ```text
//! {"token": "...", "cmd": "status"}
//! {"token": "...", "cmd": "undo"} | {"token": "...", "cmd": "redo"}        (as the local player)
//! {"token": "...", "cmd": "apply", "step": {...}, "as_local": false}
//! {"token": "...", "cmd": "join", "steam_id": "7656..."}                  (join that player's game)
//! {"token": "...", "cmd": "invite"}                                       (Steam overlay invite dialog)
//! {"token": "...", "cmd": "key", "key": "escape"}                         (tests: a key press)
//! {"token": "...", "cmd": "click", "x": 640, "y": 360}                    (tests: a left click)
//! {"token": "...", "cmd": "drag", "x1": 600, "y1": 400, "x2": 700, "y2": 400} (tests: a drag;
//!   "hold_ms": the button stays down that long at the end)
//! ```
//!
//! `apply` without `as_local` treats the step as a peer's (applied, not sent on); with
//! `as_local` it stands for the local player's stroke (applied and sent to the session),
//! which lets tests drive the network without input. `"as_player": true` (with `undo`,
//! `redo` or `apply`) changes the history the way the player would, without telling the
//! history tracker: the tracker must find the change and send it, as for real input.
//!
//! Jobs that touch the game run on the main thread inside `history_process`; the
//! network queues remote entries here too.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use serde_json::{Value, json};
use tgcoop_core::proto::HistoryAction;

use crate::apply::{self, HistoryView};
use crate::{capture, frame, history, log, net};

pub const CONTROL_ENV: &str = "TGCOOP_CONTROL";
/// Largest request accepted (a step with many edits is a few hundred KB).
const MAX_REQUEST: u64 = 16 << 20;
/// How long a request waits for the main thread before answering "queued".
const MAIN_THREAD_WAIT: Duration = Duration::from_secs(5);

enum Action {
    History(HistoryAction),
    Apply(Vec<u8>),
    /// Drop the redo future (after a rollback), with the game's nuke_future_states.
    CutFuture,
}

struct Job {
    action: Action,
    /// The local player's: send it to the session once done.
    forward: bool,
    /// Another player's (from the session): runs only while the session's glade is open.
    remote: bool,
    /// Stands in for the local player (tests): the history tracker is not told about it,
    /// so it must find the change itself, as it finds a real player's.
    as_player: bool,
    reply: Option<mpsc::Sender<Result<Value, String>>>,
}

impl Job {
    /// A peer's step given by a test (no session): taken the way another player's is.
    fn peer_test(&self) -> bool {
        !self.remote && !self.forward && !self.as_player
    }

    fn remote(action: Action) -> Self {
        Job { action, forward: false, remote: true, as_player: false, reply: None }
    }
}

static QUEUE: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static VIEW: Mutex<Option<HistoryView>> = Mutex::new(None);
static APPLIED: AtomicU64 = AtomicU64::new(0);
static REMOTE_ACTIONS: AtomicU64 = AtomicU64::new(0);

/// Another player's entry waits at the front of the queue and could go now but for the
/// game's mode (asked by `mode_manager`'s hook, which then switches to Replay).
pub(crate) fn remote_entry_waiting() -> bool {
    let settled = VIEW.lock().unwrap().is_some_and(|v| !v.recording && v.pending == 0);
    if !settled {
        return false;
    }
    // The network's lock before the queue's, as in drain_on_main.
    let live = net::tracking() && !crate::pause::paused();
    let queue = QUEUE.lock().unwrap();
    match queue.front() {
        Some(j) if j.remote => live,
        Some(j) if j.peer_test() => true,
        _ => false,
    }
}

pub(crate) fn publish_view(v: HistoryView) {
    *VIEW.lock().unwrap() = Some(v);
}

/// No job waits (the host copies its glade for a joiner only then).
pub(crate) fn queue_is_empty() -> bool {
    QUEUE.lock().unwrap().is_empty()
}

/// Drops every queued entry of another player: the session they belonged to ended or moved
/// to another glade, so they must never reach the glade open now.
pub(crate) fn drop_remote_jobs() -> usize {
    let mut q = QUEUE.lock().unwrap();
    let before = q.len();
    q.retain(|j| !j.remote);
    before - q.len()
}

/// A peer's step, from the network.
pub(crate) fn enqueue_remote_step(json: Vec<u8>) {
    crate::decorators::note_remote_step(&json);
    QUEUE.lock().unwrap().push_back(Job::remote(Action::Apply(json)));
}

/// A peer's undo or redo, from the network.
pub(crate) fn enqueue_remote_action(action: HistoryAction) {
    QUEUE.lock().unwrap().push_back(Job::remote(Action::History(action)));
}

/// Undo local entries the session will not have (see session::Effect::Rollback). Queued
/// at the front: they must run before any entry that arrived after them.
pub(crate) fn enqueue_rollback(actions: Vec<HistoryAction>, cut_future: bool) {
    let mut q = QUEUE.lock().unwrap();
    let mut jobs: Vec<Job> = actions.into_iter().map(|a| Job::remote(Action::History(a))).collect();
    if cut_future {
        jobs.push(Job::remote(Action::CutFuture));
    }
    for job in jobs.into_iter().rev() {
        q.push_front(job);
    }
}

fn cmd_of(action: HistoryAction) -> u32 {
    match action {
        HistoryAction::Undo => apply::layout::CMD_UNDO,
        HistoryAction::Redo => apply::layout::CMD_REDO,
    }
}

/// Carries out the next queued job, if the game is ready for it. Called on the game's
/// history thread from `history_process`. Returns the chain's (length, index) before
/// the job and what the job will make it, when it changed the history.
pub(crate) fn drain_on_main(history: *mut u8, pending: *mut u8, view: HistoryView) -> Option<((usize, i32), (usize, i32))> {
    if view.recording || view.pending > 0 {
        return None; // mid-stroke, or the game's own commands first
    }
    // Asked before taking the queue: the network takes its lock first, then the queue's.
    // Other players' entries wait while the game is paused (their sounds would glitch).
    let live = net::tracking() && !crate::pause::paused();
    let job = {
        let mut queue = QUEUE.lock().unwrap();
        let ready = match queue.front() {
            None => false,
            // Another player's entry: replayed in the game's replay mode, as an undo is (see
            // replay_mode).
            Some(j) if j.remote => live && crate::replay_mode::ready_for_remote(),
            // A peer's step given by a test (no session): the same way.
            Some(j) if j.peer_test() => crate::replay_mode::ready_for_remote(),
            Some(_) => true,
        };
        if !ready {
            return None;
        }
        queue.pop_front()?
    };
    let (len, index) = (view.chain_len, view.chain_index);
    let mut after = None;
    let result = match &job.action {
        Action::History(action) => {
            REMOTE_ACTIONS.fetch_add(u64::from(job.remote), Ordering::Relaxed);
            after = Some(match action {
                HistoryAction::Undo => (len, index - 1),
                HistoryAction::Redo => (len, index + 1),
            });
            // SAFETY: pointers are history_process's own resources for this call.
            unsafe { apply::queue_cmd(pending, cmd_of(*action)) }.map(|_| json!({"queued": format!("{action:?}")}))
        }
        Action::CutFuture => {
            after = Some(((index + 1) as usize, index));
            // SAFETY: as above.
            unsafe { apply::cut_future(history) };
            Ok(json!({"cut_future": true}))
        }
        Action::Apply(step) => {
            // SAFETY: as above.
            let r = unsafe { apply::apply_step(history, pending, step) };
            if r.is_ok() {
                APPLIED.fetch_add(1, Ordering::Relaxed);
                // Future dropped, the step appended, then redone.
                after = Some(((index + 2) as usize, index + 1));
            }
            r.map(|len| json!({"applied": true, "chain_len": len}))
        }
    };
    match &result {
        Ok(_) if job.forward => match &job.action {
            Action::History(a) => net::local_action(*a),
            Action::Apply(step) => net::local_step(step),
            Action::CutFuture => {}
        },
        Ok(_) => {}
        Err(e) => log::line(&format!("job failed: {e}")),
    }
    if let Some(reply) = job.reply {
        let _ = reply.send(result);
    }
    if job.as_player {
        return None;
    }
    after.map(|a| ((len, index), a))
}

pub(crate) fn start() {
    let Some(path) = std::env::var_os(CONTROL_ENV) else { return };
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) => return log::line(&format!("control channel not started: {e}")),
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let token = random_token();
    let info = json!({ "port": port, "token": token, "pid": std::process::id() });
    if let Err(e) = std::fs::write(&path, info.to_string()) {
        return log::line(&format!("control channel not started: cannot write {}: {e}", path.to_string_lossy()));
    }
    log::line(&format!("control channel on 127.0.0.1:{port}"));
    std::thread::Builder::new()
        .name("tgcoop-control".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = handle(stream, &token);
            }
        })
        .ok();
}

fn random_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut a = std::collections::hash_map::RandomState::new().build_hasher();
    a.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let b = std::collections::hash_map::RandomState::new().build_hasher();
    format!("{:016x}{:016x}", a.finish(), b.finish())
}

fn handle(stream: TcpStream, token: &str) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut line = String::new();
    BufReader::new((&stream).take(MAX_REQUEST)).read_line(&mut line)?;
    let reply = match serde_json::from_str::<Value>(&line) {
        Ok(req) if req.get("token").and_then(Value::as_str) == Some(token) => dispatch(&req),
        Ok(_) => json!({"ok": false, "error": "bad token"}),
        Err(e) => json!({"ok": false, "error": format!("not JSON: {e}")}),
    };
    let mut out = &stream;
    out.write_all(reply.to_string().as_bytes())?;
    out.write_all(b"\n")
}

fn dispatch(req: &Value) -> Value {
    let (action, forward) = match req.get("cmd").and_then(Value::as_str) {
        Some("status") => return json!({"ok": true, "data": status()}),
        Some("join") => {
            return match req.get("steam_id").and_then(|v| v.as_str().and_then(|s| s.parse().ok()).or(v.as_u64())) {
                Some(id) => {
                    net::join_steam(id);
                    json!({"ok": true, "data": {"joining": id.to_string()}})
                }
                None => json!({"ok": false, "error": "join needs \"steam_id\""}),
            };
        }
        Some("key") => {
            let name = req.get("key").and_then(Value::as_str).unwrap_or_default();
            return match crate::input::key_tap(name) {
                Ok(()) => json!({"ok": true, "data": {"pressed": name}}),
                Err(e) => json!({"ok": false, "error": e}),
            };
        }
        Some("click") => {
            let at = |k: &str| req.get(k).and_then(Value::as_i64).map(|v| v as i32);
            return match (at("x"), at("y")) {
                (Some(x), Some(y)) => match crate::input::click(x, y, req.get("right").and_then(Value::as_bool).unwrap_or(false)) {
                    Ok(()) => json!({"ok": true, "data": {"clicked": [x, y]}}),
                    Err(e) => json!({"ok": false, "error": e}),
                },
                _ => json!({"ok": false, "error": "click needs \"x\" and \"y\""}),
            };
        }
        Some("drag") => {
            let at = |k: &str| req.get(k).and_then(Value::as_i64).map(|v| v as i32);
            return match (at("x1"), at("y1"), at("x2"), at("y2")) {
                (Some(x1), Some(y1), Some(x2), Some(y2)) => match crate::input::drag(
                    (x1, y1),
                    (x2, y2),
                    Duration::from_millis(req.get("hold_ms").and_then(Value::as_u64).unwrap_or(0).min(60_000)),
                ) {
                    Ok(()) => json!({"ok": true, "data": {"dragged": [[x1, y1], [x2, y2]]}}),
                    Err(e) => json!({"ok": false, "error": e}),
                },
                _ => json!({"ok": false, "error": "drag needs \"x1\", \"y1\", \"x2\" and \"y2\""}),
            };
        }
        Some("hover") => {
            let at = |k: &str| req.get(k).and_then(Value::as_i64).map(|v| v as i32);
            return match (at("x"), at("y")) {
                (Some(x), Some(y)) => match crate::input::hover(x, y) {
                    Ok(()) => json!({"ok": true, "data": {"hovered": [x, y]}}),
                    Err(e) => json!({"ok": false, "error": e}),
                },
                _ => json!({"ok": false, "error": "hover needs \"x\" and \"y\""}),
            };
        }
        Some("load") => {
            let glade = req.get("glade").and_then(Value::as_str).unwrap_or_default().to_owned();
            return match crate::commander::request_load(&glade) {
                Ok(()) => json!({"ok": true, "data": {"load": glade}}),
                Err(e) => json!({"ok": false, "error": e}),
            };
        }
        Some("invite") => {
            return match crate::steam::open_invite_dialog() {
                Ok(()) => json!({"ok": true, "data": {"invite_dialog": "opened in the game (Steam overlay)"}}),
                Err(e) => json!({"ok": false, "error": e}),
            };
        }
        Some("undo") => (Action::History(HistoryAction::Undo), true),
        Some("redo") => (Action::History(HistoryAction::Redo), true),
        Some("apply") => match req.get("step") {
            Some(step) => {
                let json = serde_json::to_vec(step).unwrap_or_default();
                let as_local = req.get("as_local").and_then(Value::as_bool).unwrap_or(false);
                if !as_local {
                    // A peer's step: noted on arrival, as the network does.
                    crate::decorators::note_remote_step(&json);
                }
                (Action::Apply(json), as_local)
            }
            None => return json!({"ok": false, "error": "apply needs \"step\""}),
        },
        other => return json!({"ok": false, "error": format!("unknown cmd {other:?}")}),
    };
    let as_player = req.get("as_player").and_then(Value::as_bool).unwrap_or(false);
    let forward = forward && !as_player;
    let (tx, rx) = mpsc::channel();
    QUEUE.lock().unwrap().push_back(Job { action, forward, remote: false, as_player, reply: Some(tx) });
    match rx.recv_timeout(MAIN_THREAD_WAIT) {
        Ok(Ok(data)) => json!({"ok": true, "data": data}),
        Ok(Err(e)) => json!({"ok": false, "error": e}),
        Err(_) => json!({"ok": true, "data": {"queued": true, "note": "the game's history system has not run yet"}}),
    }
}

fn status() -> Value {
    let view = *VIEW.lock().unwrap();
    json!({
        "agent": tgcoop_core::VERSION,
        "frames": frame::frames(),
        "history_process_calls": history::calls(),
        "self_test": match apply::self_test_state() { 1 => "passed", 2 => "failed", _ => "not-run" },
        "history": view.map(|v| json!({
            "chain_len": v.chain_len, "chain_index": v.chain_index,
            "recording": v.recording, "pending_commands": v.pending,
        })),
        "captured": capture::captured(),
        "applied": APPLIED.load(Ordering::Relaxed),
        "remote_actions": REMOTE_ACTIONS.load(Ordering::Relaxed),
        "local_actions": history::local_actions(),
        "queued": QUEUE.lock().unwrap().len(),
        "net": net::status(),
        "video_driver": crate::input::video_driver(),
        "walls": crate::walls::status(),
        "decorators": crate::decorators::status(),
        "commander": crate::commander::dump(),
        "preview": crate::preview::status(),
        "replay_mode": crate::replay_mode::status(),
        "settings_tab": crate::settings_tab::status(),
        "player_list": crate::overlay::status(),
        "steam_send": crate::steam::send_status(),
        "backup": crate::backup::status(),
        "invite_button": crate::ui::status(),
    })
}
