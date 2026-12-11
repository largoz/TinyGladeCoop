//! Last-resort nets for decorators of other players. The cause of the crashes they once
//! answered is handled in [`crate::replay_mode`]: another player's entry is replayed in the
//! game's replay mode, where no tool holds a preview or a decorator backup. These two stay
//! for what that does not foresee, and say so in the log when they act.
//!
//! - `DerivedDecoratorInfo::subtype` panics when a decorator has no derived subtype ("No
//!   entry in DerivedDecoratorSubtypes for DecoratorId(63)", a host on 2026-12-10). On a
//!   missing entry for a decorator that arrived from another player, the hook answers its
//!   plain wall variant (known from the step that brought it). The game's inlined lookups
//!   (wall building, the placement tool) do not pass here.
//! - The replay's `<DecoratorHistoryState as From<&DecoratorInfo>>::from` panics on a
//!   preview (decorator_edit.rs:183, the owner's door crashes on 2026-12-10): see below.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::log;

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static TRY_GET: AtomicUsize = AtomicUsize::new(0);
/// Decorators that arrived from other players: id -> provisional subtype.
static REMOTE: Mutex<Option<HashMap<u32, u8>>> = Mutex::new(None);
static PROVISIONAL: AtomicU64 = AtomicU64::new(0);

/// `DecoratorSubtype` values of build 25804425 (the order of its Debug names table): the
/// plain wall variant of each decorator family, by the decorator's `ty` in a step's JSON.
const WALL_VARIANT: &[(&str, u8)] = &[
    ("CottageWindow", 0), // CottageWallWindow
    ("GothicWindow", 6),  // GothicWallWindow
    ("Flag", 11),         // FlagWall
    ("Lantern", 16),      // LanternWall
    ("Chimney", 19),      // ChimneyWall
    ("ArrowSlit", 22),    // ArrowSlitWall
    ("Stairs", 25),       // Stairs
];

pub(crate) fn set_hook(trampoline: usize, try_get_subtype: usize) {
    TRY_GET.store(try_get_subtype, Ordering::SeqCst);
    TRAMPOLINE.store(trampoline, Ordering::SeqCst);
}

pub(crate) fn detour_address() -> usize {
    subtype_detour as extern "C" fn(*const u8, u32) -> u8 as usize
}

pub fn status() -> serde_json::Value {
    let remote = REMOTE.lock().unwrap().as_ref().map_or(0, HashMap::len);
    serde_json::json!({
        "installed": TRAMPOLINE.load(Ordering::Relaxed) != 0,
        "remote_decorators": remote,
        "provisional_answers": PROVISIONAL.load(Ordering::Relaxed),
        "previews_passed": PREVIEWS_PASSED.load(Ordering::Relaxed),
    })
}

/// Notes the decorators a step from another player places or changes (before applying it).
pub(crate) fn note_remote_step(json: &[u8]) {
    let Ok(step) = serde_json::from_slice::<serde_json::Value>(json) else { return };
    let found = placed_decorators(&step);
    if found.is_empty() {
        return;
    }
    let mut remote = REMOTE.lock().unwrap();
    let map = remote.get_or_insert_with(HashMap::new);
    for (id, variant) in found {
        map.insert(id, variant);
    }
}

/// (decorator id, provisional subtype) for every decorator a step's JSON leaves in place:
/// `decorators.diffs[*][1].after`, keyed by the id, with its `ty`.
fn placed_decorators(step: &serde_json::Value) -> Vec<(u32, u8)> {
    let mut out = Vec::new();
    let Some(diffs) = step.pointer("/decorators/diffs").and_then(|d| d.as_array()) else {
        return out;
    };
    for diff in diffs {
        let Some(after) = diff.get(1).and_then(|d| d.get("after")).and_then(|a| a.as_object()) else {
            continue;
        };
        for (id, deco) in after {
            let ty = deco.get("ty").and_then(|t| t.as_str()).unwrap_or_default();
            if let (Ok(id), Some((_, v))) = (id.parse::<u32>(), WALL_VARIANT.iter().find(|(name, _)| *name == ty)) {
                out.push((id, *v));
            }
        }
    }
    out
}

extern "C" fn subtype_detour(info: *const u8, id: u32) -> u8 {
    // SAFETY: the game's own functions with the signature of `subtype`'s callers
    // ((&DerivedDecoratorInfo, DecoratorId) -> DecoratorSubtype, and try_get_subtype ->
    // Option<&DecoratorSubtype>), on the thread and with the arguments the game gave.
    unsafe {
        let try_get: extern "C" fn(*const u8, u32) -> *const u8 = std::mem::transmute(TRY_GET.load(Ordering::Relaxed));
        let found = try_get(info, id);
        let provisional = || REMOTE.lock().ok().and_then(|r| r.as_ref().and_then(|m| m.get(&id).copied()));
        if !found.is_null() {
            // Tests: answer the provisional subtype even when the game has the real one, to
            // check the game takes it (the race that needs it is rare on a fast machine).
            if force_provisional()
                && let Some(v) = provisional()
            {
                PROVISIONAL.fetch_add(1, Ordering::Relaxed);
                return v;
            }
            return *found;
        }
        let provisional = provisional();
        if let Some(v) = provisional {
            if PROVISIONAL.fetch_add(1, Ordering::Relaxed) < 20 {
                log::line(&format!(
                    "decorator {id} from another player has no derived subtype yet: provisional subtype {v} until the game derives it"
                ));
            }
            return v;
        }
        let original: extern "C" fn(*const u8, u32) -> u8 = std::mem::transmute(TRAMPOLINE.load(Ordering::Relaxed));
        original(info, id)
    }
}

// ---- a remote change on a wall the player previews a decorator on ----------------------

/// Replaying a decorator change, the game turns every decorator of the wall into history
/// state (`<DecoratorHistoryState as From<&DecoratorInfo>>::from`) and panics on a preview
/// (`decorator_edit.rs:183 Attempting to capture a DecoratorHistoryState of a preview`).
/// The game's own undo never meets a preview (its tools clear them first); a step from
/// another player can, while the local player holds a door over the same wall (the owner,
/// twice on 2026-12-10). The agent hands the conversion a copy with the preview flag
/// cleared: the replay then takes the preview for an ordinary decorator of the wall.
static FROM_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static PREVIEWS_PASSED: AtomicU64 = AtomicU64::new(0);
/// `DecoratorInfo`: the preview flag, and how far the conversion reads (its code reads
/// fields up to +0x5a; a decorator's slot in a wall's table is 0x68 bytes with its id).
const PREVIEW_FLAG: usize = 0x58;
const INFO_COPY: usize = 0x60;

#[repr(C, align(16))]
struct InfoCopy([u8; INFO_COPY]);

pub(crate) fn set_from_hook(trampoline: usize) {
    FROM_TRAMPOLINE.store(trampoline, Ordering::SeqCst);
}

pub(crate) fn from_detour_address() -> usize {
    from_detour as extern "C" fn(*mut u8, *const u8) -> *mut u8 as usize
}

/// `(sret: *mut DecoratorHistoryState, &DecoratorInfo) -> sret` (rdi, rsi / rcx, rdx).
extern "C" fn from_detour(out: *mut u8, info: *const u8) -> *mut u8 {
    // SAFETY: the trampoline runs the original conversion, same signature.
    let original: extern "C" fn(*mut u8, *const u8) -> *mut u8 =
        unsafe { std::mem::transmute(FROM_TRAMPOLINE.load(Ordering::SeqCst)) };
    // SAFETY: `info` is the DecoratorInfo the game passes; its first 0x60 bytes are the
    // value (the conversion itself reads them).
    if !info.is_null() && unsafe { *info.add(PREVIEW_FLAG) } != 0 {
        let mut copy = InfoCopy([0; INFO_COPY]);
        unsafe { std::ptr::copy_nonoverlapping(info, copy.0.as_mut_ptr(), INFO_COPY) };
        copy.0[PREVIEW_FLAG] = 0;
        if PREVIEWS_PASSED.fetch_add(1, Ordering::Relaxed) < 10 {
            log::line("another player's change met a decorator you are previewing on the same wall: taken as an ordinary one");
        }
        return original(out, copy.0.as_ptr());
    }
    original(out, info)
}

/// Tests only: `TGCOOP_TEST_PROVISIONAL=1`.
fn force_provisional() -> bool {
    static FORCE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FORCE.get_or_init(|| std::env::var_os("TGCOOP_TEST_PROVISIONAL").is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_window_gets_the_wall_variant_of_its_family() {
        // The joiner's window that crashed the host (2026-12-10), as its step held it.
        let step = serde_json::json!({"edits":[{"DecoratorV5":{"Place":{}}}],
            "decorators":{"diffs":[[{"Wall":35},{"before":{},"after":{"63":{"ty":"CottageWindow","seed":63}}}]]}});
        assert_eq!(placed_decorators(&step), vec![(63, 0)]);
        let removed = serde_json::json!({"decorators":{"diffs":[[{"Wall":35},{"before":{"63":{"ty":"CottageWindow"}},"after":{}}]]}});
        assert!(placed_decorators(&removed).is_empty(), "a removed decorator needs no subtype");
        let lantern = serde_json::json!({"decorators":{"diffs":[[{"Wall":2},{"before":{},"after":{"7":{"ty":"Lantern"},"8":{"ty":"Unknown"}}}]]}});
        assert_eq!(placed_decorators(&lantern), vec![(7, 16)], "an unknown type gets nothing");
    }
}
