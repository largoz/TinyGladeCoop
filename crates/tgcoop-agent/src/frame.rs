//! The main-thread tick: a detour on `bevy_app::App::update(&mut self)`.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::log;

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
/// Run-time address of the game's import slot for Steam callbacks (0 = none).
static STEAM_SLOT: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn set_steam_slot(slot: Option<usize>) {
    STEAM_SLOT.store(slot.unwrap_or(0), Ordering::SeqCst);
}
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
    } else if n.is_multiple_of(LOG_EVERY) {
        log::line(&format!("{n} frames"));
    }
    // Between frames no system runs: a safe moment to bring Steam up once the game has.
    let slot = STEAM_SLOT.load(Ordering::Relaxed);
    let _ = std::panic::catch_unwind(|| crate::net::on_frame((slot != 0).then_some(slot)));
    // SAFETY: the trampoline calls the original App::update, same signature.
    let original: extern "C" fn(*mut u8) = unsafe { std::mem::transmute(TRAMPOLINE.load(Ordering::SeqCst)) };
    original(app);
}
