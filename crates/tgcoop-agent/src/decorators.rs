//! Keeps the game from panicking on a decorator another player placed before the game
//! derived its subtype.
//!
//! The game keeps, per decorator, a subtype derived from where it sits (a cottage window
//! low on a wall is a balcony door, at the roof a dormer): `DerivedDecoratorSubtypes`,
//! filled by the system `derive_decorator_subtypes`. Wall building asks for it through
//! `DerivedDecoratorInfo::subtype`, which panics when there is no entry ("No entry in
//! DerivedDecoratorSubtypes for DecoratorId(63)", a host on 2026-12-10, right after the
//! joiner's window arrived). The game's own decorators always have one before walls are
//! built: the tools derive it while the player previews the placement, and undo keeps it.
//! A decorator that arrives in a step from another player has none until the derive system
//! runs, and the two systems have no fixed order (Bevy runs them in parallel), so wall
//! building can come first.
//!
//! The agent hooks `subtype`: on a missing entry it answers a provisional subtype of the
//! decorator's own family (its plain wall variant), known from the remote step that
//! brought it; the derive system writes the real one when it runs. Anything else goes to
//! the game unchanged (and still panics, as before, for a decorator the agent did not see
//! arrive).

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
