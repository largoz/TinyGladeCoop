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
//! ```
//!
//! `apply` without `as_local` treats the step as a peer's (applied, not sent on); with
//! `as_local` it stands for the local player's stroke (applied and sent to the session),
//! which lets tests drive the network without input.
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
    reply: Option<mpsc::Sender<Result<Value, String>>>,
}

static QUEUE: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static VIEW: Mutex<Option<HistoryView>> = Mutex::new(None);
static APPLIED: AtomicU64 = AtomicU64::new(0);
static REMOTE_ACTIONS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn publish_view(v: HistoryView) {
    *VIEW.lock().unwrap() = Some(v);
}

/// A peer's step, from the network.
pub(crate) fn enqueue_remote_step(json: Vec<u8>) {
    QUEUE.lock().unwrap().push_back(Job { action: Action::Apply(json), forward: false, reply: None });
}

/// A peer's undo or redo, from the network.
pub(crate) fn enqueue_remote_action(action: HistoryAction) {
    QUEUE.lock().unwrap().push_back(Job { action: Action::History(action), forward: false, reply: None });
}

/// Undo local entries the session will not have (see session::Effect::Rollback). Queued
/// at the front: they must run before any entry that arrived after them.
pub(crate) fn enqueue_rollback(actions: Vec<HistoryAction>, cut_future: bool) {
    let mut q = QUEUE.lock().unwrap();
    let mut jobs: Vec<Job> = actions
        .into_iter()
        .map(|a| Job { action: Action::History(a), forward: false, reply: None })
        .collect();
    if cut_future {
        jobs.push(Job { action: Action::CutFuture, forward: false, reply: None });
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

/// Carries out queued jobs. Called on the main thread from `history_process`.
pub(crate) fn drain_on_main(history: *mut u8, pending: *mut u8, view: HistoryView) {
    let mut queue = QUEUE.lock().unwrap();
    while let Some(job) = queue.front() {
        if view.recording {
            break; // the local player is mid-stroke: the game owns the history now
        }
        let result = match &job.action {
            Action::History(action) => {
                if matches!(action, HistoryAction::Undo | HistoryAction::Redo) && view.pending > 0 {
                    break;
                }
                REMOTE_ACTIONS.fetch_add(u64::from(!job.forward), Ordering::Relaxed);
                // SAFETY: pointers are history_process's own resources for this call.
                unsafe { apply::queue_cmd(pending, cmd_of(*action)) }.map(|_| json!({"queued": format!("{action:?}")}))
            }
            Action::CutFuture => {
                if view.pending > 0 {
                    break; // the rollback's undos must have run first
                }
                // SAFETY: as above.
                unsafe { apply::cut_future(history) };
                Ok(json!({"cut_future": true}))
            }
            Action::Apply(step) => {
                if view.pending > 0 {
                    break; // let the game finish its queued commands first
                }
                // SAFETY: as above.
                let r = unsafe { apply::apply_step(history, pending, step) };
                if r.is_ok() {
                    APPLIED.fetch_add(1, Ordering::Relaxed);
                }
                r.map(|len| json!({"applied": true, "chain_len": len}))
            }
        };
        let job = queue.pop_front().expect("front exists");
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
        // One game-changing job per frame: its command runs in this history_process call.
        break;
    }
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
        Some("undo") => (Action::History(HistoryAction::Undo), true),
        Some("redo") => (Action::History(HistoryAction::Redo), true),
        Some("apply") => match req.get("step") {
            Some(step) => (
                Action::Apply(serde_json::to_vec(step).unwrap_or_default()),
                req.get("as_local").and_then(Value::as_bool).unwrap_or(false),
            ),
            None => return json!({"ok": false, "error": "apply needs \"step\""}),
        },
        other => return json!({"ok": false, "error": format!("unknown cmd {other:?}")}),
    };
    let (tx, rx) = mpsc::channel();
    QUEUE.lock().unwrap().push_back(Job { action, forward, reply: Some(tx) });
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
        "net": { "role": net::role_name(), "peers": net::peers(), "diverged": net::diverged() },
    })
}
