#!/usr/bin/env python3
"""Score resource usage against available features (Phase 2).

Reads bench/features.json and a Phase 1 raw.json (medians over ok warm runs),
writes bench/FEATURE_USAGE.md. Stdlib only.

Usage:
    python3 bench/feature_usage.py [raw.json]
    python3 bench/feature_usage.py selftest
"""

from __future__ import annotations

import json
import statistics
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
DEFAULT_FEATURES = HERE / "features.json"
# The run to read; pass another raw.json as the first argument.
DEFAULT_RAW = HERE / "results" / "raw.json"
DEFAULT_OUT = HERE / "FEATURE_USAGE.md"

LEGAL_VALUES = {"yes", "partial", "paid", "planned", "no", "unknown"}
LEGAL_CATEGORIES = {"query", "data", "schema", "admin", "connection", "platform", "ai"}
HAVE_VALUES = {"yes", "partial"}
# A row is competitor-sourced if `from` names at least one non-NexQL tool.
COMPETITOR_TOKENS = (
    "pgadmin4",
    "pgadmin",
    "dbeaver",
    "beekeeper",
    "dbgate",
    "antares",
)
TOOL_LABELS = {
    "nexql": "NexQL Desktop",
    "pgadmin4": "pgAdmin 4",
    "dbeaver": "DBeaver CE",
    "beekeeper": "Beekeeper Studio CE",
    "dbgate": "DbGate CE",
    "antares": "Antares SQL",
}
BASE_SCORE = {"yes": 1.0, "partial": 0.5}


def score_value(value: str, partial: float = 0.5) -> float:
    if value == "yes":
        return 1.0
    if value == "partial":
        return partial
    return 0.0


def tool_score(feature: dict, tool: str, partial: float = 0.5) -> float:
    return score_value(feature["tools"][tool]["value"], partial)


def set_score(features: list[dict], tool: str, partial: float = 0.5) -> float:
    return sum(tool_score(f, tool, partial) for f in features)


def has_feature(feature: dict, tool: str) -> bool:
    return feature["tools"][tool]["value"] in HAVE_VALUES


def has_any_tool(feature: dict, tools: list[str], minimum: int = 1) -> bool:
    return sum(1 for t in tools if has_feature(feature, t)) >= minimum


def build_sets(doc: dict) -> dict[str, list[dict]]:
    feats = doc["features"]
    tools = doc["tools"]
    competitors = [t for t in tools if t != "nexql"]
    return {
        "all": list(feats),
        "shared2": [f for f in feats if has_any_tool(f, competitors + ["nexql"], 2)],
        "pg_only": [
            f
            for f in feats
            if f["category"] != "platform" and f["id"] != "multi-engine"
        ],
    }


def unknown_count(features: list[dict], tool: str) -> int:
    return sum(1 for f in features if f["tools"][tool]["value"] == "unknown")


def score_range(features: list[dict], tool: str) -> tuple[float, float]:
    base = set_score(features, tool)
    hi = base + unknown_count(features, tool)  # every unknown counted as 1
    return (base, hi)


def rank_tools(scores: dict[str, float], tool_order: list[str]) -> list[str]:
    order_index = {t: i for i, t in enumerate(tool_order)}
    return sorted(tool_order, key=lambda t: (-scores[t], order_index[t]))


def ranking_text(order: list[str]) -> str:
    return " > ".join(order)


def category_equal_scores(
    features: list[dict], tools: list[str], partial: float = 0.5
) -> dict[str, float]:
    cats: dict[str, list[dict]] = {}
    for f in features:
        cats.setdefault(f["category"], []).append(f)
    out = {}
    for t in tools:
        means = []
        for rows in cats.values():
            means.append(sum(tool_score(f, t, partial) for f in rows) / len(rows))
        out[t] = sum(means) / len(means) if means else 0.0
    return out


def median_over_ok_warm(tool: dict, field: str):
    runs = tool.get("modes", {}).get("warm", [])
    vals = [
        r[field]
        for r in runs
        if r.get("ok") is True and isinstance(r.get(field), (int, float))
    ]
    if not vals:
        return None, 0
    return statistics.median(vals), len(vals)


def load_metrics(raw: dict) -> dict[str, dict]:
    out = {}
    for key, tool in raw["tools"].items():
        install_mb = tool.get("install_bytes")
        install_mb = install_mb / (1024.0 * 1024.0) if install_mb else None
        idle, n_idle = median_over_ok_warm(tool, "idle_pss_mb")
        ready, n_ready = median_over_ok_warm(tool, "t_settled_ms")
        cpu, n_cpu = median_over_ok_warm(tool, "idle_cpu_pct")
        all_warm = len(tool.get("modes", {}).get("warm", []))
        ok_warm = sum(1 for r in tool.get("modes", {}).get("warm", []) if r.get("ok") is True)
        out[key] = {
            "name": tool.get("name", key),
            "version": tool.get("version", "?"),
            "install_mb": install_mb,
            "idle_mb": idle,
            "ready_ms": ready,
            "idle_cpu_pct": cpu,
            "runs_ok": ok_warm,
            "runs_total": all_warm,
            "n_idle": n_idle,
            "n_ready": n_ready,
            "n_cpu": n_cpu,
        }
    return out


def fmt_num(v, digits=1, dash="—"):
    if v is None:
        return dash
    return f"{v:.{digits}f}"


def per_feature(metric, score):
    if metric is None or score <= 0:
        return None
    return metric / score


def sensitivity_lines(doc: dict, sets: dict[str, list[dict]]) -> list[str]:
    tools = doc["tools"]
    lines = []
    base_scores = {k: {t: set_score(fs, t) for t in tools} for k, fs in sets.items()}
    base_rank = {k: rank_tools(base_scores[k], tools) for k in sets}
    # partial weight sensitivity
    for p in (0.25, 0.75):
        changes = []
        for k, fs in sets.items():
            scores = {t: set_score(fs, t, p) for t in tools}
            order = rank_tools(scores, tools)
            if order != base_rank[k]:
                changes.append(
                    f"`{k}`: {ranking_text(base_rank[k])} -> {ranking_text(order)}"
                )
        if changes:
            lines.append(
                f"- Partial at {p}: ranking changes — " + "; ".join(changes) + "."
            )
        else:
            lines.append(
                f"- Partial at {p}: no ranking change in any set (baseline order holds)."
            )
    # category-equal weighting
    changes = []
    for k, fs in sets.items():
        scores = category_equal_scores(fs, tools)
        order = rank_tools(scores, tools)
        if order != base_rank[k]:
            changes.append(
                f"`{k}`: {ranking_text(base_rank[k])} -> {ranking_text(order)}"
            )
    if changes:
        lines.append(
            "- Category-equal weighting: ranking changes — " + "; ".join(changes) + "."
        )
    else:
        lines.append(
            "- Category-equal weighting: no ranking change in any set (baseline order holds)."
        )
    return lines


def validate_document(doc: dict) -> list[str]:
    errors = []
    tools = doc.get("tools")
    if not isinstance(tools, list) or len(tools) != 6:
        errors.append("features.json: top-level tools must list six tools")
        return errors
    if "nexql" not in tools:
        errors.append("features.json: nexql missing from tools")
    feats = doc.get("features")
    if not isinstance(feats, list):
        errors.append("features.json: features must be a list")
        return errors
    if not (45 <= len(feats) <= 60):
        errors.append(f"features.json: expected 45-60 rows, got {len(feats)}")
    seen = set()
    competitor_rows = 0
    for i, row in enumerate(feats):
        tag = row.get("id") or f"row {i}"
        for field in ("id", "name", "category", "from"):
            if not isinstance(row.get(field), str) or not row[field].strip():
                errors.append(f"{tag}: missing/empty {field}")
        if row.get("id") in seen:
            errors.append(f"{tag}: duplicate id")
        seen.add(row.get("id"))
        if row.get("category") not in LEGAL_CATEGORIES:
            errors.append(f"{tag}: illegal category {row.get('category')!r}")
        row_tools = row.get("tools")
        if not isinstance(row_tools, dict):
            errors.append(f"{tag}: tools must be an object")
            continue
        if set(row_tools.keys()) != set(tools):
            missing = set(tools) - set(row_tools.keys())
            extra = set(row_tools.keys()) - set(tools)
            errors.append(f"{tag}: tools keys mismatch missing={sorted(missing)} extra={sorted(extra)}")
        for t in tools:
            entry = row_tools.get(t)
            if not isinstance(entry, dict):
                errors.append(f"{tag}/{t}: missing entry")
                continue
            val = entry.get("value")
            if val not in LEGAL_VALUES:
                errors.append(f"{tag}/{t}: illegal value {val!r}")
            src = entry.get("source")
            if not isinstance(src, str) or not src.strip():
                errors.append(f"{tag}/{t}: missing source")
        frm = (row.get("from") or "").lower()
        if any(tok in frm for tok in COMPETITOR_TOKENS):
            competitor_rows += 1
    if feats:
        share = competitor_rows / len(feats)
        if share < 0.70:
            errors.append(
                f"features.json: competitor-sourced rows {competitor_rows}/{len(feats)} = {share:.1%} < 70%"
            )
    return errors


def render_markdown(doc: dict, raw: dict) -> str:
    tools = doc["tools"]
    feats = doc["features"]
    sets = build_sets(doc)
    metrics = load_metrics(raw)
    lines = []
    lines.append("# Feature score vs resource usage")
    lines.append("")
    lines.append(
        f"Generated from `bench/features.json` ({len(feats)} features) and Phase 1 "
        f"`raw.json` ({raw.get('timestamp', '?')}); medians over ok **warm** runs only "
        f"(run failures excluded)."
    )
    machine = raw.get("machine", {})
    lines.append("")
    lines.append(
        f"Machine: {machine.get('cpu', '?')} ({machine.get('cores', '?')} cores), "
        f"{machine.get('ram_gb', '?')} GB RAM, {machine.get('kernel', '?')}."
    )
    lines.append("")
    lines.append(
        "Scoring: `yes` = 1, `partial` = 0.5, all other values (`paid`, `planned`, `no`, `unknown`) = 0. "
        "Free editions only; `paid` counts as not available. "
        "`coverage %` = score / number of rows in the set (partial counts 0.5)."
    )
    lines.append("")
    lines.append(
        "Feature sets: **all** = every row; **2+ tools** = rows that at least 2 of the 6 tools "
        "have (`yes` or `partial`); **PostgreSQL-only** = all rows minus `platform` category "
        "and the `multi-engine` row."
    )
    lines.append("")
    lines.append(
        "**Per-feature numbers are a rough efficiency index** (metric divided by feature score), "
        "not a measured cost of each feature; a tool with more features divides the same launch/idle "
        "cost over more features. A dash means the score is 0."
    )
    lines.append("")
    lines.append("## Measured medians (ok warm runs only)")
    lines.append("")
    lines.append(
        "| Tool | Version | Install MB | Idle PSS MB | Ready ms | Idle CPU % | OK warm runs |"
    )
    lines.append("|---|---|---:|---:|---:|---:|---:|")
    for t in tools:
        m = metrics.get(t, {})
        lines.append(
            f"| {TOOL_LABELS.get(t, t)} | {m.get('version', '?')} | "
            f"{fmt_num(m.get('install_mb'))} | {fmt_num(m.get('idle_mb'))} | "
            f"{fmt_num(m.get('ready_ms'), 0)} | {fmt_num(m.get('idle_cpu_pct'), 2)} | "
            f"{m.get('runs_ok', 0)}/{m.get('runs_total', 0)} |"
        )
    lines.append("")
    set_titles = {
        "all": ("All rows", "all"),
        "shared2": ("Rows at least 2 tools have", "shared2"),
        "pg_only": ("PostgreSQL-only rows (no multi-engine, no platform rows)", "pg_only"),
    }
    for key in ("all", "shared2", "pg_only"):
        title, _ = set_titles[key]
        fs = sets[key]
        lines.append(f"## Set: {title} ({len(fs)} rows)")
        lines.append("")
        lines.append(
            "| Rank | Tool | Score | Coverage % | Score range (unknown 0..1) | "
            "Idle MB/feature* | Installed MB/feature* | Ready ms/feature* | Idle CPU %/feature* |"
        )
        lines.append("|---|---|---:|---:|---|---:|---:|---:|---:|")
        scores = {t: set_score(fs, t) for t in tools}
        order = rank_tools(scores, tools)
        rank = {t: i + 1 for i, t in enumerate(order)}
        for t in order:
            sc = scores[t]
            lo, hi = score_range(fs, t)
            m = metrics.get(t, {})
            cov = sc / len(fs) * 100 if fs else 0.0
            lines.append(
                f"| {rank[t]} | {TOOL_LABELS.get(t, t)} | {sc:.1f} | {cov:.1f}% | "
                f"{lo:.1f}–{hi:.1f} | "
                f"{fmt_num(per_feature(m.get('idle_mb'), sc), 1)} | "
                f"{fmt_num(per_feature(m.get('install_mb'), sc), 1)} | "
                f"{fmt_num(per_feature(m.get('ready_ms'), sc), 0)} | "
                f"{fmt_num(per_feature(m.get('idle_cpu_pct'), sc), 3)} |"
            )
        lines.append("")
        # range stability
        hi_scores = {t: score_range(fs, t)[1] for t in tools}
        hi_order = rank_tools(hi_scores, tools)
        if hi_order != order:
            lines.append(
                "Range check: ranking changes when all unknowns count as 1 — "
                f"{ranking_text(order)} (unknown=0) -> {ranking_text(hi_order)} (unknown=1)."
            )
        else:
            lines.append(
                "Range check: ranking is unchanged at both range endpoints "
                f"({ranking_text(order)})."
            )
        lines.append("")
    lines.append("## Ranking stability")
    lines.append("")
    lines.append("Baseline ranking (partial = 0.5, unknowns = 0):")
    lines.append("")
    for key in ("all", "shared2", "pg_only"):
        fs = sets[key]
        scores = {t: set_score(fs, t) for t in tools}
        lines.append(
            f"- `{key}`: {ranking_text(rank_tools(scores, tools))}"
        )
    lines.append("")
    lines.extend(sensitivity_lines(doc, sets))
    lines.append("")
    lines.append("## Unknown cells per tool")
    lines.append("")
    for t in tools:
        total_unknown = sum(1 for f in feats if f["tools"][t]["value"] == "unknown")
        lines.append(f"- {TOOL_LABELS.get(t, t)}: {total_unknown} of {len(feats)}")
    lines.append("")
    # gaps
    competitors = [t for t in tools if t != "nexql"]
    gaps = []
    for f in feats:
        if has_feature(f, "nexql"):
            continue
        holders = [t for t in competitors if has_feature(f, t)]
        if len(holders) >= 2:
            gaps.append((len(holders), f, holders))
    gaps.sort(key=lambda x: (-x[0], x[1]["name"].lower()))
    lines.append("## Features NexQL lacks that at least 2 competitors have")
    lines.append("")
    if gaps:
        lines.append("Ordered by how many competitors have them (`yes`/`partial`):")
        lines.append("")
        for count, f, holders in gaps:
            holder_names = ", ".join(TOOL_LABELS.get(h, h) for h in holders)
            nval = f["tools"]["nexql"]["value"]
            lines.append(
                f"- **{f['name']}** (`{f['id']}`, NexQL: `{nval}`) — {count}/5: {holder_names}"
            )
    else:
        lines.append("- None.")
    lines.append("")
    only = [
        f
        for f in feats
        if has_feature(f, "nexql")
        and not any(has_feature(f, t) for t in competitors)
    ]
    lines.append("## Features only NexQL has")
    lines.append("")
    if only:
        for f in only:
            lines.append(
                f"- **{f['name']}** (`{f['id']}`, NexQL: `{f['tools']['nexql']['value']}`)"
            )
    else:
        lines.append("- None.")
    lines.append("")
    # sensitivity scores table (optional compact)
    lines.append("## Sensitivity details (all rows)")
    lines.append("")
    all_fs = sets["all"]
    rows = []
    base = {t: set_score(all_fs, t, 0.5) for t in tools}
    p25 = {t: set_score(all_fs, t, 0.25) for t in tools}
    p75 = {t: set_score(all_fs, t, 0.75) for t in tools}
    cat = category_equal_scores(all_fs, tools)
    rows.append(
        "| Tool | Base (0.5) | Partial 0.25 | Partial 0.75 | Category-equal |"
    )
    rows.append("|---|---:|---:|---:|---:|")
    for t in rank_tools(base, tools):
        rows.append(
            f"| {TOOL_LABELS.get(t, t)} | {base[t]:.2f} | {p25[t]:.2f} | {p75[t]:.2f} | {cat[t]:.2f} |"
        )
    lines.extend(rows)
    lines.append("")
    return "\n".join(lines) + "\n"


def selftest() -> int:
    failures = []

    def check(cond, msg):
        if not cond:
            failures.append(msg)
        print(("PASS " if cond else "FAIL ") + msg)

    # 1. scoring
    check(score_value("yes") == 1.0, "scoring: yes = 1")
    check(score_value("partial") == 0.5, "scoring: partial = 0.5")
    for v in ("paid", "planned", "no", "unknown"):
        check(score_value(v) == 0.0, f"scoring: {v} = 0")
    check(score_value("partial", 0.25) == 0.25, "scoring: partial override works")

    # synthetic dataset
    def feat(fid, cat, values):
        return {
            "id": fid,
            "name": fid,
            "category": cat,
            "from": "dbeaver",
            "tools": {
                t: {"value": v, "source": "x"}
                for t, v in zip(["nexql", "pgadmin4", "dbeaver", "beekeeper", "dbgate", "antares"], values)
            },
        }

    synthetic = {
        "tools": ["nexql", "pgadmin4", "dbeaver", "beekeeper", "dbgate", "antares"],
        "features": [
            feat("f1", "query", ["yes", "yes", "no", "no", "no", "no"]),
            feat("f2", "query", ["partial", "no", "unknown", "no", "no", "no"]),
            feat("f3", "platform", ["yes", "unknown", "yes", "no", "no", "no"]),
            feat("f4", "schema", ["no", "yes", "yes", "unknown", "no", "no"]),
            {
                "id": "multi-engine",
                "name": "multi-engine",
                "category": "admin",
                "from": "nexql",
                "tools": {t: {"value": "yes", "source": "x"} for t in ["nexql", "pgadmin4", "dbeaver", "beekeeper", "dbgate", "antares"]},
            },
        ],
    }
    sets = build_sets(synthetic)
    check(len(sets["all"]) == 5, "sets: all has 5 rows")
    check(len(sets["pg_only"]) == 3, "sets: pg_only drops platform and multi-engine rows")
    check(
        all(t != "f3" and f["id"] != "multi-engine" for f in sets["pg_only"] for t in [f["id"]]),
        "sets: pg_only excludes platform + multi-engine",
    )
    check(len(sets["shared2"]) == 4, "sets: shared2 keeps rows at least 2 tools have")
    check(
        all(
            sum(1 for t in synthetic["tools"] if has_feature(f, t)) >= 2
            for f in sets["shared2"]
        ),
        "sets: every shared2 row has >= 2 tools with yes/partial",
    )

    # ranges and scoring on the PostgreSQL-only set (f1 query, f2 query, f4 schema)
    fs = sets["all"]
    lo, hi = score_range(fs, "pgadmin4")  # f1 yes, f2 no, f3 unknown, f4 yes, multi yes -> 3..4
    check(lo == 3.0 and hi == 4.0, "range: unknown counted as 0 and as 1")
    pg = sets["pg_only"]
    check(set_score(pg, "nexql") == 1.5, "score: sums yes=1 partial=0.5")
    check(set_score(pg, "nexql", 0.25) == 1.25, "sensitivity: partial weight 0.25")
    check(set_score(pg, "nexql", 0.75) == 1.75, "sensitivity: partial weight 0.75")
    cat_scores = category_equal_scores(pg, synthetic["tools"])
    check(abs(cat_scores["nexql"] - 0.375) < 1e-9, "sensitivity: category-equal average")

    # medians and failed runs excluded
    raw = {
        "tools": {
            "nexql": {
                "name": "NexQL Desktop",
                "version": "0.2.3",
                "install_bytes": 1048576,
                "modes": {
                    "warm": [
                        {"ok": True, "idle_pss_mb": 10.0, "t_settled_ms": 100.0, "idle_cpu_pct": 0.1},
                        {"ok": False, "idle_pss_mb": 999.0, "t_settled_ms": 999.0, "idle_cpu_pct": 9.0},
                        {"ok": True, "idle_pss_mb": 30.0, "t_settled_ms": 300.0, "idle_cpu_pct": 0.3},
                        {"ok": True, "idle_pss_mb": 20.0, "t_settled_ms": 200.0, "idle_cpu_pct": 0.2},
                    ]
                },
            }
        }
    }
    med = load_metrics(raw)["nexql"]
    check(med["idle_mb"] == 20.0, "medians: idle PSS median over ok warm runs (failed excluded)")
    check(med["ready_ms"] == 200.0, "medians: ready median over ok warm runs")
    check(med["idle_cpu_pct"] == 0.2, "medians: idle CPU median over ok warm runs")
    check(med["runs_ok"] == 3 and med["runs_total"] == 4, "medians: failure counter excludes failed runs")
    check(med["install_mb"] == 1.0, "medians: install MiB conversion")

    # ranking change detection helper
    order = rank_tools({"nexql": 2.0, "antares": 2.0, "dbgate": 1.0}, ["nexql", "antares", "dbgate"])
    check(order == ["nexql", "antares", "dbgate"], "ranking: ties broken by canonical tool order")

    # schema validation on the real features.json
    try:
        doc = json.loads(DEFAULT_FEATURES.read_text())
        errs = validate_document(doc)
        for e in errs:
            check(False, "schema: " + e)
        if not errs:
            check(True, "schema: features.json has all tools, legal values, sources, unique ids, 45-60 rows")
            comp = sum(
                1
                for f in doc["features"]
                if any(tok in f["from"].lower() for tok in COMPETITOR_TOKENS)
            )
            check(
                comp / len(doc["features"]) >= 0.70,
                f"schema: 70% competitor-sourced rows ({comp}/{len(doc['features'])})",
            )
    except Exception as e:  # noqa: BLE001
        check(False, f"schema: could not validate features.json ({e})")

    if failures:
        print(f"\n{len(failures)} selftest failure(s)")
        return 1
    print("\nAll selftests passed")
    return 0


def main(argv: list[str]) -> int:
    if len(argv) > 1 and argv[1] == "selftest":
        return selftest()
    raw_path = Path(argv[1]) if len(argv) > 1 else DEFAULT_RAW
    doc = json.loads(DEFAULT_FEATURES.read_text())
    errors = validate_document(doc)
    if errors:
        for e in errors:
            print("ERROR: " + e, file=sys.stderr)
        return 1
    raw = json.loads(raw_path.read_text())
    md = render_markdown(doc, raw)
    DEFAULT_OUT.write_text(md)
    print(f"Wrote {DEFAULT_OUT} ({len(md)} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
