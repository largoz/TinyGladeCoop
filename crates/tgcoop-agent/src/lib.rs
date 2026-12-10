//! The TinyGladeCoop agent: the library loaded into the game process.
//!
//! Start-up (platform adapters `linux` and `windows`): find the executable and its load bias,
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

pub mod apply;
pub mod capture;
pub mod control;
pub mod frame;
pub mod history;
pub mod log;
pub mod net;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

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
            addr: bias.wrapping_add(*addr as usize),
            size: *size as usize,
        }),
        other => Err(format!("hook `{id}` not resolved: {other:?}")),
    }
}

/// Resolves and installs every hook. Called once, before the game's `main`.
pub(crate) fn start(exe: &Path, bias: usize) -> Result<(), String> {
    let t0 = std::time::Instant::now();
    let map = analysis::map_file(exe).map_err(|e| e.to_string())?;
    // ELF: its own symbol table. PE: the PDB it names, next to it (refused if it does
    // not match the executable).
    let pdb_map = if map.starts_with(b"MZ") {
        let name = analysis::pdb_file_name(&map).ok_or("the executable names no PDB")?;
        Some(analysis::map_file(&exe.with_file_name(&name)).map_err(|e| format!("{name}: {e}"))?)
    } else {
        None
    };
    let a = match &pdb_map {
        Some(pdb) => Analysis::with_pdb(&map, pdb),
        None => Analysis::new(&map),
    }
    .map_err(|e| e.to_string())?;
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
    let process = point(&hooks, "history.process", bias)?;
    let nuke = point(&hooks, "history.nuke_future_states", bias)?;

    // The game's History deserializer, with the constants of its own call.
    let site_specs = catalog::call_sites().map_err(|e| e.to_string())?;
    let spec = site_specs
        .iter()
        .find(|s| s.id == "load.history_from_value")
        .ok_or("call site load.history_from_value is not in the catalog")?;
    let site = a.resolve_call_site(spec).site.ok_or("call site load.history_from_value not found")?;
    use analysis::ArgValue::{Addr, Imm};
    let (Some(Addr(name)), Some(Imm(name_len)), Some(Addr(fields)), Some(Imm(fields_len))) =
        (site.args[2], site.args[3], site.args[4], site.args[5])
    else {
        return Err(format!("load.history_from_value: unexpected arguments {:?}", site.args));
    };
    let build_id = a.build_id().unwrap_or_default();
    apply::set_fns(apply::GameFns {
        history_from_value: bias.wrapping_add(site.target as usize),
        name: bias.wrapping_add(name as usize),
        name_len: name_len as usize,
        fields: bias.wrapping_add(fields as usize),
        fields_len: fields_len as usize,
        nuke_future_states: nuke.addr,
    });
    drop(a);
    drop(pdb_map);
    drop(map);

    // SAFETY: called before the game's main runs (Linux: library constructor; Windows:
    // the launcher calls it while the game's main thread is still suspended), so no thread
    // runs game code yet. Detours match the targets' signatures (see each module).
    unsafe {
        let h = InlineHook::install(update.addr, frame::detour_address(), Some(update.size))
            .map_err(|e| format!("app.update: {e}"))?;
        frame::set_trampoline(h.trampoline());

        capture::set_caller_range(add_edit.addr..add_edit.addr + add_edit.size);
        let h = InlineHook::install(serialize.addr, capture::entry_address(), Some(serialize.size))
            .map_err(|e| format!("history.multiedit_serialize: {e}"))?;
        capture::set_trampoline(h.trampoline());

        let h = InlineHook::install(process.addr, history::entry_address(), Some(process.size))
            .map_err(|e| format!("history.process: {e}"))?;
        history::set_trampoline(h.trampoline());
    }
    log::line("hooks installed: app.update, history.multiedit_serialize, history.process");
    control::start();
    net::start(build_id);
    Ok(())
}
