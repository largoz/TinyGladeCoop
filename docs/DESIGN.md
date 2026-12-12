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

### Layouts read from the game's code (build 25804425)

All **observed** in the disassembly of the named functions (`tools/annotate.py`: every
instruction with its inlined function and source line). Layout of `std` and `bevy_ecs`
types also follows from compiling the same versions with the same rustc.

| Type | Layout | Evidence |
|---|---|---|
| `Vec<T>` | `{cap @0, ptr @8, len @16}` | `add_history_edit_to_save_file` builds one on its stack |
| `History` | `edit_chain: Vec<MultiEdit>` @0x00; `snapshots: Vec<HistoryChainSnapshot>` @0x18; step being recorded `Option<MultiEdit>` @0x30 (None = cap `0x8000000000000000`); a step count clamped to the chain length @0x58; random identity `u64` @0x60 (renewed on every change); **`chain_index: i32` @0x68** (current step, -1 = none; redo future = `edit_chain[chain_index+1..]`); two more 32-bit fields @0x6c, @0x70 | `History::nuke_future_states` (reset path writes every field), `History::add` |
| `MultiEdit` | 40 bytes: `edits: Vec<EditType>`, an `Arc<_>`, a `Box<StairsHistoryDiff>` (0x60 bytes) | stride 0x28 in `nuke_future_states`; construction in `History::add` |
| `History::add(&mut self, edit: EditType, ..)` | appends **one edit** to the step being recorded | `History::add` (rsi = edit, discriminant compared with 7) |
| `HistoryCmd` | **4 bytes**; byte 0 two-valued (2 = `None` niche), byte 1 an enum (4 is special), byte 2 used separately | `history_process` reads `PendingHistoryCommands` with 32-bit loads |
| `PendingHistoryCommands` | resource holding `VecDeque<HistoryCmd>` `{cap, ptr, head @0x10, len @0x18}` | `pop_front` inlined in `history_process` |
| `Messages<HistoryCmd>` | two buffers (ptr/len @0x08/0x10 and @0x28/0x30), message counter @0x40; `MessageInstance<HistoryCmd>` 16 bytes (so `bevy_ecs` without `track_location`) | `MessageReader` inlined in `history_process` |
| `history_process(..)` | rdi = `ResMut<History>`, rcx = `MessageReader<HistoryCmd>`, rsi/rdx/r8/r9 + stack = other params; `ResMut` = `{value, added, changed, last_run @0x18, this_run @0x1c}` | prologue of `history_process` |

### Applying a remote step (plan, not built yet)

1. Parse each edit with the game's `<EditType as Deserialize>::deserialize` (0x2065110,
   one instantiation; the serde_json reader type it expects is still to be read).
2. Assemble the 40-byte `MultiEdit` (edits + the two runtime-only fields, built the way
   `History::add` builds them).
3. From a hook on `history_process` (runs every frame, main thread): if no local
   recording is in progress, call the game's `nuke_future_states`, push the step onto
   `edit_chain`, queue a Redo `HistoryCmd` in `PendingHistoryCommands`; the game's own
   replay systems build it.
4. Persist it with the game's `add_history_edit_to_save_file`, with capture suppressed
   for that call (no echo back to the network).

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

- **Order:** the host orders every entry (step, undo, redo); clients propose theirs with
  the order they assumed, and roll back what loses a race (`tgcoop_core::session`).
- **Local entries** are read from the edit chain on the game's history thread
  (`history_process`): a new step at the top (written as JSON by the game's own
  `<MultiEdit as Serialize>::serialize`), the index moving back (undo) or into an
  untouched future (redo). Ordering them there, not from the autosave thread, keeps a
  glade copy and the order in step.
- **Joining:** the joiner says hello without a resume point; on its history thread the
  host builds a copy of the open glade (its `history.json` with the live chain and no
  snapshots, plus `meta.json` and the pictures) at the current point of the order, and
  sends it in pieces. The joiner installs it as a new glade (`saves/<new uuid>`), writes
  `relaunch.json`, and quits the game (SIGTERM / WM_CLOSE: the game saves and exits).
  `tgcoop` starts the game again with `--mc <script>` whose `LoadSession(id: ...)` opens
  that glade (the game's own start-up script), and the agent resumes: the host welcomes it
  at the copy's point and sends every entry ordered since.
- **Opening a received glade without a restart (0.3.5):** players took the restart for a
  crash. The game's script runner (`MetaCommander`, what `--mc` feeds) is a Bevy system,
  `commander_update(ResMut<MetaCommander>, ...)`, run every frame; its queue is a
  `VecDeque` of 48-byte commands at the start of the MetaCommander. A test copy started
  with a probe script showed how the game stores `LoadSession`: tag 0 in the first word,
  the glade's UUID as 16 raw bytes, then its parameters. The agent adds that command to
  the queue from a hook on the system's entry (exclusive access) and the game opens the
  glade as its Load menu does, saving the one it leaves; the agent then says hello with
  the resume point on the same connection. The restart stays as the fallback (no hook,
  or `TGCOOP_RESTART_TO_JOIN`). Checked with two test copies: join and follow without a
  restart, same game process (`tools/follow-test.sh`, 14 of 14).
- **Gate:** while a session runs, entries are sent and applied only when the session's
  glade is the open one. Which glade is open comes from the game's own log
  (`AsyncSaveCmd::OpenFile(SessionId(..))` / `CloseFile`, read from `game.log`, which
  tgcoop writes): the session locks (`tmp/session-locks/<uuid>.lock`) cannot say, since
  after the player loads another glade the game still holds the first one's lock (0.3.4;
  seen 2026-12-10, when a host's steps from another glade reached the joiner and broke
  their copy). Without the log, the lock that appeared last.
- **The session follows the host (0.3.4, protocol 3):** when the host loads another glade,
  every player is told (`Moving`), keeps the glade they were in (saved when their game
  restarts), receives a copy of the new one and restarts into it, as when joining. A
  player who loads another glade leaves the session (`Bye`); a new invite brings them
  back. Loading a glade empties the history before the game logs the change, so a
  divergence first waits a few seconds for a glade change that explains it; only then
  does it end the session. Queued entries of the old glade are dropped. Checked with two
  test copies (`tools/follow-test.sh`: 12 of 12).
- **Steam:** rich presence `connect = "+tgcoop_join <steam id>"` makes a player joinable
  (friends list "Join game", "Invite to game", or `tgcoop agent invite` for the overlay
  dialog). The game pumps Steam callbacks by manual dispatch through one import slot of
  `SteamAPI_ManualDispatch_GetNextCallback` (Linux GOT, Windows IAT); the agent swaps that
  slot for a wrapper that sees `GameRichPresenceJoinRequested_t` (337) and
  `SteamNetworkingMessagesSessionRequest_t` (1251, accepted for friends). Traffic is
  `ISteamNetworkingMessages` on channel 7, reliable, fragmented above 400 KiB.
- **Steam overlay on Linux:** `tgcoop` starts the game outside Steam, so it adds the
  overlay itself (`gameoverlayrenderer.so` in `LD_PRELOAD`, the overlay's Vulkan layer on).
  The overlay reads the mouse and keyboard through Xlib only, so the game is started with
  `SDL_VIDEODRIVER=x11` (unless the player set a driver): over Wayland, which the system's
  SDL2 (sdl2-compat over SDL3) picks on a Wayland desktop, the overlay shows but cannot be
  clicked or closed. As a second guard the agent opens the invite dialog only when the
  game's SDL reports `x11` (`SDL_GetCurrentVideoDriver`), else Steam's friends list.
- **Invite format (0.3.3):** Steam appends a host's `connect` value to the game's command
  line when an accepted invite starts the game, and the game's argument parser refuses
  anything it does not know ("Invalid Launch Options: unexpected argument '+tgcoop_join'",
  seen 2026-12-10). The value is therefore made of the game's own options:
  `--skip-splash --panic-repro-rewind <host steam id>` (the rewind count is read only in
  panic repro mode). Checked on a test copy: the old value stops the game with that
  dialog, the new one reaches the glade. Agents still read the old value.
  `tgcoop_core::steam::connect` holds the format.
- **Started by Steam (0.3.3):** with Tiny Glade's launch options set to
  `"<tgcoop>" steam %command%` (`tgcoop doctor` prints the line), Steam's Play button and
  accepted invites go through tgcoop: it finds the game in Steam's command, takes the
  invite out of the arguments and hands it to the agent (`TGCOOP_JOIN_STEAM`), keeps
  Steam's environment (its overlay, and on Linux the sniper container Steam runs the game
  in) and supervises the game as `play` does. Checked on Linux with a test copy started
  by `tgcoop steam` inside Steam's sniper container (`SteamLinuxRuntime_sniper/run`):
  the agent loads ahead of Steam's overlay, and the invite becomes the agent's join.
  Not tested: Steam's own launch with the launch options set, and Windows.
- **Direct TCP:** LAN, VPN and the automated tests on one machine.
- **Build check:** peers must report the same Steam build id of the game.

## Wall ids (0.3.2)

A player's tools take a new wall id from `InnerWalls::new_wall`: a counter field of
`InnerWalls` (+0xc0 in build 25804425 on both platforms), plus one. Replay (undo, redo,
loading, and every step applied from another player) creates walls through
`InnerWalls::new_wall_with_id` with the id the step holds and leaves the counter alone;
only loading from a snapshot (`init_game_state_from_snapshot` -> `InnerWalls::load_state`)
sets it, to the highest id loaded. So after another player's new wall the counter is
behind, and the next local wall (drawing one, or moving one: the tools rebuild it under a
new id) reuses an id. The game panics: `publish_public_wall_state.rs:200 assertion failed:
!is_adding` (seen 2026-12-10, a joiner moved the tower the host had just built), or
`Duplicate wall id` in `inner_walls`.

The agent hooks both functions with register-preserving entry stubs: `new_wall_with_id`
records the highest id replayed, and before `new_wall` runs the counter is raised to it.
The counter's offset is read from `new_wall`'s own code (`analysis::incremented_field`:
load, +1, store back; `tgcoop analyze counter`). Both hooks are required. Checked on a
test copy: a remote wall with the counter's next id, then a local tower: 0.3.1 panics with
the same assertion, 0.3.2 gives the tower the next free id and goes on. Trees need no help:
`TreeStorage::insert` raises its own counter.

## A host that goes silent; notices in the game (0.3.13)

A host whose game crashed, froze or lost its connection said nothing, and its players stayed
"live" (2026-12-11: a player's game still showed the session 20 minutes after the host had
gone). Now there is a heartbeat (protocol 4): every 5 s a player sends `Ping`, and the host
answers `Pong` (players and joiners alike). Any message counts as a sign of life. A player that
has heard nothing from its host for 30 s leaves the session (the glade is kept, the game is free
for a new invite); a host lets go of a player or joiner it has not heard from for 30 s. 30 s
leaves room for a large glade in Steam's send queue ahead of the answer (a 940 KB glade took
4 s). Peers of protocol 3 are refused at the handshake ("update TinyGladeCoop").

What happens is shown in the game: a grey plate like the player list (`overlay::notify`, same
hint-plate template, on the left; the Tab list moves below it while it shows), for 8 s, in the
game's language (`tgcoop_core::i18n::NOTICES`, English, Ukrainian, Russian; present-tense verbs,
as the past tense would need the player's gender): a player joins or leaves (the host sees it
from its own session, a player from the host's `Msg::Players`), the connection to the host or a
player is lost, the session is over (the host refused or closed the game).

Checked on two test copies (TCP): the host's game frozen (`SIGSTOP`: its connection stays open
and it says nothing, as a hung game or a dropped link), the player noticed after 29 s, left with
its glade and showed "Lost the connection to Host. The glade stays yours."; the host, resumed,
let the player go ("Зв'язок із Friend втрачено"); the host showed "Friend приєднується до сесії"
on the join. Before, nothing noticed it (the live case above). Not yet seen over Steam.

Next (the owner's design, 2026-12-12): with consent, in the open. A host that comes back (or
opens another glade) is asked whether to invite the players it played with; each of them gets
an offer to join. Steam allows it: `ISteamFriends::InviteUserToGame` sends a friend (or a member
of a shared Steam group) an ordinary Steam invite, which they accept or not; a running game gets
it as `GameRichPresenceJoinRequested_t`. Players who are not the host's friends can only get the
mod's own offer over Steam networking, and only while their game runs.

## A game update the mod does not know: the game starts without it (0.3.13)

Before, nothing checked the game's build at start. After a game update the agent either did
not start (a required hook missing: the player saw only a line in the console) or, worse, found
its functions by name on a build whose data layouts had moved, and could crash the game. Now
`tgcoop` identifies the executable (SHA-256; `tgcoop_core::game::identify`, about 1 s for the
Linux executable of 487 MB) and starts the agent and the code mods only on a build the catalog
lists as `testing` or `supported` (`data/builds.toml`). On any other the game starts on its own,
and the player is told in English and Ukrainian: a window on Windows (the game starts when it is
closed), a desktop notification on Linux (`notify-send`), and the console. Testing a new build:
`TGCOOP_ALLOW_UNKNOWN_BUILD=1`. Players of different builds still cannot play together (the
handshake compares builds).

Checked on a test copy: told the build is unknown (`TGCOOP_TEST_UNKNOWN_BUILD=1`), the game
started without the agent (no log line, no LD_PRELOAD) and the message was on the console; the
same copy without it loaded the agent as before. The Windows window is not yet seen on Windows.

## Code mods next to tgcoop (0.3.12)

The owner's decision (2026-12-12): what is not co-op stays out of the co-op mod, and `tgcoop`
loads several mod libraries lying next to it (later a common core for Tiny Glade code mods, to
be published for other modders). So `tgcoop` loads, after its agent, every library in the
`mods` folder next to the agent (`.dll` on Windows, `.so` on Linux; by file name; the folder
`TGCOOP_MODS_DIR` names instead, for tests). Linux: each goes into `LD_PRELOAD` through a link
without spaces, as the agent does. Windows: each is loaded into the suspended game like the
agent and its exported `tgcoop_start` runs before the game resumes; a mod that does not start
is reported and left out, the game goes on.

A mod built this way finds the game's functions and hooks them with this repository's crates
(`tgcoop-core`'s analysis and hook list format, `tgcoop-hook`); until a common core holds that
start-up once, each mod repeats it (on Windows about a second at the game's start). A mod
must refuse to hook a function whose bytes differ from the executable file (another mod hooked
it first): hooking one function twice needs the core's chaining. Checked on a test copy with a
mod in the folder (found next to the agent and through `TGCOOP_MODS_DIR`; loaded before the
game's `main`), and on Windows by a player (2026-12-12).

The game's own mods cannot replace its texts: a replacement mod with `assets/lang/uk-UA.yml`
(the game's modding guide says mods can replace "almost anything under assets/") was enabled
for a glade on a test copy; the game reported the mod active (1 file), and the menu kept the
game's text, after applying and after a restart.

## A new game settles before the host's glade opens (0.3.11)

A player whose game had never run before (a new profile) and who joined at once crashed the
game: test copies with a new profile, 2 of 2 (2026-12-12), `PANIC ... collision/world.rs:2500:50:
Option::unwrap() on a None value` in the stairs system (`calculate_distortion_from_structural_graph`
→ `iter_shape_overlaps`), the game's frame 18. The agent had asked the game to open the host's
glade (`LoadSession`) as soon as the game showed an open glade: its first frame, while a new
profile's first glade was still being built (its pre-placed trees enter the history at frame 2).
A copy with a profile did the same at its first frame without a crash.

Now the received glade waits until the game's open glade has been open 180 of the agent's frames
and 3 s (`net::settled_open_glade`, counted from when that glade opened, so a game that has run a
while loses nothing). Checked: new-profile copies joined at the game's frame ~181 without a crash.
Why loading that early breaks the game's collision world is not known.

## The player list on Tab (0.3.11)

While the player holds Tab, a plate lists who is in the session: "Players · N", then the
host and each player by name, the local player marked "(you)", a player still receiving the
glade "(joining)"; outside a session one line says so. Words in all three of the mod's UI
languages (`tgcoop_core::i18n::PLAYER_LIST`: en, uk, ru; others English).

It is drawn in the frame of the game's always-on hint system (`hint_draw_always_on`, optional
`ui.hint_always_on`), whose first argument is `ResMut<MeiContext>`: the agent's entry stub marks
it changed and adds a root node with the game's own calls, `MeiContext::new_at_pos` (UI units,
window height 1000, x the left edge; size from the content), `ignore_input`, the game's hint
plate template `other/hints/always_on/hint` (grey `0x505050a0`, rounded), its slot `rows`, and
a `label` per line. So the plate looks like the game's hints and does not take clicks. It sits on
the left, above the game's hints (x 25, y 140). On Windows the extra-data pointer of
`new_at_pos` comes between (x, y) and (w, h) (read from the Windows code).

Tab is read from the keyboard state, not from events: SDL's `SDL_GetKeyboardState` on Linux;
`GetAsyncKeyState(VK_TAB)` on Windows, only while the game's window is the foreground window.
Not with Shift (Shift+Tab opens Steam's overlay). The game itself uses Tab only with its hidden
developer hotkeys on (`internal_hotkeys`: a "HAAAAX" window on the left, per the game's modding
guide); there the two would show together.

Who is in the session: the host knows; it tells its players (`Msg::Players`: number, name,
joining) whenever that changes, checked every frame. A player lists the host, then the others
as told, itself by its player number. An older host never tells, and a player then lists the
host and itself; an older player ignores the message (unknown). Names are Steam's, anyone's
choice: the list drops control characters and invisible formatting (bidi overrides,
zero-width), joins runs of spaces and cuts a name at 24 characters.

Checked on test copies (2026-12-12): host and a player in a session (English and Ukrainian), then
a third player (a test client speaking the protocol over TCP): the host lists three, the player
lists the host, itself "(you)" and the third; when the third leaves, both list two. A name with
combining marks (the owner's Steam name) renders and fits. Not yet checked with a real Tab
press (synthetic key events do not reach the keyboard state: tests force the list on with
`TGCOOP_TEST_PLAYER_LIST=1`) nor on Windows.

## The Co-op tab in the game's Settings (0.3.9)

The Settings screen (`do_gui_escape_menu_settings`) fills its template's slots with closures
every frame it shows. One draws the tab row: per tab `menu_button(text)`, `max_width(280)`,
`align(2)`, `on_click(sound 4)`, `force_highlight(current)`, and `NextEscMenuState::set` on a
click. Another draws the current tab's rows (`ui_settings_game`, `ui_settings_audio`...), each a
`tweaker` ("label < value >"); for Yes/No settings `tweaker::<bool>(node, label,
&HintTracker::text(tracker, 1, 0), TweakerWidth::default(), &mut bool) -> changed`, the tracker
being the closure's env[2]. All of this was read from the Linux code and checked against the
Windows build (same layouts; on Windows the f32 goes on the stack after the hint).

The agent (`settings_tab.rs`) adds a CO-OP tab after the game's with the same calls; while it
is current the game's tabs get `force_highlight(false)` and the content closure draws the mod's
rows instead (the game's Yes/No row on the mod's own bools, so the values read "Yes/No" or
"Увімкнути/Вимкнути" in the game's language). Any `NextEscMenuState::set` (another tab, Back,
closing) makes the game's tab current again. Settings are kept in `coop-settings.json` next to
the agent's log (`tgcoop_core::settings`; a missing or broken file means the defaults).

Rows: "Follow the host" (a player: when the host opens another glade, go along; off: stay in the
shared glade, say Bye, leave) and "Share my glades" (the host: off ends the session where it
opens another glade; the players keep the shared glade). More rows come with their features
(join requests, notifications, the player list). Tab names in all 15 languages, row labels in
English, Ukrainian and Russian (others show English).

Checked on a test copy: the tab shows and fits in English and Ukrainian (seven tabs on one row),
the rows draw and switch, the file is written; `tools/follow-test.sh` in three modes
(`TGCOOP_FOLLOW_MODE=follow|nofollow|noshare`, each copy gets its settings before it starts):
follow 16/16, nofollow 11/11 (t2 told, stays, the host learns), noshare 10/10 (session ended,
t2 told and stays).

## The others are told when the game quits (0.3.9)

A host that closed its game went unnoticed by its players until they sent something (live,
2026-12-11: the player's agent still showed the session "live" 20 minutes later). The agent's
guard on `SteamAPI_Shutdown` now first tells the others (a player says Bye; a host sends its
players "the host closed the game: the session ended") and waits up to 0.5 s for the send queue
to empty, then lets Steam shut down. A player told so is free again (joinable, a new invite
works), as after a lost connection. `tools/pause-test.sh` checks it (11/11): "the quitting host
told the player".

## A crash on Windows leaves its address in the agent's log (0.3.8)

0.3.7 crashed three times at start on a player's Windows machine (2026-12-11, 22:04-22:06),
then started fine twice; the game's crash reports (its DEBUG log) end 0.5-1.3 s after the
first frame with no address, and the minidump is not kept. In those three runs the agent's
log stops at "first App::update" with no "Steam ready" line, which every working run has in
the same second. Cause not found.

The Windows agent now registers a vectored exception handler first: for an access
violation, illegal instruction, divide by zero, fast fail or heap corruption it writes the
code, the faulting address as module+offset, the address read or written, and up to 16
return addresses on the stack (within the thread's own stack limits) that fall in the game,
the agent or steam_api, at most four times per run, and lets the exception go on unchanged.
A first-chance exception the program handles itself is logged too. Checked under Wine
(`tools/wine-crash-test.sh`: a stand-in exe loads the agent and writes to 0x10; the line
names `tiny-glade.exe+0x1b50, writing 0x10`, and objdump puts that offset on the faulting
store); the test fails with the handler not installed.

## Steam messages wait for room in Steam's send buffer (0.3.8)

Steam keeps at most 512 KiB of unsent data per peer (`k_ESteamNetworkingConfig_SendBufferSize`,
default) and refuses more with `k_EResultLimitExceeded` (25). The host sends a glade as parts
of 256 KiB (~350 KB as base64 JSON) back to back. Live on 2026-12-11: a Windows host's glade
of 939 012 bytes (445 steps); the host's log shows three `Steam refused to send (EResult 25)`
per attempt, and the joiner got 275 355 of 939 012 bytes (the first part, 262 144, plus the
small files after it) and stayed in its own glade ("the glade arrived incomplete"). Glades
under ~500 KB had always gone through.

0.3.8: `steam::send` only queues the message (per peer, in order, as Steam-sized pieces) and
returns; a sender thread (`tgcoop-steam-send`) sends the pieces and, when Steam has no room,
leaves the piece first in the queue and tries again 10 ms later. Other peers' pieces are not
held up. Any other refusal drops that peer's queue (logged); a peer that takes nothing for
120 s loses its queue (logged). No game thread waits on Steam any more. `status` shows
`steam_send` (pieces queued, waits for room). Unit tests on the queue logic (`pump`): a peer
out of room keeps its pieces in order and another peer goes on; checked to fail when a
refused piece is given up, as before. Not yet seen live (needs two Steam accounts). `tools/follow-test.sh` (TCP) 16 of 16 with 0.3.8.

## Other players' entries replay in the game's replay mode (0.3.7)

The decorator crashes of 0.3.3 to 0.3.6 ("No entry in DerivedDecoratorSubtypes", "Attempting
to capture a DecoratorHistoryState of a preview") had one cause, found with a frame-by-frame
trace on a test copy (`TGCOOP_TRACE_DECORATORS=1`):

- A decorator tool (place, move, rotate...) shows its preview by changing the real
  `DecoratorStorage`. When it is picked it asks for a backup of all decorator state
  (`DecoratorBackup`: the storage, three derived tables, the deferred op events, the
  stairs), and while the player hovers it asks every frame for that backup to be restored
  before it draws the preview again. `system_decorator::backup::create_or_restore_decorator_backup`
  serves the requests (`DecoratorBackup` +0x282 request: 1 create, 2 restore; +0x281 held;
  +0x280 drop after this run). Traced: one restore per frame while the window tool hovers
  a wall.
- The game's own undo never replays into a held backup: `mode_manager` sets `AppMode` to
  `Replay` (9) and sends the command in the same run; the tool dispatcher sees the mode,
  `ui_decorator_inactive` calls `DecoratorBackup::clear`, and only then does `history_process`
  take the command. `finish_replay` gives the player their tool back once the pending
  commands and the replay buffer are empty, and the tool takes a new backup. Traced: undo
  and redo with the window tool hovering (mode 6 → 9 → 6, backup dropped the frame of the
  switch, a new one 15 frames later).
- Before 0.3.7 the agent queued another player's step straight into the pending history
  commands. Traced (old path, a remote window while the window tool hovers): the replay
  wrote the storage at frame 444 with the backup held; every frame after, the restore put
  back the state from before the window, while other tables kept it. The next lookup of the
  window from the placement tool panicked (frame 550 in that run). The same mechanism lets
  the replay meet the preview itself (`decorator_edit.rs:183`, the owner's door crashes).
  Not checked: whether, without a panic, the window stays missing from that player's world.

0.3.7 replays another player's entry the way the game replays an undo. Hook
`history.mode_manager` (required): at the entry of `mode_manager` (first parameter
`ResMut<AppMode>`: value @0, changed tick @0x10, this run @0x1c, the same on Linux and
Windows), when another player's entry waits and the mode is not `Replay`, `LoadGame` (10) or
`Photomode` (16), the agent writes the change tick and `Replay`, as the game's own code does.
The entry is applied in `history_process` only while the mode is `Replay` and no decorator
backup is held or asked for (hook `decorators.backup_system`, required: the backup is the
system's 8th parameter on both builds). In `Photomode` entries go as before (no previews;
the replay mode would end it). While the player holds the left mouse button (dragging), the
switch waits up to 300 frames. An entry also waits a frame when the player's own undo or
redo is unread in the same frame (it would otherwise be mixed with it).

Checked on a test copy (the window tool hovering a tower, then another player's window on
the same wall, then local windows placed next to it; and variants: the remote window while
the cursor moves, two remote windows in a row, a remote step with the wall tool held):
before, the first scenario panicked in the first run (frame 550, `DecoratorId(1126)`); with
0.3.7, 0 panics in 4 runs and 9 remote entries, each time `Replay` set in the frame the
entry was taken, the tool's backup already dropped in that frame (`waited_for_tools: 0`),
the replay never met a preview (`previews_passed: 0`), and the player's tool came back
afterwards (window tool 6 → 6, wall tool 1 → 1).

The check is kept as `tools/decor-test.sh` (one test copy, the scenario above). Its main
check is the defect itself, counted by the agent: replay writes to the decorator storage
while a tool holds its backup (probe on `DecoratorStorage::restore_decorators`, installed
with `TGCOOP_TRACE_DECORATORS`). Calibrated: with `TGCOOP_TEST_OLD_REMOTE_ROUTE=1` (the route
before 0.3.7) it fails (1 such write; that run did not panic, which is why "no panic" was a
weak measure); with 0.3.7 it passes 15 of 15 checks in 3 runs. Also run with 0.3.7:
`tools/follow-test.sh` 16 of 16, `tools/pause-test.sh` 10 of 10.

Not verified: the wait for a held mouse button (`SDL_GetMouseState`): the tests' synthetic
SDL events do not change SDL's button state, so only a real mouse can show it. A remote
entry during a test drag was replayed without a panic.

Removed with it: the provisional entries 0.3.6 wrote into `DerivedDecoratorSubtypes` after
every run of its derive system (hooks `decorators.derive_system`, `decorators.subtype_insert`).
The 0.3.6 measure "2 panics in 18 runs" was wrong as a measure of the fix: the panic needed a
local placement to touch the reverted window in a narrow window of frames, so runs without a
panic did not show the defect gone. Kept as last-resort nets, which log when they act: the
hook on the out-of-line `subtype` (answers a remote decorator's plain wall variant on a
miss) and the preview flag cleared for `DecoratorHistoryState::from` (below).

## Decorator subtypes (0.3.3)

The game derives each decorator's subtype from where it sits (a cottage window low on a
wall is a balcony door; 26 subtypes, `DecoratorSubtype`) into `DerivedDecoratorSubtypes`
(system `derive_decorator_subtypes`). Wall building asks `DerivedDecoratorInfo::subtype`,
which panics on a missing entry: `No entry in DerivedDecoratorSubtypes for
DecoratorId(63)` (a Windows host, 2026-12-10, a second after the joiner's window arrived).
The game's own decorators always have an entry before walls are built (the tool derives
it during the placement preview; undo keeps it), but one from another player has none
until the derive system runs, and the two systems have no fixed order. The agent hooks
`subtype`: on a miss for a decorator that came in a remote step it answers the plain wall
variant of the decorator's family (from the step's `ty`); the game writes the real
subtype when it derives it. Checked on a test copy with the answer forced for remote
decorators (`TGCOOP_TEST_PROVISIONAL=1`): 26 provisional answers, walls and windows built,
no panic. The race itself did not happen on this machine in four runs (not reproduced).

Also found: a remote decorator change on a wall where the local player previews a
decorator panics (`decorator_edit.rs:183 Attempting to capture a DecoratorHistoryState of
a preview`); the game clears previews before its own undo/redo. Fixed in 0.3.7 (above).

## Plan

- ~~An **Invite** button in the game's main menu~~: done (0.3). The agent hooks the closure
  that builds the menu's Continue/New/Load column (`ui.main_menu_buttons`) and adds a
  button with the game's own widget calls (`menu_button`, `decorate_hovered`, `on_click`,
  `Node::used`). Its label follows the game's language (`last_used_locale`): all 15 of
  the game's languages (0.3.1), with Steam's own word for the action
  (`tgcoop_core::i18n::INVITE`; `doctor` names any game language missing from it).
  Pressing it opens Steam's invite dialog, or Steam's friends list when the overlay is
  off or cannot take input (see "Steam overlay on Linux"). Checked on a Linux test copy:
  a click on it counts and a click elsewhere does not. Not yet seen on Windows.
- Per-player undo (deferred by the owner: one shared history for now).
- **Mod settings in the game's Settings** (owner, 2026-12-10): a tab of the mod's own
  options, drawn with the game's widgets like the Invite button. First options, for the
  host: "share my glades" (on: when the host loads another glade the players follow it,
  as 0.3.4 does; off: the host stops hosting when it leaves the shared glade, and the
  session ends or passes to another player). For a player: "follow the host" (on: go
  with the host to its new glade, as 0.3.4 does; off: stay in the shared glade, which is
  theirs to keep, and leave the session until a new invite; or "ask each time": an
  in-game question when the host moves). More options later.
- **Passing the host role** to another player when the host leaves (closes the game, or
  does not share the glade it moves to).
- Weather, time of day and fog are not shared yet (resources `TimeOfDay`, `Weather`;
  not in the history).
- **Invite from anyone (0.3.6):** the Invite button shows for players too; a player's
  invite names the host (and its rich presence does too), and the player tells the host
  (`Inviting`), which then accepts non-friends for 10 minutes. Checked with two test copies
  (the button, the message); the Steam part needs two accounts.
- **Pause (0.3.5):** while the game is paused, other players' entries wait
  (`pause.camera`: `paused_main_camera_update` runs only while paused; and the pause
  menu's own column). Checked with two test copies (`tools/pause-test.sh`).
- **Steam shutdown (0.3.5):** the game's import of `SteamAPI_Shutdown` points at a guard
  that stops the agent's Steam calls first (a crash after "Shutdown complete" was seen
  once; not reproduced on test copies, so not proven to be this).
- **Started from Steam:** `%command%` is Steam's whole chain (`steam-launch-wrapper`,
  `reaper`, the sniper container's entry point, then the game); `tgcoop steam` still
  starts the game itself, outside the container. To do: run Steam's chain.

## Unknowns

- Steam P2P between two accounts (untested: one account here).
- Whether `WM_CLOSE` makes the Windows game save and quit like SIGTERM does on Linux.
- What the game's package integrity check (`tg-integrity-report`, `tg-package-integrity`)
  does when a library is injected.
- A macOS build.
