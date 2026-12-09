//! Platform adapter: executable memory near an address, and writing code.

#[cfg(unix)]
mod imp {
    use std::ptr;

    fn page_size() -> usize {
        // SAFETY: sysconf has no preconditions.
        unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize }
    }

    /// Maps `size` writable bytes within ±2 GiB of `near`, trying addresses outward from
    /// it. Returns the address.
    pub fn alloc_near(near: usize, size: usize) -> Option<usize> {
        const STEP: usize = 1 << 16;
        const RANGE: usize = (1 << 31) - (1 << 20);
        let page = page_size();
        let size = size.div_ceil(page) * page;
        let base = near & !(STEP - 1);
        for i in 1..(RANGE / STEP) {
            for candidate in [base.checked_sub(i * STEP), base.checked_add(i * STEP)].into_iter().flatten() {
                // SAFETY: MAP_FIXED_NOREPLACE never replaces an existing mapping.
                let p = unsafe {
                    libc::mmap(
                        candidate as *mut libc::c_void,
                        size,
                        libc::PROT_READ | libc::PROT_WRITE,
                        libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
                        -1,
                        0,
                    )
                };
                if p != libc::MAP_FAILED {
                    let p = p as usize;
                    if p.abs_diff(near) < RANGE {
                        return Some(p);
                    }
                    // Old kernels ignore MAP_FIXED_NOREPLACE and may map elsewhere.
                    // SAFETY: unmapping what was just mapped.
                    unsafe { libc::munmap(p as *mut libc::c_void, size) };
                }
            }
        }
        None
    }

    pub fn make_executable(addr: usize, size: usize) -> Result<(), ()> {
        // SAFETY: addr/size describe a mapping made by alloc_near.
        let r = unsafe { libc::mprotect(addr as *mut libc::c_void, size, libc::PROT_READ | libc::PROT_EXEC) };
        if r == 0 { Ok(()) } else { Err(()) }
    }

    /// Writes into code pages: makes them writable for the copy, then read+execute.
    ///
    /// # Safety
    /// `addr..addr+bytes.len()` must be mapped code no thread is executing.
    pub unsafe fn write_code(addr: usize, bytes: &[u8]) -> Result<(), ()> {
        let page = page_size();
        let start = addr & !(page - 1);
        let len = (addr + bytes.len()).div_ceil(page) * page - start;
        let rwx = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
        // SAFETY: forwarded from the caller.
        unsafe {
            if libc::mprotect(start as *mut libc::c_void, len, rwx) != 0 {
                return Err(());
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len());
            if libc::mprotect(start as *mut libc::c_void, len, libc::PROT_READ | libc::PROT_EXEC) != 0 {
                return Err(());
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
mod imp {
    use std::ptr;
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_READWRITE, VirtualAlloc, VirtualProtect, VirtualQuery,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// Allocation granularity on Windows.
    const GRANULARITY: usize = 1 << 16;
    const RANGE: usize = (1 << 31) - (1 << 20);

    pub fn alloc_near(near: usize, size: usize) -> Option<usize> {
        let lo = near.saturating_sub(RANGE);
        let hi = near.saturating_add(RANGE);
        // Walk the address space upward from `lo` looking for a free region.
        let mut addr = lo.max(GRANULARITY) & !(GRANULARITY - 1);
        while addr < hi {
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: VirtualQuery only reads the process's address map.
            let n = unsafe { VirtualQuery(addr as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
            if n == 0 {
                break;
            }
            let region_end = info.BaseAddress as usize + info.RegionSize;
            if info.State == MEM_FREE {
                let candidate = (info.BaseAddress as usize).next_multiple_of(GRANULARITY);
                if candidate + size <= region_end && candidate.abs_diff(near) < RANGE {
                    // SAFETY: reserving and committing free address space.
                    let p = unsafe { VirtualAlloc(candidate as *const _, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
                    if !p.is_null() {
                        return Some(p as usize);
                    }
                }
            }
            addr = region_end.next_multiple_of(GRANULARITY);
        }
        None
    }

    pub fn make_executable(addr: usize, size: usize) -> Result<(), ()> {
        let mut old = 0;
        // SAFETY: addr/size describe an allocation made by alloc_near.
        let ok = unsafe { VirtualProtect(addr as *const _, size, PAGE_EXECUTE_READ, &mut old) };
        if ok != 0 { Ok(()) } else { Err(()) }
    }

    /// # Safety
    /// `addr..addr+bytes.len()` must be mapped code no thread is executing.
    pub unsafe fn write_code(addr: usize, bytes: &[u8]) -> Result<(), ()> {
        let mut old = 0;
        // SAFETY: forwarded from the caller.
        unsafe {
            if VirtualProtect(addr as *const _, bytes.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                return Err(());
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len());
            let mut ignored = 0;
            VirtualProtect(addr as *const _, bytes.len(), old, &mut ignored);
            FlushInstructionCache(GetCurrentProcess(), addr as *const _, bytes.len());
        }
        Ok(())
    }
}

pub use imp::{alloc_near, make_executable, write_code};
