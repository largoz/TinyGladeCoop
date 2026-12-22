# Changes

## 0.3.13 (beta), the first public release

- A host that goes silent (crash, frozen game, lost connection) is noticed within about
  30 seconds; the players leave the session and keep the glade.
- Joins, leaves, a lost connection and the end of a session are shown in the game, in the
  game's own hint style.
- After a game update the mod stays out (the game starts without it) and says why, until a
  version for that update is out.
- License: GPL-3.0-or-later.

## 0.3.12

- `tgcoop` also loads code mods: every library in the `mods` folder next to it.

## 0.3.11

- Hold Tab to see who is in the session (host, players, you).
- Fixed: a player whose game had never run before crashed when joining right away.

## 0.3.9

- A CO-OP tab in the game's Settings: "Follow the host" and "Share my glades".
- When a game quits, the others are told at once.

## 0.3.8

- Fixed: joining a large glade (over ~500 KB) over Steam failed; messages now wait for room
  in Steam's send buffer.

## 0.3.7

- Fixed: crashes with windows and doors (decorators) placed by two players at once. Other
  players' steps now replay the way the game's own undo does.

## 0.3.6

- The Invite button is always there: a player can invite friends into the host's session.

## 0.3.5

- Joining and following the host open the glade without restarting the game.
- Other players' steps wait while your game is paused.
- A player whose host left can be invited again.

## 0.3.4

- The session follows the host: when the host opens another glade, the players keep the
  shared one and get the new one. A player who opens another glade leaves the session.

## 0.3.3

- Fixed: a crash on a window another player had just placed; an accepted invite with the
  game closed showed "Invalid Launch Options".

## 0.3.2

- Fixed: a crash when a player changed a wall another player had just built; rejoining after
  a crash was ignored by the host.

## 0.3.1

- The Invite button speaks all 15 game languages; Steam's overlay works on Linux.

## 0.3.0

- Steam invites, and an Invite button in the game's main menu.

## 0.2.0

- The first playable version: two copies of the game build the same glade.
