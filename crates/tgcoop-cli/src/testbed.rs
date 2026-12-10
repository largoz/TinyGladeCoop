//! Testbeds: isolated copies of the game for development and automated tests.
//!
//! ```text
//! <root>/<name>/
//!   testbed.json   what this is (written last: a folder without it is not a testbed)
//!   game/          the game folder: hard links to the original files when on the same
//!                  file system, copies otherwise; plus steam_appid.txt
//!   home/          HOME for the game. The game builds its data path from HOME (it
//!                  ignores XDG_DATA_HOME: observed 2026-12-10), so its saves and
//!                  settings land in home/.local/share/Tiny Glade. home/.steam links to
//!                  the real ~/.steam so the Steam API still finds the running client.
//!   agent.log, captured.jsonl, game.log, pid
//! ```
//!
//! Hard links share contents with the owner's install, so nothing in `game/` is ever
//! opened for writing: files this tool adds are created after removing any link.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tgcoop_core::game;

use crate::output::CliError;

pub const ROOT_ENV: &str = "TGCOOP_TESTBED_ROOT";
const MARKER: &str = "testbed.json";

#[derive(Debug, Serialize, Deserialize)]
pub struct Testbed {
    pub name: String,
    pub source: PathBuf,
    pub mode: String,
    pub files: u64,
    pub created_ms: u128,
}

pub fn root(explicit: Option<&Path>) -> Result<PathBuf, CliError> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    if let Some(p) = std::env::var_os(ROOT_ENV) {
        return Ok(PathBuf::from(p));
    }
    data_home()
        .map(|d| d.join("tgcoop").join("testbeds"))
        .ok_or_else(|| CliError::new("no-root", format!("no testbed root: set {ROOT_ENV} or pass --root")))
}

/// The tool's own folder for runs that are not testbeds (`tgcoop play`).
pub fn tool_home() -> Option<PathBuf> {
    data_home().map(|d| d.join("tgcoop"))
}

fn data_home() -> Option<PathBuf> {
    if cfg!(windows) {
        return std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    }
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
}

pub fn dir_of(root: &Path, name: &str) -> Result<PathBuf, CliError> {
    let valid = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid {
        return Err(CliError::new("bad-name", "testbed names use letters, digits, - and _"));
    }
    Ok(root.join(name))
}

pub fn load(dir: &Path) -> Result<Testbed, CliError> {
    let text = fs::read_to_string(dir.join(MARKER))
        .map_err(|_| CliError::new("not-a-testbed", format!("{} is not a testbed", dir.display())))?;
    serde_json::from_str(&text).map_err(|e| CliError::new("not-a-testbed", e.to_string()))
}

pub fn create(root: &Path, name: &str, source: &Path) -> Result<Testbed, CliError> {
    let dir = dir_of(root, name)?;
    if dir.exists() {
        return Err(CliError::new("exists", format!("{} already exists", dir.display())));
    }
    let io_err = |what: &str, e: io::Error| CliError::new("io", format!("{what}: {e}"));
    fs::create_dir_all(dir.join("home")).map_err(|e| io_err("create home folder", e))?;
    let same_fs = same_filesystem(source, root);
    let mut files = 0u64;
    copy_tree(source, &dir.join("game"), same_fs, &mut files).map_err(|e| io_err("copy game folder", e))?;
    write_fresh(&dir.join("game").join("steam_appid.txt"), format!("{}\n", game::APP_ID).as_bytes())
        .map_err(|e| io_err("write steam_appid.txt", e))?;
    prepare_home(&dir.join("home")).map_err(|e| io_err("prepare home folder", e))?;
    let tb = Testbed {
        name: name.to_owned(),
        source: source.to_path_buf(),
        mode: if same_fs { "hardlink" } else { "copy" }.into(),
        files,
        created_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
    };
    let json = serde_json::to_string_pretty(&tb).map_err(|e| CliError::new("io", e.to_string()))?;
    fs::write(dir.join(MARKER), json).map_err(|e| io_err("write testbed.json", e))?;
    Ok(tb)
}

pub fn list(root: &Path) -> Vec<(PathBuf, Testbed)> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(root) {
        for e in entries.flatten() {
            if let Ok(tb) = load(&e.path()) {
                out.push((e.path(), tb));
            }
        }
    }
    out.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    out
}

pub fn remove(root: &Path, name: &str) -> Result<PathBuf, CliError> {
    let dir = dir_of(root, name)?;
    load(&dir)?; // only folders this tool made
    if let Some(pid) = read_pid(&dir)
        && process_alive(pid)
    {
        return Err(CliError::new("running", format!("the testbed's game (pid {pid}) is running; stop it first")));
    }
    fs::remove_dir_all(&dir).map_err(|e| CliError::new("io", format!("remove {}: {e}", dir.display())))?;
    Ok(dir)
}

pub fn read_pid(dir: &Path) -> Option<u32> {
    fs::read_to_string(dir.join("pid")).ok()?.trim().parse().ok()
}

pub fn process_alive(pid: u32) -> bool {
    if cfg!(target_os = "linux") {
        Path::new(&format!("/proc/{pid}")).exists()
    } else if cfg!(windows) {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains(&format!("\"{pid}\"")))
            .unwrap_or(false)
    } else {
        false // other platforms: unknown, treated as not running
    }
}

/// Settings a testbed's game starts with, applied over a copy of the owner's settings:
/// a window instead of fullscreen, silence, no crash reports to the developers (a
/// modded game's crashes are not theirs), no splash or welcome screen, a fixed time of day.
#[cfg(any(target_os = "linux", test))]
const TEST_SETTINGS: &[(&str, &str)] = &[
    ("fullscreen", "false"),
    ("windowed_resolution", "(1280, 720)"),
    ("fps_limit", "30.0"),
    ("master_volume", "0.0"),
    ("music_volume", "0.0"),
    ("sfx_volume", "0.0"),
    ("ambience_volume", "0.0"),
    ("capture_crashes", "false"),
    ("report_crashes", "false"),
    ("skip_splash", "true"),
    ("skip_welcome", "true"),
    ("day_night_cycle", "false"),
];

/// The owner's real HOME (this process's).
pub fn real_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// The game's data folder for a given HOME (Linux layout).
pub fn game_data_dir(home: &Path) -> PathBuf {
    home.join(".local/share/Tiny Glade")
}

#[cfg(target_os = "linux")]
fn prepare_home(home: &Path) -> io::Result<()> {
    let Some(real) = real_home() else {
        return Ok(());
    };
    let steam_link = home.join(".steam");
    if fs::symlink_metadata(&steam_link).is_err() && real.join(".steam").exists() {
        symlink(&real.join(".steam"), &steam_link)?;
    }
    // Settings: a patched copy of the owner's, under the same Steam account folder.
    let Some(id) = tgcoop_core::steam::steam_roots()
        .iter()
        .find_map(|r| tgcoop_core::steam::active_user_id(r))
    else {
        return Ok(());
    };
    let owner_settings = game_data_dir(&real).join("Steam").join(id.to_string()).join("settings.ron");
    let Ok(text) = fs::read_to_string(&owner_settings) else {
        return Ok(()); // no settings to start from: the game uses its defaults
    };
    let dest_dir = game_data_dir(home).join("Steam").join(id.to_string());
    fs::create_dir_all(&dest_dir)?;
    fs::write(dest_dir.join("settings.ron"), patch_settings(&text, TEST_SETTINGS))
}

#[cfg(not(target_os = "linux"))]
fn prepare_home(_home: &Path) -> io::Result<()> {
    Ok(()) // Windows and macOS isolation come with those ports
}

/// Replaces the value of `key: value,` lines for the given keys; other lines unchanged.
#[cfg(any(target_os = "linux", test))]
pub fn patch_settings(text: &str, overrides: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let replaced = overrides.iter().find_map(|(key, value)| {
            let rest = trimmed.strip_prefix(key)?.strip_prefix(':')?;
            let rest = rest.trim_end_matches(['\n', '\r']);
            rest.ends_with(',').then(|| {
                let indent = &line[..line.len() - trimmed.len()];
                let newline = if line.ends_with('\n') { "\n" } else { "" };
                format!("{indent}{key}: {value},{newline}")
            })
        });
        out.push_str(replaced.as_deref().unwrap_or(line));
    }
    out
}

/// Creates `path` as a new file, removing a hard link that may share its contents.
fn write_fresh(path: &Path, bytes: &[u8]) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::write(path, bytes)
}

fn copy_tree(from: &Path, to: &Path, link: bool, files: &mut u64) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_tree(&src, &dst, link, files)?;
        } else if ty.is_symlink() {
            let target = fs::read_link(&src)?;
            symlink(&target, &dst)?;
        } else {
            if link {
                fs::hard_link(&src, &dst)?;
            } else {
                fs::copy(&src, &dst)?;
            }
            *files += 1;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn symlink(target: &Path, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

#[cfg(windows)]
fn symlink(target: &Path, at: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file(target, at)
}

#[cfg(unix)]
fn same_filesystem(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let _ = fs::create_dir_all(b);
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_filesystem(_a: &Path, _b: &Path) -> bool {
    false // copies on other platforms until hard links are checked there
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_patch_changes_only_the_named_scalar_keys() {
        let owner = "(\n    video: (\n        display: (\n            fullscreen: true,\n            windowed_resolution: (1366, 768),\n        ),\n        fps_limit: 60.0,\n    ),\n    dev: (\n        report_crashes: true,\n        skip_splash_extra: true,\n    ),\n)\n";
        let patched = patch_settings(owner, TEST_SETTINGS);
        assert!(patched.contains("            fullscreen: false,\n"), "{patched}");
        assert!(patched.contains("windowed_resolution: (1280, 720),"));
        assert!(patched.contains("fps_limit: 30.0,"));
        assert!(patched.contains("report_crashes: false,"));
        assert!(patched.contains("skip_splash_extra: true,"), "a longer key with the same prefix is untouched");
        assert!(patched.contains("    video: (\n"), "structure lines untouched");
        assert_eq!(patched.lines().count(), owner.lines().count());
    }

    #[test]
    fn testbed_never_writes_through_a_hard_link() {
        let base = std::env::temp_dir().join(format!("tgcoop-tb-test-{}", std::process::id()));
        let source = base.join("game");
        fs::create_dir_all(source.join("libs")).unwrap();
        fs::write(source.join("tiny-glade"), b"original").unwrap();
        fs::write(source.join("libs/lib.so"), b"lib").unwrap();
        // A planted steam_appid.txt in the source: the testbed must replace its copy,
        // not write through the link into the source.
        fs::write(source.join("steam_appid.txt"), b"source-content").unwrap();

        let root = base.join("root");
        let tb = create(&root, "t1", &source).unwrap();
        assert_eq!(tb.mode, "hardlink", "temp dir and source are on one file system");
        assert_eq!(tb.files, 3);
        assert_eq!(fs::read(source.join("steam_appid.txt")).unwrap(), b"source-content");
        assert_eq!(fs::read_to_string(root.join("t1/game/steam_appid.txt")).unwrap(), "2198150\n");
        assert_eq!(fs::read(root.join("t1/game/libs/lib.so")).unwrap(), b"lib");
        assert!(create(&root, "t1", &source).is_err(), "no overwrite");
        assert_eq!(list(&root).len(), 1);

        remove(&root, "t1").unwrap();
        assert!(fs::read(source.join("tiny-glade")).is_ok(), "removing the testbed keeps the source");
        assert!(dir_of(&root, "../x").is_err());
        fs::remove_dir_all(&base).unwrap();
    }
}
