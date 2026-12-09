//! Local control channel: the CLI (and tests) drive the agent through it.
//!
//! A TCP listener on 127.0.0.1 with an ephemeral port; its port and a random token are
//! written to the file named by `TGCOOP_CONTROL`. One JSON request per connection, one
//! JSON line back:
//!
//! ```text
//! {"token": "...", "cmd": "status"}
//! {"token": "...", "cmd": "undo"} | {"token": "...", "cmd": "redo"}
//! {"token": "...", "cmd": "apply", "step": { ...the game's JSON for one step... }}
//! ```
//!
//! Commands that touch the game are queued and carried out on the main thread inside
//! `history_process`; the reply waits for that (up to a few seconds).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use serde_json::{Value, json};

use crate::apply::{self, HistoryView};
use crate::{capture, frame, history, log};

pub const CONTROL_ENV: &str = "TGCOOP_CONTROL";
/// Largest request accepted (a step with many edits is a few hundred KB).
const MAX_REQUEST: u64 = 16 << 20;
/// How long a request waits for the main thread before answering "queued".
const MAIN_THREAD_WAIT: Duration = Duration::from_secs(5);

enum Action {
    Undo,
    Redo,
    Apply(Vec<u8>),
}

struct Job {
    action: Action,
    reply: mpsc::Sender<Result<Value, String>>,
}

static QUEUE: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static VIEW: Mutex<Option<HistoryView>> = Mutex::new(None);
static APPLIED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn publish_view(v: HistoryView) {
    *VIEW.lock().unwrap() = Some(v);
}

/// Carries out queued jobs. Called on the main thread from `history_process`.
pub(crate) fn drain_on_main(history: *mut u8, pending: *mut u8, view: HistoryView) {
    let mut queue = QUEUE.lock().unwrap();
    while let Some(job) = queue.front() {
        let result = match &job.action {
            // SAFETY: pointers are history_process's own resources for this call.
            Action::Undo => unsafe { apply::queue_cmd(pending, apply::layout::CMD_UNDO) }.map(|_| json!({"queued": "undo"})),
            Action::Redo => unsafe { apply::queue_cmd(pending, apply::layout::CMD_REDO) }.map(|_| json!({"queued": "redo"})),
            Action::Apply(step) => {
                if view.recording || view.pending > 0 {
                    break; // the local player is mid-edit or commands are queued: next frame
                }
                let r = unsafe { apply::apply_step(history, pending, step) };
                if r.is_ok() {
                    APPLIED.fetch_add(1, Ordering::Relaxed);
                }
                r.map(|len| json!({"applied": true, "chain_len": len}))
            }
        };
        if let Err(e) = &result {
            log::line(&format!("control job failed: {e}"));
        }
        let job = queue.pop_front().expect("front exists");
        let _ = job.reply.send(result);
        if matches!(job.action, Action::Apply(_)) {
            break; // one step per frame: its Redo runs in this history_process call
        }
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
    let action = match req.get("cmd").and_then(Value::as_str) {
        Some("status") => return json!({"ok": true, "data": status()}),
        Some("undo") => Action::Undo,
        Some("redo") => Action::Redo,
        Some("apply") => match req.get("step") {
            Some(step) => Action::Apply(serde_json::to_vec(step).unwrap_or_default()),
            None => return json!({"ok": false, "error": "apply needs \"step\""}),
        },
        other => return json!({"ok": false, "error": format!("unknown cmd {other:?}")}),
    };
    let (tx, rx) = mpsc::channel();
    QUEUE.lock().unwrap().push_back(Job { action, reply: tx });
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
        "queued": QUEUE.lock().unwrap().len(),
    })
}
