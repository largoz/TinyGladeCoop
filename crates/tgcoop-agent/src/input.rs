//! The game's SDL2 library: which window system it draws through, and test input.
//!
//! Test input is keyboard and mouse events put into the game's SDL event queue
//! (`SDL_PushEvent`), for tests that must press keys or click the game's own UI without a
//! real keyboard or mouse. Only the control channel uses it.
//!
//! Event layouts from SDL2's headers (SDL_events.h, SDL_keyboard.h): every event is a
//! 56-byte union; keyboard {type, timestamp, windowID, state, repeat, pad, pad,
//! keysym {scancode, sym, mod, unused}}; mouse motion {type, timestamp, windowID, which,
//! state, x, y, xrel, yrel}; mouse button {type, timestamp, windowID, which, button,
//! state, clicks, pad, x, y}.

use std::ffi::{CString, c_void};

const SDL_KEYDOWN: u32 = 0x300;
const SDL_KEYUP: u32 = 0x301;
const SDL_MOUSEMOTION: u32 = 0x400;
const SDL_MOUSEBUTTONDOWN: u32 = 0x401;
const SDL_MOUSEBUTTONUP: u32 = 0x402;
const SDL_BUTTON_LEFT: u8 = 1;
const SDL_BUTTON_RIGHT: u8 = 3;

#[repr(C, align(8))]
struct Event([u8; 56]);

impl Event {
    fn new(kind: u32, window: u32) -> Self {
        let mut e = Event([0; 56]);
        e.put_u32(0, kind);
        e.put_u32(8, window);
        e
    }
    fn put_u32(&mut self, at: usize, v: u32) {
        self.0[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
}

struct Sdl {
    push: unsafe extern "C" fn(*mut Event) -> i32,
    keyboard_focus: unsafe extern "C" fn() -> *mut c_void,
    window_id: unsafe extern "C" fn(*mut c_void) -> u32,
    window_from_id: unsafe extern "C" fn(u32) -> *mut c_void,
}

fn lookup(name: &str) -> usize {
    let sym = CString::new(name).expect("no NUL");
    #[cfg(unix)]
    // SAFETY: dlsym over libraries the process already loaded (RTLD_NOLOAD loads nothing).
    // The game opens SDL2 with RTLD_LOCAL, so it is looked up by its library name too.
    unsafe {
        let global = libc::dlsym(libc::RTLD_DEFAULT, sym.as_ptr()) as usize;
        if global != 0 {
            return global;
        }
        for lib in ["libSDL2-2.0.so.0", "libSDL2-2.0.so", "libSDL2.so"] {
            let name = CString::new(lib).expect("no NUL");
            let h = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD);
            if !h.is_null() {
                let p = libc::dlsym(h, sym.as_ptr()) as usize;
                libc::dlclose(h);
                if p != 0 {
                    return p;
                }
            }
        }
        0
    }
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn GetModuleHandleW(name: *const u16) -> *mut c_void;
            fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
        }
        let dll: Vec<u16> = "SDL2.dll".encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: only reads the export table of a library the game loaded.
        unsafe {
            let m = GetModuleHandleW(dll.as_ptr());
            if m.is_null() { 0 } else { GetProcAddress(m, sym.as_ptr() as *const u8) as usize }
        }
    }
}

fn sdl() -> Result<Sdl, String> {
    let get = |n: &str| match lookup(n) {
        0 => Err(format!("the game's SDL has no {n}")),
        p => Ok(p),
    };
    // SAFETY: SDL2's exported functions with these C signatures.
    unsafe {
        Ok(Sdl {
            push: std::mem::transmute::<usize, unsafe extern "C" fn(*mut Event) -> i32>(get("SDL_PushEvent")?),
            keyboard_focus: std::mem::transmute::<usize, unsafe extern "C" fn() -> *mut c_void>(get("SDL_GetKeyboardFocus")?),
            window_id: std::mem::transmute::<usize, unsafe extern "C" fn(*mut c_void) -> u32>(get("SDL_GetWindowID")?),
            window_from_id: std::mem::transmute::<usize, unsafe extern "C" fn(u32) -> *mut c_void>(get("SDL_GetWindowFromID")?),
        })
    }
}

/// The player holds Tab in the game's window (the player list), without Shift (Shift+Tab
/// opens Steam's overlay). Synthetic test key events do not reach this state (see
/// `overlay::forced`).
pub fn tab_held() -> bool {
    #[cfg(unix)]
    {
        const SDL_SCANCODE_TAB: usize = 43;
        const SDL_SCANCODE_LSHIFT: usize = 225;
        const SDL_SCANCODE_RSHIFT: usize = 229;
        static F: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let f = *F.get_or_init(|| lookup("SDL_GetKeyboardState"));
        if f == 0 {
            return false;
        }
        // SAFETY: SDL2's `const Uint8 *SDL_GetKeyboardState(int *numkeys)`: SDL's own array of
        // numkeys entries, indexed by scancode.
        unsafe {
            let f = std::mem::transmute::<usize, unsafe extern "C" fn(*mut i32) -> *const u8>(f);
            let mut n = 0i32;
            let keys = f(&mut n);
            if keys.is_null() || (n as usize) <= SDL_SCANCODE_RSHIFT {
                return false;
            }
            let down = |code: usize| *keys.add(code) != 0;
            down(SDL_SCANCODE_TAB) && !down(SDL_SCANCODE_LSHIFT) && !down(SDL_SCANCODE_RSHIFT)
        }
    }
    #[cfg(windows)]
    {
        const VK_TAB: i32 = 0x09;
        const VK_SHIFT: i32 = 0x10;
        unsafe extern "system" {
            fn GetAsyncKeyState(key: i32) -> i16;
            fn GetForegroundWindow() -> *mut c_void;
            fn GetWindowThreadProcessId(window: *mut c_void, pid: *mut u32) -> u32;
        }
        // SAFETY: plain Win32 calls; only the game's own window counts.
        unsafe {
            let window = GetForegroundWindow();
            let mut pid = 0u32;
            if window.is_null() || GetWindowThreadProcessId(window, &mut pid) == 0 || pid != std::process::id() {
                return false;
            }
            let down = |key: i32| (GetAsyncKeyState(key) as u16) & 0x8000 != 0;
            down(VK_TAB) && !down(VK_SHIFT)
        }
    }
}

/// The player holds the left mouse button now (dragging something, or a click in progress);
/// None when the game's SDL is not found.
pub fn left_button_held() -> Option<bool> {
    static F: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let f = *F.get_or_init(|| lookup("SDL_GetMouseState"));
    if f == 0 {
        return None;
    }
    // SAFETY: SDL2's `Uint32 SDL_GetMouseState(int *x, int *y)`; NULL pointers are allowed.
    // It reads SDL's own copy of the button state (no event processing).
    let buttons = unsafe {
        let f = std::mem::transmute::<usize, unsafe extern "C" fn(*mut i32, *mut i32) -> u32>(f);
        f(std::ptr::null_mut(), std::ptr::null_mut())
    };
    Some(buttons & 1 != 0) // SDL_BUTTON_LMASK
}

/// The window system the game's SDL draws through ("x11", "wayland", "windows"), once its
/// video system is up; None before that or when the game's SDL is not found.
pub fn video_driver() -> Option<String> {
    let f = lookup("SDL_GetCurrentVideoDriver");
    if f == 0 {
        return None;
    }
    // SAFETY: SDL2's `const char *SDL_GetCurrentVideoDriver(void)`: NULL, or a static name.
    unsafe {
        let f = std::mem::transmute::<usize, unsafe extern "C" fn() -> *const std::ffi::c_char>(f);
        let name = f();
        (!name.is_null()).then(|| std::ffi::CStr::from_ptr(name).to_string_lossy().into_owned())
    }
}

/// The game's window: the one with keyboard focus, else the first that exists.
fn window(s: &Sdl) -> Result<u32, String> {
    // SAFETY: SDL calls with no arguments or SDL's own window pointers.
    unsafe {
        let focus = (s.keyboard_focus)();
        if !focus.is_null() {
            return Ok((s.window_id)(focus));
        }
        (1..64).find(|&id| !(s.window_from_id)(id).is_null()).ok_or_else(|| "no SDL window".into())
    }
}

/// Time between the events of one key press or click: the UI sees them in different frames.
const STEP: std::time::Duration = std::time::Duration::from_millis(100);

fn push(s: &Sdl, mut e: Event) -> Result<(), String> {
    // SAFETY: a complete SDL_Event; SDL copies it.
    match unsafe { (s.push)(&mut e) } {
        1 => Ok(()),
        r => Err(format!("SDL_PushEvent returned {r}")),
    }
}

/// Presses and releases a key. Names: escape, z (the game's undo), x (its redo).
pub fn key_tap(name: &str) -> Result<(), String> {
    let (scancode, sym) = match name {
        "escape" => (41u32, 27u32),
        "z" => (29, 122),
        "x" => (27, 120),
        other => return Err(format!("unknown key {other:?} (known: escape, z, x)")),
    };
    let s = sdl()?;
    let w = window(&s)?;
    for (kind, state) in [(SDL_KEYDOWN, 1u8), (SDL_KEYUP, 0u8)] {
        let mut e = Event::new(kind, w);
        e.0[12] = state;
        e.put_u32(16, scancode);
        e.put_u32(20, sym);
        push(&s, e)?;
        std::thread::sleep(STEP);
    }
    Ok(())
}

fn motion(s: &Sdl, w: u32, (x, y): (i32, i32), (dx, dy): (i32, i32), left_down: bool) -> Result<(), String> {
    let mut e = Event::new(SDL_MOUSEMOTION, w);
    e.put_u32(16, u32::from(left_down)); // state: SDL_BUTTON_LMASK while the button is down
    e.put_u32(20, x as u32);
    e.put_u32(24, y as u32);
    e.put_u32(28, dx as u32);
    e.put_u32(32, dy as u32);
    push(s, e)
}

fn button(s: &Sdl, w: u32, (x, y): (i32, i32), down: bool) -> Result<(), String> {
    button_of(s, w, (x, y), down, SDL_BUTTON_LEFT)
}

fn button_of(s: &Sdl, w: u32, (x, y): (i32, i32), down: bool, which: u8) -> Result<(), String> {
    let mut e = Event::new(if down { SDL_MOUSEBUTTONDOWN } else { SDL_MOUSEBUTTONUP }, w);
    e.0[16] = which;
    e.0[17] = u8::from(down);
    e.0[18] = 1;
    e.put_u32(20, x as u32);
    e.put_u32(24, y as u32);
    push(s, e)
}

/// Moves the mouse to (x, y) in the window and clicks the left (or right) button there.
pub fn click(x: i32, y: i32, right: bool) -> Result<(), String> {
    let s = sdl()?;
    let w = window(&s)?;
    motion(&s, w, (x, y), (0, 0), false)?;
    std::thread::sleep(STEP);
    let which = if right { SDL_BUTTON_RIGHT } else { SDL_BUTTON_LEFT };
    for down in [true, false] {
        button_of(&s, w, (x, y), down, which)?;
        std::thread::sleep(STEP);
    }
    Ok(())
}

/// Moves the mouse to (x, y) in small steps from where it last was, without a button.
pub fn hover(x: i32, y: i32) -> Result<(), String> {
    let s = sdl()?;
    let w = window(&s)?;
    for i in 1..=10 {
        let at = (x - 10 + i, y);
        motion(&s, w, at, (1, 0), false)?;
        std::thread::sleep(STEP / 2);
    }
    Ok(())
}

/// Presses the left button at `from`, moves to `to` in small steps, releases it there.
/// A drag with the left button from `from` to `to`; the button is held `hold` longer at the end.
pub fn drag(from: (i32, i32), to: (i32, i32), hold: std::time::Duration) -> Result<(), String> {
    const STEPS: i32 = 20;
    let s = sdl()?;
    let w = window(&s)?;
    motion(&s, w, from, (0, 0), false)?;
    std::thread::sleep(STEP);
    button(&s, w, from, true)?;
    std::thread::sleep(STEP);
    let mut last = from;
    for i in 1..=STEPS {
        let at = (from.0 + (to.0 - from.0) * i / STEPS, from.1 + (to.1 - from.1) * i / STEPS);
        motion(&s, w, at, (at.0 - last.0, at.1 - last.1), true)?;
        last = at;
        std::thread::sleep(STEP / 2);
    }
    std::thread::sleep(STEP + hold);
    button(&s, w, to, false)?;
    std::thread::sleep(STEP);
    Ok(())
}
