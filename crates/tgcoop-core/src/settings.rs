//! The mod's own settings (the Co-op tab of the game's Settings), kept as JSON next to the
//! agent's log: `coop-settings.json`. A missing or unreadable file means the defaults.

use std::path::Path;

use serde::{Deserialize, Serialize};

pub const FILE_NAME: &str = "coop-settings.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoopSettings {
    /// As a player: when the host opens another glade, go with it (else: stay in the shared
    /// glade, which is kept, and leave the session).
    pub follow_host: bool,
    /// As the host: when this game opens another glade, take the players along (else: the
    /// session ends there; the players keep the shared glade).
    pub share_glades: bool,
}

impl Default for CoopSettings {
    fn default() -> Self {
        CoopSettings { follow_host: true, share_glades: true }
    }
}

impl CoopSettings {
    /// The settings in `dir`, or the defaults (a broken file is not an error: it is replaced
    /// on the next save).
    pub fn load(dir: &Path) -> CoopSettings {
        std::fs::read(dir.join(FILE_NAME))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Writes the settings to `dir` (a temporary file, then a rename: never half a file).
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let tmp = dir.join(format!("{FILE_NAME}.tmp"));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(tmp, dir.join(FILE_NAME))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_survive_a_missing_or_broken_file() {
        let dir = std::env::temp_dir().join(format!("tgcoop-settings-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(dir.join(FILE_NAME));
        assert_eq!(CoopSettings::load(&dir), CoopSettings::default(), "no file: the defaults");
        let s = CoopSettings { follow_host: false, share_glades: true };
        s.save(&dir).unwrap();
        assert_eq!(CoopSettings::load(&dir), s);
        std::fs::write(dir.join(FILE_NAME), b"{ broken").unwrap();
        assert_eq!(CoopSettings::load(&dir), CoopSettings::default(), "a broken file: the defaults");
        std::fs::write(dir.join(FILE_NAME), br#"{"follow_host": false}"#).unwrap();
        assert_eq!(CoopSettings::load(&dir), CoopSettings { follow_host: false, share_glades: true }, "missing fields: their defaults");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
