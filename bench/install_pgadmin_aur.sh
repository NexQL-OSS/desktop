#!/usr/bin/env bash
# Alternative to the extracted pgAdmin 4 debs: install the Arch AUR package.
# Run this yourself (yay needs sudo); the benchmark harness never runs it.
#
# The AUR pgadmin4-desktop package (9.20-1) unpacks the same upstream noble
# .deb into /usr/pgadmin4, so the launch path is /usr/pgadmin4/bin/pgadmin4.
set -euo pipefail

if ! command -v yay >/dev/null 2>&1; then
  echo "yay not found; install yay first" >&2
  exit 1
fi

yay -S --needed pgadmin4-desktop

echo "pgAdmin 4 desktop installed."
echo "Launch path: /usr/pgadmin4/bin/pgadmin4"
echo "Run it with:  /usr/pgadmin4/bin/pgadmin4 --no-sandbox"

if [[ "${1:-}" == "--launch" ]]; then
  exec /usr/pgadmin4/bin/pgadmin4 --no-sandbox
fi
