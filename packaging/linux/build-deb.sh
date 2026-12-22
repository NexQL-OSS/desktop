#!/usr/bin/env bash
# Builds a .deb that installs NexQL Desktop under /usr.
#   BIN_PATH   the binary (default: target/release/nexql-desktop)
#   OUT_DIR    where the .deb goes (default: dist)
#   DEB_ARCH   amd64 or arm64 (default: dpkg's)
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
BIN_PATH="${BIN_PATH:-${ROOT_DIR}/target/release/nexql-desktop}"
OUT_DIR="${OUT_DIR:-${ROOT_DIR}/dist}"
DEB_ARCH="${DEB_ARCH:-$(dpkg --print-architecture)}"
VERSION="$(grep -m1 '^version' "${ROOT_DIR}/Cargo.toml" | cut -d'"' -f2)"
PKG="${ROOT_DIR}/target/deb/nexql-desktop_${VERSION}_${DEB_ARCH}"

rm -rf "$PKG"
install -Dm755 "$BIN_PATH" "${PKG}/usr/bin/nexql-desktop"
install -Dm644 "${ROOT_DIR}/packaging/linux/nexql-desktop.desktop" "${PKG}/usr/share/applications/nexql-desktop.desktop"
install -Dm644 "${ROOT_DIR}/packaging/linux/nexql-mime.xml" "${PKG}/usr/share/mime/packages/nexql-desktop.xml"
install -Dm644 "${ROOT_DIR}/packaging/icons/nexql-desktop.png" "${PKG}/usr/share/icons/hicolor/512x512/apps/nexql-desktop.png"
install -Dm644 "${ROOT_DIR}/README.md" "${PKG}/usr/share/doc/nexql-desktop/README.md"
install -m644 "${ROOT_DIR}/LICENSE-APACHE" "${ROOT_DIR}/LICENSE-GPL" "${PKG}/usr/share/doc/nexql-desktop/"

mkdir -p "${PKG}/DEBIAN"
cat >"${PKG}/DEBIAN/control" <<EOF
Package: nexql-desktop
Version: ${VERSION}
Section: database
Priority: optional
Architecture: ${DEB_ARCH}
Maintainer: NexQL-OSS <noreply@nexql.dev>
Homepage: https://github.com/NexQL-OSS/desktop
Depends: libc6, libssl3 | libssl3t64, libvulkan1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libxcb1, libdbus-1-3, libfontconfig1, libfreetype6
Recommends: postgresql-client
Description: Fast native PostgreSQL workbench
 NexQL Desktop is a native PostgreSQL workbench built with Rust and GPUI:
 query editor, notebooks, schema explorer, EXPLAIN and ERD views.
EOF
for hook in postinst postrm; do
  cat >"${PKG}/DEBIAN/${hook}" <<'EOF'
#!/bin/sh
set -e
command -v update-desktop-database >/dev/null && update-desktop-database -q /usr/share/applications || true
command -v update-mime-database >/dev/null && update-mime-database /usr/share/mime || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q /usr/share/icons/hicolor || true
exit 0
EOF
  chmod 755 "${PKG}/DEBIAN/${hook}"
done

mkdir -p "$OUT_DIR"
OUT="${OUT_DIR}/nexql-desktop-linux-${DEB_ARCH}.deb"
dpkg-deb --root-owner-group --build "$PKG" "$OUT"
echo "Built ${OUT}"
