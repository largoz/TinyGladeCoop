//! The Invite button in the game's main menu.
//!
//! The menu's column of big buttons (Continue, New, Load) is built by one closure of
//! `do_gui_escape_menu` (`ui.main_menu_buttons`), called every frame the menu shows, as
//! `(env, resources, &mut NodeContext)`. The agent's detour calls it, then adds one more
//! button to the same column with the same calls the game makes for its New button:
//! `menu_button(ctx, text)`, `decorate_hovered`, `on_click(sound 6)`, and `Node::used` to
//! learn whether it was pressed this frame. Pressing it opens Steam's invite dialog.
//!
//! `MenuButtonView` is a 24-byte handle with no destructor (the game copies it with plain
//! moves and never drops it), returned through a pointer.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::{log, steam};

/// Click sound the game's New and Load buttons pass to `on_click`.
const CLICK_SOUND: u32 = 6;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Fns {
    pub menu_button: usize,
    pub hover: usize,
    pub on_click: usize,
    pub node: usize,
    pub used: usize,
}

static FNS: OnceLock<Fns> = OnceLock::new();
static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static SHOWN: AtomicU64 = AtomicU64::new(0);
static PRESSED: AtomicU64 = AtomicU64::new(0);
/// The game's language, e.g. "uk-UA" (kept current by the glade watcher).
static LOCALE: Mutex<String> = Mutex::new(String::new());

pub(crate) fn set_fns(f: Fns, trampoline: usize) {
    let _ = FNS.set(f);
    TRAMPOLINE.store(trampoline, Ordering::SeqCst);
}

pub(crate) fn detour_address() -> usize {
    detour as extern "C" fn(*mut u8, *mut u8, *mut u8) as usize
}

pub(crate) fn set_locale(locale: &str) {
    let mut l = LOCALE.lock().unwrap();
    if *l != locale {
        *l = locale.to_owned();
    }
}

/// The game's language, e.g. "uk-UA" ("" before the game said).
pub(crate) fn locale() -> String {
    LOCALE.lock().unwrap().clone()
}

/// The button's text in the game's language (the table is `tgcoop_core::i18n::INVITE`).
fn label() -> &'static str {
    tgcoop_core::i18n::invite_label(&LOCALE.lock().unwrap())
}

pub fn status() -> serde_json::Value {
    serde_json::json!({
        "installed": TRAMPOLINE.load(Ordering::Relaxed) != 0,
        "frames_shown": SHOWN.load(Ordering::Relaxed),
        "pressed": PRESSED.load(Ordering::Relaxed),
        "label": label(),
    })
}

extern "C" fn detour(env: *mut u8, resources: *mut u8, ctx: *mut u8) {
    // SAFETY: the trampoline runs the original closure, same signature.
    let original: extern "C" fn(*mut u8, *mut u8, *mut u8) =
        unsafe { std::mem::transmute(TRAMPOLINE.load(Ordering::SeqCst)) };
    original(env, resources, ctx);
    crate::pause::note_paused_frame();
    if !crate::net::show_invite_button() {
        return;
    }
    let Some(f) = FNS.get() else { return };
    // SAFETY: `ctx` is the NodeContext the game just built its buttons with, still inside
    // the column's scope; the calls and their order are the game's own (see module doc).
    if unsafe { add_button(f, ctx, label()) } {
        PRESSED.fetch_add(1, Ordering::Relaxed);
        on_pressed();
    }
    if SHOWN.fetch_add(1, Ordering::Relaxed) == 0 {
        log::line(&format!("the Invite button is in the main menu ({})", label()));
    }
}

/// Adds a menu button with `text` to the current column; true when it was pressed.
unsafe fn add_button(f: &Fns, ctx: *mut u8, text: &str) -> bool {
    type View = [u64; 4]; // 24 bytes used
    // SAFETY: signatures from the game's calls (sret first, then self, then arguments).
    unsafe {
        let menu_button: extern "C" fn(*mut View, *mut u8, *const u8, usize) = std::mem::transmute(f.menu_button);
        let hover: extern "C" fn(*mut View, *mut View) = std::mem::transmute(f.hover);
        let on_click: extern "C" fn(*mut View, *mut View, u32) = std::mem::transmute(f.on_click);
        let node: extern "C" fn(*const View) -> *const u8 = std::mem::transmute(f.node);
        let used: extern "C" fn(*const u8) -> bool = std::mem::transmute(f.used);
        let mut view: View = [0; 4];
        menu_button(&mut view, ctx, text.as_ptr(), text.len());
        let mut hovered: View = [0; 4];
        hover(&mut hovered, &mut view);
        let mut clickable: View = [0; 4];
        on_click(&mut clickable, &mut hovered, CLICK_SOUND);
        used(node(&clickable))
    }
}

/// Tests: a press is only logged (no Steam window opens on the tester's desktop).
const DRY_RUN_ENV: &str = "TGCOOP_INVITE_DRY_RUN";

fn on_pressed() {
    log::line("Invite pressed in the main menu");
    crate::net::on_invite_pressed();
    if std::env::var_os(DRY_RUN_ENV).is_some() {
        log::line(&format!("dry run: the invite would go through {:?}", steam::invite_way()));
        return;
    }
    match steam::open_invite_dialog_for(crate::net::invite_target()) {
        Ok(()) => {}
        Err(e) => log::line(&format!("cannot open Steam's invite dialog: {e}")),
    }
}
