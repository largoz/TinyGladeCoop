//! The mod's Co-op tab in the game's Settings, drawn with the game's own widgets.
//!
//! The Settings screen (`do_gui_escape_menu_settings`) fills its template's slots with
//! closures, every frame it shows. One draws the row of tabs (AUDIO, VIDEO... each a
//! `menu_button` with `max_width(280)`, `align(2)`, `on_click(4)` and `force_highlight` for
//! the current one; a click calls `NextEscMenuState::set`); another draws the chosen tab's
//! rows (`ui_settings_game`, `ui_settings_audio`...), each a `tweaker` that shows
//! "label < value >". The agent:
//! - after the tab row, adds its own tab the same way; a click on it makes it the current
//!   tab (the game's own state stays as it was);
//! - while its tab is current, no game tab is highlighted (`force_highlight` is given false)
//!   and the rows are the mod's (`tweaker::<bool>`, the game's Yes/No row, on the mod's own
//!   settings) instead of the game tab's;
//! - any change of the game's menu state (`NextEscMenuState::set`: another tab, Back,
//!   closing the menu) makes the game's tab current again.
//!
//! Every function is called with the arguments the game's own calls pass (see each type).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use tgcoop_core::i18n;
use tgcoop_core::settings::CoopSettings;

use crate::{frame, log};

/// The game's width for its tabs (`max_width`, the same constant on Linux and Windows).
const TAB_MAX_WIDTH: f32 = 280.0;
const TAB_ALIGN: u32 = 2;
const TAB_CLICK_SOUND: u32 = 4;

type View = [u64; 4]; // MenuButtonView: 24 bytes, no destructor (see ui.rs)

#[derive(Debug, Clone, Copy)]
pub(crate) struct Fns {
    pub menu_button: usize,
    pub max_width: usize,
    pub align: usize,
    pub on_click: usize,
    pub node: usize,
    pub used: usize,
    pub hint_text: usize,
    pub tweaker_width: usize,
    pub tweaker_bool: usize,
}

static FNS: OnceLock<Fns> = OnceLock::new();
static TABS_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static CONTENT_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static HIGHLIGHT_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static ESC_SET_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
/// The mod's tab is the current one.
static OURS: AtomicBool = AtomicBool::new(false);
/// Frame the tab row was last drawn (the Settings screen shows).
static TABS_FRAME: AtomicU64 = AtomicU64::new(0);
static SHOWN: AtomicU64 = AtomicU64::new(0);
static SETTINGS: Mutex<Option<CoopSettings>> = Mutex::new(None);

/// Where the settings are kept: next to the agent's log (each test copy has its own).
fn settings_dir() -> Option<PathBuf> {
    std::env::var_os(log::LOG_ENV).map(PathBuf::from).and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

/// The mod's settings (loaded on first use).
pub fn settings() -> CoopSettings {
    let mut s = SETTINGS.lock().unwrap();
    *s.get_or_insert_with(|| settings_dir().map(|d| CoopSettings::load(&d)).unwrap_or_default())
}

fn store(new: CoopSettings) {
    *SETTINGS.lock().unwrap() = Some(new);
    if let Some(dir) = settings_dir()
        && let Err(e) = new.save(&dir)
    {
        log::line(&format!("co-op settings not saved: {e}"));
    }
    log::line(&format!("co-op settings: follow the host {}, share my glades {}", new.follow_host, new.share_glades));
}

pub(crate) fn set_fns(f: Fns) {
    let _ = FNS.set(f);
}

pub(crate) fn set_trampolines(tabs: usize, content: usize, highlight: usize, esc_set: usize) {
    TABS_TRAMPOLINE.store(tabs, Ordering::SeqCst);
    CONTENT_TRAMPOLINE.store(content, Ordering::SeqCst);
    HIGHLIGHT_TRAMPOLINE.store(highlight, Ordering::SeqCst);
    ESC_SET_TRAMPOLINE.store(esc_set, Ordering::SeqCst);
}

pub(crate) fn tabs_detour_address() -> usize {
    tabs_detour as extern "C" fn(*mut u8, *mut u8) as usize
}

pub(crate) fn content_detour_address() -> usize {
    content_detour as extern "C" fn(*mut u8, *mut u8) as usize
}

pub(crate) fn highlight_detour_address() -> usize {
    highlight_detour as extern "C" fn(*mut View, *mut View, bool) -> *mut View as usize
}

pub fn status() -> serde_json::Value {
    let s = settings();
    serde_json::json!({
        "installed": TABS_TRAMPOLINE.load(Ordering::Relaxed) != 0,
        "ours_current": OURS.load(Ordering::Relaxed),
        "frames_shown": SHOWN.load(Ordering::Relaxed),
        "follow_host": s.follow_host,
        "share_glades": s.share_glades,
    })
}

/// The tab row closure: `(env, &mut NodeContext)`.
extern "C" fn tabs_detour(env: *mut u8, ctx: *mut u8) {
    // SAFETY: the trampoline runs the original closure, same signature.
    let original: extern "C" fn(*mut u8, *mut u8) = unsafe { std::mem::transmute(TABS_TRAMPOLINE.load(Ordering::SeqCst)) };
    let now = frame::frames();
    // The Settings screen was closed in between: it opens on the game's tab.
    if now.saturating_sub(TABS_FRAME.swap(now, Ordering::Relaxed)) > 5 {
        OURS.store(false, Ordering::Relaxed);
    }
    original(env, ctx);
    let Some(f) = FNS.get() else { return };
    let text = i18n::coop_tab_label(&crate::ui::locale()).to_uppercase();
    // SAFETY: `ctx` is the row the game just added its tabs to; the calls are the game's own
    // for a tab (module doc), in its order.
    let clicked = unsafe {
        let menu_button: extern "C" fn(*mut View, *mut u8, *const u8, usize) = std::mem::transmute(f.menu_button);
        let max_width: extern "C" fn(*mut View, *mut View, f32) = std::mem::transmute(f.max_width);
        let align: extern "C" fn(*mut View, *mut View, u32) = std::mem::transmute(f.align);
        let on_click: extern "C" fn(*mut View, *mut View, u32) = std::mem::transmute(f.on_click);
        let highlight: extern "C" fn(*mut View, *mut View, bool) -> *mut View =
            std::mem::transmute(HIGHLIGHT_TRAMPOLINE.load(Ordering::SeqCst));
        let node: extern "C" fn(*const View) -> *const u8 = std::mem::transmute(f.node);
        let used: extern "C" fn(*const u8) -> bool = std::mem::transmute(f.used);
        let (mut a, mut b): (View, View) = ([0; 4], [0; 4]);
        menu_button(&mut a, ctx, text.as_ptr(), text.len());
        max_width(&mut b, &mut a, TAB_MAX_WIDTH);
        align(&mut a, &mut b, TAB_ALIGN);
        on_click(&mut b, &mut a, TAB_CLICK_SOUND);
        highlight(&mut a, &mut b, OURS.load(Ordering::Relaxed));
        used(node(&a))
    };
    if clicked {
        OURS.store(true, Ordering::Relaxed);
    }
    if SHOWN.fetch_add(1, Ordering::Relaxed) == 0 {
        log::line(&format!("the {text} tab is in the game's Settings"));
    }
}

/// The game's tabs: none highlighted while the mod's tab is current.
extern "C" fn highlight_detour(out: *mut View, view: *mut View, on: bool) -> *mut View {
    // SAFETY: the trampoline runs the original, same signature.
    let original: extern "C" fn(*mut View, *mut View, bool) -> *mut View =
        unsafe { std::mem::transmute(HIGHLIGHT_TRAMPOLINE.load(Ordering::SeqCst)) };
    original(out, view, on && !OURS.load(Ordering::Relaxed))
}

/// The game's menu state changes (another tab, Back, closing): its tab is current again.
pub(crate) extern "C" fn on_esc_state_set() {
    OURS.store(false, Ordering::Relaxed);
}

/// The chosen tab's rows: `(env, &mut NodeContext)`; env[2] is the hint tracker.
extern "C" fn content_detour(env: *mut u8, node: *mut u8) {
    if !OURS.load(Ordering::Relaxed) || env.is_null() {
        // SAFETY: the trampoline runs the original closure, same signature.
        let original: extern "C" fn(*mut u8, *mut u8) = unsafe { std::mem::transmute(CONTENT_TRAMPOLINE.load(Ordering::SeqCst)) };
        return original(env, node);
    }
    let Some(f) = FNS.get() else { return };
    let locale = crate::ui::locale();
    let mut s = settings();
    let before = s;
    // SAFETY: env is the closure's captured references (env[2] = &mut HintTracker, as the
    // game's own tabs receive it); the row calls are those of the game's Yes/No rows.
    unsafe {
        let tracker = *(env as *const *mut u8).add(2);
        let hint_text: extern "C" fn(*mut u64, *mut u8, u32, u32) = std::mem::transmute(f.hint_text);
        let width: extern "C" fn() -> f32 = std::mem::transmute(f.tweaker_width);
        let tweaker: extern "C" fn(*mut u8, *const u8, usize, *mut u64, f32, *mut bool) -> bool = std::mem::transmute(f.tweaker_bool);
        for (row, value) in [("follow_host", &mut s.follow_host), ("share_glades", &mut s.share_glades)] {
            let label = i18n::coop_row_label(row, &locale);
            let mut hint = [0u64; 8];
            hint_text(hint.as_mut_ptr(), tracker, 1, 0);
            let w = width();
            tweaker(node, label.as_ptr(), label.len(), hint.as_mut_ptr(), w, value);
        }
    }
    if s != before {
        store(s);
    }
}

// The game's NextEscMenuState::set: a pre-call that keeps every argument register.
#[cfg(unix)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_esc_set_entry",
    ".hidden tgcoop_esc_set_entry",
    "tgcoop_esc_set_entry:",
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
    pre = sym on_esc_state_set,
    tramp = sym ESC_SET_TRAMPOLINE,
);

#[cfg(windows)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_esc_set_entry",
    "tgcoop_esc_set_entry:",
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
    pre = sym on_esc_state_set,
    tramp = sym ESC_SET_TRAMPOLINE,
);

unsafe extern "C" {
    fn tgcoop_esc_set_entry();
}

pub(crate) fn esc_set_entry_address() -> usize {
    tgcoop_esc_set_entry as unsafe extern "C" fn() as usize
}
