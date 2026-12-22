#!/usr/bin/env bash
# Decorator test (Linux, one test copy): another player's window arrives on a wall while the
# local player holds the window tool over it, then the player places windows next to it.
#
#   TGCOOP_TESTBED_ROOT=<folder with testbed t1> tools/decor-test.sh [runs]
#
# Before 0.3.7 the replay wrote the window while the tool held its decorator backup; the
# next restore half undid it and the game panicked a moment later ("No entry in
# DerivedDecoratorSubtypes"). The main check is the defect itself, counted by the agent's
# probe: replay writes to the decorator storage while a backup is held must be 0. With
# TGCOOP_TEST_OLD_REMOTE_ROUTE=1 (the old route) that check must fail: the calibration.
#
# Window coordinates of a 1280x720 headless KWin; the steps are tools/testdata/*.json, moved
# onto open grass with fresh wall and decorator ids each run. Prints PASS/FAIL per check and
# "RESULT: PASS" or "RESULT: FAIL" at the end.

set -u
REPO="$(cd "$(dirname "$0")/.." && pwd)"
T="${TGCOOP_BIN:-$REPO/target/release/tgcoop}"  # TGCOOP_BIN: test a packaged tgcoop (its agent beside it)
: "${TGCOOP_TESTBED_ROOT:?set TGCOOP_TESTBED_ROOT to a folder for test copies}"
R="$TGCOOP_TESTBED_ROOT"
RUNS="${1:-1}"
S="$(mktemp -d /tmp/tgcoop-decor.XXXXXX)"
FAILS=0

say() { printf '%s\n' "$*"; }
check() { if [ "$2" = "$3" ]; then say "PASS $1"; else say "FAIL $1: got [$2] expected [$3]"; FAILS=$((FAILS + 1)); fi; }
field() { # $1 python expression over d (the status data)
  "$T" --json agent --testbed t1 status 2>/dev/null | python3 -I -c "import json,sys; d=json.load(sys.stdin).get('data') or {}; print($1)" 2>/dev/null
}

make_steps() { # $1 run number: tower.json, window.json with fresh ids, moved by (6, 9)
  python3 -I - "$REPO/tools/testdata" "$S" "$1" <<'PY'
import json, sys, time
src, out, run = sys.argv[1], sys.argv[2], int(sys.argv[3])
# Fresh ids each run, under 60000 (the game's id types are not checked here).
base = 3000 + (int(time.time()) % 10000) * 4 + run
wall, deco = base, base
def conv(v, old):
    if isinstance(v, dict):
        out = {k: (wall if k in ("wall_index", "Wall") and x == old else conv(x, old)) for k, x in v.items()}
        # A premade shape's centre is a 2D (x, z) point: it moves with the walls (its roof sits there).
        if isinstance(out.get("center"), list) and len(out["center"]) == 2:
            out["center"] = [v["center"][0] + 6.0, v["center"][1] + 9.0]
        return out
    if isinstance(v, list):
        if len(v) == 3 and all(isinstance(t, (int, float)) for t in v):
            return [v[0] + 6.0, v[1], v[2] + 9.0]
        return [conv(x, old) for x in v]
    return v
json.dump(conv(json.load(open(f"{src}/tower-step.json")), 31), open(f"{out}/tower.json", "w"))
w = conv(json.load(open(f"{src}/window-step.json")), 31)
for _, ba in w["decorators"]["diffs"]:
    for side in ("before", "after"):
        m = ba.get(side) or {}
        if "5" in m:
            d = m.pop("5"); d["seed"] = deco; m[str(deco)] = d
json.dump(w, open(f"{out}/window.json", "w"))
PY
}

run_once() { # $1 run number; inside a nested KWin
  cat > "$S/run.sh" <<EOF2
#!/bin/sh
export TGCOOP_TESTBED_ROOT="$R"
"$T" launch --testbed t1 --wait --env TGCOOP_INVITE_DRY_RUN=1 --env TGCOOP_TRACE_DECORATORS=1 \
  ${TGCOOP_TEST_OLD_REMOTE_ROUTE:+--env TGCOOP_TEST_OLD_REMOTE_ROUTE=1} > "$R/t1/session.log" 2>&1
EOF2
  chmod +x "$S/run.sh"
  : > "$R/t1/agent.log"
  local g0; g0=$(wc -l < "$R/t1/game.log" 2>/dev/null || echo 0)
  (cd "$R/t1" && dbus-run-session -- kwin_wayland --virtual --xwayland --socket "tgcoop-decor" \
     --width 1280 --height 720 --no-lockscreen --no-global-shortcuts --no-kactivities \
     --exit-with-session "$S/run.sh" > "$S/kwin.log" 2>&1 &)
  for _ in $(seq 1 240); do grep -q 'apply self-test passed' "$R/t1/agent.log" && break; sleep 1; done
  sleep 6
  make_steps "$1"
  "$T" agent --testbed t1 click 640 416 >/dev/null; sleep 1      # a notice, if any
  "$T" agent --testbed t1 apply --file "$S/tower.json" >/dev/null; sleep 5
  "$T" agent --testbed t1 click 353 618 >/dev/null; sleep 1      # the window tool
  "$T" agent --testbed t1 hover 940 302 >/dev/null; sleep 2      # held over the tower's wall
  check "run $1: the window tool holds its backup" "$(field "d['backup']['held']")" "1"
  "$T" agent --testbed t1 apply --file "$S/window.json" >/dev/null; sleep 4
  "$T" agent --testbed t1 hover 920 330 >/dev/null; sleep 2
  "$T" agent --testbed t1 click 920 330 >/dev/null; sleep 3
  "$T" agent --testbed t1 hover 900 350 >/dev/null; sleep 2
  "$T" agent --testbed t1 click 900 350 >/dev/null; sleep 3
  local pid; pid=$(cat "$R/t1/pid")
  check "run $1: the replay never wrote decorators while a tool held its backup" \
    "$(field "d['backup']['storage_restores_with_backup']")" "0"
  check "run $1: the player has the window tool back" "$(field "d['replay_mode']['mode']")" "6"
  check "run $1: no panic" "$(tail -n +$((g0 + 1)) "$R/t1/game.log" | grep -ac 'PANIC: ')" "0"
  check "run $1: the game is alive" "$(kill -0 "$pid" 2>/dev/null && echo yes || echo no)" "yes"
  kill -TERM "$pid" 2>/dev/null
  for _ in $(seq 1 20); do kill -0 "$pid" 2>/dev/null || break; sleep 0.5; done
  kill -KILL "$pid" 2>/dev/null
  for _ in $(seq 1 20); do [ -e "/run/user/$(id -u)/tgcoop-decor.lock" ] || break; sleep 0.5; done
  sleep 2
}

for i in $(seq 1 "$RUNS"); do run_once "$i"; done
if [ "$FAILS" -eq 0 ]; then say "RESULT: PASS"; else say "RESULT: FAIL ($FAILS)"; fi
