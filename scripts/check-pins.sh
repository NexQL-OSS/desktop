#!/usr/bin/env bash
# Checks that every place naming an mcp or vsc-themes version names the same
# one, so that a tag always builds the same app. Changes nothing.
#
#   scripts/check-pins.sh [<checkout of the pro repository>]
#
# With the pro checkout, its desktop crate and workflow are compared too.
set -euo pipefail
cd "$(dirname "$0")/.."

fail=0
err() { echo "error: $*" >&2; fail=1; }

CRATES="nexql-conn nexql-policy nexql-index nexql-tools nexql-proto"

# `tag=v0.7.7` or `rev=<commit>` for every mcp line of a Cargo.toml, once each.
mcp_pins() {
  sed -nE '/^nexql-[a-z]+ = \{ git = "https:\/\/github.com\/NexQL-OSS\/mcp"/{
    s/.*(tag|rev|branch) = "([^"]+)".*/\1=\2/p
  }' "$1" | sort -u
}

pin="$(mcp_pins Cargo.toml)"
[ "$(wc -l <<<"$pin")" -eq 1 ] || err "Cargo.toml names several mcp versions: $(tr '\n' ' ' <<<"$pin")"
case "$pin" in
  tag=* | rev=*) ;;
  *) err "Cargo.toml must pin mcp to a tag or rev, found '${pin:-nothing}'" ;;
esac
for crate in $CRATES; do
  grep -qE "^$crate = \{ git = \"https://github.com/NexQL-OSS/mcp\"" Cargo.toml ||
    err "Cargo.toml does not take $crate from the mcp repository"
done
! grep -q '^\[patch' Cargo.toml ||
  err "Cargo.toml has a [patch] section; use dev/sibling-mcp.toml for local work"

# Building against ../mcp rewrites the lock file; that must not be committed.
for crate in $CRATES; do
  source="$(awk -v n="name = \"$crate\"" '$0 == n { on = 1; next } /^\[\[package\]\]/ { on = 0 } on && /^source = / { print }' Cargo.lock)"
  [[ "$source" == "source = \"git+https://github.com/NexQL-OSS/mcp?${pin}#"* ]] ||
    err "Cargo.lock has $crate from '${source:-a local path}', not from mcp at $pin"
done
commit="$(sed -nE 's/^source = "git\+https:\/\/github.com\/NexQL-OSS\/mcp\?[^#]*#([0-9a-f]{40})"/\1/p' Cargo.lock | sort -u)"

themes="$(grep -v '^#' vsc-themes.ref | head -n 1)"
[[ "$themes" =~ ^([0-9a-f]{40}|v[0-9]+\.[0-9]+\.[0-9]+.*)$ ]] ||
  err "vsc-themes.ref must be a full commit or a version tag, found '$themes'"

# The themes are checked out in one place, and mcp nowhere.
if grep -nE 'repository: +nexql-oss/(vsc-themes|mcp)' -i .github/workflows/*.yml | grep -v 'latest-upstream.yml'; then
  err "check out the themes with .github/actions/themes, and mcp not at all"
fi

pkg_themes="$(sed -nE 's/^_themes_rev=([^ ]+).*/\1/p' packaging/linux/PKGBUILD)"
[ "$pkg_themes" = "$themes" ] || err "packaging/linux/PKGBUILD has themes $pkg_themes, vsc-themes.ref has $themes"

if [ $# -gt 0 ]; then
  crate_toml="$1/desktop/nexql-desktop-pro/Cargo.toml"
  pro="$(mcp_pins "$crate_toml")"
  [ "$pro" = "$pin" ] || err "$crate_toml has mcp '$(tr '\n' ' ' <<<"$pro")', this repository has '$pin'"
  ! grep -q '^\[patch' "$crate_toml" || err "$crate_toml has a [patch] section"
  ref="$(sed -nE 's/^  DESKTOP_REF: +([^ ]+).*/\1/p' "$1/.github/workflows/desktop-pro.yml")"
  [[ "$ref" =~ ^([0-9a-f]{40}|v[0-9]+\.[0-9]+\.[0-9]+.*)$ ]] ||
    err "desktop-pro.yml must build a desktop tag or commit, found '$ref'"
fi

[ "$fail" -eq 0 ] || exit 1
echo "mcp $pin (${commit:0:10}), themes ${themes:0:10}"
