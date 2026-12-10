//! The game's glade folders: which glade this game has open, the files a joining player
//! gets, and installing a copy received from the host.
//!
//! Layout (both platforms): `<root>/saves/<uuid>/` holds `history.json`, `meta.json`,
//! `screenshot.jpg`, `loading_background.jpg` and `snapshots/`; while a glade is open the
//! game holds `<root>/tmp/session-locks/<uuid>.lock` open. `<root>` is
//! `~/.local/share/Tiny Glade/Steam/<steam id>` on Linux and
//! `%USERPROFILE%\Saved Games\Tiny Glade\Steam\<steam id>` on Windows.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::log;

/// The glade this game has open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenGlade {
    /// `.../Tiny Glade/Steam/<steam id>`
    pub root: PathBuf,
    /// The glade's folder name (a UUID).
    pub id: String,
}

impl OpenGlade {
    pub fn folder(&self) -> PathBuf {
        self.root.join("saves").join(&self.id)
    }
}

/// Files of a glade folder sent to a joining player besides `history.json` (which is
/// built from the game's memory). Missing ones are skipped.
pub const EXTRA_FILES: &[&str] = &["meta.json", "screenshot.jpg", "loading_background.jpg"];

/// The open glade as last seen by the watcher thread.
static OPEN: Mutex<Option<OpenGlade>> = Mutex::new(None);
const REFRESH: Duration = Duration::from_millis(500);

/// The glade this game has open, from the session lock it holds. Cheap: the watcher
/// thread ([`start_watch`]) looks at the process's open files twice a second.
pub fn open_glade() -> Option<OpenGlade> {
    OPEN.lock().unwrap().clone()
}

/// The game's own word on which glade it has open: its save thread logs
/// `AsyncSaveCmd::OpenFile(SessionId(<uuid>))` when it opens one and
/// `AsyncSaveCmd::CloseFile` when it closes it. Session locks alone cannot say: after the
/// player loads another glade the game still holds the first one's lock (seen
/// 2026-12-10), so both are held and switching back changes nothing.
#[derive(Debug, Default)]
struct GameLog {
    path: Option<PathBuf>,
    read: u64,
    /// None: the log said nothing yet. Some(None): a glade was closed.
    last: Option<Option<String>>,
    partial: String,
}

const OPEN_MARK: &str = "AsyncSaveCmd::OpenFile(SessionId(";
const CLOSE_MARK: &str = "AsyncSaveCmd::CloseFile";

impl GameLog {
    fn from_env() -> Self {
        GameLog { path: std::env::var_os("TGCOOP_GAME_LOG").map(PathBuf::from), ..Default::default() }
    }

    /// Reads what the game logged since the last call.
    fn poll(&mut self) {
        use std::io::{Read, Seek, SeekFrom};
        let Some(path) = &self.path else { return };
        let Ok(mut f) = std::fs::File::open(path) else { return };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len < self.read {
            self.read = 0; // a new file
            self.partial.clear();
        }
        if len == self.read || f.seek(SeekFrom::Start(self.read)).is_err() {
            return;
        }
        let mut chunk = Vec::new();
        // Bounded by what the file holds now; the game's log grows slowly.
        if f.by_ref().take(len - self.read).read_to_end(&mut chunk).is_err() {
            return;
        }
        self.read += chunk.len() as u64;
        self.partial.push_str(&String::from_utf8_lossy(&chunk));
        let complete = match self.partial.rfind('\n') {
            Some(i) => {
                let rest = self.partial.split_off(i + 1);
                std::mem::replace(&mut self.partial, rest)
            }
            None => return,
        };
        for line in complete.lines() {
            if let Some(event) = open_event(line) {
                self.last = Some(event);
            }
        }
    }
}

/// What a game log line says about the open glade: Some(Some(id)) opened, Some(None) closed.
fn open_event(line: &str) -> Option<Option<String>> {
    if let Some(i) = line.find(OPEN_MARK) {
        let id = line.get(i + OPEN_MARK.len()..i + OPEN_MARK.len() + 36)?;
        return is_uuid(id).then(|| Some(id.to_owned()));
    }
    line.contains(CLOSE_MARK).then_some(None)
}

/// The open glade: the game log's word when it has one, else the session lock that
/// appeared last (`order`: held locks, oldest first).
fn decide(log: &Option<Option<String>>, order: &[PathBuf]) -> Option<OpenGlade> {
    let locks: Vec<OpenGlade> = order.iter().filter_map(|p| from_lock_path(p)).collect();
    match log {
        Some(None) => None,
        Some(Some(id)) => locks.iter().find(|g| &g.id == id).cloned().or_else(|| {
            // The lock not seen yet: the root of any other lock is the same folder.
            locks.first().map(|g| OpenGlade { root: g.root.clone(), id: id.clone() })
        }),
        None => locks.last().cloned(),
    }
}

/// Starts the thread that keeps [`open_glade`] current.
pub fn start_watch() {
    std::thread::Builder::new()
        .name("tgcoop-glade-watch".into())
        .spawn(|| {
            let mut last: Option<OpenGlade> = None;
            let mut game_log = GameLog::from_env();
            let mut order: Vec<PathBuf> = Vec::new();
            loop {
                let t0 = Instant::now();
                let held = held_lock_files();
                order.retain(|p| held.contains(p));
                for p in held {
                    if !order.contains(&p) {
                        order.push(p);
                    }
                }
                game_log.poll();
                let now = decide(&game_log.last, &order);
                let root = now.as_ref().map(|g| g.root.clone()).or_else(|| {
                    let id = crate::steam::my_id();
                    (id != 0).then(|| default_root(id)).flatten()
                });
                if let Some(root) = root {
                    crate::ui::set_locale(&game_locale(&root));
                }
                if now != last {
                    log::line(&match &now {
                        Some(g) => format!("glade {} is open", g.id),
                        None => "no glade open".to_owned(),
                    });
                    last = now.clone();
                }
                *OPEN.lock().unwrap() = now;
                std::thread::sleep(REFRESH.saturating_sub(t0.elapsed()).max(Duration::from_millis(100)));
            }
        })
        .ok();
}

/// `<root>/tmp/session-locks/<uuid>.lock` -> the glade.
fn from_lock_path(p: &Path) -> Option<OpenGlade> {
    let name = p.file_name()?.to_str()?;
    let id = name.strip_suffix(".lock")?;
    let locks = p.parent()?;
    if locks.file_name()? != "session-locks" || locks.parent()?.file_name()? != "tmp" {
        return None;
    }
    let root = locks.parent()?.parent()?.to_path_buf();
    is_uuid(id).then(|| OpenGlade { root, id: id.to_owned() })
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices()
            .all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

/// Paths of files this process holds open that look like session locks.
#[cfg(target_os = "linux")]
fn held_lock_files() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir("/proc/self/fd") else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .filter(|p| p.extension().is_some_and(|x| x == "lock"))
        .collect()
}

/// Paths of files this process holds open that look like session locks: every handle
/// value of the process is asked for its file path (disk files only).
#[cfg(windows)]
fn held_lock_files() -> Vec<PathBuf> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStringExt;
    unsafe extern "system" {
        fn GetFileType(h: *mut c_void) -> u32;
        fn GetFinalPathNameByHandleW(h: *mut c_void, buf: *mut u16, len: u32, flags: u32) -> u32;
    }
    const FILE_TYPE_DISK: u32 = 1;
    let mut out = Vec::new();
    let mut buf = vec![0u16; 1024];
    for value in (4..=0x10000usize).step_by(4) {
        let h = value as *mut c_void;
        // SAFETY: querying a handle value of our own process; invalid values fail.
        unsafe {
            if GetFileType(h) != FILE_TYPE_DISK {
                continue;
            }
            let n = GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, 0);
            if n == 0 || n as usize >= buf.len() {
                continue;
            }
            let s = std::ffi::OsString::from_wide(&buf[..n as usize]);
            let s = s.to_string_lossy();
            if s.ends_with(".lock") {
                // "\\?\C:\..." -> "C:\..."
                out.push(PathBuf::from(s.trim_start_matches(r"\\?\")));
            }
        }
    }
    out
}

#[cfg(not(any(target_os = "linux", windows)))]
fn held_lock_files() -> Vec<PathBuf> {
    Vec::new()
}

/// The data root of this Steam user when no glade is open to show it.
pub fn default_root(steam_id: u64) -> Option<PathBuf> {
    let base = if cfg!(windows) {
        saved_games()?
    } else {
        PathBuf::from(std::env::var_os("HOME")?).join(".local").join("share")
    };
    Some(base.join("Tiny Glade").join("Steam").join(steam_id.to_string()))
}

#[cfg(windows)]
fn saved_games() -> Option<PathBuf> {
    // FOLDERID_SavedGames; the profile's "Saved Games" if the shell cannot say.
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStringExt;
    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetKnownFolderPath(id: *const Guid, flags: u32, token: *mut c_void, path: *mut *mut u16) -> i32;
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoTaskMemFree(p: *mut c_void);
    }
    let id = Guid(0x4c5c32ff, 0xbb9d, 0x43b0, [0xb5, 0xb4, 0x2d, 0x72, 0xe5, 0x4e, 0xaa, 0xa4]);
    let mut p: *mut u16 = std::ptr::null_mut();
    // SAFETY: documented call; the returned buffer is freed with CoTaskMemFree.
    unsafe {
        if SHGetKnownFolderPath(&id, 0, std::ptr::null_mut(), &mut p) == 0 && !p.is_null() {
            let len = (0..).take_while(|&i| *p.add(i) != 0).count();
            let s = std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, len));
            CoTaskMemFree(p as *mut c_void);
            return Some(PathBuf::from(s));
        }
    }
    Some(PathBuf::from(std::env::var_os("USERPROFILE")?).join("Saved Games"))
}

#[cfg(not(windows))]
fn saved_games() -> Option<PathBuf> {
    None
}

/// The game's language (`last_used_locale` next to the Steam folder), e.g. "uk-UA".
pub fn game_locale(root: &Path) -> String {
    root.parent()
        .and_then(Path::parent)
        .and_then(|tg| std::fs::read_to_string(tg.join("last_used_locale")).ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|| "en-US".into())
}

/// `history.json` of a joining player's copy: the open glade's own file with its
/// `History` replaced by the game's live chain. The chain is given as the game's JSON
/// for every step; `snapshots` is left empty (the game rebuilds the glade from the steps
/// when it loads it, and makes new snapshots itself).
pub fn copy_history_json(folder: &Path, steps: &[String], chain_index: i32) -> Result<Vec<u8>, String> {
    let path = folder.join("history.json");
    let disk = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut top: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&disk).map_err(|e| format!("{}: {e}", path.display()))?;
    let old = top.remove("History");
    let history_start = old
        .as_ref()
        .and_then(|h| h.get("history_start"))
        .cloned()
        .unwrap_or(serde_json::Value::from(0));
    let mut out = serde_json::to_vec(&top).map_err(|e| e.to_string())?;
    out.pop(); // the closing brace
    if !top.is_empty() {
        out.push(b',');
    }
    out.extend_from_slice(
        format!(r#""History":{{"chain_index":{chain_index},"history_start":{history_start},"snapshots":[],"edit_chain":["#)
            .as_bytes(),
    );
    for (i, s) in steps.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend_from_slice(s.as_bytes());
    }
    out.extend_from_slice(b"]}}");
    Ok(out)
}

/// Installs a received glade as a new glade of this player: a fresh folder name, the
/// files, and an empty `snapshots/` (the game expects the folder). Written into a
/// temporary folder first and renamed into place, so the game never sees half a glade.
pub fn install(root: &Path, files: &[(String, Vec<u8>)]) -> Result<String, String> {
    let id = new_uuid();
    let saves = root.join("saves");
    let tmp = root.join("tmp").join(format!("tgcoop-incoming-{id}"));
    let io = |what: &Path, e: std::io::Error| format!("{}: {e}", what.display());
    std::fs::create_dir_all(tmp.join("snapshots")).map_err(|e| io(&tmp, e))?;
    for (name, bytes) in files {
        if name.contains(['/', '\\']) || name.starts_with('.') {
            return Err(format!("refusing a file name from the host: {name:?}"));
        }
        let p = tmp.join(name);
        std::fs::write(&p, bytes).map_err(|e| io(&p, e))?;
    }
    std::fs::create_dir_all(&saves).map_err(|e| io(&saves, e))?;
    let dest = saves.join(&id);
    std::fs::rename(&tmp, &dest).map_err(|e| io(&dest, e))?;
    log::line(&format!("installed the host's glade as {}", dest.display()));
    Ok(id)
}

/// A random (version 4) UUID.
pub fn new_uuid() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut b = [0u8; 16];
    for (i, chunk) in b.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        h.write_usize(i);
        h.write_u32(std::process::id());
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

#[cfg(test)]
mod watch_tests {
    use super::*;

    fn lock(root: &str, id: &str) -> PathBuf {
        PathBuf::from(format!("{root}/tmp/session-locks/{id}.lock"))
    }

    const A: &str = "a8f101d1-5d03-455e-9747-e33f60f4c13b";
    const B: &str = "e7c4d686-dd8b-4754-bcce-3f06f8a68ffc";

    #[test]
    fn the_game_log_decides_which_of_the_held_locks_is_open() {
        // The owner's game on 2026-12-10: A open, then B loaded; both locks held after.
        let order = vec![lock("/r", A), lock("/r", B)];
        let lines = [
            "2026-12-10T20:22:01.708Z INFO [country_core::systems::save::save_thread] [frame:0] AsyncSaveCmd::OpenFile(SessionId(a8f101d1-5d03-455e-9747-e33f60f4c13b))",
            "2026-12-10T20:24:43.985Z INFO [country_core::systems::save::save_thread] [frame:9299] AsyncSaveCmd::CloseFile",
            "2026-12-10T20:24:45.537Z INFO [country_core::systems::save::save_thread] [frame:9301] AsyncSaveCmd::OpenFile(SessionId(e7c4d686-dd8b-4754-bcce-3f06f8a68ffc))",
            "2026-12-10T20:24:55.261Z INFO [country_core::systems::save::save_thread] [frame:9778] AsyncSaveCmd::OpenFile(SessionId(a8f101d1-5d03-455e-9747-e33f60f4c13b))",
        ];
        let mut log: Option<Option<String>> = None;
        let mut seen = Vec::new();
        for l in lines {
            if let Some(e) = open_event(l) {
                log = Some(e);
            }
            seen.push(decide(&log, &order).map(|g| g.id));
        }
        assert_eq!(seen, [Some(A.into()), None, Some(B.into()), Some(A.into())], "back to A with the same locks held");
        // Without the log: the lock that appeared last.
        assert_eq!(decide(&None, &order).map(|g| g.id), Some(B.into()));
        assert_eq!(open_event("something else"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_lock_path_names_the_open_glade() {
        let p = Path::new("/h/.local/share/Tiny Glade/Steam/7656/tmp/session-locks/da2a66b5-a53f-49d0-b538-6f3dd273e2ee.lock");
        assert_eq!(
            from_lock_path(p),
            Some(OpenGlade {
                root: PathBuf::from("/h/.local/share/Tiny Glade/Steam/7656"),
                id: "da2a66b5-a53f-49d0-b538-6f3dd273e2ee".into()
            })
        );
        assert_eq!(from_lock_path(Path::new("/x/tmp/other/da2a66b5-a53f-49d0-b538-6f3dd273e2ee.lock")), None);
        assert_eq!(from_lock_path(Path::new("/x/tmp/session-locks/not-a-uuid.lock")), None);
    }

    #[test]
    fn uuids_are_well_formed_and_differ() {
        let (a, b) = (new_uuid(), new_uuid());
        assert!(is_uuid(&a) && is_uuid(&b), "{a} {b}");
        assert_ne!(a, b);
        assert_eq!(&a[14..15], "4", "version 4");
    }

    #[test]
    fn the_copy_keeps_the_glade_settings_and_carries_the_live_chain() {
        let dir = std::env::temp_dir().join(format!("tgcoop-glade-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("history.json"),
            r#"{"Version":"30","Camera":{"pitch":0.5},"History":{"chain_index":0,"history_start":0,"snapshots":[{"chain_index":0,"snapshot_id":5}],"edit_chain":[{"old":1}]}}"#,
        )
        .unwrap();
        let steps = vec![r#"{"edits":[{"a":1.25}]}"#.to_string(), r#"{"edits":[]}"#.to_string()];
        let out = copy_history_json(&dir, &steps, 1).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["Version"], "30");
        assert_eq!(v["Camera"]["pitch"], 0.5);
        assert_eq!(v["History"]["chain_index"], 1);
        assert_eq!(v["History"]["snapshots"], serde_json::json!([]));
        assert_eq!(v["History"]["edit_chain"].as_array().unwrap().len(), 2);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(r#"{"edits":[{"a":1.25}]}"#), "steps are carried byte for byte");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
