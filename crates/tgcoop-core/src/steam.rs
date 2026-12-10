//! Finding Steam, its library folders and an app's install folder.
//!
//! The only platform-specific part is where Steam itself lives ([`steam_roots`]); library
//! folders and app manifests have the same format on every platform.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::vdf;

/// Environment variable that names a Steam root to search first.
pub const STEAM_ROOT_ENV: &str = "TGCOOP_STEAM_ROOT";

/// An app as Steam's manifest describes it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AppManifest {
    pub app_id: u32,
    pub name: Option<String>,
    pub install_dir: String,
    pub build_id: Option<u64>,
    /// Steam's StateFlags; 4 means fully installed.
    pub state_flags: Option<u32>,
    /// (depot id, manifest id)
    pub depots: Vec<(u32, String)>,
}

impl AppManifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let doc = vdf::parse(text).map_err(|e| e.to_string())?;
        let app = doc.get("AppState").ok_or("no AppState block")?;
        let app_id = app
            .str_at("appid")
            .and_then(|s| s.parse().ok())
            .ok_or("no numeric appid")?;
        let install_dir = app.str_at("installdir").ok_or("no installdir")?.to_owned();
        let depots = app
            .get("InstalledDepots")
            .map(|d| {
                d.entries()
                    .iter()
                    .filter_map(|(id, body)| {
                        Some((id.parse().ok()?, body.str_at("manifest").unwrap_or_default().to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            app_id,
            name: app.str_at("name").map(str::to_owned),
            install_dir,
            build_id: app.str_at("buildid").and_then(|s| s.parse().ok()),
            state_flags: app.str_at("StateFlags").and_then(|s| s.parse().ok()),
            depots,
        })
    }

    pub fn is_fully_installed(&self) -> bool {
        self.state_flags.is_some_and(|f| f & 4 != 0)
    }
}

/// An installed app found in a Steam library.
#[derive(Debug, Clone, serde::Serialize)]
pub struct FoundApp {
    pub library: PathBuf,
    pub manifest_path: PathBuf,
    pub install_path: PathBuf,
    pub manifest: AppManifest,
}

/// Candidate Steam roots for this platform, existing ones only, without duplicates.
pub fn steam_roots() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(root) = std::env::var_os(STEAM_ROOT_ENV) {
        candidates.push(PathBuf::from(root));
    }
    candidates.extend(platform::default_roots());
    dedup_existing(candidates)
}

/// Library folders of one Steam root (the root itself first).
pub fn libraries(root: &Path) -> Vec<PathBuf> {
    let mut libs = vec![root.to_path_buf()];
    let file = root.join("steamapps").join("libraryfolders.vdf");
    if let Ok(text) = fs::read_to_string(&file)
        && let Ok(doc) = vdf::parse(&text)
    {
        let folders = doc.get("libraryfolders").unwrap_or(&doc);
        for (_, entry) in folders.entries() {
            // Current format: { "path" "..." }; very old format: "1" "<path>".
            let path = entry.str_at("path").or_else(|| entry.as_str());
            if let Some(path) = path
                && !path.is_empty()
            {
                libs.push(PathBuf::from(path));
            }
        }
    }
    dedup_existing(libs)
}

/// SteamID64 of the account Steam logged in last (`config/loginusers.vdf`, `MostRecent`),
/// else the first account listed there.
pub fn active_user_id(root: &Path) -> Option<u64> {
    let text = fs::read_to_string(root.join("config").join("loginusers.vdf")).ok()?;
    parse_active_user_id(&text)
}

fn parse_active_user_id(text: &str) -> Option<u64> {
    let doc = vdf::parse(text).ok()?;
    let users = doc.get("users")?.entries();
    let pick = users
        .iter()
        .find(|(_, u)| u.str_at("MostRecent") == Some("1"))
        .or_else(|| users.first())?;
    pick.0.parse().ok()
}

/// Every installation of `app_id` across all Steam roots and their libraries.
pub fn find_app(app_id: u32) -> Vec<FoundApp> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for root in steam_roots() {
        for library in libraries(&root) {
            let manifest_path = library.join("steamapps").join(format!("appmanifest_{app_id}.acf"));
            let Ok(text) = fs::read_to_string(&manifest_path) else {
                continue;
            };
            let Ok(manifest) = AppManifest::parse(&text) else {
                continue;
            };
            let install_path = library.join("steamapps").join("common").join(&manifest.install_dir);
            let key = fs::canonicalize(&install_path).unwrap_or_else(|_| install_path.clone());
            if seen.insert(key) {
                found.push(FoundApp {
                    library: library.clone(),
                    manifest_path,
                    install_path,
                    manifest,
                });
            }
        }
    }
    found
}

fn dedup_existing(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|p| p.is_dir())
        .filter(|p| seen.insert(fs::canonicalize(p).unwrap_or_else(|_| p.clone())))
        .collect()
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::PathBuf;

    pub fn default_roots() -> Vec<PathBuf> {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return Vec::new();
        };
        let mut roots = Vec::new();
        if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
            roots.push(PathBuf::from(data).join("Steam"));
        }
        roots.extend([
            home.join(".local/share/Steam"),
            home.join(".steam/steam"),
            home.join(".steam/root"),
            home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
            home.join("snap/steam/common/.local/share/Steam"),
        ]);
        roots
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::path::PathBuf;

    pub fn default_roots() -> Vec<PathBuf> {
        std::env::var_os("HOME")
            .map(|home| vec![PathBuf::from(home).join("Library/Application Support/Steam")])
            .unwrap_or_default()
    }
}

#[cfg(windows)]
mod platform {
    use std::path::PathBuf;

    pub fn default_roots() -> Vec<PathBuf> {
        // Steam writes its install path to the registry, but reading the registry needs a
        // Windows-only dependency; `reg query` is always present and needs none.
        let mut roots = Vec::new();
        for (key, value) in [
            (r"HKCU\Software\Valve\Steam", "SteamPath"),
            (r"HKLM\SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath"),
        ] {
            if let Some(path) = reg_query(key, value) {
                roots.push(PathBuf::from(path));
            }
        }
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(dir) = std::env::var_os(var) {
                roots.push(PathBuf::from(dir).join("Steam"));
            }
        }
        roots
    }

    fn reg_query(key: &str, value: &str) -> Option<String> {
        let out = std::process::Command::new("reg")
            .args(["query", key, "/v", value])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        // "    SteamPath    REG_SZ    c:/program files (x86)/steam"
        text.lines()
            .find(|l| l.trim_start().starts_with(value))
            .and_then(|l| l.split("REG_SZ").nth(1))
            .map(|v| v.trim().to_owned())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    pub fn default_roots() -> Vec<std::path::PathBuf> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"
"AppState"
{
	"appid"		"2198150"
	"name"		"Tiny Glade"
	"StateFlags"		"4"
	"installdir"		"Tiny Glade"
	"buildid"		"25804425"
	"InstalledDepots"
	{
		"2198152"
		{
			"manifest"		"920017670821835985"
			"size"		"3360944702"
		}
	}
}
"#;

    #[test]
    fn parses_app_manifest() {
        let m = AppManifest::parse(MANIFEST).unwrap();
        assert_eq!(m.app_id, 2198150);
        assert_eq!(m.name.as_deref(), Some("Tiny Glade"));
        assert_eq!(m.install_dir, "Tiny Glade");
        assert_eq!(m.build_id, Some(25804425));
        assert!(m.is_fully_installed());
        assert_eq!(m.depots, vec![(2198152, "920017670821835985".to_owned())]);
    }

    #[test]
    fn active_user_is_the_most_recent_login() {
        let text = r#""users" {
            "76561190000000001" { "AccountName" "a" "MostRecent" "0" }
            "76561190000000002" { "AccountName" "b" "MostRecent" "1" }
        }"#;
        assert_eq!(parse_active_user_id(text), Some(76561190000000002));
        let none_recent = r#""users" { "76561190000000003" { "MostRecent" "0" } }"#;
        assert_eq!(parse_active_user_id(none_recent), Some(76561190000000003), "falls back to the first");
        assert_eq!(parse_active_user_id(r#""users" { }"#), None);
    }

    #[test]
    fn manifest_without_installdir_is_an_error() {
        assert!(AppManifest::parse(r#""AppState" { "appid" "1" }"#).is_err());
    }

    #[test]
    fn finds_app_in_a_planted_library() {
        // A fake Steam root with a second library, built on purpose.
        let tmp = std::env::temp_dir().join(format!("tgcoop-steam-test-{}", std::process::id()));
        let root = tmp.join("root");
        let lib = tmp.join("lib2");
        fs::create_dir_all(root.join("steamapps")).unwrap();
        fs::create_dir_all(lib.join("steamapps/common/Tiny Glade")).unwrap();
        let lib_str = lib.to_string_lossy().replace('\\', "\\\\");
        fs::write(
            root.join("steamapps/libraryfolders.vdf"),
            format!("\"libraryfolders\" {{ \"0\" {{ \"path\" \"{lib_str}\" }} }}"),
        )
        .unwrap();
        fs::write(lib.join("steamapps/appmanifest_2198150.acf"), MANIFEST).unwrap();

        let libs = libraries(&root);
        assert_eq!(libs.len(), 2, "root and the second library: {libs:?}");
        let manifest_path = lib.join("steamapps/appmanifest_2198150.acf");
        let text = fs::read_to_string(&manifest_path).unwrap();
        assert_eq!(AppManifest::parse(&text).unwrap().build_id, Some(25804425));
        fs::remove_dir_all(&tmp).unwrap();
    }
}

/// The invite: Steam's rich-presence `connect` value of a host.
///
/// Steam hands it to a running game in its join callback, and appends it to the game's
/// command line when the invite starts the game. The game's own argument parser refuses
/// anything it does not know ("Invalid Launch Options: unexpected argument", seen
/// 2026-12-10), so the value is made of the game's own options only:
/// `--skip-splash --panic-repro-rewind <host steam id>`. The game reads the rewind count
/// only in its panic repro mode (`--repro-panic`), never given here, so it just starts.
pub mod connect {
    const SKIP_SPLASH: &str = "--skip-splash";
    const CARRIER: &str = "--panic-repro-rewind";
    const REPRO: &str = "--repro-panic";
    /// The value of 0.3.2 and before, which the game refuses on its command line.
    const LEGACY: &str = "+tgcoop_join";

    /// The `connect` value that invites friends to this host.
    pub fn value(host: u64) -> String {
        format!("{SKIP_SPLASH} {CARRIER} {host}")
    }

    /// The host a `connect` value names (this format or the legacy one).
    pub fn host(connect: &str) -> Option<u64> {
        let words: Vec<String> = connect.split_whitespace().map(str::to_owned).collect();
        host_in_args(&words)
    }

    /// The host named on a game command line: Steam appended an invite to it.
    pub fn host_in_args(args: &[String]) -> Option<u64> {
        if args.iter().any(|a| a == REPRO) {
            return None; // a real panic repro: the rewind count is the game's
        }
        let id = |i: usize| args.get(i + 1)?.parse::<u64>().ok().filter(|&id| id != 0);
        args.iter().position(|a| a == CARRIER || a == LEGACY).and_then(id)
    }

    /// Splits Steam's game arguments into the invited host and the rest: the invite's words
    /// (this format or the legacy one) are taken out.
    pub fn split_invite(args: &[String]) -> (Option<u64>, Vec<String>) {
        let host = host_in_args(args);
        if host.is_none() && !args.iter().any(|a| a == LEGACY) {
            return (None, args.to_vec());
        }
        let mut out = Vec::with_capacity(args.len());
        let mut skip = 0;
        for a in args {
            if skip > 0 {
                skip -= 1;
            } else if a == LEGACY || (host.is_some() && a == CARRIER) {
                skip = 1;
            } else {
                out.push(a.clone());
            }
        }
        (host, out)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn words(s: &str) -> Vec<String> {
            s.split_whitespace().map(str::to_owned).collect()
        }

        #[test]
        fn the_invite_names_the_host_in_both_formats() {
            let id = 76561198000000042;
            assert_eq!(host(&value(id)), Some(id));
            assert_eq!(host("  +tgcoop_join 76561198000000001 "), Some(76561198000000001), "legacy");
            assert_eq!(host("+connect_lobby 123"), None, "another game's invite");
            assert_eq!(host("--skip-splash"), None);
            assert_eq!(host("--panic-repro-rewind"), None);
            assert_eq!(host("--panic-repro-rewind 0"), None);
            assert_eq!(host("+tgcoop_join x"), None);
        }

        #[test]
        fn a_command_line_from_steam_gives_the_host_unless_it_is_a_real_panic_repro() {
            let game = "/games/Tiny Glade/tiny-glade";
            let from_invite = words(&format!("{game} --skip-splash --panic-repro-rewind 76561198000000042"));
            assert_eq!(host_in_args(&from_invite), Some(76561198000000042));
            let repro = words(&format!("{game} --repro-panic /dump --panic-repro-rewind 3"));
            assert_eq!(host_in_args(&repro), None);
            assert_eq!(host_in_args(&words(game)), None);
        }

        #[test]
        fn the_invite_is_taken_out_of_the_arguments_and_the_rest_kept() {
            let (host, rest) = split_invite(&words("--fmod-asynchronous +tgcoop_join 76561198000000001 --mc x"));
            assert_eq!((host, rest), (Some(76561198000000001), words("--fmod-asynchronous --mc x")));
            let (host, rest) = split_invite(&words(&value(5)));
            assert_eq!((host, rest), (Some(5), words("--skip-splash")));
            let repro = words("--repro-panic /d --panic-repro-rewind 3");
            assert_eq!(split_invite(&repro), (None, repro.clone()), "a real panic repro is left alone");
            assert_eq!(split_invite(&[]), (None, vec![]));
        }
    }
}
