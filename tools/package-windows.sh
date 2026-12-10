#!/usr/bin/env bash
# Builds the Windows release and packs it for players:
#   tools/package-windows.sh   ->  target/package/TinyGladeCoop-<version>-windows.zip
# The zip holds tgcoop.exe, tgcoop_agent.dll and the player instructions (dist/).
set -euo pipefail
REPO="$(cd "$(dirname "$0")/.." && pwd)"
"$REPO/tools/build-windows.sh" >/dev/null
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$REPO/Cargo.toml" | head -1)"
OUT="$REPO/target/package"
STAGE="$OUT/TinyGladeCoop-$VERSION-windows"
rm -rf "${STAGE:?}"
mkdir -p "$STAGE"
cp "$REPO/target/x86_64-pc-windows-gnu/release/tgcoop.exe" "$REPO/target/x86_64-pc-windows-gnu/release/tgcoop_agent.dll" "$STAGE/"
# Notepad reads UTF-8 with a byte order mark reliably; Windows line ends.
for f in "$REPO"/dist/*.txt; do
  { printf '\xef\xbb\xbf'; sed 's/$/\r/' "$f"; } > "$STAGE/$(basename "$f")"
done
(cd "$OUT" && rm -f "TinyGladeCoop-$VERSION-windows.zip" && python3 -I -m zipfile -c "TinyGladeCoop-$VERSION-windows.zip" "TinyGladeCoop-$VERSION-windows")
ls -la "$OUT/TinyGladeCoop-$VERSION-windows.zip"
