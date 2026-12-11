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
    fn GetModuleHandleExW(flags: u32, name: *const u16, module: *mut *mut c_void) -> i32;
    fn GetModuleFileNameW(module: *mut c_void, name: *mut u16, size: u32) -> u32;
    fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*const ExceptionPointers) -> i32) -> *mut c_void;
    fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
}

// ---- a crash leaves its address in the agent's log -------------------------------------
//
// The game crashed three times at start on a player's Windows machine (2026-12-11, 0.3.7)
// and its own crash report held no address. A vectored handler sees every exception first;
// for the fatal kinds it writes the code, where it happened (module + offset) and the
// return addresses on the stack into the agent's log, and lets the exception go on as
// before (EXCEPTION_CONTINUE_SEARCH). A first-chance exception the program handles itself
// is logged too, marked as such by nothing: read the lines with that in mind.

#[repr(C)]
struct ExceptionPointers {
    record: *const ExceptionRecord,
    context: *const u8,
}

#[repr(C)]
struct ExceptionRecord {
    code: u32,
    flags: u32,
    next: *const ExceptionRecord,
    address: usize,
    parameters: u32,
    information: [usize; 15],
}

/// x64 CONTEXT: Rsp @0x98, Rip @0xF8.
const CONTEXT_RSP: usize = 0x98;
const CONTEXT_RIP: usize = 0xF8;
/// Access violation, illegal instruction, integer divide by zero, stack overflow, fast
/// fail (abort), heap corruption.
const FATAL: [u32; 6] = [0xC000_0005, 0xC000_001D, 0xC000_0094, 0xC000_00FD, 0xC000_0409, 0xC000_0374];
static CRASH_LINES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn install_crash_logger() {
    // SAFETY: registers a handler with the signature Windows calls it with.
    let h = unsafe { AddVectoredExceptionHandler(1, crash_logger) };
    if h.is_null() {
        log::line("crash logger not installed");
    }
}

/// `module+offset` of an address inside a loaded module, or None.
fn where_is(addr: usize) -> Option<String> {
    const FROM_ADDRESS: u32 = 0x4;
    const UNCHANGED_REFCOUNT: u32 = 0x2;
    let mut module: *mut c_void = std::ptr::null_mut();
    // SAFETY: the flags make `name` an address inside the module; no reference is taken.
    if addr < 0x10000
        || unsafe { GetModuleHandleExW(FROM_ADDRESS | UNCHANGED_REFCOUNT, addr as *const u16, &mut module) } == 0
        || module.is_null()
        || addr < module as usize
    {
        return None;
    }
    let mut buf = [0u16; 260];
    // SAFETY: a module handle and a buffer of the size given.
    let n = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let path = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    let name = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_owned();
    Some(format!("{name}+{:#x}", addr - module as usize))
}

unsafe extern "system" fn crash_logger(info: *const ExceptionPointers) -> i32 {
    const CONTINUE_SEARCH: i32 = 0;
    // SAFETY: Windows passes valid exception pointers.
    let (code, addr, target, context) = unsafe {
        let Some(p) = info.as_ref() else { return CONTINUE_SEARCH };
        let Some(r) = p.record.as_ref() else { return CONTINUE_SEARCH };
        let target = if r.parameters >= 2 { Some((r.information[0], r.information[1])) } else { None };
        (r.code, r.address, target, p.context)
    };
    if !FATAL.contains(&code) || code == 0xC000_00FD || CRASH_LINES.fetch_add(1, Ordering::Relaxed) >= 4 {
        return CONTINUE_SEARCH;
    }
    let _ = std::panic::catch_unwind(|| {
        let at = where_is(addr).unwrap_or_else(|| "?".into());
        let access = match target {
            Some((0, a)) if code == 0xC000_0005 => format!(", reading {a:#x}"),
            Some((1, a)) if code == 0xC000_0005 => format!(", writing {a:#x}"),
            Some((8, a)) if code == 0xC000_0005 => format!(", executing {a:#x}"),
            _ => String::new(),
        };
        let mut line = format!("exception {code:#010x} at {addr:#x} ({at}){access}; thread {:?}", std::thread::current().name());
        if !context.is_null() {
            // SAFETY: a CONTEXT record; the stack is read only between the faulting rsp and
            // the top of this thread's stack (the handler runs on the faulting thread).
            unsafe {
                let rsp = (context.add(CONTEXT_RSP) as *const usize).read_unaligned();
                let rip = (context.add(CONTEXT_RIP) as *const usize).read_unaligned();
                let (mut low, mut high) = (0usize, 0usize);
                GetCurrentThreadStackLimits(&mut low, &mut high);
                line.push_str(&format!("; rip {rip:#x} rsp {rsp:#x}"));
                if rsp >= low && rsp < high && rsp.is_multiple_of(8) {
                    let mut found = Vec::new();
                    let words = ((high - rsp) / 8).min(256);
                    for i in 0..words {
                        let v = ((rsp + i * 8) as *const usize).read();
                        if let Some(w) = where_is(v)
                            && (w.starts_with("tiny-glade") || w.starts_with("tgcoop") || w.starts_with("steam_api"))
                        {
                            found.push(w);
                            if found.len() >= 16 {
                                break;
                            }
                        }
                    }
                    line.push_str(&format!("; on the stack: {}", found.join(" ")));
                }
            }
        }
        log::line(&line);
    });
    CONTINUE_SEARCH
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
    install_crash_logger();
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
