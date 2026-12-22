#!/usr/bin/env bash
# Builds the Windows release for players and packs it:
#   tools/package-windows.sh   ->  target/package/TinyGladeCoop-<version>-windows.zip
# The zip holds tgcoop.exe, tgcoop_agent.dll, the instructions (README), the changes and the licence.
# Built apart from the development build (own target folder) with this machine's paths
# remapped and debug information stripped: the files say nothing about where they were made.
set -euo pipefail
REPO="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$REPO/Cargo.toml" | head -1)"
OUT="$REPO/target/package"
mkdir -p "$OUT/build"
# dlltool fails on paths with spaces: build through a space-free link.
LINK="${XDG_RUNTIME_DIR:-/tmp}/tgcoop-package-target"
ln -sfn "$OUT/build" "$LINK"
REG="${CARGO_HOME:-$HOME/.cargo}"
cd "$REPO"
# One flag per \x1f-separated field: the paths may contain spaces.
SYSROOT="$(rustc --print sysroot)"
FLAGS="$(printf '%s\x1f%s\x1f%s\x1f%s' "--remap-path-prefix=$REPO=tgcoop" "--remap-path-prefix=$REG=cargo" \
  "--remap-path-prefix=$SYSROOT=rust" "--remap-path-prefix=$HOME=home")"
nice -n 19 env CARGO_INCREMENTAL=0 CARGO_TARGET_DIR="$LINK" CARGO_ENCODED_RUSTFLAGS="$FLAGS" \
  cargo build --release -j 4 --target x86_64-pc-windows-gnu -p tgcoop-cli -p tgcoop-agent
BIN="$OUT/build/x86_64-pc-windows-gnu/release"
STAGE="$OUT/TinyGladeCoop-$VERSION-windows"
rm -rf "${STAGE:?}"
mkdir -p "$STAGE"
for f in tgcoop.exe tgcoop_agent.dll; do
  x86_64-w64-mingw32-strip --strip-debug -o "$STAGE/$f" "$BIN/$f"
done
# Code signing (Authenticode): TGCOOP_SIGN names a command that signs the file it is given in
# place (osslsigncode with a PKCS#12 file, or the certificate provider's tool); without it the
# files stay unsigned.
for f in "$STAGE"/*.exe "$STAGE"/*.dll "$STAGE"/mods/*.dll; do
  [ -e "$f" ] || continue
  if [ -n "${TGCOOP_SIGN:-}" ]; then "$TGCOOP_SIGN" "$f"; else echo "unsigned: $(basename "$f") (set TGCOOP_SIGN to sign)"; fi
done
# Notepad reads UTF-8 with a byte order mark reliably; Windows line ends. The licence goes
# with the programs (GPL).
for f in README.md CHANGELOG.md LICENSE; do
  { printf '\xef\xbb\xbf'; sed 's/$/\r/' "$REPO/$f"; } > "$STAGE/${f%.md}.txt"
done
leaks=$(strings -n 6 "$STAGE"/*.exe "$STAGE"/*.dll | grep -cE "$HOME|/run/media/" || true)
if [ "$leaks" != 0 ]; then echo "refusing: $leaks strings name this machine's paths" >&2; exit 1; fi
(cd "$OUT" && rm -f "TinyGladeCoop-$VERSION-windows.zip" && python3 -I -m zipfile -c "TinyGladeCoop-$VERSION-windows.zip" "TinyGladeCoop-$VERSION-windows")
ls -la "$OUT/TinyGladeCoop-$VERSION-windows.zip"
