#!/usr/bin/env bash
# Checks the Windows agent's crash logger under Wine: a stand-in "tiny-glade.exe" loads the
# agent DLL, calls tgcoop_start (it stops early: no game PDB) and then writes to 0x10. The
# agent's log must name the exception, the faulting module+offset and the address written.
#   tools/wine-crash-test.sh      (needs wine and the mingw target)
set -euo pipefail
REPO="$(cd "$(dirname "$0")/.." && pwd)"
"$REPO/tools/build-windows.sh" >/dev/null
W="$(mktemp -d /tmp/tgcoop-wine.XXXXXX)"
LINK="${XDG_RUNTIME_DIR:-/tmp}/tgcoop-wine-test-target"
mkdir -p "$W/target"; ln -sfn "$W/target" "$LINK"
( cd "$REPO/tools/wine-crash-test" && CARGO_TARGET_DIR="$LINK" nice -n 19 cargo build -q --release --target x86_64-pc-windows-gnu )
cp "$REPO/target/x86_64-pc-windows-gnu/release/tgcoop_agent.dll" "$LINK/x86_64-pc-windows-gnu/release/tiny-glade.exe" "$W/"
cd "$W"
TGCOOP_LOG="Z:${W//\//\\}\\agent.log" WINEPREFIX="$W/prefix" WINEDEBUG=-all \
  timeout 180 wine tiny-glade.exe "Z:${W//\//\\}\\tgcoop_agent.dll" >/dev/null 2>&1 || true
line="$(grep -a 'exception 0xc0000005' "$W/agent.log" || true)"
echo "${line:-no exception line}" | cut -c15-300
if [[ "$line" == *"(tiny-glade.exe+"*"), writing 0x10"* ]]; then echo "RESULT: PASS"; else echo "RESULT: FAIL"; fi
