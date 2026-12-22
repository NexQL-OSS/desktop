"""Pure metric and /proc helpers for the NexQL benchmark harness (stdlib only)."""

from __future__ import annotations

import os
import re
from dataclasses import dataclass


def parse_smaps_pss(text: str) -> int:
    """Sum every ``Pss:`` line in smaps_rollup text, in kB.

    A normal rollup has one such line; summing also works for concatenated
    fixtures or smaps files.
    """
    total = 0
    for line in text.splitlines():
        if line.startswith("Pss:"):
            parts = line.split()
            if len(parts) >= 2 and parts[1].isdigit():
                total += int(parts[1])
    return total


@dataclass(frozen=True)
class PidStat:
    pid: int
    comm: str
    state: str
    ppid: int
    pgrp: int
    session: int
    utime: int
    stime: int

    @property
    def ticks(self) -> int:
        return self.utime + self.stime


def parse_proc_pid_stat(text: str) -> PidStat:
    """Parse /proc/<pid>/stat, handling comm names with spaces and parens."""
    text = text.strip()
    open_paren = text.index("(")
    close_paren = text.rindex(")")
    pid = int(text[:open_paren].strip())
    comm = text[open_paren + 1 : close_paren]
    fields = text[close_paren + 1 :].split()
    # fields[0] is field 3 (state); utime is field 14, stime field 15.
    state = fields[0]
    ppid = int(fields[1])
    pgrp = int(fields[2])
    session = int(fields[3])
    utime = int(fields[11])
    stime = int(fields[12])
    return PidStat(pid, comm, state, ppid, pgrp, session, utime, stime)


def parse_proc_stat_line(line: str) -> dict[str, int]:
    """Parse the aggregate ``cpu ...`` line of /proc/stat into named ticks."""
    parts = line.split()
    if not parts or parts[0] != "cpu":
        raise ValueError("not an aggregate /proc/stat cpu line")
    names = [
        "user",
        "nice",
        "system",
        "idle",
        "iowait",
        "irq",
        "softirq",
        "steal",
        "guest",
        "guest_nice",
    ]
    values = [int(v) for v in parts[1:]]
    out = {name: values[i] if i < len(values) else 0 for i, name in enumerate(names)}
    # guest time is already included in user/nice.
    out["busy"] = sum(out[n] for n in names[:8] if n not in ("idle", "iowait"))
    out["total"] = sum(out[n] for n in names[:8])
    return out


def _read_text(path: str) -> str | None:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as fh:
            return fh.read()
    except OSError:
        return None


def walk_process_tree(proc_root: str | os.PathLike[str], root_pid: int) -> list[int]:
    """All pids belonging to the app: root, its process group/session and descendants.

    Electron and the JVM fork helpers, sometimes into new sessions, so the
    result is the union of: pids reachable through /proc/<pid>/task/*/children,
    pids whose pgrp or session equals the root's pgrp/session, and recursively
    the same closure from every pid found. Missing pids (exited mid-walk) are
    skipped.
    """
    root = str(proc_root)
    entries: dict[int, PidStat] = {}
    try:
        names = os.listdir(root)
    except OSError:
        return []
    for name in names:
        if not name.isdigit():
            continue
        raw = _read_text(os.path.join(root, name, "stat"))
        if not raw:
            continue
        try:
            st = parse_proc_pid_stat(raw)
        except (ValueError, IndexError):
            continue
        entries[st.pid] = st
    if root_pid not in entries:
        return []
    root_stat = entries[root_pid]
    members: set[int] = {root_pid}
    for pid, st in entries.items():
        if st.pgrp == root_stat.pgrp or st.session == root_stat.session:
            members.add(pid)

    def children_of(pid: int) -> list[int]:
        task_dir = os.path.join(root, str(pid), "task")
        try:
            tids = os.listdir(task_dir)
        except OSError:
            return []
        kids: list[int] = []
        for tid in tids:
            raw = _read_text(os.path.join(task_dir, tid, "children"))
            if raw:
                for token in raw.split():
                    if token.isdigit():
                        kids.append(int(token))
        return kids

    changed = True
    while changed:
        changed = False
        for pid in list(members):
            for kid in children_of(pid):
                if kid in entries and kid not in members:
                    members.add(kid)
                    changed = True
    return sorted(members)


def settle_index(hashes: list[str], stable: int = 4) -> int | None:
    """Index of the first frame completing ``stable`` identical frames in a row."""
    if stable <= 0:
        raise ValueError("stable must be positive")
    run = 0
    prev = None
    for idx, digest in enumerate(hashes):
        if digest == prev:
            run += 1
        else:
            prev = digest
            run = 1
        if run >= stable:
            return idx
    return None


def median_min_max(values: list[float]) -> dict[str, float]:
    """Median (mean of middle pair for even counts), min and max."""
    if not values:
        raise ValueError("median_min_max needs at least one value")
    ordered = sorted(values)
    n = len(ordered)
    if n % 2:
        median = ordered[n // 2]
    else:
        median = (ordered[n // 2 - 1] + ordered[n // 2]) / 2
    return {"median": median, "min": ordered[0], "max": ordered[-1]}


def build_launch_env(
    nested_display: str,
    display_file_contents: str,
    home_dir: str,
    *,
    xdg_config: str | None = None,
    xdg_data: str | None = None,
    xdg_cache: str | None = None,
    xdg_state: str | None = None,
    xdg_runtime: str | None = None,
    extra: dict[str, str] | None = None,
) -> dict[str, str]:
    """Return the isolated environment for an app launch.

    Refuses to launch unless DISPLAY came from the gamescope wrapper's file
    and never carries WAYLAND_DISPLAY.
    """
    nested = display_file_contents.strip()
    if not nested:
        raise RuntimeError("gamescope did not report a DISPLAY")
    if nested_display != nested:
        raise RuntimeError(
            f"DISPLAY {nested_display!r} does not match gamescope file {nested!r}"
        )
    if nested.startswith(":"):
        # Nested Xwayland displays always use a display number.
        pass
    env = {
        "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "HOME": home_dir,
        "XDG_CONFIG_HOME": xdg_config or os.path.join(home_dir, ".config"),
        "XDG_DATA_HOME": xdg_data or os.path.join(home_dir, ".local", "share"),
        "XDG_CACHE_HOME": xdg_cache or os.path.join(home_dir, ".cache"),
        "XDG_STATE_HOME": xdg_state or os.path.join(home_dir, ".local", "state"),
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "USER": "bench",
        "LOGNAME": "bench",
        "DISPLAY": nested,
        "GDK_BACKEND": "x11",
        "ELECTRON_OZONE_PLATFORM_HINT": "x11",
        "WINIT_UNIX_BACKEND": "x11",
    }
    if xdg_runtime:
        env["XDG_RUNTIME_DIR"] = xdg_runtime
    if extra:
        env.update(extra)
    env.pop("WAYLAND_DISPLAY", None)
    if "WAYLAND_DISPLAY" in env:
        raise RuntimeError("launch env must not carry WAYLAND_DISPLAY")
    if env["DISPLAY"] != nested:
        raise RuntimeError("launch env DISPLAY is not the nested display")
    return env


def parse_du_lines(output: str) -> dict[str, int]:
    """Parse ``du -b -s`` / ``du -sk``-style single lines into bytes."""
    sizes: dict[str, int] = {}
    for line in output.splitlines():
        if not line.strip():
            continue
        parts = line.split("\t")
        if len(parts) == 2 and parts[0].strip().isdigit():
            sizes[parts[1]] = int(parts[0].strip())
    return sizes


UTF8_FRAME_RE = re.compile(rb"\x00+")


def pss_mb(kb: int) -> float:
    return kb / 1024.0
