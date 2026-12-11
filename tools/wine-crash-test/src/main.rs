// Loads the agent DLL as the game would, then faults: the agent's crash logger must log it.
use std::ffi::c_void;
extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(m: *mut c_void, name: *const u8) -> *mut c_void;
}
fn main() {
    let dll: Vec<u16> = std::env::args().nth(1).unwrap().encode_utf16().chain([0]).collect();
    unsafe {
        let m = LoadLibraryW(dll.as_ptr());
        assert!(!m.is_null(), "LoadLibrary failed");
        let f = GetProcAddress(m, b"tgcoop_start\0".as_ptr());
        assert!(!f.is_null(), "no tgcoop_start");
        let start: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(f);
        println!("tgcoop_start returned {}", start(std::ptr::null_mut()));
        inner();
    }
}
#[inline(never)]
fn inner() {
    let p = std::hint::black_box(0x10usize) as *mut u32;
    unsafe { p.write_volatile(7) };
}
