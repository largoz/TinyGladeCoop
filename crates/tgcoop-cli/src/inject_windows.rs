//! Windows: load the agent DLL into the suspended game and run its start function.
//!
//! 1. The DLL's path is written into the game process; `LoadLibraryW` runs there on a
//!    remote thread (kernel32 sits at the same address in every process of a boot).
//! 2. The DLL's base in the game is read from a module snapshot; `tgcoop_start` is its
//!    base plus the export's RVA, read from the DLL file.
//! 3. `tgcoop_start` runs on a second remote thread and installs the hooks; 0 means done.
//! 4. Only then is the game's main thread resumed ([`resume`]).

use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::Child;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32,
    TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx};
use windows_sys::Win32::System::Threading::{
    CreateRemoteThread, GetExitCodeThread, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME, WaitForSingleObject,
};

use crate::output::CliError;

/// How long the agent may take to resolve and install its hooks (it parses the PDB).
const START_TIMEOUT_MS: u32 = 120_000;
const LOAD_TIMEOUT_MS: u32 = 60_000;

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

fn fail(code: &'static str, msg: impl Into<String>) -> CliError {
    CliError::new(code, msg)
}

/// Runs `entry(param)` on a new thread in `process` and returns its exit code.
unsafe fn run_remote(process: HANDLE, entry: usize, param: *const c_void, timeout_ms: u32) -> Result<u32, CliError> {
    // SAFETY: `entry` is a thread routine in the target process (LoadLibraryW or the
    // agent's exported tgcoop_start).
    unsafe {
        let routine: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(entry);
        let thread = CreateRemoteThread(process, std::ptr::null(), 0, Some(routine), param, 0, std::ptr::null_mut());
        if thread.is_null() {
            return Err(fail("inject", format!("CreateRemoteThread failed: {}", std::io::Error::last_os_error())));
        }
        let waited = WaitForSingleObject(thread, timeout_ms);
        let mut code = 0u32;
        GetExitCodeThread(thread, &mut code);
        CloseHandle(thread);
        if waited != WAIT_OBJECT_0 {
            return Err(fail("inject", "the remote thread did not finish in time"));
        }
        Ok(code)
    }
}

/// Loads `dll` into the suspended game and runs its `tgcoop_start`.
pub fn inject_and_start(child: &Child, dll: &Path) -> Result<(), CliError> {
    let process = child.as_raw_handle() as HANDLE;
    let path = wide(dll.as_os_str());
    let bytes = path.len() * 2;
    // SAFETY: Win32 calls on a process we created; buffers outlive the calls.
    unsafe {
        let remote = VirtualAllocEx(process, std::ptr::null(), bytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        if remote.is_null() {
            return Err(fail("inject", format!("VirtualAllocEx failed: {}", std::io::Error::last_os_error())));
        }
        if WriteProcessMemory(process, remote, path.as_ptr().cast(), bytes, std::ptr::null_mut()) == 0 {
            return Err(fail("inject", format!("WriteProcessMemory failed: {}", std::io::Error::last_os_error())));
        }
        let kernel32 = GetModuleHandleW(wide(OsStr::new("kernel32.dll")).as_ptr());
        let load = GetProcAddress(kernel32, c"LoadLibraryW".as_ptr().cast()).ok_or_else(|| fail("inject", "no LoadLibraryW"))?;
        let loaded = run_remote(process, load as usize, remote, LOAD_TIMEOUT_MS)?;
        if loaded == 0 {
            return Err(fail("inject", format!("LoadLibraryW of {} failed in the game", dll.display())));
        }
    }
    let file_name = dll.file_name().ok_or_else(|| fail("inject", "agent path has no file name"))?;
    let base = remote_module_base(child.id(), file_name)?;
    let image = std::fs::read(dll).map_err(|e| fail("io", format!("{}: {e}", dll.display())))?;
    let rva = tgcoop_core::analysis::export_rva(&image, "tgcoop_start")
        .ok_or_else(|| fail("inject", "the agent DLL exports no tgcoop_start"))?;
    // SAFETY: base + rva is tgcoop_start inside the DLL just loaded into the game.
    let code = unsafe { run_remote(process, base + rva as usize, std::ptr::null(), START_TIMEOUT_MS)? };
    if code != 0 {
        return Err(fail("agent-not-started", format!("the agent did not start (code {code}); see agent.log")));
    }
    Ok(())
}

/// Base address of a module, by file name, in another process.
fn remote_module_base(pid: u32, name: &OsStr) -> Result<usize, CliError> {
    let wanted: Vec<u16> = name.encode_wide().collect();
    let lower = |s: &[u16]| String::from_utf16_lossy(s).to_lowercase();
    // SAFETY: Toolhelp snapshot API with a correctly sized entry.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid);
        if snap == INVALID_HANDLE_VALUE {
            return Err(fail("inject", format!("module snapshot failed: {}", std::io::Error::last_os_error())));
        }
        let mut entry: MODULEENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<MODULEENTRY32W>() as u32;
        let mut ok = Module32FirstW(snap, &mut entry) != 0;
        while ok {
            let len = entry.szModule.iter().position(|&c| c == 0).unwrap_or(entry.szModule.len());
            if lower(&entry.szModule[..len]) == lower(&wanted) {
                CloseHandle(snap);
                return Ok(entry.modBaseAddr as usize);
            }
            ok = Module32NextW(snap, &mut entry) != 0;
        }
        CloseHandle(snap);
    }
    Err(fail("inject", "the agent DLL is not among the game's modules"))
}

/// Resumes every thread of `pid` (a freshly created suspended process has one).
pub fn resume(pid: u32) -> Result<(), CliError> {
    // SAFETY: Toolhelp snapshot API with a correctly sized entry.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Err(fail("resume", format!("thread snapshot failed: {}", std::io::Error::last_os_error())));
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut resumed = 0;
        let mut ok = Thread32First(snap, &mut entry) != 0;
        while ok {
            if entry.th32OwnerProcessID == pid {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    if ResumeThread(thread) != u32::MAX {
                        resumed += 1;
                    }
                    CloseHandle(thread);
                }
            }
            ok = Thread32Next(snap, &mut entry) != 0;
        }
        CloseHandle(snap);
        if resumed == 0 {
            return Err(fail("resume", "no thread of the game could be resumed"));
        }
    }
    Ok(())
}
