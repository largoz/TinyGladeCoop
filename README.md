# TinyGladeCoop

Online co-op for [Tiny Glade](https://store.steampowered.com/app/2198150/Tiny_Glade/):
build the same glade together with friends, each with your own camera, on Linux and
Windows.

Unofficial fan project. Not affiliated with or endorsed by Pounce Light. No game files are
included or changed: the mod is a small library loaded into the game at launch.

> **Status: early development. Nothing is playable yet.** The command line can find the
> game, identify its build and locate every function the mod needs in the Linux build.
> See [Status](#status).

## How it works

Tiny Glade stores a glade as its edit history: every wall, path, roof, tree or color
change is one undoable step (a `MultiEdit` in the game's code), and the game rebuilds the
world by replaying those steps. TinyGladeCoop uses that history as the shared document:

1. When a player commits a step, the game already turns it into JSON for its autosave.
   The mod picks up that JSON.
2. The step goes to the host, who puts every player's steps into one order.
3. Each player's game replays the steps it receives through the game's own undo/redo
   machinery, so the geometry is built by the game itself.

Friends connect through Steam (lobby invite, traffic relayed by Valve, no port
forwarding) or by direct IP (LAN, VPN, or an open port).

Details and evidence: [docs/DESIGN.md](docs/DESIGN.md).

## Status

| Part | State |
|---|---|
| `tgcoop doctor`, `tgcoop analyze` | Work on the Linux build 25804425 |
| Linux: hook points located | 8 of 8 (`tgcoop analyze hooks`) |
| Capturing local edits | Not started |
| Replaying remote edits | Not started |
| Networking (Steam, direct IP) | Not started |
| Windows build | Not started (needs the Windows executable analyzed) |
| Automated two-client tests | Not started |

## Command line

```
tgcoop doctor [--game-dir <folder>]          find the game, identify the build, check the hooks
tgcoop analyze hooks <exe>                   resolve every hook point of data/hooks.toml
tgcoop analyze symbols <exe> <text>          search the executable's symbols
tgcoop analyze calls <exe> <function>        list the calls a function makes
```

Every command takes `--json` and then prints one envelope:
`{"ok": true, "data": {...}, "meta": {"schema": "tgcoop.<command>.v1", ...}}` or
`{"ok": false, "error": {"code": "...", "message": "..."}}`. Exit codes: 0 success,
1 error, 2 the command ran and its check failed (for example, a build that cannot be
hooked yet).

Planned: `testbed` (isolated copies of the game for tests), `launch`, `host`, `join`,
`invite`, `status`, `leave`, `install`/`uninstall`.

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
| `data/hooks.toml` | Every function the mod hooks, by name, with the evidence for each |
| `data/builds.toml` | Game builds the mod knows, keyed by the executable's SHA-256 |
| `docs/DESIGN.md` | Architecture, decisions and reverse-engineering notes |

## License

Not chosen yet.
