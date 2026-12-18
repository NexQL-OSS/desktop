#!/usr/bin/env bash
# Rewrites every package-manager manifest for a released version.
#
#   packaging/update-manifests.sh 0.2.1
#
# Downloads the release artifacts into a temporary directory, checks them
# against the release's SHA256SUMS.txt, and rewrites version and sha256 in:
#   homebrew/nexql-desktop.rb
#   winget/NexQL-OSS.NexQLDesktop/<version>/   (copied from the newest older version)
#   flatpak/dev.nexql.desktop.yml and its metainfo release entry
#   linux/PKGBUILD                              (pkgver only, sources are git tags)
#   aur/nexql-desktop-bin/PKGBUILD
#
# Environment:
#   REPO          GitHub repo (default NexQL-OSS/desktop)
#   RELEASE_DATE  YYYY-MM-DD for winget and metainfo (default: today, UTC)
#   KEEP_DOWNLOADS=1  keep the temp directory and print its path
#
# It only edits files in this repository. It publishes nothing.
set -euo pipefail

VERSION="${1:-}"
if [[ ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]]; then
  echo "usage: $0 <version>   e.g. $0 0.2.1" >&2
  exit 2
fi

REPO="${REPO:-NexQL-OSS/desktop}"
RELEASE_DATE="${RELEASE_DATE:-$(date -u +%F)}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BASE="https://github.com/${REPO}/releases/download/v${VERSION}"
RAW="https://raw.githubusercontent.com/${REPO}/v${VERSION}/packaging"

WORK="$(mktemp -d)"
if [[ "${KEEP_DOWNLOADS:-0}" = 1 ]]; then
  echo "downloads kept in $WORK"
else
  trap 'rm -rf "$WORK"' EXIT
fi

fetch() { # fetch <url> <name>
  echo "fetching $2"
  curl --fail --location --silent --show-error --retry 3 -o "$WORK/$2" "$1"
}

# ---- download ---------------------------------------------------------------
fetch "$BASE/SHA256SUMS.txt" SHA256SUMS.txt
ASSETS=(
  nexql-desktop-macos-arm64.dmg
  nexql-desktop-macos-x86_64.dmg
  nexql-desktop-windows-x86_64.msi
  nexql-desktop-windows-arm64.msi
  nexql-desktop-linux-x86_64.tar.gz
  nexql-desktop-linux-aarch64.tar.gz
)
for a in "${ASSETS[@]}"; do fetch "$BASE/$a" "$a"; done
# Not release assets: files from the tag that the Flatpak and the -bin package use.
fetch "$RAW/linux/nexql-desktop.desktop" nexql-desktop.desktop
fetch "$RAW/linux/nexql-mime.xml" nexql-mime.xml
fetch "$RAW/icons/nexql-desktop.png" nexql-desktop.png

# ---- verify and hash --------------------------------------------------------
declare -A SHA
for a in "${ASSETS[@]}"; do
  SHA[$a]="$(sha256sum "$WORK/$a" | cut -d' ' -f1)"
  published="$(awk -v f="$a" '$2 == f || $2 == "*" f { print $1 }' "$WORK/SHA256SUMS.txt")"
  if [[ -z "$published" ]]; then
    echo "error: $a is not listed in SHA256SUMS.txt" >&2
    exit 1
  fi
  if [[ "$published" != "${SHA[$a]}" ]]; then
    echo "error: $a does not match SHA256SUMS.txt (${SHA[$a]} vs $published)" >&2
    exit 1
  fi
done
for f in nexql-desktop.desktop nexql-mime.xml nexql-desktop.png; do
  SHA[$f]="$(sha256sum "$WORK/$f" | cut -d' ' -f1)"
done

# ---- helpers ----------------------------------------------------------------
sed_i() { # portable in-place sed (GNU and BSD)
  local expr="$1" file="$2"
  sed -E "$expr" "$file" >"$file.tmp" && mv "$file.tmp" "$file"
}

# ---- Homebrew cask ----------------------------------------------------------
CASK="$HERE/homebrew/nexql-desktop.rb"
sed_i "s/^(  version \")[^\"]+/\1${VERSION}/" "$CASK"
sed_i "s/(sha256 arm: +\")[0-9a-f]{64}/\1${SHA[nexql-desktop-macos-arm64.dmg]}/" "$CASK"
sed_i "s/(intel: +\")[0-9a-f]{64}/\1${SHA[nexql-desktop-macos-x86_64.dmg]}/" "$CASK"

# ---- winget -----------------------------------------------------------------
WG_ROOT="$HERE/winget/NexQL-OSS.NexQLDesktop"
WG_DIR="$WG_ROOT/$VERSION"
if [[ ! -d "$WG_DIR" ]]; then
  prev="$(find "$WG_ROOT" -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort -V | tail -n1)"
  [[ -n "$prev" ]] || { echo "error: no earlier winget manifest to copy" >&2; exit 1; }
  cp -R "$WG_ROOT/$prev" "$WG_DIR"
fi
for f in "$WG_DIR"/*.yaml; do
  sed_i "s/^(PackageVersion: ).*/\1${VERSION}/" "$f"
done
INST="$WG_DIR/NexQL-OSS.NexQLDesktop.installer.yaml"
sed_i "s#/download/v[^/]+/#/download/v${VERSION}/#" "$INST"
sed_i "s/^(ReleaseDate: ).*/\1${RELEASE_DATE}/" "$INST"
# The installer file lists x64 first, then arm64.
awk -v x64="${SHA[nexql-desktop-windows-x86_64.msi]}" -v arm="${SHA[nexql-desktop-windows-arm64.msi]}" '
  /InstallerUrl:.*windows-x86_64\.msi/ { which = x64 }
  /InstallerUrl:.*windows-arm64\.msi/  { which = arm }
  /InstallerSha256:/ { sub(/InstallerSha256: .*/, "InstallerSha256: " toupper(which)) }
  { print }
' "$INST" >"$INST.tmp" && mv "$INST.tmp" "$INST"

# ---- Flatpak ----------------------------------------------------------------
FP="$HERE/flatpak/dev.nexql.desktop.yml"
awk \
  -v x64="${SHA[nexql-desktop-linux-x86_64.tar.gz]}" \
  -v arm="${SHA[nexql-desktop-linux-aarch64.tar.gz]}" \
  -v desk="${SHA[nexql-desktop.desktop]}" \
  -v mime="${SHA[nexql-mime.xml]}" \
  -v icon="${SHA[nexql-desktop.png]}" '
  /url:.*linux-x86_64\.tar\.gz/    { which = x64 }
  /url:.*linux-aarch64\.tar\.gz/   { which = arm }
  /url:.*nexql-desktop\.desktop/   { which = desk }
  /url:.*nexql-mime\.xml/          { which = mime }
  /url:.*icons\/nexql-desktop\.png/ { which = icon }
  /^ +sha256: / { sub(/sha256: .*/, "sha256: " which) }
  { print }
' "$FP" >"$FP.tmp" && mv "$FP.tmp" "$FP"
sed_i "s#/download/v[0-9][^/]*/#/download/v${VERSION}/#; s#/NexQL-OSS/desktop/v[0-9][^/]*/#/NexQL-OSS/desktop/v${VERSION}/#" "$FP"
META="$HERE/flatpak/dev.nexql.desktop.metainfo.xml"
sed_i "s#/NexQL-OSS/desktop/v[0-9][^/]*/#/NexQL-OSS/desktop/v${VERSION}/#" "$META"
if ! grep -q "<release version=\"${VERSION}\"" "$META"; then
  # Newest release first (awk, because BSD sed has no \n in replacements).
  awk -v v="$VERSION" -v d="$RELEASE_DATE" '
    { print }
    /<releases>/ {
      printf "    <release version=\"%s\" date=\"%s\">\n", v, d
      print "      <url>https://github.com/NexQL-OSS/desktop/blob/main/CHANGELOG.md</url>"
      print "    </release>"
    }
  ' "$META" >"$META.tmp" && mv "$META.tmp" "$META"
fi

# ---- AUR --------------------------------------------------------------------
sed_i "s/^(pkgver=).*/\1${VERSION}/; s/^(pkgrel=).*/\11/" "$HERE/linux/PKGBUILD"
BIN="$HERE/aur/nexql-desktop-bin/PKGBUILD"
sed_i "s/^(pkgver=).*/\1${VERSION}/; s/^(pkgrel=).*/\11/" "$BIN"
# sha256sums=(desktop xml png), then per-arch arrays. Rewrite line by line.
awk \
  -v desk="${SHA[nexql-desktop.desktop]}" \
  -v mime="${SHA[nexql-mime.xml]}" \
  -v icon="${SHA[nexql-desktop.png]}" \
  -v x64="${SHA[nexql-desktop-linux-x86_64.tar.gz]}" \
  -v arm="${SHA[nexql-desktop-linux-aarch64.tar.gz]}" '
  /^sha256sums=\(/        { mode = "common"; n = 0 }
  /^sha256sums_x86_64=\(/ { mode = "x64" }
  /^sha256sums_aarch64=\(/ { mode = "arm" }
  mode == "common" && match($0, /\047[0-9a-f]+\047/) {
    h = (n == 0 ? desk : (n == 1 ? mime : icon)); n++
    $0 = substr($0, 1, RSTART) h substr($0, RSTART + RLENGTH - 1)
  }
  mode == "x64" && match($0, /\047[0-9a-f]+\047/) { $0 = substr($0, 1, RSTART) x64 substr($0, RSTART + RLENGTH - 1) }
  mode == "arm" && match($0, /\047[0-9a-f]+\047/) { $0 = substr($0, 1, RSTART) arm substr($0, RSTART + RLENGTH - 1) }
  /\)$/ { mode = "" }
  { print }
' "$BIN" >"$BIN.tmp" && mv "$BIN.tmp" "$BIN"

# ---- sanity -----------------------------------------------------------------
if grep -rEq '(^|[^0-9a-fA-F])0{64}([^0-9a-fA-F]|$)' \
  "$CASK" "$INST" "$FP" "$BIN"; then
  echo "error: a placeholder hash is still present" >&2
  exit 1
fi

cat <<EOF

Updated for v${VERSION}. Review with: git diff -- packaging
Next steps (see packaging/README.md): regenerate .SRCINFO for both AUR packages,
validate winget with 'winget validate', and test the cask and Flatpak locally.
EOF
