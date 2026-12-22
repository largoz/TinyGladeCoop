#!/usr/bin/env bash
# Builds the Linux release for players and packs it:
#   tools/package-linux.sh   ->  target/package/TinyGladeCoop-<version>-linux-x86_64.tar.gz
# The archive holds tgcoop, libtgcoop_agent.so, the instructions (README), the changes and the
# licence, in one folder.
#
# Linked against glibc 2.27 with cargo-zigbuild: the oldest the game itself needs, so the files
# run wherever the game runs (a build on this machine would need the glibc it has). Built apart
# from the development build (own target folder) with this machine's paths remapped and debug
# information stripped: the files say nothing about where they were made.
set -euo pipefail
REPO="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$REPO/Cargo.toml" | head -1)"
GLIBC=2.27
OUT="$REPO/target/package"
mkdir -p "$OUT/build-linux"
# zig is happier with a path without spaces.
LINK="${XDG_RUNTIME_DIR:-/tmp}/tgcoop-package-linux-target"
ln -sfn "$OUT/build-linux" "$LINK"
REG="${CARGO_HOME:-$HOME/.cargo}"
cd "$REPO"
SYSROOT="$(rustc --print sysroot)"
FLAGS="$(printf '%s\x1f%s\x1f%s\x1f%s' "--remap-path-prefix=$REPO=tgcoop" "--remap-path-prefix=$REG=cargo" \
  "--remap-path-prefix=$SYSROOT=rust" "--remap-path-prefix=$HOME=home")"
nice -n 19 env CARGO_INCREMENTAL=0 CARGO_TARGET_DIR="$LINK" CARGO_ENCODED_RUSTFLAGS="$FLAGS" \
  cargo zigbuild --release -j 4 --target "x86_64-unknown-linux-gnu.$GLIBC" -p tgcoop-cli -p tgcoop-agent
BIN="$OUT/build-linux/x86_64-unknown-linux-gnu/release"
NAME="TinyGladeCoop-$VERSION-linux-x86_64"
STAGE="$OUT/$NAME"
rm -rf "${STAGE:?}"
mkdir -p "$STAGE"
for f in tgcoop libtgcoop_agent.so; do
  strip --strip-debug -o "$STAGE/$f" "$BIN/$f"
done
chmod 755 "$STAGE/tgcoop"
cp "$REPO/README.md" "$REPO/CHANGELOG.md" "$REPO/LICENSE" "$STAGE/"
# Refuse what would not run on the oldest system the game runs on.
for f in "$STAGE/tgcoop" "$STAGE/libtgcoop_agent.so"; do
  need=$(objdump -T "$f" | grep -oE 'GLIBC_[0-9.]+' | sed 's/GLIBC_//' | sort -V | tail -1)
  if [ "$(printf '%s\n%s\n' "$need" "$GLIBC" | sort -V | tail -1)" != "$GLIBC" ]; then
    echo "refusing: $(basename "$f") needs glibc $need, newer than $GLIBC" >&2; exit 1
  fi
  echo "$(basename "$f"): needs glibc $need at most"
done
leaks=$(strings -n 6 "$STAGE/tgcoop" "$STAGE/libtgcoop_agent.so" | grep -cE "$HOME|/run/media/" || true)
if [ "$leaks" != 0 ]; then echo "refusing: $leaks strings name this machine's paths" >&2; exit 1; fi
(cd "$OUT" && rm -f "$NAME.tar.gz" && tar --sort=name --owner=0 --group=0 --numeric-owner -czf "$NAME.tar.gz" "$NAME")
ls -la "$OUT/$NAME.tar.gz"
