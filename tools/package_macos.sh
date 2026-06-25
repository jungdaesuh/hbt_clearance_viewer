#!/usr/bin/env bash
set -euo pipefail

APP_NAME="HBT Clearance Viewer"
BINARY_NAME="hbt-clearance-viewer"
BUNDLE_ID="edu.columbia.hbt-clearance-viewer"
CRATE_NAME="hbt-clearance-app"
DIST_ROOT="dist/macos"
CODESIGN_IDENTITY="${CODESIGN_IDENTITY:--}"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_DIR="$REPO_ROOT/$DIST_ROOT/$APP_NAME.app"
DMG_ROOT="$REPO_ROOT/$DIST_ROOT/dmg-root"
DMG_PATH="$REPO_ROOT/$DIST_ROOT/HBT-Clearance-Viewer.dmg"
CONTENTS_DIR="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
RESOURCES_DIR="$CONTENTS_DIR/Resources"
ASSET_SRC="$REPO_ROOT/crates/app/assets"
APP_VERSION="$(awk -F '"' '/^version = / { print $2; exit }' "$REPO_ROOT/crates/app/Cargo.toml")"

command -v cargo >/dev/null
command -v codesign >/dev/null
command -v hdiutil >/dev/null
command -v ditto >/dev/null

cd "$REPO_ROOT"
cargo build --release -p "$CRATE_NAME" --bin "$BINARY_NAME"

rm -rf "$APP_DIR" "$DMG_ROOT" "$DMG_PATH"
install -d "$MACOS_DIR" "$RESOURCES_DIR"
install -m 755 "$REPO_ROOT/target/release/$BINARY_NAME" "$MACOS_DIR/$BINARY_NAME"
ditto "$ASSET_SRC" "$RESOURCES_DIR/assets"

cat >"$CONTENTS_DIR/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>$BINARY_NAME</string>
  <key>CFBundleIdentifier</key>
  <string>$BUNDLE_ID</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>$APP_NAME</string>
  <key>CFBundleDisplayName</key>
  <string>$APP_NAME</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleSignature</key>
  <string>????</string>
  <key>CFBundleShortVersionString</key>
  <string>$APP_VERSION</string>
  <key>CFBundleVersion</key>
  <string>$APP_VERSION</string>
</dict>
</plist>
PLIST

if [[ "$CODESIGN_IDENTITY" == "-" ]]; then
  codesign --force --sign - "$APP_DIR"
else
  codesign --force --options runtime --timestamp --sign "$CODESIGN_IDENTITY" "$APP_DIR"
fi
codesign --verify --strict --verbose=2 "$APP_DIR"

install -d "$DMG_ROOT"
ditto "$APP_DIR" "$DMG_ROOT/$APP_NAME.app"
ln -s /Applications "$DMG_ROOT/Applications"
hdiutil create -volname "$APP_NAME" -srcfolder "$DMG_ROOT" -ov -format UDZO "$DMG_PATH"

echo "App bundle: $APP_DIR"
echo "DMG: $DMG_PATH"
if [[ "$CODESIGN_IDENTITY" == "-" ]]; then
  echo "Signed ad hoc. For public distribution, rerun with CODESIGN_IDENTITY='Developer ID Application: ...' and notarize the DMG."
fi
