#!/usr/bin/env bash
# Builds NexQL Desktop.app and a drag-to-Applications .dmg around it.
#   BIN_PATH   the release binary (required)
#   LABEL      arm64 or x86_64, for the file name (required)
#   OUT_DIR    where the .dmg goes (default: dist)
# The app is ad-hoc signed, not notarized: Gatekeeper asks once on first open.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
: "${BIN_PATH:?set BIN_PATH to the release binary}"
: "${LABEL:?set LABEL to arm64 or x86_64}"
OUT_DIR="${OUT_DIR:-${ROOT_DIR}/dist}"
VERSION="$(grep -m1 '^version' "${ROOT_DIR}/Cargo.toml" | cut -d'"' -f2)"
STAGE="${ROOT_DIR}/target/dmg-${LABEL}"
APP="${STAGE}/NexQL Desktop.app"

rm -rf "$STAGE"
mkdir -p "${APP}/Contents/MacOS" "${APP}/Contents/Resources"
install -m755 "$BIN_PATH" "${APP}/Contents/MacOS/nexql-desktop"
sed "s/@VERSION@/${VERSION}/g" "${ROOT_DIR}/packaging/macos/Info.plist" >"${APP}/Contents/Info.plist"

# AppIcon.icns from the 1024px source.
ICONSET="${STAGE}/AppIcon.iconset"
mkdir -p "$ICONSET"
SRC="${ROOT_DIR}/packaging/icons/nexql-desktop-1024.png"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$SRC" --out "${ICONSET}/icon_${size}x${size}.png" >/dev/null
  sips -z "$((size * 2))" "$((size * 2))" "$SRC" --out "${ICONSET}/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "${APP}/Contents/Resources/AppIcon.icns"
rm -rf "$ICONSET"

codesign --force --deep --sign - "$APP"

ln -s /Applications "${STAGE}/Applications"
mkdir -p "$OUT_DIR"
OUT="${OUT_DIR}/nexql-desktop-macos-${LABEL}.dmg"
rm -f "$OUT"
hdiutil create -volname "NexQL Desktop" -srcfolder "$STAGE" -ov -format UDZO "$OUT"
echo "Built ${OUT}"
