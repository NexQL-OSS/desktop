#!/usr/bin/env bash
# Does the ACCESS scenario of docs/qa-matrix.md on Linux: connects, runs a
# query, reads a cell, edits it and commits, with keys only, and knows what is
# on screen only from what the app tells a screen reader (AT-SPI, which Orca
# uses). Prints what it heard.
#
# Needs: Xvfb (or a display), dbus, at-spi2-core, python3-pyatspi, xdotool, a
# Vulkan driver such as lavapipe, psql, and NEXQL_TEST_PG_URL for a disposable
# server without a password.
#
#   scripts/test-screen-reader.sh [program]
set -euo pipefail
cd "$(dirname "$0")/.."
: "${NEXQL_TEST_PG_URL:?a disposable server}"

if [ -z "${1:-}" ]; then
  cargo build --locked -p nexql-desktop
  target="$(cargo metadata --no-deps --format-version 1 |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
  program="$target/debug/nexql-desktop"
else
  program="$1"
fi

# A bus and a display of its own, so nothing on this desktop is touched.
if [ -z "${NEXQL_SR_INNER:-}" ]; then
  export NEXQL_SR_INNER=1
  exec xvfb-run -a -s "-screen 0 1440x900x24" dbus-run-session -- "$0" "$program"
fi

work="$(mktemp -d)"
trap 'kill "${app:-}" 2>/dev/null || true; rm -rf "$work"' EXIT
psql "$NEXQL_TEST_PG_URL" -qX -v ON_ERROR_STOP=1 <<'SQL'
DROP SCHEMA IF EXISTS sr_test CASCADE;
CREATE SCHEMA sr_test;
CREATE TABLE sr_test.people (id int PRIMARY KEY, name text NOT NULL, country text);
INSERT INTO sr_test.people VALUES (1, 'Ada', 'UK'), (2, 'Grace', 'US'), (3, 'Linus', 'FI');
SQL

export HOME="$work/home" XDG_CONFIG_HOME="$work/home/config" XDG_DATA_HOME="$work/home/data"
mkdir -p "$XDG_CONFIG_HOME/nexql" "$XDG_DATA_HOME"
echo '{"onboarding_done": true, "auto_update_check": false}' >"$XDG_CONFIG_HOME/nexql/settings.json"

# What Orca does when it starts: tells programs that someone listens.
/usr/libexec/at-spi-bus-launcher --launch-immediately &
sleep 1
gdbus call --session --dest org.a11y.Bus --object-path /org/a11y/bus \
  --method org.freedesktop.DBus.Properties.Set org.a11y.Status ScreenReaderEnabled '<true>' >/dev/null
gdbus call --session --dest org.a11y.Bus --object-path /org/a11y/bus \
  --method org.freedesktop.DBus.Properties.Set org.a11y.Status IsEnabled '<true>' >/dev/null

"$program" >"$work/app.txt" 2>&1 &
app=$!
python="$(command -v python3.12 || command -v python3)"
"$python" scripts/screen_reader_task.py "$NEXQL_TEST_PG_URL" 2>"$work/task.txt" || {
  grep -vE 'dbind-WARNING|^$' "$work/task.txt" >&2
  tail -20 "$work/app.txt" >&2
  exit 1
}
name="$(psql "$NEXQL_TEST_PG_URL" -qXAt -c 'SELECT name FROM sr_test.people WHERE id = 1')"
[ "$name" = "Ada Lovelace" ] || { echo "error: the row holds $name" >&2; exit 1; }
psql "$NEXQL_TEST_PG_URL" -qX -c 'DROP SCHEMA sr_test CASCADE'
echo "the change is in the table"
