//! Applying a remote step inside the game.
//!
//! The step's JSON is wrapped in a one-step History object and handed to the game's own
//! History deserializer (`load.history_from_value`), so every field of the resulting
//! `MultiEdit` is built by the game's code. The step is then appended to the live edit
//! chain and a Redo command is queued; the game's redo path replays it and its save
//! system persists it. All of this runs inside `history_process` (main thread), where the
//! game itself mutates the History.

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use game_json as gj;

use crate::log;

// The game's serde_json::Value is 32 bytes (EditType/History deserializers copy 0x20
// bytes of it). Ours must be the same type: same fork, revision, features and compiler.
const _: () = assert!(size_of::<gj::Value>() == 32);
const _: () = assert!(size_of::<gj::Error>() == 8);

/// Facts about the game's data layout, read from its code (build 25804425, see
/// docs/DESIGN.md "Layouts read from the game's code"). Kept in this one place.
pub mod layout {
    /// `History`: edit chain `Vec<MultiEdit>`.
    pub const CHAIN_CAP: usize = 0x00;
    pub const CHAIN_PTR: usize = 0x08;
    pub const CHAIN_LEN: usize = 0x10;
    /// `History`: snapshots `Vec<HistoryChainSnapshot>` (capacity word).
    pub const SNAPSHOTS_CAP: usize = 0x18;
    /// `History`: step being recorded, `Option<MultiEdit>`.
    pub const CURRENT: usize = 0x30;
    /// `History`: index of the current step, i32, -1 = none.
    pub const CHAIN_INDEX: usize = 0x68;
    /// `Option<MultiEdit>::None` and `Result::Err` niche in a Vec capacity word.
    pub const NONE_NICHE: u64 = 0x8000_0000_0000_0000;
    /// `MultiEdit` is 40 bytes, 8-aligned.
    pub type MultiEditBits = [u64; 5];
    /// `PendingHistoryCommands`: `VecDeque<HistoryCmd>`.
    pub const PENDING_CAP: usize = 0x00;
    pub const PENDING_PTR: usize = 0x08;
    pub const PENDING_HEAD: usize = 0x10;
    pub const PENDING_LEN: usize = 0x18;
    /// `HistoryCmd` (4 bytes): byte 1 is the action, 0 = undo, 1 = redo.
    pub const CMD_UNDO: u32 = 0x0000_0000;
    pub const CMD_REDO: u32 = 0x0000_0100;
}
use layout::*;

/// Addresses of the game functions and constants this module calls with.
#[derive(Debug, Clone, Copy)]
pub struct GameFns {
    /// `deserialize_struct::<History visitor>(out, &Value, name, name_len, fields, fields_len)`
    pub history_from_value: usize,
    pub name: usize,
    pub name_len: usize,
    pub fields: usize,
    pub fields_len: usize,
    /// `History::nuke_future_states(&mut History)`
    pub nuke_future_states: usize,
}

static FNS: Mutex<Option<GameFns>> = Mutex::new(None);
/// 0 = not run, 1 = passed, 2 = failed.
static SELF_TEST: AtomicU8 = AtomicU8::new(0);
/// Canonical-JSON hashes of applied remote steps whose autosave echo is still expected.
static ECHOES: Mutex<Option<HashMap<u64, u32>>> = Mutex::new(None);

pub(crate) fn set_fns(f: GameFns) {
    *FNS.lock().unwrap() = Some(f);
}

pub fn self_test_state() -> u8 {
    SELF_TEST.load(Ordering::Relaxed)
}

/// The game's History deserializer on a Value; `Ok` holds the History's words.
unsafe fn history_from_value(f: &GameFns, value: gj::Value) -> Result<Box<[u64; 64]>, String> {
    let mut out = Box::new([0u64; 64]); // larger than History (0x78 bytes observed)
    let value = ManuallyDrop::new(value); // passed by value: the callee owns and drops it
    // SAFETY: address and argument order taken from the game's own call site
    // (load.history_from_value): rdi = out, rsi = &value, rdx/rcx = name, r8/r9 = fields.
    let call: extern "C" fn(*mut u64, *const gj::Value, usize, usize, usize, usize) =
        unsafe { std::mem::transmute(f.history_from_value) };
    call(out.as_mut_ptr(), &*value, f.name, f.name_len, f.fields, f.fields_len);
    if out[0] == NONE_NICHE {
        // Err(serde_json::Error): a Box<ErrorImpl> in the next word, same type as ours.
        // SAFETY: same serde_json source and compiler: identical layout; dropping it frees
        // with the System allocator the game also uses.
        let err: gj::Error = unsafe { std::mem::transmute(out[1] as usize) };
        return Err(err.to_string());
    }
    Ok(out)
}

/// Checks the deserializer call before it is trusted: a Null must fail, an empty History
/// must succeed with an empty chain. Runs once, on the main thread.
pub(crate) fn self_test() {
    let Some(f) = *FNS.lock().unwrap() else { return };
    // SAFETY: see history_from_value.
    let outcome = unsafe {
        let null = history_from_value(&f, gj::Value::Null);
        let empty = history_from_value(
            &f,
            gj::json!({ "chain_index": -1, "history_start": 0, "snapshots": [], "edit_chain": [] }),
        );
        match (null, empty) {
            (Err(_), Ok(h)) if h[CHAIN_LEN / 8] == 0 => {
                free_temp_history(&h);
                Ok(())
            }
            (n, e) => Err(format!(
                "null -> {:?}, empty -> {:?}",
                n.map(|h| h[..4].to_vec()),
                e.map(|h| h[..12].to_vec())
            )),
        }
    };
    match outcome {
        Ok(()) => {
            SELF_TEST.store(1, Ordering::SeqCst);
            log::line("apply self-test passed: the game's History deserializer is called correctly");
        }
        Err(e) => {
            SELF_TEST.store(2, Ordering::SeqCst);
            log::line(&format!("apply self-test FAILED, applying disabled: {e}"));
        }
    }
}

/// Frees what a temporary History owns once its steps were moved out (or it had none).
/// Anything unexpected is leaked and logged, never guessed at.
unsafe fn free_temp_history(h: &[u64; 64]) {
    let (cap, ptr) = (h[CHAIN_CAP / 8] as usize, h[CHAIN_PTR / 8] as *mut MultiEditBits);
    if cap != 0 {
        // SAFETY: the game allocated cap * 40 bytes, align 8, with the System allocator.
        drop(unsafe { Vec::from_raw_parts(ptr, 0, cap) });
    }
    if h[SNAPSHOTS_CAP / 8] != 0 || h[CURRENT / 8] != NONE_NICHE {
        log::line("temporary History held snapshots or a recording: leaked instead of freed");
    }
}

/// Reads a field of a game object.
unsafe fn rd<T: Copy>(base: *mut u8, off: usize) -> T {
    // SAFETY: callers pass offsets from `layout` within live objects.
    unsafe { (base.add(off) as *const T).read() }
}

unsafe fn wr<T>(base: *mut u8, off: usize, v: T) {
    // SAFETY: as rd.
    unsafe { (base.add(off) as *mut T).write(v) }
}

/// The 40 bytes of step `i` of the live chain (to tell a redo from a new step).
pub(crate) unsafe fn step_bits(history: *mut u8, i: usize) -> Option<MultiEditBits> {
    // SAFETY: pointers come from history_process's own parameters; `i` is checked.
    unsafe {
        let len: usize = rd(history, CHAIN_LEN);
        (i < len).then(|| (rd::<*const MultiEditBits>(history, CHAIN_PTR)).add(i).read())
    }
}

/// The game's JSON for step `i` of the live chain, written by the game's own
/// `<MultiEdit as Serialize>::serialize` (called through the capture hook's trampoline,
/// so the capture hook does not see it) into a fresh `Vec<u8>`.
pub(crate) unsafe fn step_json(history: *mut u8, i: usize) -> Result<String, String> {
    use crate::capture::GameVecU8;
    let serialize = crate::capture::trampoline();
    if serialize == 0 {
        return Err("the step serializer is not hooked".into());
    }
    // SAFETY: as step_bits; the serializer's signature is the capture detour's:
    // (&MultiEdit, &mut Serializer { writer: &mut Vec<u8> }) -> Result<(), Error> (null = Ok).
    unsafe {
        let len: usize = rd(history, CHAIN_LEN);
        if i >= len {
            return Err(format!("no step {i} (chain of {len})"));
        }
        let step = (rd::<*const u8>(history, CHAIN_PTR)).add(i * size_of::<MultiEditBits>());
        let mut out = GameVecU8 { cap: 0, ptr: std::ptr::NonNull::<u8>::dangling().as_ptr(), len: 0 };
        let mut writer: *mut GameVecU8 = &mut out;
        let call: extern "C" fn(*const u8, *mut *mut GameVecU8) -> *mut u8 = std::mem::transmute(serialize);
        let err = call(step, &mut writer);
        let text = std::slice::from_raw_parts(out.ptr, out.len).to_vec();
        if out.cap != 0 {
            // The game grew the buffer with its allocator, which is the System allocator:
            // the same heap ours frees into.
            std::alloc::GlobalAlloc::dealloc(
                &std::alloc::System,
                out.ptr as *mut u8,
                std::alloc::Layout::from_size_align_unchecked(out.cap, 1),
            );
        }
        if !err.is_null() {
            return Err(format!("the game could not serialize step {i}"));
        }
        String::from_utf8(text).map_err(|_| format!("step {i}: the game wrote invalid UTF-8"))
    }
}

/// Live History facts for `status`.
#[derive(Debug, Clone, Copy, Default)]
pub struct HistoryView {
    pub chain_len: usize,
    pub chain_index: i32,
    pub recording: bool,
    pub pending: usize,
}

pub(crate) unsafe fn view(history: *mut u8, pending: *mut u8) -> HistoryView {
    // SAFETY: pointers come from history_process's own parameters.
    unsafe {
        HistoryView {
            chain_len: rd(history, CHAIN_LEN),
            chain_index: rd(history, CHAIN_INDEX),
            recording: rd::<u64>(history, CURRENT) != NONE_NICHE,
            pending: rd(pending, PENDING_LEN),
        }
    }
}

/// Queues a HistoryCmd as `history_process` would receive it.
pub(crate) unsafe fn queue_cmd(pending: *mut u8, cmd: u32) -> Result<(), String> {
    // SAFETY: `pending` is the PendingHistoryCommands VecDeque; we run inside the system
    // that owns it.
    unsafe {
        let mut cap: usize = rd(pending, PENDING_CAP);
        let mut ptr: *mut u32 = rd(pending, PENDING_PTR);
        let len: usize = rd(pending, PENDING_LEN);
        if len >= cap {
            if len != 0 {
                return Err("the game's history command queue is full".into());
            }
            let mut fresh = ManuallyDrop::new(Vec::<u32>::with_capacity(4));
            cap = fresh.capacity();
            ptr = fresh.as_mut_ptr();
            wr(pending, PENDING_CAP, cap);
            wr(pending, PENDING_PTR, ptr);
            wr(pending, PENDING_HEAD, 0usize);
        }
        let idx = (rd::<usize>(pending, PENDING_HEAD) + len) % cap;
        ptr.add(idx).write(cmd);
        wr(pending, PENDING_LEN, len + 1);
    }
    Ok(())
}

/// Builds the step with the game's code, appends it to the chain, queues a Redo.
pub(crate) unsafe fn apply_step(history: *mut u8, pending: *mut u8, json: &[u8]) -> Result<usize, String> {
    if SELF_TEST.load(Ordering::SeqCst) != 1 {
        return Err("applying is disabled: the self-test did not pass".into());
    }
    let f = FNS.lock().unwrap().ok_or("game functions not resolved")?;
    let step: gj::Value = gj::from_slice(json).map_err(|e| format!("step is not JSON: {e}"))?;
    crate::decorators::note_remote_step(json);
    let canon = canonical_hash(&step);
    let wrapped = gj::json!({ "chain_index": 0, "history_start": 0, "snapshots": [], "edit_chain": [step] });
    // SAFETY: see history_from_value; the live pointers come from history_process.
    unsafe {
        let temp = history_from_value(&f, wrapped).map_err(|e| format!("the game refused the step: {e}"))?;
        if temp[CHAIN_LEN / 8] != 1 {
            return Err(format!("expected 1 step, the game built {}", temp[CHAIN_LEN / 8]));
        }
        let step_bits: MultiEditBits = (temp[CHAIN_PTR / 8] as *const MultiEditBits).read();
        free_temp_history(&temp);

        // Same order as the game's own commit: drop the redo future (also renews the
        // History identity), then append.
        let nuke: extern "C" fn(*mut u8) = std::mem::transmute(f.nuke_future_states);
        nuke(history);
        let cap: usize = rd(history, CHAIN_CAP);
        let ptr: *mut MultiEditBits = rd(history, CHAIN_PTR);
        let len: usize = rd(history, CHAIN_LEN);
        let mut chain = ManuallyDrop::new(Vec::from_raw_parts(ptr, len, cap));
        chain.push(step_bits);
        wr(history, CHAIN_CAP, chain.capacity());
        wr(history, CHAIN_PTR, chain.as_mut_ptr());
        wr(history, CHAIN_LEN, chain.len());

        expect_echo(canon);
        queue_cmd(pending, CMD_REDO)?;
        Ok(chain.len())
    }
}

/// Drops the redo future with the game's own `nuke_future_states` (after a rollback, so
/// a rolled-back step can never be redone).
pub(crate) unsafe fn cut_future(history: *mut u8) {
    let Some(f) = *FNS.lock().unwrap() else { return };
    // SAFETY: the game's function on the game's History, on the main thread.
    let nuke: extern "C" fn(*mut u8) = unsafe { std::mem::transmute(f.nuke_future_states) };
    nuke(history);
}

/// Hash of the canonical form (sorted keys, game_json formatting) of a step.
pub fn canonical_hash(v: &gj::Value) -> u64 {
    use std::hash::{Hash, Hasher};
    let bytes = gj::to_vec(v).unwrap_or_default();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn expect_echo(hash: u64) {
    let mut g = ECHOES.lock().unwrap();
    *g.get_or_insert_with(HashMap::new).entry(hash).or_insert(0) += 1;
}

/// True (and consumed) if a captured step is the autosave echo of an applied remote step.
pub fn take_echo(json: &[u8]) -> bool {
    let Ok(v) = gj::from_slice::<gj::Value>(json) else { return false };
    let hash = canonical_hash(&v);
    let mut g = ECHOES.lock().unwrap();
    let Some(map) = g.as_mut() else { return false };
    match map.get_mut(&hash) {
        Some(n) if *n > 0 => {
            *n -= 1;
            if *n == 0 {
                map.remove(&hash);
            }
            true
        }
        _ => false,
    }
}
