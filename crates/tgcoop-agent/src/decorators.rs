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
        "previews_passed": PREVIEWS_PASSED.load(Ordering::Relaxed),
        "derive_runs": DERIVE_RUNS.load(Ordering::Relaxed),
        "derive_runs_same_frame": RUNS_SAME_FRAME.load(Ordering::Relaxed),
        "provisional_gone_between_runs": GONE_BETWEEN_RUNS.load(Ordering::Relaxed),
        "frames": crate::frame::frames(),
        "written_after_runs": WRITTEN.load(Ordering::Relaxed),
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
    let mut recent = RECENT.lock().unwrap();
    let recent = recent.get_or_insert_with(HashMap::new);
    for (id, variant) in found {
        map.insert(id, variant);
        recent.insert(id, (variant, KEEP_RUNS));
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

// ---- provisional subtypes kept in the game's table, after each derive run -------------
//
// The hook on `subtype` above covers only its out-of-line copy: wall building and the
// local placement tool look subtypes up in inlined code (`dims_wall_space`, reached from
// `ui_place_decorator` while the player holds a decorator: a test copy, 2026-12-10). The
// system that fills the table (`derive_decorator_subtypes`, every frame) clears it and
// writes an entry for every decorator that exists at that moment (`clear_no_drop`); a
// remote decorator applied later in the frame has none until its next run. So right after
// each run (the system's return address is swapped for a stub: its stack arguments stay
// where they are) the agent writes a provisional subtype for each recent remote decorator
// the table lacks, with the table's own insert, while the system's exclusive access
// still holds the table. When the decorator exists, the system's own entry is there and
// is left alone. Its first argument is the ResMut whose first word is the table.

static DERIVE_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static INSERT_FN: AtomicUsize = AtomicUsize::new(0);
static DERIVE_RUNS: AtomicU64 = AtomicU64::new(0);
static WRITTEN: AtomicU64 = AtomicU64::new(0);
/// The table of the run in progress, and where that run returns to (the system is never
/// run twice at once).
static RUN_TABLE: AtomicUsize = AtomicUsize::new(0);
static DERIVE_RETURN: AtomicUsize = AtomicUsize::new(0);
/// Recent remote decorators: id -> (provisional subtype, derive runs left to keep it).
static RECENT: Mutex<Option<HashMap<u32, (u8, u32)>>> = Mutex::new(None);
/// Derive runs to keep writing a remote decorator's provisional entry: long enough for its
/// step to wait in the queue and be applied, then for the game's own entry to replace it.
const KEEP_RUNS: u32 = 1800;
/// Remote decorators the table has had an entry for at least once after a run.
static COVERED: Mutex<Option<std::collections::HashSet<u32>>> = Mutex::new(None);

#[cfg(unix)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_derive_subtypes_entry",
    ".hidden tgcoop_derive_subtypes_entry",
    "tgcoop_derive_subtypes_entry:",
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
    // Return to the post stub instead of the caller (kept for it).
    "mov rax, qword ptr [rsp]",
    "mov qword ptr [rip + {ret}], rax",
    "lea rax, [rip + tgcoop_derive_subtypes_exit]",
    "mov qword ptr [rsp], rax",
    "jmp qword ptr [rip + {tramp}]",
    ".p2align 4",
    ".globl tgcoop_derive_subtypes_exit",
    ".hidden tgcoop_derive_subtypes_exit",
    "tgcoop_derive_subtypes_exit:",
    // rsp is 0 mod 16 here (as after the caller's call returned); keep rax, rdx.
    "push rax",
    "push rdx",
    "call {post}",
    "pop rdx",
    "pop rax",
    "jmp qword ptr [rip + {ret}]",
    pre = sym derive_pre,
    post = sym derive_post,
    tramp = sym DERIVE_TRAMPOLINE,
    ret = sym DERIVE_RETURN,
);

#[cfg(windows)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_derive_subtypes_entry",
    "tgcoop_derive_subtypes_entry:",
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
    "mov rax, qword ptr [rsp]",
    "mov qword ptr [rip + {ret}], rax",
    "lea rax, [rip + tgcoop_derive_subtypes_exit]",
    "mov qword ptr [rsp], rax",
    "jmp qword ptr [rip + {tramp}]",
    ".p2align 4",
    ".globl tgcoop_derive_subtypes_exit",
    "tgcoop_derive_subtypes_exit:",
    "push rax",
    "push rdx",
    "sub rsp, 0x20",
    "call {post}",
    "add rsp, 0x20",
    "pop rdx",
    "pop rax",
    "jmp qword ptr [rip + {ret}]",
    pre = sym derive_pre,
    post = sym derive_post,
    tramp = sym DERIVE_TRAMPOLINE,
    ret = sym DERIVE_RETURN,
);

unsafe extern "C" {
    fn tgcoop_derive_subtypes_entry();
}

pub(crate) fn derive_entry_address() -> usize {
    tgcoop_derive_subtypes_entry as unsafe extern "C" fn() as usize
}

pub(crate) fn set_derive_hook(trampoline: usize, insert: usize) {
    INSERT_FN.store(insert, Ordering::SeqCst);
    DERIVE_TRAMPOLINE.store(trampoline, Ordering::SeqCst);
}

static LAST_RUN_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static RUNS_SAME_FRAME: AtomicU64 = AtomicU64::new(0);

extern "C" fn derive_pre(res: *const *mut u8) {
    DERIVE_RUNS.fetch_add(1, Ordering::Relaxed);
    let f = crate::frame::frames();
    if LAST_RUN_FRAME.swap(f, Ordering::Relaxed) == f {
        RUNS_SAME_FRAME.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: the system's first argument; its first word is the table (as its code reads).
    let table = if res.is_null() { 0 } else { unsafe { *res as usize } };
    RUN_TABLE.store(table, Ordering::Relaxed);
    // Diagnostics: an entry written after the last run that is gone before this one was
    // removed by something other than this system.
    let try_get = TRY_GET.load(Ordering::Relaxed);
    if table == 0 || try_get == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: see derive_post; the system holds the table for this call.
        let try_get: extern "C" fn(*const u8, u32) -> *const u8 = unsafe { std::mem::transmute(try_get) };
        let info = [table];
        let written = WRITTEN_LAST.lock().unwrap().clone();
        for id in written {
            if try_get(info.as_ptr() as *const u8, id).is_null() {
                // Expected while the decorator does not exist yet: something in the game
                // drops entries of decorators it does not have between two runs.
                GONE_BETWEEN_RUNS.fetch_add(1, Ordering::Relaxed);
            }
        }
    });
}

static WRITTEN_LAST: Mutex<Vec<u32>> = Mutex::new(Vec::new());
static GONE_BETWEEN_RUNS: AtomicU64 = AtomicU64::new(0);

extern "C" fn derive_post() {
    let _ = std::panic::catch_unwind(|| {
        let table = RUN_TABLE.swap(0, Ordering::Relaxed) as *mut u8;
        let try_get = TRY_GET.load(Ordering::Relaxed);
        let insert = INSERT_FN.load(Ordering::Relaxed);
        if table.is_null() || try_get == 0 || insert == 0 {
            return;
        }
        let mut recent = RECENT.lock().unwrap();
        let Some(recent) = recent.as_mut().filter(|r| !r.is_empty()) else { return };
        // SAFETY: the game's own functions on the table the system just filled, while it
        // still holds it: try_get_subtype reads the table through the first word of a
        // DerivedDecoratorInfo; insert is (&mut table, id, subtype).
        let try_get: extern "C" fn(*const u8, u32) -> *const u8 = unsafe { std::mem::transmute(try_get) };
        let insert: extern "C" fn(*mut u8, u32, u8) -> u8 = unsafe { std::mem::transmute(insert) };
        let info = [table as usize];
        let mut covered = COVERED.lock().unwrap();
        let covered = covered.get_or_insert_with(Default::default);
        let mut written_now = Vec::new();
        recent.retain(|&id, (subtype, left)| {
            if try_get(info.as_ptr() as *const u8, id).is_null() {
                let old = insert(table, id, *subtype);
                WRITTEN.fetch_add(1, Ordering::Relaxed);
                written_now.push(id);
                if try_get(info.as_ptr() as *const u8, id).is_null() {
                    log::line(&format!("decorator {id}: the provisional subtype did not stay in the table (insert returned {old:#x})"));
                }
            }
            covered.insert(id);
            *left = left.saturating_sub(1);
            *left > 0
        });
        *WRITTEN_LAST.lock().unwrap() = written_now;
    });
}

/// The decorators a remote step places have had a table entry at least once (or there is
/// no way to write one: then the step goes as before).
pub(crate) fn ready_for(json: &[u8]) -> bool {
    if DERIVE_TRAMPOLINE.load(Ordering::Relaxed) == 0 {
        return true;
    }
    let Ok(step) = serde_json::from_slice::<serde_json::Value>(json) else { return true };
    let ids = placed_decorators(&step);
    if ids.is_empty() {
        return true;
    }
    let covered = COVERED.lock().unwrap();
    let missing: Vec<(u32, u8)> = ids.into_iter().filter(|(id, _)| !covered.as_ref().is_some_and(|c| c.contains(id))).collect();
    drop(covered);
    if missing.is_empty() {
        return true;
    }
    let mut recent = RECENT.lock().unwrap();
    let recent = recent.get_or_insert_with(HashMap::new);
    for (id, v) in missing {
        recent.entry(id).or_insert((v, KEEP_RUNS));
    }
    false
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
