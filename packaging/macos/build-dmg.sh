#!/usr/bin/env bash
# Builds NexQL Desktop.app and a drag-to-Applications .dmg around it.
#   BIN_PATH   the release binary (required)
#   LABEL      arm64 or x86_64, for the file name (required)
#   OUT_DIR    where the .dmg goes (default: dist)
# Unsigned by default: the app is ad-hoc signed, not notarized, and Gatekeeper
# asks once on first open. Set SIGN_IDENTITY (a Developer ID Application
# identity already in a keychain) to sign with the hardened runtime and sign
# the dmg. Also set NOTARY_KEY_PATH, NOTARY_KEY_ID and NOTARY_ISSUER (an App
# Store Connect API key) to notarize and staple it. See docs/code-signing.md.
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

ln -s /Applications "${STAGE}/Applications"
mkdir -p "$OUT_DIR"
OUT="${OUT_DIR}/nexql-desktop-macos-${LABEL}.dmg"
rm -f "$OUT"
hdiutil create -volname "NexQL Desktop" -srcfolder "$STAGE" -ov -format UDZO "$OUT"

if [ -n "${SIGN_IDENTITY:-}" ]; then
  codesign --force --timestamp --sign "$SIGN_IDENTITY" "$OUT"
  if [ -n "${NOTARY_KEY_PATH:-}" ]; then
    : "${NOTARY_KEY_ID:?set NOTARY_KEY_ID}" "${NOTARY_ISSUER:?set NOTARY_ISSUER}"
    LOG="$(mktemp)"
    xcrun notarytool submit "$OUT" --key "$NOTARY_KEY_PATH" --key-id "$NOTARY_KEY_ID" \
      --issuer "$NOTARY_ISSUER" --wait --timeout 30m | tee "$LOG"
    # notarytool exits 0 for a rejected upload, so read the verdict.
    grep -q 'status: Accepted' "$LOG" || { echo "Notarization was not accepted" >&2; exit 1; }
    xcrun stapler staple "$OUT"
    xcrun stapler validate "$OUT"
  fi
fi
echo "Built ${OUT}"
