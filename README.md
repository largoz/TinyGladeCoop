# TinyGladeCoop

Online co-op for [Tiny Glade](https://store.steampowered.com/app/2198150/Tiny_Glade/):
build the same glade together with friends, each with your own camera, on Linux and
Windows.

Unofficial fan project. Not affiliated with or endorsed by Pounce Light. No game files are
included or changed: the mod is a small library loaded into the game at launch.

> **Status: first playable test version (0.2).** A friend joins your glade through a Steam
> invite and you build together. Tested end to end on Linux between two copies of the game
> (direct connection); the Steam connection itself and the Windows agent inside a running
> game are not tested yet. See [Status](#status).

## How it works

Tiny Glade stores a glade as its edit history: every wall, path, roof, tree or color
change is one undoable step (a `MultiEdit` in the game's code), and the game rebuilds the
world by replaying those steps. TinyGladeCoop uses that history as the shared document:

1. When a player commits a step, undoes or redoes, the mod sees the edit chain change and
   writes the step as JSON with the game's own serializer.
2. The step goes to the host, who puts every player's steps into one order.
3. Each player's game replays the steps it receives through the game's own undo/redo
   machinery, so the geometry is built by the game itself.

Joining: the friend accepts a Steam invite; the host's game copies its glade (from its
live history) and sends it; the friend's game installs it as a new glade, restarts into
it and catches up with everything built meanwhile.

Friends connect through Steam (an invite or "Join game"; traffic relayed by Valve, no
port forwarding) or by direct IP (LAN, VPN, or an open port).

Playing: start the game with `tgcoop play` (on Windows: double-click `tgcoop.exe`) and
keep its window open; invite friends with the **Invite** button in the game's main menu
(or from Steam). Player instructions (Ukrainian and
English): [dist/ЯК-ГРАТИ.txt](dist/ЯК-ГРАТИ.txt).

Details and evidence: [docs/DESIGN.md](docs/DESIGN.md).

## Status

| Part | State |
|---|---|
| `tgcoop doctor`, `analyze` | Work on build 25804425, Linux and Windows executables |
| Agent in the game, Linux | Works: hooks installed before `main`; steps, undo and redo seen on the game's history thread and replayed on the others |
| Joining a glade | Works on Linux (direct connection, two copies of the game): copy sent, installed, game restarted into it, session resumed; then undo, redo and new steps from both sides arrive, and both saved chains are equal step for step (`tools/join-test.sh`) |
| Steam invites and P2P | Works between two Steam accounts (first live game, 2026-12-10, Linux and Windows, each side hosting once): invite, glade copy, restart into it, live session, steps both ways |
| Windows | Works in a player's real game (2026-12-10): hooks, Steam, the Invite button, hosting and joining |
| Undo/redo of the player | Taken from the edit chain itself; tested with simulated input (`--as-player`), not yet with a real keyboard |
| Invite button in the game's menu | Works on Linux and Windows: button under Load in the game's language (all 15), opens Steam's invite dialog |
| New in 0.3.13 | A host that goes silent (crash, frozen game, lost connection) is noticed within 30 s; joins, leaves and a lost connection are shown in the game. After a game update the mod stays out (the game starts without it) and says why, until a version for that update is out. Licence: GPL-3.0-or-later |
| New in 0.3.12 | `tgcoop` loads code mods: every library in the `mods` folder next to it, after the co-op agent |
| New in 0.3.11 | Hold Tab to see who is in the session (host, players, you), in the game's own hint style. Fixed: a player whose game had never run before crashed when joining right away |
| New in 0.3.9 | A CO-OP tab in the game's Settings, in the game's own style: "Follow the host" (go along when the host opens another glade, or stay) and "Share my glades" (as the host, take the players along, or end the session there). When a game quits, the others are told at once |
| Fixed in 0.3.8 | Joining a large glade (over ~500 KB) over Steam: Steam refused most of it and the joiner stayed in their own glade; messages now wait for room in Steam's send buffer |
| Fixed in 0.3.7 | The crashes with decorators (a window or door of another player arriving while you hold one, then placing yours next to it): other players' steps now replay the way the game's own undo does, in its replay mode, with your tool put away for that moment and given back after (docs/DESIGN.md "Other players' entries replay in the game's replay mode") |
| Fixed in 0.3.6 | The Invite button is always there: a player invites friends into the host's session |
| Fixed in 0.3.5 | Joining and following the host open the glade without restarting the game; other players' steps wait while your game is paused (sound); a player whose host left can be invited again; the agent stops calling Steam before the game shuts it down |
| Fixed in 0.3.4 | When the host loaded another glade, its steps from there reached the joiner and broke the joiner's copy of the shared glade. Now the session follows the host: the players keep the shared glade, get a copy of the new one and restart into it; a player who loads another glade leaves the session (`tools/follow-test.sh`, two test copies: 12 of 12). Started from Steam, the game now also uses X11 (overlay input) |
| Fixed in 0.3.3 | A host panicked on a window another player had just placed (decorator subtype not derived yet); an accepted invite with the game closed showed "Invalid Launch Options" |
| Known, not fixed | Weather and time of day are not shared |
| Fixed in 0.3.2 | A joiner's game panicked when it changed a wall another player had just built (wall id counter, see docs/DESIGN.md "Wall ids"); rejoining after a crash was ignored by the host |

## Command line

```
tgcoop doctor [--game-dir <folder>]          find the game, identify the build, check the hooks
tgcoop analyze hooks <exe>                   resolve every hook point of data/hooks.toml
tgcoop analyze symbols <exe> <text>          search the executable's symbols
tgcoop analyze calls <exe> <function>        list the calls a function makes
tgcoop analyze counter <exe> <function>      the field a function increments in place
tgcoop steam %command%                       for Steam's launch options: Play and invites get the mod
tgcoop testbed create|list|remove <name>     isolated copies of the game for tests
tgcoop launch --testbed <name> [--wait]      start a testbed's game with the agent
tgcoop stop --testbed <name>                 stop it
tgcoop agent [--testbed <name>] status|undo|redo|apply --file <step.json>
tgcoop analyze callers <exe> <function>      every call site that reaches a function
tgcoop play [--join-steam <id>]              play: the real game with the mod (keep it open)
tgcoop agent invite                          open Steam's invite dialog in the game
tgcoop agent join <steam id>                 join a friend's game by their Steam id
tgcoop agent status                          session, players, Steam
```

Every command takes `--json` and then prints one envelope:
`{"ok": true, "data": {...}, "meta": {"schema": "tgcoop.<command>.v1", ...}}` or
`{"ok": false, "error": {"code": "...", "message": "..."}}`. Exit codes: 0 success,
1 error, 2 the command ran and its check failed (for example, a build that cannot be
hooked yet).

Tests on Linux: `tools/join-test.sh` (two copies of the game, a join and edits from both
sides; needs testbeds `t1`, `t2`). Windows release: `tools/package-windows.sh`.

## Building

The workspace is pinned to Rust **1.95.0** (`rust-toolchain.toml`): the part loaded into
the game must be built by the same compiler as the game. `rustup` installs it on first
use.

```
cargo test
cargo build --release      # target/release/tgcoop
```

## Layout

| Path | What |
|---|---|
| `crates/tgcoop-core` | Platform-neutral core: Steam discovery, build identity, catalog, binary analysis |
| `crates/tgcoop-cli` | The `tgcoop` command |
| `crates/tgcoop-agent` | The library loaded into the game (capture, frame tick) |
| `crates/tgcoop-hook` | x86-64 inline hooks with relocated trampolines (Linux, Windows) |
| `data/hooks.toml` | Every function the mod hooks, by name, with the evidence for each |
| `data/builds.toml` | Game builds the mod knows, keyed by the executable's SHA-256 |
| `docs/DESIGN.md` | Architecture, decisions and reverse-engineering notes |

## License

Not chosen yet.
