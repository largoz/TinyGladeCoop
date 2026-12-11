//! Linux adapter: the agent is loaded with `LD_PRELOAD`; a constructor in `.init_array`
//! runs before the game's `main`.

use std::ffi::c_void;
use std::path::PathBuf;

use crate::log;

/// File name of the game's executable; the agent stays inert in any other process.
const GAME_EXE_NAME: &str = "tiny-glade";
/// Set by `tgcoop launch` for testbeds: the HOME the game must run with.
const TESTBED_HOME_ENV: &str = "TGCOOP_TESTBED_HOME";
/// The game starts a copy of itself with this argument as its crash reporter (it inherits
/// LD_PRELOAD): the agent stays out of it.
const CRASH_REPORTER_ARG: &str = "--crash-reporter-server";
/// Exit code when the testbed guard stops the game (EX_SOFTWARE).
const EXIT_ISOLATION: i32 = 70;

#[used]
#[unsafe(link_section = ".init_array")]
static TGCOOP_INIT: extern "C" fn() = init;

extern "C" fn init() {
    let outcome = std::panic::catch_unwind(|| {
        let exe = match std::fs::read_link("/proc/self/exe") {
            Ok(p) => p,
            Err(_) => return,
        };
        if exe.file_name().and_then(|n| n.to_str()) != Some(GAME_EXE_NAME) {
            return; // LD_PRELOAD is inherited by every child; only the game matters
        }
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == CRASH_REPORTER_ARG) {
            return; // the game's crash-reporter helper (a copy of the game): nothing to do there
        }
        log::line(&format!(
            "agent loaded: version {}, exe {}, args {args:?}",
            tgcoop_core::VERSION,
            exe.display()
        ));
        // Tests: let a debugger attach to this game (the kernel's ptrace scope refuses
        // anything but a parent otherwise). Only inside a testbed, and only when asked.
        if std::env::var_os(TESTBED_HOME_ENV).is_some() && std::env::var_os("TGCOOP_ALLOW_DEBUGGER").is_some() {
            const PR_SET_PTRACER: libc::c_int = 0x5961_6d61;
            // SAFETY: a prctl with plain integer arguments.
            let r = unsafe { libc::prctl(PR_SET_PTRACER, libc::c_ulong::MAX) };
            log::line(&format!("a debugger may attach to this test game (prctl returned {r})"));
        }
        // Testbed guard: a testbed's game must run with the testbed's HOME, or it would
        // read and save the owner's real glades. Checked before the game's main runs.
        if let Some(expected) = std::env::var_os(TESTBED_HOME_ENV)
            && std::env::var_os("HOME").as_ref() != Some(&expected)
        {
            log::line("refusing to run: HOME is not the testbed's home (TGCOOP_TESTBED_HOME)");
            // SAFETY: ends the process before the game's code has run; nothing to unwind.
            unsafe { libc::_exit(EXIT_ISOLATION) };
        }
        match main_program_bias() {
            Some(bias) => {
                if let Err(e) = crate::start(&exe, crate::Load::Bias(bias)) {
                    log::line(&format!("agent not started: {e}"));
                }
            }
            None => log::line("agent not started: load bias of the executable not found"),
        }
    });
    if outcome.is_err() {
        log::line("agent not started: panic during start-up");
    }
}

/// Load bias of the main program: the first object `dl_iterate_phdr` reports.
fn main_program_bias() -> Option<usize> {
    unsafe extern "C" fn first(info: *mut libc::dl_phdr_info, _size: libc::size_t, data: *mut c_void) -> libc::c_int {
        // SAFETY: dl_iterate_phdr passes a valid info; data is our &mut Option<usize>.
        unsafe {
            *(data as *mut Option<usize>) = Some((*info).dlpi_addr as usize);
        }
        1 // stop after the first entry: the main program
    }
    let mut bias: Option<usize> = None;
    // SAFETY: the callback only writes through `data`, which outlives the call.
    unsafe { libc::dl_iterate_phdr(Some(first), &mut bias as *mut _ as *mut c_void) };
    bias
}

#[allow(dead_code)]
fn exe_path() -> Option<PathBuf> {
    std::fs::read_link("/proc/self/exe").ok()
}

/// Asks the game to save and quit, as when its window is closed (SIGTERM: the game
/// saves and exits on it, observed 2026-12-10).
pub(crate) fn request_quit() {
    // SAFETY: sends a signal to our own process.
    unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
}
