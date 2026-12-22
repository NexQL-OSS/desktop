#!/usr/bin/env bash
# Runs the SSH tunnel test against a throwaway sshd and ssh-agent owned by the
# current user. Needs NEXQL_TEST_PG_URL pointing at a disposable PostgreSQL.
set -euo pipefail

: "${NEXQL_TEST_PG_URL:?set NEXQL_TEST_PG_URL to a disposable database}"
SSHD="$(command -v sshd || echo /usr/sbin/sshd)"
PORT="${NEXQL_TEST_SSH_PORT:-22522}"
DIR="$(mktemp -d)"
SSHD_PID=""

cleanup() {
  [ -n "$SSHD_PID" ] && kill "$SSHD_PID" 2>/dev/null || true
  [ -n "${SSH_AGENT_PID:-}" ] && kill "$SSH_AGENT_PID" 2>/dev/null || true
  rm -rf "$DIR"
}
trap cleanup EXIT

ssh-keygen -q -t ed25519 -N '' -f "$DIR/host_key"
ssh-keygen -q -t ed25519 -N '' -f "$DIR/user_key"
ssh-keygen -q -t rsa -b 3072 -N '' -f "$DIR/rsa_key"
ssh-keygen -q -t ed25519 -N 'correct horse' -f "$DIR/locked_key"
cat "$DIR"/{user,rsa,locked}_key.pub >"$DIR/authorized_keys"

cat >"$DIR/sshd_config" <<EOF
Port $PORT
ListenAddress 127.0.0.1
HostKey $DIR/host_key
AuthorizedKeysFile $DIR/authorized_keys
PidFile $DIR/sshd.pid
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
StrictModes no
AllowTcpForwarding yes
EOF

"$SSHD" -D -f "$DIR/sshd_config" -E "$DIR/sshd.log" &
SSHD_PID=$!
sleep 1
kill -0 "$SSHD_PID" || { cat "$DIR/sshd.log"; exit 1; }

eval "$(ssh-agent -s)" >/dev/null
ssh-add -q "$DIR/user_key"

cd "$(dirname "$0")/.."
NEXQL_TEST_SSH_PORT="$PORT" NEXQL_TEST_SSH_KEY="$DIR/user_key" \
  USER="${USER:-$(id -un)}" \
  cargo test -p nexql-desktop-engine --test live_ssh -- --nocapture || {
  echo "--- sshd log ---"
  tail -40 "$DIR/sshd.log"
  exit 1
}
