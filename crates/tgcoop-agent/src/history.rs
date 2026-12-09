//! Hook on the game's `history_process` system (main thread, once per frame while it
//! runs). It takes more than six arguments, so a typed detour cannot forward them: an
//! entry stub saves the argument registers, calls [`on_history_process`] with rdi
//! (`&ResMut<History>`) and rsi (`&ResMut<PendingHistoryCommands>`), restores them and
//! continues into the original through the trampoline. Stack arguments are untouched.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::{apply, control, log};

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);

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

extern "C" fn pre(history_param: *const *mut u8, pending_param: *const *mut u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `ResMut<T>` starts with the `&mut T` (observed in history_process).
        let (history, pending) = unsafe { (*history_param, *pending_param) };
        on_history_process(history, pending);
    });
}

fn on_history_process(history: *mut u8, pending: *mut u8) {
    let n = CALLS.fetch_add(1, Ordering::Relaxed);
    if n == 0 {
        log::line("history_process reached: running the apply self-test");
        apply::self_test();
    }
    // SAFETY: pointers are this system's own resources, valid for this call.
    let view = unsafe { apply::view(history, pending) };
    control::publish_view(view);
    control::drain_on_main(history, pending, view);
}
