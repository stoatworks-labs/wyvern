#!/bin/bash
# Build Wyvern for Windows (x86-64) from a Mac or Linux, with cargo-xwin, and wrap it
# in an installer with NSIS. The same program also goes in a zip, as a folder with no
# installer: Stoatworks Burrow installs from that, as it runs no one's installer.
#
#   packaging/windows/build.sh OUTDIR [TARGET_DIR]
#
# Needs cargo-xwin, LLVM's tools (llvm-lib) on PATH, and makensis (which crashes under
# the "C" locale, so it is given a UTF-8 one).
set -euo pipefail
OUT="$1"; TD="${2:-target}"
HERE="$(cd "$(dirname "$0")" && pwd)"; ROOT="$(cd "$HERE/../.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
mkdir -p "$OUT"; OUT="$(cd "$OUT" && pwd)"
(cd "$ROOT" && cargo xwin build --release --locked --offline -p wyvern --target x86_64-pc-windows-msvc --target-dir "$TD")
EXE="$TD/x86_64-pc-windows-msvc/release/wyvern.exe"
WORK="$(mktemp -d)"
python3 "$ROOT/packaging/macos/icon.py" "$WORK/icons"
python3 - "$ROOT/packaging/macos" "$WORK/wyvern.ico" <<'PY'
import sys
sys.path.insert(0, sys.argv[1])
from icon import app_icon
# each size drawn for itself: the small ones use the filled mark
sizes = [16, 24, 32, 48, 64, 128, 256]
app_icon(256).save(sys.argv[2], sizes=[(s, s) for s in sizes], append_images=[app_icon(s) for s in sizes[:-1]])
PY
LC_ALL=en_US.UTF-8 makensis -V2 -DVERSION="$VERSION" -DEXE="$EXE" -DICON="$WORK/wyvern.ico" -DOUT="$OUT/Wyvern-$VERSION-windows-setup.exe" "$HERE/wyvern.nsi"
rm -rf "$WORK"
echo "$OUT/Wyvern-$VERSION-windows-setup.exe"
ZIPWORK="$(mktemp -d)"; mkdir "$ZIPWORK/Wyvern"; cp "$EXE" "$ZIPWORK/Wyvern/wyvern.exe"
rm -f "$OUT/wyvern-$VERSION-windows-x86_64.zip"
(cd "$ZIPWORK" && zip -q -X -r "$OUT/wyvern-$VERSION-windows-x86_64.zip" Wyvern)
rm -rf "$ZIPWORK"
echo "$OUT/wyvern-$VERSION-windows-x86_64.zip"
