//! The game's own script runner (`MetaCommander`, the one `--mc <file>` feeds): a queue
//! of commands such as `LoadSession`, run by the system `commander_update` every frame.
//!
//! Layout (build 25804425, from `MetaCommander::new/peek/consume`): the queue first, a
//! `VecDeque<MetaCommand>` {cap @0, ptr @8, head @0x10, len @0x18}; a command is 48 bytes.
//! The system `commander_update` gets it first, as `ResMut<MetaCommander>`, every frame,
//! with exclusive access: the agent looks at the queue from a hook on its entry.

use std::alloc::GlobalAlloc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};


static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
/// What the hook saw last: the queue's commands, raw.
static SEEN: Mutex<Option<Vec<[u8; COMMAND_SIZE]>>> = Mutex::new(None);
const COMMAND_SIZE: usize = 48;

pub(crate) fn set_trampoline(addr: usize) {
    TRAMPOLINE.store(addr, Ordering::SeqCst);
}

#[cfg(unix)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl tgcoop_commander_update_entry",
    ".hidden tgcoop_commander_update_entry",
    "tgcoop_commander_update_entry:",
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
    ".globl tgcoop_commander_update_entry",
    "tgcoop_commander_update_entry:",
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
    fn tgcoop_commander_update_entry();
}

pub(crate) fn entry_address() -> usize {
    tgcoop_commander_update_entry as unsafe extern "C" fn() as usize
}

/// Before `commander_update(ResMut<MetaCommander>, ...)`: the ResMut starts with the
/// `&mut MetaCommander` (its code reads the queue length at [[arg0]+0x18]).
extern "C" fn pre(res: *const *mut u8) {
    let _ = std::panic::catch_unwind(|| {
        if res.is_null() {
            return;
        }
        // SAFETY: the system's first argument, as its code reads it; the queue's fields
        // are read as the game's own peek reads them, with the system's exclusive access.
        unsafe {
            let commander = *res;
            if commander.is_null() {
                return;
            }
            push_pending(commander);
            let cap = *(commander as *const usize);
            let ptr = *(commander.add(8) as *const *const u8);
            let head = *(commander.add(0x10) as *const usize);
            let len = *(commander.add(0x18) as *const usize);
            if cap == 0 || ptr.is_null() || len > cap || head >= cap {
                *SEEN.lock().unwrap() = Some(Vec::new());
                return;
            }
            let mut out = Vec::with_capacity(len.min(64));
            for i in 0..len.min(64) {
                let slot = (head + i) % cap;
                let mut c = [0u8; COMMAND_SIZE];
                std::ptr::copy_nonoverlapping(ptr.add(slot * COMMAND_SIZE), c.as_mut_ptr(), COMMAND_SIZE);
                out.push(c);
            }
            *SEEN.lock().unwrap() = Some(out);
        }
    });
}

/// `LoadSession(id: <uuid>, ignore_snapshot: false, skip_last_commands: 0)` as the game's own
/// parser stores it (read back from a test copy started with that line in its --mc script,
/// 2026-12-10): tag 0 (the variant's niche in the first word), the glade's UUID as 16 raw
/// bytes, then the parameters as parsed.
fn load_session_command(uuid: &[u8; 16]) -> [u8; COMMAND_SIZE] {
    let mut c = [0u8; COMMAND_SIZE];
    c[..8].copy_from_slice(&0x8000_0000_0000_0000u64.to_le_bytes());
    c[8..24].copy_from_slice(uuid);
    c[32..40].copy_from_slice(&0x0b00u64.to_le_bytes());
    c[40..48].copy_from_slice(&0x0100u64.to_le_bytes());
    c
}

/// The UUID's 16 bytes, in the order the game keeps them (its text form, hex pairs).
fn uuid_bytes(id: &str) -> Option<[u8; 16]> {
    let hex: String = id.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// A glade to open without restarting the game, waiting for the next `commander_update`.
static PENDING_LOAD: Mutex<Option<[u8; COMMAND_SIZE]>> = Mutex::new(None);

/// The agent can ask the game to open a glade without a restart.
pub fn available() -> bool {
    TRAMPOLINE.load(Ordering::SeqCst) != 0 && std::env::var_os("TGCOOP_RESTART_TO_JOIN").is_none()
}

/// Asks the game to open glade `id` now, as its own `LoadSession` command (the game's Load
/// menu opens glades the same way, without a restart).
pub fn request_load(id: &str) -> Result<(), String> {
    if TRAMPOLINE.load(Ordering::SeqCst) == 0 {
        return Err("the game's script runner is not hooked".into());
    }
    let uuid = uuid_bytes(id).ok_or_else(|| format!("{id} is not a glade id"))?;
    *PENDING_LOAD.lock().unwrap() = Some(load_session_command(&uuid));
    Ok(())
}

/// Puts a pending command at the end of the queue. The queue grows only through the game's
/// allocator, which is the system's (the agent frees the game's buffers the same way).
unsafe fn push_pending(commander: *mut u8) {
    let Some(cmd) = PENDING_LOAD.lock().unwrap().take() else { return };
    // SAFETY: the caller holds the system's exclusive access to the MetaCommander.
    unsafe {
        let cap = commander as *mut usize;
        let ptr = commander.add(8) as *mut *mut u8;
        let head = commander.add(0x10) as *mut usize;
        let len = commander.add(0x18) as *mut usize;
        if *len == 0 && *cap == 0 {
            // No buffer yet (a game started without a script): give the queue one.
            const NEW_CAP: usize = 4;
            let layout = std::alloc::Layout::from_size_align(NEW_CAP * COMMAND_SIZE, 8).expect("layout");
            let buf = std::alloc::System.alloc(layout);
            if buf.is_null() {
                return;
            }
            std::ptr::copy_nonoverlapping(cmd.as_ptr(), buf, COMMAND_SIZE);
            *ptr = buf;
            *cap = NEW_CAP;
            *head = 0;
            *len = 1;
        } else if *len < *cap {
            let slot = (*head + *len) % *cap;
            std::ptr::copy_nonoverlapping(cmd.as_ptr(), (*ptr).add(slot * COMMAND_SIZE), COMMAND_SIZE);
            *len += 1;
        } else {
            // Full: try again next frame.
            *PENDING_LOAD.lock().unwrap() = Some(cmd);
            return;
        }
    }
    crate::log::line("asked the game to open a glade (its own LoadSession command)");
}

/// Tests: the commands the game's script runner holds, as hex (None: no peek seen yet).
pub fn dump() -> serde_json::Value {
    match &*SEEN.lock().unwrap() {
        None => serde_json::Value::Null,
        Some(cmds) => serde_json::json!(cmds
            .iter()
            .map(|c| c.chunks(8).map(|w| format!("{:016x}", u64::from_le_bytes(w.try_into().unwrap()))).collect::<Vec<_>>())
            .collect::<Vec<_>>()),
    }
}

