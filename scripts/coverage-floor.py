#!/usr/bin/env python3
"""Production-only line coverage from an lcov file, with an optional floor.

llvm-cov counts test code too, and tests cover themselves almost completely,
which hides real drops. This drops test files and everything from a file's
first test module (`#[cfg(test)]`, then `mod name {`) to its end, plus the
screenshot helper and the spike prototype.

    scripts/coverage-floor.py lcov.info [--floor 88] [--top 20]
"""
import argparse
import collections
import os
import re
import sys

SKIP = re.compile(
    r"(app/tests\.rs|app/tests/|/tests/|app/screenshots\.rs|nexql-spike/|/mcp/|/vsc-themes/)"
)

ap = argparse.ArgumentParser()
ap.add_argument("lcov")
ap.add_argument("--floor", type=float)
ap.add_argument("--top", type=int, default=0)
ap.add_argument("--root", default=os.getcwd(), help="workspace root (default: cwd)")
args = ap.parse_args()

lines_by_file = collections.defaultdict(dict)
current = None
for line in open(args.lcov):
    if line.startswith("SF:"):
        current = line[3:].strip()
    elif line.startswith("DA:") and current:
        number, count = line[3:].split(",")[:2]
        lines_by_file[current][int(number)] = int(count)

total = covered = 0
per_file = {}
for path, lines in lines_by_file.items():
    if SKIP.search(path) or "/crates/" not in path:
        continue
    rel = path.split("/crates/", 1)[1]
    cut = None
    try:
        with open(os.path.join(args.root, "crates", rel)) as src:
            marked = None
            for number, text in enumerate(src, 1):
                text = text.strip()
                if marked and re.match(r"(pub(\(\w+\))? )?mod \w+ \{", text):
                    cut = marked
                    break
                if text == "#[cfg(test)]":
                    marked = number
                elif not text.startswith(("#[", "//")):
                    marked = None
    except FileNotFoundError:
        pass
    kept = [count for number, count in lines.items() if cut is None or number < cut]
    hit = sum(1 for count in kept if count > 0)
    total += len(kept)
    covered += hit
    per_file[rel] = (len(kept), len(kept) - hit)

percent = 100 * covered / total if total else 0.0
print(f"production lines: {total}, covered: {covered}, coverage: {percent:.2f}%")
for rel, (count, missed) in sorted(per_file.items(), key=lambda x: -x[1][1])[: args.top]:
    print(f"  {missed:5} missed of {count:5}  {rel}")
if args.floor is not None and percent < args.floor:
    print(f"coverage {percent:.2f}% is below the floor {args.floor}%", file=sys.stderr)
    sys.exit(1)
