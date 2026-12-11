//! Steam, through the game's own Steam API library: the game initialized it, the agent
//! only calls into it. Who this player is, rich presence so friends can join, the join
//! request a friend's invite delivers, and peer-to-peer messages
//! (ISteamNetworkingMessages, relayed by Steam: no ports to open).
//!
//! The game dispatches Steam callbacks itself (steamworks-rs, manual dispatch). The agent
//! sees them by swapping the game's import slot of `SteamAPI_ManualDispatch_GetNextCallback`
//! for [`next_callback`], which calls the real function and looks at what it returns; the
//! game gets every callback unchanged.
//!
//! Layouts and ids are from the Steamworks SDK headers (steam_api_internal.h,
//! isteamfriends.h, isteamnetworkingmessages.h, steamnetworkingtypes.h) and every
//! function used is exported by the game's own library (checked for build 25804425).

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::log;

/// The channel our messages use, on both sides.
const CHANNEL: i32 = 7;
/// k_nSteamNetworkingSend_Reliable | k_nSteamNetworkingSend_AutoRestartBrokenSession.
const SEND_FLAGS: i32 = 8 | 32;
/// GameRichPresenceJoinRequested_t (k_iSteamFriendsCallbacks + 37).
const CB_RICH_PRESENCE_JOIN: i32 = 337;
/// GameLobbyJoinRequested_t (k_iSteamFriendsCallbacks + 33).
const CB_LOBBY_JOIN: i32 = 333;
/// SteamNetworkingMessagesSessionRequest_t (k_iSteamNetworkingMessagesCallbacks + 1).
const CB_SESSION_REQUEST: i32 = 1251;
/// SteamNetworkingMessagesSessionFailed_t.
const CB_SESSION_FAILED: i32 = 1252;
/// k_EFriendRelationshipFriend.
const RELATIONSHIP_FRIEND: i32 = 3;
/// k_EResultOK.
const RESULT_OK: i32 = 1;
/// sizeof(SteamNetworkingIdentity).
const IDENTITY_SIZE: usize = 136;
/// Offset of `m_identityPeer` in SteamNetworkingMessage_t (after m_pData, m_cbSize, m_conn).
const MSG_PEER_IDENTITY: usize = 16;
/// Largest piece sent as one Steam message (Steam's limit for one reliable message is 512 KiB).
const FRAGMENT: usize = 400 * 1024;

#[repr(C)]
struct CallbackMsg {
    user: i32,
    id: i32,
    param: *const u8,
    size: i32,
}

#[repr(C, align(8))]
struct Identity([u8; IDENTITY_SIZE]);

type Iface = *mut c_void;

struct Api {
    user: unsafe extern "C" fn() -> Iface,
    get_steam_id: unsafe extern "C" fn(Iface) -> u64,
    friends: unsafe extern "C" fn() -> Iface,
    set_rich_presence: unsafe extern "C" fn(Iface, *const c_char, *const c_char) -> bool,
    persona_name: unsafe extern "C" fn(Iface) -> *const c_char,
    friend_persona_name: unsafe extern "C" fn(Iface, u64) -> *const c_char,
    friend_relationship: unsafe extern "C" fn(Iface, u64) -> i32,
    invite_dialog: unsafe extern "C" fn(Iface, *const c_char),
    messages: unsafe extern "C" fn() -> Iface,
    send: unsafe extern "C" fn(Iface, *const Identity, *const c_void, u32, i32, i32) -> i32,
    receive: unsafe extern "C" fn(Iface, i32, *mut *mut u8, i32) -> i32,
    accept: unsafe extern "C" fn(Iface, *const Identity) -> bool,
    release: unsafe extern "C" fn(*mut u8),
    identity_set: unsafe extern "C" fn(*mut Identity, u64),
    identity_get: unsafe extern "C" fn(*const u8) -> u64,
    apps: unsafe extern "C" fn() -> Iface,
    build_id: unsafe extern "C" fn(Iface) -> i32,
    utils: unsafe extern "C" fn() -> Iface,
    init_relay: unsafe extern "C" fn(Iface),
    steam_utils: unsafe extern "C" fn() -> Iface,
    overlay_enabled: unsafe extern "C" fn(Iface) -> bool,
    real_next_callback: usize,
    real_shutdown: usize,
}

// SAFETY: plain function pointers into the Steam API library, which is thread-safe for
// the interfaces used here.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

static API: OnceLock<Api> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
static REAL_NEXT_CALLBACK: AtomicUsize = AtomicUsize::new(0);
/// Steam calls of the agent are made one at a time.
static CALLS: Mutex<()> = Mutex::new(());
/// Partly received fragmented messages, per peer.
static PARTIAL: Mutex<Option<HashMap<u64, Vec<u8>>>> = Mutex::new(None);

#[cfg(unix)]
fn lookup(name: &str) -> usize {
    let lib = CString::new("libsteam_api.so").expect("no NUL");
    let sym = CString::new(name).expect("no NUL");
    // SAFETY: dlopen with RTLD_NOLOAD only returns a library that is already loaded.
    unsafe {
        let handle = libc::dlopen(lib.as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD);
        let p = libc::dlsym(if handle.is_null() { libc::RTLD_DEFAULT } else { handle }, sym.as_ptr());
        p as usize
    }
}

#[cfg(windows)]
fn lookup(name: &str) -> usize {
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }
    let dll: Vec<u16> = "steam_api64.dll".encode_utf16().chain(std::iter::once(0)).collect();
    let sym = CString::new(name).expect("no NUL");
    // SAFETY: the module handle is only used while the game keeps the library loaded.
    unsafe {
        let module = GetModuleHandleW(dll.as_ptr());
        if module.is_null() {
            return 0;
        }
        GetProcAddress(module, sym.as_ptr() as *const u8) as usize
    }
}

// The target of each transmute is the Api field the value is stored in (inferred).
#[allow(clippy::missing_transmute_annotations)]
fn resolve() -> Option<Api> {
    macro_rules! f {
        ($name:literal) => {{
            let p = lookup($name);
            if p == 0 {
                log::line(concat!("Steam: the game's Steam API has no ", $name));
                return None;
            }
            // SAFETY: the exported function's C signature (steam_api_flat.h) matches the
            // field it is stored in.
            unsafe { std::mem::transmute::<usize, _>(p) }
        }};
    }
    Some(Api {
        user: f!("SteamAPI_SteamUser_v023"),
        get_steam_id: f!("SteamAPI_ISteamUser_GetSteamID"),
        friends: f!("SteamAPI_SteamFriends_v017"),
        set_rich_presence: f!("SteamAPI_ISteamFriends_SetRichPresence"),
        persona_name: f!("SteamAPI_ISteamFriends_GetPersonaName"),
        friend_persona_name: f!("SteamAPI_ISteamFriends_GetFriendPersonaName"),
        friend_relationship: f!("SteamAPI_ISteamFriends_GetFriendRelationship"),
        invite_dialog: f!("SteamAPI_ISteamFriends_ActivateGameOverlayInviteDialogConnectString"),
        messages: f!("SteamAPI_SteamNetworkingMessages_SteamAPI_v002"),
        send: f!("SteamAPI_ISteamNetworkingMessages_SendMessageToUser"),
        receive: f!("SteamAPI_ISteamNetworkingMessages_ReceiveMessagesOnChannel"),
        accept: f!("SteamAPI_ISteamNetworkingMessages_AcceptSessionWithUser"),
        release: f!("SteamAPI_SteamNetworkingMessage_t_Release"),
        identity_set: f!("SteamAPI_SteamNetworkingIdentity_SetSteamID64"),
        identity_get: f!("SteamAPI_SteamNetworkingIdentity_GetSteamID64"),
        apps: f!("SteamAPI_SteamApps_v008"),
        build_id: f!("SteamAPI_ISteamApps_GetAppBuildId"),
        utils: f!("SteamAPI_SteamNetworkingUtils_SteamAPI_v004"),
        init_relay: f!("SteamAPI_ISteamNetworkingUtils_InitRelayNetworkAccess"),
        steam_utils: f!("SteamAPI_SteamUtils_v010"),
        overlay_enabled: f!("SteamAPI_ISteamUtils_IsOverlayEnabled"),
        real_next_callback: lookup(tgcoop_core::analysis::STEAM_CALLBACK_IMPORT),
        real_shutdown: lookup(SHUTDOWN_IMPORT),
    })
}

fn api() -> Option<&'static Api> {
    if READY.load(Ordering::Acquire) { API.get() } else { None }
}

/// Called every frame on the game's main loop until it returns true: once the game has
/// initialized Steam, resolves the API, starts watching callbacks through `slot` (the
/// game's import slot, run-time address) and opens the relay network.
pub(crate) fn try_init(slot: Option<usize>) -> bool {
    if READY.load(Ordering::Acquire) {
        return true;
    }
    let Some(api) = API.get().or_else(|| resolve().and_then(|a| API.set(a).ok()).and_then(|_| API.get())) else {
        return false;
    };
    // SAFETY: SteamUser() returns null until SteamAPI_Init has run.
    let user = unsafe { (api.user)() };
    if user.is_null() {
        return false;
    }
    match slot {
        Some(slot) => watch_callbacks(api, slot),
        None => log::line("Steam: no import slot for callbacks: invites cannot be received (join by id still works)"),
    }
    guard_shutdown(api);
    // SAFETY: interfaces are ready (SteamUser is).
    unsafe { (api.init_relay)((api.utils)()) };
    READY.store(true, Ordering::Release);
    log::line(&format!(
        "Steam ready: player {} ({}), game build {:?}",
        my_id(),
        my_name(),
        build_id()
    ));
    true
}

fn watch_callbacks(api: &Api, slot: usize) {
    if api.real_next_callback == 0 {
        return log::line("Steam: SteamAPI_ManualDispatch_GetNextCallback not found");
    }
    // SAFETY: `slot` is the game's import slot (resolved from its import tables, plus the
    // load bias); it holds the real function's address once the loader bound it.
    let current = unsafe { (slot as *const usize).read_volatile() };
    if current != api.real_next_callback {
        return log::line(&format!(
            "Steam: the import slot holds {current:#x}, not the Steam API function {:#x}: not touched",
            api.real_next_callback
        ));
    }
    REAL_NEXT_CALLBACK.store(api.real_next_callback, Ordering::SeqCst);
    // SAFETY: same signature; the swap is one aligned store.
    match unsafe { tgcoop_hook::swap_import(slot, next_callback as unsafe extern "C" fn(i32, *mut CallbackMsg) -> bool as usize) } {
        Ok(_) => log::line("Steam: watching the game's Steam callbacks (invites, session requests)"),
        Err(e) => log::line(&format!("Steam: could not watch callbacks: {e}")),
    }
}

/// The Steam API function the game calls when it quits.
pub const SHUTDOWN_IMPORT: &str = "SteamAPI_Shutdown";
static SHUTDOWN_SLOT: AtomicUsize = AtomicUsize::new(0);
static REAL_SHUTDOWN: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn set_shutdown_slot(slot: Option<usize>) {
    SHUTDOWN_SLOT.store(slot.unwrap_or(0), Ordering::SeqCst);
}

/// The agent's threads call Steam (its network loop every few milliseconds); once the game
/// has shut Steam down such a call can bring the process down on its way out (a crash
/// after "Shutdown complete", 2026-12-10). The game's import of SteamAPI_Shutdown is
/// pointed at [`shutdown_guard`], which stops the agent's Steam use first.
fn guard_shutdown(api: &Api) {
    let slot = SHUTDOWN_SLOT.load(Ordering::SeqCst);
    if slot == 0 || api.real_shutdown == 0 {
        return log::line("Steam: SteamAPI_Shutdown is not guarded (no import slot)");
    }
    // SAFETY: the game's import slot for SteamAPI_Shutdown (from its import tables plus the
    // load bias), bound by the loader.
    let current = unsafe { (slot as *const usize).read_volatile() };
    if current != api.real_shutdown {
        return log::line(&format!("Steam: the SteamAPI_Shutdown slot holds {current:#x}, not the API function: not touched"));
    }
    REAL_SHUTDOWN.store(api.real_shutdown, Ordering::SeqCst);
    // SAFETY: same signature (no arguments, no result); one aligned store.
    if let Err(e) = unsafe { tgcoop_hook::swap_import(slot, shutdown_guard as unsafe extern "C" fn() as usize) } {
        log::line(&format!("Steam: could not guard SteamAPI_Shutdown: {e}"));
    }
}

/// Stands in for `SteamAPI_Shutdown()`: the agent stops calling Steam (and waits for a call
/// in flight), then Steam shuts down.
unsafe extern "C" fn shutdown_guard() {
    READY.store(false, Ordering::Release);
    drop(CALLS.lock());
    let real = REAL_SHUTDOWN.load(Ordering::SeqCst);
    if real != 0 {
        // SAFETY: the Steam API function the slot pointed to.
        let real: unsafe extern "C" fn() = unsafe { std::mem::transmute(real) };
        unsafe { real() };
    }
}

/// Stands in for `SteamAPI_ManualDispatch_GetNextCallback(HSteamPipe, CallbackMsg_t*)`.
unsafe extern "C" fn next_callback(pipe: i32, msg: *mut CallbackMsg) -> bool {
    // SAFETY: REAL_NEXT_CALLBACK holds the Steam API function this slot pointed to.
    let real: unsafe extern "C" fn(i32, *mut CallbackMsg) -> bool =
        unsafe { std::mem::transmute(REAL_NEXT_CALLBACK.load(Ordering::SeqCst)) };
    // SAFETY: forwarded unchanged.
    let got = unsafe { real(pipe, msg) };
    if got && !msg.is_null() {
        // SAFETY: Steam filled `msg` with a valid callback; it stays valid until the game
        // frees it after this returns.
        let (id, param, size) = unsafe { ((*msg).id, (*msg).param, (*msg).size) };
        let _ = std::panic::catch_unwind(|| on_callback(id, param, size));
    }
    got
}

fn on_callback(id: i32, param: *const u8, size: i32) {
    if param.is_null() {
        return;
    }
    match id {
        CB_RICH_PRESENCE_JOIN if size > 8 => {
            // { CSteamID m_steamIDFriend; char m_rgchConnect[256]; }
            // SAFETY: Steam's struct of `size` bytes; the string is NUL-terminated within it.
            let (friend, connect) = unsafe {
                let friend = (param as *const u64).read_unaligned();
                let bytes = std::slice::from_raw_parts(param.add(8), (size as usize - 8).min(256));
                let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                (friend, String::from_utf8_lossy(&bytes[..end]).into_owned())
            };
            log::line(&format!("Steam: join request (friend {friend}, connect {connect:?})"));
            match parse_connect(&connect) {
                Some(host) => crate::net::join_steam(host),
                None => log::line("Steam: the join request is not a TinyGladeCoop invite (the host runs no mod?)"),
            }
        }
        CB_LOBBY_JOIN => log::line("Steam: a lobby invite was accepted; TinyGladeCoop uses game invites, not lobbies"),
        CB_SESSION_REQUEST if size as usize >= IDENTITY_SIZE => {
            let Some(api) = api() else { return };
            // SAFETY: the callback is a SteamNetworkingIdentity.
            let peer = unsafe { (api.identity_get)(param) };
            let wanted = crate::net::accepts_peer(peer) || is_friend(peer) || crate::net::invite_window_open();
            log::line(&format!("Steam: {} wants to talk (friend: {}); {}", peer, is_friend(peer), if wanted { "accepted" } else { "ignored" }));
            if wanted {
                let id = identity(api, peer);
                let _g = CALLS.lock().unwrap();
                // SAFETY: valid identity, interface ready.
                unsafe { (api.accept)((api.messages)(), &id) };
            }
        }
        CB_SESSION_FAILED if size as usize >= IDENTITY_SIZE => {
            // SteamNetworkingMessagesSessionFailed_t { SteamNetConnectionInfo_t m_info }, which
            // starts with the remote's SteamNetworkingIdentity.
            let Some(api) = api() else { return };
            // SAFETY: the callback starts with a SteamNetworkingIdentity.
            let peer = unsafe { (api.identity_get)(param) };
            log::line(&format!("Steam: the peer-to-peer session with {peer} failed (they left or cannot be reached)"));
            if peer != 0 {
                crate::net::peer_lost(peer);
            }
        }
        _ => {}
    }
}

/// The host's Steam id in a connect string `+tgcoop_join <id>`.
/// The host an invite's `connect` value names (`tgcoop_core::steam::connect`).
pub fn parse_connect(connect: &str) -> Option<u64> {
    tgcoop_core::steam::connect::host(connect)
}

fn identity(api: &Api, peer: u64) -> Identity {
    let mut id = Identity([0; IDENTITY_SIZE]);
    // SAFETY: the SDK's own setter on a zeroed SteamNetworkingIdentity.
    unsafe { (api.identity_set)(&mut id, peer) };
    id
}

fn c_string(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: Steam returns NUL-terminated UTF-8 strings it owns.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

pub fn ready() -> bool {
    api().is_some()
}

pub fn my_id() -> u64 {
    // SAFETY: ready.
    api().map_or(0, |a| unsafe { (a.get_steam_id)((a.user)()) })
}

pub fn my_name() -> String {
    // SAFETY: ready.
    api().map_or_else(String::new, |a| c_string(unsafe { (a.persona_name)((a.friends)()) }))
}

pub fn friend_name(id: u64) -> String {
    // SAFETY: ready.
    api().map_or_else(|| id.to_string(), |a| c_string(unsafe { (a.friend_persona_name)((a.friends)(), id) }))
}

pub fn is_friend(id: u64) -> bool {
    // SAFETY: ready.
    api().is_some_and(|a| unsafe { (a.friend_relationship)((a.friends)(), id) } == RELATIONSHIP_FRIEND)
}

/// Steam's build id of the installed game (the same on every platform for one release).
pub fn build_id() -> Option<i32> {
    // SAFETY: ready.
    api().map(|a| unsafe { (a.build_id)((a.apps)()) }).filter(|&b| b > 0)
}

/// Friends can join this game (`true`) or not.
pub fn set_joinable(on: bool) {
    set_connect(on.then(my_id));
}

/// The rich-presence `connect` friends join through: this game's own (it hosts), the host
/// this game plays with (friends join the whole session), or none.
pub fn set_connect(host: Option<u64>) {
    let on = host.is_some();
    let Some(a) = api() else { return };
    let value = match host {
        Some(h) => tgcoop_core::steam::connect::value(h),
        None => String::new(),
    };
    let key = CString::new("connect").expect("no NUL");
    let value = CString::new(value).expect("no NUL");
    let status_key = CString::new("status").expect("no NUL");
    let status = CString::new(if on { "TinyGladeCoop: join me" } else { "" }).expect("no NUL");
    let _g = CALLS.lock().unwrap();
    // SAFETY: ready; Steam copies the strings.
    unsafe {
        (a.set_rich_presence)((a.friends)(), key.as_ptr(), value.as_ptr());
        (a.set_rich_presence)((a.friends)(), status_key.as_ptr(), status.as_ptr());
    }
}

/// Opens the Steam overlay's invite dialog with this game's connect string; without the
/// overlay, Steam's friends list (inviting from there works too).
/// Where a player invites friends from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InviteWay {
    /// Steam's invite dialog over the game.
    Overlay,
    /// The friends list of the Steam client (right-click a friend, Invite to game), and why
    /// the overlay is not used.
    FriendsList(String),
}

pub fn invite_way() -> Result<InviteWay, String> {
    let a = api().ok_or("Steam is not ready")?;
    if let Some(why) = overlay_gets_no_input() {
        return Ok(InviteWay::FriendsList(why));
    }
    // SAFETY: ready.
    if !unsafe { (a.overlay_enabled)((a.steam_utils)()) } {
        return Ok(InviteWay::FriendsList("the Steam overlay is off".into()));
    }
    Ok(InviteWay::Overlay)
}

pub fn open_invite_dialog() -> Result<(), String> {
    open_invite_dialog_for(my_id())
}

/// Steam's invite dialog for an invite into `host`'s game (this one, or the session's host).
pub fn open_invite_dialog_for(host: u64) -> Result<(), String> {
    match invite_way()? {
        InviteWay::Overlay => {
            let a = api().ok_or("Steam is not ready")?;
            let connect = CString::new(tgcoop_core::steam::connect::value(host)).expect("no NUL");
            // SAFETY: ready.
            unsafe { (a.invite_dialog)((a.friends)(), connect.as_ptr()) };
            Ok(())
        }
        InviteWay::FriendsList(why) => {
            log::line(&format!("{why}: opening Steam's friends list instead"));
            open_url("steam://open/friends")
        }
    }
}

/// Why the Steam overlay could not be used in this game, if it could not. On Linux the
/// overlay reads the mouse and keyboard through Xlib only: over Wayland it shows but cannot
/// be clicked or closed, and the player is stuck in it (seen 2026-12-10).
fn overlay_gets_no_input() -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    match crate::input::video_driver().as_deref() {
        Some("x11") => None,
        Some(other) => Some(format!("the game draws through {other}, where the Steam overlay gets no mouse or keyboard")),
        None => Some("the game's window system is unknown".into()),
    }
}

fn open_url(url: &str) -> Result<(), String> {
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/c", "start", "", url]);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    // The game's LD_PRELOAD (this agent, the overlay) is not for the URL handler.
    cmd.env_remove("LD_PRELOAD")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd.spawn().map(|_| ()).map_err(|e| format!("{url}: {e}"))
}

/// Sends one message (any size: split into fragments under Steam's limit).
pub fn send(peer: u64, bytes: &[u8]) -> Result<(), String> {
    let a = api().ok_or("Steam is not ready")?;
    let id = identity(a, peer);
    let pieces: Vec<&[u8]> = if bytes.len() <= FRAGMENT { vec![bytes] } else { bytes.chunks(FRAGMENT).collect() };
    let last = pieces.len() - 1;
    let _g = CALLS.lock().unwrap();
    for (i, piece) in pieces.iter().enumerate() {
        // Header byte: 0 whole message, 1 fragment with more to come, 2 last fragment.
        let head = if last == 0 { 0u8 } else if i < last { 1 } else { 2 };
        let mut buf = Vec::with_capacity(piece.len() + 1);
        buf.push(head);
        buf.extend_from_slice(piece);
        // SAFETY: ready; Steam copies the buffer.
        let r = unsafe { (a.send)((a.messages)(), &id, buf.as_ptr() as *const c_void, buf.len() as u32, SEND_FLAGS, CHANNEL) };
        if r != RESULT_OK {
            return Err(format!("Steam refused to send (EResult {r})"));
        }
    }
    Ok(())
}

/// Every complete message received since the last call: (sender, bytes).
pub fn receive() -> Vec<(u64, Vec<u8>)> {
    let Some(a) = api() else { return Vec::new() };
    let mut out = Vec::new();
    let mut raw: [*mut u8; 32] = [std::ptr::null_mut(); 32];
    loop {
        let n = {
            let _g = CALLS.lock().unwrap();
            // SAFETY: ready; Steam fills up to 32 message pointers we must release.
            unsafe { (a.receive)((a.messages)(), CHANNEL, raw.as_mut_ptr(), raw.len() as i32) }
        };
        if n <= 0 {
            break;
        }
        for &m in &raw[..n as usize] {
            // SAFETY: a SteamNetworkingMessage_t: m_pData @0, m_cbSize @8, m_identityPeer @16.
            let (peer, data) = unsafe {
                let data = (m as *const *const u8).read();
                let size = (m.add(8) as *const i32).read();
                let peer = (a.identity_get)(m.add(MSG_PEER_IDENTITY));
                (peer, std::slice::from_raw_parts(data, size.max(0) as usize).to_vec())
            };
            // SAFETY: each received message is released exactly once.
            unsafe { (a.release)(m) };
            if let Some(whole) = reassemble(peer, &data) {
                out.push((peer, whole));
            }
        }
        if (n as usize) < raw.len() {
            break;
        }
    }
    out
}

fn reassemble(peer: u64, data: &[u8]) -> Option<Vec<u8>> {
    let (&head, body) = data.split_first()?;
    match head {
        0 => Some(body.to_vec()),
        1 | 2 => {
            let mut g = PARTIAL.lock().unwrap();
            let buf = g.get_or_insert_with(HashMap::new).entry(peer).or_default();
            buf.extend_from_slice(body);
            if head == 2 { g.as_mut().and_then(|m| m.remove(&peer)) } else { None }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_strings_name_the_host() {
        assert_eq!(parse_connect("+tgcoop_join 76561198000000001"), Some(76561198000000001));
        assert_eq!(parse_connect("  +tgcoop_join 76561198000000001  "), Some(76561198000000001));
        assert_eq!(parse_connect("+connect_lobby 123"), None, "another game's invite");
        assert_eq!(parse_connect("+tgcoop_join"), None);
        assert_eq!(parse_connect("+tgcoop_join 0"), None);
    }

    #[test]
    fn fragments_are_put_back_together_in_order() {
        assert_eq!(reassemble(1, &[0, b'a', b'b']), Some(b"ab".to_vec()), "a whole message");
        assert_eq!(reassemble(2, &[1, b'x']), None);
        assert_eq!(reassemble(3, &[1, b'p']), None, "another peer's fragments stay apart");
        assert_eq!(reassemble(2, &[1, b'y']), None);
        assert_eq!(reassemble(2, &[2, b'z']), Some(b"xyz".to_vec()));
        assert_eq!(reassemble(3, &[2, b'q']), Some(b"pq".to_vec()));
        assert_eq!(reassemble(4, &[]), None, "empty");
    }
}
