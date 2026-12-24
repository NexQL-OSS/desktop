#!/usr/bin/env bash
# Starts a build that crashes, as an update would leave it, and expects the
# previous build to be back and running after three failed starts.
#
# Needs a display (Linux without one: xvfb-run, and a Vulkan driver such as
# lavapipe). Works on Linux, macOS and in Git Bash on Windows.
#
#   scripts/test-rollback.sh                        builds both programs
#   GOOD=<program> BAD=<program> scripts/test-rollback.sh
set -euo pipefail
cd "$(dirname "$0")/.."

ext=""
[[ "${OSTYPE:-}" == msys* || "${OSTYPE:-}" == cygwin* ]] && ext=".exe"
work="$(mktemp -d)"
mkdir -p "$work/app" "$work/home"
exe="$work/app/nexql-desktop$ext"

target="$(cargo metadata --no-deps --format-version 1 |
  python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
if [ -z "${GOOD:-}" ] || [ -z "${BAD:-}" ]; then
  BAD="$work/bad$ext"
  GOOD="$work/good$ext"
  cargo build --locked -p nexql-desktop --features crash-at-start
  cp "$target/debug/nexql-desktop$ext" "$BAD"
  cargo build --locked -p nexql-desktop
  cp "$target/debug/nexql-desktop$ext" "$GOOD"
fi

# shellcheck disable=SC2317 # called by the trap
stop() {
  if [ -n "$ext" ]; then
    taskkill //F //IM "nexql-desktop$ext" >/dev/null 2>&1 || true
  else
    pkill -f "$exe" 2>/dev/null || true
  fi
  sleep 1
  rm -rf "$work"
}
trap stop EXIT

cp "$BAD" "$exe"
cp "$GOOD" "$exe.old"
export HOME="$work/home" XDG_CONFIG_HOME="$work/home/config" XDG_DATA_HOME="$work/home/data"
# The app keeps its files under the user profile, which Windows names itself.
if [ -n "$ext" ]; then
  USERPROFILE="$(cygpath -w "$work/home")"
  export USERPROFILE
fi
export NEXQL_GO_BACK=yes


if [[ "${OSTYPE:-}" == linux* ]] && [ -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then
  Xvfb :97 -screen 0 1280x800x24 >/dev/null 2>&1 &
  xvfb=$!
  trap 'kill "$xvfb" 2>/dev/null || true; stop' EXIT
  export DISPLAY=:97
  sleep 1
fi

for start in 1 2 3; do
  if "$exe" >"$work/start-$start.txt" 2>&1; then
    echo "error: the broken build did not fail on start $start" >&2
    exit 1
  fi
  cmp -s "$exe" "$BAD" || { echo "error: replaced after $start failed starts" >&2; exit 1; }
done
echo "three failed starts"

"$exe" >"$work/start-4.txt" 2>&1 || { cat "$work/start-4.txt" >&2; exit 1; }
cmp -s "$exe" "$GOOD" || { echo "error: the previous build is not back" >&2; exit 1; }
[ ! -e "$exe.old" ] || { echo "error: the previous build is still aside" >&2; exit 1; }
history="$(find "$work/home" -name update-history.json)"
version="$("$exe" --version | cut -d' ' -f2 | tr -d '\r')"
python3 - "$history" "$version" <<'PY'
import json, sys
failed = json.load(open(sys.argv[1], encoding="utf-8"))["failed"]
assert failed == [sys.argv[2]], failed
PY
echo "the previous build is back, and $version is not offered again"

# Removed by the build that is back, once its window is open.
for _ in $(seq 90); do
  if [ ! -e "$exe.new" ]; then
    echo "the previous build runs"
    exit 0
  fi
  sleep 1
done
echo "error: the previous build did not open its window" >&2
exit 1
