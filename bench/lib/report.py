"""Build summary.md from raw.json (pure renderer + machine-info helper)."""

from __future__ import annotations

import os
import platform
import subprocess

from .metrics import median_min_max

METRIC_COLUMNS = [
    ("install_mb", "Install MB", 1),
    ("download_mb", "Download MB", 1),
    ("t_window_ms", "t_window ms", 0),
    ("t_settled_ms", "t_settled ms", 0),
    ("idle_pss_mb", "Idle PSS MB", 1),
    ("peak_pss_mb", "Peak PSS MB", 1),
    ("idle_cpu_pct", "Idle CPU %", 2),
    ("pg_backends", "PG backends", 0),
]


def _collect_values(runs: list[dict], key: str) -> list[float]:
    vals: list[float] = []
    for run in runs:
        if not run.get("ok"):
            continue
        v = run.get(key)
        if v is not None:
            vals.append(float(v))
    return vals


def _cell(vals: list[float], digits: int) -> str:
    if not vals:
        return "—"
    stat = median_min_max(vals)
    med = stat["median"]
    lo = stat["min"]
    hi = stat["max"]
    fmt = lambda x: f"{x:.{digits}f}" if digits else f"{int(round(x))}"
    if lo == hi:
        return fmt(med)
    return f"{fmt(med)} <sub>{fmt(lo)}–{fmt(hi)}</sub>"


def render_summary(raw: dict) -> str:
    lines: list[str] = []
    lines.append("# PostgreSQL GUI client benchmark — Phase 1")
    lines.append("")
    lines.append(f"- Generated: {raw.get('timestamp', '')}")
    lines.append(f"- Modes: {', '.join(raw.get('modes', []))}; warm runs per tool: {raw.get('warm_runs', 0)}")
    machine = raw.get("machine", {})
    lines.append(
        "- Machine: {cpu} ({cores} cores), {ram} GB RAM, {os} {kernel} ({arch}), GPU: {gpu}".format(
            cpu=machine.get("cpu", "unknown"),
            cores=machine.get("cores", "?"),
            ram=machine.get("ram_gb", "?"),
            os=machine.get("os", "Linux"),
            kernel=machine.get("kernel", "?"),
            arch=machine.get("arch", "?"),
            gpu=machine.get("gpu", "unknown"),
        )
    )
    lines.append("")
    lines.append("Values are median <sub>min–max</sub> across runs of that mode. `first` has 1 run; `warm` has N runs.")
    lines.append("")
    header = ["Tool", "Mode", "Version"] + [label for _, label, _ in METRIC_COLUMNS] + ["Status"]
    lines.append("| " + " | ".join(header) + " |")
    lines.append("|" + "|".join(["---"] * len(header)) + "|")
    for tool_key, tool in raw.get("tools", {}).items():
        name = tool.get("name", tool_key)
        version = tool.get("version", "")
        install_mb = tool.get("install_bytes", 0) / (1024 * 1024)
        download_mb = tool.get("download_bytes", 0) / (1024 * 1024)
        if tool.get("skipped"):
            reason = tool["skipped"].get("reason", "skipped")
            row = [
                str(name),
                "—",
                str(version),
                f"{install_mb:.1f}",
                f"{download_mb:.1f}",
            ] + ["—"] * len(METRIC_COLUMNS[2:]) + [f"skipped: {reason}"]
            lines.append("| " + " | ".join(row) + " |")
            continue
        for mode in raw.get("modes", ["first", "warm"]):
            runs = tool.get("modes", {}).get(mode, [])
            if not runs:
                continue
            ok_runs = [r for r in runs if r.get("ok")]
            cells = []
            for key, _label, digits in METRIC_COLUMNS:
                if key == "install_mb":
                    cells.append(f"{install_mb:.1f}")
                elif key == "download_mb":
                    cells.append(f"{download_mb:.1f}")
                else:
                    cells.append(_cell(_collect_values(runs, key), digits))
            errors = [r for r in runs if not r.get("ok")]
            if errors and ok_runs:
                status = (
                    f"ok ({len(ok_runs)}), failed ({len(errors)}: "
                    f"{errors[0].get('error', 'unknown')})"
                )
            elif errors:
                status = f"failed: {errors[0].get('error', 'unknown')}"
            else:
                status = f"ok ({len(ok_runs)} run{'s' if len(ok_runs) != 1 else ''})"
            row = [str(name), mode, str(version)] + cells + [status]
            lines.append("| " + " | ".join(row) + " |")
    lines.append("")
    lines.append("## Versions and settings")
    lines.append("")
    for tool_key, tool in raw.get("tools", {}).items():
        lines.append(
            f"- **{tool.get('name', tool_key)} {tool.get('version', '')}** — "
            f"default result fetch limit: {tool.get('default_result_fetch_limit', 'unknown')}"
        )
    lines.append("")
    lines.append("## Caveats")
    lines.append("")
    for caveat in raw.get("caveats", []):
        lines.append(f"- {caveat}")
    if not raw.get("caveats"):
        lines.append("- None recorded.")
    lines.append("")
    return "\n".join(lines)


def collect_machine_info() -> dict:
    cpu = "unknown"
    try:
        with open("/proc/cpuinfo", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                if line.lower().startswith("model name"):
                    cpu = line.split(":", 1)[1].strip()
                    break
    except OSError:
        pass
    ram_gb = 0.0
    try:
        with open("/proc/meminfo", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                if line.startswith("MemTotal:"):
                    kb = int(line.split()[1])
                    ram_gb = round(kb / (1024 * 1024), 1)
                    break
    except OSError:
        pass
    uname = platform.uname()
    gpu = _gpu_info()
    return {
        "cpu": cpu,
        "cores": os.cpu_count() or 0,
        "ram_gb": ram_gb,
        "kernel": uname.release,
        "os": uname.system,
        "arch": uname.machine,
        "gpu": gpu,
    }


def _gpu_info() -> str:
    names: list[str] = []
    try:
        for entry in sorted(os.listdir("/sys/class/drm")):
            if not entry.startswith("card") or "-" in entry:
                continue
            uevent = f"/sys/class/drm/{entry}/device/uevent"
            try:
                text = open(uevent, encoding="utf-8", errors="replace").read()
            except OSError:
                continue
            driver = ""
            pci = ""
            for line in text.splitlines():
                if line.startswith("DRIVER="):
                    driver = line.split("=", 1)[1]
                elif line.startswith("PCI_ID="):
                    pci = line.split("=", 1)[1]
            if driver or pci:
                names.append(f"{driver or 'gpu'} {pci}".strip())
    except OSError:
        pass
    if names:
        return ", ".join(dict.fromkeys(names))
    try:
        res = subprocess.run(
            ["lspci"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            text=True, timeout=5, check=False,
        )
        for line in res.stdout.splitlines():
            low = line.lower()
            if any(k in low for k in ("vga compatible", "3d controller", "display controller")):
                return line.split(": ", 1)[-1]
    except Exception:
        pass
    return "unknown"
