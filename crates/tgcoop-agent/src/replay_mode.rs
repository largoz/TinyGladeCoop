//! Other players' entries are replayed the way the game replays the local player's undo:
//! in its replay mode, with every tool switched off.
//!
//! The game's tools show their previews by changing the real world: the decorator tools
//! keep a backup of all decorator state and restore it every frame to redraw the preview
//! (see [`crate::backup`]). A step replayed while a tool holds such a backup is half undone
//! by the next restore: the decorator stays in some of the game's tables and not in others,
//! and the next lookup panics ("No entry in DerivedDecoratorSubtypes", owner and test runs on
//! 2026-12-10), or the replay meets the preview itself ("Attempting to capture a
//! DecoratorHistoryState of a preview", the owner's door crashes).
//!
//! The game's own undo never meets this: `mode_manager` first sets `AppMode` to `Replay`
//! (9) and only then sends the command; the tools see the mode, drop their previews and
//! backups, and `finish_replay` gives the player their tool back once the replay is over.
//! The agent does the same: at the entry of `mode_manager` (which holds `ResMut<AppMode>`,
//! its first parameter), when another player's entry waits, it sets the mode to `Replay`
//! with the resource's change tick, as the game's code does. The entry is applied once the
//! mode is `Replay` and no decorator backup is held or asked for.
//!
//! `AppMode` tags (build 25804425, from its serde names): 0 Editing, 1 Wall, 2 Path,
//! 3 Cobblestone, 4 Eraser, 5 Terrain, 6 Decorator, 7 Color, 8 StylePicker, 9 Replay,
//! 10 LoadGame, 11 Water, 13 Garden, 14 PlantPaint, 15 Fences, 16 Photomode.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::{backup, control, frame, log};

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
/// The game's `AppMode` value (0 until `mode_manager` ran once).
static APP_MODE: AtomicUsize = AtomicUsize::new(0);
static ENTERED: AtomicU64 = AtomicU64::new(0);
static WAITED_FOR_TOOLS: AtomicU64 = AtomicU64::new(0);
static LAST_ENTERED_FRAME: AtomicU64 = AtomicU64::new(0);
/// Frame since which an entry waits for the player's mouse button (0 = not waiting).
static HELD_SINCE: AtomicU64 = AtomicU64::new(0);
/// How long an entry waits for the player to let go of the mouse button (about 5 s).
const HOLD_WAIT_FRAMES: u64 = 300;

pub const REPLAY: u8 = 9;
pub const LOAD_GAME: u8 = 10;
pub const PHOTOMODE: u8 = 16;

/// `ResMut<T>` as a system receives it: value @0, &mut changed tick @0x10, this run's tick
/// @0x1c (the game's own write: `mov eax,[p+0x1c]; mov rcx,[p+0x10]; mov [rcx],eax`).
const RES_VALUE: usize = 0x00;
const RES_CHANGED_TICK: usize = 0x10;
const RES_THIS_RUN: usize = 0x1c;

#[cfg(unix)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_mode_manager_entry",
    ".hidden tgcoop_mode_manager_entry",
    "tgcoop_mode_manager_entry:",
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
    ".globl tgcoop_mode_manager_entry",
    "tgcoop_mode_manager_entry:",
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
    fn tgcoop_mode_manager_entry();
}

pub(crate) fn entry_address() -> usize {
    tgcoop_mode_manager_entry as unsafe extern "C" fn() as usize
}

pub(crate) fn set_trampoline(addr: usize) {
    TRAMPOLINE.store(addr, Ordering::SeqCst);
}

fn installed() -> bool {
    TRAMPOLINE.load(Ordering::Relaxed) != 0 && !old_route_for_test()
}

/// Tests only (`TGCOOP_TEST_OLD_REMOTE_ROUTE=1`): other players' entries go straight in, as
/// before 0.3.7, so `tools/decor-test.sh` can show its check fails on that route.
fn old_route_for_test() -> bool {
    static OLD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OLD.get_or_init(|| std::env::var_os("TGCOOP_TEST_OLD_REMOTE_ROUTE").is_some())
}

/// The game's current `AppMode` tag, once known.
pub fn mode() -> Option<u8> {
    let at = APP_MODE.load(Ordering::Relaxed);
    // SAFETY: the game's AppMode resource, alive as long as its world; one byte read.
    (at != 0).then(|| unsafe { *(at as *const u8) })
}

/// `mode_manager(ResMut<AppMode>, ...)`: the first argument (rdi / rcx).
extern "C" fn pre(res_mut: *const u8) {
    if res_mut.is_null() {
        return;
    }
    // SAFETY: a ResMut laid out as above, for this call.
    let (value, changed, this_run) = unsafe {
        (
            *(res_mut.add(RES_VALUE) as *const *mut u8),
            *(res_mut.add(RES_CHANGED_TICK) as *const *mut u32),
            *(res_mut.add(RES_THIS_RUN) as *const u32),
        )
    };
    if value.is_null() || changed.is_null() {
        return;
    }
    APP_MODE.store(value as usize, Ordering::Relaxed);
    // SAFETY: the system's own AppMode, which it holds exclusively for this call.
    let tag = unsafe { *value };
    if old_route_for_test() || matches!(tag, REPLAY | LOAD_GAME | PHOTOMODE) || !control::remote_entry_waiting() {
        HELD_SINCE.store(0, Ordering::Relaxed);
        return;
    }
    // The replay mode would drop what the player is dragging: wait for the button, a while.
    let now = frame::frames();
    if crate::input::left_button_held() == Some(true) {
        let since = HELD_SINCE.load(Ordering::Relaxed);
        if since == 0 {
            HELD_SINCE.store(now, Ordering::Relaxed);
            backup::trace("mode manager: an entry waits while the player holds the mouse button");
            return;
        }
        if now.saturating_sub(since) < HOLD_WAIT_FRAMES {
            return;
        }
        log::line("another player's entry waited for the mouse button long enough: replayed now");
    }
    HELD_SINCE.store(0, Ordering::Relaxed);
    // SAFETY: as above; the same two writes as the game's own switch to Replay.
    unsafe {
        *changed = this_run;
        *value = REPLAY;
    }
    LAST_ENTERED_FRAME.store(now, Ordering::Relaxed);
    if ENTERED.fetch_add(1, Ordering::Relaxed) < 5 {
        log::line(&format!("another player's entry: the game enters its replay mode first (from mode {tag}), as for an undo"));
    }
    backup::trace(&format!("mode manager: Replay set (was {tag})"));
}

/// The game is ready to replay another player's entry: in its replay mode, with no
/// decorator backup held or asked for. Photomode keeps its mode (it shows no previews and
/// the replay mode would end it). Without the hook, as before (no wait).
pub(crate) fn ready_for_remote() -> bool {
    if !installed() {
        return true;
    }
    let Some(tag) = mode() else { return false };
    if tag == PHOTOMODE {
        return backup::held() != Some(true);
    }
    if tag != REPLAY {
        return false;
    }
    if backup::held() == Some(true) {
        let n = WAITED_FOR_TOOLS.fetch_add(1, Ordering::Relaxed);
        if n.is_multiple_of(600) {
            log::line("another player's entry waits: a decorator tool still holds its preview in replay mode");
        }
        backup::trace("history: Replay, but a decorator backup is still held: waiting");
        return false;
    }
    true
}

pub fn status() -> serde_json::Value {
    serde_json::json!({
        "installed": installed(),
        "mode": mode(),
        "entered": ENTERED.load(Ordering::Relaxed),
        "last_entered_frame": LAST_ENTERED_FRAME.load(Ordering::Relaxed),
        "waited_for_tools": WAITED_FOR_TOOLS.load(Ordering::Relaxed),
    })
}
