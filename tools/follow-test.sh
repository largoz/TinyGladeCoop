#!/usr/bin/env bash
# Follow test (Linux, TCP): the host loads another glade and the joined player follows it.
#
#   TGCOOP_TESTBED_ROOT=<folder with testbeds t1, t2> tools/follow-test.sh
#
# t1 hosts, t2 joins (copy, restart, live). Then t1's player loads another of its glades
# through the game's own menu (Escape, Load, the glade to the right, open). The session
# must move: t2 is told, keeps the glade it was in (saved), receives a copy of the new one,
# opens it (without restarting the game) and is live again; the next history change on t1 reaches t2. Last, t2
# loads another glade itself and must leave the session (the host is told).
#
# TGCOOP_FOLLOW_MODE (the Co-op settings each copy gets before it starts):
#   follow   (default) both on: t2 follows, as above;
#   nofollow t2 has "Follow the host" off: it is told, stays in the shared glade, leaves;
#   noshare  t1 has "Share my glades" off: the session ends there; t2 keeps its glade.
#
# Menu positions are window coordinates of a 1280x720 headless KWin (the game's own UI).
# Prints PASS/FAIL per check and "RESULT: PASS" or "RESULT: FAIL" at the end.

set -u
REPO="$(cd "$(dirname "$0")/.." && pwd)"
T="${TGCOOP_BIN:-$REPO/target/release/tgcoop}"  # TGCOOP_BIN: test a packaged tgcoop (its agent beside it)
: "${TGCOOP_TESTBED_ROOT:?set TGCOOP_TESTBED_ROOT to a folder for test copies}"
R="$TGCOOP_TESTBED_ROOT"
PORT="${TGCOOP_TEST_PORT:-47702}"
S="$(mktemp -d /tmp/tgcoop-follow.XXXXXX)"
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

MODE="${TGCOOP_FOLLOW_MODE:-follow}"
settings() { # $1 testbed, $2 follow_host, $3 share_glades (next to the agent's log)
  printf '{"follow_host": %s, "share_glades": %s}\n' "$2" "$3" > "$R/$1/coop-settings.json"
}
case "$MODE" in
  follow) settings t1 true true; settings t2 true true ;;
  nofollow) settings t1 true true; settings t2 false true ;;
  noshare) settings t1 true false; settings t2 true true ;;
  *) say "unknown TGCOOP_FOLLOW_MODE $MODE"; exit 2 ;;
esac
say "mode: $MODE"

start t1 --host "$PORT" --name Host --env TGCOOP_INVITE_DRY_RUN=1
wait_log t1 'apply self-test passed' 240 || say "t1 did not start"
"$T" agent --testbed t1 click 640 416 >/dev/null # a "new session" notice, if any
start t2 --join "127.0.0.1:$PORT" --name Friend --env TGCOOP_INVITE_DRY_RUN=1
wait_log t2 'session is live|refused|DIVERGED' 600
check "t2 joined the host's glade" "$(grep -c 'session is live' "$R/t2/agent.log")" "1"
check "t2 opened the copy without a restart" "$(grep -c 'opening it (no restart)' "$R/t2/agent.log")" "1"
first_copy=$(open_glade t2)
t2_pid=$(cat "$R/t2/pid")
# The player invites too: the button is there, and the host is told.
"$T" agent --testbed t2 key escape >/dev/null; sleep 4
shot t2 invite-menu
"$T" agent --testbed t2 click 283 491 >/dev/null; sleep 2
"$T" agent --testbed t2 key escape >/dev/null; sleep 2
check "the player's Invite button works" "$(grep -c 'inviting friends into' "$R/t2/agent.log")" "1"
wait_log t1 'invites friends' 10
check "the host accepts the player's friends for a while" "$(grep -c 'player 1 (Friend) invites friends' "$R/t1/agent.log")" "1"
sleep 3

# The host loads another glade.
before=$(open_glade t1)
load_other_glade t1 437
wait_log t1 'session moves there' 60
after=$(open_glade t1)
check "the host's game opened another glade" "$([ -n "$after" ] && [ "$after" != "$before" ] && echo yes)" "yes"
if [ "$MODE" != follow ]; then
  if [ "$MODE" = nofollow ]; then
    check "the host moved the session" "$(grep -c 'session moves there' "$R/t1/agent.log")" "1"
    wait_log t2 'not following' 30
    check "t2 did not follow (its setting)" "$(grep -c 'opened another glade: not following' "$R/t2/agent.log")" "1"
    wait_log t1 'does not follow' 30
    check "the host learned t2 stays" "$(grep -c 'a player does not follow' "$R/t1/agent.log")" "1"
  else
    wait_log t1 'session ended there' 60
    check "the host ended the session (its setting)" "$(grep -c 'session ended there (Share my glades is off)' "$R/t1/agent.log")" "1"
    wait_log t2 'host refused' 30
    check "t2 was told the session ended" "$(grep -c 'does not share it' "$R/t2/agent.log")" "1"
  fi
  sleep 5
  check "t2 stays in the shared glade" "$(open_glade t2)" "$first_copy"
  check "t2 got no new copy" "$(grep -c 'opening it (no restart)' "$R/t2/agent.log")" "1"
  check "no session ended by a divergence" "$(cat "$R/t1/agent.log" "$R/t2/agent.log" | grep -c 'stopped matching')" "0"
  for tb in t1 t2; do "$T" stop --testbed "$tb" >/dev/null 2>&1; done
  settings t1 true true; settings t2 true true
  say "screenshots: $S"
  [ "$FAILS" -eq 0 ] && say "RESULT: PASS" || say "RESULT: FAIL ($FAILS)"
  exit 0
fi
check "the host moved the session" "$(grep -c 'session moves there' "$R/t1/agent.log")" "1"
wait_log t2 'opened another glade: following' 30
check "t2 was told to follow" "$(grep -c 'opened another glade: following' "$R/t2/agent.log")" "1"
wait_log t2 'session is live' 300 2
check "t2 is live again, in a new copy" "$(grep -c 'session is live' "$R/t2/agent.log")" "2"
second_copy=$(open_glade t2)
check "t2 followed without a restart" "$(kill -0 "$t2_pid" 2>/dev/null && [ "$(cat "$R/t2/pid")" = "$t2_pid" ] && grep -c 'opening it (no restart)' "$R/t2/agent.log")" "2"
check "t2 opened a different copy" "$([ "$second_copy" != "$first_copy" ] && echo yes)" "yes"
SAVES="$R/t2/home/.local/share/Tiny Glade/Steam"
check "t2 kept the first copy" "$(find "$SAVES" -mindepth 3 -maxdepth 3 -type d -path "*/saves/$first_copy" | wc -l)" "1"
a=$(status t1); b=$(status t2)
check "both show the same chain after the move" "$b" "$a"

# The session works in the new glade: an undo on the host reaches t2.
"$T" agent --testbed t1 undo --as-player >/dev/null
for _ in $(seq 1 60); do a=$(status t1); b=$(status t2); [ "$a" = "$b" ] && [ "${a%% *}" != "" ] && break; sleep 0.5; done
check "an undo on the host reaches t2" "$b" "$a"
"$T" agent --testbed t1 redo --as-player >/dev/null
sleep 3

# t2 loads another glade: it leaves the session.
load_other_glade t2 437
wait_log t2 'left .*session' 60
check "t2 left the session" "$(grep -c "left .*session: another glade was opened" "$R/t2/agent.log")" "1"
wait_log t1 'left the session' 30
check "the host was told" "$(grep -c 'left the session' "$R/t1/agent.log")" "1"
# A glade being unloaded shows up as a short divergence before the game logs the change;
# what must not happen is a session ended by one.
check "no session ended by a divergence" "$(cat "$R/t1/agent.log" "$R/t2/agent.log" | grep -c 'stopped matching')" "0"

for tb in t1 t2; do "$T" stop --testbed "$tb" >/dev/null 2>&1; done
say "screenshots: $S"
[ "$FAILS" -eq 0 ] && say "RESULT: PASS" || say "RESULT: FAIL ($FAILS)"
