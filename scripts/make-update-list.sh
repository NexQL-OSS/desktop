#!/usr/bin/env bash
# Writes update.json, the list of a release's files that the maintainer signs.
#
#   scripts/make-update-list.sh <version> <folder with SHA256SUMS.txt>
#
# A version with a suffix (0.5.0-beta.1) is a beta release.
set -euo pipefail
version="${1#v}"
dir="$2"
python3 - "$version" "$dir" <<'PY'
import json, re, sys

version, folder = sys.argv[1:]
if not re.fullmatch(r"\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?", version):
    sys.exit(f"error: not a version: {version}")
files = {}
with open(f"{folder}/SHA256SUMS.txt", encoding="utf-8") as sums:
    for line in sums:
        digest, name = line.split(maxsplit=1)
        name = name.strip().lstrip("*")
        if not re.fullmatch(r"[0-9a-f]{64}", digest):
            sys.exit(f"error: bad checksum for {name}")
        files[name] = digest
if not files:
    sys.exit("error: SHA256SUMS.txt is empty")
channel = "beta" if "-" in version else "stable"
with open(f"{folder}/update.json", "w", encoding="utf-8") as out:
    json.dump({"version": version, "channel": channel, "files": files}, out, indent=2)
    out.write("\n")
print(f"{folder}/update.json: {version}, {channel}, {len(files)} files")
PY
