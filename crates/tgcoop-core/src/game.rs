//! Finding a Tiny Glade install and identifying its build.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::catalog::{self, KnownBuild};
use crate::steam::{self, AppManifest};

/// Tiny Glade's Steam app id.
pub const APP_ID: u32 = 2198150;

/// Executable names, in the order they are tried.
const EXE_NAMES: &[&str] = &["tiny-glade", "tiny-glade.exe"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Platform {
    #[serde(rename = "linux-x86_64")]
    LinuxX86_64,
    #[serde(rename = "windows-x86_64")]
    WindowsX86_64,
    #[serde(rename = "macos")]
    MacOs,
}

impl Platform {
    /// Reads the platform from an executable's first bytes (ELF, PE or Mach-O header).
    pub fn from_header(head: &[u8]) -> Option<Self> {
        if head.starts_with(b"\x7fELF") {
            // e_machine at offset 18 (little-endian); 0x3E is x86-64.
            let machine = u16::from_le_bytes([*head.get(18)?, *head.get(19)?]);
            return (machine == 0x3e).then_some(Self::LinuxX86_64);
        }
        if head.starts_with(b"MZ") {
            let pe_offset = u32::from_le_bytes(head.get(0x3c..0x40)?.try_into().ok()?) as usize;
            let sig = head.get(pe_offset..pe_offset + 6)?;
            let machine = u16::from_le_bytes([sig[4], sig[5]]);
            return (&sig[..4] == b"PE\0\0" && machine == 0x8664).then_some(Self::WindowsX86_64);
        }
        let magic = u32::from_le_bytes(head.get(..4)?.try_into().ok()?);
        // MH_MAGIC_64, MH_CIGAM_64 and the universal-binary magics.
        if matches!(magic, 0xfeed_facf | 0xcffa_edfe | 0xcafe_babe | 0xbeba_feca) {
            return Some(Self::MacOs);
        }
        None
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::LinuxX86_64 => "linux-x86_64",
            Self::WindowsX86_64 => "windows-x86_64",
            Self::MacOs => "macos",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum GameError {
    #[error("no Tiny Glade executable in {0}")]
    NoExecutable(PathBuf),
    #[error("{path}: unrecognized executable format")]
    UnknownFormat { path: PathBuf },
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Catalog(#[from] catalog::CatalogError),
}

/// A game folder with its executable.
#[derive(Debug, Clone, Serialize)]
pub struct GameInstall {
    pub dir: PathBuf,
    pub exe: PathBuf,
    pub platform: Platform,
    /// Steam's manifest, when the install was found through Steam.
    pub steam: Option<AppManifest>,
}

/// What a build is, and whether TinyGladeCoop knows it.
#[derive(Debug, Clone, Serialize)]
pub struct Identity {
    pub exe_sha256: String,
    pub exe_size: u64,
    pub platform: Platform,
    pub steam_build_id: Option<u64>,
    pub known: Option<KnownBuild>,
    /// Facts that disagree with the catalog, for example a known Steam build id with a
    /// different executable hash.
    pub warnings: Vec<String>,
}

/// Inspects one folder.
pub fn inspect(dir: &Path, steam: Option<AppManifest>) -> Result<GameInstall, GameError> {
    let exe = EXE_NAMES
        .iter()
        .map(|name| dir.join(name))
        .find(|p| p.is_file())
        .ok_or_else(|| GameError::NoExecutable(dir.to_path_buf()))?;
    let mut head = vec![0u8; 4096];
    let n = File::open(&exe)
        .and_then(|mut f| f.read(&mut head))
        .map_err(|source| GameError::Io { path: exe.clone(), source })?;
    head.truncate(n);
    let platform = Platform::from_header(&head).ok_or(GameError::UnknownFormat { path: exe.clone() })?;
    Ok(GameInstall {
        dir: dir.to_path_buf(),
        exe,
        platform,
        steam,
    })
}

/// Every install Steam knows about. Folders Steam lists that hold no executable are
/// returned as errors next to the good ones, not dropped.
pub fn locate_via_steam() -> Vec<Result<GameInstall, GameError>> {
    steam::find_app(APP_ID)
        .into_iter()
        .map(|found| inspect(&found.install_path, Some(found.manifest)))
        .collect()
}

/// SHA-256 of a file, lowercase hex, streaming.
pub fn sha256_file(path: &Path) -> io::Result<(String, u64)> {
    let mut reader = BufReader::with_capacity(1 << 20, File::open(path)?);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let digest = hasher.finalize();
    Ok((digest.iter().map(|b| format!("{b:02x}")).collect(), total))
}

pub fn identify(install: &GameInstall) -> Result<Identity, GameError> {
    let (exe_sha256, exe_size) =
        sha256_file(&install.exe).map_err(|source| GameError::Io { path: install.exe.clone(), source })?;
    let known = catalog::build_by_hash(&exe_sha256)?;
    let steam_build_id = install.steam.as_ref().and_then(|m| m.build_id);
    let mut warnings = Vec::new();
    if let Some(k) = &known {
        if k.platform != install.platform {
            warnings.push(format!(
                "catalog lists this hash as {}, the file is {}",
                k.platform.as_str(),
                install.platform.as_str()
            ));
        }
        if let Some(id) = steam_build_id
            && id != k.steam_build_id
        {
            warnings.push(format!(
                "Steam says build {id}, the catalog has this executable as build {}",
                k.steam_build_id
            ));
        }
    } else if let Some(id) = steam_build_id {
        let same_id = catalog::builds()?
            .into_iter()
            .any(|b| b.steam_build_id == id && b.platform == install.platform);
        if same_id {
            warnings.push(format!(
                "Steam build {id} is in the catalog with a different executable hash: the executable was changed"
            ));
        }
    }
    Ok(Identity {
        exe_sha256,
        exe_size,
        platform: install.platform,
        steam_build_id,
        known,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_from_header() {
        let mut elf = b"\x7fELF".to_vec();
        elf.resize(20, 0);
        elf[18] = 0x3e;
        assert_eq!(Platform::from_header(&elf), Some(Platform::LinuxX86_64));
        elf[18] = 0xb7; // aarch64
        assert_eq!(Platform::from_header(&elf), None);

        let mut pe = vec![0u8; 0x100];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        assert_eq!(Platform::from_header(&pe), Some(Platform::WindowsX86_64));

        assert_eq!(Platform::from_header(&0xfeed_facfu32.to_le_bytes()), Some(Platform::MacOs));
        assert_eq!(Platform::from_header(b"#!/bin/sh"), None);
    }

    #[test]
    fn sha256_of_planted_bytes() {
        let path = std::env::temp_dir().join(format!("tgcoop-sha-test-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let (hash, size) = sha256_file(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        // FIPS 180-2 test vector for "abc".
        assert_eq!(hash, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(size, 3);
    }
}
