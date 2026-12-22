#!/usr/bin/env python3
"""Build the NexQL benchmark dashboard datasets and static page (stdlib only)."""

import argparse
import csv
import html
import json
import math
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
from html.parser import HTMLParser

BASE_DIR = os.path.dirname(os.path.abspath(__file__))
OUT_DIR = os.path.join(BASE_DIR, "results", "dashboard")

DEFAULT_PHASE1 = "/home/ric-v/.cache/agent-delegate/bench/results/20261221T141629Z/raw.json"
STRESS_ROOT = "/home/ric-v/.cache/agent-delegate/worktrees/1221-161825-omp-mcp/bench/results"
DEFAULT_STRESS = [
    os.path.join(STRESS_ROOT, "stress-20261221T180800Z", "raw.json"),
    os.path.join(STRESS_ROOT, "stress-20261221T184035Z", "raw.json"),
    os.path.join(STRESS_ROOT, "stress-20261221T160015Z", "raw.json"),
    os.path.join(STRESS_ROOT, "stress-20261221T160453Z", "raw.json"),
    os.path.join(STRESS_ROOT, "stress-20261221T160521Z", "raw.json"),
    os.path.join(STRESS_ROOT, "stress-20261221T161113Z", "raw.json"),
    os.path.join(STRESS_ROOT, "stress-20261221T161028Z", "raw.json"),
]
DEFAULT_FEATURES = "/home/ric-v/.cache/agent-delegate/worktrees/1221-161746-omp-mcp/bench/features.json"

SCENARIO_ORDER = ["connect", "shipped_1m", "scroll", "burst"]

EXPECTED_STARTUP = {
    "nexql": (533, 180.9, 0.23, 76.1),
    "pgadmin4": (5160, 608.8, 1.40, 711.4),
    "dbeaver": (6070, 623.6, 0.97, 222.2),
    "beekeeper": (3473, 877.7, 1.80, 1131.5),
    "dbgate": (1529, 396.4, 0.73, 551.4),
    "antares": (1773, 445.4, 0.97, 360.2),
}
EXPECTED_FEATURES = {
    "nexql": (43.5, 43.5),
    "pgadmin4": (40.0, 45.0),
    "dbeaver": (38.5, 41.5),
    "beekeeper": (23.0, 26.0),
    "dbgate": (24.5, 29.5),
    "antares": (29.0, 31.0),
}

STARTUP_FIELDS = [
    "key", "tool", "version", "ready_ms", "first_window_ms",
    "idle_pss_mb", "idle_cpu_pct", "install_mb", "ok_runs",
]
LADDER_FIELDS = [
    "key", "tool", "n", "ok_runs", "runs", "time_s", "cpu_s",
    "peak_mb", "responsive_s", "mem_10s_after_mb", "error",
]
SCENARIO_FIELDS = [
    "key", "tool", "scenario", "ok_runs", "runs", "time_s", "cpu_s",
    "peak_mb", "rows", "extra",
]
MAX_LOAD_FIELDS = ["key", "tool", "max_rows", "limit_reason"]
FEATURES_FIELDS = ["key", "tool", "score", "score_high", "idle_mb_per_feature"]
GAPS_FIELDS = ["feature", "category", "rivals_with_it", "rivals"]


def fnum(value, decimals):
    if value is None:
        return ""
    try:
        v = float(value)
    except (TypeError, ValueError):
        return ""
    if not math.isfinite(v):
        return ""
    return f"{v:.{decimals}f}"


def int_str(value):
    if value is None:
        return ""
    try:
        v = float(value)
    except (TypeError, ValueError):
        return ""
    if not math.isfinite(v):
        return ""
    return str(int(round(v)))


def read_json(path):
    with open(path, "r", encoding="utf-8") as fh:
        return json.load(fh)


def load_phase1(path):
    doc = read_json(path)
    tools = doc.get("tools", {})
    order = list(tools.keys())
    names = {k: v.get("name", k) for k, v in tools.items()}
    return doc, tools, order, names


def load_stress(paths):
    """Merge stress docs by tool+scenario: a later file replaces the same scenario."""
    merged = {}
    order = []
    for path in paths:
        doc = read_json(path)
        for key, tool in (doc.get("tools") or {}).items():
            if key not in merged:
                merged[key] = {"name": key, "version": "", "scenarios": {}}
                order.append(key)
            entry = merged[key]
            if tool.get("name"):
                entry["name"] = tool["name"]
            if tool.get("version"):
                entry["version"] = tool["version"]
            for scenario, runs in (tool.get("scenarios") or {}).items():
                entry["scenarios"][scenario] = runs if isinstance(runs, list) else []
    return merged, order


def compute_startup_rows(phase1_tools, tool_order):
    rows = []
    for key in tool_order:
        tool = phase1_tools[key]
        warm = [r for r in (tool.get("modes", {}).get("warm") or []) if r.get("ok")]
        med = lambda field: statistics.median([r[field] for r in warm if isinstance(r.get(field), (int, float))]) if warm and any(isinstance(r.get(field), (int, float)) for r in warm) else None
        install_bytes = tool.get("install_bytes")
        install_mb = (install_bytes / (1024.0 * 1024.0)) if isinstance(install_bytes, (int, float)) else None
        rows.append({
            "key": key,
            "tool": tool.get("name", key),
            "version": tool.get("version", ""),
            "ready_ms": fnum(med("t_settled_ms"), 0),
            "first_window_ms": fnum(med("t_window_ms"), 0),
            "idle_pss_mb": fnum(med("idle_pss_mb"), 1),
            "idle_cpu_pct": fnum(med("idle_cpu_pct"), 2),
            "install_mb": fnum(install_mb, 1),
            "ok_runs": str(len(warm)),
        })
    return rows


def step_median(steps, field):
    vals = [s[field] for s in steps if isinstance(s.get(field), (int, float))]
    return statistics.median(vals) if vals else None


def step_range(steps, field):
    vals = [s[field] for s in steps if isinstance(s.get(field), (int, float))]
    if not vals:
        return None, None
    return min(vals), max(vals)


def compute_ladder_rows(stress_tools, tool_order, names):
    rows = []
    internal = {}
    for key in tool_order:
        tool = stress_tools.get(key)
        if not tool:
            continue
        runs = tool.get("scenarios", {}).get("ladder") or []
        if not runs:
            continue
        by_n = {}
        for run in runs:
            for step in run.get("steps") or []:
                n = step.get("n")
                if n is None:
                    continue
                by_n.setdefault(n, []).append(step)
        internal[key] = {}
        for n in sorted(by_n):
            steps = by_n[n]
            ok_steps = [s for s in steps if s.get("ok")]
            error = ""
            for s in steps:
                if not s.get("ok") and s.get("error"):
                    error = str(s["error"])
                    break
            row = {
                "key": key,
                "tool": names.get(key, tool.get("name", key)),
                "n": str(int(n)),
                "ok_runs": str(len(ok_steps)),
                "runs": str(len(runs)),
                "time_s": fnum(step_median(ok_steps, "total_time_s"), 3),
                "cpu_s": fnum(step_median(ok_steps, "cpu_seconds"), 3),
                "peak_mb": fnum(step_median(ok_steps, "peak_pss_mb"), 1),
                "responsive_s": fnum(step_median(ok_steps, "responsive_s"), 2),
                "mem_10s_after_mb": fnum(step_median(ok_steps, "pss_10s_after_mb"), 1),
                "error": error.replace("\r", " ").replace("\n", " ").strip(),
            }
            rows.append(row)
            internal[key][int(n)] = {
                "median": {
                    f: step_median(ok_steps, src)
                    for f, src in (
                        ("time_s", "total_time_s"),
                        ("cpu_s", "cpu_seconds"),
                        ("peak_mb", "peak_pss_mb"),
                        ("responsive_s", "responsive_s"),
                        ("mem_10s_after_mb", "pss_10s_after_mb"),
                    )
                },
                "min": {
                    f: step_range(ok_steps, src)[0]
                    for f, src in (
                        ("time_s", "total_time_s"),
                        ("cpu_s", "cpu_seconds"),
                        ("peak_mb", "peak_pss_mb"),
                    )
                },
                "max": {
                    f: step_range(ok_steps, src)[1]
                    for f, src in (
                        ("time_s", "total_time_s"),
                        ("cpu_s", "cpu_seconds"),
                        ("peak_mb", "peak_pss_mb"),
                    )
                },
            }
    return rows, internal


def compute_max_load(ladder_runs):
    """Largest n passing in a majority of runs; reason is first failing step's error."""
    if not ladder_runs:
        return 0, "passed every step"
    total_runs = len(ladder_runs)
    by_n = {}
    for run in ladder_runs:
        for step in run.get("steps") or []:
            n = step.get("n")
            if n is None:
                continue
            by_n.setdefault(int(n), []).append(step)
    passed = []
    first_fail_n = None
    for n in sorted(by_n):
        steps = by_n[n]
        ok_count = sum(1 for s in steps if s.get("ok"))
        if ok_count * 2 > total_runs:
            passed.append(n)
        elif first_fail_n is None:
            first_fail_n = n
    max_rows = max(passed) if passed else 0
    if first_fail_n is None:
        return max_rows, "passed every step"
    steps = by_n[first_fail_n]
    reason = ""
    for s in steps:
        if not s.get("ok") and s.get("error"):
            reason = str(s["error"])
            break
    if not reason:
        for run in ladder_runs:
            failure = run.get("ladder_failure") or {}
            if int(failure.get("n", -1)) == first_fail_n and failure.get("error"):
                reason = str(failure["error"])
                break
    reason = reason.replace("\r", " ").replace("\n", " ").strip()
    errors = [str(x.get("error") or "") for x in steps if not x.get("ok")]
    return max_rows, plain_reason(first_fail_n, errors) or reason or "failed"


def plain_reason(n, errors):
    """Say in plain words why a ladder step failed, counting each cause."""
    def label(e):
        if "limit" in e or "websocket closed" in e:
            return "hit the 6 GB memory limit"
        if "unresponsive" in e:
            return "stopped responding for over 2 minutes"
        if "timeout (>120" in e:
            return "took longer than 2 minutes"
        if "prepare failed: timed out" in e:
            return "stopped responding for over 2 minutes before the query could be typed"
        return e
    if not errors:
        return ""
    counts = {}
    for e in errors:
        counts[label(e)] = counts.get(label(e), 0) + 1
    parts = [f"{k} ({v} of {len(errors)} runs)" if len(counts) > 1 or len(errors) > 1 else k
             for k, v in counts.items()]
    return f"At {n:,} rows: " + "; ".join(parts)


def compute_max_load_rows(stress_tools, tool_order, names):
    rows = []
    for key in tool_order:
        tool = stress_tools.get(key)
        if not tool:
            continue
        runs = tool.get("scenarios", {}).get("ladder") or []
        if not runs:
            continue
        max_rows, reason = compute_max_load(runs)
        rows.append({
            "key": key,
            "tool": names.get(key, tool.get("name", key)),
            "max_rows": str(max_rows),
            "limit_reason": reason,
        })
    return rows


def compute_scenarios_rows(stress_tools, tool_order, names):
    rows = []
    for scenario in SCENARIO_ORDER:
        for key in tool_order:
            tool = stress_tools.get(key)
            if not tool:
                continue
            runs = tool.get("scenarios", {}).get(scenario) or []
            ok_runs = [r for r in runs if r.get("ok")]

            def med(key_name):
                vals = [r[key_name] for r in ok_runs if isinstance(r.get(key_name), (int, float))]
                return statistics.median(vals) if vals else None

            times = []
            for r in ok_runs:
                if scenario == "connect":
                    if isinstance(r.get("t_settled_ms"), (int, float)):
                        times.append(r["t_settled_ms"] / 1000.0)
                    elif isinstance(r.get("duration_s"), (int, float)):
                        times.append(r["duration_s"])
                else:
                    if isinstance(r.get("total_time_s"), (int, float)):
                        times.append(r["total_time_s"])
                    elif isinstance(r.get("duration_s"), (int, float)):
                        times.append(r["duration_s"])
            time_s = statistics.median(times) if times else None

            rows_vals = []
            for r in ok_runs:
                if isinstance(r.get("rows_sent"), (int, float)):
                    rows_vals.append(r["rows_sent"])
                elif isinstance(r.get("rows_in_result"), (int, float)):
                    rows_vals.append(r["rows_in_result"])
            rows_val = statistics.median(rows_vals) if rows_vals else None

            extra = ""
            if ok_runs:
                if scenario == "shipped_1m":
                    if rows_val is not None:
                        extra = f"{int(round(rows_val))} rows sent"
                elif scenario == "scroll":
                    moved = [bool(r.get("grid_moved")) for r in ok_runs]
                    extra = "moved" if moved and all(moved) else "not moved"
                elif scenario == "burst":
                    qvals = [r["queries_reached_server"] for r in ok_runs if isinstance(r.get("queries_reached_server"), (int, float))]
                    pvals = [r["burst_presses"] for r in ok_runs if isinstance(r.get("burst_presses"), (int, float))]
                    q = int(round(statistics.median(qvals))) if qvals else 0
                    p = int(round(statistics.median(pvals))) if pvals else 0
                    extra = f"{q} queries, {p} presses"

            rows.append({
                "key": key,
                "tool": names.get(key, tool.get("name", key)),
                "scenario": scenario,
                "ok_runs": str(len(ok_runs)),
                "runs": str(len(runs)),
                "time_s": fnum(time_s, 3),
                "cpu_s": fnum(med("cpu_seconds"), 3),
                "peak_mb": fnum(med("peak_pss_mb"), 1),
                "rows": int_str(rows_val),
                "extra": extra,
            })
    return rows


def feature_value(feature, key):
    entry = (feature.get("tools") or {}).get(key) or {}
    return entry.get("value", "no")


def feature_score(value):
    if value == "yes":
        return 1.0
    if value == "partial":
        return 0.5
    return 0.0


def feature_score_high(value):
    if value in ("yes", "unknown"):
        return 1.0
    if value == "partial":
        return 0.5
    return 0.0


def compute_feature_rows(features_doc, startup_rows, names, tool_order):
    tool_keys = features_doc.get("tools") or tool_order
    ordered = [k for k in tool_order if k in tool_keys] + [k for k in tool_keys if k not in tool_order]
    idle = {r["key"]: r["idle_pss_mb"] for r in startup_rows}
    rows = []
    for key in ordered:
        score = 0.0
        high = 0.0
        for feature in features_doc.get("features", []):
            value = feature_value(feature, key)
            score += feature_score(value)
            high += feature_score_high(value)
        idle_val = float(idle[key]) if idle.get(key) not in (None, "") else None
        per_feature = (idle_val / score) if (idle_val is not None and score > 0) else None
        rows.append({
            "key": key,
            "tool": names.get(key, key),
            "score": fnum(score, 1),
            "score_high": fnum(high, 1),
            "idle_mb_per_feature": fnum(per_feature, 1),
        })
    return rows


def compute_gaps_rows(features_doc, names, tool_order):
    tools = features_doc.get("tools") or []
    gaps = []
    for feature in features_doc.get("features", []):
        if feature_score(feature_value(feature, "nexql")) != 0.0:
            continue
        rival_names = []
        for key in tools:
            if key == "nexql":
                continue
            if feature_score(feature_value(feature, key)) > 0:
                rival_names.append(names.get(key, key))
        if not rival_names:
            continue
        rival_names.sort()
        gaps.append({
            "feature": feature.get("name", feature.get("id", "")),
            "category": feature.get("category", ""),
            "rivals_with_it": str(len(rival_names)),
            "rivals": ", ".join(rival_names),
            "_count": len(rival_names),
        })
    gaps.sort(key=lambda r: (-r["_count"], r["feature"]))
    return [{k: v for k, v in r.items() if k != "_count"} for r in gaps]


def write_csv(path, fields, rows):
    with open(path, "w", encoding="utf-8", newline="") as fh:
        writer = csv.DictWriter(fh, fieldnames=fields, lineterminator="\n")
        writer.writeheader()
        for row in rows:
            writer.writerow({field: row.get(field, "") for field in fields})


def build_datasets(phase1_path, stress_paths, features_path):
    phase1_doc, phase1_tools, phase1_order, names = load_phase1(phase1_path)
    stress_tools, stress_order = load_stress(stress_paths)
    for key in stress_order:
        if key not in names:
            names[key] = stress_tools[key].get("name", key)
    tool_order = list(phase1_order)
    for key in stress_order:
        if key not in tool_order:
            tool_order.append(key)
    features_doc = read_json(features_path)
    for key in features_doc.get("tools") or []:
        if key not in names:
            names[key] = key
        if key not in tool_order:
            tool_order.append(key)

    startup_rows = compute_startup_rows(phase1_tools, phase1_order)
    ladder_rows, ladder_internal = compute_ladder_rows(stress_tools, tool_order, names)
    scenarios_rows = compute_scenarios_rows(stress_tools, tool_order, names)
    max_load_rows = compute_max_load_rows(stress_tools, tool_order, names)
    feature_rows = compute_feature_rows(features_doc, startup_rows, names, phase1_order)
    gaps_rows = compute_gaps_rows(features_doc, names, phase1_order)

    return {
        "startup": startup_rows,
        "ladder": ladder_rows,
        "scenarios": scenarios_rows,
        "max_load": max_load_rows,
        "features": feature_rows,
        "gaps": gaps_rows,
    }, ladder_internal, stress_tools


# ---------------------------------------------------------------------------
# Static page: CSS, body markup, and scripts
# ---------------------------------------------------------------------------

PAGE_META = '<meta name="dash-one-writer">\n<meta name="dash-form" content="freeform">\n'

PAGE_CSS = r"""
.bq-page {
  display: flex;
  flex-direction: column;
  gap: var(--cds-gap-lg);
  padding: var(--cds-pad-lg);
  color: var(--color-fg);
  background: var(--color-bg);
  font-family: var(--font-anthropic-sans);
  font-size: var(--cds-font-size-body);
}
.bq-header { display: flex; flex-direction: column; gap: var(--cds-gap-sm); max-width: 82ch; }
.bq-title {
  margin: 0;
  font-family: var(--font-anthropic-serif);
  font-weight: 400;
  font-size: var(--cds-font-size-title);
}
.bq-finding { margin: 0; line-height: 1.45; }
.bq-summary {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: var(--cds-gap-md);
}
.bq-multiples {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: var(--cds-gap-md);
}
.bq-grid-2 {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: var(--cds-gap-md);
}
@media (min-width: 700px) {
  .bq-multiples { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .bq-grid-2 { grid-template-columns: repeat(2, minmax(0, 1fr)); }
}
@media (min-width: 620px) {
  .bq-summary { grid-template-columns: repeat(2, minmax(0, 1fr)); }
}
@media (min-width: 1040px) {
  .bq-summary { grid-template-columns: repeat(4, minmax(0, 1fr)); }
}
.bq-card {
  background: var(--color-panel);
  border: 1px solid var(--color-border-line);
  border-radius: var(--cds-radius);
  padding: var(--cds-pad-lg);
  display: flex;
  flex-direction: column;
  gap: var(--cds-gap-md);
  min-width: 0;
}
.bq-stat { gap: var(--cds-gap-xs); }
.bq-stat-label {
  margin: 0;
  font-size: var(--cds-font-size-caption);
  font-weight: 600;
  color: var(--color-fg-muted);
}
.bq-stat-value { display: flex; align-items: baseline; gap: var(--cds-gap-xs); }
.bq-big-value {
  font-family: var(--font-anthropic-serif);
  font-weight: 400;
  font-size: var(--cds-font-size-title);
  line-height: 1;
}
.bq-unit { font-size: var(--cds-font-size-caption); color: var(--color-fg-muted); }
.bq-stat-sub, .bq-stat-cmp {
  margin: 0;
  font-size: var(--cds-font-size-caption);
  color: var(--color-fg-muted);
}
.bq-h2 {
  margin: 0;
  font-family: var(--font-anthropic-sans);
  font-size: var(--cds-font-size-heading);
  font-weight: 600;
}
.bq-h3 {
  margin: 0;
  font-family: var(--font-anthropic-sans);
  font-size: var(--cds-font-size-body);
  font-weight: 600;
  color: var(--color-fg-muted);
}
.bq-panel { display: flex; flex-direction: column; gap: var(--cds-gap-xs); min-width: 0; }
.bq-chart { position: relative; min-width: 0; }
.bq-caption { margin: 0; font-size: var(--cds-font-size-caption); color: var(--color-fg-muted); }
.bq-good { color: var(--color-ok); }
.bq-bad { color: var(--color-bad); }
.bq-table-wrap { overflow-x: auto; }
.bq-table { width: 100%; border-collapse: collapse; font-size: var(--cds-font-size-caption); }
.bq-th, .bq-td {
  padding: var(--cds-pad-xs) var(--cds-pad-sm);
  border-bottom: 1px solid var(--color-border-line);
  text-align: left;
  vertical-align: top;
}
.bq-th { color: var(--color-fg-muted); font-weight: 600; white-space: nowrap; }
.bq-td { color: var(--color-fg); }
.bq-list {
  margin: 0;
  padding-left: var(--cds-pad-lg);
  display: flex;
  flex-direction: column;
  gap: var(--cds-gap-sm);
}
.bq-details-title {
  cursor: pointer;
  font-family: var(--font-anthropic-sans);
  font-size: var(--cds-font-size-heading);
  font-weight: 600;
}
.bq-details-body { display: flex; flex-direction: column; gap: var(--cds-gap-sm); }
.bq-svg { display: block; width: 100%; height: auto; overflow: visible; }
.bq-tick {
  fill: var(--cds-text-secondary);
  font-family: var(--font-anthropic-sans);
  font-size: var(--cds-font-size-caption);
}
.bq-value {
  fill: var(--color-fg);
  font-family: var(--font-anthropic-sans);
  font-size: var(--cds-font-size-caption);
}
.bq-line-label {
  font-family: var(--font-anthropic-sans);
  font-size: var(--cds-font-size-caption);
}
.bq-line { fill: none; stroke-width: 1.5; }
.bq-line-nexql { stroke-width: 2.4; }
.bq-dot { stroke: none; }
.bq-hit { fill: none; pointer-events: all; }
.bq-grid { stroke: var(--cds-chart-grid); stroke-width: 1; }
.bq-axis { stroke: var(--cds-chart-axis); stroke-width: 1; }
.bq-cross { fill: none; stroke-width: 2; pointer-events: stroke; }
.bq-bar-high { fill-opacity: 0.35; }
.bq-tooltip {
  position: absolute;
  pointer-events: none;
  background: var(--cds-surface-popover);
  border: 1px solid var(--cds-border);
  box-shadow: var(--cds-shadow-popover);
  color: var(--color-fg);
  font-family: var(--font-anthropic-sans);
  font-size: var(--cds-font-size-caption);
  padding: var(--cds-pad-xs) var(--cds-pad-sm);
  border-radius: var(--cds-radius);
  z-index: 2;
  white-space: nowrap;
}
"""

PAGE_BODY = r"""
<div class="bq-page">
  <header class="bq-header" id="bq-header">
    <h1 class="bq-title" id="h-title">NexQL Desktop vs five PostgreSQL clients</h1>
    <p class="bq-finding">NexQL starts in <b class="dash-skeleton" data-draw="finding-ready" data-source="startup" data-field="ready_ms" data-where="key=nexql">—</b> ms (<b class="dash-skeleton" data-draw="finding-ready-ratio" data-source="ready-ratio">—</b>× faster than the next fastest), idles at <b class="dash-skeleton" data-draw="finding-idle" data-source="startup" data-field="idle_pss_mb" data-where="key=nexql">—</b> MB (<b class="dash-skeleton" data-draw="finding-idle-ratio" data-source="idle-ratio">—</b>× less than the next lightest), and handles <b class="dash-skeleton" data-draw="finding-max" data-source="max_load" data-field="max_rows" data-where="key=nexql">—</b> rows at its limit.</p>
  </header>

  <section class="bq-summary" aria-label="Headline figures">
    <article class="bq-card bq-stat" id="card-ready" data-embeddable>
      <h3 class="bq-stat-label" id="h-card-ready">Ready time</h3>
      <div class="bq-stat-value"><b class="bq-big-value dash-skeleton" data-draw="card-ready-value" data-source="startup" data-field="ready_ms" data-where="key=nexql">—</b><span class="bq-unit">ms</span></div>
      <p class="bq-stat-sub">Best rival <span class="dash-skeleton" data-draw="card-ready-rival">—</span> ms</p>
      <p class="bq-stat-cmp"><b class="dash-skeleton" data-draw="card-ready-cmp" data-source="ready-ratio">—</b>× faster than the next fastest</p>
    </article>
    <article class="bq-card bq-stat" id="card-idle" data-embeddable>
      <h3 class="bq-stat-label" id="h-card-idle">Idle memory</h3>
      <div class="bq-stat-value"><b class="bq-big-value dash-skeleton" data-draw="card-idle-value" data-source="startup" data-field="idle_pss_mb" data-where="key=nexql">—</b><span class="bq-unit">MB</span></div>
      <p class="bq-stat-sub">Best rival <span class="dash-skeleton" data-draw="card-idle-rival">—</span> MB</p>
      <p class="bq-stat-cmp"><b class="dash-skeleton" data-draw="card-idle-cmp" data-source="idle-ratio">—</b>× less than the next lightest</p>
    </article>
    <article class="bq-card bq-stat" id="card-peak" data-embeddable>
      <h3 class="bq-stat-label" id="h-card-peak">Peak memory at 100k rows</h3>
      <div class="bq-stat-value"><b class="bq-big-value dash-skeleton" data-draw="card-peak-value" data-source="ladder" data-field="peak_mb" data-where="key=nexql&amp;n=100000">—</b><span class="bq-unit">MB</span></div>
      <p class="bq-stat-sub">Best rival <span class="dash-skeleton" data-draw="card-peak-rival">—</span> MB</p>
      <p class="bq-stat-cmp"><b class="dash-skeleton" data-draw="card-peak-cmp" data-source="peak-ratio">—</b>× lower peak at 100k rows</p>
    </article>
    <article class="bq-card bq-stat" id="card-features" data-embeddable>
      <h3 class="bq-stat-label" id="h-card-features">Features score</h3>
      <div class="bq-stat-value"><b class="bq-big-value dash-skeleton" data-draw="card-features-value" data-source="features" data-field="score" data-where="key=nexql">—</b><span class="bq-unit">points</span></div>
      <p class="bq-stat-sub">Best rival <span class="dash-skeleton" data-draw="card-features-rival">—</span></p>
      <p class="bq-stat-cmp"><b class="dash-skeleton" data-draw="card-features-cmp" data-source="features-gap">—</b> points short of the top high bound</p>
    </article>
  </section>

  <section class="bq-card" id="card-startup" data-embeddable>
    <h2 class="bq-h2" id="h-startup">Startup and idle</h2>
    <div class="bq-multiples">
      <div class="bq-panel">
        <h3 class="bq-h3" id="h-chart-startup-ready">Ready time (ms)</h3>
        <div class="bq-chart dash-skeleton" id="chart-startup-ready" data-draw="chart-startup-ready" data-source="startup" data-label="Ready time bar chart in milliseconds" data-unit="ms">—</div>
      </div>
      <div class="bq-panel">
        <h3 class="bq-h3" id="h-chart-startup-idle">Idle memory (MB)</h3>
        <div class="bq-chart dash-skeleton" id="chart-startup-idle" data-draw="chart-startup-idle" data-source="startup" data-label="Idle memory bar chart in megabytes" data-unit="MB">—</div>
      </div>
      <div class="bq-panel">
        <h3 class="bq-h3" id="h-chart-startup-cpu">Idle CPU (%)</h3>
        <div class="bq-chart dash-skeleton" id="chart-startup-cpu" data-draw="chart-startup-cpu" data-source="startup" data-label="Idle CPU bar chart in percent" data-unit="%">—</div>
      </div>
      <div class="bq-panel">
        <h3 class="bq-h3" id="h-chart-startup-install">Install size (MB)</h3>
        <div class="bq-chart dash-skeleton" id="chart-startup-install" data-draw="chart-startup-install" data-source="startup" data-label="Install size bar chart in megabytes" data-unit="MB">—</div>
      </div>
    </div>
    <p class="bq-caption">Medians of 5 warm runs; no database connected at startup.</p>
  </section>

  <section class="bq-card" id="card-load" data-embeddable>
    <h2 class="bq-h2" id="h-load">Under load</h2>
    <div class="bq-grid-2">
      <div class="bq-panel">
        <h3 class="bq-h3" id="h-chart-ladder-peak">Peak memory (MB)</h3>
        <div class="bq-chart dash-skeleton" id="chart-ladder-peak" data-draw="chart-ladder-peak" data-source="ladder" data-label="Peak memory by rows loaded, log scale" data-unit="MB">—</div>
      </div>
      <div class="bq-panel">
        <h3 class="bq-h3" id="h-chart-ladder-time">Time to show the rows (s)</h3>
        <div class="bq-chart dash-skeleton" id="chart-ladder-time" data-draw="chart-ladder-time" data-source="ladder" data-label="Time to show rows by rows loaded, log scale" data-unit="s">—</div>
      </div>
    </div>
    <h3 class="bq-h3" id="h-max-load">Maximum rows</h3>
    <div class="bq-table-wrap">
      <table class="bq-table" id="max-load-table" data-source="max_load" data-row-key="key">
        <thead>
          <tr>
            <th class="bq-th" data-field="tool">Tool</th>
            <th class="bq-th" data-field="max_rows">Max rows</th>
            <th class="bq-th" data-field="limit_reason">Why it stopped</th>
          </tr>
        </thead>
        <tbody class="dash-skeleton" data-draw="max-load-rows"></tbody>
      </table>
    </div>
  </section>

  <section class="bq-card" id="card-scenarios" data-embeddable>
    <h2 class="bq-h2" id="h-scenarios">Other stress tests</h2>
    <p class="bq-caption">Tests: connect; all 1M rows with default settings; scroll 100k rows for 10 s; 30 queries back to back.</p>
    <div class="bq-table-wrap">
      <table class="bq-table" id="scenarios-table" data-source="scenarios" data-row-key="key,scenario">
        <thead>
          <tr>
            <th class="bq-th" data-field="tool">Tool</th>
            <th class="bq-th" data-field="scenario">Test</th>
            <th class="bq-th" data-field="ok_runs">OK runs</th>
            <th class="bq-th" data-field="runs">Runs</th>
            <th class="bq-th" data-field="time_s">Time (s)</th>
            <th class="bq-th" data-field="cpu_s">CPU (s)</th>
            <th class="bq-th" data-field="peak_mb">Peak (MB)</th>
            <th class="bq-th" data-field="rows">Rows</th>
            <th class="bq-th" data-field="extra">Note</th>
          </tr>
        </thead>
        <tbody class="dash-skeleton" data-draw="scenarios-rows"></tbody>
      </table>
    </div>
  </section>

  <section class="bq-card" id="card-features-charts" data-embeddable>
    <h2 class="bq-h2" id="h-features">Features vs footprint</h2>
    <div class="bq-grid-2">
      <div class="bq-panel">
        <h3 class="bq-h3" id="h-chart-features-score">Feature score</h3>
        <div class="bq-chart dash-skeleton" id="chart-features-score" data-draw="chart-features-score" data-source="features" data-label="Feature score by tool with upper bound extension" data-unit="">—</div>
        <p class="bq-caption">Solid bar = scored; lighter extension = upper bound counting unknown as present.</p>
      </div>
      <div class="bq-panel">
        <h3 class="bq-h3" id="h-chart-features-footprint">Idle memory per feature (MB)</h3>
        <div class="bq-chart dash-skeleton" id="chart-features-footprint" data-draw="chart-features-footprint" data-source="features" data-label="Idle memory per feature point by tool" data-unit="MB">—</div>
      </div>
    </div>
  </section>

  <section class="bq-card" id="card-gaps" data-embeddable>
    <h2 class="bq-h2" id="h-gaps">Features rivals have and NexQL lacks</h2>
    <div class="bq-table-wrap">
      <table class="bq-table" id="gaps-table" data-source="gaps" data-row-key="feature">
        <thead>
          <tr>
            <th class="bq-th" data-field="feature">Feature</th>
            <th class="bq-th" data-field="category">Category</th>
            <th class="bq-th" data-field="rivals_with_it">Rivals with it</th>
            <th class="bq-th" data-field="rivals">Rivals</th>
          </tr>
        </thead>
        <tbody class="dash-skeleton" data-draw="gaps-rows"></tbody>
      </table>
    </div>
  </section>

  <section class="bq-card" id="card-losses" data-embeddable>
    <h2 class="bq-h2" id="h-losses">Where NexQL loses or the comparison is unfair</h2>
    <ul class="bq-list">
      <li>DbGate draws its first window about as fast as NexQL (277 ms vs 281 ms); NexQL leads only on a usable screen.</li>
      <li>Feature count is a near tie with pgAdmin (40–45 vs 43.5): "most features" is not a safe claim.</li>
      <li>DBeaver freezes for ~35 s at 100,000 rows because it measures every cell to size columns, but it ships with a 200-row limit, which is what most users see.</li>
      <li>pgAdmin was run with its 1,000-rows-per-page default raised to show everything at once.</li>
      <li>Antares draws a blank grid while Page Down is held, so its scroll CPU looks lower than the work it would do.</li>
      <li>The burst test's time includes the harness's own clicking, so compare CPU and memory, not time.</li>
      <li>NexQL was tested as 0.2.3 plus an unreleased "connect at startup" setting (off).</li>
    </ul>
  </section>

  <details class="bq-card" id="card-method" data-embeddable>
    <summary class="bq-details-title" id="h-method">How this was measured</summary>
    <div class="bq-details-body">
      <p class="bq-caption">Machine: Intel i5-9300H, 8 threads, 15.4 GB RAM, CachyOS. Each app ran headless in its own gamescope display. Memory is summed PSS; CPU comes from the cgroup, with a 6 GB hard limit per app. Postgres 17 ran locally. Rows were checked on the server with pg_stat_statements, and a run counts only if its screenshot shows the rows.</p>
    </div>
  </details>
</div>
"""

PAGE_JS = r"""
{
  function matchWhere(row, where) {
    if (!where) return true;
    return where.split('&').every(function (part) {
      const idx = part.indexOf('=');
      if (idx < 0) return true;
      const k = part.slice(0, idx);
      const v = part.slice(idx + 1);
      return String(row[k]) === v;
    });
  }

  function fmtNum(raw, decimals) {
    if (raw === undefined || raw === null || raw === '') return '—';
    const n = +raw;
    if (!isFinite(n)) return '—';
    return n.toFixed(decimals);
  }

  function fmtN(n) {
    if (n >= 1000000) return (n / 1000000) + 'M';
    if (n >= 1000) return (n / 1000) + 'k';
    return String(n);
  }

  function bestFeatureRival(rows) {
    const rivals = rows.filter(function (r) { return r.key !== 'nexql'; });
    if (!rivals.length) return null;
    return rivals.reduce(function (a, b) {
      const as = +a.score, bs = +b.score;
      if (bs > as) return b;
      if (bs === as && +b.score_high > +a.score_high) return b;
      return a;
    });
  }

  const readyRatio = dash.calc('ready-ratio', {
    inputs: ['startup'],
    fn: (startup) => {
      const own = startup.find(function (r) { return r.key === 'nexql'; });
      if (!own || own.ready_ms === '') return null;
      const vals = startup.filter(function (r) { return r.key !== 'nexql' && r.ready_ms !== ''; })
        .map(function (r) { return +r.ready_ms; })
        .filter(Number.isFinite);
      if (!vals.length || !isFinite(+own.ready_ms) || +own.ready_ms <= 0) return null;
      return Math.min.apply(null, vals) / +own.ready_ms;
    },
    title: 'Ready time ratio vs the next fastest rival',
    description: 'Next-fastest rival ready_ms divided by NexQL ready_ms.'
  });

  const idleRatio = dash.calc('idle-ratio', {
    inputs: ['startup'],
    fn: (startup) => {
      const own = startup.find(function (r) { return r.key === 'nexql'; });
      if (!own || own.idle_pss_mb === '') return null;
      const vals = startup.filter(function (r) { return r.key !== 'nexql' && r.idle_pss_mb !== ''; })
        .map(function (r) { return +r.idle_pss_mb; })
        .filter(Number.isFinite);
      if (!vals.length || !isFinite(+own.idle_pss_mb) || +own.idle_pss_mb <= 0) return null;
      return Math.min.apply(null, vals) / +own.idle_pss_mb;
    },
    title: 'Idle memory ratio vs the next lightest rival',
    description: 'Next-lightest rival idle_pss_mb divided by NexQL idle_pss_mb.'
  });

  const peakRatio = dash.calc('peak-ratio', {
    inputs: ['ladder'],
    fn: (ladder) => {
      const at = ladder.filter(function (r) { return +r.n === 100000 && r.peak_mb !== ''; });
      const own = at.find(function (r) { return r.key === 'nexql'; });
      if (!own) return null;
      const vals = at.filter(function (r) { return r.key !== 'nexql'; })
        .map(function (r) { return +r.peak_mb; })
        .filter(Number.isFinite);
      if (!vals.length || !isFinite(+own.peak_mb) || +own.peak_mb <= 0) return null;
      return Math.min.apply(null, vals) / +own.peak_mb;
    },
    title: 'Peak memory ratio at 100k rows',
    description: 'Lowest rival peak_mb at n=100000 divided by NexQL peak_mb.'
  });

  const featuresGap = dash.calc('features-gap', {
    inputs: ['features'],
    fn: (features) => {
      const own = features.find(function (r) { return r.key === 'nexql'; });
      const best = bestFeatureRival(features);
      if (!own || !best || own.score === '' || best.score_high === '') return null;
      return Math.max(0, +best.score_high - +own.score);
    },
    title: 'Feature score shortfall vs the best rival high bound',
    description: 'Best rival score_high minus NexQL score, floored at zero.'
  });

  function withData(el, ids, fn) {
    const states = ids.map(function (id) { return dash.data(id); });
    if (states.some(function (s) { return s.status === 'loading'; })) {
      el.classList.add('dash-skeleton');
      if (el.tagName === 'TBODY') el.replaceChildren(); else el.textContent = '—';
      return;
    }
    if (states.some(function (s) { return s.status === 'error'; })) {
      el.classList.remove('dash-skeleton');
      if (el.tagName === 'TBODY') {
        el.replaceChildren();
        const tr = document.createElement('tr');
        const td = document.createElement('td');
        td.className = 'bq-td';
        const table = el.closest('table');
        const cols = table ? table.querySelectorAll('thead th').length : 1;
        td.colSpan = cols || 1;
        td.textContent = 'Could not load ' + ids[0] + ' data';
        tr.appendChild(td);
        el.appendChild(tr);
      } else {
        el.textContent = 'Could not load ' + ids[0] + ' data';
      }
      return;
    }
    el.classList.remove('dash-skeleton');
    fn.apply(null, states.map(function (s) { return s.data || []; }));
  }

  function drawPlain(el, decimals) {
    const source = el.dataset.source;
    const field = el.dataset.field;
    const where = el.dataset.where || '';
    withData(el, [source], function (rows) {
      const row = rows.find(function (r) { return matchWhere(r, where); });
      el.textContent = row ? fmtNum(row[field], decimals) : '—';
    });
  }

  function drawCalc(el, ids, compute, decimals, good) {
    const states = ids.map(function (id) { return dash.data(id); });
    if (states.some(function (s) { return s.status === 'loading'; })) {
      el.classList.add('dash-skeleton');
      el.textContent = '—';
      return;
    }
    if (states.some(function (s) { return s.status === 'error'; })) {
      el.classList.remove('dash-skeleton');
      el.textContent = 'Could not load ' + ids[0] + ' data';
      return;
    }
    el.classList.remove('dash-skeleton');
    const value = compute();
    if (value === null || value === undefined || !isFinite(value)) {
      el.textContent = '—';
      return;
    }
    el.textContent = value.toFixed(decimals);
    el.classList.remove('bq-good', 'bq-bad');
    if (good) {
      const ok = good(value);
      el.classList.toggle('bq-good', ok);
      el.classList.toggle('bq-bad', !ok);
    }
  }

  function drawStartupRival(el, field, decimals) {
    withData(el, ['startup'], function (startup) {
      const rivals = startup.filter(function (r) {
        return r.key !== 'nexql' && r[field] !== '' && isFinite(+r[field]);
      });
      if (!rivals.length) { el.textContent = '—'; return; }
      const best = rivals.reduce(function (a, b) {
        return +b[field] < +a[field] ? b : a;
      });
      el.replaceChildren();
      el.appendChild(document.createTextNode(best.tool + ' '));
      const val = document.createElement('b');
      val.dataset.source = 'startup';
      val.dataset.field = field;
      val.dataset.where = 'key=' + best.key;
      val.textContent = fmtNum(best[field], decimals);
      el.appendChild(val);
    });
  }

  function drawPeakRival(el) {
    withData(el, ['ladder'], function (ladder) {
      const at = ladder.filter(function (r) { return +r.n === 100000 && r.peak_mb !== ''; });
      const rivals = at.filter(function (r) {
        return r.key !== 'nexql' && isFinite(+r.peak_mb);
      });
      if (!rivals.length) { el.textContent = '—'; return; }
      const best = rivals.reduce(function (a, b) {
        return +b.peak_mb < +a.peak_mb ? b : a;
      });
      el.replaceChildren();
      el.appendChild(document.createTextNode(best.tool + ' '));
      const val = document.createElement('b');
      val.dataset.source = 'ladder';
      val.dataset.field = 'peak_mb';
      val.dataset.where = 'key=' + best.key + '&n=100000';
      val.textContent = fmtNum(best.peak_mb, 1);
      el.appendChild(val);
    });
  }

  function drawFeaturesRival(el) {
    withData(el, ['features'], function (features) {
      const best = bestFeatureRival(features);
      if (!best) { el.textContent = '—'; return; }
      el.replaceChildren();
      el.appendChild(document.createTextNode(best.tool + ' '));
      const lo = document.createElement('b');
      lo.dataset.source = 'features';
      lo.dataset.field = 'score';
      lo.dataset.where = 'key=' + best.key;
      lo.textContent = fmtNum(best.score, 1);
      el.appendChild(lo);
      if (best.score_high !== '' && +best.score_high !== +best.score) {
        el.appendChild(document.createTextNode('–'));
        const hi = document.createElement('b');
        hi.dataset.source = 'features';
        hi.dataset.field = 'score_high';
        hi.dataset.where = 'key=' + best.key;
        hi.textContent = fmtNum(best.score_high, 1);
        el.appendChild(hi);
      }
    });
  }

  function makeTooltip(el) {
    return d3.select(el).append('div').attr('class', 'bq-tooltip').style('display', 'none');
  }

  function moveTooltip(el, tip, ev, text) {
    const rect = el.getBoundingClientRect();
    tip.style('display', 'block')
      .style('left', (ev.clientX - rect.left + 12) + 'px')
      .style('top', (ev.clientY - rect.top + 12) + 'px')
      .text(text);
  }

  function hideTooltip(tip) {
    tip.style('display', 'none');
  }

  function measureText(svg, cls, text) {
    const node = svg.append('text').attr('class', cls).text(text);
    let width = 0;
    let height = 0;
    try {
      width = node.node().getComputedTextLength();
      const box = node.node().getBBox();
      height = box.height;
    } catch (err) {
      width = 0;
      height = 0;
    }
    node.remove();
    return { width: width, height: height };
  }

  function drawBars(el, source, metric, decimals) {
    withData(el, [source], function (rows) {
      const unit = el.dataset.unit || '';
      const ariaLabel = el.dataset.label || '';
      const data = rows.filter(function (r) {
        return r[metric] !== '' && r[metric] !== undefined && isFinite(+r[metric]);
      }).map(function (r) {
        return { key: r.key, tool: r.tool, value: +r[metric] };
      }).sort(function (a, b) {
        if (a.value !== b.value) return a.value - b.value;
        if (a.key === 'nexql') return -1;
        if (b.key === 'nexql') return 1;
        return a.tool.localeCompare(b.tool);
      });
      if (!data.length) { el.textContent = '—'; return; }

      el.replaceChildren();
      const width = Math.max(320, Math.floor(el.clientWidth || 320));
      const band = 24;
      const barH = 14;
      const svg = d3.select(el).append('svg')
        .attr('class', 'bq-svg')
        .attr('width', width)
        .attr('height', 10)
        .attr('role', 'img')
        .attr('aria-label', ariaLabel);

      let maxLabel = 0;
      let maxVal = 0;
      data.forEach(function (d) {
        maxLabel = Math.max(maxLabel, measureText(svg, 'bq-tick', d.tool).width);
        maxVal = Math.max(maxVal, measureText(svg, 'bq-value', fmtNum(d.value, decimals)).width);
      });

      const left = maxLabel + 10;
      const right = maxVal + 10;
      const top = 4;
      const bottom = 4;
      const innerW = Math.max(40, width - left - right);
      const height = top + bottom + data.length * band;
      svg.attr('height', height).attr('viewBox', '0 0 ' + width + ' ' + height);

      const maxValue = d3.max(data, function (d) { return d.value; }) || 1;
      const x = d3.scaleLinear().domain([0, maxValue]).range([0, innerW]);
      const tip = makeTooltip(el);

      data.forEach(function (d, i) {
        const y = top + i * band + (band - barH) / 2;
        const color = d.key === 'nexql' ? dash.colors[0] : 'var(--cds-chart-muted)';
        const valText = fmtNum(d.value, decimals);
        const g = svg.append('g');
        const barWidth = Math.max(1, x(d.value));
        const rect = g.append('rect')
          .attr('class', 'bq-bar')
          .attr('x', left)
          .attr('y', y)
          .attr('height', barH)
          .attr('width', barWidth)
          .attr('data-source', source)
          .attr('data-field', metric)
          .attr('data-where', 'key=' + d.key)
          .style('fill', color);
        g.append('text')
          .attr('class', 'bq-tick')
          .attr('x', left - 6)
          .attr('y', y + barH / 2)
          .attr('text-anchor', 'end')
          .attr('dominant-baseline', 'middle')
          .text(d.tool);
        g.append('text')
          .attr('class', 'bq-value')
          .attr('x', left + barWidth + 6)
          .attr('y', y + barH / 2)
          .attr('dominant-baseline', 'middle')
          .attr('data-source', source)
          .attr('data-field', metric)
          .attr('data-where', 'key=' + d.key)
          .text(valText);
        const show = function (ev) {
          moveTooltip(el, tip, ev, d.tool + ': ' + valText + (unit ? ' ' + unit : ''));
        };
        rect.on('mouseenter mousemove', show).on('mouseleave', function () { hideTooltip(tip); });
      });
    });
  }

  function drawFeatureScoreChart(el) {
    withData(el, ['features'], function (rows) {
      const ariaLabel = el.dataset.label || '';
      const data = rows.filter(function (r) {
        return r.score !== '' && r.score_high !== '' && isFinite(+r.score) && isFinite(+r.score_high);
      }).map(function (r) {
        return { key: r.key, tool: r.tool, score: +r.score, high: +r.score_high };
      }).sort(function (a, b) {
        if (b.score !== a.score) return b.score - a.score;
        if (b.high !== a.high) return b.high - a.high;
        return a.tool.localeCompare(b.tool);
      });
      if (!data.length) { el.textContent = '—'; return; }

      el.replaceChildren();
      const width = Math.max(320, Math.floor(el.clientWidth || 320));
      const band = 26;
      const barH = 14;
      const svg = d3.select(el).append('svg')
        .attr('class', 'bq-svg')
        .attr('width', width)
        .attr('height', 10)
        .attr('role', 'img')
        .attr('aria-label', ariaLabel);

      function valLabel(d) {
        return d.high !== d.score ? fmtNum(d.score, 1) + '–' + fmtNum(d.high, 1) : fmtNum(d.score, 1);
      }

      let maxLabel = 0;
      let maxVal = 0;
      data.forEach(function (d) {
        maxLabel = Math.max(maxLabel, measureText(svg, 'bq-tick', d.tool).width);
        maxVal = Math.max(maxVal, measureText(svg, 'bq-value', valLabel(d)).width);
      });

      const left = maxLabel + 10;
      const right = maxVal + 10;
      const top = 4;
      const bottom = 4;
      const innerW = Math.max(40, width - left - right);
      const height = top + bottom + data.length * band;
      svg.attr('height', height).attr('viewBox', '0 0 ' + width + ' ' + height);

      const maxScore = d3.max(data, function (d) { return d.high; }) || 1;
      const x = d3.scaleLinear().domain([0, maxScore]).range([0, innerW]);
      const tip = makeTooltip(el);

      data.forEach(function (d, i) {
        const y = top + i * band + (band - barH) / 2;
        const color = d.key === 'nexql' ? dash.colors[0] : 'var(--cds-chart-muted)';
        const g = svg.append('g');
        const baseW = Math.max(1, x(d.score));
        g.append('rect')
          .attr('class', 'bq-bar')
          .attr('x', left)
          .attr('y', y)
          .attr('height', barH)
          .attr('width', baseW)
          .attr('data-source', 'features')
          .attr('data-field', 'score')
          .attr('data-where', 'key=' + d.key)
          .style('fill', color);
        if (d.high > d.score) {
          g.append('rect')
            .attr('class', 'bq-bar bq-bar-high')
            .attr('x', left + x(d.score))
            .attr('y', y)
            .attr('height', barH)
            .attr('width', Math.max(1, x(d.high) - x(d.score)))
            .attr('data-source', 'features')
            .attr('data-field', 'score_high')
            .attr('data-where', 'key=' + d.key)
            .style('fill', color);
        }
        g.append('text')
          .attr('class', 'bq-tick')
          .attr('x', left - 6)
          .attr('y', y + barH / 2)
          .attr('text-anchor', 'end')
          .attr('dominant-baseline', 'middle')
          .text(d.tool);
        g.append('text')
          .attr('class', 'bq-value')
          .attr('x', left + x(d.high) + 6)
          .attr('y', y + barH / 2)
          .attr('dominant-baseline', 'middle')
          .attr('data-source', 'features')
          .attr('data-field', d.high !== d.score ? 'score_high' : 'score')
          .attr('data-where', 'key=' + d.key)
          .text(valLabel(d));
        const show = function (ev) {
          moveTooltip(el, tip, ev, d.tool + ': ' + valLabel(d));
        };
        g.selectAll('rect').on('mouseenter mousemove', show).on('mouseleave', function () { hideTooltip(tip); });
      });
    });
  }

  function drawLineChart(el, metric, decimals) {
    withData(el, ['ladder'], function (rows) {
      const unit = el.dataset.unit || '';
      const ariaLabel = el.dataset.label || '';
      const keys = [];
      rows.forEach(function (r) {
        if (keys.indexOf(r.key) < 0) keys.push(r.key);
      });
      keys.sort(function (a, b) {
        if (a === 'nexql') return -1;
        if (b === 'nexql') return 1;
        return a.localeCompare(b);
      });

      function failsStep(r) {
        if (!r.error) return false;
        const runs = +r.runs, oks = +r.ok_runs;
        if (isFinite(runs) && runs > 0 && isFinite(oks)) return oks * 2 <= runs;
        return r[metric] === '' || r[metric] === undefined;
      }

      const series = keys.map(function (key) {
        const all = rows.filter(function (r) { return r.key === key; });
        const tool = (all[0] || {}).tool || key;
        const pts = all.filter(function (r) {
          return !failsStep(r) && r[metric] !== '' && r[metric] !== undefined && isFinite(+r[metric]);
        }).map(function (r) {
          return { key: key, n: +r.n, value: +r[metric] };
        }).filter(function (p) { return isFinite(p.n); })
          .sort(function (a, b) { return a.n - b.n; });
        const fails = all.filter(failsStep).map(function (r) {
          return { key: key, n: +r.n, error: r.error };
        }).filter(function (f) { return isFinite(f.n); })
          .sort(function (a, b) { return a.n - b.n; });
        return { key: key, tool: tool, pts: pts, fails: fails };
      }).filter(function (s) { return s.pts.length || s.fails.length; });

      const ns = rows.map(function (r) { return +r.n; }).filter(Number.isFinite);
      if (!series.length || !ns.length) { el.textContent = '—'; return; }

      const colors = {};
      series.forEach(function (s, i) {
        colors[s.key] = (i < dash.colors.length) ? dash.colors[i] : dash.colors[i % dash.colors.length];
      });

      el.replaceChildren();
      const width = Math.max(320, Math.floor(el.clientWidth || 320));
      const svg = d3.select(el).append('svg')
        .attr('class', 'bq-svg')
        .attr('width', width)
        .attr('height', 220)
        .attr('role', 'img')
        .attr('aria-label', ariaLabel);

      const maxYVal = d3.max(series, function (s) {
        return d3.max(s.pts, function (p) { return p.value; });
      }) || 1;
      const yDomain = [0, maxYVal * 1.08];
      const yForTicks = d3.scaleLinear().domain(yDomain).nice().range([220, 10]);
      const yTicks = yForTicks.ticks(4);

      function fmtYTick(v) {
        if (v >= 1000) return (v / 1000) + 'k';
        if (v >= 10) return String(Math.round(v));
        return String(Math.round(v * 10) / 10);
      }

      let maxTickW = 0;
      yTicks.forEach(function (t) {
        maxTickW = Math.max(maxTickW, measureText(svg, 'bq-tick', fmtYTick(t)).width);
      });

      let maxXH = 0;
      [10000, 100000, 1000000].forEach(function (t) {
        maxXH = Math.max(maxXH, measureText(svg, 'bq-tick', fmtN(t)).height);
      });
      if (!maxXH) maxXH = 10;

      let maxEndW = 0;
      series.forEach(function (s) {
        if (!s.pts.length) return;
        const last = s.pts[s.pts.length - 1];
        const text = s.tool + ' ' + fmtNum(last.value, decimals);
        maxEndW = Math.max(maxEndW, measureText(svg, 'bq-line-label', text).width);
      });

      const left = maxTickW + 10;
      const right = maxEndW + 14;
      const top = 8;
      const bottom = maxXH + 16;
      const height = Math.max(220, Math.min(340, Math.round(width * 0.62)));
      svg.attr('height', height).attr('viewBox', '0 0 ' + width + ' ' + height);

      const plotLeft = left;
      const plotRight = Math.max(plotLeft + 40, width - right);
      const plotTop = top;
      const plotBottom = height - bottom;

      const nsMin = d3.min(ns);
      const nsMax = d3.max(ns);
      const domMin = nsMin === nsMax ? nsMin / 1.5 : nsMin;
      const domMax = nsMin === nsMax ? nsMax * 1.5 : nsMax;
      const x = d3.scaleLog().domain([domMin, domMax]).range([plotLeft, plotRight]);
      const y = d3.scaleLinear().domain(yDomain).nice().range([plotBottom, plotTop]);

      y.ticks(4).forEach(function (t) {
        svg.append('line')
          .attr('class', 'bq-grid')
          .attr('x1', plotLeft)
          .attr('x2', plotRight)
          .attr('y1', y(t))
          .attr('y2', y(t));
        svg.append('text')
          .attr('class', 'bq-tick')
          .attr('x', plotLeft - 6)
          .attr('y', y(t))
          .attr('text-anchor', 'end')
          .attr('dominant-baseline', 'middle')
          .text(fmtYTick(t));
      });
      svg.append('line')
        .attr('class', 'bq-axis')
        .attr('x1', plotLeft)
        .attr('x2', plotRight)
        .attr('y1', plotBottom)
        .attr('y2', plotBottom);
      svg.append('line')
        .attr('class', 'bq-axis')
        .attr('x1', plotLeft)
        .attr('x2', plotLeft)
        .attr('y1', plotTop)
        .attr('y2', plotBottom);

      const xTickVals = [10000, 100000, 1000000].filter(function (t) {
        return t >= nsMin && t <= nsMax;
      });
      xTickVals.forEach(function (t) {
        svg.append('line')
          .attr('class', 'bq-axis')
          .attr('x1', x(t))
          .attr('x2', x(t))
          .attr('y1', plotBottom)
          .attr('y2', plotBottom + 4);
        svg.append('text')
          .attr('class', 'bq-tick')
          .attr('x', x(t))
          .attr('y', plotBottom + maxXH + 6)
          .attr('text-anchor', 'middle')
          .text(fmtN(t));
      });

      const tip = makeTooltip(el);
      const line = d3.line()
        .x(function (p) { return x(p.n); })
        .y(function (p) { return y(p.value); });

      series.forEach(function (s) {
        const color = colors[s.key];
        if (s.pts.length > 1) {
          svg.append('path')
            .datum(s.pts)
            .attr('class', 'bq-line' + (s.key === 'nexql' ? ' bq-line-nexql' : ''))
            .attr('d', line)
            .style('stroke', color);
        }
        s.pts.forEach(function (p) {
          svg.append('circle')
            .attr('class', 'bq-dot')
            .attr('cx', x(p.n))
            .attr('cy', y(p.value))
            .attr('r', 2.5)
            .attr('data-source', 'ladder')
            .attr('data-field', metric)
            .attr('data-where', 'key=' + s.key + '&n=' + p.n)
            .style('fill', color);
          const hit = svg.append('circle')
            .attr('class', 'bq-hit')
            .attr('cx', x(p.n))
            .attr('cy', y(p.value))
            .attr('r', 9);
          const show = function (ev) {
            moveTooltip(el, tip, ev,
              s.tool + ' ' + fmtN(p.n) + ': ' + fmtNum(p.value, decimals) + (unit ? ' ' + unit : ''));
          };
          hit.on('mouseenter mousemove', show).on('mouseleave', function () { hideTooltip(tip); });
        });

        s.fails.forEach(function (f) {
          let baseY = null;
          for (let i = 0; i < s.pts.length; i++) {
            if (s.pts[i].n < f.n || baseY === null) baseY = s.pts[i].value;
          }
          const fy = baseY === null ? y(0) : y(baseY);
          const fx = x(f.n);
          const cross = svg.append('path')
            .attr('class', 'bq-cross')
            .attr('d', 'M' + (fx - 4) + ',' + (fy - 4) +
              'L' + (fx + 4) + ',' + (fy + 4) +
              'M' + (fx + 4) + ',' + (fy - 4) +
              'L' + (fx - 4) + ',' + (fy + 4))
            .attr('data-source', 'ladder')
            .attr('data-field', 'error')
            .attr('data-where', 'key=' + s.key + '&n=' + f.n)
            .style('stroke', color);
          const hit = svg.append('circle')
            .attr('class', 'bq-hit')
            .attr('cx', fx)
            .attr('cy', fy)
            .attr('r', 9);
          const show = function (ev) {
            moveTooltip(el, tip, ev, s.tool + ': ' + f.error);
          };
          hit.on('mouseenter mousemove', show).on('mouseleave', function () { hideTooltip(tip); });
          cross.on('mouseenter mousemove', show).on('mouseleave', function () { hideTooltip(tip); });
        });
      });

      const labels = [];
      series.forEach(function (s) {
        if (!s.pts.length) return;
        const last = s.pts[s.pts.length - 1];
        const text = s.tool + ' ' + fmtNum(last.value, decimals);
        labels.push({
          series: s,
          last: last,
          text: text,
          x: plotRight + 6,
          y: y(last.value)
        });
      });
      labels.sort(function (a, b) { return a.y - b.y; });
      const minGap = 14;
      for (let i = 1; i < labels.length; i++) {
        if (labels[i].y - labels[i - 1].y < minGap) {
          labels[i].y = labels[i - 1].y + minGap;
        }
      }
      if (labels.length) {
        const overflow = labels[labels.length - 1].y - plotBottom;
        if (overflow > 0) {
          labels[labels.length - 1].y -= overflow;
          for (let i = labels.length - 2; i >= 0; i--) {
            if (labels[i + 1].y - labels[i].y < minGap) {
              labels[i].y = labels[i + 1].y - minGap;
            }
          }
        }
        if (labels[0].y < plotTop) {
          const shift = plotTop - labels[0].y;
          labels.forEach(function (l) { l.y += shift; });
        }
      }
      labels.forEach(function (l) {
        svg.append('text')
          .attr('class', 'bq-line-label')
          .attr('x', l.x)
          .attr('y', l.y)
          .attr('dominant-baseline', 'middle')
          .attr('data-source', 'ladder')
          .attr('data-field', metric)
          .attr('data-where', 'key=' + l.series.key + '&n=' + l.last.n)
          .style('fill', colors[l.series.key])
          .text(l.text);
      });
    });
  }

  function cellText(v) {
    if (v === '' || v === undefined || v === null) return '—';
    // Whole numbers of 10,000 and more (row counts) get thousands separators.
    if (/^\d{5,}$/.test(String(v))) return (+v).toLocaleString('en-US');
    return String(v);
  }

  function appendRow(tbody, values) {
    const tr = document.createElement('tr');
    values.forEach(function (v) {
      const td = document.createElement('td');
      td.className = 'bq-td';
      td.textContent = cellText(v);
      tr.appendChild(td);
    });
    tbody.appendChild(tr);
  }

  dash.draw('finding-ready', function (el) { drawPlain(el, 0); });
  dash.draw('finding-ready-ratio', function (el) {
    drawCalc(el, ['startup'], readyRatio, 1, null);
  });
  dash.draw('finding-idle', function (el) { drawPlain(el, 1); });
  dash.draw('finding-idle-ratio', function (el) {
    drawCalc(el, ['startup'], idleRatio, 1, null);
  });
  dash.draw('finding-max', function (el) {
    drawPlain(el, 0);
    if (/^\d{5,}$/.test(el.textContent)) el.textContent = (+el.textContent).toLocaleString('en-US');
  });

  dash.draw('card-ready-value', function (el) { drawPlain(el, 0); });
  dash.draw('card-ready-rival', function (el) { drawStartupRival(el, 'ready_ms', 0); });
  dash.draw('card-ready-cmp', function (el) {
    drawCalc(el, ['startup'], readyRatio, 1, function (v) { return v >= 1; });
  });
  dash.draw('card-idle-value', function (el) { drawPlain(el, 1); });
  dash.draw('card-idle-rival', function (el) { drawStartupRival(el, 'idle_pss_mb', 1); });
  dash.draw('card-idle-cmp', function (el) {
    drawCalc(el, ['startup'], idleRatio, 1, function (v) { return v >= 1; });
  });
  dash.draw('card-peak-value', function (el) { drawPlain(el, 1); });
  dash.draw('card-peak-rival', function (el) { drawPeakRival(el); });
  dash.draw('card-peak-cmp', function (el) {
    drawCalc(el, ['ladder'], peakRatio, 1, function (v) { return v >= 1; });
  });
  dash.draw('card-features-value', function (el) { drawPlain(el, 1); });
  dash.draw('card-features-rival', function (el) { drawFeaturesRival(el); });
  dash.draw('card-features-cmp', function (el) {
    drawCalc(el, ['features'], featuresGap, 1, function (v) { return v <= 0; });
  });

  dash.draw('chart-startup-ready', function (el) { drawBars(el, 'startup', 'ready_ms', 0); });
  dash.draw('chart-startup-idle', function (el) { drawBars(el, 'startup', 'idle_pss_mb', 1); });
  dash.draw('chart-startup-cpu', function (el) { drawBars(el, 'startup', 'idle_cpu_pct', 2); });
  dash.draw('chart-startup-install', function (el) { drawBars(el, 'startup', 'install_mb', 1); });

  dash.draw('chart-ladder-peak', function (el) { drawLineChart(el, 'peak_mb', 1); });
  dash.draw('chart-ladder-time', function (el) { drawLineChart(el, 'time_s', 2); });

  dash.draw('chart-features-score', function (el) { drawFeatureScoreChart(el); });
  dash.draw('chart-features-footprint', function (el) {
    drawBars(el, 'features', 'idle_mb_per_feature', 1);
  });

  dash.draw('max-load-rows', function (el) {
    withData(el, ['max_load'], function (rows) {
      el.replaceChildren();
      rows.forEach(function (r) {
        appendRow(el, [r.tool, r.max_rows, r.limit_reason]);
      });
    });
  });

  dash.draw('scenarios-rows', function (el) {
    withData(el, ['scenarios'], function (rows) {
      el.replaceChildren();
      rows.forEach(function (r) {
        appendRow(el, [
          r.tool, r.scenario, r.ok_runs, r.runs, r.time_s,
          r.cpu_s, r.peak_mb, r.rows, r.extra
        ]);
      });
    });
  });

  dash.draw('gaps-rows', function (el) {
    withData(el, ['gaps'], function (rows) {
      el.replaceChildren();
      rows.forEach(function (r) {
        appendRow(el, [r.feature, r.category, r.rivals_with_it, r.rivals]);
      });
    });
  });
}
"""

PREVIEW_SHIM = r"""
(function () {
  const rowsById = window.__BQ_ROWS__ || {};
  const draws = {};
  const listeners = new Set();

  function data(id) {
    return { status: 'ok', data: rowsById[id] || [] };
  }

  function onData(cb) {
    listeners.add(cb);
    return function () { listeners.delete(cb); };
  }

  function calc(id, spec) {
    const compute = function () {
      const args = spec.inputs.map(function (inputId) { return data(inputId).data; });
      return spec.fn.apply(null, args);
    };
    compute.id = id;
    return compute;
  }

  function draw(name, fn) {
    draws[name] = fn;
    const el = document.querySelector('[data-draw="' + name + '"]');
    if (!el) return;
    try {
      fn(el);
    } catch (err) {
      console.error('draw failed: ' + name, err);
    }
  }

  const colors = ['#2f6f9f', '#b35c1e', '#4f8a4f', '#8a4f9f', '#9f4f5c', '#6b7a8f'];
  window.dash = { data: data, draw: draw, onData: onData, calc: calc, colors: colors };
})();
"""

PREVIEW_TOKENS = r"""
:root {
  --color-fg: #1f2328;
  --color-fg-muted: #59636e;
  --color-bg: #f6f8fa;
  --color-panel: #ffffff;
  --color-border-line: #d0d7de;
  --color-ok: #1a7f37;
  --color-warn: #9a6700;
  --color-bad: #cf222e;
  --font-anthropic-sans: system-ui, -apple-system, "Segoe UI", sans-serif;
  --font-anthropic-serif: Georgia, "Times New Roman", serif;
  --cds-font-size-caption: 12px;
  --cds-font-size-body: 14px;
  --cds-font-size-heading: 18px;
  --cds-font-size-title: 32px;
  --cds-gap-xs: 4px;
  --cds-gap-sm: 8px;
  --cds-gap-md: 16px;
  --cds-gap-lg: 24px;
  --cds-gap-xl: 32px;
  --cds-pad-xs: 4px;
  --cds-pad-sm: 8px;
  --cds-pad-md: 12px;
  --cds-pad-lg: 20px;
  --cds-pad-xl: 28px;
  --cds-radius: 8px;
  --cds-chart-grid: #e5e9ee;
  --cds-chart-axis: #b7c0ca;
  --cds-chart-muted: #b8c2cc;
  --cds-text-secondary: #59636e;
  --cds-surface-popover: #ffffff;
  --cds-border: #d0d7de;
  --cds-shadow-popover: 0 4px 14px rgba(0, 0, 0, 0.14);
}
.bq-preview-notice {
  margin: 0;
  padding: var(--cds-pad-md);
  color: var(--color-bad);
  font-family: var(--font-anthropic-sans);
  font-size: var(--cds-font-size-body);
}
"""


def render_index():
    return (
        PAGE_META
        + "<style>\n" + PAGE_CSS + "\n</style>\n"
        + PAGE_BODY
        + "\n<script>\n" + PAGE_JS + "\n</script>\n"
    )


def render_preview(datasets):
    parts = [
        "<!DOCTYPE html>",
        '<html lang="en">',
        "<head>",
        '<meta charset="utf-8">',
        "<title>NexQL benchmark dashboard preview</title>",
        '<script src="d3.v7.min.js"></script>',
        "<style>",
        PREVIEW_TOKENS,
        "</style>",
        "<style>",
        PAGE_CSS,
        "</style>",
        "</head>",
        "<body>",
        '<p class="bq-preview-notice" id="bq-d3-missing" hidden>d3 missing</p>',
        "<script>",
        "if (!window.d3) document.getElementById('bq-d3-missing').hidden = false;",
        "</script>",
        "<script>",
        "window.__BQ_ROWS__ = " + json.dumps(datasets, ensure_ascii=False) + ";",
        "</script>",
        "<script>",
        PREVIEW_SHIM,
        "</script>",
        PAGE_BODY,
        "<script>",
        PAGE_JS,
        "</script>",
        "</body>",
        "</html>",
        "",
    ]
    return "\n".join(parts)


def write_outputs(phase1_path, stress_paths, features_path, out_dir):
    os.makedirs(out_dir, exist_ok=True)
    datasets, ladder_internal, stress_tools = build_datasets(phase1_path, stress_paths, features_path)

    write_csv(os.path.join(out_dir, "startup.csv"), STARTUP_FIELDS, datasets["startup"])
    write_csv(os.path.join(out_dir, "ladder.csv"), LADDER_FIELDS, datasets["ladder"])
    write_csv(os.path.join(out_dir, "scenarios.csv"), SCENARIO_FIELDS, datasets["scenarios"])
    write_csv(os.path.join(out_dir, "max_load.csv"), MAX_LOAD_FIELDS, datasets["max_load"])
    write_csv(os.path.join(out_dir, "features.csv"), FEATURES_FIELDS, datasets["features"])
    write_csv(os.path.join(out_dir, "gaps.csv"), GAPS_FIELDS, datasets["gaps"])

    with open(os.path.join(out_dir, "index.html"), "w", encoding="utf-8") as fh:
        fh.write(render_index())
    with open(os.path.join(out_dir, "preview.html"), "w", encoding="utf-8") as fh:
        fh.write(render_preview(datasets))
    return datasets, ladder_internal, stress_tools


# ---------------------------------------------------------------------------
# Public GitHub results page (README + static SVGs + data CSVs)
# ---------------------------------------------------------------------------

PUBLIC_PRODUCTS = {
    "nexql": ("NexQL Desktop", None),
    "pgadmin4": ("pgAdmin 4", "https://www.pgadmin.org"),
    "dbeaver": ("DBeaver CE", "https://dbeaver.io"),
    "beekeeper": ("Beekeeper Studio CE", "https://www.beekeeperstudio.io"),
    "dbgate": ("DbGate CE", "https://dbgate.org"),
    "antares": ("Antares SQL", "https://antares-sql.app"),
}

RUN_FIELDS = ["tool", "scenario", "run", "n", "ok", "error", "time_s", "cpu_s", "peak_mb"]
RUN_SCENARIOS = ["connect", "shipped_1m", "ladder", "scroll", "burst"]

FORBIDDEN_OUTPUT_STRINGS = ("/home/", "ric-v", "asterix", "/tmp/")

SVG_FONT = "system-ui, -apple-system, 'Segoe UI', Helvetica, Arial, sans-serif"
SVG_PALETTE = ["#0b6bcb", "#c2410c", "#2b8a3e", "#7c3aed", "#be123c", "#475569"]
SVG_NEXQL = SVG_PALETTE[0]
SVG_RIVAL_BAR = "#94a3b8"
SVG_TEXT = "#1f2328"
SVG_MUTED = "#57606a"
SVG_GRID = "#d8dee4"
SVG_AXIS = "#8c959f"
SVG_FAIL = "#b42318"


def sanitize_public(value):
    text = str(value)
    text = re.sub(r"/home/[^\s\"']*", "[path]", text)
    text = re.sub(r"/tmp/[^\s\"']*", "[path]", text)
    text = re.sub(r"/Users/[^\s\"']*", "[path]", text)
    text = re.sub(r"\b(?:\d{1,3}\.){3}\d{1,3}\b", "[address]", text)
    text = text.replace("ric-v", "user").replace("asterix", "host")
    return text


def sanitize_rows(rows):
    return [{k: sanitize_public(v) for k, v in row.items()} for row in rows]


def to_float(value):
    if value is None or value == "":
        return None
    try:
        result = float(value)
    except (TypeError, ValueError):
        return None
    return result if math.isfinite(result) else None


def fmt_thousands(value, decimals=1):
    num = to_float(value)
    if num is None:
        return "—"
    return f"{num:,.{decimals}f}"


def fmt_int_thousands(value):
    num = to_float(value)
    if num is None:
        return "—"
    return f"{int(round(num)):,}"


def fmt_axis_tick(value):
    if abs(value) >= 1000:
        return f"{value:,.0f}"
    if abs(value - round(value)) < 1e-9:
        return str(int(round(value)))
    return f"{value:.1f}".rstrip("0").rstrip(".")


def short_tool_name(key, fallback=None):
    product = PUBLIC_PRODUCTS.get(key, (None, None))[0]
    return product or fallback or key


def tool_markdown_link(key, fallback_name, version):
    product, url = PUBLIC_PRODUCTS.get(key, (fallback_name, None))
    label = f"{product} {version}".strip() if version else product
    if url:
        return f"[{label}]({url})"
    return label


def rows_by_key(rows):
    return {row.get("key"): row for row in rows}


def alt_startup_ready(datasets):
    startup = datasets["startup"]
    by = rows_by_key(startup)
    own = by.get("nexql")
    own_ms = to_float(own.get("ready_ms")) if own else None
    if own_ms is None:
        return "Horizontal bars of startup ready time for six PostgreSQL clients."
    rivals = [r for r in startup if r.get("key") != "nexql" and to_float(r.get("ready_ms")) is not None]
    if rivals:
        rival = min(rivals, key=lambda r: to_float(r.get("ready_ms")))
        rival_ms = to_float(rival.get("ready_ms"))
        rival_name = short_tool_name(rival.get("key"), rival.get("tool"))
        ratio = rival_ms / own_ms if own_ms > 0 else 0
        if ratio >= 1:
            relation = f"{ratio:.1f}× faster than {rival_name} at {rival_ms / 1000:.2f} s"
        else:
            relation = f"slower than {rival_name} at {rival_ms / 1000:.2f} s"
        return (
            f"Horizontal bars of startup ready time: NexQL Desktop reaches a usable screen in "
            f"{own_ms / 1000:.2f} s, {relation}."
        )
    return (
        f"Horizontal bars of startup ready time: NexQL Desktop reaches a usable screen in "
        f"{own_ms / 1000:.2f} s."
    )


def alt_startup_idle(datasets):
    startup = datasets["startup"]
    by = rows_by_key(startup)
    own = by.get("nexql")
    own_mb = to_float(own.get("idle_pss_mb")) if own else None
    if own_mb is None:
        return "Horizontal bars of idle memory for six PostgreSQL clients."
    rivals = [r for r in startup if r.get("key") != "nexql" and to_float(r.get("idle_pss_mb")) is not None]
    if rivals:
        rival = min(rivals, key=lambda r: to_float(r.get("idle_pss_mb")))
        rival_mb = to_float(rival.get("idle_pss_mb"))
        rival_name = short_tool_name(rival.get("key"), rival.get("tool"))
        ratio = rival_mb / own_mb if own_mb > 0 else 0
        if ratio >= 1:
            relation = f"{ratio:.1f}× less than {rival_name} at {rival_mb:,.1f} MB"
        else:
            relation = f"more than {rival_name} at {rival_mb:,.1f} MB"
        return (
            f"Horizontal bars of idle memory: NexQL Desktop idles at {own_mb:,.1f} MB, "
            f"{relation}."
        )
    return f"Horizontal bars of idle memory: NexQL Desktop idles at {own_mb:,.1f} MB."


def _ladder_at(ladder_rows, n):
    return rows_by_key([r for r in ladder_rows if str(r.get("n")) == str(n)])


def alt_ladder_peak(datasets):
    at = _ladder_at(datasets["ladder"], 100000)
    own = at.get("nexql")
    own_mb = to_float(own.get("peak_mb")) if own else None
    if own_mb is None:
        return "Line chart of peak memory vs rows loaded on a log scale for six PostgreSQL clients."
    rivals = [r for r in at.values() if r.get("key") != "nexql" and to_float(r.get("peak_mb")) is not None]
    if rivals:
        rival = min(rivals, key=lambda r: to_float(r.get("peak_mb")))
        rival_mb = to_float(rival.get("peak_mb"))
        rival_name = short_tool_name(rival.get("key"), rival.get("tool"))
        ratio = rival_mb / own_mb if own_mb > 0 else 0
        if ratio >= 1:
            relation = f"{ratio:.1f}× lower than {rival_name} at {rival_mb:,.1f} MB"
        else:
            relation = f"{1 / ratio:.1f}× higher than {rival_name} at {rival_mb:,.1f} MB" if ratio > 0 else f"compared with {rival_name}"
        return (
            f"Line chart of peak memory vs rows loaded on a log scale: at 100,000 rows "
            f"NexQL Desktop peaks at {own_mb:,.1f} MB, {relation}."
        )
    return (
        f"Line chart of peak memory vs rows loaded on a log scale: at 100,000 rows "
        f"NexQL Desktop peaks at {own_mb:,.1f} MB."
    )


def alt_ladder_time(datasets):
    at = _ladder_at(datasets["ladder"], 100000)
    own = at.get("nexql")
    own_s = to_float(own.get("time_s")) if own else None
    if own_s is None:
        return "Line chart of time to show rows vs rows loaded on a log scale for six PostgreSQL clients."
    rivals = [r for r in at.values() if r.get("key") != "nexql" and to_float(r.get("time_s")) is not None]
    if rivals:
        rival = min(rivals, key=lambda r: to_float(r.get("time_s")))
        rival_s = to_float(rival.get("time_s"))
        rival_name = short_tool_name(rival.get("key"), rival.get("tool"))
        ratio = rival_s / own_s if own_s > 0 else 0
        if ratio >= 1:
            relation = f"{ratio:.1f}× faster than {rival_name} at {rival_s:,.2f} s"
        else:
            relation = f"slower than {rival_name} at {rival_s:,.2f} s"
        return (
            f"Line chart of time to show rows vs rows loaded on a log scale: at 100,000 rows "
            f"NexQL Desktop shows the rows in {own_s:,.2f} s, {relation}."
        )
    return (
        f"Line chart of time to show rows vs rows loaded on a log scale: at 100,000 rows "
        f"NexQL Desktop shows the rows in {own_s:,.2f} s."
    )


def alt_feature_idle(datasets):
    startup = rows_by_key(datasets["startup"])
    features = rows_by_key(datasets["features"])
    own = features.get("nexql")
    own_start = startup.get("nexql")
    own_score = to_float(own.get("score")) if own else None
    own_idle = to_float(own_start.get("idle_pss_mb")) if own_start else None
    if own_score is None or own_idle is None:
        return "Scatter plot of feature score vs idle memory for six PostgreSQL clients."
    rivals = []
    for key, row in features.items():
        if key == "nexql":
            continue
        start = startup.get(key)
        score = to_float(row.get("score"))
        idle = to_float(start.get("idle_pss_mb")) if start else None
        if score is not None and idle is not None:
            rivals.append((row, start, score, idle))
    if rivals:
        best = max(rivals, key=lambda x: (x[2], to_float(x[0].get("score_high")) or 0))
        row, start, score, idle = best
        name = short_tool_name(row.get("key"), row.get("tool"))
        high = to_float(row.get("score_high"))
        high_text = f" (up to {high:.1f})" if high is not None and high > score + 1e-9 else ""
        return (
            f"Scatter plot of feature score vs idle memory: NexQL Desktop scores {own_score:.1f} "
            f"at {own_idle:,.1f} MB idle; {name} scores {score:.1f}{high_text} at {idle:,.1f} MB."
        )
    return (
        f"Scatter plot of feature score vs idle memory: NexQL Desktop scores {own_score:.1f} "
        f"at {own_idle:,.1f} MB idle."
    )


def est_text_width(text, size=12):
    return len(str(text)) * size * 0.62


def nice_step(raw):
    if raw <= 0:
        return 1.0
    exp = math.floor(math.log10(raw))
    frac = raw / (10 ** exp)
    if frac <= 1:
        nice = 1
    elif frac <= 2:
        nice = 2
    elif frac <= 2.5:
        nice = 2.5
    elif frac <= 5:
        nice = 5
    else:
        nice = 10
    return nice * (10 ** exp)


def nice_ticks(max_value, target=4):
    if max_value is None or max_value <= 0:
        max_value = 1.0
    step = nice_step(max_value / target)
    top = math.ceil(max_value / step - 1e-9) * step
    ticks = []
    value = 0.0
    while value <= top + step * 1e-9:
        ticks.append(round(value, 10))
        value += step
    return top, ticks


def svg_text_escape(value):
    return html.escape(sanitize_public(value), quote=False)


def svg_attr_escape(value):
    return html.escape(sanitize_public(value), quote=True)


def svg_text(x, y, text, size=12, fill=SVG_TEXT, anchor="start", weight=None, baseline=None):
    attrs = [
        f'x="{x:.1f}"',
        f'y="{y:.1f}"',
        f'font-size="{size}"',
        f'fill="{fill}"',
        f'text-anchor="{anchor}"',
    ]
    if weight:
        attrs.append(f'font-weight="{weight}"')
    if baseline:
        attrs.append(f'dominant-baseline="{baseline}"')
    return f'<text {" ".join(attrs)}>{svg_text_escape(text)}</text>'


def svg_line(x1, y1, x2, y2, stroke=SVG_AXIS, width=1, dash=None):
    dash_attr = f' stroke-dasharray="{dash}"' if dash else ""
    return (
        f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" '
        f'stroke="{stroke}" stroke-width="{width}"{dash_attr}/>'
    )


def svg_root(width, height, title, aria_label, body):
    return "\n".join(
        [
            f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" '
            f'role="img" aria-label="{svg_attr_escape(aria_label)}" font-family="{SVG_FONT}">',
            f"<title>{svg_text_escape(title)}</title>",
            f'<rect x="0" y="0" width="{width}" height="{height}" fill="#ffffff"/>',
            *body,
            "</svg>",
            "",
        ]
    )


def svg_startup_bars(startup_rows, field, title, unit, decimals, scale=1.0, aria_label=None):
    items = []
    for row in startup_rows:
        value = to_float(row.get(field))
        if value is None:
            continue
        value *= scale
        name = short_tool_name(row.get("key"), row.get("tool"))
        display = f"{fmt_thousands(value, decimals)} {unit}".strip()
        items.append({"key": row.get("key"), "name": name, "value": value, "display": display})
    items.sort(key=lambda d: (d["value"], d["name"]))
    if not items:
        return svg_root(900, 240, title, aria_label or title, [svg_text(20, 32, title, size=17, weight="700")])

    width = 900
    top = 54
    band = 44
    bottom = 38
    height = top + len(items) * band + bottom
    left = max(130, max(est_text_width(d["name"], 12) for d in items) + 24)
    right = max(90, max(est_text_width(d["display"], 12) for d in items) + 24)
    plot_w = max(120, width - left - right)
    max_value = max(d["value"] for d in items)
    top_value, ticks = nice_ticks(max_value, 4)

    def x_at(value):
        return left + (value / top_value) * plot_w if top_value > 0 else left

    body = [svg_text(20, 28, title, size=17, weight="700")]
    axis_y = top + len(items) * band
    for tick in ticks:
        tx = x_at(tick)
        body.append(svg_line(tx, top - 6, tx, axis_y, stroke=SVG_GRID, width=1))
        body.append(svg_text(tx, axis_y + 18, fmt_axis_tick(tick), size=11, fill=SVG_MUTED, anchor="middle"))
    body.append(svg_line(left, axis_y, left + plot_w, axis_y, stroke=SVG_AXIS, width=1))
    bar_h = 22
    for i, item in enumerate(items):
        cy = top + i * band + band / 2
        bar_w = max(1.0, x_at(item["value"]) - left)
        fill = SVG_NEXQL if item["key"] == "nexql" else SVG_RIVAL_BAR
        body.append(
            f'<rect x="{left:.1f}" y="{cy - bar_h / 2:.1f}" width="{bar_w:.1f}" '
            f'height="{bar_h}" fill="{fill}"/>'
        )
        body.append(svg_text(left - 10, cy, item["name"], size=12, anchor="end", baseline="middle"))
        body.append(svg_text(left + bar_w + 8, cy, item["display"], size=12, baseline="middle"))
    return svg_root(width, height, title, aria_label or title, body)


def svg_ladder_lines(ladder_rows, metric, title, unit, decimals, aria_label=None):
    by_key = {}
    all_ns = []
    for row in ladder_rows:
        n = to_float(row.get("n"))
        if n is not None:
            all_ns.append(n)
        by_key.setdefault(row.get("key"), []).append(row)
    keys = sorted(by_key, key=lambda k: (0 if k == "nexql" else 1, k))

    def is_failed(row):
        if not row.get("error"):
            return False
        runs = to_float(row.get("runs"))
        oks = to_float(row.get("ok_runs"))
        if runs is not None and runs > 0 and oks is not None:
            return oks * 2 <= runs
        return to_float(row.get(metric)) is None

    series = []
    for key in keys:
        rows = by_key.get(key) or []
        tool = short_tool_name(key, rows[0].get("tool") if rows else key)
        pts = []
        fails = []
        for row in rows:
            n = to_float(row.get("n"))
            if n is None:
                continue
            if is_failed(row):
                fails.append((n, row.get("error") or ""))
            else:
                value = to_float(row.get(metric))
                if value is not None:
                    pts.append((n, value))
        pts.sort()
        fails.sort()
        if pts or fails:
            series.append(
                {
                    "key": key,
                    "name": tool,
                    "pts": pts,
                    "fails": fails,
                    "color": SVG_PALETTE[len(series) % len(SVG_PALETTE)],
                }
            )

    if not all_ns:
        all_ns = [10000.0, 100000.0]
    xmin = min(all_ns)
    xmax = max(all_ns)
    if xmin == xmax:
        xmin = xmin / 1.5
        xmax = xmax * 1.5
    log_min = math.log10(xmin)
    log_max = math.log10(xmax)

    max_y = max((p[1] for s in series for p in s["pts"]), default=1.0)
    top_y, yticks = nice_ticks(max_y, 4)
    y_tick_labels = [fmt_axis_tick(t) for t in yticks]

    width = 900
    height = 430
    top = 58
    bottom = 58
    left = max(54, max(est_text_width(lbl, 11) for lbl in y_tick_labels) + 24)
    end_labels = []
    for s in series:
        if not s["pts"]:
            continue
        last_n, last_v = s["pts"][-1]
        end_labels.append((s, f"{s['name']} {fmt_thousands(last_v, decimals)}"))
    right = max(130, max((est_text_width(txt, 12) for _, txt in end_labels), default=100) + 24)
    plot_left = left
    plot_right = width - right
    plot_top = top
    plot_bottom = height - bottom
    plot_w = max(120, plot_right - plot_left)
    plot_h = max(120, plot_bottom - plot_top)

    def x_at(n):
        n = max(n, 1e-9)
        return plot_left + ((math.log10(n) - log_min) / (log_max - log_min)) * plot_w

    def y_at(value):
        return plot_bottom - (value / top_y) * plot_h

    body = [svg_text(20, 28, title, size=17, weight="700")]
    for tick, label in zip(yticks, y_tick_labels):
        ty = y_at(tick)
        body.append(svg_line(plot_left, ty, plot_right, ty, stroke=SVG_GRID, width=1))
        body.append(svg_text(plot_left - 8, ty, label, size=11, fill=SVG_MUTED, anchor="end", baseline="middle"))
    body.append(svg_line(plot_left, plot_bottom, plot_right, plot_bottom, stroke=SVG_AXIS, width=1))
    body.append(svg_line(plot_left, plot_top, plot_left, plot_bottom, stroke=SVG_AXIS, width=1))

    xticks = [t for t in (10000, 50000, 100000, 250000, 500000, 1000000) if xmin <= t <= xmax]
    if not xticks:
        xticks = [xmin, xmax]
    for tick in xticks:
        tx = x_at(tick)
        body.append(svg_line(tx, plot_top, tx, plot_bottom, stroke=SVG_GRID, width=1))
        body.append(svg_line(tx, plot_bottom, tx, plot_bottom + 5, stroke=SVG_AXIS, width=1))
        body.append(svg_text(tx, plot_bottom + 22, fmt_axis_tick(tick), size=11, fill=SVG_MUTED, anchor="middle"))
    body.append(
        svg_text(plot_left + plot_w / 2, height - 12, "Rows loaded (log scale)", size=11, fill=SVG_MUTED, anchor="middle")
    )

    for s in series:
        color = s["color"]
        if len(s["pts"]) > 1:
            points = " ".join(f"{x_at(n):.1f},{y_at(v):.1f}" for n, v in s["pts"])
            stroke_w = 2.6 if s["key"] == "nexql" else 1.8
            body.append(
                f'<polyline points="{points}" fill="none" stroke="{color}" stroke-width="{stroke_w}" '
                f'stroke-linejoin="round" stroke-linecap="round"/>'
            )
        for n, value in s["pts"]:
            body.append(
                f'<circle cx="{x_at(n):.1f}" cy="{y_at(value):.1f}" r="3" fill="{color}" '
                f'stroke="#ffffff" stroke-width="1"/>'
            )
        for n, _err in s["fails"]:
            prior = [p for p in s["pts"] if p[0] <= n]
            base_value = prior[-1][1] if prior else (s["pts"][-1][1] if s["pts"] else 0.0)
            body.append(
                f'<text x="{x_at(n):.1f}" y="{y_at(base_value):.1f}" font-size="16" font-weight="700" '
                f'fill="{SVG_FAIL}" text-anchor="middle" dominant-baseline="middle">×</text>'
            )

    placed = []
    for s, text in end_labels:
        last_n, last_v = s["pts"][-1]
        placed.append({"s": s, "text": text, "y": y_at(last_v)})
    placed.sort(key=lambda d: d["y"])
    min_gap = 15
    for i in range(1, len(placed)):
        if placed[i]["y"] - placed[i - 1]["y"] < min_gap:
            placed[i]["y"] = placed[i - 1]["y"] + min_gap
    if placed:
        overflow = placed[-1]["y"] - plot_bottom
        if overflow > 0:
            placed[-1]["y"] -= overflow
            for i in range(len(placed) - 2, -1, -1):
                if placed[i + 1]["y"] - placed[i]["y"] < min_gap:
                    placed[i]["y"] = placed[i + 1]["y"] - min_gap
        if placed[0]["y"] < plot_top:
            shift = plot_top - placed[0]["y"]
            for item in placed:
                item["y"] += shift
    for item in placed:
        body.append(
            svg_text(
                plot_right + 8,
                item["y"],
                item["text"],
                size=12,
                fill=item["s"]["color"],
                baseline="middle",
                weight="600" if item["s"]["key"] == "nexql" else None,
            )
        )
    return svg_root(width, height, title, aria_label or title, body)


def svg_feature_scatter(startup_rows, feature_rows, aria_label=None):
    startup = rows_by_key(startup_rows)
    items = []
    for row in feature_rows:
        start = startup.get(row.get("key"))
        if not start:
            continue
        idle = to_float(start.get("idle_pss_mb"))
        score = to_float(row.get("score"))
        if idle is None or score is None:
            continue
        high = to_float(row.get("score_high"))
        if high is None:
            high = score
        name = short_tool_name(row.get("key"), row.get("tool"))
        label = f"{name} {fmt_thousands(score, 1)}"
        if high > score + 1e-9:
            label += f"–{fmt_thousands(high, 1)}"
        items.append(
            {
                "key": row.get("key"),
                "name": name,
                "idle": idle,
                "score": score,
                "high": high,
                "label": label,
                "color": SVG_NEXQL if row.get("key") == "nexql" else "#64748b",
            }
        )
    title = "Feature score vs idle memory"
    if not items:
        return svg_root(900, 300, title, aria_label or title, [svg_text(20, 32, title, size=17, weight="700")])

    width = 900
    height = 460
    top = 64
    bottom = 58
    left = 68
    right = 70
    plot_left = left
    plot_right = width - right
    plot_top = top
    plot_bottom = height - bottom
    plot_w = plot_right - plot_left
    plot_h = plot_bottom - plot_top

    max_idle = max(item["idle"] for item in items)
    max_score = max(max(item["high"] for item in items), 1.0)
    top_x, xticks = nice_ticks(max_idle * 1.04, 4)
    top_y, yticks = nice_ticks(max_score, 5)

    def x_at(value):
        return plot_left + (value / top_x) * plot_w if top_x > 0 else plot_left

    def y_at(value):
        return plot_bottom - (value / top_y) * plot_h if top_y > 0 else plot_bottom

    body = [svg_text(20, 28, title, size=17, weight="700")]
    for tick in yticks:
        ty = y_at(tick)
        body.append(svg_line(plot_left, ty, plot_right, ty, stroke=SVG_GRID, width=1))
        body.append(svg_text(plot_left - 8, ty, fmt_axis_tick(tick), size=11, fill=SVG_MUTED, anchor="end", baseline="middle"))
    for tick in xticks:
        tx = x_at(tick)
        body.append(svg_line(tx, plot_top, tx, plot_bottom, stroke=SVG_GRID, width=1))
        body.append(svg_text(tx, plot_bottom + 20, fmt_axis_tick(tick), size=11, fill=SVG_MUTED, anchor="middle"))
    body.append(svg_line(plot_left, plot_bottom, plot_right, plot_bottom, stroke=SVG_AXIS, width=1))
    body.append(svg_line(plot_left, plot_top, plot_left, plot_bottom, stroke=SVG_AXIS, width=1))
    body.append(
        svg_text(plot_left + plot_w / 2, height - 12, "Idle memory (MB)", size=12, fill=SVG_MUTED, anchor="middle")
    )
    body.append(
        f'<text x="18" y="{plot_top + plot_h / 2:.1f}" font-size="12" fill="{SVG_MUTED}" text-anchor="middle" '
        f'transform="rotate(-90 18 {plot_top + plot_h / 2:.1f})">Feature score</text>'
    )

    for item in items:
        px = x_at(item["idle"])
        py = y_at(item["score"])
        if item["high"] > item["score"] + 1e-9:
            hy = y_at(item["high"])
            body.append(svg_line(px, py, px, hy, stroke="#cbd5e1", width=3))
            body.append(
                f'<circle cx="{px:.1f}" cy="{hy:.1f}" r="3.2" fill="#ffffff" stroke="#94a3b8" stroke-width="1.5"/>'
            )
        body.append(
            f'<circle cx="{px:.1f}" cy="{py:.1f}" r="{6 if item["key"] == "nexql" else 5}" '
            f'fill="{item["color"]}" stroke="#ffffff" stroke-width="1.5"/>'
        )

    point_boxes = []
    for item in items:
        px = x_at(item["idle"])
        py = y_at(item["score"])
        point_boxes.append((px - 6, py - 6, px + 6, py + 6))
        if item["high"] > item["score"] + 1e-9:
            hy = y_at(item["high"])
            point_boxes.append((px - 5, hy - 5, px + 5, hy + 5))

    def make_box(px, py, text, anchor, size=12):
        w = est_text_width(text, size)
        h = size + 4
        if anchor == "start":
            x0, x1 = px, px + w
        elif anchor == "end":
            x0, x1 = px - w, px
        else:
            x0, x1 = px - w / 2, px + w / 2
        return (x0, py - h / 2, x1, py + h / 2)

    def overlaps(a, b, pad=3):
        return not (a[2] + pad < b[0] or b[2] + pad < a[0] or a[3] + pad < b[1] or b[3] + pad < a[1])

    label_items = sorted(items, key=lambda d: (-d["score"], d["name"]))
    placed_boxes = []
    for item in label_items:
        px = x_at(item["idle"])
        py = y_at(item["score"])
        high_y = y_at(item["high"]) if item["high"] > item["score"] + 1e-9 else py
        top_point_y = min(py, high_y)
        candidates = [
            (px + 10, py, "start"),
            (px + 10, top_point_y - 16, "start"),
            (px - 10, py, "end"),
            (px - 10, top_point_y - 16, "end"),
            (px, top_point_y - 18, "middle"),
            (px, py + 20, "middle"),
        ]
        chosen = None
        for cx, cy, anchor in candidates:
            box = make_box(cx, cy, item["label"], anchor)
            if box[0] < 8 or box[2] > width - 8 or box[1] < top - 8 or box[3] > height - 8:
                continue
            if any(overlaps(box, other) for other in placed_boxes):
                continue
            if any(overlaps(box, pbox, pad=1) for pbox in point_boxes):
                continue
            chosen = (cx, cy, anchor, box)
            break
        if chosen is None:
            cx, cy, anchor = candidates[0]
            chosen = (cx, cy, anchor, make_box(cx, cy, item["label"], anchor))
        cx, cy, anchor, box = chosen
        placed_boxes.append(box)
        body.append(
            svg_text(
                cx,
                cy,
                item["label"],
                size=12,
                anchor=anchor,
                baseline="middle",
                weight="600" if item["key"] == "nexql" else None,
            )
        )
    return svg_root(width, height, title, aria_label or title, body)


def build_public_charts(datasets, alts):
    return {
        "startup-ready.svg": svg_startup_bars(
            datasets["startup"], "ready_ms", "Startup ready time", "s", 2, 0.001, alts["startup-ready.svg"]
        ),
        "startup-idle.svg": svg_startup_bars(
            datasets["startup"], "idle_pss_mb", "Idle memory", "MB", 1, 1.0, alts["startup-idle.svg"]
        ),
        "ladder-peak.svg": svg_ladder_lines(
            datasets["ladder"], "peak_mb", "Peak memory vs rows loaded (MB)", "MB", 1, alts["ladder-peak.svg"]
        ),
        "ladder-time.svg": svg_ladder_lines(
            datasets["ladder"], "time_s", "Time to show the rows vs rows loaded (s)", "s", 2, alts["ladder-time.svg"]
        ),
        "features-vs-idle.svg": svg_feature_scatter(
            datasets["startup"], datasets["features"], alts["features-vs-idle.svg"]
        ),
    }


def compute_runs_rows(stress_tools, startup_rows):
    names = {row.get("key"): row.get("tool") or row.get("key") for row in startup_rows}
    order = [row.get("key") for row in startup_rows]
    for key in sorted(stress_tools):
        if key not in names:
            order.append(key)
            names[key] = stress_tools[key].get("name", key)
    rows = []
    for key in order:
        tool = stress_tools.get(key)
        if not tool:
            continue
        scenarios = tool.get("scenarios") or {}
        for scenario in RUN_SCENARIOS:
            runs = scenarios.get(scenario) or []
            for run_idx, run in enumerate(runs, 1):
                if scenario == "ladder":
                    steps = run.get("steps") or []
                    for step in steps:
                        ok = bool(step.get("ok"))
                        error = step.get("error") or ("" if ok else (run.get("error") or ""))
                        rows.append(
                            {
                                "tool": names.get(key, key),
                                "scenario": "ladder",
                                "run": str(run_idx),
                                "n": int_str(step.get("n")),
                                "ok": "true" if ok else "false",
                                "error": sanitize_public(error).replace("\r", " ").replace("\n", " ").strip(),
                                "time_s": fnum(step.get("total_time_s"), 3),
                                "cpu_s": fnum(step.get("cpu_seconds"), 3),
                                "peak_mb": fnum(step.get("peak_pss_mb"), 1),
                            }
                        )
                    continue
                ok = bool(run.get("ok"))
                error = run.get("error") or ""
                if scenario == "connect":
                    if isinstance(run.get("t_settled_ms"), (int, float)):
                        time_s = run["t_settled_ms"] / 1000.0
                    elif isinstance(run.get("duration_s"), (int, float)):
                        time_s = run["duration_s"]
                    else:
                        time_s = None
                else:
                    if isinstance(run.get("total_time_s"), (int, float)):
                        time_s = run["total_time_s"]
                    elif isinstance(run.get("duration_s"), (int, float)):
                        time_s = run["duration_s"]
                    else:
                        time_s = None
                rows.append(
                    {
                        "tool": names.get(key, key),
                        "scenario": scenario,
                        "run": str(run_idx),
                        "n": "",
                        "ok": "true" if ok else "false",
                        "error": sanitize_public(error).replace("\r", " ").replace("\n", " ").strip(),
                        "time_s": fnum(time_s, 3),
                        "cpu_s": fnum(run.get("cpu_seconds"), 3),
                        "peak_mb": fnum(run.get("peak_pss_mb"), 1),
                    }
                )
    return rows


def build_summary_table(datasets):
    startup = datasets["startup"]
    features = rows_by_key(datasets["features"])
    max_load = rows_by_key(datasets["max_load"])
    ladder_100k = _ladder_at(datasets["ladder"], 100000)
    scenarios = {(r.get("key"), r.get("scenario")): r for r in datasets["scenarios"]}

    ordered = sorted(
        startup,
        key=lambda r: (
            0 if r.get("key") == "nexql" else 1,
            to_float(r.get("ready_ms")) if to_float(r.get("ready_ms")) is not None else float("inf"),
            r.get("key") or "",
        ),
    )

    header = (
        "| Tool | Ready (s) | First window (ms) | Idle RAM (MB) | Idle CPU (%) | Install (MB) | "
        "Max rows loaded | Peak RAM at 100k rows (MB) | Time at 100k rows (s) | "
        "1M-row query, default settings: time (s) / rows received | Scroll CPU (s) | "
        "30-query burst CPU (s) | Feature score |"
    )
    separator = "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    directions = ["min", "min", "min", "min", "min", "max", "min", "min", None, "min", "min", "max"]
    prepared = []

    for row in ordered:
        key = row.get("key")
        ready_ms = to_float(row.get("ready_ms"))
        first_ms = to_float(row.get("first_window_ms"))
        idle_mb = to_float(row.get("idle_pss_mb"))
        idle_cpu = to_float(row.get("idle_cpu_pct"))
        install_mb = to_float(row.get("install_mb"))
        max_rows = to_float((max_load.get(key) or {}).get("max_rows"))
        peak_row = ladder_100k.get(key) or {}
        peak_mb = to_float(peak_row.get("peak_mb"))
        time_100k = to_float(peak_row.get("time_s"))
        shipped = scenarios.get((key, "shipped_1m")) or {}
        ship_time = to_float(shipped.get("time_s"))
        ship_rows = to_float(shipped.get("rows"))
        if ship_time is None and ship_rows is None:
            ship_text = "—"
        else:
            ship_text = (
                (fmt_thousands(ship_time, 2) if ship_time is not None else "—")
                + " / "
                + (fmt_int_thousands(ship_rows) if ship_rows is not None else "—")
            )
        scroll_cpu = to_float((scenarios.get((key, "scroll")) or {}).get("cpu_s"))
        burst_cpu = to_float((scenarios.get((key, "burst")) or {}).get("cpu_s"))
        feature_score = to_float((features.get(key) or {}).get("score"))

        cells = [
            (fmt_thousands(ready_ms / 1000.0, 2) if ready_ms is not None else "—", ready_ms / 1000.0 if ready_ms is not None else None),
            (fmt_int_thousands(first_ms) if first_ms is not None else "—", first_ms),
            (fmt_thousands(idle_mb, 1) if idle_mb is not None else "—", idle_mb),
            (fmt_thousands(idle_cpu, 2) if idle_cpu is not None else "—", idle_cpu),
            (fmt_thousands(install_mb, 1) if install_mb is not None else "—", install_mb),
            (fmt_int_thousands(max_rows) if max_rows is not None else "—", max_rows),
            (fmt_thousands(peak_mb, 1) if peak_mb is not None else "—", peak_mb),
            (fmt_thousands(time_100k, 2) if time_100k is not None else "—", time_100k),
            (ship_text, ship_time),
            (fmt_thousands(scroll_cpu, 2) if scroll_cpu is not None else "—", scroll_cpu),
            (fmt_thousands(burst_cpu, 2) if burst_cpu is not None else "—", burst_cpu),
            (fmt_thousands(feature_score, 1) if feature_score is not None else "—", feature_score),
        ]
        tool = tool_markdown_link(key, row.get("tool") or key, row.get("version"))
        prepared.append((tool, cells))

    best_row = {}
    for col, direction in enumerate(directions):
        if direction is None:
            continue
        candidates = [(i, item[1][col][1]) for i, item in enumerate(prepared) if item[1][col][1] is not None]
        if not candidates:
            continue
        best_val = max(v for _, v in candidates) if direction == "max" else min(v for _, v in candidates)
        for idx, val in candidates:
            if abs(val - best_val) <= 1e-9:
                # Ties are all bold.
                best_row.setdefault(col, set()).add(idx)

    lines = [header, separator]
    for i, (tool, cells) in enumerate(prepared):
        rendered = [tool]
        for col, (text, _num) in enumerate(cells):
            rendered.append(f"**{text}**" if i in best_row.get(col, ()) else text)
        lines.append("| " + " | ".join(rendered) + " |")
    return "\n".join(lines)


def md_cell(value):
    return sanitize_public(value).replace("\r", " ").replace("\n", " ").replace("|", "\\|").strip()


def render_gaps_table(gaps_rows):
    lines = [
        "| Feature | Category | Rivals with it | Rivals |",
        "| --- | --- | ---: | --- |",
    ]
    if not gaps_rows:
        lines.append("| — | — | — | — |")
        return "\n".join(lines)
    for row in gaps_rows:
        lines.append(
            "| "
            + " | ".join(
                [
                    md_cell(row.get("feature", "")),
                    md_cell(row.get("category", "")),
                    md_cell(row.get("rivals_with_it", "")),
                    md_cell(row.get("rivals", "")),
                ]
            )
            + " |"
        )
    return "\n".join(lines)


def format_machine(machine):
    cpu_raw = (machine or {}).get("cpu") or "Intel(R) Core(TM) i5-9300H CPU @ 2.40GHz"
    cpu = re.sub(r"\((R|TM)\)", "", str(cpu_raw))
    cpu = re.sub(r"\s+CPU\s+@.*$", "", cpu)
    cpu = re.sub(r"\s+", " ", cpu).strip()
    cores = (machine or {}).get("cores", 8)
    ram = (machine or {}).get("ram_gb", 15.4)
    kernel = (machine or {}).get("kernel", "7.3.9-1-cachyos")
    os_family = "CachyOS Linux" if "cachyos" in str(kernel).lower() else ((machine or {}).get("os") or "Linux")
    try:
        cores_text = f"{int(cores)} threads"
    except (TypeError, ValueError):
        cores_text = f"{cores} threads"
    try:
        ram_text = f"{float(ram):g} GB"
    except (TypeError, ValueError):
        ram_text = f"{ram} GB"
    return (
        f"{cpu} ({cores_text}, {ram_text} RAM), {os_family} (kernel {kernel}), "
        "NVIDIA GTX 1660 Ti (not used by the headless displays)"
    )


def render_public_readme(datasets, machine, alts):
    startup = rows_by_key(datasets["startup"])
    nexql = startup.get("nexql") or {}
    nexql_version = nexql.get("version") or "0.2.3"
    summary_table = build_summary_table(datasets)
    gaps_rows = datasets["gaps"]
    gaps_table = render_gaps_table(gaps_rows)
    feature_by = rows_by_key(datasets["features"])
    ladder_10k = _ladder_at(datasets["ladder"], 10000)
    ladder_100k = _ladder_at(datasets["ladder"], 100000)
    dbgate_start = startup.get("dbgate") or {}
    nexql_start = startup.get("nexql") or {}
    dbgate_10k = to_float((ladder_10k.get("dbgate") or {}).get("peak_mb"))
    dbgate_100k = to_float((ladder_100k.get("dbgate") or {}).get("peak_mb"))
    ladder_1m = _ladder_at(datasets["ladder"], 1000000)
    dbgate_1m = to_float((ladder_1m.get("dbgate") or {}).get("peak_mb"))
    nexql_1m = to_float((ladder_1m.get("nexql") or {}).get("peak_mb"))
    dbgate_mem_note = ""
    if dbgate_10k is not None and dbgate_1m is not None:
        dbgate_mem_note = f" ({dbgate_10k:,.1f} MB at 10k rows, {dbgate_1m:,.1f} MB at 1M rows)"
        if nexql_1m is not None:
            dbgate_mem_note += f"; NexQL grows with the result and is close to DbGate at 1M rows ({nexql_1m:,.1f} MB)"
    nexql_feature = feature_by.get("nexql") or {}
    pgadmin_feature = feature_by.get("pgadmin4") or {}
    feature_tie = ""
    if nexql_feature and pgadmin_feature:
        feature_tie = (
            f" ({fmt_thousands(nexql_feature.get('score'), 1)} vs "
            f"{fmt_thousands(pgadmin_feature.get('score'), 1)}"
            f"–{fmt_thousands(pgadmin_feature.get('score_high'), 1)})"
        )
    first_window_pair = ""
    if dbgate_start and nexql_start:
        first_window_pair = (
            f" ({fmt_int_thousands(dbgate_start.get('first_window_ms'))} ms vs "
            f"{fmt_int_thousands(nexql_start.get('first_window_ms'))} ms)"
        )

    lines = [
        "# NexQL Desktop performance benchmark",
        "",
        f"Runs: 2026-12-21 (startup), 2026-12-22 (stress). NexQL Desktop {nexql_version} (see [NexQL version](#nexql-version)). "
        f"Machine: {format_machine(machine)}.",
        "",
        "## Summary",
        "",
        summary_table,
        "",
        "Medians: 5 warm runs (startup) / 3 runs (stress). Bold = lowest in each column (highest for max rows and feature score); the 1M-row column is not ranked because DBeaver fetches 200 rows by default and pgAdmin shows 1,000 per page. Feature score: 57 features taken from the rivals' own feature lists (yes = 1, partial = 0.5). Full data in `data/`.",
        "",
        "## Charts",
        "",
        f"![{alts['startup-ready.svg']}](charts/startup-ready.svg)",
        "",
        f"![{alts['startup-idle.svg']}](charts/startup-idle.svg)",
        "",
        f"![{alts['ladder-peak.svg']}](charts/ladder-peak.svg)",
        "",
        f"![{alts['ladder-time.svg']}](charts/ladder-time.svg)",
        "",
        f"![{alts['features-vs-idle.svg']}](charts/features-vs-idle.svg)",
        "",
        "## Where NexQL does not lead",
        "",
        f"- DbGate draws its first window about as fast as NexQL{first_window_pair}; NexQL leads only on a usable screen.",
        f"- DbGate's memory stays flat as rows grow{dbgate_mem_note}.",
        f"- Feature score is a near tie with pgAdmin 4{feature_tie}.",
        f"- NexQL lacks {len(gaps_rows)} features that at least one rival has:",
        "",
        gaps_table,
        "",
        "## How to read the stress numbers",
        "",
        "- The load test removes row limits in DBeaver (default 200 rows) and pgAdmin 4 (default 1,000 rows per page); the "
        "\"1M rows, default settings\" column shows defaults.",
        "- DBeaver measures every cell to size columns, freezing at large results.",
        "- Antares draws a blank grid while Page Down is held, so its scroll CPU understates the work.",
        "- Burst time includes the harness's clicking, so compare CPU.",
        "- Connect is not compared: the work differs. NexQL runs no schema queries when connecting, while the others load the schema.",
        "- A background app used about 7% CPU during the stress runs.",
        "- One machine, Linux only.",
        "",
        "## Method",
        "",
        "- Each app ran headless in its own gamescope display.",
        "- Memory is the summed PSS of the app's processes; CPU comes from its cgroup.",
        "- A hard 6 GB memory limit applied per app.",
        "- PostgreSQL 17 ran on localhost with a 1M-row table.",
        "- Rows were confirmed on the server with pg_stat_statements.",
        "- A run counts only if the result is on screen.",
        "- No app connects at startup.",
        "- \"Max rows loaded\" is the largest of 10k/50k/100k/250k/500k/1M that passed in most runs; "
        "a step fails on crash, the memory limit, >120 s, or >5 s of unresponsiveness.",
        "",
        "## Reproduce",
        "",
        "```bash",
        "python3 bench/fetch_apps.py          # download the pinned app versions",
        "python3 bench/bench.py pg seed       # start PostgreSQL 17 in podman and load the data",
        "python3 bench/bench.py run",
        "python3 bench/bench.py stress --runs 3",
        "python3 bench/dashboard.py publish --stress <raw.json files>",
        "```",
        "",
        "## NexQL version",
        "",
        f"Tested build: {nexql_version} plus the \"Connect at startup\" setting (default off), which is not yet released.",
        "",
    ]
    return "\n".join(lines)


def publish_outputs(phase1_path, stress_paths, features_path, out_dir):
    data_dir = os.path.join(out_dir, "data")
    charts_dir = os.path.join(out_dir, "charts")
    os.makedirs(data_dir, exist_ok=True)
    os.makedirs(charts_dir, exist_ok=True)
    datasets, _ladder_internal, stress_tools = build_datasets(phase1_path, stress_paths, features_path)
    public_datasets = {name: sanitize_rows(rows) for name, rows in datasets.items()}

    csv_specs = [
        ("startup.csv", STARTUP_FIELDS, public_datasets["startup"]),
        ("ladder.csv", LADDER_FIELDS, public_datasets["ladder"]),
        ("scenarios.csv", SCENARIO_FIELDS, public_datasets["scenarios"]),
        ("max_load.csv", MAX_LOAD_FIELDS, public_datasets["max_load"]),
        ("features.csv", FEATURES_FIELDS, public_datasets["features"]),
        ("gaps.csv", GAPS_FIELDS, public_datasets["gaps"]),
    ]
    for filename, fields, rows in csv_specs:
        write_csv(os.path.join(data_dir, filename), fields, rows)
    runs_rows = sanitize_rows(compute_runs_rows(stress_tools, datasets["startup"]))
    write_csv(os.path.join(data_dir, "runs.csv"), RUN_FIELDS, runs_rows)

    machine = {}
    if os.path.exists(phase1_path):
        machine = read_json(phase1_path).get("machine") or {}

    alts = {
        "startup-ready.svg": alt_startup_ready(public_datasets),
        "startup-idle.svg": alt_startup_idle(public_datasets),
        "ladder-peak.svg": alt_ladder_peak(public_datasets),
        "ladder-time.svg": alt_ladder_time(public_datasets),
        "features-vs-idle.svg": alt_feature_idle(public_datasets),
    }
    charts = build_public_charts(public_datasets, alts)
    for filename, svg in charts.items():
        with open(os.path.join(charts_dir, filename), "w", encoding="utf-8") as fh:
            fh.write(sanitize_public(svg))

    readme = sanitize_public(render_public_readme(public_datasets, machine, alts))
    with open(os.path.join(out_dir, "README.md"), "w", encoding="utf-8") as fh:
        fh.write(readme)
    return datasets, runs_rows, charts


# ---------------------------------------------------------------------------
# Self-test
# ---------------------------------------------------------------------------

class PageAudit(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.draw_stack = []
        self.draw_contents = {}
        self.data_draw_names = set()
        self.data_sources = set()
        self.tables = []
        self.ths = []

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if "data-draw" in attrs:
            name = attrs["data-draw"]
            self.data_draw_names.add(name)
            self.draw_stack.append({"tag": tag, "name": name, "parts": []})
        elif self.draw_stack:
            self.draw_stack[-1]["parts"].append("")
        if "data-source" in attrs:
            self.data_sources.add(attrs["data-source"])
        if tag == "table" and "data-source" in attrs:
            self.tables.append(attrs)
        if tag == "th" and "data-field" in attrs:
            self.ths.append(attrs["data-field"])

    def handle_startendtag(self, tag, attrs):
        self.handle_starttag(tag, attrs)

    def handle_data(self, data):
        if self.draw_stack:
            self.draw_stack[-1]["parts"].append(data)

    def handle_endtag(self, tag):
        if self.draw_stack and self.draw_stack[-1]["tag"] == tag:
            item = self.draw_stack.pop()
            self.draw_contents[item["name"]] = "".join(item["parts"]).strip()


def check_csv_headers(path, expected_fields):
    with open(path, "r", encoding="utf-8", newline="") as fh:
        reader = csv.DictReader(fh)
        assert reader.fieldnames == expected_fields, f"{path}: header {reader.fieldnames} != {expected_fields}"
        return list(reader)


def snapshot_tree(path):
    if not os.path.exists(path):
        return None
    entries = []
    for root, dirs, files in os.walk(path):
        dirs.sort()
        files.sort()
        for filename in files:
            full = os.path.join(root, filename)
            stat = os.stat(full)
            entries.append((os.path.relpath(full, path), stat.st_size, stat.st_mtime_ns))
    return entries


def check_public_outputs(pub_dir):
    readme_path = os.path.join(pub_dir, "README.md")
    assert os.path.exists(readme_path), "publish did not create README.md"
    with open(readme_path, "r", encoding="utf-8") as fh:
        readme = fh.read()

    charts_dir = os.path.join(pub_dir, "charts")
    assert os.path.isdir(charts_dir), "publish did not create charts/"
    svgs = sorted(name for name in os.listdir(charts_dir) if name.endswith(".svg"))
    assert len(svgs) >= 4, f"publish created only {len(svgs)} SVGs"
    for name in svgs:
        tree = ET.parse(os.path.join(charts_dir, name))
        root = tree.getroot()
        assert root.tag.endswith("svg"), f"{name}: root is not svg"
        assert "viewBox" in root.attrib, f"{name}: missing viewBox"
        assert "width" not in root.attrib and "height" not in root.attrib, f"{name}: fixed pixel size"

    data_dir = os.path.join(pub_dir, "data")
    assert os.path.isdir(data_dir), "publish did not create data/"
    csv_names = sorted(name for name in os.listdir(data_dir) if name.endswith(".csv"))
    expected_csvs = {
        "startup.csv", "ladder.csv", "scenarios.csv", "max_load.csv",
        "features.csv", "gaps.csv", "runs.csv",
    }
    assert set(csv_names) == expected_csvs, f"publish CSVs: {csv_names}"
    runs_rows = check_csv_headers(os.path.join(data_dir, "runs.csv"), RUN_FIELDS)
    assert runs_rows, "runs.csv has no rows"

    # Links in README resolve to local files (external links and anchors skipped).
    for match in re.finditer(r"!?\[[^\]]*\]\(([^)]+)\)", readme):
        target = match.group(1).strip()
        if not target or target.startswith("#") or target.startswith("mailto:"):
            continue
        if re.match(r"^[a-z][a-z0-9+.-]*://", target, re.IGNORECASE):
            continue
        path = os.path.join(pub_dir, target.split("#", 1)[0])
        assert os.path.exists(path), f"README link does not resolve: {target}"

    for marker in (
        "# NexQL Desktop performance benchmark",
        "2026-12-21",
        "2026-12-22",
        "https://www.pgadmin.org",
        "https://dbeaver.io",
        "https://www.beekeeperstudio.io",
        "https://dbgate.org",
        "https://antares-sql.app",
        "pgAdmin 4 9.20",
        "DBeaver CE 26.3.1",
        "Beekeeper Studio CE 6.3.5",
        "DbGate CE 7.4.0",
        "Antares SQL 1.0.0",
        "NVIDIA GTX 1660 Ti (not used by the headless displays)",
        "## Where NexQL does not lead",
        "## How to read the stress numbers",
        "## Method",
        "## Reproduce",
        "## NexQL version",
    ):
        assert marker in readme, f"README missing {marker!r}"

    # Privacy and tone checks over every published file.
    for root, _dirs, files in os.walk(pub_dir):
        for filename in files:
            full = os.path.join(root, filename)
            with open(full, "r", encoding="utf-8", errors="ignore") as fh:
                text = fh.read()
            for forbidden in FORBIDDEN_OUTPUT_STRINGS:
                assert forbidden not in text, f"{filename} contains forbidden string {forbidden!r}"
            if filename.endswith(".md") or filename.endswith(".svg"):
                low = text.lower()
                for word in ("blazing", "best", "destroys"):
                    assert not re.search(r"\b" + word + r"\b", low), f"{filename} contains {word!r}"

    # Summary table: 6 tool rows, one bold value per metric column.
    lines = readme.splitlines()
    start = None
    for idx, line in enumerate(lines):
        if line.strip().startswith("| Tool |") and "Ready (s)" in line:
            start = idx
            break
    assert start is not None, "summary table not found"
    header = [cell.strip() for cell in lines[start].strip().strip("|").split("|")]
    ncols = len(header)
    assert ncols == 13, f"summary table has {ncols} columns"
    data_rows = []
    for line in lines[start + 2:]:
        if not line.strip().startswith("|"):
            break
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        if len(cells) == ncols:
            data_rows.append(cells)
    assert len(data_rows) == 6, f"summary table has {len(data_rows)} tool rows"
    for col in range(1, ncols):
        bold_cells = sum(1 for row in data_rows if "**" in row[col])
        # Column 9 (1M-row query with default settings) is deliberately unranked.
        if col == 9:
            assert bold_cells == 0, f"summary column {col} has {bold_cells} bold cells"
        else:
            assert bold_cells >= 1, f"summary column {col} has no bold cell"
        expected = bold_cells
        assert sum(row[col].count("**") for row in data_rows) == 2 * expected, (
            f"summary column {col} has malformed bold"
        )


def selftest():
    results_dir = os.path.join(BASE_DIR, "results")
    before_results = snapshot_tree(results_dir)
    tmp_root = tempfile.mkdtemp(prefix="nexql-dashboard-selftest-")
    try:
        out_dir = os.path.join(tmp_root, "dashboard")
        pub_dir = os.path.join(tmp_root, "public")
        datasets, ladder_internal, stress_tools = write_outputs(
            DEFAULT_PHASE1, DEFAULT_STRESS, DEFAULT_FEATURES, out_dir
        )
        print("selftest: built outputs in temporary directory")

        # 1. Phase 1 medians
        startup_rows = check_csv_headers(os.path.join(out_dir, "startup.csv"), STARTUP_FIELDS)
        by_key = {r["key"]: r for r in startup_rows}
        for key, (ready, pss, cpu, install) in EXPECTED_STARTUP.items():
            assert key in by_key, f"startup.csv missing {key}"
            row = by_key[key]
            for field, expected in (
                ("ready_ms", ready),
                ("idle_pss_mb", pss),
                ("idle_cpu_pct", cpu),
                ("install_mb", install),
            ):
                actual = float(row[field])
                assert abs(actual - expected) <= 0.1, (
                    f"startup {key} {field}: {actual} != {expected} (±0.1)"
                )
        assert float(by_key["nexql"]["first_window_ms"]) == 281.0
        assert float(by_key["dbgate"]["first_window_ms"]) == 277.0
        print("selftest: phase1 medians ok")

        # 2. Feature scores
        feature_rows = check_csv_headers(os.path.join(out_dir, "features.csv"), FEATURES_FIELDS)
        fby_key = {r["key"]: r for r in feature_rows}
        for key, (score, high) in EXPECTED_FEATURES.items():
            assert key in fby_key, f"features.csv missing {key}"
            row = fby_key[key]
            assert abs(float(row["score"]) - score) <= 0.1, f"feature score {key}: {row['score']} != {score}"
            assert abs(float(row["score_high"]) - high) <= 0.1, (
                f"feature score_high {key}: {row['score_high']} != {high}"
            )
        print("selftest: feature scores ok")

        # 3. Ladder rows for all 6 tools at 10000 and 100000
        ladder_rows = check_csv_headers(os.path.join(out_dir, "ladder.csv"), LADDER_FIELDS)
        by_key_n = {}
        for r in ladder_rows:
            by_key_n.setdefault(r["key"], set()).add(int(r["n"]))
        expected_keys = {"nexql", "pgadmin4", "dbeaver", "beekeeper", "dbgate", "antares"}
        assert expected_keys.issubset(set(by_key_n)), f"ladder missing tools: {expected_keys - set(by_key_n)}"
        for key in expected_keys:
            assert 10000 in by_key_n[key] and 100000 in by_key_n[key], (
                f"ladder {key} missing n=10000/100000: {sorted(by_key_n[key])}"
            )
        print("selftest: ladder rows ok")

        # 4. max_load synthetic: pass, pass, fail -> second n
        synthetic = [{
            "ok": True,
            "steps": [
                {"n": 10000, "ok": True, "error": None},
                {"n": 100000, "ok": True, "error": None},
                {"n": 1000000, "ok": False, "error": "synthetic limit"},
            ],
        }]
        max_rows, reason = compute_max_load(synthetic)
        assert max_rows == 100000, f"max_load synthetic: {max_rows} != 100000"
        assert reason == "At 1,000,000 rows: hit the 6 GB memory limit", f"max_load reason: {reason!r}"
        assert plain_reason(500000, ["unresponsive UI (>120 s)", "websocket closed"]) == (
            "At 500,000 rows: stopped responding for over 2 minutes (1 of 2 runs); "
            "hit the 6 GB memory limit (1 of 2 runs)"), "plain_reason counts"
        majority = [
            {"ok": True, "steps": [{"n": 10000, "ok": True, "error": None}]},
            {"ok": False, "steps": [{"n": 10000, "ok": False, "error": "boom"}]},
        ]
        max_rows2, reason2 = compute_max_load(majority)
        assert max_rows2 == 0 and reason2.startswith("At 10,000 rows: boom"), (max_rows2, reason2)
        print("selftest: max_load synthetic ok")

        # 5. index.html checks
        index_path = os.path.join(out_dir, "index.html")
        with open(index_path, "r", encoding="utf-8") as fh:
            html_text = fh.read()
        lines = html_text.splitlines()
        assert len(lines) >= 2, "index.html too short"
        assert lines[0].strip() == '<meta name="dash-one-writer">', f"first line: {lines[0]!r}"
        assert lines[1].strip() == '<meta name="dash-form" content="freeform">', f"second line: {lines[1]!r}"
        assert 'type="module"' not in html_text and "type='module'" not in html_text
        assert not re.search(r"<script\b[^>]*\bsrc\s*=", html_text, re.IGNORECASE), "script src found"
        assert not re.search(r"\son[a-z]+\s*=", html_text, re.IGNORECASE), "inline event attribute found"

        audit = PageAudit()
        audit.feed(html_text)
        assert not audit.draw_stack, "unclosed data-draw element"
        for name, content in audit.draw_contents.items():
            assert content in ("", "—"), f"data-draw {name} initial content is {content!r}"
        draw_calls = set(re.findall(r"dash\.draw\(\s*['\"]([^'\"]+)['\"]", html_text))
        assert draw_calls == audit.data_draw_names, (
            f"draw calls != data-draw names: missing draws {audit.data_draw_names - draw_calls}, "
            f"missing slots {draw_calls - audit.data_draw_names}"
        )
        calc_ids = set(re.findall(r"dash\.calc\(\s*['\"]([^'\"]+)['\"]", html_text))
        dataset_ids = {"startup", "ladder", "scenarios", "max_load", "features", "gaps"}
        allowed_sources = dataset_ids | calc_ids
        bad_sources = audit.data_sources - allowed_sources
        assert not bad_sources, f"unknown data-source ids: {sorted(bad_sources)}"
        assert calc_ids, "no calcs declared"
        for table in audit.tables:
            assert "data-row-key" in table, f"table missing data-row-key: {table}"
        assert audit.ths, "no table th data-field found"

        scripts = re.findall(r"<script\b([^>]*)>(.*?)</script\s*>", html_text, re.IGNORECASE | re.DOTALL)
        assert scripts, "no scripts found"
        tmp_paths = []
        try:
            for idx, (attrs, body) in enumerate(scripts):
                assert "src" not in attrs.lower(), "script src in index.html"
                fd, path = tempfile.mkstemp(suffix=f"-script{idx}.js")
                with os.fdopen(fd, "w", encoding="utf-8") as fh:
                    fh.write(body)
                tmp_paths.append(path)
                proc = subprocess.run(
                    ["node", "--check", path], capture_output=True, text=True
                )
                assert proc.returncode == 0, (
                    f"node --check failed for script {idx}: {proc.stderr.strip()}"
                )
        finally:
            for path in tmp_paths:
                try:
                    os.remove(path)
                except OSError:
                    pass
        assert os.path.exists(os.path.join(out_dir, "preview.html")), "preview.html missing"
        print(f"selftest: index.html checks ok ({len(scripts)} script(s) passed node --check)")

        # 6. Public publish checks into a temporary directory
        publish_outputs(DEFAULT_PHASE1, DEFAULT_STRESS, DEFAULT_FEATURES, pub_dir)
        check_public_outputs(pub_dir)
        print("selftest: publish checks ok")
    finally:
        shutil.rmtree(tmp_root, ignore_errors=True)

    after_results = snapshot_tree(results_dir)
    assert before_results == after_results, "selftest modified bench/results/"
    print("selftest: bench/results untouched")
    print("selftest: PASS")


def main(argv=None):
    parser = argparse.ArgumentParser(description="NexQL benchmark dashboard builder")
    sub = parser.add_subparsers(dest="command", required=True)

    build = sub.add_parser("build", help="write CSV datasets and index.html/preview.html")
    build.add_argument("--phase1", default=DEFAULT_PHASE1)
    build.add_argument("--stress", nargs="+", default=list(DEFAULT_STRESS))
    build.add_argument("--features", default=DEFAULT_FEATURES)
    build.add_argument("--out", default=OUT_DIR)

    publish = sub.add_parser("publish", help="write public README.md, SVG charts and CSV data")
    publish.add_argument("--phase1", default=DEFAULT_PHASE1)
    publish.add_argument("--stress", nargs="+", default=list(DEFAULT_STRESS))
    publish.add_argument("--features", default=DEFAULT_FEATURES)
    publish.add_argument("--out", default=os.path.join(BASE_DIR, "public"))

    sub.add_parser("selftest", help="build with defaults and run self-tests in a temporary directory")

    args = parser.parse_args(argv)
    if args.command == "build":
        datasets, _, _ = write_outputs(args.phase1, args.stress, args.features, args.out)
        print("wrote", args.out, "| rows:", ", ".join(f"{k}={len(v)}" for k, v in datasets.items()))
    elif args.command == "publish":
        datasets, runs_rows, charts = publish_outputs(args.phase1, args.stress, args.features, args.out)
        print(
            "published", args.out,
            "| charts:", len(charts),
            "| runs:", len(runs_rows),
            "| rows:", ", ".join(f"{k}={len(v)}" for k, v in datasets.items()),
        )
    elif args.command == "selftest":
        selftest()
    return 0


if __name__ == "__main__":
    sys.exit(main())
