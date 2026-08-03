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
DMG_PATH="$REPO_ROOT/$DIST_ROOT/HBT-Clearance-Viewer.dmg"
LEGACY_DMG_ROOT="$REPO_ROOT/$DIST_ROOT/dmg-root"
ASSET_SRC="$REPO_ROOT/crates/app/assets"
APP_VERSION="$(awk -F '"' '/^version = / { print $2; exit }' "$REPO_ROOT/crates/app/Cargo.toml")"
STAGING_ROOT=""
LOCK_DIR="$REPO_ROOT/$DIST_ROOT/.hbt-clearance-viewer-package.lock"
LOCK_ACQUIRED=false
ROLLBACK_NEEDED=false
HAD_PREVIOUS_APP=false
HAD_PREVIOUS_DMG=false
PREVIOUS_APP=""
PREVIOUS_DMG=""

cleanup_staging() {
  if [[ -n "$STAGING_ROOT" ]] && ! rm -rf "$STAGING_ROOT"; then
    return 1
  fi
  return 0
}

release_lock() {
  if [[ "$LOCK_ACQUIRED" == true ]] && ! rmdir "$LOCK_DIR"; then
    return 1
  fi
  LOCK_ACQUIRED=false
  return 0
}

restore_previous_artifacts() {
  # Restores the app and DMG to their pre-publication state from staging.
  # New finals are removed only when a previous final was absent or staged.
  if [[ "$HAD_PREVIOUS_APP" == false ]]; then
    if [[ -e "$APP_DIR" || -L "$APP_DIR" ]] && ! rm -rf "$APP_DIR"; then
      return 1
    fi
  elif [[ -e "$PREVIOUS_APP" || -L "$PREVIOUS_APP" ]]; then
    if [[ -e "$APP_DIR" || -L "$APP_DIR" ]] && ! rm -rf "$APP_DIR"; then
      return 1
    fi
    if ! mv "$PREVIOUS_APP" "$APP_DIR"; then
      return 1
    fi
  fi

  if [[ "$HAD_PREVIOUS_DMG" == false ]]; then
    if [[ -e "$DMG_PATH" || -L "$DMG_PATH" ]] && ! rm -f "$DMG_PATH"; then
      return 1
    fi
  elif [[ -e "$PREVIOUS_DMG" || -L "$PREVIOUS_DMG" ]]; then
    if [[ -e "$DMG_PATH" || -L "$DMG_PATH" ]] && ! rm -f "$DMG_PATH"; then
      return 1
    fi
    if ! mv "$PREVIOUS_DMG" "$DMG_PATH"; then
      return 1
    fi
  fi
  return 0
}

on_exit() {
  local status="$?"
  trap - EXIT
  trap '' HUP INT TERM

  if [[ "$ROLLBACK_NEEDED" == true ]] && ! restore_previous_artifacts; then
    echo "package rollback failed; recovery bytes and lock retained at $STAGING_ROOT and $LOCK_DIR" >&2
    exit 1
  fi
  if ! cleanup_staging; then
    echo "package staging cleanup failed at $STAGING_ROOT" >&2
    exit 1
  fi
  if ! release_lock; then
    echo "package lock release failed at $LOCK_DIR" >&2
    exit 1
  fi
  exit "$status"
}

handle_signal() {
  trap '' HUP INT TERM
  exit "$1"
}

publish_staged_artifacts() {
  # Replaces final artifacts only after both staged artifacts are complete.
  local staged_app="$STAGING_ROOT/$APP_NAME.app"
  local staged_dmg="$STAGING_ROOT/HBT-Clearance-Viewer.dmg"

  if [[ -e "$APP_DIR" || -L "$APP_DIR" ]]; then
    HAD_PREVIOUS_APP=true
  fi
  if [[ -e "$DMG_PATH" || -L "$DMG_PATH" ]]; then
    HAD_PREVIOUS_DMG=true
  fi

  PREVIOUS_APP="$STAGING_ROOT/previous-app"
  PREVIOUS_DMG="$STAGING_ROOT/previous-dmg"
  ROLLBACK_NEEDED=true

  if [[ "$HAD_PREVIOUS_APP" == true ]]; then
    mv "$APP_DIR" "$PREVIOUS_APP"
  fi
  if [[ "$HAD_PREVIOUS_DMG" == true ]]; then
    mv "$DMG_PATH" "$PREVIOUS_DMG"
  fi

  mv "$staged_app" "$APP_DIR"
  mv "$staged_dmg" "$DMG_PATH"
  ROLLBACK_NEEDED=false
}

command -v cargo >/dev/null
command -v codesign >/dev/null
command -v hdiutil >/dev/null
command -v ditto >/dev/null

cd "$REPO_ROOT"
install -d "$REPO_ROOT/$DIST_ROOT"
trap '' HUP INT TERM
if ! mkdir "$LOCK_DIR"; then
  trap - HUP INT TERM
  echo "package lock exists or cannot be acquired at $LOCK_DIR; refusing to steal it" >&2
  exit 1
fi
LOCK_ACQUIRED=true
trap on_exit EXIT
trap 'handle_signal 129' HUP
trap 'handle_signal 130' INT
trap 'handle_signal 143' TERM

cargo build --release -p "$CRATE_NAME" --bin "$BINARY_NAME"

STAGING_ROOT="$(mktemp -d "$REPO_ROOT/$DIST_ROOT/.hbt-clearance-viewer-package.XXXXXX")"
STAGED_APP="$STAGING_ROOT/$APP_NAME.app"
STAGED_DMG_ROOT="$STAGING_ROOT/dmg-root"
STAGED_DMG="$STAGING_ROOT/HBT-Clearance-Viewer.dmg"
CONTENTS_DIR="$STAGED_APP/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
RESOURCES_DIR="$CONTENTS_DIR/Resources"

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
  codesign --force --sign - "$STAGED_APP"
else
  codesign --force --options runtime --timestamp --sign "$CODESIGN_IDENTITY" "$STAGED_APP"
fi
codesign --verify --strict --verbose=2 "$STAGED_APP"

install -d "$STAGED_DMG_ROOT"
ditto "$STAGED_APP" "$STAGED_DMG_ROOT/$APP_NAME.app"
ln -s /Applications "$STAGED_DMG_ROOT/Applications"
hdiutil create -volname "$APP_NAME" -srcfolder "$STAGED_DMG_ROOT" -ov -format UDZO "$STAGED_DMG"
hdiutil verify "$STAGED_DMG"

publish_staged_artifacts
rm -rf "$LEGACY_DMG_ROOT"

echo "App bundle: $APP_DIR"
echo "DMG: $DMG_PATH"
if [[ "$CODESIGN_IDENTITY" == "-" ]]; then
  echo "Signed ad hoc. For public distribution, rerun with CODESIGN_IDENTITY='Developer ID Application: ...' and notarize the DMG."
fi
