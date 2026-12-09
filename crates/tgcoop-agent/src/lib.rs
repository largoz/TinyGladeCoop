//! The TinyGladeCoop agent: the library loaded into the game process.
//!
//! Start-up (platform adapter, see [`linux`]): find the executable and its load bias,
//! then [`start`] resolves the hook points of `data/hooks.toml` in the executable,
//! refuses to go on if a required one is missing, and installs the hooks before the
//! game's own code runs.
//!
//! Hooks so far:
//! - `app.update` ([`frame`]): the main-thread tick.
//! - `history.multiedit_serialize` ([`capture`]): copies the JSON of each step the game
//!   commits, when called from `save.add_history_edit`.
//!
//! Configuration (environment): `TGCOOP_LOG` (log file), `TGCOOP_CAPTURE` (file that
//! receives one JSON line per captured step).

#![cfg(target_arch = "x86_64")]

pub mod capture;
pub mod frame;
pub mod log;

#[cfg(target_os = "linux")]
mod linux;

use std::path::Path;

use tgcoop_core::analysis::{self, Analysis, HookResolution, HookStatus};
use tgcoop_core::catalog;
use tgcoop_hook::InlineHook;

/// A resolved hook point at its run-time address.
struct Point {
    addr: usize,
    size: usize,
}

fn point(hooks: &[HookResolution], id: &str, bias: usize) -> Result<Point, String> {
    let h = hooks.iter().find(|h| h.id == id).ok_or_else(|| format!("hook `{id}` is not in the catalog"))?;
    match &h.status {
        HookStatus::Resolved { addr, size } => Ok(Point {
            addr: bias + *addr as usize,
            size: *size as usize,
        }),
        other => Err(format!("hook `{id}` not resolved: {other:?}")),
    }
}

/// Resolves and installs every hook. Called once, before the game's `main`.
pub(crate) fn start(exe: &Path, bias: usize) -> Result<(), String> {
    let t0 = std::time::Instant::now();
    let map = analysis::map_file(exe).map_err(|e| e.to_string())?;
    let a = Analysis::new(&map).map_err(|e| e.to_string())?;
    let specs = catalog::hooks().map_err(|e| e.to_string())?;
    let hooks = a.resolve_hooks(&specs);
    let missing: Vec<&str> = hooks
        .iter()
        .filter(|h| h.required && !h.is_resolved())
        .map(|h| h.id.as_str())
        .collect();
    if !missing.is_empty() {
        return Err(format!("required hooks missing in this build: {}", missing.join(", ")));
    }
    log::line(&format!(
        "resolved {} hooks from {} symbols in {} ms (bias {bias:#x})",
        hooks.len(),
        a.symbol_count(),
        t0.elapsed().as_millis()
    ));

    let update = point(&hooks, "app.update", bias)?;
    let serialize = point(&hooks, "history.multiedit_serialize", bias)?;
    let add_edit = point(&hooks, "save.add_history_edit", bias)?;
    drop(a);
    drop(map);

    // SAFETY: called from the library constructor, before the game's main: no thread
    // runs game code yet. Detours match the targets' signatures (see each module).
    unsafe {
        let h = InlineHook::install(update.addr, frame::detour_address(), Some(update.size))
            .map_err(|e| format!("app.update: {e}"))?;
        frame::set_trampoline(h.trampoline());

        capture::set_caller_range(add_edit.addr..add_edit.addr + add_edit.size);
        let h = InlineHook::install(serialize.addr, capture::entry_address(), Some(serialize.size))
            .map_err(|e| format!("history.multiedit_serialize: {e}"))?;
        capture::set_trampoline(h.trampoline());
    }
    log::line("hooks installed: app.update, history.multiedit_serialize");
    Ok(())
}
