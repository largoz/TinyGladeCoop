#!/usr/bin/env bash
# Cross-builds the Windows CLI and agent from Linux (mingw-w64), into target/.
#   tools/build-windows.sh            -> target/x86_64-pc-windows-gnu/release/{tgcoop.exe,tgcoop_agent.dll}
#
# mingw's dlltool (used for import libraries of newer windows-sys versions) fails when the
# build path contains a space, so cargo is pointed at target/ through a space-free link.
set -euo pipefail
REPO="$(cd "$(dirname "$0")/.." && pwd)"
LINK="${XDG_RUNTIME_DIR:-/tmp}/tgcoop-target"
ln -sfn "$REPO/target" "$LINK"
cd "$REPO"
nice -n 19 env CARGO_INCREMENTAL=0 CARGO_TARGET_DIR="$LINK" \
  cargo build --release -j 4 --target x86_64-pc-windows-gnu -p tgcoop-cli -p tgcoop-agent "$@"
ls -la "$REPO/target/x86_64-pc-windows-gnu/release/tgcoop.exe" "$REPO/target/x86_64-pc-windows-gnu/release/tgcoop_agent.dll"
