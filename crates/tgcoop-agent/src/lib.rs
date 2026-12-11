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
pub mod backup;
pub mod capture;
pub mod commander;
pub mod control;
pub mod decorators;
pub mod frame;
pub mod glade;
pub mod history;
pub mod input;
pub mod log;
pub mod net;
pub mod overlay;
pub mod pause;
pub mod preview;
pub mod replay_mode;
pub mod settings_tab;
pub mod steam;
pub mod ui;
pub mod walls;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub(crate) use linux::request_quit;
#[cfg(windows)]
pub(crate) use windows::request_quit;

use std::path::Path;

use tgcoop_core::analysis::{self, Analysis, HookResolution, HookStatus};
use tgcoop_core::catalog;
use tgcoop_hook::InlineHook;

/// Where the platform adapter found the executable in memory.
pub(crate) enum Load {
    /// Linux: the load bias `dl_iterate_phdr` reports for the main program.
    #[cfg(target_os = "linux")]
    Bias(usize),
    /// Windows: the main module's base and its mapped size. The bias is this base minus
    /// the file's `ImageBase` (see [`Analysis::image_base`]).
    #[cfg(windows)]
    Module { base: usize, size: usize },
}

/// Bytes compared between the file and memory at each hook target before it is hooked.
const VERIFY_LEN: usize = 16;

/// A resolved hook point at its run-time address, with the bytes the file holds there.
struct Point {
    addr: usize,
    size: usize,
    expected: Vec<u8>,
}

fn point(a: &Analysis, hooks: &[HookResolution], id: &str, bias: usize) -> Result<Point, String> {
    let h = hooks.iter().find(|h| h.id == id).ok_or_else(|| format!("hook `{id}` is not in the catalog"))?;
    match &h.status {
        HookStatus::Resolved { addr, size } => Ok(Point {
            addr: bias.wrapping_add(*addr as usize),
            size: *size as usize,
            expected: a
                .bytes_at(*addr, VERIFY_LEN)
                .filter(|b| b.len() == VERIFY_LEN)
                .ok_or_else(|| format!("hook `{id}`: no file bytes at {addr:#x}"))?
                .to_vec(),
        }),
        other => Err(format!("hook `{id}` not resolved: {other:?}")),
    }
}

/// Refuses a hook target that is not where the file says the function is: outside the
/// mapped module, or with different bytes there (a wrong load address, or a game whose
/// code something else changed).
fn verify(id: &str, p: &Point, module: Option<std::ops::Range<usize>>) -> Result<(), String> {
    if let Some(m) = &module
        && !(m.start <= p.addr && p.addr + VERIFY_LEN <= m.end)
    {
        return Err(format!("{id}: {:#x} lies outside the game's module {:#x}..{:#x}", p.addr, m.start, m.end));
    }
    // SAFETY: on Windows the range check above keeps this inside the mapped module; on
    // Linux the address is bias + a file address of a code section, mapped by the loader.
    let live = unsafe { std::slice::from_raw_parts(p.addr as *const u8, VERIFY_LEN) };
    if live != p.expected.as_slice() {
        return Err(format!(
            "{id}: the code at {:#x} differs from the executable file (wrong load address?)",
            p.addr
        ));
    }
    Ok(())
}

/// Hooks the main menu's button column to add the Invite button.
///
/// # Safety
/// Before the game runs (as the other hooks).
unsafe fn install_invite_button(points: &Result<Vec<Point>, String>) -> Result<(), String> {
    let p = points.as_ref().map_err(Clone::clone)?;
    let [column, menu_button, hover, on_click, node, used] = p.as_slice() else {
        return Err("unexpected hook list".into());
    };
    // SAFETY: forwarded from the caller; the detour has the closure's signature.
    let h = unsafe { InlineHook::install(column.addr, ui::detour_address(), Some(column.size)) }
        .map_err(|e| format!("ui.main_menu_buttons: {e}"))?;
    ui::set_fns(
        ui::Fns {
            menu_button: menu_button.addr,
            hover: hover.addr,
            on_click: on_click.addr,
            node: node.addr,
            used: used.addr,
        },
        h.trampoline(),
    );
    Ok(())
}

unsafe fn install_settings_tab(points: &Result<Vec<Point>, String>) -> Result<(), String> {
    let p = points.as_ref().map_err(Clone::clone)?;
    let [tabs, content, highlight, esc_set, menu_button, max_width, align, on_click, node, used, hint_text, tweaker_width, tweaker_bool] =
        p.as_slice()
    else {
        return Err("unexpected hook list".into());
    };
    settings_tab::set_fns(settings_tab::Fns {
        menu_button: menu_button.addr,
        max_width: max_width.addr,
        align: align.addr,
        on_click: on_click.addr,
        node: node.addr,
        used: used.addr,
        hint_text: hint_text.addr,
        tweaker_width: tweaker_width.addr,
        tweaker_bool: tweaker_bool.addr,
    });
    // SAFETY: forwarded from the caller; each detour has its target's signature (module doc
    // of settings_tab); esc_set gets an entry stub that keeps every argument register.
    unsafe {
        let hl = InlineHook::install(highlight.addr, settings_tab::highlight_detour_address(), Some(highlight.size))
            .map_err(|e| format!("ui.menu_button_force_highlight: {e}"))?;
        let es = InlineHook::install(esc_set.addr, settings_tab::esc_set_entry_address(), Some(esc_set.size))
            .map_err(|e| format!("ui.esc_state_set: {e}"))?;
        let ct = InlineHook::install(content.addr, settings_tab::content_detour_address(), Some(content.size))
            .map_err(|e| format!("ui.settings_content: {e}"))?;
        let tb = InlineHook::install(tabs.addr, settings_tab::tabs_detour_address(), Some(tabs.size))
            .map_err(|e| format!("ui.settings_tabs: {e}"))?;
        settings_tab::set_trampolines(tb.trampoline(), ct.trampoline(), hl.trampoline(), es.trampoline());
    }
    Ok(())
}

/// Resolves and installs every hook. Called once, before the game's `main`.
pub(crate) fn start(exe: &Path, load: Load) -> Result<(), String> {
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
    let (bias, module) = match load {
        #[cfg(target_os = "linux")]
        Load::Bias(b) => (b, None),
        #[cfg(windows)]
        Load::Module { base, size } => (base.wrapping_sub(a.image_base() as usize), Some(base..base + size)),
    };
    log::line(&format!(
        "resolved {} hooks from {} symbols in {} ms (bias {bias:#x})",
        hooks.len(),
        a.symbol_count(),
        t0.elapsed().as_millis()
    ));

    let update = point(&a, &hooks, "app.update", bias)?;
    let serialize = point(&a, &hooks, "history.multiedit_serialize", bias)?;
    let add_edit = point(&a, &hooks, "save.add_history_edit", bias)?;
    let process = point(&a, &hooks, "history.process", bias)?;
    let nuke = point(&a, &hooks, "history.nuke_future_states", bias)?;
    let new_wall = point(&a, &hooks, "walls.new_wall", bias)?;
    let new_wall_with_id = point(&a, &hooks, "walls.new_wall_with_id", bias)?;
    let deco_subtype = point(&a, &hooks, "decorators.subtype", bias)?;
    let deco_try_get = point(&a, &hooks, "decorators.try_get_subtype", bias)?;
    let deco_from = point(&a, &hooks, "decorators.history_state_from", bias)?;
    let mode_manager = point(&a, &hooks, "history.mode_manager", bias)?;
    let backup_system = point(&a, &hooks, "decorators.backup_system", bias)?;
    // Optional: without it, the pause menu's own hook still tells a pause.
    let paused_camera = point(&a, &hooks, "pause.camera", bias).and_then(|p| verify("pause.camera", &p, module.clone()).map(|()| p));
    let transient_id = point(&a, &hooks, "decorators.transient_id", bias).and_then(|p| verify("decorators.transient_id", &p, module.clone()).map(|()| p));
    let storage_restore = point(&a, &hooks, "decorators.storage_restore", bias).and_then(|p| verify("decorators.storage_restore", &p, module.clone()).map(|()| p));
    let dispatcher = point(&a, &hooks, "decorators.dispatcher", bias).and_then(|p| verify("decorators.dispatcher", &p, module.clone()).map(|()| p));
    let overlay_points: Result<Vec<Point>, String> =
        ["ui.hint_always_on", "ui.new_at_pos", "ui.ignore_input", "ui.template", "ui.template_slot", "ui.label"]
            .iter()
            .map(|id| point(&a, &hooks, id, bias).and_then(|p| verify(id, &p, module.clone()).map(|()| p)))
            .collect();
    let commander_update = point(&a, &hooks, "commander.update", bias).and_then(|p| verify("commander.update", &p, module.clone()).map(|()| p));
    // The wall id counter's offset, from new_wall's own code.
    let counter_offset = {
        let h = hooks.iter().find(|h| h.id == "walls.new_wall").ok_or("walls.new_wall is not in the catalog")?;
        let HookStatus::Resolved { addr, size } = h.status else {
            return Err("walls.new_wall not resolved".into());
        };
        let code = a.bytes_at(addr, size as usize).ok_or("walls.new_wall: no code in the file")?;
        let offset = analysis::incremented_field(code, addr).map_err(|e| format!("walls.new_wall: {e}"))?;
        usize::try_from(offset)
            .ok()
            .filter(|o| (1..0x1000).contains(o))
            .ok_or_else(|| format!("walls.new_wall: unlikely counter offset {offset:#x}"))?
    };
    // The menu's Invite button: optional, all or nothing.
    let ui_points: Result<Vec<Point>, String> = [
        "ui.main_menu_buttons",
        "ui.menu_button",
        "ui.menu_button_hover",
        "ui.menu_button_on_click",
        "ui.menu_button_node",
        "ui.node_used",
    ]
    .iter()
    .map(|id| point(&a, &hooks, id, bias).and_then(|p| verify(id, &p, module.clone()).map(|()| p)))
    .collect();
    let tab_points: Result<Vec<Point>, String> = [
        "ui.settings_tabs",
        "ui.settings_content",
        "ui.menu_button_force_highlight",
        "ui.esc_state_set",
        "ui.menu_button",
        "ui.menu_button_max_width",
        "ui.menu_button_align",
        "ui.menu_button_on_click",
        "ui.menu_button_node",
        "ui.node_used",
        "ui.hint_text",
        "ui.tweaker_width",
        "ui.tweaker_bool",
    ]
    .iter()
    .map(|id| point(&a, &hooks, id, bias).and_then(|p| verify(id, &p, module.clone()).map(|()| p)))
    .collect();
    for (id, p) in [
        ("app.update", &update),
        ("history.multiedit_serialize", &serialize),
        ("save.add_history_edit", &add_edit),
        ("history.process", &process),
        ("history.nuke_future_states", &nuke),
        ("walls.new_wall", &new_wall),
        ("walls.new_wall_with_id", &new_wall_with_id),
        ("decorators.subtype", &deco_subtype),
        ("decorators.try_get_subtype", &deco_try_get),
        ("decorators.history_state_from", &deco_from),
        ("history.mode_manager", &mode_manager),
        ("decorators.backup_system", &backup_system),
    ] {
        verify(id, p, module.clone())?;
    }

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
    let steam_slot = a
        .steam_import_slot(&map, analysis::STEAM_CALLBACK_IMPORT)
        .map(|s| bias.wrapping_add(s as usize));
    if steam_slot.is_none() {
        log::line("no import slot for Steam callbacks in this build: invites cannot be received");
    }
    steam::set_shutdown_slot(a.steam_import_slot(&map, steam::SHUTDOWN_IMPORT).map(|s| bias.wrapping_add(s as usize)));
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

        let with_id = InlineHook::install(new_wall_with_id.addr, walls::new_wall_with_id_entry(), Some(new_wall_with_id.size))
            .map_err(|e| format!("walls.new_wall_with_id: {e}"))?;
        let next = InlineHook::install(new_wall.addr, walls::new_wall_entry(), Some(new_wall.size))
            .map_err(|e| format!("walls.new_wall: {e}"))?;
        walls::set_hooks(next.trampoline(), with_id.trampoline(), counter_offset);

        let sub = InlineHook::install(deco_subtype.addr, decorators::detour_address(), Some(deco_subtype.size))
            .map_err(|e| format!("decorators.subtype: {e}"))?;
        decorators::set_hook(sub.trampoline(), deco_try_get.addr);
        let from = InlineHook::install(deco_from.addr, decorators::from_detour_address(), Some(deco_from.size))
            .map_err(|e| format!("decorators.history_state_from: {e}"))?;
        decorators::set_from_hook(from.trampoline());
        // Other players' entries go through the game's replay mode (see replay_mode).
        let h = InlineHook::install(mode_manager.addr, replay_mode::entry_address(), Some(mode_manager.size))
            .map_err(|e| format!("history.mode_manager: {e}"))?;
        replay_mode::set_trampoline(h.trampoline());
        let h = InlineHook::install(backup_system.addr, backup::system_entry_address(), Some(backup_system.size))
            .map_err(|e| format!("decorators.backup_system: {e}"))?;
        backup::set_system_trampoline(h.trampoline());

        match &transient_id {
            Ok(p) => match InlineHook::install(p.addr, preview::entry_address(), Some(p.size)) {
                Ok(h) => preview::set_trampoline(h.trampoline()),
                Err(e) => log::line(&format!("decorators.transient_id not hooked: {e}")),
            },
            Err(e) => log::line(&format!("decorators.transient_id not hooked: {e}")),
        }
        // Probes, only for a trace (TGCOOP_TRACE_DECORATORS).
        if backup::tracing() {
            match &storage_restore {
                Ok(p) => match InlineHook::install(p.addr, backup::restore_entry_address(), Some(p.size)) {
                    Ok(h) => backup::set_restore_trampoline(h.trampoline()),
                    Err(e) => log::line(&format!("decorators.storage_restore not hooked: {e}")),
                },
                Err(e) => log::line(&format!("decorators.storage_restore not hooked: {e}")),
            }
            #[cfg(unix)]
            match &dispatcher {
                Ok(p) => match InlineHook::install(p.addr, backup::dispatch_entry_address(), Some(p.size)) {
                    Ok(h) => backup::set_dispatch_trampoline(h.trampoline()),
                    Err(e) => log::line(&format!("decorators.dispatcher not hooked: {e}")),
                },
                Err(e) => log::line(&format!("decorators.dispatcher not hooked: {e}")),
            }
        }
        let _ = (&storage_restore, &dispatcher);
        match &overlay_points {
            Ok(p) => match p.as_slice() {
                [system, new_at_pos, ignore_input, template, slot, label] => {
                    match InlineHook::install(system.addr, overlay::entry_address(), Some(system.size)) {
                        Ok(h) => overlay::set_fns(
                            overlay::Fns {
                                new_at_pos: new_at_pos.addr,
                                ignore_input: ignore_input.addr,
                                template: template.addr,
                                slot: slot.addr,
                                label: label.addr,
                            },
                            h.trampoline(),
                        ),
                        Err(e) => log::line(&format!("ui.hint_always_on not hooked: {e}")),
                    }
                }
                _ => log::line("player list: unexpected hook list"),
            },
            Err(e) => log::line(&format!("no player list (Tab): {e}")),
        }
        match &commander_update {
            Ok(p) => match InlineHook::install(p.addr, commander::entry_address(), Some(p.size)) {
                Ok(h) => commander::set_trampoline(h.trampoline()),
                Err(e) => log::line(&format!("commander.update not hooked: {e}")),
            },
            Err(e) => log::line(&format!("commander.update not hooked: {e}")),
        }
        match &paused_camera {
            Ok(p) => match InlineHook::install(p.addr, pause::entry_address(), Some(p.size)) {
                Ok(h) => pause::set_trampoline(h.trampoline()),
                Err(e) => log::line(&format!("pause.camera not hooked: {e}")),
            },
            Err(e) => log::line(&format!("pause.camera not hooked: {e}")),
        }
    }
    log::line("hooks installed: app.update, history.multiedit_serialize, history.process");
    log::line(&format!(
        "hooks installed: walls.new_wall, walls.new_wall_with_id (wall id counter at +{counter_offset:#x}), decorators.subtype, history.mode_manager, decorators.backup_system"
    ));
    // SAFETY: as above (before the game runs).
    // SAFETY: as above (before the game runs).
    match unsafe { install_settings_tab(&tab_points) } {
        Ok(()) => log::line("hooks installed: the Co-op tab in the game's Settings"),
        Err(e) => log::line(&format!("no Co-op tab in the Settings: {e}")),
    }
    match unsafe { install_invite_button(&ui_points) } {
        Ok(()) => log::line("hook installed: ui.main_menu_buttons (the menu's Invite button)"),
        Err(e) => log::line(&format!("no Invite button in the menu: {e}")),
    }
    frame::set_steam_slot(steam_slot);
    glade::start_watch();
    control::start();
    net::start(build_id);
    Ok(())
}
