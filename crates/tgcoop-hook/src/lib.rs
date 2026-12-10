//! x86-64 inline hooks.
//!
//! [`InlineHook::install`] overwrites the first instructions of a function with an
//! absolute jump to a detour, and builds a trampoline: the overwritten instructions,
//! relocated by iced-x86's block encoder, followed by a jump back into the function.
//! Calling the trampoline calls the original function.
//!
//! The trampoline is placed within ±2 GiB of the target so that RIP-relative operands of
//! the relocated instructions still reach. Platform specifics (page protection, memory
//! near an address) sit in [`platform`].
//!
//! Hooks are meant to be installed before other threads run the target (the agent does
//! it from a library constructor, before the game's `main`).

#![cfg(target_arch = "x86_64")]

mod platform;

use iced_x86::{
    BlockEncoder, BlockEncoderOptions, Decoder, DecoderOptions, FlowControl, Instruction, InstructionBlock,
};

/// `jmp qword ptr [rip+0]` followed by the 8-byte destination.
const ABS_JMP_LEN: usize = 14;
/// Bytes read from the target to find whole instructions covering [`ABS_JMP_LEN`].
const PROLOGUE_WINDOW: usize = 32;
/// Size of a trampoline allocation.
const TRAMPOLINE_SIZE: usize = 128;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HookError {
    #[error("the function is too short to hook: it ends ({0}) before {ABS_JMP_LEN} bytes")]
    TooShort(&'static str),
    #[error("an instruction at {0:#x} in the function's first {ABS_JMP_LEN} bytes cannot be decoded")]
    Undecodable(u64),
    #[error("the function branches back into its first {ABS_JMP_LEN} bytes (from {from:#x} to {to:#x})")]
    BranchIntoPrologue { from: u64, to: u64 },
    #[error("relocating the overwritten instructions failed: {0}")]
    Relocation(String),
    #[error("no free memory within 2 GiB of {0:#x} for a trampoline")]
    NoNearMemory(u64),
    #[error("changing page protection at {0:#x} failed")]
    Protect(u64),
}

/// Replaces the pointer in an import slot (GOT / IAT) with `value` and returns the old
/// one. Calls the program makes through that slot then reach `value`.
///
/// # Safety
/// `slot` must be a mapped, 8-aligned import slot of this process; `value` must be a
/// function with the same signature as the one the slot held.
pub unsafe fn swap_import(slot: usize, value: usize) -> Result<usize, HookError> {
    // SAFETY: the caller guarantees `slot` is a mapped pointer slot.
    let old = unsafe { std::sync::atomic::AtomicUsize::from_ptr(slot as *mut usize).load(std::sync::atomic::Ordering::SeqCst) };
    // SAFETY: forwarded from the caller.
    unsafe { platform::write_pointer(slot, value) }.map_err(|_| HookError::Protect(slot as u64))?;
    Ok(old)
}

/// An installed hook. Dropping it does not remove it; call [`InlineHook::uninstall`].
#[derive(Debug)]
pub struct InlineHook {
    target: usize,
    original: Vec<u8>,
    trampoline: usize,
}

impl InlineHook {
    /// Hooks the function at `target` so that calls go to `detour`.
    ///
    /// `function_len`, when known (from the symbol table), lets the installer refuse
    /// functions that branch back into the bytes it would overwrite.
    ///
    /// # Safety
    /// `target` must be the entry of a function in executable memory that no thread is
    /// executing during the call, and `detour` must have the same calling convention and
    /// signature as the target.
    pub unsafe fn install(target: usize, detour: usize, function_len: Option<usize>) -> Result<Self, HookError> {
        // SAFETY: the caller guarantees `target` points into a mapped function.
        let window = unsafe { std::slice::from_raw_parts(target as *const u8, PROLOGUE_WINDOW) };
        let stolen = steal(window, target as u64)?;
        let stolen_len: usize = stolen.iter().map(|i| i.len()).sum();

        if let Some(len) = function_len {
            // SAFETY: the caller says the function is `len` bytes long.
            let body = unsafe { std::slice::from_raw_parts(target as *const u8, len) };
            check_no_branch_into(body, target as u64, stolen_len as u64)?;
        }

        let trampoline = platform::alloc_near(target, TRAMPOLINE_SIZE).ok_or(HookError::NoNearMemory(target as u64))?;
        let code = build_trampoline(&stolen, trampoline as u64, (target + stolen_len) as u64)?;
        assert!(code.len() <= TRAMPOLINE_SIZE, "trampoline of {} bytes", code.len());
        // SAFETY: `trampoline` is a fresh writable allocation of TRAMPOLINE_SIZE bytes.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), trampoline as *mut u8, code.len()) };
        platform::make_executable(trampoline, TRAMPOLINE_SIZE).map_err(|_| HookError::Protect(trampoline as u64))?;

        let original = window[..stolen_len].to_vec();
        let mut patch = abs_jmp(detour as u64).to_vec();
        patch.resize(stolen_len, 0xcc); // int3 over the rest of the stolen bytes
        // SAFETY: the caller guarantees no thread runs these bytes now.
        unsafe { platform::write_code(target, &patch) }.map_err(|_| HookError::Protect(target as u64))?;

        Ok(Self {
            target,
            original,
            trampoline,
        })
    }

    /// Address that calls the original function.
    pub fn trampoline(&self) -> usize {
        self.trampoline
    }

    pub fn target(&self) -> usize {
        self.target
    }

    /// Restores the original bytes. The trampoline stays allocated (a thread may still
    /// be inside it).
    ///
    /// # Safety
    /// No thread may be executing the target's first bytes.
    pub unsafe fn uninstall(self) -> Result<(), HookError> {
        // SAFETY: forwarded from the caller.
        unsafe { platform::write_code(self.target, &self.original) }.map_err(|_| HookError::Protect(self.target as u64))
    }
}

/// Decodes whole instructions from the start of `code` until they cover the jump.
fn steal(code: &[u8], ip: u64) -> Result<Vec<Instruction>, HookError> {
    let mut decoder = Decoder::with_ip(64, code, ip, DecoderOptions::NONE);
    let mut out = Vec::new();
    let mut covered = 0usize;
    while covered < ABS_JMP_LEN {
        let instr = decoder.decode();
        if instr.is_invalid() {
            return Err(HookError::Undecodable(instr.ip()));
        }
        match instr.flow_control() {
            FlowControl::Return => return Err(HookError::TooShort("ret")),
            FlowControl::UnconditionalBranch | FlowControl::IndirectBranch => {
                return Err(HookError::TooShort("jmp"));
            }
            FlowControl::Interrupt | FlowControl::Exception => return Err(HookError::TooShort("int3/ud2")),
            _ => {}
        }
        covered += instr.len();
        out.push(instr);
    }
    Ok(out)
}

/// Refuses functions whose body jumps into the bytes the hook overwrites (not counting
/// the entry itself, which is where the hook's own jump goes).
fn check_no_branch_into(body: &[u8], ip: u64, stolen_len: u64) -> Result<(), HookError> {
    let mut decoder = Decoder::with_ip(64, body, ip, DecoderOptions::NONE);
    let mut instr = Instruction::default();
    while decoder.can_decode() {
        decoder.decode_out(&mut instr);
        if matches!(
            instr.flow_control(),
            FlowControl::UnconditionalBranch | FlowControl::ConditionalBranch | FlowControl::Call
        ) {
            let to = instr.near_branch_target();
            if to > ip && to < ip + stolen_len {
                return Err(HookError::BranchIntoPrologue { from: instr.ip(), to });
            }
        }
    }
    Ok(())
}

fn build_trampoline(stolen: &[Instruction], at: u64, resume: u64) -> Result<Vec<u8>, HookError> {
    let block = InstructionBlock::new(stolen, at);
    let encoded = BlockEncoder::encode(64, block, BlockEncoderOptions::NONE).map_err(|e| HookError::Relocation(e.to_string()))?;
    let mut code = encoded.code_buffer;
    code.extend_from_slice(&abs_jmp(resume));
    Ok(code)
}

fn abs_jmp(to: u64) -> [u8; ABS_JMP_LEN] {
    let mut b = [0u8; ABS_JMP_LEN];
    b[..6].copy_from_slice(&[0xff, 0x25, 0, 0, 0, 0]);
    b[6..].copy_from_slice(&to.to_le_bytes());
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Planted targets: their behaviour before and after hooking is the known answer.
    #[inline(never)]
    extern "C" fn planted_mul(a: u64, b: u64) -> u64 {
        let mut acc = black_box(a);
        for _ in 0..black_box(3) {
            acc = black_box(acc.wrapping_add(black_box(b)));
        }
        acc.wrapping_mul(black_box(2)).wrapping_add(black_box(1))
    }

    static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn detour_mul(a: u64, b: u64) -> u64 {
        // SAFETY: TRAMPOLINE holds the trampoline of planted_mul, same signature.
        let original: extern "C" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(TRAMPOLINE.load(Ordering::SeqCst)) };
        original(a, b) + 1000
    }

    fn len_of(f: usize) -> Option<usize> {
        // Unknown in tests: the planted function's length is not needed for these cases.
        let _ = f;
        None
    }

    #[test]
    fn hook_changes_behaviour_and_uninstall_restores_it() {
        let f = planted_mul as extern "C" fn(u64, u64) -> u64;
        let before = black_box(f)(5, 7);
        assert_eq!(before, (5 + 21) * 2 + 1);

        let hook = unsafe { InlineHook::install(f as usize, detour_mul as extern "C" fn(u64, u64) -> u64 as usize, len_of(f as usize)) }.unwrap();
        TRAMPOLINE.store(hook.trampoline(), Ordering::SeqCst);
        assert_eq!(black_box(f)(5, 7), before + 1000, "calls go through the detour and the original");
        assert_eq!(black_box(f)(0, 0), 1 + 1000);

        unsafe { hook.uninstall() }.unwrap();
        assert_eq!(black_box(f)(5, 7), before, "original bytes restored");
    }

    #[test]
    fn swapping_an_import_slot_redirects_calls_through_it() {
        extern "C" fn one() -> u32 {
            1
        }
        extern "C" fn two() -> u32 {
            2
        }
        // A read-only slot, like an import slot after RELRO: a page of its own.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let mem = unsafe {
            libc::mmap(std::ptr::null_mut(), page, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0)
        } as usize;
        unsafe { (mem as *mut usize).write(one as extern "C" fn() -> u32 as usize) };
        assert_eq!(unsafe { libc::mprotect(mem as *mut _, page, libc::PROT_READ) }, 0);
        let call = || unsafe { std::mem::transmute::<usize, extern "C" fn() -> u32>((mem as *const usize).read_volatile())() };
        assert_eq!(call(), 1);
        let old = unsafe { swap_import(mem, two as extern "C" fn() -> u32 as usize) }.unwrap();
        assert_eq!(old, one as extern "C" fn() -> u32 as usize, "the old pointer is returned");
        assert_eq!(call(), 2, "calls through the slot reach the new function");
        // The page is read-only again: a plain write would fault, so check the mapping.
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        let line = maps.lines().find(|l| l.starts_with(&format!("{mem:x}-"))).unwrap();
        assert!(line.split_whitespace().nth(1).unwrap().starts_with("r--"), "protection restored: {line}");
        unsafe { libc::munmap(mem as *mut _, page) };
    }

    #[test]
    fn refuses_a_function_that_returns_before_the_jump_fits() {
        // c3 = ret: nothing to steal.
        assert_eq!(steal(&[0xc3; 32], 0x1000).unwrap_err(), HookError::TooShort("ret"));
        // 48 89 f8 = mov rax, rdi; c3 = ret
        let mut code = vec![0x48, 0x89, 0xf8, 0xc3];
        code.resize(32, 0xcc);
        assert_eq!(steal(&code, 0x1000).unwrap_err(), HookError::TooShort("ret"));
    }

    #[test]
    fn refuses_a_function_that_branches_into_its_prologue() {
        // 0x1000: 48 89 f8           mov rax, rdi        (3)
        // 0x1003: 48 83 c0 01        add rax, 1          (4)
        // 0x1007: 48 83 c0 01        add rax, 1          (4)
        // 0x100b: 48 83 c0 01        add rax, 1          (4)   -> 15 bytes stolen
        // 0x100f: eb f2              jmp 0x1003           (into the stolen bytes)
        let body = [
            0x48, 0x89, 0xf8, 0x48, 0x83, 0xc0, 0x01, 0x48, 0x83, 0xc0, 0x01, 0x48, 0x83, 0xc0, 0x01, 0xeb, 0xf2,
        ];
        let stolen = steal(&{ let mut c = body.to_vec(); c.resize(32, 0xcc); c }, 0x1000).unwrap();
        let stolen_len: usize = stolen.iter().map(|i| i.len()).sum();
        assert_eq!(stolen_len, 15);
        assert_eq!(
            check_no_branch_into(&body, 0x1000, stolen_len as u64).unwrap_err(),
            HookError::BranchIntoPrologue { from: 0x100f, to: 0x1003 }
        );
        // Control: a branch to the entry itself is fine (that is where the hook jumps).
        let mut to_entry = body;
        to_entry[16] = 0xef; // jmp 0x1000
        assert!(check_no_branch_into(&to_entry, 0x1000, stolen_len as u64).is_ok());
    }

    #[test]
    fn relocates_rip_relative_instructions() {
        // 48 8d 05 00 01 00 00   lea rax, [rip+0x100]   at 0x40_0000 -> refers to 0x40_0107
        // 48 89 c7               mov rdi, rax
        // 48 89 c6               mov rsi, rax
        // 48 89 c2               mov rdx, rax           -> 16 bytes
        let mut code = vec![0x48, 0x8d, 0x05, 0x00, 0x01, 0x00, 0x00, 0x48, 0x89, 0xc7, 0x48, 0x89, 0xc6, 0x48, 0x89, 0xc2];
        code.resize(32, 0x90);
        let stolen = steal(&code, 0x40_0000).unwrap();
        let tramp = build_trampoline(&stolen, 0x50_0000, 0x40_0010).unwrap();
        let moved = Decoder::with_ip(64, &tramp, 0x50_0000, DecoderOptions::NONE).decode();
        assert_eq!(moved.ip_rel_memory_address(), 0x40_0107, "the moved lea still points at the same byte");
    }
}
