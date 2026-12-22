#!/usr/bin/env bash
# Join test (Linux, TCP): a player joins a running host's glade and both keep building.
#
#   TGCOOP_TESTBED_ROOT=<folder with testbeds t1, t2> tools/join-test.sh [--running]
#
# t1 hosts (its game continues its last glade); t2 joins without that glade: it must
# receive a copy, install it as a new glade, open it (the game's own LoadSession command,
# given while it runs) and resume the session. Then each side changes the history *as the
# player would* (`--as-player`: the agent's history tracker has to notice the change and
# send it), and both chains must agree after every change.
#
# The glade t1 continues must be the intro copy: 14 steps at index 11 (steps 13 and 14
# in the redo future), and steps 13 and 14 of t1/captured-intro.jsonl are re-drawn.
#
# --running: the two games are already started and joined (skips the start).
# Prints PASS/FAIL per check and "RESULT: PASS" or "RESULT: FAIL" at the end.

set -u
REPO="$(cd "$(dirname "$0")/.." && pwd)"
T="${TGCOOP_BIN:-$REPO/target/release/tgcoop}"  # TGCOOP_BIN: test a packaged tgcoop (its agent beside it)
: "${TGCOOP_TESTBED_ROOT:?set TGCOOP_TESTBED_ROOT to a folder for test copies}"
R="$TGCOOP_TESTBED_ROOT"
PORT="${TGCOOP_TEST_PORT:-47701}"
S="$(mktemp -d /tmp/tgcoop-join.XXXXXX)"
FAILS=0

say() { printf '%s\n' "$*"; }
check() { if [ "$2" = "$3" ]; then say "PASS $1"; else say "FAIL $1: got [$2] expected [$3]"; FAILS=$((FAILS + 1)); fi; }

status() { # "len idx diverged tracking"
  "$T" --json agent --testbed "$1" status 2>/dev/null | python3 -I -c \
    "import json,sys; d=json.load(sys.stdin)['data']; h=d['history']; n=d['net']; print(h['chain_len'], h['chain_index'], n['diverged'], n['tracking'])"
}

both_reach() { # $1 label, $2 expected "len idx"
  local a b
  for _ in $(seq 1 60); do
    a=$(status t1); b=$(status t2)
    [ "$a" = "$2 False True" ] && [ "$b" = "$2 False True" ] && break
    sleep 0.5
  done
  check "$1" "$a|$b" "$2 False True|$2 False True"
}

start() { # $1 testbed, $2.. launch options
  local tb="$1"; shift
  printf '#!/bin/sh\nexport TGCOOP_TESTBED_ROOT="%s"\nexec "%s" launch --testbed %s --wait %s > "%s/%s/session.log" 2>&1\n' \
    "$R" "$T" "$tb" "$*" "$R" "$tb" > "$S/run-$tb.sh"
  chmod +x "$S/run-$tb.sh"
  : > "$R/$tb/agent.log"
  (cd "$R/$tb" && dbus-run-session -- kwin_wayland --virtual --xwayland --socket "tgcoop-$tb" \
     --width 1280 --height 720 --no-lockscreen --no-global-shortcuts --no-kactivities \
     --exit-with-session "$S/run-$tb.sh" > "$R/$tb/kwin.log" 2>&1 &)
}

if [ "${1:-}" != "--running" ]; then
  start t1 --host "$PORT" --name Host
  start t2 --join "127.0.0.1:$PORT" --name Friend
  for _ in $(seq 1 600); do
    grep -qE "session is live|could not|refused|did not show|DIVERGED" "$R/t2/agent.log" 2>/dev/null && break
    sleep 1
  done
fi
check "t2 joined and resumed in the host's glade" "$(grep -c 'session is live' "$R/t2/agent.log")" "1"
check "t2 opened a copy of the host's glade (without a restart)" \
  "$(grep -c 'glade is installed; opening it (no restart)' "$R/t2/agent.log")" "1"

sed -n 13p "$R/t1/captured-intro.jsonl" > "$S/step13.json"
sed -n 14p "$R/t1/captured-intro.jsonl" > "$S/step14.json"

both_reach "start: both show the host's chain" "14 11"
"$T" agent --testbed t1 undo --as-player >/dev/null
both_reach "host undo (as the player)" "14 10"
"$T" agent --testbed t2 redo --as-player >/dev/null
both_reach "client redo (as the player)" "14 11"
"$T" agent --testbed t1 apply --file "$S/step13.json" --as-player >/dev/null
both_reach "host draws a step (as the player): future dropped, step added" "13 12"
"$T" agent --testbed t2 apply --file "$S/step14.json" --as-player >/dev/null
both_reach "client draws a step (as the player)" "14 13"
"$T" agent --testbed t2 undo --as-player >/dev/null
both_reach "client undo (as the player)" "14 12"
"$T" agent --testbed t1 redo --as-player >/dev/null
both_reach "host redo (as the player)" "14 13"

rm -rf "${S:?}"
if [ "$FAILS" = 0 ]; then say "RESULT: PASS"; else say "RESULT: FAIL ($FAILS)"; fi
