//! A game build the mod does not know: the game starts without co-op, and the player is told.
//!
//! The agent finds the game's functions by name, so after a game update it may still hook
//! them; but it also reads and changes the game's data by layouts read from one build, and a
//! new build can move them: the agent would then crash the game, or worse. So `tgcoop` starts
//! the agent and the code mods only on a build the catalog lists as working
//! (`data/builds.toml`, by the executable's SHA-256, status `testing` or `supported`). On any
//! other build the game starts on its own and a message says why: a window on Windows, a
//! desktop notification on Linux, and a line on the console. `TGCOOP_ALLOW_UNKNOWN_BUILD=1`
//! starts the mod anyway (to test a new build).

use tgcoop_core::catalog::BuildStatus;
use tgcoop_core::game::{self, GameInstall, Identity};

/// Set to start the mod on a game build the catalog does not list as working.
pub const ALLOW_ENV: &str = "TGCOOP_ALLOW_UNKNOWN_BUILD";
/// Tests: treat the game's build as unknown.
pub const TEST_UNKNOWN_ENV: &str = "TGCOOP_TEST_UNKNOWN_BUILD";

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Run,
    /// The mod stays out; the text tells the player why.
    Refuse(String),
}

/// Whether the mod may run on the game at `install`.
pub fn check(install: &GameInstall) -> Verdict {
    let identity = game::identify(install).map_err(|e| e.to_string());
    let identity = match identity {
        Ok(mut i) if std::env::var_os(TEST_UNKNOWN_ENV).is_some() => {
            i.known = None;
            Ok(i)
        }
        other => other,
    };
    verdict(identity, std::env::var_os(ALLOW_ENV).is_some_and(|v| v == "1"))
}

/// The decision, from what is known about the build.
pub fn verdict(identity: Result<Identity, String>, allow_unknown: bool) -> Verdict {
    let identity = match identity {
        Ok(i) => i,
        Err(e) => return Verdict::Refuse(message(&format!("the game's executable could not be read ({e})"), "")),
    };
    let build = match identity.steam_build_id {
        Some(id) => format!("Steam build {id}"),
        None => format!("executable {}", &identity.exe_sha256[..12.min(identity.exe_sha256.len())]),
    };
    match &identity.known {
        Some(k) if matches!(k.status, BuildStatus::Testing | BuildStatus::Supported) => Verdict::Run,
        _ if allow_unknown => Verdict::Run,
        Some(k) => Verdict::Refuse(message(&format!("this game version ({build}) is marked {} for the mod", k.status.as_str()), &build)),
        None => Verdict::Refuse(message(&format!("this game version ({build}) is newer than the mod, or not one it knows"), &build)),
    }
}

fn message(why_en: &str, build: &str) -> String {
    let v = tgcoop_core::VERSION;
    let uk_build = if build.is_empty() { String::new() } else { format!(" ({build})") };
    format!(
        "TinyGladeCoop {v}: {why_en}. The game starts without co-op and without code mods, so \
         nothing can break; your glades are not touched. Update TinyGladeCoop when a version for \
         this game update is out.\n\n\
         TinyGladeCoop {v}: цю версію гри{uk_build} мод ще не знає. Гра запуститься без коопу й \
         без код-модів, щоб нічого не зламалося; твої галявини в безпеці. Онови TinyGladeCoop, \
         коли вийде версія під це оновлення гри."
    )
}

/// Tells the player, without stopping the game's start for long: a window on Windows (the
/// game starts when it is closed), a desktop notification on Linux; always the console.
pub fn tell_player(text: &str) {
    eprintln!("tgcoop: {text}");
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MessageBoxW};
        let wide = |s: &str| std::ffi::OsStr::new(s).encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        let (body, title) = (wide(text), wide("TinyGladeCoop"));
        // SAFETY: two NUL-terminated UTF-16 strings that outlive the call; no owner window.
        unsafe { MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND) };
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("notify-send")
            .args(["--app-name=TinyGladeCoop", "--icon=dialog-information", "TinyGladeCoop", text])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tgcoop_core::catalog;
    use tgcoop_core::game::Platform;

    fn identity(known_status: Option<BuildStatus>) -> Identity {
        let known = known_status.map(|s| {
            let mut b = catalog::builds().unwrap().into_iter().next().unwrap();
            b.status = s;
            b
        });
        Identity {
            exe_sha256: "0123456789abcdef".repeat(4),
            exe_size: 1,
            platform: Platform::LinuxX86_64,
            steam_build_id: Some(99),
            known,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn only_a_working_build_runs_the_mod() {
        assert_eq!(verdict(Ok(identity(Some(BuildStatus::Testing))), false), Verdict::Run);
        assert_eq!(verdict(Ok(identity(Some(BuildStatus::Supported))), false), Verdict::Run);
        for refused in [identity(Some(BuildStatus::Broken)), identity(Some(BuildStatus::InAnalysis)), identity(None)] {
            match verdict(Ok(refused), false) {
                Verdict::Refuse(text) => assert!(text.contains("Steam build 99") && text.contains("без коопу"), "{text}"),
                Verdict::Run => panic!("ran on a build it does not know"),
            }
        }
        assert!(matches!(verdict(Err("gone".into()), false), Verdict::Refuse(_)));
    }

    #[test]
    fn the_tester_may_try_an_unknown_build() {
        assert_eq!(verdict(Ok(identity(None)), true), Verdict::Run);
    }

    #[test]
    fn the_shipped_catalog_lists_working_builds() {
        assert!(catalog::builds().unwrap().iter().any(|b| matches!(b.status, BuildStatus::Testing | BuildStatus::Supported)));
    }
}
