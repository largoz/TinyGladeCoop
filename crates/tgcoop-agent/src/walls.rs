//! Keeps the game's wall ids unique when walls come from other players.
//!
//! A player's tools get a new wall id from `InnerWalls::new_wall`: a counter in
//! `InnerWalls`, plus one. Replay (undo, redo, loading a glade, and every step applied from
//! another player) creates walls through `InnerWalls::new_wall_with_id` with the id the
//! step holds, and does not move that counter; only loading from a snapshot sets it, to the
//! highest wall id loaded. So after another player's new wall, or in a glade copy joined
//! without snapshots, the counter is behind the walls that exist, and the player's next
//! wall reuses an id: the game panics (`publish_public_wall_state.rs:200 !is_adding`, seen
//! 2026-12-10 when a joiner moved a tower the host had just built).
//!
//! The agent records the highest id `new_wall_with_id` is given, and raises the counter to
//! it before `new_wall` takes the next one. Ids only grow, as in the game itself.
//!
//! Both hooks are entry stubs that save the argument registers, call a function with the
//! first two arguments (`&mut InnerWalls`, and the id for `new_wall_with_id`), restore them
//! and continue into the original: the same on both platforms (System V rdi, rsi;
//! Windows rcx, rdx, observed in both builds' code).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::log;

static NEW_WALL_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static WITH_ID_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
/// Offset of the id counter in `InnerWalls`, read from `new_wall`'s code (0 = not set).
static COUNTER_OFFSET: AtomicUsize = AtomicUsize::new(0);
/// The highest wall id replay has created in this game.
static MAX_SEEN: AtomicU64 = AtomicU64::new(0);
static RAISED: AtomicU64 = AtomicU64::new(0);
static NEW_WALLS: AtomicU64 = AtomicU64::new(0);

#[cfg(unix)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_new_wall_entry",
    ".hidden tgcoop_new_wall_entry",
    "tgcoop_new_wall_entry:",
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
    ".p2align 4",
    ".globl tgcoop_new_wall_with_id_entry",
    ".hidden tgcoop_new_wall_with_id_entry",
    "tgcoop_new_wall_with_id_entry:",
    "push rdi",
    "push rsi",
    "push rdx",
    "push rcx",
    "push r8",
    "push r9",
    "sub rsp, 8",
    "call {pre_id}",
    "add rsp, 8",
    "pop r9",
    "pop r8",
    "pop rcx",
    "pop rdx",
    "pop rsi",
    "pop rdi",
    "jmp qword ptr [rip + {tramp_id}]",
    pre = sym pre_new_wall,
    tramp = sym NEW_WALL_TRAMPOLINE,
    pre_id = sym pre_new_wall_with_id,
    tramp_id = sym WITH_ID_TRAMPOLINE,
);

// Windows x64: entry rsp is 8 mod 16; four pushes and 0x28 (shadow space + alignment) make
// it 0 mod 16 at the call.
#[cfg(windows)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_new_wall_entry",
    "tgcoop_new_wall_entry:",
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
    ".p2align 4",
    ".globl tgcoop_new_wall_with_id_entry",
    "tgcoop_new_wall_with_id_entry:",
    "push rcx",
    "push rdx",
    "push r8",
    "push r9",
    "sub rsp, 0x28",
    "call {pre_id}",
    "add rsp, 0x28",
    "pop r9",
    "pop r8",
    "pop rdx",
    "pop rcx",
    "jmp qword ptr [rip + {tramp_id}]",
    pre = sym pre_new_wall,
    tramp = sym NEW_WALL_TRAMPOLINE,
    pre_id = sym pre_new_wall_with_id,
    tramp_id = sym WITH_ID_TRAMPOLINE,
);

unsafe extern "C" {
    fn tgcoop_new_wall_entry();
    fn tgcoop_new_wall_with_id_entry();
}

pub(crate) fn new_wall_entry() -> usize {
    tgcoop_new_wall_entry as unsafe extern "C" fn() as usize
}

pub(crate) fn new_wall_with_id_entry() -> usize {
    tgcoop_new_wall_with_id_entry as unsafe extern "C" fn() as usize
}

pub(crate) fn set_hooks(new_wall_trampoline: usize, with_id_trampoline: usize, counter_offset: usize) {
    COUNTER_OFFSET.store(counter_offset, Ordering::SeqCst);
    NEW_WALL_TRAMPOLINE.store(new_wall_trampoline, Ordering::SeqCst);
    WITH_ID_TRAMPOLINE.store(with_id_trampoline, Ordering::SeqCst);
}

pub fn status() -> serde_json::Value {
    serde_json::json!({
        "counter_offset": COUNTER_OFFSET.load(Ordering::Relaxed),
        "max_replayed_id": MAX_SEEN.load(Ordering::Relaxed),
        "local_new_walls": NEW_WALLS.load(Ordering::Relaxed),
        "counter_raised": RAISED.load(Ordering::Relaxed),
    })
}

extern "C" fn pre_new_wall_with_id(_walls: *mut u8, id: u64) {
    MAX_SEEN.fetch_max(id, Ordering::Relaxed);
}

extern "C" fn pre_new_wall(walls: *mut u8) {
    let _ = std::panic::catch_unwind(|| {
        NEW_WALLS.fetch_add(1, Ordering::Relaxed);
        let offset = COUNTER_OFFSET.load(Ordering::Relaxed);
        let max = MAX_SEEN.load(Ordering::Relaxed);
        if walls.is_null() || offset == 0 {
            return;
        }
        // SAFETY: `walls` is the `&mut InnerWalls` new_wall was called with, on the thread
        // that holds it; the counter is the u64 its code increments at this offset.
        let counter = unsafe { &mut *(walls.add(offset) as *mut u64) };
        if *counter < max {
            log::line(&format!(
                "wall ids: the game's next wall would reuse id {}; counter raised from {} to {max}",
                *counter + 1,
                *counter
            ));
            *counter = max;
            RAISED.fetch_add(1, Ordering::Relaxed);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_counter_is_raised_to_the_highest_replayed_id_and_never_lowered() {
        // A planted InnerWalls: a counter at 0x40 in a zeroed block.
        let mut block = [0u64; 16];
        let walls = block.as_mut_ptr() as *mut u8;
        COUNTER_OFFSET.store(0x40, Ordering::SeqCst);
        block[8] = 40; // the counter: 40 walls taken locally
        pre_new_wall_with_id(walls, 41); // another player's wall 41
        pre_new_wall_with_id(walls, 12); // an old wall replayed: no effect
        pre_new_wall(walls);
        assert_eq!(block[8], 41, "the next local wall must be 42, not 41");
        block[8] = 50; // the game took ids up to 50 itself
        pre_new_wall(walls);
        assert_eq!(block[8], 50, "never lowered");
        assert_eq!(RAISED.load(Ordering::Relaxed), 1);
    }
}
