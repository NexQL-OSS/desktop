#!/usr/bin/env bash
# Fails unless the app has two keys for signed updates: the active one and a
# spare. A version without them could never update itself.
#
#   scripts/check-update-keys.sh [update_keys.txt]
set -euo pipefail
keys="${1:-$(dirname "$0")/../crates/nexql-desktop/src/update_keys.txt}"
count="$(grep -cE '^[A-Za-z0-9._-]+ [A-Za-z0-9+/]{43}=$' "$keys" || true)"
names="$( (grep -vE "^(#|$)" "$keys" || true) | cut -d" " -f1 | sort -u | wc -l)"
if [ "$count" -lt 2 ] || [ "$names" -lt 2 ]; then
  echo "error: $keys has $count usable keys, and a release needs two (docs/code-signing.md)" >&2
  exit 1
fi
echo "$count update keys"
