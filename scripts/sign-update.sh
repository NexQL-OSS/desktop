#!/usr/bin/env bash
# Makes the keys for update.json and signs it. Runs on the maintainer's own
# machine, never in CI. Needs OpenSSL 3.
#
#   scripts/sign-update.sh new-key <name> <private key file>
#       writes a new private key (it asks for a passphrase) and prints the line
#       for crates/nexql-desktop/src/update_keys.txt
#   scripts/sign-update.sh sign <name> <private key file> <folder>
#       checks every file in <folder> against update.json there, then writes
#       update.json.sig beside it
set -euo pipefail

die() {
  echo "error: $*" >&2
  exit 1
}

# The last 32 bytes of the DER form are the raw key. PASS_ARGS is for tests.
read -ra pass_args <<<"${PASS_ARGS:-}"
public_line() {
  printf '%s %s\n' "$1" \
    "$(openssl pkey -in "$2" "${pass_args[@]}" -pubout -outform DER | tail -c 32 | base64 -w0)"
}

[[ "${2:-}" =~ ^[A-Za-z0-9._-]+$ ]] || die "usage: see the top of $0"
name="$2"
key="${3:?private key file}"

case "$1" in
  new-key)
    [ ! -e "$key" ] || die "$key exists already"
    (
      umask 077
      if [ -n "${PASS_ARGS:-}" ]; then
        openssl genpkey -algorithm ed25519 -out "$key"
      else
        openssl genpkey -algorithm ed25519 -aes256 -out "$key"
      fi
    )
    public_line "$name" "$key"
    ;;
  sign)
    dir="${4:?folder with update.json}"
    keys="${UPDATE_KEYS:-$(dirname "$0")/../crates/nexql-desktop/src/update_keys.txt}"
    grep -qxF "$(public_line "$name" "$key")" "$keys" ||
      die "$keys does not have this key as $name, so the app would refuse the signature"
    python3 - "$dir" <<'PY'
import hashlib, json, os, sys

folder = sys.argv[1]
with open(f"{folder}/update.json", encoding="utf-8") as text:
    files = json.load(text)["files"]
for name, digest in files.items():
    if os.path.basename(name) != name:
        sys.exit(f"error: {name} is not a plain file name")
    try:
        with open(f"{folder}/{name}", "rb") as data:
            found = hashlib.file_digest(data, "sha256").hexdigest()
    except FileNotFoundError:
        sys.exit(f"error: {name} is not in {folder}; download every file of the draft")
    if found != digest:
        sys.exit(f"error: {name} does not match update.json")
print(f"{len(files)} files match update.json")
PY
    raw="$(mktemp)"
    trap 'rm -f "$raw"' EXIT
    openssl pkeyutl -sign -rawin -inkey "$key" "${pass_args[@]}" -in "$dir/update.json" -out "$raw"
    printf '%s %s\n' "$name" "$(base64 -w0 "$raw")" >"$dir/update.json.sig"
    echo "wrote $dir/update.json.sig"
    ;;
  *) die "usage: see the top of $0" ;;
esac
