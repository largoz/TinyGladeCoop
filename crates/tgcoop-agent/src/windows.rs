//! Windows adapter: the launcher (`tgcoop launch` on Windows) starts the game suspended,
//! loads this DLL into it and runs [`tgcoop_start`] on a thread of its own, then resumes
//! the game's main thread. Nothing heavy runs in DllMain (the loader lock is held there).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::log;

/// File name of the game's executable; the agent does nothing in any other process.
const GAME_EXE_NAME: &str = "tiny-glade.exe";

static STARTED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
}

/// Thread entry the launcher calls. Returns 0 when the hooks are installed.
#[unsafe(no_mangle)]
pub extern "system" fn tgcoop_start(_param: *mut c_void) -> u32 {
    if STARTED.swap(true, Ordering::SeqCst) {
        return 3; // already started
    }
    match std::panic::catch_unwind(run) {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => {
            log::line(&format!("agent not started: {e}"));
            1
        }
        Err(_) => {
            log::line("agent not started: panic during start-up");
            2
        }
    }
}

fn run() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let name = exe.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_ascii_lowercase();
    if name != GAME_EXE_NAME {
        return Err(format!("not the game ({name})"));
    }
    let args: Vec<String> = std::env::args().collect();
    log::line(&format!(
        "agent loaded: version {}, exe {}, args {args:?}",
        tgcoop_core::VERSION,
        exe.display()
    ));
    // SAFETY: the main module's handle is its base address; its headers are mapped.
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    let image_base = unsafe { image_base(base) }.ok_or("cannot read the executable's PE header")?;
    // Symbol addresses are image base + RVA; the module may be loaded elsewhere (ASLR).
    crate::start(&exe, base.wrapping_sub(image_base))
}

/// `OptionalHeader.ImageBase` of a PE32+ module mapped at `base`.
unsafe fn image_base(base: usize) -> Option<usize> {
    // SAFETY: reads within the mapped headers of the main module.
    unsafe {
        if *(base as *const [u8; 2]) != *b"MZ" {
            return None;
        }
        let nt = base + *((base + 0x3c) as *const u32) as usize;
        if *(nt as *const [u8; 4]) != *b"PE\0\0" {
            return None;
        }
        // Signature (4) + FileHeader (20) + OptionalHeader64: magic 0x20b, ImageBase at 24.
        let opt = nt + 4 + 20;
        if *(opt as *const u16) != 0x20b {
            return None;
        }
        Some(*((opt + 24) as *const u64) as usize)
    }
}
