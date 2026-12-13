#!/bin/bash
# Build Wyvern for macOS: a universal Wyvern.app (Apple silicon and Intel) in a disk
# image, and the bare binary in a tarball for running from a terminal or headless.
#
#   packaging/macos/build.sh OUTDIR [TARGET_DIR]
#
# On a Mac set up to sign (~/.config/stoatworks/release-signing.env, which names a
# Developer ID identity and a notarytool keychain profile), the app and the bare binary
# are signed with the Developer ID and hardened runtime, and the disk image is notarised
# and stapled, so the files are final when the checksums are taken. Anywhere else they
# are signed ad hoc, and macOS asks before opening the app the first time.
set -euo pipefail
SIGNING="$HOME/.config/stoatworks/release-signing.env"
ID=""; PROFILE=""
if [[ -f "$SIGNING" ]]; then
  # shellcheck disable=SC1090
  source "$SIGNING"
  ID="${RL_MAC_SIGN_IDENTITY:-}"; PROFILE="${RL_NOTARY_PROFILE:-}"
fi
sign() { # sign <path>: Developer ID with hardened runtime, or ad hoc
  if [[ -n "$ID" ]]; then codesign --force --options runtime --timestamp -s "$ID" "$1"
  else codesign --force -s - "$1"; fi
}
OUT="$1"; TD="${2:-target}"
HERE="$(cd "$(dirname "$0")" && pwd)"; ROOT="$(cd "$HERE/../.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
mkdir -p "$OUT"
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  (cd "$ROOT" && cargo build --release --locked --offline -p wyvern --target "$t" --target-dir "$TD")
done
WORK="$(mktemp -d)"
lipo -create "$TD/aarch64-apple-darwin/release/wyvern" "$TD/x86_64-apple-darwin/release/wyvern" -output "$WORK/wyvern"

# the app: the tray program, with no Dock icon
APP="$WORK/Wyvern.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$WORK/wyvern" "$APP/Contents/MacOS/wyvern"
python3 "$HERE/icon.py" "$WORK/Wyvern.iconset"
iconutil -c icns "$WORK/Wyvern.iconset" -o "$APP/Contents/Resources/Wyvern.icns"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Wyvern</string>
  <key>CFBundleDisplayName</key><string>Wyvern</string>
  <key>CFBundleIdentifier</key><string>io.github.stoatworks-labs.wyvern</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleExecutable</key><string>wyvern</string>
  <key>CFBundleIconFile</key><string>Wyvern</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
sign "$APP/Contents/MacOS/wyvern"
sign "$APP"

# the disk image: the app and a link to Applications
DMG="$WORK/dmg"; mkdir -p "$DMG"; cp -R "$APP" "$DMG/"; ln -s /Applications "$DMG/Applications"
rm -f "$OUT/Wyvern-$VERSION-macos.dmg"
hdiutil create -quiet -volname "Wyvern $VERSION" -srcfolder "$DMG" -fs HFS+ -format UDZO "$OUT/Wyvern-$VERSION-macos.dmg"
if [[ -n "$ID" ]]; then
  sign "$OUT/Wyvern-$VERSION-macos.dmg"
  if [[ -n "$PROFILE" ]]; then
    xcrun notarytool submit "$OUT/Wyvern-$VERSION-macos.dmg" --keychain-profile "$PROFILE" --wait
    xcrun stapler staple "$OUT/Wyvern-$VERSION-macos.dmg"
    spctl -a -t install "$OUT/Wyvern-$VERSION-macos.dmg"
  fi
fi

# the bare binary
sign "$WORK/wyvern"
tar -C "$WORK" -czf "$OUT/wyvern-$VERSION-macos-universal.tar.gz" wyvern
rm -rf "$WORK"
echo "$OUT/Wyvern-$VERSION-macos.dmg"
echo "$OUT/wyvern-$VERSION-macos-universal.tar.gz"
