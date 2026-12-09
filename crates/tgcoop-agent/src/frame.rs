//! The main-thread tick: a detour on `bevy_app::App::update(&mut self)`.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::log;

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// Frames between two progress lines in the log.
const LOG_EVERY: u64 = 3600;

pub(crate) fn set_trampoline(addr: usize) {
    TRAMPOLINE.store(addr, Ordering::SeqCst);
}

pub(crate) fn detour_address() -> usize {
    detour as extern "C" fn(*mut u8) as usize
}

pub fn frames() -> u64 {
    FRAMES.load(Ordering::Relaxed)
}

/// `App::update` takes `&mut App` and returns nothing: one pointer argument (rdi).
extern "C" fn detour(app: *mut u8) {
    let n = FRAMES.fetch_add(1, Ordering::Relaxed);
    if n == 0 {
        log::line("first App::update: the game's main loop is running");
    } else if n % LOG_EVERY == 0 {
        log::line(&format!("{n} frames"));
    }
    // SAFETY: the trampoline calls the original App::update, same signature.
    let original: extern "C" fn(*mut u8) = unsafe { std::mem::transmute(TRAMPOLINE.load(Ordering::SeqCst)) };
    original(app);
}
