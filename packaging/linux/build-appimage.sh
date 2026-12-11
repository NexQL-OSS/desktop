#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
APP_DIR="${ROOT_DIR}/target/NexQL-Desktop.AppDir"
BIN_PATH="${ROOT_DIR}/target/release/nexql-desktop"

if [ ! -x "$BIN_PATH" ]; then
  cargo build --release -p nexql-desktop --manifest-path "${ROOT_DIR}/Cargo.toml"
fi

rm -rf "$APP_DIR"
mkdir -p \
  "${APP_DIR}/usr/bin" \
  "${APP_DIR}/usr/share/applications" \
  "${APP_DIR}/usr/share/mime/packages"

install -Dm755 "$BIN_PATH" "${APP_DIR}/usr/bin/nexql-desktop"
install -Dm644 "${ROOT_DIR}/packaging/linux/nexql-desktop.desktop" "${APP_DIR}/nexql-desktop.desktop"
install -Dm644 "${ROOT_DIR}/packaging/linux/nexql-desktop.desktop" "${APP_DIR}/usr/share/applications/nexql-desktop.desktop"
install -Dm644 "${ROOT_DIR}/packaging/linux/nexql-mime.xml" "${APP_DIR}/usr/share/mime/packages/nexql-desktop.xml"

cat >"${APP_DIR}/AppRun" <<'EOF'
#!/usr/bin/env bash
HERE="$(dirname "$(readlink -f "$0")")"
exec "${HERE}/usr/bin/nexql-desktop" "$@"
EOF
chmod 755 "${APP_DIR}/AppRun"

echo "Built AppDir at ${APP_DIR}"
if command -v appimagetool >/dev/null 2>&1; then
  OUT_IMG="${ROOT_DIR}/target/NexQL-Desktop-x86_64.AppImage"
  appimagetool "$APP_DIR" "$OUT_IMG"
  echo "Built AppImage at ${OUT_IMG}"
else
  echo "appimagetool not found; skipped .AppImage squashfs packaging"
fi
