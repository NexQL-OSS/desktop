#!/usr/bin/env bash
# Builds an AppImage of the release binary.
#   BIN_PATH   the binary (default: target/release/nexql-desktop)
#   OUT_DIR    where the .AppImage goes (default: dist)
#   ARCH       x86_64 or aarch64 (default: this machine)
# Needs `appimagetool` on PATH; in CI it is downloaded and run extracted.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
ARCH="${ARCH:-$(uname -m)}"
BIN_PATH="${BIN_PATH:-${ROOT_DIR}/target/release/nexql-desktop}"
OUT_DIR="${OUT_DIR:-${ROOT_DIR}/dist}"
APP_DIR="${ROOT_DIR}/target/NexQL-Desktop.AppDir"

if [ ! -x "$BIN_PATH" ]; then
  cargo build --release -p nexql-desktop --manifest-path "${ROOT_DIR}/Cargo.toml"
fi

rm -rf "$APP_DIR"
mkdir -p "${APP_DIR}/usr/bin" "${APP_DIR}/usr/share/applications" \
  "${APP_DIR}/usr/share/mime/packages" "${APP_DIR}/usr/share/icons/hicolor/512x512/apps"

install -Dm755 "$BIN_PATH" "${APP_DIR}/usr/bin/nexql-desktop"
install -Dm644 "${ROOT_DIR}/packaging/linux/nexql-desktop.desktop" "${APP_DIR}/nexql-desktop.desktop"
install -Dm644 "${ROOT_DIR}/packaging/linux/nexql-desktop.desktop" "${APP_DIR}/usr/share/applications/nexql-desktop.desktop"
install -Dm644 "${ROOT_DIR}/packaging/linux/nexql-mime.xml" "${APP_DIR}/usr/share/mime/packages/nexql-desktop.xml"
install -Dm644 "${ROOT_DIR}/packaging/icons/nexql-desktop.png" "${APP_DIR}/nexql-desktop.png"
install -Dm644 "${ROOT_DIR}/packaging/icons/nexql-desktop.png" "${APP_DIR}/usr/share/icons/hicolor/512x512/apps/nexql-desktop.png"

cat >"${APP_DIR}/AppRun" <<'EOF'
#!/usr/bin/env bash
HERE="$(dirname "$(readlink -f "$0")")"
exec "${HERE}/usr/bin/nexql-desktop" "$@"
EOF
chmod 755 "${APP_DIR}/AppRun"

echo "Built AppDir at ${APP_DIR}"
if command -v appimagetool >/dev/null 2>&1; then
  mkdir -p "$OUT_DIR"
  OUT_IMG="${OUT_DIR}/nexql-desktop-linux-${ARCH}.AppImage"
  ARCH="$ARCH" appimagetool "$APP_DIR" "$OUT_IMG"
  echo "Built AppImage at ${OUT_IMG}"
else
  echo "appimagetool not found; skipped .AppImage packaging" >&2
  exit 1
fi
