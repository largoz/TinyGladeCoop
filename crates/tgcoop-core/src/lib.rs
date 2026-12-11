//! Platform-neutral core of TinyGladeCoop.
//!
//! - [`steam`] and [`vdf`]: finding Steam libraries and the game's install folder.
//! - [`game`]: the install, its platform and its build identity.
//! - [`catalog`]: the data files (known builds, hook points) embedded at compile time.
//! - [`analysis`]: symbols and call targets of a game executable, hook resolution.
//! - [`i18n`]: the mod's text on the game's screens, in the game's languages.

pub mod analysis;
pub mod catalog;
pub mod game;
pub mod i18n;
pub mod proto;
pub mod session;
pub mod settings;
pub mod steam;
pub mod vdf;

/// Version of this crate, shown by the CLI and sent in the network handshake.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
