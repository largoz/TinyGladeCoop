# Tiny Glade Co-op

Build the same glade together with friends in [Tiny Glade](https://store.steampowered.com/app/2198150/Tiny_Glade/),
each with your own camera. Free, open source, for Windows and Linux.

> **Beta.** It works: two players on Windows and Linux built together over Steam. But expect
> rough edges, and a game update can break it at any time. If something breaks,
> **[tell us right away](#something-went-wrong)**.

Unofficial fan project, not affiliated with or endorsed by Pounce Light. It changes no game
files: a small library is loaded into the game when you start it through `tgcoop`. Your own
glades stay as they are; a friend's glade arrives as a new glade in your list.

[Changes](CHANGELOG.md) · [How it works](docs/DESIGN.md)

## What you need

- Tiny Glade on **Steam**, updated. Everyone plays the same version of the game.
- Windows 10/11 (64-bit) or Linux (x86-64).
- Everyone uses the **same version of this mod**.
- To join through Steam, you and the host are Steam friends. (Or connect by IP, see
  [below](#without-steam-friends-direct-connection).)

## Install

Download the archive for your system from [Releases](https://github.com/largoz/TinyGladeCoop/releases/latest).

**Windows.** Unpack `TinyGladeCoop-…-windows.zip` into any folder (for example
`Documents\TinyGladeCoop`). `tgcoop.exe` and `tgcoop_agent.dll` must stay side by side.
The files are not signed yet, so Windows may say it "protected your PC": click **More info**,
then **Run anyway**. Some antivirus programs dislike any program that loads a library into a
game; the full source is here if you would rather build it yourself.

**Linux.** Unpack `TinyGladeCoop-…-linux-x86_64.tar.gz` into any folder. `tgcoop` and
`libtgcoop_agent.so` must stay side by side.

## Play

**Start the game through tgcoop**, not through Steam's Play button (or set up the launch
option below).

- **Windows:** start Steam, then double-click `tgcoop.exe`. A black window opens and the game
  starts. Keep the black window open while you play: it shows what is happening.
- **Linux:** start Steam, then run `./tgcoop play` in a terminal, in the folder you unpacked.

**To host:** open the glade you want to build in, press **Esc** and click **Invite** (under
Load, in your game's language). Steam's invite window opens: pick a friend. Or invite from
Steam's friends list (Shift+Tab in the game, or outside it): right-click the friend,
*Invite to game*.

**To join:** accept the invite in Steam, or right-click the host in your Steam friends list
and choose *Join game*. Wait a few seconds: the mod receives the host's glade and opens it
by itself, without restarting the game.

Then build. Every change appears for everyone.

- **Hold Tab** to see who is in the session.
- **Esc → gear → CO-OP** (the last tab): *Follow the host* (when the host opens another glade,
  you go along and keep the shared one) and *Share my glades* (as the host, take the players
  along to your other glades, or end the session there).
- Joins, leaves and lost connections are shown in the game. If the host's game freezes or the
  connection drops, you are told within about 30 seconds and the glade stays yours.

**Good to know**

- **Undo and redo are shared:** Ctrl+Z undoes the last change in the glade, whoever made it.
- As a guest, opening another glade takes you out of the session; a new invite brings you back.
- Don't use the timelapse (history replay) during a session.
- Use the same Steam Workshop mods: items from a mod the others don't have can break the
  shared glade.

### Start from Steam's Play button (optional)

Put this in Steam → Tiny Glade → Properties → Launch options, with your folder:

```
"C:\path\to\TinyGladeCoop\tgcoop.exe" steam %command%      (Windows)
"/path/to/TinyGladeCoop/tgcoop" steam %command%            (Linux)
```

Then Steam's Play button and accepted invites start the game with the mod. Tested on Linux;
on Windows not tested yet. On Linux the game then runs outside Steam's Linux runtime.
Remove the line to go back.

### Without Steam friends: direct connection

The host picks a port and opens it (on a LAN or VPN nothing needs opening); the others
connect to the host's address:

```
tgcoop play --host 47702 --name Anna            (the host)
tgcoop play --join 203.0.113.5:47702 --name Ben   (a player)
```

## After a game update

A Tiny Glade update can change the code the mod hooks into. The mod knows the game versions
it was tested on: on any other version it stays out, the game starts normally without co-op,
and you see a message saying so. A new version of the mod is needed then. Please open an
issue as soon as it happens, so we know the update is out.

## Something went wrong

Please tell us right away: [open an issue](https://github.com/largoz/TinyGladeCoop/issues).
Say what you did and what happened, your system (Windows or Linux), and attach the two log
files of each player if you can:

- Windows: `%LOCALAPPDATA%\tgcoop\play` (paste it into Explorer's address bar)
- Linux: `~/.local/share/tgcoop/play`

`agent.log` is the mod's, `game.log` is the game's. Close the game first: the black window
also shows what happened.

## Known issues

The open ones are tracked in [Issues](https://github.com/largoz/TinyGladeCoop/issues).

- **Two players can't edit the same object together yet**
  ([#1](https://github.com/largoz/TinyGladeCoop/issues/1)). If two players change something
  at the same moment, only one change is kept and the other player's change is undone. And
  while another player's change arrives, the game puts your tool away for a moment (it waits
  up to about 5 seconds if you are holding the mouse button), so you can't shape or drag the
  same thing together. We are working on it; for now, take turns on an object, or build in
  different places.
- Undo is shared by everyone (one undo per player is planned).
- Weather, time of day, fog, rain and snow are not shared.
- After joining, water from the glade you had open before may still show in the shared
  glade, on your screen only, until someone edits water there or you restart the game. We
  are working on a fix ([#2](https://github.com/largoz/TinyGladeCoop/issues/2)).
- If the players' mod versions differ, joining is refused and the reason appears only in the
  black window.
- The Windows files are not signed.

## Privacy

No servers, no accounts, no telemetry. The glade and every change go only to the players in
your session: through Steam (Valve relays the traffic) or the direct connection you choose.
The logs stay on your computer.

## Uninstall

Delete the folder, and the launch option if you set one. The mod's logs and settings are in
the folder named above (`tgcoop`). Glades you received stay in your glade list as ordinary
glades.

---

## For developers

Tiny Glade stores a glade as its edit history: every wall, path, roof, tree or color change
is one undoable step, and the game builds the world by replaying the steps. The mod uses that
history as the shared document: a step a player commits is written as JSON with the game's
own serializer, the host puts everyone's steps into one order, and each game replays them
through its own undo/redo machinery. Joining sends a copy of the host's glade, built from its
live history. Details and the evidence for every hooked function: [docs/DESIGN.md](docs/DESIGN.md).

### Build

The workspace is pinned to Rust **1.95.0** (`rust-toolchain.toml`): the library loaded into
the game must be built by the same compiler as the game. `rustup` installs it on first use.

```
cargo test
cargo build --release                # target/release/tgcoop and the agent library
tools/package-linux.sh               # the Linux release archive (needs cargo-zigbuild)
tools/package-windows.sh             # the Windows release, cross-built with mingw-w64
```

### Command line

```
tgcoop doctor                        find the game, identify the build, check the hooks
tgcoop play [--host <port> | --join <host:port>] [--name <name>]
tgcoop steam %command%               for Steam's launch options
tgcoop agent status|invite|join <steam id>
tgcoop analyze hooks|symbols|calls|callers|counter <exe> ...   support a new game build
tgcoop testbed create|list|remove <name>; tgcoop launch --testbed <name>   test copies
```

Every command takes `--json` and then prints one envelope:
`{"ok": true, "data": {...}, "meta": {"schema": "tgcoop.<command>.v1", ...}}` or
`{"ok": false, "error": {"code": "...", "message": "..."}}`.

Tests with real copies of the game (Linux): `tools/follow-test.sh`, `tools/pause-test.sh`,
`tools/decor-test.sh`, `tools/join-test.sh` (testbeds `t1`, `t2`).

### Layout

| Path | What |
|---|---|
| `crates/tgcoop-core` | Platform-neutral core: protocol, session, Steam discovery, build identity, binary analysis |
| `crates/tgcoop-cli` | The `tgcoop` command |
| `crates/tgcoop-agent` | The library loaded into the game |
| `crates/tgcoop-hook` | x86-64 inline hooks with relocated trampolines (Linux, Windows) |
| `data/hooks.toml` | Every function the mod hooks, by name, with the evidence for each |
| `data/builds.toml` | Game builds the mod knows, by the executable's SHA-256 |
| `docs/DESIGN.md` | Architecture, decisions and reverse-engineering notes |

## License

[GPL-3.0-or-later](LICENSE). Copyright © 2026 Largo and contributors.

Tiny Glade is a trademark of Pounce Light. This project is not affiliated with or endorsed by
Pounce Light.
