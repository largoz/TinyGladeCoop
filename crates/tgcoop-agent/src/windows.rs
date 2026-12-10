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
    if args.iter().any(|a| a == "--crash-reporter-server") {
        return Err("the game's crash-reporter helper, not the game".into());
    }
    log::line(&format!(
        "agent loaded: version {}, exe {}, args {args:?}",
        tgcoop_core::VERSION,
        exe.display()
    ));
    // SAFETY: the main module's handle is its base address; its headers are mapped.
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    let size = unsafe { image_size(base) }.ok_or("cannot read the executable's PE header")?;
    // Symbol addresses are the file's ImageBase + RVA; the module may be loaded elsewhere
    // (ASLR). The file's ImageBase is taken from the file: in memory the loader has
    // rewritten the header's ImageBase to the actual base (first Windows run, 2026-12-10:
    // reading it from memory gave a bias of 0 and the hooks read unmapped addresses).
    crate::start(&exe, crate::Load::Module { base, size })
}

/// Asks the game to save and quit, as when its window is closed: WM_CLOSE to every
/// visible top-level window of this process.
pub(crate) fn request_quit() {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(f: unsafe extern "system" fn(*mut c_void, isize) -> i32, l: isize) -> i32;
        fn GetWindowThreadProcessId(h: *mut c_void, pid: *mut u32) -> u32;
        fn IsWindowVisible(h: *mut c_void) -> i32;
        fn PostMessageW(h: *mut c_void, msg: u32, w: usize, l: isize) -> i32;
    }
    unsafe extern "system" fn each(h: *mut c_void, _l: isize) -> i32 {
        let mut pid = 0u32;
        // SAFETY: plain window queries on a handle EnumWindows passed.
        unsafe {
            GetWindowThreadProcessId(h, &mut pid);
            if pid == std::process::id() && IsWindowVisible(h) != 0 {
                const WM_CLOSE: u32 = 0x0010;
                PostMessageW(h, WM_CLOSE, 0, 0);
            }
        }
        1
    }
    // SAFETY: documented call with a callback of the right type.
    unsafe { EnumWindows(each, 0) };
}

/// `OptionalHeader.SizeOfImage` of a PE32+ module mapped at `base`.
unsafe fn image_size(base: usize) -> Option<usize> {
    // SAFETY: reads within the mapped headers of the main module.
    unsafe {
        if *(base as *const [u8; 2]) != *b"MZ" {
            return None;
        }
        let nt = base + *((base + 0x3c) as *const u32) as usize;
        if *(nt as *const [u8; 4]) != *b"PE\0\0" {
            return None;
        }
        // Signature (4) + FileHeader (20) + OptionalHeader64: magic 0x20b, SizeOfImage at 56.
        let opt = nt + 4 + 20;
        if *(opt as *const u16) != 0x20b {
            return None;
        }
        Some(*((opt + 56) as *const u32) as usize)
    }
}
