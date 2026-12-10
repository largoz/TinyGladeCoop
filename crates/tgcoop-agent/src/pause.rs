//! Whether the game is paused (its menu is open): other players' entries wait meanwhile.
//!
//! Applied while the game is paused, a step's building sounds play in a frozen world and
//! glitch (the owner heard it on 2026-12-10 whenever the joiner built while the host had
//! the menu open). The game runs `main_camera::paused_main_camera_update` only while it is
//! paused (a Bevy system with a run condition: its code has no check of its own), and the
//! pause menu's button column (`ui.main_menu_buttons`) every frame the menu shows. The
//! agent notes the frame of either; the game counts as paused for a few frames after.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::{frame, log};

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static LAST_PAUSED_FRAME: AtomicU64 = AtomicU64::new(0);
static WAS_PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Frames after the last paused one that still count as paused.
const TAIL: u64 = 3;

#[cfg(unix)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_paused_camera_entry",
    ".hidden tgcoop_paused_camera_entry",
    "tgcoop_paused_camera_entry:",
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
    ".globl tgcoop_paused_camera_entry",
    "tgcoop_paused_camera_entry:",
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
    fn tgcoop_paused_camera_entry();
}

pub(crate) fn entry_address() -> usize {
    tgcoop_paused_camera_entry as unsafe extern "C" fn() as usize
}

pub(crate) fn set_trampoline(addr: usize) {
    TRAMPOLINE.store(addr, Ordering::SeqCst);
}

extern "C" fn pre() {
    note_paused_frame();
}

/// The game showed something of its pause this frame (also called by the menu's hook).
pub(crate) fn note_paused_frame() {
    LAST_PAUSED_FRAME.store(frame::frames().max(1), Ordering::Relaxed);
}

/// The game is paused now (or was a moment ago).
pub fn paused() -> bool {
    let last = LAST_PAUSED_FRAME.load(Ordering::Relaxed);
    let now = last != 0 && frame::frames().saturating_sub(last) <= TAIL;
    if now != WAS_PAUSED.swap(now, Ordering::Relaxed) {
        log::line(if now {
            "the game is paused: other players' steps wait until it goes on"
        } else {
            "the game goes on: applying the steps that waited"
        });
    }
    now
}
