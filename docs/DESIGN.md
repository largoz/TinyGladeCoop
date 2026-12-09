# TinyGladeCoop design

Status of every claim is marked: **observed** (a command or file showed it, named next to
it), **derived** (reasoned from observations), **unknown**. Addresses are for the Linux
build 25804425 (executable SHA-256 `0ef51f29…8df6baf5`).

## The game

- Custom Rust engine on Bevy ECS 0.17.3 (`bevy_app`, `bevy_ecs`, `bevy_reflect`, ...; no
  `bevy_render`), Pounce Light's own renderer crates, FMOD, Steamworks through a fork of
  steamworks-rs 0.11. **Observed:** the game folder's `build-info/Cargo.lock`.
- Built by rustc 1.95.0 (`59807616e1fa2540724bfbac14d7976d7e4a3860`), LLVM 22.1.2,
  opt-level 3. **Observed:** `build-info/toolchain-info.json`, and the DWARF producer string.
- The Linux executable keeps its ELF symbol table (177,828 defined symbols) and
  line-tables-only DWARF: function names, inlining and source lines, **no types, struct
  layouts or parameters**. **Observed:** `readelf -S`, `nm`, a DWARF tag histogram of one
  compile unit (only `DW_TAG_subprogram` and `DW_TAG_inlined_subroutine`).
- Steam callbacks are pumped by manual dispatch (`SteamAPI_ManualDispatch_*` imports).
  **Observed:** `readelf --dyn-syms`.

## The edit history is the shared document

A save (`<data dir>/Steam/<SteamID>/saves/<uuid>/history.json`) holds global settings
(camera, time of day, fog, colors, ...) and `History { chain_index, history_start,
snapshots, edit_chain }`. `edit_chain` is a list of steps, each `{ "edits": [...] }`, and
the edits are semantic and reversible, for example `Tree::Place { index, tree }`,
`Wall: [[CreateWall { wall_index, after { curve, ... }, ... }]]`, `Color::Wall { wall_id,
from, to }`, `Path { points, is_additive, brush_size, blend_mode }`. **Observed:** the
structure (not the content) of one save.

In code (**observed**, symbol names and source lines):

| What | Function | Address |
|---|---|---|
| A step is committed and written to the autosave as JSON | `country_core::systems::save::save_game::add_history_edit_to_save_file` (save_game.rs:874-889) | `0x208dd20` |
| The step's type and its JSON serializer | `<country_core::resources::history::MultiEdit as Serialize>::serialize` (serde_json fork, rev 9bf7c40) | `0x2065200` |
| Append a step to the chain | `country_core::resources::history::History::add` (calls `nuke_future_states`) | `0x25798a0` |
| Undo, redo and replay commands | `country_core::systems::history::history_process::history_process` | `0x1ce4610` |
| Close an input recording | `country_core::systems::history::history_recording::history_finish_recording` | `0x22eecf0` |
| Parse a save | `country_core::systems::save::load_game::parse_saved_game_data` | `0x21a3710` |
| Per-subsystem replay | `replay_wall`, `replay_terrain`, `replay_path`, `replay_raster`, `replay_stairs`, `replay_water`, `replay_plant_paint`, `replay_auto_clutter` in `country_core::systems::history` | |

**Derived:** a step's JSON form is the game's own, versioned data contract (the save file
format), so the mod can carry steps as that JSON and never mirror the dozens of edit types
in its own code. Each copy of the game rebuilds geometry from steps itself.

## Architecture

```
            ┌──────────── player's game process ────────────┐
            │  Tiny Glade                                   │
            │    │ commit step ──► capture hook ──┐         │
            │    ▲                                ▼         │
            │  replay (redo path) ◄── apply queue ◄── agent ├──► transport ──► host
            │                     (main thread, App::update)│      (Steam P2P / direct IP)
            └───────────────────────────────────────────────┘
                    ▲ local control socket (JSON)
                 tgcoop CLI (host / join / status / invite)
```

- **Host-ordered op-log.** The host's order of steps is the truth. A client sends each
  local step to the host; the host appends it to the shared order and broadcasts it;
  every game replays steps in that order. Steps that two players commit at the same time
  are the hard case (both games assign the same `wall_index`, for example). It is designed
  and tested without the game first, against a model of the history (the playbook's
  fake-world and fuzzer approach), before any game client runs.
- **Seams** (from the owner's design rules):
  - *Code:* the platform-specific parts sit behind adapters: how the agent is loaded
    (`LD_PRELOAD` on Linux, a loader on Windows), how hook addresses are found (ELF
    symbol table; PDB or byte signatures on Windows), where Steam lives.
  - *Data:* the wire protocol is versioned; game steps travel as the game's own JSON.
  - *Process:* everything is drivable from the CLI with `--json`; the running agent is
    controlled over a local socket by the same CLI.
  - *Trust:* the agent refuses to start on a build where a required hook does not
    resolve (`data/hooks.toml`), instead of guessing.
- **One source of truth:** hook points live only in `data/hooks.toml` and known builds
  only in `data/builds.toml`, embedded into the CLI and the agent at compile time and
  checked by tests.

## Networking

- Steam: a lobby per session (friends join from the Steam overlay or an invite), traffic
  through `ISteamNetworkingMessages` (Valve's relay, no port forwarding), all under the
  game's own app id. The game pumps callbacks by manual dispatch, so the agent sees them by
  wrapping `SteamAPI_ManualDispatch_GetNextCallback` (an import: interposed by the loader).
- Direct IP: for LAN, VPN and the automated tests on one machine.

## Unknowns

- Whether two copies of the game run at once on one PC and one Steam account.
- Whether `XDG_DATA_HOME` moves the game's data folder on Linux.
- What the game's package integrity check (`tg-integrity-report`, `tg-package-integrity`)
  does when a library is injected.
- The Windows executable: whether a PDB ships with it; otherwise hook addresses come from
  byte signatures matched against the Linux build's named functions.
- A macOS build.
