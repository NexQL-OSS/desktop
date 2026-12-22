#!/usr/bin/env bash
# Builds NexQL Desktop.app, a drag-to-Applications .dmg around it, and the
# zipped app (nexql-desktop-macos-<LABEL>.app.zip) that in-app updates use.
#   BIN_PATH   the release binary (required)
#   LABEL      arm64 or x86_64, for the file name (required)
#   OUT_DIR    where both files go (default: dist)
# Unsigned by default: the app is ad-hoc signed, not notarized, and Gatekeeper
# asks once on first open. Set SIGN_IDENTITY (a Developer ID Application
# identity already in a keychain) to sign with the hardened runtime and sign
# the dmg. Also set NOTARY_KEY_PATH, NOTARY_KEY_ID and NOTARY_ISSUER (an App
# Store Connect API key) to notarize and staple the app and the .dmg. See docs/code-signing.md.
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

if [ -n "${SIGN_IDENTITY:-}" ]; then
  # --timestamp is required for notarization; the hardened runtime too.
  codesign --force --options runtime --timestamp \
    --entitlements "${ROOT_DIR}/packaging/macos/entitlements.plist" \
    --sign "$SIGN_IDENTITY" "$APP"
  codesign --verify --strict --verbose=2 "$APP"
else
  codesign --force --deep --sign - "$APP"
fi

# notarize <file to send>: waits for Apple's verdict.
notarize() {
  : "${NOTARY_KEY_ID:?set NOTARY_KEY_ID}" "${NOTARY_ISSUER:?set NOTARY_ISSUER}"
  local log
  log="$(mktemp)"
  xcrun notarytool submit "$1" --key "$NOTARY_KEY_PATH" --key-id "$NOTARY_KEY_ID" \
    --issuer "$NOTARY_ISSUER" --wait --timeout 30m | tee "$log"
  # notarytool exits 0 for a rejected upload, so read the verdict.
  grep -q 'status: Accepted' "$log" || { echo "Notarization was not accepted" >&2; exit 1; }
}

mkdir -p "$OUT_DIR"
ZIP="${OUT_DIR}/nexql-desktop-macos-${LABEL}.app.zip"
zip_app() {
  rm -f "$ZIP"
  ditto -c -k --keepParent "$APP" "$ZIP"
}
zip_app
if [ -n "${SIGN_IDENTITY:-}" ] && [ -n "${NOTARY_KEY_PATH:-}" ]; then
  # The app gets its own ticket, so that it opens offline however it arrived.
  notarize "$ZIP"
  xcrun stapler staple "$APP"
  xcrun stapler validate "$APP"
  spctl --assess --type execute -vv "$APP" 2>&1 | tee /dev/stderr | grep -q 'Notarized Developer ID'
  zip_app
fi

ln -s /Applications "${STAGE}/Applications"
OUT="${OUT_DIR}/nexql-desktop-macos-${LABEL}.dmg"
rm -f "$OUT"
hdiutil create -volname "NexQL Desktop" -srcfolder "$STAGE" -ov -format UDZO "$OUT"

if [ -n "${SIGN_IDENTITY:-}" ]; then
  codesign --force --timestamp --sign "$SIGN_IDENTITY" "$OUT"
  if [ -n "${NOTARY_KEY_PATH:-}" ]; then
    notarize "$OUT"
    xcrun stapler staple "$OUT"
    xcrun stapler validate "$OUT"
  fi
fi
echo "Built ${OUT} and ${ZIP}"
