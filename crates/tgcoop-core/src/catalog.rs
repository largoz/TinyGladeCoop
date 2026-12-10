//! The data files in `data/`: known game builds and the hook points the mod needs.
//!
//! They are embedded at compile time, so the CLI and the in-game agent always carry the
//! list they were built with, and the tests below fail if a data file stops parsing or
//! breaks one of its rules.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::game::Platform;

pub const HOOKS_TOML: &str = include_str!("../../../data/hooks.toml");
pub const BUILDS_TOML: &str = include_str!("../../../data/builds.toml");
const SCHEMA: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("data file does not parse: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("data file schema {found} is not the supported schema {SCHEMA}")]
    Schema { found: u32 },
    #[error("data file rule broken: {0}")]
    Rule(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HookRole {
    /// Observes a local edit being committed.
    Capture,
    /// Puts a remote edit into the game.
    Apply,
    /// Runs on the main thread once per frame.
    Frame,
    /// Steam callbacks and networking.
    Steam,
    /// The game's own user interface (the menu's Invite button).
    Ui,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookSpec {
    pub id: String,
    pub symbol: String,
    #[serde(default)]
    pub called_from: Option<String>,
    /// Keep only candidates that call every one of these functions (by name): tells
    /// apart closures that share a name.
    #[serde(default)]
    pub calls: Vec<String>,
    /// Several symbols of this name are copies of the same function (same size, e.g.
    /// drop glue emitted in several code units): take the lowest address.
    #[serde(default)]
    pub any_identical: bool,
    pub role: HookRole,
    pub required: bool,
    #[serde(default)]
    pub note: String,
}

/// A call the game makes, found by its caller, its callee and the constants it passes;
/// gives the callee's address and those constants (for calling it the same way).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallSiteSpec {
    pub id: String,
    pub caller: String,
    pub callee: String,
    /// Keep only calls where this register points at a string starting with `prefix`.
    #[serde(default)]
    pub arg_str: Option<ArgStrRule>,
    pub required: bool,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArgStrRule {
    /// Argument position, 0-based, counting a hidden return pointer as argument 0 (the
    /// same position names a register on Linux and a register or stack slot on Windows).
    pub arg: usize,
    pub prefix: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HooksFile {
    schema: u32,
    hook: Vec<HookSpec>,
    #[serde(default)]
    call_site: Vec<CallSiteSpec>,
}

/// The call-site rules of the shipped catalog.
pub fn call_sites() -> Result<Vec<CallSiteSpec>, CatalogError> {
    let file: HooksFile = toml::from_str(HOOKS_TOML)?;
    Ok(file.call_site)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuildStatus {
    InAnalysis,
    Testing,
    Supported,
    Broken,
}

impl BuildStatus {
    /// The same spelling as in the data file.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InAnalysis => "in-analysis",
            Self::Testing => "testing",
            Self::Supported => "supported",
            Self::Broken => "broken",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SymbolSource {
    Symtab,
    Pdb,
    Signatures,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnownBuild {
    pub steam_build_id: u64,
    pub platform: Platform,
    pub depot: u32,
    pub exe: String,
    pub exe_sha256: String,
    pub rustc: String,
    pub symbols: SymbolSource,
    pub status: BuildStatus,
    pub checked: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildsFile {
    schema: u32,
    build: Vec<KnownBuild>,
}

/// The hook points of the shipped catalog, in file order.
pub fn hooks() -> Result<Vec<HookSpec>, CatalogError> {
    parse_hooks(HOOKS_TOML)
}

/// The known builds of the shipped catalog, in file order.
pub fn builds() -> Result<Vec<KnownBuild>, CatalogError> {
    parse_builds(BUILDS_TOML)
}

/// Parses and checks a hooks file.
pub fn parse_hooks(text: &str) -> Result<Vec<HookSpec>, CatalogError> {
    let file: HooksFile = toml::from_str(text)?;
    if file.schema != SCHEMA {
        return Err(CatalogError::Schema { found: file.schema });
    }
    let mut ids = HashSet::new();
    for hook in &file.hook {
        if !ids.insert(hook.id.as_str()) {
            return Err(CatalogError::Rule(format!("hook id `{}` is used twice", hook.id)));
        }
        if hook.symbol.trim().is_empty() {
            return Err(CatalogError::Rule(format!("hook `{}` has an empty symbol", hook.id)));
        }
    }
    Ok(file.hook)
}

/// Parses and checks a builds file.
pub fn parse_builds(text: &str) -> Result<Vec<KnownBuild>, CatalogError> {
    let file: BuildsFile = toml::from_str(text)?;
    if file.schema != SCHEMA {
        return Err(CatalogError::Schema { found: file.schema });
    }
    let mut hashes = HashSet::new();
    for build in &file.build {
        let hash = &build.exe_sha256;
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
            return Err(CatalogError::Rule(format!("exe_sha256 `{hash}` is not 64 lowercase hex digits")));
        }
        if !hashes.insert(hash.as_str()) {
            return Err(CatalogError::Rule(format!("exe_sha256 `{hash}` is listed twice")));
        }
    }
    Ok(file.build)
}

/// The known build whose executable has this SHA-256, if any.
pub fn build_by_hash(sha256: &str) -> Result<Option<KnownBuild>, CatalogError> {
    Ok(builds()?.into_iter().find(|b| b.exe_sha256.eq_ignore_ascii_case(sha256)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_hook_catalog_is_valid() {
        let hooks = hooks().expect("data/hooks.toml");
        assert!(hooks.iter().any(|h| h.required), "at least one required hook");
        assert!(hooks.iter().any(|h| h.role == HookRole::Capture));
        assert!(hooks.iter().any(|h| h.role == HookRole::Apply));
    }

    #[test]
    fn shipped_build_catalog_is_valid() {
        let builds = builds().expect("data/builds.toml");
        assert!(!builds.is_empty());
    }

    const ONE_HOOK: &str = "[[hook]]\nid = \"x\"\nsymbol = \"a::b\"\nrole = \"capture\"\nrequired = true\n";

    #[test]
    fn a_single_planted_hook_is_accepted() {
        // Control for the refusals below: the same entry once is fine.
        assert_eq!(parse_hooks(&format!("schema = 1\n{ONE_HOOK}")).unwrap().len(), 1);
    }

    #[test]
    fn duplicate_hook_ids_are_refused() {
        let err = parse_hooks(&format!("schema = 1\n{ONE_HOOK}{ONE_HOOK}")).unwrap_err();
        assert!(matches!(err, CatalogError::Rule(ref m) if m.contains("used twice")), "{err}");
    }

    #[test]
    fn unknown_fields_and_schemas_are_refused() {
        assert!(matches!(
            parse_hooks(&format!("schema = 1\n{ONE_HOOK}typo = 1")),
            Err(CatalogError::Parse(_))
        ));
        assert!(matches!(
            parse_hooks(&format!("schema = 2\n{ONE_HOOK}")),
            Err(CatalogError::Schema { found: 2 })
        ));
    }

    #[test]
    fn malformed_build_hashes_are_refused() {
        let build = |hash: &str| {
            format!(
                "schema = 1\n[[build]]\nsteam_build_id = 1\nplatform = \"linux-x86_64\"\ndepot = 1\n\
                 exe = \"x\"\nexe_sha256 = \"{hash}\"\nrustc = \"r\"\nsymbols = \"symtab\"\n\
                 status = \"in-analysis\"\nchecked = \"2026-01-01\"\n"
            )
        };
        let good = "a".repeat(64);
        assert_eq!(parse_builds(&build(&good)).unwrap().len(), 1, "control");
        assert!(matches!(parse_builds(&build(&"A".repeat(64))), Err(CatalogError::Rule(_))));
        assert!(matches!(parse_builds(&build(&"a".repeat(63))), Err(CatalogError::Rule(_))));
    }
}
