#!/usr/bin/env bash
# Going back one version must not lose anything: 0.2.4 has to read the state
# database this version writes, and this version what 0.2.4 wrote.
# Runs a small test inside an old checkout and inside this one, by turns, on
# the same files. The old version is built from its own source and lock file.
#
#   OLD_REF   what to go back to (default below)
#   OLD_DIR   where to check it out (default: target/downgrade)
#
# Leaves nothing behind but the old checkout, which the next run uses again.
set -euo pipefail
cd "$(dirname "$0")/.."

OLD_REF="${OLD_REF:-fd7123aa90456286280c6d884f8a983c3359d86d}" # 0.2.4; use the tag v0.2.4 once it exists
OLD_DIR="${OLD_DIR:-$PWD/target/downgrade/desktop}"
SHARED="$(mktemp -d)"
trap 'rm -rf "$SHARED"' EXIT

if [ ! -d "$OLD_DIR/.git" ]; then
  mkdir -p "$(dirname "$OLD_DIR")"
  git clone --quiet --shared --no-checkout . "$OLD_DIR"
fi
git -C "$OLD_DIR" checkout --quiet --force "$OLD_REF"
# 0.2.4 took mcp from a sibling folder; its git pin is the same commit.
if grep -q '^\[patch' "$OLD_DIR/Cargo.toml"; then
  sed -i.bak '/^# Co-development override (ADR-002)/,$d' "$OLD_DIR/Cargo.toml"
fi

mkdir -p "$OLD_DIR/crates/nexql-state/tests"
cp crates/nexql-state/tests/shared_file.rs "$OLD_DIR/crates/nexql-state/tests/"

step() { # step <old|new> <write|read> <file>
  local dir="$PWD" target="$PWD/target"
  [ "$1" = new ] || { dir="$OLD_DIR"; target="$PWD/target/downgrade/build"; }
  echo "== the $1 version: $2 $3"
  (cd "$dir" && NEXQL_SHARED_STATE="$SHARED/$3" NEXQL_SHARED_STEP="$2" CARGO_TARGET_DIR="$target" \
    cargo test --quiet -p nexql-state --test shared_file)
}

# Back: written here, used there, and used here again.
step new write back.db
step old read back.db
step new read back.db
# Forward and back: written there, updated here, used there again.
step old write forward.db
step new read forward.db
step old read forward.db
# The copy made before the update is one the old version can use as well. There
# is one when this version changed the database.
schema() {
  sed -n 's/^pub const CURRENT_SCHEMA_VERSION: i64 = \([0-9]*\);$/\1/p' \
    "$1/crates/nexql-state/src/migrations.rs" | grep .
}
before="$(schema "$OLD_DIR")"
after="$(schema .)"
if [ "$before" != "$after" ]; then
  cp "$SHARED"/forward.db.v*.bak "$SHARED/copy.db"
  step old read copy.db
else
  echo "== both use database version $after, so there is no copy to read"
fi
echo "Both versions read each other's database."
