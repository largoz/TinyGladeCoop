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

/// `TransientDecoratorIdGen`: {&mut DecoratorIdGen (a u32 counter) @0, offset u64 @8,
/// commit bool @0x10}. `generate` gives counter + offset and moves the offset (a preview), or
/// gives the counter and moves the counter (a placed decorator).
extern "C" fn pre(generator: *const usize) {
    CALLS.fetch_add(1, Ordering::Relaxed);
    LAST_FRAME.store(frame::frames().max(1), Ordering::Relaxed);
    // Read only for a trace: the layout is known for the Linux build alone.
    if generator.is_null() || !crate::backup::tracing() {
        return;
    }
    // SAFETY: the generator the game passes to `generate`, laid out as above.
    let (counter_at, offset, commit) = unsafe { (*generator, *generator.add(1), *(generator.add(2) as *const u8)) };
    if counter_at == 0 {
        return;
    }
    // SAFETY: the game's DecoratorIdGen resource.
    let counter = unsafe { *(counter_at as *const u32) };
    crate::backup::trace(&format!("id generate: counter {counter} offset {offset} commit {commit}"));
}

pub fn status() -> serde_json::Value {
    serde_json::json!({
        "transient_ids": CALLS.load(Ordering::Relaxed),
        "last_frame": LAST_FRAME.load(Ordering::Relaxed),
        "frame": frame::frames(),
    })
}
