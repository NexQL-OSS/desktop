#!/usr/bin/env bash
# Installs appimagetool, and the AppImage runtime it puts into every image, at
# fixed versions with fixed checksums. For CI runners.
#   ARCH   x86_64 or aarch64 (default: this machine)
#   DEST   where the command goes (default: /usr/local/bin/appimagetool)
set -euo pipefail

ARCH="${ARCH:-$(uname -m)}"
DEST="${DEST:-/usr/local/bin/appimagetool}"
TOOL_VERSION=1.9.1
RUNTIME_VERSION=20251108
case "$ARCH" in
  x86_64)
    TOOL_SHA=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
    RUNTIME_SHA=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
    ;;
  aarch64)
    TOOL_SHA=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158
    RUNTIME_SHA=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444
    ;;
  *) echo "no appimagetool for $ARCH" >&2; exit 1 ;;
esac

DIR="${APPIMAGETOOL_DIR:-/tmp/appimagetool-$TOOL_VERSION}"
mkdir -p "$DIR"
fetch() { # fetch <url> <file> <sha256>
  curl -fsSL --retry 3 -o "$2" "$1"
  echo "$3  $2" | sha256sum --check --quiet -
}
fetch "https://github.com/AppImage/appimagetool/releases/download/$TOOL_VERSION/appimagetool-$ARCH.AppImage" \
  "$DIR/tool" "$TOOL_SHA"
fetch "https://github.com/AppImage/type2-runtime/releases/download/$RUNTIME_VERSION/runtime-$ARCH" \
  "$DIR/runtime" "$RUNTIME_SHA"
chmod +x "$DIR/tool"

# Runners have no FUSE: run the tool extracted.
sudo tee "$DEST" >/dev/null <<EOF
#!/bin/sh
APPIMAGE_EXTRACT_AND_RUN=1 exec "$DIR/tool" --runtime-file "$DIR/runtime" "\$@"
EOF
sudo chmod +x "$DEST"
