//! Hook on the game's `history_process` system (main thread, once per frame while it
//! runs). It takes more than six arguments, so a typed detour cannot forward them: an
//! entry stub saves the argument registers, calls [`pre`] with rdi
//! (`&ResMut<History>`), rsi (`&ResMut<PendingHistoryCommands>`), rdx, and rcx
//! (`&MessageReader<HistoryCmd>`), restores them and continues into the original through
//! the trampoline. Stack arguments are untouched.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use serde_json::value::RawValue;
use tgcoop_core::proto::{Entry, HistoryAction};

use crate::{apply, control, log, net};

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);
static LOCAL_ACTIONS: AtomicU64 = AtomicU64::new(0);

/// `MessageReader<HistoryCmd>` and `Messages<HistoryCmd>` as `history_process` reads them
/// (build 25804425): reader = {&mut cursor, &messages}; cursor starts with the last read
/// message count; messages = two sequences {ptr @+8, len @+16, start count @+24} at 0x00
/// and 0x20; an instance is 16 bytes with the HistoryCmd at +8, its action byte at +9.
mod msgs {
    pub const READER_CURSOR: usize = 0x00;
    pub const READER_MESSAGES: usize = 0x08;
    pub const SEQUENCES: [usize; 2] = [0x00, 0x20];
    pub const SEQ_PTR: usize = 0x08;
    pub const SEQ_LEN: usize = 0x10;
    pub const SEQ_START: usize = 0x18;
    pub const INSTANCE_SIZE: usize = 16;
    pub const INSTANCE_CMD: usize = 8;
    pub const ACTION_UNDO: u8 = 0;
    pub const ACTION_REDO: u8 = 1;
}

// System V: arguments in rdi, rsi, rdx, rcx, r8, r9.
#[cfg(unix)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_history_process_entry",
    ".hidden tgcoop_history_process_entry",
    "tgcoop_history_process_entry:",
    "push rdi",
    "push rsi",
    "push rdx",
    "push rcx",
    "push r8",
    "push r9",
    "sub rsp, 8", // keep the stack 16-byte aligned at the call
    "call {pre}",
    "add rsp, 8",
    "pop r9",
    "pop r8",
    "pop rcx",
    "pop rdx",
    "pop rsi",
    "pop rdi",
    "jmp qword ptr [rip + {tramp}]",
    pre = sym pre,
    tramp = sym TRAMPOLINE,
);

// Windows x64: arguments in rcx, rdx, r8, r9 (the MessageReader is the 4th, in r9:
// observed in the Windows build's history_process); the callee gets 32 bytes of shadow
// space. Entry rsp is 8 mod 16; four pushes and 0x28 make it 0 mod 16 at the call.
#[cfg(windows)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_history_process_entry",
    "tgcoop_history_process_entry:",
    "push rcx",
    "push rdx",
    "push r8",
    "push r9",
    "sub rsp, 0x28",
    "call {pre}",
    "add rsp, 0x28",
    "pop r9",
    "pop r8",
    "pop rdx",
    "pop rcx",
    "jmp qword ptr [rip + {tramp}]",
    pre = sym pre,
    tramp = sym TRAMPOLINE,
);

unsafe extern "C" {
    fn tgcoop_history_process_entry();
}

pub(crate) fn entry_address() -> usize {
    tgcoop_history_process_entry as unsafe extern "C" fn() as usize
}

pub(crate) fn set_trampoline(addr: usize) {
    TRAMPOLINE.store(addr, Ordering::SeqCst);
}

pub fn calls() -> u64 {
    CALLS.load(Ordering::Relaxed)
}

pub fn local_actions() -> u64 {
    LOCAL_ACTIONS.load(Ordering::Relaxed)
}

extern "C" fn pre(history_param: *const *mut u8, pending_param: *const *mut u8, _rdx: usize, reader: *const u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `ResMut<T>` starts with the `&mut T` (observed in history_process).
        let (history, pending) = unsafe { (*history_param, *pending_param) };
        on_history_process(history, pending, reader);
    });
}

fn on_history_process(history: *mut u8, pending: *mut u8, reader: *const u8) {
    let n = CALLS.fetch_add(1, Ordering::Relaxed);
    if n == 0 {
        log::line("history_process reached: running the apply self-test");
        apply::self_test();
    }
    // HistoryCmd messages are only logged (their values are useful when reading a
    // session's log); local undo/redo reach the session from the chain itself, below.
    // SAFETY: `reader` is this system's MessageReader<HistoryCmd> for this call.
    let unread = unsafe { unread_actions(reader) };
    for &(raw, action) in &unread {
        LOCAL_ACTIONS.fetch_add(1, Ordering::Relaxed);
        if raw >> 24 != REPLAY_MODE {
            log::line(&format!("HistoryCmd message {raw:#010x} ({action:?})"));
        }
    }
    // SAFETY: pointers are this system's own resources, valid for this call.
    let view = unsafe { apply::view(history, pending) };
    track(history, view);
    if net::on_main(history, view) {
        // A session started on this state (the host's first copy for a joiner, or a
        // client's glade proved equal to the host's): changes count from here.
        let mut t = TRACKER.lock().unwrap();
        // SAFETY: as above.
        t.base = Some(unsafe { state(history, view) });
        t.expect = None;
    }
    control::publish_view(view);
    // The player's own undo or redo of this frame goes first: the game queues it after this
    // hook, so an entry applied now would be undone or mixed with it.
    if !unread.is_empty() {
        return;
    }
    if let Some((before, after)) = control::drain_on_main(history, pending, view) {
        let mut t = TRACKER.lock().unwrap();
        if t.base.is_some() {
            t.expect = Some(Expect { before, after });
        }
    }
}

/// HistoryCmd mode byte of the game's own replays (loading a glade: 0x03010101; the
/// timelapse: 0x03000100).
const REPLAY_MODE: u32 = 3;

/// The part of the History that tells what changed between two calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct State {
    len: usize,
    index: i32,
    /// The step after the current one (the redo future's first), as bytes.
    next: Option<apply::layout::MultiEditBits>,
}

/// The agent's own command this frame: the chain before it and what it must become.
#[derive(Debug, Clone, Copy)]
struct Expect {
    before: (usize, i32),
    after: (usize, i32),
}

struct Tracker {
    /// The state every change so far is accounted for in; `None` while not in a session.
    base: Option<State>,
    expect: Option<Expect>,
}

static TRACKER: std::sync::Mutex<Tracker> = std::sync::Mutex::new(Tracker { base: None, expect: None });

unsafe fn state(history: *mut u8, view: apply::HistoryView) -> State {
    State {
        len: view.chain_len,
        index: view.chain_index,
        // SAFETY: forwarded from the caller.
        next: unsafe { apply::step_bits(history, (view.chain_index + 1) as usize) },
    }
}

/// Finds the local player's changes to the chain since the last call and hands them to
/// the session, on this thread (the game's history thread), in the order they happened.
fn track(history: *mut u8, view: apply::HistoryView) {
    let mut t = TRACKER.lock().unwrap();
    if !net::tracking() {
        t.base = None;
        t.expect = None;
        return;
    }
    if view.recording || view.pending > 0 {
        return; // mid-stroke or commands still queued: look again when settled
    }
    // SAFETY: pointers are this call's own.
    let cur = unsafe { state(history, view) };
    let Some(base) = t.base else {
        t.base = Some(cur);
        return;
    };
    if let Some(e) = t.expect.take() {
        let now = (cur.len, cur.index);
        if now != e.after {
            if now == e.before {
                log::line(&format!("the game did not run the agent's history command (chain stays {now:?})"));
            } else {
                net::local_unclassified(format!(
                    "the chain changed in the same frame as an agent command: {:?} -> expected {:?}, got {now:?}",
                    e.before, e.after
                ));
            }
        }
        t.base = Some(cur);
        return;
    }
    if (cur.len, cur.index, cur.next) == (base.len, base.index, base.next) {
        return;
    }
    // SAFETY: as above.
    match unsafe { classify(history, base, cur) } {
        Ok(entries) => {
            for e in &entries {
                match e {
                    Entry::Step { step } => log::line(&format!("local step ({} bytes)", step.get().len())),
                    Entry::Action { action } => log::line(&format!("local {action:?}")),
                }
            }
            net::local_entries(entries);
        }
        Err(why) => net::local_unclassified(why),
    }
    t.base = Some(cur);
}

/// What the local player did between two states of the chain.
unsafe fn classify(history: *mut u8, b: State, c: State) -> Result<Vec<Entry>, String> {
    if c.len == b.len && c.index < b.index {
        return Ok(vec![Entry::Action { action: HistoryAction::Undo }; (b.index - c.index) as usize]);
    }
    if c.index > b.index {
        let first = (b.index + 1) as usize;
        // SAFETY: forwarded from the caller.
        let first_now = unsafe { apply::step_bits(history, first) };
        if c.len == b.len && b.next.is_some() && first_now == b.next {
            // The future is untouched and the index moved into it.
            return Ok(vec![Entry::Action { action: HistoryAction::Redo }; (c.index - b.index) as usize]);
        }
        if c.len == c.index as usize + 1 {
            // New steps at the top (any redo future dropped first).
            let mut out = Vec::new();
            for i in first..=c.index as usize {
                // SAFETY: as above.
                let json = unsafe { apply::step_json(history, i) }?;
                let step = RawValue::from_string(json).map_err(|e| format!("step {i}: {e}"))?;
                out.push(Entry::Step { step });
            }
            return Ok(out);
        }
    }
    Err(format!(
        "the chain went from {} steps at {} to {} steps at {}",
        b.len, b.index, c.len, c.index
    ))
}

/// Undo/redo commands in the reader's unread messages (raw value, action), oldest first.
unsafe fn unread_actions(reader: *const u8) -> Vec<(u32, HistoryAction)> {
    use msgs::*;
    // SAFETY: layout above; all reads are within the game's live objects.
    unsafe {
        let cursor = *(reader.add(READER_CURSOR) as *const *const u64);
        let messages = *(reader.add(READER_MESSAGES) as *const *const u8);
        let last_read = *cursor;
        let mut found: Vec<(u64, u32)> = Vec::new();
        for seq in SEQUENCES {
            let base = messages.add(seq);
            let ptr = *(base.add(SEQ_PTR) as *const *const u8);
            let len = *(base.add(SEQ_LEN) as *const usize);
            let start = *(base.add(SEQ_START) as *const u64);
            for i in 0..len {
                let id = start + i as u64;
                if id >= last_read {
                    let raw = (ptr.add(i * INSTANCE_SIZE + INSTANCE_CMD) as *const u32).read_unaligned();
                    found.push((id, raw));
                }
            }
        }
        found.sort_by_key(|(id, _)| *id);
        found
            .into_iter()
            .filter_map(|(_, raw)| match (raw >> 8) as u8 {
                ACTION_UNDO => Some((raw, HistoryAction::Undo)),
                ACTION_REDO => Some((raw, HistoryAction::Redo)),
                _ => None,
            })
            .collect()
    }
}
