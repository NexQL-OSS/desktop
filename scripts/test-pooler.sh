#!/usr/bin/env bash
# Runs the connection and result tests through a throwaway PgBouncer, once in
# transaction mode and once in session mode (docs/adr/009). Needs pgbouncer and
# NEXQL_TEST_PG_URL pointing at a disposable PostgreSQL that lets its user in
# without a password.
set -euo pipefail

: "${NEXQL_TEST_PG_URL:?set NEXQL_TEST_PG_URL to a disposable database}"
PGBOUNCER="$(command -v pgbouncer || echo /usr/sbin/pgbouncer)"
# The port managed transaction poolers use, which the app recognises.
PORT="${NEXQL_TEST_POOLER_PORT:-6432}"
DIR="$(mktemp -d)"
PID=""

cleanup() {
  [ -n "$PID" ] && kill "$PID" 2>/dev/null || true
  rm -rf "$DIR"
}
trap cleanup EXIT

# postgres://user@host:port/database?...
rest="${NEXQL_TEST_PG_URL#*://}"
user="${rest%%@*}"
rest="${rest#*@}"
address="${rest%%/*}"
host="${address%%:*}"
port="${address##*:}"
database="${rest#*/}"
database="${database%%\?*}"
[[ "$user" != *:* && "$rest" != "$NEXQL_TEST_PG_URL" && "$address" == *:* ]] || {
  echo "error: need postgres://user@host:port/database without a password" >&2
  exit 1
}

cd "$(dirname "$0")/.."
for mode in transaction session; do
  cat >"$DIR/pgbouncer.ini" <<INI
[databases]
$database = host=$host port=$port dbname=$database
[pgbouncer]
listen_addr = 127.0.0.1
listen_port = $PORT
unix_socket_dir =
auth_type = any
pool_mode = $mode
max_client_conn = 200
default_pool_size = 20
logfile = $DIR/pgbouncer.log
; Drivers send it at the start; a pooler cannot keep it per client.
ignore_startup_parameters = extra_float_digits
INI
  as=()
  if [ "$(id -u)" = 0 ]; then # it refuses to run as root
    chown -R nobody "$DIR"
    as=(-u nobody)
  fi
  # `auth_type = any` logs in as the user named for the database.
  sed -i "s/^\($database = .*\)/\1 user=$user/" "$DIR/pgbouncer.ini"
  "$PGBOUNCER" -q "${as[@]}" "$DIR/pgbouncer.ini" &
  PID=$!
  sleep 1
  kill -0 "$PID" || { cat "$DIR/pgbouncer.log"; exit 1; }

  echo "== PgBouncer, pool_mode = $mode"
  NEXQL_TEST_POOLER="$mode" \
    NEXQL_TEST_PG_URL="postgres://$user@127.0.0.1:$PORT/$database?sslmode=disable" \
    cargo test --locked --no-fail-fast -p nexql-desktop-engine \
    --test live_postgres --test result_fidelity --test live_pooler || {
    echo "--- pgbouncer log ---"
    tail -40 "$DIR/pgbouncer.log"
    exit 1
  }
  kill "$PID"
  wait "$PID" 2>/dev/null || true
  PID=""
done
