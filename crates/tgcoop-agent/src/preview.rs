//! Whether the local player is previewing a decorator (a window, a lantern... under the
//! cursor, not yet placed). The placement tool gives each preview a transient id from
//! `TransientDecoratorIdGen::generate`; the agent notes the frame of each call.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::frame;

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static LAST_FRAME: AtomicU64 = AtomicU64::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);

#[cfg(unix)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_transient_id_entry",
    ".hidden tgcoop_transient_id_entry",
    "tgcoop_transient_id_entry:",
    "push rdi",
    "push rsi",
    "push rdx",
    "push rcx",
    "push r8",
    "push r9",
    "sub rsp, 8",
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

#[cfg(windows)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_transient_id_entry",
    "tgcoop_transient_id_entry:",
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
    fn tgcoop_transient_id_entry();
}

pub(crate) fn entry_address() -> usize {
    tgcoop_transient_id_entry as unsafe extern "C" fn() as usize
}

pub(crate) fn set_trampoline(addr: usize) {
    TRAMPOLINE.store(addr, Ordering::SeqCst);
}

extern "C" fn pre() {
    CALLS.fetch_add(1, Ordering::Relaxed);
    LAST_FRAME.store(frame::frames().max(1), Ordering::Relaxed);
}

pub fn status() -> serde_json::Value {
    serde_json::json!({
        "transient_ids": CALLS.load(Ordering::Relaxed),
        "last_frame": LAST_FRAME.load(Ordering::Relaxed),
        "frame": frame::frames(),
    })
}
