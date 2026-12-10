//! Recording each step the game autosaves (diagnostics and the capture file): the
//! session no longer takes steps from here. Steps reach the session from `history`,
//! which sees them on the game's history thread the moment they change the chain; the
//! autosave runs later on the save thread, and ordering from there let a step and a
//! glade copy taken in between disagree.
//!
//! `save_game::add_history_edit_to_save_file` runs `serde_json::to_string(&step)` for the
//! autosave. In the game's code (build 25804425) that is: allocate 128 bytes, build a
//! `Vec<u8>` on the stack as `{cap, ptr, len}`, then call
//! `<MultiEdit as Serialize>::serialize(rdi = &step, rsi = &&mut vec)`, which returns 0 on
//! success (`Result<(), serde_json::Error>`, a niche-optimized box). The detour calls the
//! original and, when it succeeded and the caller is `add_history_edit_to_save_file`,
//! copies the JSON out of the Vec. It only reads the game's memory.
//!
//! The same serializer also runs for every step during full saves (`save_game_to_file`);
//! the caller check keeps those out.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::log;

pub const CAPTURE_ENV: &str = "TGCOOP_CAPTURE";

/// The game's `Vec<u8>` as its code lays it out (observed at the call site).
#[repr(C)]
pub struct GameVecU8 {
    pub cap: usize,
    pub ptr: *const u8,
    pub len: usize,
}

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static CALLER_START: AtomicUsize = AtomicUsize::new(0);
static CALLER_END: AtomicUsize = AtomicUsize::new(0);
static SEQ: AtomicU64 = AtomicU64::new(0);
static SINK: OnceLock<Option<Mutex<File>>> = OnceLock::new();

pub(crate) fn set_trampoline(addr: usize) {
    TRAMPOLINE.store(addr, Ordering::SeqCst);
}

/// The original serializer (0 until hooked).
pub(crate) fn trampoline() -> usize {
    TRAMPOLINE.load(Ordering::SeqCst)
}

pub(crate) fn set_caller_range(r: Range<usize>) {
    CALLER_START.store(r.start, Ordering::SeqCst);
    CALLER_END.store(r.end, Ordering::SeqCst);
}

// Entry stub: passes the caller's return address as the third argument and jumps to the
// detour, which therefore sees the serializer's two arguments unchanged. System V: third
// argument rdx (args in rdi, rsi). Windows x64: r8 (args in rcx, rdx).
#[cfg(unix)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_capture_entry",
    ".hidden tgcoop_capture_entry",
    "tgcoop_capture_entry:",
    "mov rdx, qword ptr [rsp]",
    "jmp {detour}",
    detour = sym detour,
);

#[cfg(windows)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_capture_entry",
    "tgcoop_capture_entry:",
    "mov r8, qword ptr [rsp]",
    "jmp {detour}",
    detour = sym detour,
);

unsafe extern "C" {
    fn tgcoop_capture_entry();
}

pub(crate) fn entry_address() -> usize {
    tgcoop_capture_entry as unsafe extern "C" fn() as usize
}

extern "C" fn detour(step: *const u8, ser: *const *const GameVecU8, ret: usize) -> *mut u8 {
    // SAFETY: `ser` points at the serializer, whose only field is `&mut Vec<u8>`.
    let len_before = unsafe { (**ser).len };
    // SAFETY: the trampoline calls the original serializer, same two arguments.
    let original: extern "C" fn(*const u8, *const *const GameVecU8) -> *mut u8 =
        unsafe { std::mem::transmute(TRAMPOLINE.load(Ordering::SeqCst)) };
    let result = original(step, ser);
    let from_autosave = (CALLER_START.load(Ordering::Relaxed)..CALLER_END.load(Ordering::Relaxed)).contains(&ret);
    if result.is_null() && from_autosave {
        // SAFETY: on success the Vec holds len bytes at ptr; we only copy them.
        let bytes = unsafe {
            let v = &**ser;
            std::slice::from_raw_parts(v.ptr.add(len_before), v.len - len_before).to_vec()
        };
        let _ = std::panic::catch_unwind(|| on_step(&bytes));
    }
    result
}

fn sink() -> &'static Option<Mutex<File>> {
    SINK.get_or_init(|| {
        let path = std::env::var_os(CAPTURE_ENV)?;
        OpenOptions::new().create(true).append(true).open(path).ok().map(Mutex::new)
    })
}

/// One captured step: the game's own JSON for it.
fn on_step(json: &[u8]) {
    if crate::apply::take_echo(json) {
        // The game's autosave of a step we applied from the network: persisted, as it
        // must be, but not the local player's and not sent back.
        log::line(&format!("autosave echo of an applied remote step ({} bytes): persisted, not forwarded", json.len()));
        return;
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let valid = serde_json::from_slice::<serde_json::Value>(json).is_ok();
    log::line(&format!("captured step #{seq}: {} bytes of JSON (valid: {valid})", json.len()));
    if let Some(file) = sink()
        && let Ok(mut f) = file.lock()
    {
        let mut line = format!("{{\"seq\":{seq},\"t_ms\":{},\"bytes\":{},\"step\":", log::now_ms(), json.len()).into_bytes();
        if valid {
            line.extend_from_slice(json);
        } else {
            line.extend_from_slice(serde_json::to_string(&String::from_utf8_lossy(json)).unwrap_or_default().as_bytes());
        }
        line.extend_from_slice(b"}\n");
        let _ = f.write_all(&line);
    }
}

pub fn captured() -> u64 {
    SEQ.load(Ordering::Relaxed)
}
