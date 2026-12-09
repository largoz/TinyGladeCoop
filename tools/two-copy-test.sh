#!/usr/bin/env bash
# Two-copy network test (Linux): host + client copies of the game, each in its own
# headless nested KWin, kept in sync through the agent's session.
#
#   tools/two-copy-test.sh                 # uses $TGCOOP_TESTBED_ROOT, build in target/release
#
# Steps: fresh testbeds t1/t2; each builds its intro glade offline (so nothing is sent);
# then t1 hosts and t2 joins; undo and a stroke from each side; a simultaneous undo race;
# both copies must agree after every step and their saved edit chains must be equal.
# Prints PASS/FAIL per check and "RESULT: PASS" or "RESULT: FAIL" at the end.
#
# Needs: kwin_wayland, dbus-run-session, python3; a running Steam client (the game's
# Steam API); the agent and CLI built (cargo build --release).

set -u
REPO="$(cd "$(dirname "$0")/.." && pwd)"
T="$REPO/target/release/tgcoop"
: "${TGCOOP_TESTBED_ROOT:?set TGCOOP_TESTBED_ROOT to a folder for test copies}"
R="$TGCOOP_TESTBED_ROOT"
PORT="${TGCOOP_TEST_PORT:-47701}"
# Session scripts for kwin's --exit-with-session must live at a path without spaces.
S="$(mktemp -d /tmp/tgcoop-test.XXXXXX)"
FAILS=0

say() { printf '%s\n' "$*"; }
check() { if [ "$2" = "$3" ]; then say "PASS $1"; else say "FAIL $1: got [$2] expected [$3]"; FAILS=$((FAILS + 1)); fi; }

session_script() { # $1 testbed, $2.. launch options
  local tb="$1"; shift
  printf '#!/bin/sh\nexport TGCOOP_TESTBED_ROOT="%s"\nexec "%s" launch --testbed %s --wait %s > "%s/%s/session.log" 2>&1\n' \
    "$R" "$T" "$tb" "$*" "$R" "$tb" > "$S/run-$tb.sh"
  chmod +x "$S/run-$tb.sh"
}

start() { # $1 testbed
  (cd "$R/$1" && dbus-run-session -- kwin_wayland --virtual --xwayland --socket "tgcoop-$1" \
     --width 1280 --height 720 --no-lockscreen --no-global-shortcuts --no-kactivities \
     --exit-with-session "$S/run-$1.sh" > "$R/$1/kwin.log" 2>&1 &)
}

stop_both() {
  "$T" stop --testbed t1 >/dev/null 2>&1; "$T" stop --testbed t2 >/dev/null 2>&1
  for _ in $(seq 1 30); do pgrep -f "$R/t[12]/game/tiny-glade" >/dev/null || return 0; sleep 1; done
}

wait_for() { # $1 file, $2 pattern, $3 seconds
  for _ in $(seq 1 "$3"); do grep -qs -E "$2" "$1" && return 0; sleep 1; done; return 1
}

status() { # "len idx diverged"
  "$T" --json agent --testbed "$1" status 2>/dev/null | python3 -I -c \
    "import json,sys; d=json.load(sys.stdin)['data']; h=d['history']; print(h['chain_len'], h['chain_index'], d['net']['diverged'])"
}

both_reach() { # $1 label, $2 expected
  local a b
  for _ in $(seq 1 40); do a=$(status t1); b=$(status t2); [ "$a" = "$2" ] && [ "$b" = "$2" ] && break; sleep 0.5; done
  check "$1" "$a|$b" "$2|$2"
}

trap 'stop_both; rm -rf "${S:?}"' EXIT

# 1. Fresh testbeds; each builds its intro offline.
for tb in t1 t2; do
  "$T" testbed remove "$tb" >/dev/null 2>&1
  "$T" testbed create "$tb" >/dev/null || { say "FAIL cannot create $tb"; exit 1; }
  session_script "$tb"
  start "$tb"
done
for tb in t1 t2; do
  for _ in $(seq 1 150); do [ -f "$R/$tb/captured.jsonl" ] && [ "$(wc -l < "$R/$tb/captured.jsonl")" -ge 14 ] && break; sleep 1; done
done
check "both copies built the intro (14 steps each)" \
  "$(wc -l < "$R/t1/captured.jsonl" 2>/dev/null)|$(wc -l < "$R/t2/captured.jsonl" 2>/dev/null)" "14|14"
stop_both
STEP="$S/step.json"; sed -n '14p' "$R/t1/captured.jsonl" > "$STEP"

# 2. Host and client.
for tb in t1 t2; do : > "$R/$tb/agent.log"; mv "$R/$tb/captured.jsonl" "$R/$tb/captured-intro.jsonl"; done
session_script t1 --host "$PORT" --name host; start t1
sleep 2
session_script t2 --join "127.0.0.1:$PORT" --name friend; start t2
wait_for "$R/t1/agent.log" 'self-test passed' 120 && wait_for "$R/t2/agent.log" 'self-test passed' 120 \
  && wait_for "$R/t2/agent.log" 'joined as player' 60
both_reach "both copies start equal" "14 13 False"

# 3. Entries from each side.
"$T" agent --testbed t1 undo >/dev/null; both_reach "host undo reaches the client" "14 12 False"
"$T" agent --testbed t1 apply --as-local --file "$STEP" >/dev/null; both_reach "host stroke reaches the client" "14 13 False"
"$T" agent --testbed t2 undo >/dev/null; both_reach "client undo goes through the host" "14 12 False"
"$T" agent --testbed t2 apply --as-local --file "$STEP" >/dev/null; both_reach "client stroke goes through the host" "14 13 False"

# 4. Race: both undo at once; the copies must agree whatever the host ordered.
("$T" agent --testbed t1 undo >/dev/null 2>&1 &); ("$T" agent --testbed t2 undo >/dev/null 2>&1 &)
for _ in $(seq 1 40); do a=$(status t1); b=$(status t2); [ -n "$a" ] && [ "$a" = "$b" ] && break; sleep 0.5; done
check "simultaneous undo: copies agree" "$a" "$b"

# 5. The games' own save files: equal edit chains and position.
sleep 3
SAVES=$(python3 -I - "$R" <<'EOF'
import json, sys, glob, os
def load(tb):
    files = sorted(glob.glob(f"{sys.argv[1]}/{tb}/home/.local/share/Tiny Glade/Steam/*/saves/*/history.json"), key=os.path.getmtime)
    return json.load(open(files[-1]))['History']
a, b = load('t1'), load('t2')
canon = lambda s: sorted(json.dumps(e, sort_keys=True) for e in s['edits'])  # edit order inside a step is HashMap order
same = len(a['edit_chain']) == len(b['edit_chain']) and all(canon(x) == canon(y) for x, y in zip(a['edit_chain'], b['edit_chain']))
print(same and a['chain_index'] == b['chain_index'])
EOF
)
check "saved edit chains and positions are equal" "$SAVES" "True"
if grep -qs -E 'PANIC|DIVERGED' "$R/t1/game.log" "$R/t2/game.log" "$R/t1/agent.log" "$R/t2/agent.log"; then
  say "FAIL a game panicked or the session diverged"; FAILS=$((FAILS + 1))
fi

[ "$FAILS" -eq 0 ] && say "RESULT: PASS" || say "RESULT: FAIL ($FAILS)"
[ "$FAILS" -eq 0 ]
