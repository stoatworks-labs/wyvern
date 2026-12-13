#!/bin/bash
# Build Wyvern for Windows (x86-64) from a Mac or Linux, with cargo-xwin, and wrap it
# in an installer with NSIS.
#
#   packaging/windows/build.sh OUTDIR [TARGET_DIR]
#
# Needs cargo-xwin, LLVM's tools (llvm-lib) on PATH, and makensis (which crashes under
# the "C" locale, so it is given a UTF-8 one).
set -euo pipefail
OUT="$1"; TD="${2:-target}"
HERE="$(cd "$(dirname "$0")" && pwd)"; ROOT="$(cd "$HERE/../.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
mkdir -p "$OUT"
(cd "$ROOT" && cargo xwin build --release --locked --offline -p wyvern --target x86_64-pc-windows-msvc --target-dir "$TD")
EXE="$TD/x86_64-pc-windows-msvc/release/wyvern.exe"
WORK="$(mktemp -d)"
python3 "$ROOT/packaging/macos/icon.py" "$WORK/icons"
python3 - "$WORK/icons/icon_256x256.png" "$WORK/wyvern.ico" <<'PY'
import sys
from PIL import Image
Image.open(sys.argv[1]).save(sys.argv[2], sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])
PY
LC_ALL=en_US.UTF-8 makensis -V2 -DVERSION="$VERSION" -DEXE="$EXE" -DICON="$WORK/wyvern.ico" -DOUT="$OUT/Wyvern-$VERSION-windows-setup.exe" "$HERE/wyvern.nsi"
rm -rf "$WORK"
echo "$OUT/Wyvern-$VERSION-windows-setup.exe"
