//! The player list: while the player holds Tab, a plate in the style of the game's own
//! always-on hint plate (`assets/ui/other/hints/always_on/hint.ron`: grey 0x505050a0, rounded)
//! lists who is in the session.
//!
//! Drawn at the entry of the game's `hint_draw_always_on` system (called every frame; its
//! first argument is `ResMut<MeiContext>`, which it holds exclusively while it runs) with the
//! game's own calls: `MeiContext::new_at_pos` (a root node at a position in UI units, where
//! the window is 1000 high), `ignore_input`, `template(".../always_on/hint")`, its
//! `slot("rows")`, and a `label` per line. Argument order checked against both builds: on
//! Windows the extra-data pointer sits between (x, y) and (w, h).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tgcoop_core::i18n;

use crate::net::{self, Role};
use crate::{frame, log};

#[derive(Debug, Clone, Copy)]
pub(crate) struct Fns {
    pub new_at_pos: usize,
    pub ignore_input: usize,
    pub template: usize,
    pub slot: usize,
    pub label: usize,
}

static FNS: OnceLock<Fns> = OnceLock::new();
static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static SHOWN: AtomicU64 = AtomicU64::new(0);
static LAST_FRAME: AtomicU64 = AtomicU64::new(0);

const ROOT_ID: &str = "tgcoop_player_list";
const NOTICE_ID: &str = "tgcoop_notice";
const TEMPLATE: &str = "other/hints/always_on/hint";
const ROWS: &str = "rows";
/// Where the plate sits, in UI units (window height 1000; x is its left edge): on the left
/// like the game's own hint plate (x 25), near the top.
const POS: (f32, f32) = (POS_X, 140.0);
const POS_X: f32 = 25.0;
/// Size from the content (the load screen passes -1, -1).
const SIZE: (f32, f32) = (-1.0, -1.0);
/// The record's extra data (the hint plate passes zeros).
const EXTRA: [u32; 3] = [0, 0, 0];

type Ctx = [u64; 3]; // NodeContext {mei, id, 0}
type Big = [u64; 16]; // TemplateView, LabelView: room to spare

pub(crate) fn set_fns(f: Fns, trampoline: usize) {
    let _ = FNS.set(f);
    TRAMPOLINE.store(trampoline, Ordering::SeqCst);
}

pub fn status() -> serde_json::Value {
    serde_json::json!({
        "installed": TRAMPOLINE.load(Ordering::Relaxed) != 0,
        "frames_shown": SHOWN.load(Ordering::Relaxed),
        "last_frame": LAST_FRAME.load(Ordering::Relaxed),
        "lines": lines(&crate::ui::locale()),
    })
}

/// Tests: show the list without the key (`TGCOOP_TEST_PLAYER_LIST=1`).
fn forced() -> bool {
    static F: OnceLock<bool> = OnceLock::new();
    *F.get_or_init(|| std::env::var_os("TGCOOP_TEST_PLAYER_LIST").is_some())
}

/// Where the plate goes: the constants, or for tuning `TGCOOP_TEST_LIST_PLACE="x,y,w,h,e0,e1,e2"`
/// (e0 an integer, the others numbers).
/// Position, extra data, size.
type Place = ((f32, f32), [u32; 3], (f32, f32));

fn placement() -> Place {
    static P: OnceLock<Place> = OnceLock::new();
    *P.get_or_init(|| {
        let v: Vec<f32> = std::env::var("TGCOOP_TEST_LIST_PLACE")
            .unwrap_or_default()
            .split(',')
            .filter_map(|t| t.trim().parse().ok())
            .collect();
        if let [x, y, w, h, e0, e1, e2] = v[..] {
            ((x, y), [e0 as u32, e1.to_bits(), e2.to_bits()], (w, h))
        } else {
            (POS, EXTRA, SIZE)
        }
    })
}

/// The lines of the list, in the game's language.
fn lines(locale: &str) -> Vec<String> {
    let w = |k: &str| i18n::player_list_word(k, locale);
    let roster = net::roster();
    if roster.is_empty() {
        return vec![w("none").to_owned()];
    }
    let mut out = vec![format!("{} · {}", w("title"), roster.len())];
    for (name, role) in roster {
        let role = match role {
            Role::Host => w("host"),
            Role::YouHost => w("you_host"),
            Role::You => w("you"),
            Role::YouJoining | Role::Joining => w("joining"),
            Role::Player => "",
        };
        let name = shown_name(&name);
        out.push(if role.is_empty() { name } else { format!("{name} ({role})") });
    }
    out
}

/// Longest name shown, in characters; a longer one ends in "…".
const NAME_CHARS: usize = 24;

/// A player's name as the list shows it: without control characters and invisible
/// formatting (bidi overrides, zero-width), runs of spaces as one, at most `NAME_CHARS`.
/// Names come from Steam and are anyone's choice.
fn shown_name(name: &str) -> String {
    let invisible = |c: char| {
        c.is_control()
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
    };
    let kept: String =
        name.chars().filter_map(|c| if c.is_whitespace() { Some(' ') } else { (!invisible(c)).then_some(c) }).collect();
    let clean = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return "?".into();
    }
    if clean.chars().count() <= NAME_CHARS {
        return clean;
    }
    let cut: String = clean.chars().take(NAME_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

/// `hint_draw_always_on`'s entry: `arg0` is `&ResMut<MeiContext>` (value @0, changed tick
/// @0x10, this run @0x1c).
pub(crate) extern "C" fn pre(res_mut: *const u8) {
    if res_mut.is_null() {
        return;
    }
    let notice = current_notice();
    let list = forced() || crate::input::tab_held();
    if notice.is_none() && !list {
        return;
    }
    let Some(f) = FNS.get() else { return };
    let _ = std::panic::catch_unwind(|| {
        let (pos, extra, size) = placement();
        // SAFETY: the system's own ResMut<MeiContext>, held exclusively while it runs; the
        // calls are the game's (module doc) with their argument order on both builds.
        unsafe {
            let mei = *(res_mut as *const *mut u8);
            let changed = *(res_mut.add(0x10) as *const *mut u32);
            let this_run = *(res_mut.add(0x1c) as *const u32);
            if mei.is_null() || changed.is_null() {
                return;
            }
            *changed = this_run;
            let mut y = pos.1;
            if let Some(lines) = &notice {
                plate(f, mei, NOTICE_ID, (pos.0, y), extra, size, lines);
                y += lines.len() as f32 * LINE_HEIGHT + PLATE_GAP;
            }
            if list {
                plate(f, mei, ROOT_ID, (pos.0, y), extra, size, &lines(&crate::ui::locale()));
            }
        }
    });
    if list {
        LAST_FRAME.store(frame::frames(), Ordering::Relaxed);
        if SHOWN.fetch_add(1, Ordering::Relaxed) == 0 {
            log::line("the player list (Tab) is shown");
        }
    }
}

/// One grey plate of label lines, as the game's hint plate, at `pos` (UI units).
///
/// # Safety
/// From `pre`, with the game's MeiContext it holds.
unsafe fn plate(f: &Fns, mei: *mut u8, id: &str, pos: (f32, f32), extra: [u32; 3], size: (f32, f32), lines: &[String]) {
    // SAFETY: the game's own UI calls, argument order checked on both builds (module doc).
    unsafe {
        let new_at_pos: extern "C" fn(*mut Ctx, *mut u8, *const u8, usize, f32, f32, *const [u32; 3], f32, f32, bool) -> *mut Ctx =
            std::mem::transmute(f.new_at_pos);
        let ignore_input: extern "C" fn(*mut Ctx, *const Ctx) -> *mut Ctx = std::mem::transmute(f.ignore_input);
        let template: extern "C" fn(*mut Big, *mut Ctx, *const u8, usize) -> *mut Big = std::mem::transmute(f.template);
        let slot: extern "C" fn(*mut Ctx, *const Big, *const u8, usize) -> *mut Ctx = std::mem::transmute(f.slot);
        let label: extern "C" fn(*mut Big, *mut Ctx, *const u8, usize) -> *mut Big = std::mem::transmute(f.label);
        let mut root: Ctx = [0; 3];
        new_at_pos(&mut root, mei, id.as_ptr(), id.len(), pos.0, pos.1, &extra, size.0, size.1, false);
        let mut quiet: Ctx = [0; 3];
        ignore_input(&mut quiet, &root);
        let mut view: Big = [0; 16];
        template(&mut view, &mut quiet, TEMPLATE.as_ptr(), TEMPLATE.len());
        let mut rows: Ctx = [0; 3];
        slot(&mut rows, &view, ROWS.as_ptr(), ROWS.len());
        for line in lines {
            let mut l: Big = [0; 16];
            label(&mut l, &mut rows, line.as_ptr(), line.len());
        }
    }
}

// ---- notices -----------------------------------------------------------------------------

/// How long a notice stays.
const NOTICE_TIME: Duration = Duration::from_secs(8);
/// Most lines of notices shown at once (older ones go first).
const NOTICE_LINES: usize = 6;
/// A label line and the space between two plates, in UI units (measured on screenshots: a
/// line is about 38 px of a 720 px window).
const LINE_HEIGHT: f32 = 55.0;
const PLATE_GAP: f32 = 30.0;

static NOTICE: Mutex<Option<(Vec<String>, Instant)>> = Mutex::new(None);

/// Shows a notice (`tgcoop_core::i18n::NOTICES` key, a player's name) for a few seconds, in
/// the game's language; one that comes while another shows is added below it.
pub(crate) fn notify(key: &str, name: &str) {
    let text = i18n::notice(key, &crate::ui::locale(), &shown_name(name));
    if text.is_empty() {
        return;
    }
    log::line(&format!("notice: {}", text.replace('\n', " ")));
    let mut n = NOTICE.lock().unwrap();
    let mut lines = match n.take() {
        Some((lines, until)) if Instant::now() < until => lines,
        _ => Vec::new(),
    };
    lines.extend(text.split('\n').map(str::to_owned));
    let excess = lines.len().saturating_sub(NOTICE_LINES);
    lines.drain(..excess);
    *n = Some((lines, Instant::now() + NOTICE_TIME));
}

fn current_notice() -> Option<Vec<String>> {
    let n = NOTICE.lock().ok()?;
    n.as_ref().filter(|(_, until)| Instant::now() < *until).map(|(lines, _)| lines.clone())
}

#[cfg(unix)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_hint_always_on_entry",
    ".hidden tgcoop_hint_always_on_entry",
    "tgcoop_hint_always_on_entry:",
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
    ".globl tgcoop_hint_always_on_entry",
    "tgcoop_hint_always_on_entry:",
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
    fn tgcoop_hint_always_on_entry();
}

pub(crate) fn entry_address() -> usize {
    tgcoop_hint_always_on_entry as unsafe extern "C" fn() as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_lose_control_and_invisible_characters_and_long_ones_are_cut() {
        assert_eq!(shown_name("Friend"), "Friend");
        assert_eq!(shown_name("  a \t\n b  "), "a b");
        assert_eq!(shown_name("ab\u{202E}cd\u{200B}"), "abcd");
        assert_eq!(shown_name("\u{0}\u{7}"), "?");
        // Combining marks stay (they are part of how the player spells it).
        assert_eq!(shown_name("\u{4B3}\u{338}Largo"), "\u{4B3}\u{338}Largo");
        let long = "x".repeat(40);
        let s = shown_name(&long);
        assert_eq!(s.chars().count(), NAME_CHARS);
        assert!(s.ends_with('…'));
    }
}
