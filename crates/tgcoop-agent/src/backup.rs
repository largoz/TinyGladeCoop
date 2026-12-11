//! The game's decorator backup: what its decorator tools restore to drop a preview.
//!
//! A decorator tool (place, move, rotate...) shows its preview by changing the real
//! `DecoratorStorage`. Before the first change it asks for a backup of the whole decorator
//! state (`DecoratorBackup`: the storage, three derived tables, the deferred op events, the
//! stairs), and it asks for that backup to be restored every time the preview changes, until
//! the player confirms or leaves. `system_decorator::backup::create_or_restore_decorator_backup`
//! serves the requests, once per frame. The resource's three bytes:
//! `+0x280` drop the backup after this run, `+0x281` a backup is held, `+0x282` the request
//! (0 none, 1 create, 2 restore).
//!
//! The agent reads those bytes at the system's entry: another player's entry waits while a
//! backup is held or asked for (see `replay_mode`). With `TGCOOP_TRACE_DECORATORS` it also
//! traces them, the replay's writes to the storage (`DecoratorStorage::restore_decorators`)
//! and the tool dispatcher, frame by frame.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::{frame, log};

static SYSTEM_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static RESTORE_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
#[cfg(unix)]
static DISPATCH_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
#[cfg(unix)]
static LAST_MODE: std::sync::Mutex<([u8; 16], [u8; 16])> = std::sync::Mutex::new(([0xee; 16], [0xee; 16]));
/// The game's `DecoratorBackup` (0 until its system ran once).
static BACKUP: AtomicUsize = AtomicUsize::new(0);
static LAST_FLAGS: AtomicU32 = AtomicU32::new(u32::MAX);
static SYSTEM_RUNS: AtomicU64 = AtomicU64::new(0);
static STORAGE_RESTORES: AtomicU64 = AtomicU64::new(0);
/// Replay writes to the decorator storage while a tool held its backup (the defect 0.3.7
/// removes: the next restore half undoes the write). Counted when the probe is in.
static RESTORES_WITH_BACKUP: AtomicU64 = AtomicU64::new(0);
static TRACE_LINES: AtomicU64 = AtomicU64::new(0);
const TRACE_MAX: u64 = 4000;

const DROP_AFTER: usize = 0x280;
const HELD: usize = 0x281;
const REQUEST: usize = 0x282;

#[cfg(unix)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_backup_system_entry",
    ".hidden tgcoop_backup_system_entry",
    "tgcoop_backup_system_entry:",
    "push rdi",
    "push rsi",
    "push rdx",
    "push rcx",
    "push r8",
    "push r9",
    "sub rsp, 8",
    // The system's eighth parameter (the second on the stack): &ResMut<DecoratorBackup>.
    "mov rdi, [rsp + 0x48]",
    "call {pre}",
    "add rsp, 8",
    "pop r9",
    "pop r8",
    "pop rcx",
    "pop rdx",
    "pop rsi",
    "pop rdi",
    "jmp qword ptr [rip + {tramp}]",
    ".globl tgcoop_dispatch_entry",
    ".hidden tgcoop_dispatch_entry",
    "tgcoop_dispatch_entry:",
    "push rdi",
    "push rsi",
    "push rdx",
    "push rcx",
    "push r8",
    "push r9",
    "sub rsp, 8",
    "mov rsi, rcx",
    "call {dispatch_pre}",
    "add rsp, 8",
    "pop r9",
    "pop r8",
    "pop rcx",
    "pop rdx",
    "pop rsi",
    "pop rdi",
    "jmp qword ptr [rip + {dispatch_tramp}]",
    ".globl tgcoop_storage_restore_entry",
    ".hidden tgcoop_storage_restore_entry",
    "tgcoop_storage_restore_entry:",
    "push rdi",
    "push rsi",
    "push rdx",
    "push rcx",
    "push r8",
    "push r9",
    "sub rsp, 8",
    "call {restore_pre}",
    "add rsp, 8",
    "pop r9",
    "pop r8",
    "pop rcx",
    "pop rdx",
    "pop rsi",
    "pop rdi",
    "jmp qword ptr [rip + {restore_tramp}]",
    pre = sym pre,
    tramp = sym SYSTEM_TRAMPOLINE,
    restore_pre = sym restore_pre,
    restore_tramp = sym RESTORE_TRAMPOLINE,
    dispatch_pre = sym dispatch_pre,
    dispatch_tramp = sym DISPATCH_TRAMPOLINE,
);

#[cfg(windows)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_backup_system_entry",
    "tgcoop_backup_system_entry:",
    "push rcx",
    "push rdx",
    "push r8",
    "push r9",
    "sub rsp, 0x28",
    // The system's eighth parameter (the fourth on the stack, past the shadow space).
    "mov rcx, [rsp + 0x48 + 0x40]",
    "call {pre}",
    "add rsp, 0x28",
    "pop r9",
    "pop r8",
    "pop rdx",
    "pop rcx",
    "jmp qword ptr [rip + {tramp}]",
    ".globl tgcoop_storage_restore_entry",
    "tgcoop_storage_restore_entry:",
    "push rcx",
    "push rdx",
    "push r8",
    "push r9",
    "sub rsp, 0x28",
    "call {restore_pre}",
    "add rsp, 0x28",
    "pop r9",
    "pop r8",
    "pop rdx",
    "pop rcx",
    "jmp qword ptr [rip + {restore_tramp}]",
    pre = sym pre,
    tramp = sym SYSTEM_TRAMPOLINE,
    restore_pre = sym restore_pre,
    restore_tramp = sym RESTORE_TRAMPOLINE,
);

unsafe extern "C" {
    fn tgcoop_backup_system_entry();
    fn tgcoop_storage_restore_entry();
    #[cfg(unix)]
    fn tgcoop_dispatch_entry();
}

#[cfg(unix)]
pub(crate) fn dispatch_entry_address() -> usize {
    tgcoop_dispatch_entry as unsafe extern "C" fn() as usize
}

#[cfg(unix)]
pub(crate) fn set_dispatch_trampoline(addr: usize) {
    DISPATCH_TRAMPOLINE.store(addr, Ordering::SeqCst);
}

/// Probe: the first parameter of the decorator tool dispatcher (the app mode it tests) and
/// the dispatcher's own state (its fourth parameter), traced when either changes.
#[cfg(unix)]
extern "C" fn dispatch_pre(first: *const *const u8, dispatcher: *const *const u8) {
    if !tracing() || first.is_null() || dispatcher.is_null() {
        return;
    }
    // SAFETY: both are Res/ResMut parameters: their first word points at the value.
    let (mode, state) = unsafe {
        let (m, d) = (*first, *dispatcher);
        if m.is_null() || d.is_null() {
            return;
        }
        let mut a = [0u8; 16];
        let mut b = [0u8; 16];
        std::ptr::copy_nonoverlapping(m, a.as_mut_ptr(), 16);
        std::ptr::copy_nonoverlapping(d, b.as_mut_ptr(), 16);
        (a, b)
    };
    let mut last = LAST_MODE.lock().unwrap();
    if last.0 != mode || last.1 != state {
        *last = (mode, state);
        drop(last);
        trace(&format!("dispatcher: first parameter {mode:02x?} its state {state:02x?}"));
    }
}

pub(crate) fn system_entry_address() -> usize {
    tgcoop_backup_system_entry as unsafe extern "C" fn() as usize
}

pub(crate) fn restore_entry_address() -> usize {
    tgcoop_storage_restore_entry as unsafe extern "C" fn() as usize
}

pub(crate) fn set_system_trampoline(addr: usize) {
    SYSTEM_TRAMPOLINE.store(addr, Ordering::SeqCst);
}

pub(crate) fn set_restore_trampoline(addr: usize) {
    RESTORE_TRAMPOLINE.store(addr, Ordering::SeqCst);
}

/// Tests and diagnosis: `TGCOOP_TRACE_DECORATORS` (a frame-by-frame trace in the log).
pub(crate) fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TGCOOP_TRACE_DECORATORS").is_some())
}

/// One line of the decorator trace (only with TGCOOP_TRACE_DECORATORS, and a bounded count).
pub(crate) fn trace(text: &str) {
    if tracing() && TRACE_LINES.fetch_add(1, Ordering::Relaxed) < TRACE_MAX {
        log::line(&format!("deco f{} {text}", frame::frames()));
    }
}

fn flags(backup: usize) -> (u8, u8, u8) {
    // SAFETY: the game's DecoratorBackup, alive as long as the game's world.
    unsafe {
        (
            *((backup + DROP_AFTER) as *const u8),
            *((backup + HELD) as *const u8),
            *((backup + REQUEST) as *const u8),
        )
    }
}

extern "C" fn pre(res_mut: *const usize) {
    if res_mut.is_null() {
        return;
    }
    SYSTEM_RUNS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: a ResMut starts with the pointer to its value.
    let backup = unsafe { *res_mut };
    if backup == 0 {
        return;
    }
    BACKUP.store(backup, Ordering::Relaxed);
    let (drop_after, held, request) = flags(backup);
    let packed = u32::from(drop_after) | u32::from(held) << 8 | u32::from(request) << 16;
    if LAST_FLAGS.swap(packed, Ordering::Relaxed) != packed || request != 0 {
        trace(&format!("backup system: request {request} held {held} drop_after {drop_after}"));
    }
}

extern "C" fn restore_pre() {
    STORAGE_RESTORES.fetch_add(1, Ordering::Relaxed);
    let b = BACKUP.load(Ordering::Relaxed);
    let (drop_after, held, request) = if b == 0 { (0, 0, 0) } else { flags(b) };
    if held != 0 || request != 0 {
        RESTORES_WITH_BACKUP.fetch_add(1, Ordering::Relaxed);
    }
    trace(&format!("replay writes the decorator storage (backup: request {request} held {held} drop_after {drop_after})"));
}

/// A decorator tool holds a backup now (its preview is in the storage), or asked for one.
pub fn held() -> Option<bool> {
    let b = BACKUP.load(Ordering::Relaxed);
    (b != 0).then(|| {
        let (_, held, request) = flags(b);
        held != 0 || request != 0
    })
}

pub fn status() -> serde_json::Value {
    let b = BACKUP.load(Ordering::Relaxed);
    let (drop_after, held, request) = if b == 0 { (0, 0, 0) } else { flags(b) };
    serde_json::json!({
        "known": b != 0,
        "held": held,
        "request": request,
        "drop_after": drop_after,
        "system_runs": SYSTEM_RUNS.load(Ordering::Relaxed),
        "storage_restores": STORAGE_RESTORES.load(Ordering::Relaxed),
        "storage_restores_with_backup": RESTORES_WITH_BACKUP.load(Ordering::Relaxed),
    })
}
