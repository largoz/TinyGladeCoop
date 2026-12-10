//! Hook on the game's `history_process` system (main thread, once per frame while it
//! runs). It takes more than six arguments, so a typed detour cannot forward them: an
//! entry stub saves the argument registers, calls [`pre`] with rdi
//! (`&ResMut<History>`), rsi (`&ResMut<PendingHistoryCommands>`), rdx, and rcx
//! (`&MessageReader<HistoryCmd>`), restores them and continues into the original through
//! the trampoline. Stack arguments are untouched.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use tgcoop_core::proto::HistoryAction;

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
    // Undo/redo commands arriving this frame, before the game consumes them. Commands the
    // agent injects go to the pending queue directly, never through these messages.
    // The game also sends these messages itself (timelapse replay writes 0x03000100,
    // load_game writes some), so not every one is the player's: until the player's values
    // are confirmed with real input, they are logged with their full value and NOT sent
    // to the session unless TGCOOP_FORWARD_UI_HISTORY=1.
    // SAFETY: `reader` is this system's MessageReader<HistoryCmd> for this call.
    for (raw, action) in unsafe { unread_actions(reader) } {
        LOCAL_ACTIONS.fetch_add(1, Ordering::Relaxed);
        log::line(&format!("HistoryCmd message {raw:#010x} ({action:?})"));
        if forward_ui_history() {
            net::local_action(action);
        }
    }
    // SAFETY: pointers are this system's own resources, valid for this call.
    let view = unsafe { apply::view(history, pending) };
    control::publish_view(view);
    control::drain_on_main(history, pending, view);
}

fn forward_ui_history() -> bool {
    std::env::var("TGCOOP_FORWARD_UI_HISTORY").is_ok_and(|v| v == "1")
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
