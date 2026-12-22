#!/usr/bin/env bash
# Pause and quit test (Linux, TCP).
#
#   TGCOOP_TESTBED_ROOT=<folder with testbeds t1, t2> tools/pause-test.sh
#
# t1 hosts, t2 joins. t1's player opens the pause menu; t2 undoes (as its player would).
# While t1 is paused its game must not change (other players' entries wait: applied in a
# paused game their sounds glitch); when the menu closes, the undo arrives. Then t1 quits:
# its game must not crash on the way out (the agent stops calling Steam before the game
# shuts Steam down), and t2 must learn that its host is gone.
#
# Menu positions are window coordinates of a 1280x720 headless KWin (the game's own UI).
# Prints PASS/FAIL per check and "RESULT: PASS" or "RESULT: FAIL" at the end.

set -u
REPO="$(cd "$(dirname "$0")/.." && pwd)"
T="${TGCOOP_BIN:-$REPO/target/release/tgcoop}"  # TGCOOP_BIN: test a packaged tgcoop (its agent beside it)
: "${TGCOOP_TESTBED_ROOT:?set TGCOOP_TESTBED_ROOT to a folder for test copies}"
R="$TGCOOP_TESTBED_ROOT"
PORT="${TGCOOP_TEST_PORT:-47703}"
S="$(mktemp -d /tmp/tgcoop-pause.XXXXXX)"
FAILS=0

say() { printf '%s\n' "$*"; }
check() { if [ "$2" = "$3" ]; then say "PASS $1"; else say "FAIL $1: got [$2] expected [$3]"; FAILS=$((FAILS + 1)); fi; }

status() { # "len idx diverged tracking"
  "$T" --json agent --testbed "$1" status 2>/dev/null | python3 -I -c \
    "import json,sys; d=json.load(sys.stdin)['data']; h=d['history']; n=d['net']; print(h['chain_len'], h['chain_index'], n['diverged'], n['tracking'])"
}
wait_log() { # $1 testbed, $2 pattern, $3 seconds, $4 at least this many matches
  for _ in $(seq 1 "$3"); do
    [ "$(grep -cE "$2" "$R/$1/agent.log")" -ge "${4:-1}" ] && return 0
    sleep 1
  done
  return 1
}
shot() { touch "$S/take-$1-$2"; for _ in $(seq 1 30); do [ -e "$S/shot-$1-$2.png" ] && return; sleep 0.5; done; }
open_glade() { grep -oE 'glade [0-9a-f-]{36} is open' "$R/$1/agent.log" | tail -1 | cut -d' ' -f2; }
load_other_glade() { # $1 testbed, $2 y of Load: Escape, Load, the glade right of the current one, open it
  # Checked by the game's own INFO log line (AsyncSaveCmd::OpenFile) and retried whole: a
  # click while the menu still fades in only hovers. (The load screen's own lines are
  # DEBUG and never reach game.log: not a usable check.)
  local tb="$1" y="$2" opened i
  opened=$(grep -ac 'AsyncSaveCmd::OpenFile' "$R/$tb/game.log")
  for i in 1 2 3; do
    "$T" agent --testbed "$tb" key escape >/dev/null; sleep 4
    shot "$tb" "menu-$i"
    "$T" agent --testbed "$tb" click 285 "$y" >/dev/null; sleep 4
    shot "$tb" "load-$i"
    "$T" agent --testbed "$tb" click 1150 352 >/dev/null; sleep 2
    "$T" agent --testbed "$tb" click 640 352 >/dev/null; sleep 8
    [ "$(grep -ac 'AsyncSaveCmd::OpenFile' "$R/$tb/game.log")" -gt "$opened" ] && return 0
  done
  return 1
}

start() { # $1 testbed, $2.. launch options. Inside its session: screenshots on demand.
  local tb="$1"; shift
  cat > "$S/run-$tb.sh" <<EOF2
#!/bin/sh
export TGCOOP_TESTBED_ROOT="$R"
"$T" launch --testbed $tb --wait $* > "$R/$tb/session.log" 2>&1 &
L=\$!
while kill -0 \$L 2>/dev/null; do
  for t in "$S"/take-$tb-*; do
    [ -e "\$t" ] || continue
    spectacle -b -n -f -o "$S/shot-\${t##*/take-}.png" > /dev/null 2>&1
    rm -f "\$t"
  done
  sleep 0.5
done
EOF2
  chmod +x "$S/run-$tb.sh"
  : > "$R/$tb/agent.log"
  (cd "$R/$tb" && dbus-run-session -- kwin_wayland --virtual --xwayland --socket "tgcoop-$tb" \
     --width 1280 --height 720 --no-lockscreen --no-global-shortcuts --no-kactivities \
     --exit-with-session "$S/run-$tb.sh" > "$R/$tb/kwin.log" 2>&1 &)
}

start t1 --host "$PORT" --name Host --env TGCOOP_INVITE_DRY_RUN=1
wait_log t1 'apply self-test passed' 240 || say "t1 did not start"
"$T" agent --testbed t1 click 640 416 >/dev/null # a "new session" notice, if any
start t2 --join "127.0.0.1:$PORT" --name Friend --env TGCOOP_INVITE_DRY_RUN=1
wait_log t2 'session is live|refused|DIVERGED' 600
check "t2 joined the host's glade" "$(grep -c 'session is live' "$R/t2/agent.log")" "1"
sleep 3
a=$(status t1); b=$(status t2)
check "both start equal" "$b" "$a"

# The host pauses (its menu), the player undoes.
"$T" agent --testbed t1 key escape >/dev/null; sleep 3
shot t1 paused
"$T" agent --testbed t2 undo --as-player >/dev/null
sleep 6
check "the host's game knows it is paused" "$(grep -c "the game is paused" "$R/t1/agent.log")" "1"
check "the host's game did not change while paused" "$(status t1)" "$a"
check "the player's game did change" "$([ "$(status t2)" != "$a" ] && echo yes)" "yes"
# The host goes on: the undo arrives.
"$T" agent --testbed t1 key escape >/dev/null
for _ in $(seq 1 40); do [ "$(status t1)" = "$(status t2)" ] && break; sleep 0.5; done
check "after the pause both are equal again" "$(status t1)" "$(status t2)"
check "the host's game went on" "$(grep -c "the game goes on" "$R/t1/agent.log")" "1"

# The host quits.
t1_crashes=$(grep -ac 'Game process has crashed' "$R/t1/game.log")
"$T" stop --testbed t1 >/dev/null 2>&1
sleep 8
check "the host's game quit without a crash" "$(grep -ac 'Game process has crashed' "$R/t1/game.log")" "$t1_crashes"
check "the agent guarded Steam's shutdown" "$(grep -c 'SteamAPI_Shutdown is not guarded\|could not guard' "$R/t1/agent.log")" "0"
wait_log t2 'disconnected from the host|left .*session|the host closed the game' 30
# Told by the quitting host (0.3.9), or seeing the connection drop (a host that crashed).
check "the player learned the host is gone" "$(grep -cE 'disconnected from the host|the host closed the game' "$R/t2/agent.log" | awk '{print ($1 >= 1) ? "yes" : "no"}')" "yes"
check "the quitting host told the player" "$(grep -c 'the host closed the game' "$R/t2/agent.log")" "1"

for tb in t1 t2; do "$T" stop --testbed "$tb" >/dev/null 2>&1; done
say "screenshots: $S"
[ "$FAILS" -eq 0 ] && say "RESULT: PASS" || say "RESULT: FAIL ($FAILS)"
