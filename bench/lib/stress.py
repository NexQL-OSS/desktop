"""Phase 2 stress tests: memory-guarded UI driving, ladder, scroll and burst.

Launched via ``bench.py stress``.  Every app runs inside a systemd user scope
with MemoryMax; every scenario is verified from Postgres server-side state.
"""
from __future__ import annotations

import json
import math
import os
import re
import shutil
import signal
import subprocess
import sys
import threading
import time
import uuid
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path

BENCH_DIR = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(BENCH_DIR))

import pg  # noqa: E402
import tools as bench_tools  # noqa: E402
from lib import metrics, report  # noqa: E402

TMP_DIR = BENCH_DIR / ".tmp"
RESULTS_DIR = BENCH_DIR / "results"
LADDER_DEFAULT = [10000, 50000, 100000, 250000, 500000, 1000000]
STEP_TIMEOUT_S = 120.0
UNRESPONSIVE_S = 5.0
CPU_HZ = 5.0
PSS_HZ = 2.0
FRAME_W, FRAME_H = 480, 270
FRAME_INTERVAL_S = 0.25
STABLE_FRAMES = 4
FRAME_TOL = 0.0006


def utc_stamp() -> str:
    return datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")


def utc_iso() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="seconds")


# ---------------------------------------------------------------------------
# memory guard, cgroup parsing and systemd scope argv
# ---------------------------------------------------------------------------

_SIZE_RE = re.compile(r"^\s*(\d+(?:\.\d+)?)\s*([KMGTP]?)(?:i?B)?\s*$", re.I)


def parse_size(text: str) -> int:
    m = _SIZE_RE.match(str(text))
    if not m:
        raise ValueError(f"bad size {text!r}")
    val = float(m.group(1))
    unit = m.group(2).upper()
    mult = {"": 1, "K": 1024, "M": 1024**2, "G": 1024**3, "T": 1024**4, "P": 1024**5}[unit]
    return int(val * mult)


def format_limit(text: str) -> str:
    b = parse_size(text)
    if b >= 1024**3 and b % (1024**3) == 0:
        return f"{b // 1024**3} GB"
    if b >= 1024**2 and b % (1024**2) == 0:
        return f"{b // 1024**2} MB"
    if b >= 1024**2:
        return f"{b / 1024**3:.1f} GB" if b >= 1024**3 else f"{b / 1024**2:.1f} MB"
    return f"{b} bytes"


def mem_available_bytes() -> int:
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemAvailable:"):
                return int(line.split()[1]) * 1024
    except OSError:
        pass
    return 0


def check_mem_available(mem_limit: str) -> int:
    limit = parse_size(mem_limit)
    need = limit + 2 * 1024**3
    avail = mem_available_bytes()
    if avail < need:
        raise RuntimeError(
            f"MemAvailable {avail / 1024**3:.2f} GB is below required "
            f"{need / 1024**3:.2f} GB (MemoryMax {format_limit(mem_limit)} + 2 GB); stopping"
        )
    return avail


def scope_argv(unit: str, argv: list[str], mem_limit: str = "6G", cwd: str | None = None,
               env_overrides: dict[str, str] | None = None) -> list[str]:
    cmd = [
        "systemd-run", "--user", "--scope", "--quiet", "--collect",
        f"--unit={unit}", "-p", f"MemoryMax={mem_limit}", "-p", "MemorySwapMax=0",
    ]
    if cwd:
        cmd.append(f"--working-directory={cwd}")
    for k, v in (env_overrides or {}).items():
        cmd += ["-E", f"{k}={v}"]
    cmd += ["--", *argv]
    return cmd


# Electron asks systemd over the session bus to move itself into its own
# app-*.scope, which would escape MemoryMax and the memory accounting. A private
# bus with no services keeps every process in our scope.
PRIVATE_BUS_CONF = """<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=/tmp</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"""


def private_bus_argv(argv: list[str], conf: Path) -> list[str]:
    return ["dbus-run-session", f"--config-file={conf}", "--", *argv]


def escaped_pids(tree: list[int], unit: str, proc_root: str = "/proc") -> list[int]:
    """Pids of the app's tree that are not inside our scope."""
    out = []
    for pid in tree:
        try:
            cg = Path(f"{proc_root}/{pid}/cgroup").read_text()
        except OSError:
            continue
        if unit not in cg:
            out.append(pid)
    return out


def scope_env(env: dict[str, str]) -> dict[str, str]:
    """systemd-run --scope preserves the caller's environment; keep it intact."""
    return dict(env)


def parse_memory_events(text: str) -> dict[str, int]:
    out: dict[str, int] = {}
    for line in text.splitlines():
        parts = line.split()
        if len(parts) == 2 and parts[1].isdigit():
            out[parts[0]] = int(parts[1])
    return out


def parse_cpu_stat(text: str) -> dict[str, int]:
    out: dict[str, int] = {}
    for line in text.splitlines():
        parts = line.split()
        if len(parts) == 2 and parts[1].isdigit():
            out[parts[0]] = int(parts[1])
    return out


def cpu_seconds_delta(a: dict[str, int], b: dict[str, int]) -> float:
    return max(0, int(b.get("usage_usec", 0)) - int(a.get("usage_usec", 0))) / 1_000_000.0


def cpu_pct_between(usage_delta_usec: int, wall_seconds: float) -> float:
    if wall_seconds <= 0:
        return 0.0
    return usage_delta_usec / (wall_seconds * 1_000_000.0) * 100.0


def classify_step_failure(
    *,
    oom_kill: int = 0,
    limit_label: str = "6 GB",
    crashed: bool = False,
    dialog_title: str | None = None,
    timed_out: bool = False,
    rows_sent: int | None = None,
    expected_rows: int | None = None,
    unresponsive_s: float | None = None,
) -> str | None:
    """Classify a failed ladder step (None means passed)."""
    if oom_kill > 0:
        return f"hit the {limit_label} limit"
    if dialog_title:
        return f"error dialog: {dialog_title}"
    if crashed:
        return "crash"
    if timed_out:
        return f"timeout (>{STEP_TIMEOUT_S:.0f} s)"
    if expected_rows is not None and rows_sent is not None and rows_sent < expected_rows:
        return f"row cap (sent {int(rows_sent)} of {int(expected_rows)})"
    if unresponsive_s is not None and unresponsive_s > UNRESPONSIVE_S:
        return f"unresponsive UI ({unresponsive_s:.1f} s > {UNRESPONSIVE_S:.0f} s)"
    return None


def max_load_from_steps(steps: list[dict]) -> tuple[int, dict | None]:
    """Largest n that passed before the first failure; also return first failure."""
    best = 0
    for st in steps:
        if st.get("ok"):
            best = max(best, int(st.get("n", 0)))
        else:
            return best, st
    return best, None


def ladder_should_stop(steps: list[dict]) -> bool:
    return any(not st.get("ok") for st in steps)


# ---------------------------------------------------------------------------
# systemd user scope
# ---------------------------------------------------------------------------

def find_cgroup(unit: str) -> Path | None:
    uid = os.getuid()
    direct = Path(
        f"/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/{unit}.scope"
    )
    if direct.exists():
        return direct
    for root, dirs, _files in os.walk("/sys/fs/cgroup"):
        if f"{unit}.scope" in dirs:
            return Path(root) / f"{unit}.scope"
    return None


class Scope:
    def __init__(self, proc: subprocess.Popen, unit: str, cg: Path | None, log_handle, limit: str, argv: list[str]):
        self.proc = proc
        self.unit = unit
        self.cg = cg
        self.log_handle = log_handle
        self.limit = limit
        self.argv = argv
        self.last_state = {"usage_usec": 0, "oom_kill": 0, "pss_mb": 0.0, "pids": []}
        self.scope_gone = False
        self.max_oom_kill = 0
        self._watch_stop = threading.Event()
        self._watch = threading.Thread(target=self._watch_events, daemon=True)
        self._watch.start()

    def _watch_events(self) -> None:
        """Poll memory.events tightly so an OOM is seen before --collect removes the scope."""
        while not self._watch_stop.is_set():
            cg = self.cg
            if cg is not None and cg.exists():
                try:
                    ev = parse_memory_events((cg / "memory.events").read_text())
                    self.max_oom_kill = max(self.max_oom_kill, ev.get("oom_kill", 0))
                except OSError:
                    pass
            elif self.cg is not None:
                break
            else:
                cg2 = find_cgroup(self.unit)
                if cg2 is not None:
                    self.cg = cg2
            time.sleep(0.02)

    def refresh_cg(self) -> Path | None:
        if self.cg is not None and self.cg.exists():
            return self.cg
        if self.cg is None:
            self.cg = find_cgroup(self.unit)
        return self.cg

    def pids(self) -> list[int]:
        cg = self.refresh_cg()
        if cg is not None:
            try:
                text = (cg / "cgroup.procs").read_text()
                pids = [int(x) for x in text.split() if x.isdigit()]
                if pids:
                    return pids
            except OSError:
                pass
        # fallback: our process session/tree
        try:
            return sorted(harness_owned(self.proc.pid))
        except Exception:
            return []

    def read_state(self, with_pss: bool = True) -> dict:
        cg = self.refresh_cg()
        state = dict(self.last_state)
        if cg is not None and cg.exists():
            try:
                state["usage_usec"] = parse_cpu_stat((cg / "cpu.stat").read_text()).get("usage_usec", state["usage_usec"])
            except OSError:
                pass
            try:
                ev = parse_memory_events((cg / "memory.events").read_text())
                state["oom_kill"] = max(state["oom_kill"], ev.get("oom_kill", 0))
                state["memory_events"] = ev
                self.max_oom_kill = max(self.max_oom_kill, state["oom_kill"])
            except OSError:
                pass
            try:
                pids = [int(x) for x in (cg / "cgroup.procs").read_text().split() if x.isdigit()]
            except OSError:
                pids = []
            state["pids"] = pids
            if with_pss:
                pss = 0
                for pid in pids:
                    try:
                        raw = Path(f"/proc/{pid}/smaps_rollup").read_text(encoding="utf-8", errors="replace")
                        pss += metrics.parse_smaps_pss(raw)
                    except OSError:
                        pass
                state["pss_mb"] = pss / 1024.0
            self.last_state = dict(state)
        else:
            self.scope_gone = True
            state["pids"] = []
        return state

    def alive(self) -> bool:
        st = self.read_state(with_pss=False)
        return bool(st.get("pids")) or self.proc.poll() is None

    def pid_count(self) -> int:
        return len(self.read_state(with_pss=False).get("pids", []))

    def kill(self) -> None:
        self._watch_stop.set()
        # Read events before the scope can disappear.
        try:
            self.read_state(with_pss=False)
        except Exception:
            pass
        cg = self.refresh_cg()
        pids = set(self.pids())
        if cg is not None and cg.exists():
            for root, dirs, files in os.walk(cg):
                if "cgroup.procs" in files:
                    try:
                        pids.update(int(x) for x in (Path(root) / "cgroup.procs").read_text().split() if x.isdigit())
                    except OSError:
                        pass
        for pid in pids:
            try:
                os.kill(pid, signal.SIGTERM)
            except (ProcessLookupError, PermissionError):
                pass
        try:
            self.proc.wait(timeout=3)
        except Exception:
            pass
        for pid in pids:
            try:
                os.kill(pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
        try:
            if self.proc.poll() is None:
                os.killpg(self.proc.pid, signal.SIGTERM)
                time.sleep(0.2)
                os.killpg(self.proc.pid, signal.SIGKILL)
        except Exception:
            pass
        try:
            self.proc.wait(timeout=3)
        except Exception:
            pass
        # final sweep of the scope cgroup if it still exists
        cg = self.refresh_cg()
        if cg is not None and cg.exists():
            try:
                for tok in (cg / "cgroup.procs").read_text().split():
                    if tok.isdigit():
                        try:
                            os.kill(int(tok), signal.SIGKILL)
                        except (ProcessLookupError, PermissionError):
                            pass
            except OSError:
                pass
        if self.log_handle is not None:
            try:
                self.log_handle.close()
            except Exception:
                pass


def harness_owned(root_pid: int) -> set[int]:
    # local minimal process-group/session scan, avoids importing bench twice
    out = set()
    try:
        names = os.listdir("/proc")
    except OSError:
        return out
    for name in names:
        if not name.isdigit():
            continue
        try:
            st = metrics.parse_proc_pid_stat(Path(f"/proc/{name}/stat").read_text())
        except Exception:
            continue
        if st.pid == root_pid or st.pgrp == root_pid or st.session == root_pid:
            out.add(st.pid)
    return out


def launch_scope(unit: str, argv: list[str], env: dict[str, str], cwd: Path, log_path: Path, mem_limit: str) -> Scope:
    log_path.parent.mkdir(parents=True, exist_ok=True)
    log_handle = open(log_path, "w")
    # The systemd-run client needs the user bus socket in the host
    # XDG_RUNTIME_DIR; the app itself keeps its isolated XDG_RUNTIME_DIR via -E.
    uid = os.getuid()
    host_bus_runtime = f"/run/user/{uid}"
    app_runtime = env.get("XDG_RUNTIME_DIR")
    launch_env = dict(env)
    launch_env["XDG_RUNTIME_DIR"] = host_bus_runtime
    if Path(f"{host_bus_runtime}/bus").exists():
        launch_env.setdefault("DBUS_SESSION_BUS_ADDRESS", f"unix:path={host_bus_runtime}/bus")
    overrides = {"XDG_RUNTIME_DIR": app_runtime} if app_runtime else None
    bus_conf = log_path.parent / "private-bus.conf"
    bus_conf.write_text(PRIVATE_BUS_CONF)
    cmd = scope_argv(unit, private_bus_argv(argv, bus_conf.resolve()), mem_limit,
                     cwd=str(cwd), env_overrides=overrides)
    proc = subprocess.Popen(
        cmd,
        env=scope_env(launch_env),
        cwd=str(cwd),
        stdout=log_handle,
        stderr=subprocess.STDOUT,
        start_new_session=True,
        close_fds=True,
    )
    cg = None
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        cg = find_cgroup(unit)
        if cg is not None:
            try:
                if (cg / "cgroup.procs").read_text().strip():
                    break
            except OSError:
                pass
        if proc.poll() is not None:
            break
        time.sleep(0.05)
    return Scope(proc, unit, cg, log_handle, mem_limit, cmd)


# ---------------------------------------------------------------------------
# sampler (5 Hz CPU, 2 Hz PSS, cgroup cpu.stat + memory.events)
# ---------------------------------------------------------------------------

class Sampler:
    def __init__(self, scope: Scope):
        self.scope = scope
        self.samples: list[dict] = []
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._thread: threading.Thread | None = None
        self.base_usage = 0
        self.max_oom_kill = 0
        self.sampling_cost_ms = 0.0
        self.pss_sample_count = 0
        self.cpu_sample_count = 0
        self.t0 = 0.0
        self.peak_pss_mb = 0.0
        self.peak_cpu_pct = 0.0

    def start(self) -> None:
        self.t0 = time.monotonic()
        st = self.scope.read_state(with_pss=True)
        self.base_usage = st.get("usage_usec", 0)
        self.max_oom_kill = st.get("oom_kill", 0)
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def mark(self) -> dict:
        st = self.scope.read_state(with_pss=True)
        return {
            "mono": time.monotonic(),
            "usage_usec": st.get("usage_usec", 0),
            "pss_mb": st.get("pss_mb", 0.0),
            "oom_kill": st.get("oom_kill", 0),
        }

    def mark_nearest(self, mono: float) -> dict:
        """End mark from the sample nearest ``mono`` (for settled_mono windows)."""
        with self._lock:
            samples = list(self.samples)
        if not samples:
            return self.mark()
        best = min(samples, key=lambda s: abs(s["mono"] - mono))
        pss = best.get("pss_mb")
        if pss is None:
            pss_samples = [s for s in samples if s.get("pss_mb") is not None]
            if pss_samples:
                pss = min(pss_samples, key=lambda s: abs(s["mono"] - mono)).get("pss_mb", 0.0)
            else:
                pss = self.scope.last_state.get("pss_mb", 0.0)
        return {
            "mono": mono,
            "sample_mono": best["mono"],
            "usage_usec": best.get("usage_usec", 0),
            "pss_mb": pss or 0.0,
            "oom_kill": best.get("oom_kill", 0),
        }

    def _run(self) -> None:
        prev_usage = self.base_usage
        prev_t = self.t0
        next_pss = 0.0
        while not self._stop.is_set():
            tick = time.monotonic()
            with_pss = tick >= next_pss
            cost0 = time.monotonic()
            try:
                st = self.scope.read_state(with_pss=with_pss)
            except Exception:
                st = dict(self.scope.last_state)
            cost_ms = (time.monotonic() - cost0) * 1000.0
            now = time.monotonic()
            usage = st.get("usage_usec", prev_usage)
            cpu_pct = cpu_pct_between(max(0, usage - prev_usage), now - prev_t)
            prev_usage, prev_t = usage, now
            self.max_oom_kill = max(self.max_oom_kill, st.get("oom_kill", 0))
            pss_val = st.get("pss_mb", 0.0) if with_pss else None
            if with_pss:
                self.pss_sample_count += 1
                if pss_val is not None:
                    self.peak_pss_mb = max(self.peak_pss_mb, pss_val)
            self.cpu_sample_count += 1
            self.peak_cpu_pct = max(self.peak_cpu_pct, cpu_pct)
            with self._lock:
                self.sampling_cost_ms += cost_ms
                self.samples.append({
                    "t": round(now - self.t0, 3),
                    "mono": now,
                    "usage_usec": usage,
                    "cpu_pct": round(cpu_pct, 2),
                    "pss_mb": round(pss_val, 3) if pss_val is not None else None,
                    "oom_kill": st.get("oom_kill", 0),
                    "pids": len(st.get("pids", [])),
                })
            if with_pss:
                next_pss = tick + 1.0 / PSS_HZ
            next_tick = tick + 1.0 / CPU_HZ
            delay = next_tick - time.monotonic()
            if delay > 0:
                self._stop.wait(delay)

    def stop(self) -> None:
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=2)
        st = self.scope.read_state(with_pss=True)
        self.max_oom_kill = max(self.max_oom_kill, st.get("oom_kill", 0))
        # record final state for total CPU
        self.samples.append({
            "t": round(time.monotonic() - self.t0, 3),
            "mono": time.monotonic(),
            "usage_usec": st.get("usage_usec", 0),
            "cpu_pct": 0.0,
            "pss_mb": round(st.get("pss_mb", 0.0), 3),
            "oom_kill": st.get("oom_kill", 0),
            "pids": len(st.get("pids", [])),
        })
        self.peak_pss_mb = max(self.peak_pss_mb, st.get("pss_mb", 0.0))

    def summary(self) -> dict:
        last_usage = self.samples[-1]["usage_usec"] if self.samples else self.base_usage
        duration = max(0.0, (self.samples[-1]["mono"] - self.t0) if self.samples else 0.0)
        total_s = max(0, last_usage - self.base_usage) / 1_000_000.0
        return {
            "cpu_seconds": round(total_s, 3),
            "peak_cpu_pct": round(self.peak_cpu_pct, 2),
            "peak_pss_mb": round(self.peak_pss_mb, 1),
            "oom_kill": self.max_oom_kill,
            "sample_count": len(self.samples),
            "cpu_samples": self.cpu_sample_count,
            "pss_samples": self.pss_sample_count,
            "sampling_cost_ms": round(self.sampling_cost_ms, 1),
            "sampling_duty_pct": round(100.0 * self.sampling_cost_ms / (duration * 1000.0), 2) if duration > 0 else 0.0,
            "sampler_duration_s": round(duration, 2),
        }

    def window(self, start: dict, end: dict) -> dict:
        t0, t1 = start["mono"], end["mono"]
        with self._lock:
            sel = [s for s in self.samples if t0 <= s["mono"] <= t1]
        pss_vals = [s["pss_mb"] for s in sel if s.get("pss_mb") is not None]
        cpu_vals = [s["cpu_pct"] for s in sel]
        return {
            "cpu_seconds": round(max(0, end["usage_usec"] - start["usage_usec"]) / 1_000_000.0, 3),
            "peak_pss_mb": round(max(pss_vals + [start.get("pss_mb", 0.0), end.get("pss_mb", 0.0)]), 1),
            "peak_cpu_pct": round(max(cpu_vals) if cpu_vals else 0.0, 2),
            "end_pss_mb": round(end.get("pss_mb", 0.0), 1),
        }


# ---------------------------------------------------------------------------
# UI driver
# ---------------------------------------------------------------------------

class Ui:
    def __init__(self, tool, display: str, scope: Scope, run_dir: Path, launch_mono: float):
        self.tool = tool
        self.display = display
        self.env = {
            "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            "DISPLAY": display,
            "LANG": "C.UTF-8",
        }
        self.scope = scope
        self.run_dir = run_dir
        self.shot_dir = run_dir / "shots"
        self.shot_dir.mkdir(parents=True, exist_ok=True)
        self.launch_mono = launch_mono
        self.screenshot_count = 0
        self.frame_count = 0
        self.frame_cost_ms = 0.0
        self.tmp_frame = run_dir / "frame.png"
        self.cdp_port: int | None = None
        self.cdp = None
        self.exec_coords: tuple[float, float] | None = None
        self.settle_region = getattr(tool, "settle_region", None)
        self._pointer_xy: tuple[int, int] | None = None

    def target_window(self) -> dict | None:
        wins = harness_visible(self.env)
        if not wins:
            return None
        main = [w for w in wins if self.tool.main_title_regex and re.search(self.tool.main_title_regex, w["title"], re.I)]
        if main:
            # prefer a sufficiently large main window (pgAdmin splash guard)
            big = [w for w in main if w["w"] >= max(400, self.tool.min_window_width) and w["h"] >= 200]
            return (big or main)[-1]
        return wins[-1]

    def click_fraction(self, fx: float, fy: float, double: bool = False) -> bool:
        w = self.target_window()
        if not w:
            return False
        return self.click(w["w"] * fx, w["h"] * fy, double=double)

    def click(self, x: float, y: float, double: bool = False, button: int = 1) -> bool:
        w = self.target_window()
        if not w:
            return False
        # In the nested headless Xwayland, xdotool's root pointer coordinates
        # are offset by the focused window origin, so passing window-relative
        # x,y lands on the intended window pixel.
        ax, ay = int(x), int(y)
        repeat = "2" if double else "1"
        try:
            self._pointer_xy = (ax, ay)
            # No --sync: moving to the current pointer position never returns
            # a motion event; the sleep lets Xwayland process the move first.
            subprocess.run(
                ["xdotool", "mousemove", str(ax), str(ay), "sleep", "0.08",
                 "click", "--repeat", repeat, "--delay", "120", str(button)],
                env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                timeout=8, check=False,
            )
            return True
        except Exception:
            return False

    def key(self, keys: str, delay_ms: int = 0) -> None:
        try:
            subprocess.run(
                ["xdotool", "key"] + (["--delay", str(delay_ms)] if delay_ms else []) + [keys],
                env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                timeout=8, check=False,
            )
        except Exception:
            pass

    def key_repeat(self, key: str, count: int = 100) -> None:
        try:
            subprocess.run(["xdotool", "key", "--repeat", str(count), "--delay", "2", key],
                           env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                           timeout=30, check=False)
        except Exception:
            pass

    def key_down(self, key: str) -> None:
        try:
            subprocess.run(["xdotool", "keydown", key], env=self.env,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5, check=False)
        except Exception:
            pass

    def key_up(self, key: str) -> None:
        try:
            subprocess.run(["xdotool", "keyup", key], env=self.env,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5, check=False)
        except Exception:
            pass

    def type_text(self, text: str) -> None:
        # xdotool type loses Shift under this nested Xwayland/GPUI setup, so
        # emit every shifted '*' as the unshifted keypad KP_Multiply.
        parts = text.split("*")
        try:
            for i, part in enumerate(parts):
                if part:
                    subprocess.run(
                        ["xdotool", "type", "--delay", "2", "--", part],
                        env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                        timeout=max(10, min(60, len(part) // 20 + 5)), check=False,
                    )
                if i < len(parts) - 1:
                    self.key("KP_Multiply")
        except Exception:
            pass

    def paste(self, text: str) -> None:
        """Put text on the nested display's clipboard and press Ctrl+V."""
        try:
            subprocess.run(
                ["xclip", "-selection", "clipboard", "-loops", "1"],
                env=self.env, input=text.encode("utf-8"),
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5, check=False,
            )
            time.sleep(0.15)
            self.key("ctrl+v")
            time.sleep(0.15)
        except Exception:
            self.type_text(text)

    def screenshot(self, name: str) -> str | None:
        w = self.target_window()
        if not w:
            return None
        path = self.shot_dir / f"{name}.png"
        ok = harness_capture(self.env, w["id"], path)
        if not ok:
            return None
        self.screenshot_count += 1
        return str(path.relative_to(self.run_dir))

    def ocr_text(self, region: tuple[int, int, int, int] | None = None,
                 scale: int = 1) -> tuple[str, float]:
        """Capture the window (optionally cropped/upscaled) and OCR it."""
        w = self.target_window()
        if not w:
            return "", time.monotonic()
        path = self.run_dir / "ocr.png"
        if not harness_capture(self.env, w["id"], path):
            return "", time.monotonic()
        src = path
        if region is not None:
            x, y, cw, ch = region
            crop = self.run_dir / "ocr_crop.png"
            try:
                subprocess.run(
                    ["magick", str(path), "-crop", f"{cw}x{ch}+{x}+{y}", "+repage",
                     "-resize", f"{scale * 100}%", str(crop)],
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5, check=False,
                )
                if crop.exists():
                    src = crop
            except Exception:
                pass
        mono = time.monotonic()
        try:
            res = subprocess.run(
                ["tesseract", str(src), "stdout", "--psm", "6"],
                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                text=True, timeout=15, check=False,
            )
            return res.stdout or "", mono
        except Exception:
            return "", mono

    def frame_gray(self) -> bytes | None:
        w = self.target_window()
        if not w:
            return None
        if not harness_capture(self.env, w["id"], self.tmp_frame):
            return None
        cost0 = time.monotonic()
        args = ["magick", str(self.tmp_frame)]
        if self.settle_region:
            x, y, w, h = self.settle_region
            args += ["-crop", f"{w}x{h}+{x}+{y}", "+repage"]
        args += ["-resize", f"{FRAME_W}x{FRAME_H}!", "-colorspace", "Gray", "-depth", "8", "gray:-"]
        try:
            res = subprocess.run(
                args,
                env=self.env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                timeout=10, check=False,
            )
        except Exception:
            return None
        self.frame_cost_ms += (time.monotonic() - cost0) * 1000.0
        self.frame_count += 1
        if res.returncode != 0 or not res.stdout:
            return None
        return res.stdout

    def wait_settled(self, timeout: float = 60.0, interval: float = FRAME_INTERVAL_S,
                     stable: int = STABLE_FRAMES, tol: float = FRAME_TOL) -> dict:
        start = time.monotonic()
        prev: bytes | None = None
        prev_t = start
        stable_count = 0
        run_start = start
        frames = 0
        while time.monotonic() - start < timeout:
            tick = time.monotonic()
            if not self.scope.alive():
                if self.scope.max_oom_kill > 0:
                    return {"ok": False, "error": f"hit the {format_limit(self.scope.limit)} limit",
                            "frames": frames, "elapsed_s": time.monotonic() - start}
                return {"ok": False, "error": "crash", "frames": frames, "elapsed_s": time.monotonic() - start}
            cur = self.frame_gray()
            if cur is None:
                time.sleep(0.1)
                continue
            frames += 1
            if max(cur) - min(cur) <= 16:
                # blank pre-paint frame
                prev = None
                stable_count = 0
                time.sleep(0.1)
                continue
            if prev is not None:
                diff = frame_diff_fraction(prev, cur)
                if diff <= tol:
                    if stable_count == 0:
                        run_start = prev_t
                    stable_count += 1
                else:
                    stable_count = 0
                if stable_count >= stable - 1:
                    return {"ok": True, "settled_mono": run_start,
                            "t_settled_ms": (run_start - start) * 1000.0,
                            "frames": frames, "elapsed_s": time.monotonic() - start}
            prev, prev_t = cur, tick
            elapsed_tick = time.monotonic() - tick
            if elapsed_tick < interval:
                time.sleep(interval - elapsed_tick)
        return {"ok": False, "error": "timeout", "frames": frames, "elapsed_s": time.monotonic() - start}

    def probe_typing(self, click_xy: tuple[float, float] | None, timeout: float = UNRESPONSIVE_S) -> float:
        if click_xy is not None:
            self.click(*click_xy)
            time.sleep(0.05)
        before = self.frame_gray()
        t0 = time.monotonic()
        self.type_text("x")
        while time.monotonic() - t0 < timeout:
            cur = self.frame_gray()
            if before is not None and cur is not None:
                changed = sum(1 for a, b in zip(before[::2], cur[::2]) if abs(a - b) > 24)
                if changed >= 2:
                    elapsed = time.monotonic() - t0
                    self.key("BackSpace")
                    return elapsed
            time.sleep(0.05)
        self.key("BackSpace")
        return timeout + 0.1


def frame_diff_fraction(a: bytes, b: bytes) -> float:
    if not a or not b or len(a) != len(b):
        return 1.0
    step = 4
    aa, bb = a[::step], b[::step]
    diff = sum(1 for x, y in zip(aa, bb) if abs(x - y) > 24)
    return diff / max(1, len(aa))


def harness_visible(env):
    import bench as h
    return h.visible_windows(env)


def harness_capture(env, wid, path):
    import bench as h
    return h.capture_window(env, wid, path)


# ---------------------------------------------------------------------------
# server-side verification
# ---------------------------------------------------------------------------

def read_query_stats() -> dict:
    out = pg.psql_query(
        "SELECT "
        "COALESCE(sum(calls) FILTER (WHERE query ILIKE '%public.wide%' OR query ILIKE '%bench-s3-%'),0) || '|' || "
        "COALESCE(sum(calls) FILTER (WHERE query ~* '^[[:space:]]*FETCH'),0) || '|' || "
        "COALESCE(sum(rows),0) || '|' || "
        "COALESCE(sum(total_exec_time),0) "
        "FROM pg_stat_statements "
        "WHERE query ILIKE '%public.wide%' OR query ILIKE '%bench-s3-%' OR query ~* '^[[:space:]]*FETCH';"
    )
    parts = out.split("|")
    if len(parts) != 4:
        return {"calls": 0, "fetch_calls": 0, "rows": 0, "exec_ms": 0.0}
    cu, fc, rows, ms = parts
    return {
        "calls": int(float(cu)),
        "fetch_calls": int(float(fc)),
        "rows": int(float(rows)),
        "exec_ms": float(ms),
    }


def active_marker_count(marker: str) -> int:
    safe = marker.replace("'", "''")
    out = pg.psql_query(
        "SELECT count(*) FROM pg_stat_activity "
        "WHERE datname = 'bench' AND state = 'active' AND pid <> pg_backend_pid() "
        f"AND query LIKE '%{safe}%';"
    )
    return int(out or 0)


def catalog_query_count() -> int:
    out = pg.psql_query(
        "SELECT COALESCE(sum(calls),0) FROM pg_stat_statements "
        "WHERE query ILIKE '%pg_catalog%' OR query ILIKE '%information_schema%' "
        "OR query ILIKE '%pg_class%' OR query ILIKE '%pg_attribute%' "
        "OR query ILIKE '%pg_namespace%' OR query ILIKE '%pg_type%' "
        "OR query ILIKE '%pg_index%' OR query ILIKE '%pg_constraint%';"
    )
    try:
        return int(float(out))
    except ValueError:
        return 0


def wait_backend(timeout: float = 45.0) -> float | None:
    t0 = time.monotonic()
    while time.monotonic() - t0 < timeout:
        try:
            if pg.pg_backends() >= 1:
                return (time.monotonic() - t0) * 1000.0
        except Exception:
            pass
        time.sleep(0.2)
    return None


class PgPoller:
    """Persistent psql coprocess for ~1 ms server-side status polls."""

    def __init__(self):
        self.proc: subprocess.Popen | None = None
        self._start()

    def _start(self) -> None:
        self.close()
        self.proc = subprocess.Popen(
            ["podman", "exec", "-i", "nexql-bench-pg", "psql", "-X", "-q", "-A", "-t",
             "-d", "bench", "postgres"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            text=True, bufsize=1,
        )

    def query(self, sql: str) -> list[str]:
        if self.proc is None or self.proc.poll() is not None:
            self._start()
        assert self.proc is not None and self.proc.stdin is not None and self.proc.stdout is not None
        try:
            self.proc.stdin.write(sql.rstrip().rstrip(";") + ";\nSELECT '__BENCH_END__';\n")
            self.proc.stdin.flush()
            out: list[str] = []
            while True:
                line = self.proc.stdout.readline()
                if not line:
                    raise RuntimeError("pg poller closed")
                if line.strip() == "__BENCH_END__":
                    return out
                out.append(line.rstrip("\n"))
        except Exception:
            self._start()
            raise

    def poll(self, marker: str) -> dict:
        safe = marker.replace("'", "''")
        sql = (
            "SELECT COALESCE(sum(calls) FILTER (WHERE query ILIKE '%public.wide%' OR query ILIKE '%bench-s3-%'),0) || '|' || "
            "COALESCE(sum(calls) FILTER (WHERE query ~* '^[[:space:]]*FETCH'),0) || '|' || "
            "COALESCE(sum(rows),0) || '|' || COALESCE(sum(total_exec_time),0) || '|' || "
            "(SELECT count(*) FROM pg_stat_activity WHERE datname='bench' AND state='active' "
            f"AND pid<>pg_backend_pid() AND query LIKE '%{safe}%') "
            "FROM pg_stat_statements WHERE query ILIKE '%public.wide%' OR query ILIKE '%bench-s3-%' OR query ~* '^[[:space:]]*FETCH'"
        )
        t0 = time.monotonic()
        out = self.query(sql)
        cost_ms = (time.monotonic() - t0) * 1000.0
        line = out[0] if out else "0|0|0|0|0"
        parts = line.split("|")
        while len(parts) < 5:
            parts.append("0")
        return {
            "calls": int(float(parts[0] or 0)),
            "fetch_calls": int(float(parts[1] or 0)),
            "rows": int(float(parts[2] or 0)),
            "exec_ms": float(parts[3] or 0),
            "active": int(float(parts[4] or 0)),
            "poll_ms": cost_ms,
        }

    def close(self) -> None:
        if self.proc is not None:
            try:
                self.proc.terminate()
                self.proc.wait(timeout=2)
            except Exception:
                try:
                    self.proc.kill()
                except Exception:
                    pass
            self.proc = None


def wait_query_done(marker: str, timeout: float, scope: Scope, idx: int | None = None,
                    poller: PgPoller | None = None, poll_interval: float = 0.02) -> dict:
    """Wait until pg_stat_statements shows our statement and no active marker.

    Returns {"ok", "timed_out", "crashed", "oom_kill", "rows", "calls", "server_ms",
    "poll_calls", "poll_cost_ms", "wait_wall_s"}.
    """
    t0 = time.monotonic()
    last = {"calls": 0, "fetch_calls": 0, "rows": 0, "exec_ms": 0.0, "active": 0}
    poll_calls = 0
    poll_cost_ms = 0.0
    while time.monotonic() - t0 < timeout:
        st = scope.read_state(with_pss=False)
        if st.get("oom_kill", 0) > 0:
            return {"ok": False, "oom_kill": st.get("oom_kill", 0), "timed_out": False, "crashed": False,
                    "poll_calls": poll_calls, "poll_cost_ms": poll_cost_ms,
                    "wait_wall_s": time.monotonic() - t0}
        if not scope.alive():
            return {"ok": False, "oom_kill": st.get("oom_kill", 0), "crashed": True, "timed_out": False,
                    "poll_calls": poll_calls, "poll_cost_ms": poll_cost_ms,
                    "wait_wall_s": time.monotonic() - t0}
        try:
            if poller is not None:
                last = poller.poll(marker)
                poll_calls += 1
                poll_cost_ms += last.get("poll_ms", 0.0)
            else:
                last = read_query_stats()
                last["active"] = active_marker_count(marker)
                poll_calls += 1
        except Exception:
            last = {"calls": 0, "fetch_calls": 0, "rows": 0, "exec_ms": 0.0, "active": 0}
        cond = last["calls"] >= 1 or last["fetch_calls"] >= 1
        if idx is not None:
            cond = last["calls"] >= idx or last["fetch_calls"] >= idx
        if cond and last.get("active", 0) == 0:
            return {"ok": True, "timed_out": False, "crashed": False, "oom_kill": st.get("oom_kill", 0),
                    "rows": last["rows"], "calls": last["calls"], "fetch_calls": last["fetch_calls"],
                    "server_ms": last["exec_ms"], "poll_calls": poll_calls,
                    "poll_cost_ms": round(poll_cost_ms, 2),
                    "wait_wall_s": round(time.monotonic() - t0, 3)}
        time.sleep(poll_interval)
    return {"ok": False, "timed_out": True, "crashed": False,
            "oom_kill": scope.read_state(with_pss=False).get("oom_kill", 0),
            "rows": last.get("rows", 0), "calls": last.get("calls", 0),
            "fetch_calls": last.get("fetch_calls", 0), "server_ms": last.get("exec_ms", 0.0),
            "poll_calls": poll_calls, "poll_cost_ms": round(poll_cost_ms, 2),
            "wait_wall_s": round(time.monotonic() - t0, 3)}


def wait_cpu_idle(scope: Scope, threshold_pct: float = 5.0, stable_s: float = 1.0,
                  timeout_s: float = 15.0) -> dict:
    t0 = time.monotonic()
    prev = scope.read_state(with_pss=False)
    prev_t = t0
    stable = 0.0
    last_pct = 0.0
    while time.monotonic() - t0 < timeout_s:
        time.sleep(0.1)
        cur = scope.read_state(with_pss=False)
        now = time.monotonic()
        pct = cpu_pct_between(max(0, cur.get("usage_usec", 0) - prev.get("usage_usec", 0)), now - prev_t)
        prev, prev_t = cur, now
        last_pct = pct
        if pct < threshold_pct:
            stable += 0.1
        else:
            stable = 0.0
        if stable >= stable_s:
            return {"ok": True, "waited_s": round(time.monotonic() - t0, 2),
                    "last_cpu_pct": round(pct, 2), "timed_out": False}
    return {"ok": False, "waited_s": round(time.monotonic() - t0, 2),
            "last_cpu_pct": round(last_pct, 2), "timed_out": True}


def prepare_statement(tool, ui, sampler: Sampler, scope: Scope, sql: str,
                      settle_timeout: float = 30.0) -> dict:
    """Prepare sql outside any measured window: type/API, close CDP, settle, idle."""
    start_mark = sampler.mark()
    t0 = time.monotonic()
    prep_error = None
    try:
        tool.prepare_sql(ui, sql)
    except Exception as exc:
        err = str(exc)
        if not err.startswith("prepare failed"):
            err = f"prepare failed: {err}"
        prep_error = err
    typed_done = time.monotonic()
    if prep_error is None:
        try:
            tool.close_cdp(ui)
        except Exception:
            pass
        settle = ui.wait_settled(timeout=settle_timeout)
        idle = wait_cpu_idle(scope)
    else:
        settle = {"ok": False, "error": prep_error, "elapsed_s": 0.0}
        idle = {"ok": False, "waited_s": 0.0, "timed_out": False}
    end_mark = sampler.mark()
    return {
        "prepare_s": round(typed_done - t0, 3),
        "prepare_total_s": round(time.monotonic() - t0, 3),
        "prepare_cpu_seconds": round(max(0, end_mark["usage_usec"] - start_mark["usage_usec"]) / 1_000_000.0, 3),
        "prepare_error": prep_error,
        "settle_ok": bool(settle.get("ok")),
        "settle_error": settle.get("error"),
        "settle_s": round(settle.get("elapsed_s", 0.0), 2),
        "idle": idle,
    }


def run_measured_action(tool, ui, sampler: Sampler, reset_fn, execute_fn,
                        wait_fn, settle_fn=None, reconnect: bool = True) -> dict:
    """Reset stats, mark, run one execute action + wait (+ optional settle).

    When settle reports ``settled_mono``, the measured window ends at that
    instant using the sampler sample nearest to it (never at the later moment
    when the settling detector finished confirming stability).
    """
    reset_fn()
    start = sampler.mark()
    t0 = time.monotonic()
    a0 = time.monotonic()
    execute_fn()
    action_ms = (time.monotonic() - a0) * 1000.0
    wait = wait_fn()
    settle = None
    if settle_fn is not None:
        settle = settle_fn(wait, time.monotonic() - t0)
    settle_anchor = None
    if isinstance(settle, dict) and settle.get("ok") and settle.get("settled_mono") is not None:
        settle_anchor = max(t0, float(settle["settled_mono"]))
    if settle_anchor is not None:
        end_mono = settle_anchor
        end = sampler.mark_nearest(end_mono)
    else:
        end_mono = time.monotonic()
        end = sampler.mark()
    total_s = max(0.0, end_mono - t0)
    win = sampler.window(start, end)
    if reconnect:
        try:
            tool.reconnect_cdp(ui)
        except Exception:
            pass
    return {
        "wait": wait,
        "settle": settle,
        "measured_s": round(total_s, 3),
        "settle_anchor_mono": settle_anchor,
        "execute_action_ms": round(action_ms, 2),
        "window": win,
    }


def blocking_dialog(tool, ui: Ui) -> str | None:
    if not tool.blocking_title_regex:
        return None
    for w in harness_visible(ui.env):
        title = w.get("title", "")
        if re.search(tool.blocking_title_regex, title, re.I):
            return title
    return None


# ---------------------------------------------------------------------------
# per-run app/session harness
# ---------------------------------------------------------------------------

class AppSession:
    def __init__(self, tool, results_root: Path, run_dir: Path, home: Path, mem_limit: str, limit_mode: str, run_idx: int):
        self.tool = tool
        self.results_root = results_root
        self.run_dir = run_dir
        self.home = home
        self.mem_limit = mem_limit
        self.limit_label = format_limit(mem_limit)
        self.limit_mode = limit_mode
        self.run_idx = run_idx
        self.unit = f"nexql-bench-{uuid.uuid4().hex[:10]}"
        self.display_sess = None
        self.scope: Scope | None = None
        self.sampler: Sampler | None = None
        self.ui: Ui | None = None
        self.launch_t0 = 0.0
        self.cdp_port: int | None = None
        self.poller: PgPoller | None = None

    def start(self) -> None:
        import bench as h
        check_mem_available(self.mem_limit)
        self.home.mkdir(parents=True, exist_ok=True)
        for sub in (".config", ".local/share", ".local/state", ".cache", "run", "tmp"):
            p = self.home / sub
            p.mkdir(parents=True, exist_ok=True)
        os.chmod(self.home / "run", 0o700)
        self.tool.preseed(self.home, "warm")
        cfg = getattr(self.tool, "configure_limits", None)
        if cfg:
            cfg(self.home, self.limit_mode == "uncapped")
        self.display_sess = h.start_display(self.run_dir)
        display_from_file = self.display_sess.display_file.read_text().strip()
        launch_env = metrics.build_launch_env(
            self.display_sess.display,
            display_from_file,
            str(self.home),
            xdg_config=str(self.home / ".config"),
            xdg_data=str(self.home / ".local/share"),
            xdg_cache=str(self.home / ".cache"),
            xdg_state=str(self.home / ".local/state"),
            xdg_runtime=str(self.home / "run"),
            extra=self.tool.env_extra(self.home, "warm"),
        )
        if launch_env.get("WAYLAND_DISPLAY") is not None:
            raise RuntimeError("launch env carries WAYLAND_DISPLAY")
        if launch_env.get("DISPLAY") != display_from_file:
            raise RuntimeError("launch env DISPLAY does not match gamescope file")
        if getattr(self.tool, "uses_cdp", False):
            from lib import cdp as cdp_mod
            self.cdp_port = cdp_mod.free_port()
        argv = self.tool.launch_argv(self.home, "warm", cdp_port=self.cdp_port)
        self.launch_t0 = time.monotonic()
        self.scope = launch_scope(self.unit, argv, launch_env, self.home,
                                  self.run_dir / "app.log", self.mem_limit)
        win = self._wait_window()
        if not win.get("ok"):
            raise RuntimeError(win.get("error", "no window"))
        self.ui = Ui(self.tool, self.display_sess.display, self.scope, self.run_dir, self.launch_t0)
        self.ui.cdp_port = self.cdp_port
        self.poller = PgPoller()
        settle = self.ui.wait_settled(timeout=60.0)
        if not settle.get("ok"):
            err = str(settle.get("error"))
            raise RuntimeError(err if err.startswith("hit the ") else f"initial settle failed: {err}")
        self.sampler = Sampler(self.scope)
        self.sampler.start()

    def _wait_window(self) -> dict:
        import bench as h
        env = h.xdotool_env(self.display_sess.display)
        deadline = self.launch_t0 + 45.0
        while time.monotonic() < deadline:
            st = self.scope.read_state(with_pss=False)
            if st.get("oom_kill", 0) > 0:
                return {"ok": False, "error": f"hit the {self.limit_label} limit"}
            if not self.scope.alive():
                if self.scope.max_oom_kill > 0:
                    return {"ok": False, "error": f"hit the {self.limit_label} limit"}
                return {"ok": False, "error": "crash before window"}
            wins = h.visible_windows(env)
            if wins:
                # use tool main regex / size if possible through dummy Ui target logic
                matching = [w for w in wins if self.tool.main_title_regex and
                            re.search(self.tool.main_title_regex, w["title"], re.I)]
                cand = [w for w in matching if w["w"] >= max(400, self.tool.min_window_width) and w["h"] >= 200]
                if cand or (wins and not matching):
                    return {"ok": True}
            time.sleep(0.05)
        return {"ok": False, "error": "no visible window within 45s"}

    def stop(self) -> dict:
        meta = {}
        if self.sampler is not None:
            try:
                self.sampler.stop()
                meta = self.sampler.summary()
            except Exception:
                pass
        if self.scope is not None:
            try:
                # final cgroup read while scope still exists
                st = self.scope.read_state(with_pss=True)
                meta["oom_kill"] = max(meta.get("oom_kill", 0), st.get("oom_kill", 0))
            except Exception:
                pass
            try:
                self.scope.kill()
            except Exception:
                pass
        if self.ui is not None:
            try:
                self.tool.close_cdp(self.ui)
            except Exception:
                pass
            meta["frame_cost_ms"] = round(self.ui.frame_cost_ms, 1)
            meta["frame_count"] = self.ui.frame_count
        if self.poller is not None:
            try:
                self.poller.close()
            except Exception:
                pass
        if self.display_sess is not None:
            try:
                import bench as h
                h.close_display(self.display_sess)
            except Exception:
                pass
        return meta

    def screenshot(self, name: str) -> str | None:
        return self.ui.screenshot(name) if self.ui else None


def prepare_profile(tool, base: Path) -> None:
    if base.exists():
        shutil.rmtree(base)
    base.mkdir(parents=True, exist_ok=True)
    for sub in (".config", ".local/share", ".local/state", ".cache", "run", "tmp"):
        p = base / sub
        p.mkdir(parents=True, exist_ok=True)
    os.chmod(base / "run", 0o700)
    tool.preseed(base, "warm")


def copy_profile(src: Path, dst: Path) -> None:
    import bench as h
    h.copy_profile(src, dst)


# ---------------------------------------------------------------------------
# scenarios
# ---------------------------------------------------------------------------

def _base_record(run_idx: int) -> dict:
    return {"run": run_idx, "ok": False, "error": None, "loadavg_before": list(os.getloadavg())}


def _server_error_from_wait(wait: dict, limit_label: str) -> str | None:
    if wait.get("oom_kill", 0) > 0:
        return f"hit the {limit_label} limit"
    if wait.get("crashed"):
        return "crash"
    if wait.get("timed_out"):
        if int(wait.get("calls", 0) or 0) == 0 and int(wait.get("fetch_calls", 0) or 0) == 0:
            return "harness: query never sent"
        return f"timeout (>{STEP_TIMEOUT_S:.0f} s)"
    return None


def _escape_error(sess: AppSession) -> str | None:
    out = escaped_pids(metrics.walk_process_tree("/proc", sess.scope.proc.pid), sess.scope.unit)
    return f"{len(out)} process(es) escaped the memory limit" if out else None


def _finalize_failure(sess: AppSession, rec: dict, err: str | None) -> dict:
    if err:
        rec["ok"] = False
        rec["error"] = err
    else:
        rec["ok"] = True
        rec["error"] = None
    return rec


def scenario_connect(tool, sess: AppSession, run_idx: int) -> dict:
    rec = _base_record(run_idx)
    # pg_stat_statements was reset immediately before the launch.
    # startup already happened in sess.start(); wait for window settled
    t_start = time.monotonic()
    tool.connect(sess.ui)
    t_conn = wait_backend(timeout=45.0)
    if t_conn is None:
        rec["error"] = blocking_dialog(tool, sess.ui) or "did not connect"
        sess.screenshot("connect_failed")
        return rec
    rec["t_connected_ms"] = round((time.monotonic() - sess.launch_t0) * 1000.0, 1)
    if esc := _escape_error(sess):
        rec["error"] = esc
        return rec
    settle = sess.ui.wait_settled(timeout=60.0)
    if not settle.get("ok"):
        rec["error"] = settle.get("error", "settle failed")
        return rec
    rec["t_settled_ms"] = round((settle["settled_mono"] - sess.launch_t0) * 1000.0, 1)
    sess.screenshot("connect")
    mark = sess.sampler.mark()
    summary = sess.sampler.summary()
    rec.update(summary)
    rec["pss_after_mb"] = round(mark["pss_mb"], 1)
    rec["catalog_queries"] = catalog_query_count()
    rec["duration_s"] = round(time.monotonic() - t_start, 2)
    wait_err = _server_error_from_wait({"oom_kill": summary.get("oom_kill", 0)}, sess.limit_label)
    dlg = blocking_dialog(tool, sess.ui)
    if dlg:
        wait_err = f"error dialog: {dlg}"
    return _finalize_failure(sess, rec, wait_err)


def _prepare_connected_editor(tool, sess: AppSession, rec: dict) -> bool:
    tool.connect(sess.ui)
    t_conn = wait_backend(timeout=45.0)
    if t_conn is None:
        dlg = blocking_dialog(tool, sess.ui)
        rec["error"] = f"error dialog: {dlg}" if dlg else "did not connect"
        sess.screenshot("connect_failed")
        return False
    if esc := _escape_error(sess):
        rec["error"] = esc
        return False
    settle = sess.ui.wait_settled(timeout=60.0)
    if not settle.get("ok"):
        rec["error"] = settle.get("error", "settle failed")
        return False
    sess.screenshot("connected")
    tool.open_editor(sess.ui)
    time.sleep(0.3)
    settle = sess.ui.wait_settled(timeout=30.0)
    if not settle.get("ok"):
        rec["error"] = settle.get("error", "editor settle failed")
        sess.screenshot("editor_failed")
        return False
    sess.screenshot("editor")
    return True


def _measure_query(tool, sess: AppSession, rec: dict, sql: str, marker: str,
                   expected_rows: int | None = None):
    """Prepare outside the measured window, then reset/mark/execute/wait/settle."""
    prep = prepare_statement(tool, sess.ui, sess.sampler, sess.scope, sql)
    rec["prepare"] = prep
    if prep.get("prepare_error"):
        return prep, None, prep["prepare_error"]
    if not prep.get("settle_ok"):
        return prep, None, f"editor settle failed: {prep.get('settle_error')}"
    def settle_fn(wait, elapsed):
        if not wait.get("ok"):
            return None
        remaining = max(1.0, STEP_TIMEOUT_S - elapsed)
        settle = sess.ui.wait_settled(timeout=remaining)
        expected = expected_rows
        if expected is None:
            expected = int(wait.get("rows", 0) or 0) or None
        if settle.get("ok") and expected is not None:
            ready = tool.wait_ready(sess.ui, expected, max(1.0, remaining - settle.get("elapsed_s", 0.0)))
            if ready is not None and ready.get("ok") and "status_done_mono" in ready:
                # App-reported completion: the later of still frame and status.
                settle["settled_mono"] = max(settle["settled_mono"], ready["status_done_mono"])
            elif ready is not None:
                settle = ready
        return settle
    res = run_measured_action(
        tool, sess.ui, sess.sampler, pg.pg_stat_reset,
        lambda: tool.execute(sess.ui),
        lambda: wait_query_done(marker, STEP_TIMEOUT_S, sess.scope, poller=sess.poller),
        settle_fn=settle_fn,
    )
    wait = res["wait"]
    err = _server_error_from_wait(wait, sess.limit_label)
    if err is None and res.get("settle") is not None and not res["settle"].get("ok"):
        st_err = res["settle"].get("error")
        err = f"timeout (>{STEP_TIMEOUT_S:.0f} s)" if st_err == "timeout" else str(st_err)
    return prep, res, err


def scenario_shipped_1m(tool, sess: AppSession, run_idx: int) -> dict:
    rec = _base_record(run_idx)
    if not _prepare_connected_editor(tool, sess, rec):
        return rec
    marker = f"bench-s3-shipped-1000000-r{run_idx}"
    sql = f"/* {marker} */ SELECT * FROM public.wide;"
    prep, res, err = _measure_query(tool, sess, rec, sql, marker, expected_rows=None)
    if err or res is None:
        rec["error"] = err or "prepare failed"
        sess.screenshot("shipped_failed")
        return rec
    wait = res["wait"]
    win = res["window"]
    rec.update({
        "total_time_s": res["measured_s"],
        "execute_action_ms": res["execute_action_ms"],
        "rows_sent": int(wait.get("rows", 0)),
        "server_time_ms": round(wait.get("server_ms", 0.0), 1),
        "harness_wait_s": wait.get("wait_wall_s"),
        "harness_poll_cost_ms": wait.get("poll_cost_ms"),
        "harness_poll_calls": wait.get("poll_calls"),
        **win,
    })
    rec["screenshot"] = sess.screenshot("shipped_1m")
    rec["catalog_queries"] = 0
    dlg = blocking_dialog(tool, sess.ui)
    if dlg:
        rec["error"] = f"error dialog: {dlg}"
        return rec
    return _finalize_failure(sess, rec, None)


def scenario_ladder(tool, sess: AppSession, run_idx: int, ladder_ns: list[int]) -> dict:
    rec = _base_record(run_idx)
    if not _prepare_connected_editor(tool, sess, rec):
        return rec
    steps: list[dict] = []
    stop = False
    for n in ladder_ns:
        step: dict = {"n": n, "ok": False, "error": None}
        if stop:
            break
        marker = f"bench-s3-{n}-r{run_idx}"
        sql = f"/* {marker} */ SELECT * FROM public.wide LIMIT {n};"
        try:
            prep, res, err = _measure_query(tool, sess, step, sql, marker, expected_rows=n)
        except Exception as exc:
            # Keep the steps that passed; a CDP call that waited 120 s on a
            # busy app is the app not responding.
            msg = str(exc)
            res, err = None, ("unresponsive UI (>120 s)" if "timed out" in msg else msg)
        if res is None:
            step["error"] = err or "prepare failed"
            step["rows_sent"] = 0
            step["pss_10s_after_mb"] = None
            steps.append(step)
            rec["steps"] = steps
            stop = True
            break
        wait = res["wait"]
        win = res["window"]
        rows_sent = int(wait.get("rows", 0))
        step.update({
            "rows_sent": rows_sent,
            "total_time_s": res["measured_s"],
            "execute_action_ms": res["execute_action_ms"],
            "server_time_ms": round(wait.get("server_ms", 0.0), 1),
            "harness_wait_s": wait.get("wait_wall_s"),
            "harness_poll_cost_ms": wait.get("poll_cost_ms"),
            "harness_poll_calls": wait.get("poll_calls"),
            "cpu_seconds": win["cpu_seconds"],
            "peak_cpu_pct": win["peak_cpu_pct"],
            "peak_pss_mb": win["peak_pss_mb"],
        })
        step["screenshot"] = sess.screenshot(f"ladder_{n}")
        dlg = blocking_dialog(tool, sess.ui)
        if err is None and dlg:
            err = f"error dialog: {dlg}"
        if err is None and rows_sent < n:
            if tool.key == "pgadmin4" and rows_sent > 0:
                step["paged_by_design"] = True
                step["paged_rows"] = rows_sent
            else:
                err = f"row cap (sent {rows_sent} of {n})"
        if err is None:
            probe = tool.probe_responsive(sess.ui) if hasattr(tool, "probe_responsive") else sess.ui.probe_typing(getattr(tool, "editor_probe_xy", None))
            step["responsive_s"] = round(probe, 2)
            if probe > UNRESPONSIVE_S:
                err = f"unresponsive UI ({probe:.1f} s > {UNRESPONSIVE_S:.0f} s)"
        if err is None:
            time.sleep(10.0)
            pss10 = sess.sampler.mark()["pss_mb"]
            step["pss_10s_after_mb"] = round(pss10, 1)
            step["ok"] = True
        else:
            step["error"] = err
            step["ok"] = False
            stop = True
            step["pss_10s_after_mb"] = None
        steps.append(step)
        rec["steps"] = steps
        if stop:
            break
    rec["steps"] = steps
    best, failure = max_load_from_steps(steps)
    if tool.key == "pgadmin4":
        paged = [s for s in steps if s.get("paged_by_design")]
        if paged:
            best = max(int(s.get("rows_sent", 0)) for s in steps if s.get("ok"))
            failure = paged[0]
            failure["error"] = f"paged by design (sent {failure.get('rows_sent')} of {failure.get('n')})"
    rec["max_load"] = best
    rec["ladder_failure"] = failure
    rec["duration_s"] = round(time.monotonic() - sess.launch_t0, 2)
    if best > 0:
        rec["ok"] = True
        rec["error"] = None
    else:
        rec["ok"] = False
        rec["error"] = failure.get("error") if failure else "no ladder steps ran"
    return rec


def scenario_scroll(tool, sess: AppSession, run_idx: int) -> dict:
    rec = _base_record(run_idx)
    if not _prepare_connected_editor(tool, sess, rec):
        return rec
    marker = f"bench-s3-scroll-100000-r{run_idx}"
    sql = f"/* {marker} */ SELECT * FROM public.wide LIMIT 100000;"
    prep, res, err = _measure_query(tool, sess, rec, sql, marker, expected_rows=100_000)
    if err or res is None:
        rec["error"] = err or "prepare failed"
        return rec
    wait = res["wait"]
    rec["rows_in_result"] = int(wait.get("rows", 0))
    rec["prepare_query_s"] = res["measured_s"]
    rec["execute_action_ms"] = res["execute_action_ms"]
    sess.screenshot("scroll_before")
    # Focus the result grid before Page Down (per-tool point inside result grid).
    fx, fy = getattr(tool, "scroll_focus_fraction", (0.55, 0.78))
    sess.ui.click_fraction(fx, fy)
    time.sleep(0.2)
    start = sess.sampler.mark()
    t0 = time.monotonic()
    first = sess.ui.frame_gray()
    prev = first
    frames = 1
    changed = 0
    sess.ui.key_down("Page_Down")
    try:
        while time.monotonic() - t0 < 10.0:
            # Some toolkits (SWT/DBeaver) do not act on XTEST autorepeat of a
            # held key; send an explicit Page_Down alongside the hold.
            if getattr(tool, "scroll_explicit_page_down", False):
                sess.ui.key("Page_Down")
            time.sleep(0.2)
            cur = sess.ui.frame_gray()
            if cur is None:
                break
            frames += 1
            if prev is not None and frame_diff_fraction(prev, cur) > FRAME_TOL:
                changed += 1
            prev = cur
    finally:
        sess.ui.key_up("Page_Down")
    last = prev if prev is not None else sess.ui.frame_gray()
    dur = time.monotonic() - t0
    end = sess.sampler.mark()
    win = sess.sampler.window(start, end)
    first_last = frame_diff_fraction(first, last) if first is not None and last is not None else 0.0
    rec.update({
        "duration_s": round(dur, 2),
        "cpu_pct": round(cpu_pct_between(max(0, end["usage_usec"] - start["usage_usec"]), dur), 2),
        "cpu_seconds": win["cpu_seconds"],
        "frames_captured": frames,
        "capture_hz_ceiling": round(frames / dur, 2) if dur > 0 else 0.0,
        "frames_changed_per_s": round(changed / dur, 2) if dur > 0 else 0.0,
        "first_last_diff": round(first_last, 5),
        "grid_moved": bool(first_last > FRAME_TOL),
    })
    rec["screenshot"] = sess.screenshot("scroll_after")
    dlg = blocking_dialog(tool, sess.ui)
    if dlg:
        rec["error"] = f"error dialog: {dlg}"
        return rec
    if sess.sampler.max_oom_kill > 0:
        rec["error"] = f"hit the {sess.limit_label} limit"
        return rec
    if not rec["grid_moved"]:
        rec["error"] = "grid did not move"
        return rec
    return _finalize_failure(sess, rec, None)


def scenario_burst(tool, sess: AppSession, run_idx: int) -> dict:
    rec = _base_record(run_idx)
    if not _prepare_connected_editor(tool, sess, rec):
        return rec
    marker = f"bench-s3-burst-1000-r{run_idx}"
    sql = f"/* {marker} */ SELECT * FROM public.wide LIMIT 1000;"
    prep = prepare_statement(tool, sess.ui, sess.sampler, sess.scope, sql)
    rec["prepare"] = prep
    if prep.get("prepare_error"):
        rec["error"] = prep["prepare_error"]
        rec["harness_error"] = True
        return rec
    if not prep.get("settle_ok"):
        rec["error"] = f"editor settle failed: {prep.get('settle_error')}"
        return rec
    pg.pg_stat_reset()
    pss_before = sess.sampler.mark()["pss_mb"]
    start = sess.sampler.mark()
    t0 = time.monotonic()
    n_queries = 30
    grace_s = getattr(tool, "burst_grace_s", 0.25)
    calls_done = 0
    presses = 0
    retries = 0
    action_ms_total = 0.0
    poll_calls_total = 0
    poll_cost_ms_total = 0.0
    harness_wait_total = 0.0

    def poll_once():
        nonlocal poll_calls_total, poll_cost_ms_total
        try:
            q = sess.poller.poll(marker)
        except Exception:
            q = {"calls": 0, "fetch_calls": 0, "rows": 0, "active": 0, "poll_ms": 0.0}
        poll_calls_total += 1
        poll_cost_ms_total += q.get("poll_ms", 0.0)
        return q

    def watch() -> str | None:
        st = sess.scope.read_state(with_pss=False)
        if st.get("oom_kill", 0) > 0:
            return f"hit the {sess.limit_label} limit"
        if not sess.scope.alive():
            return "crash"
        return None

    while calls_done < n_queries:
        err = watch()
        if err:
            rec["error"] = err
            rec["pss_before_mb"] = round(pss_before, 1)
            rec["queries_reached_server"] = calls_done
            rec["burst_presses"] = presses
            rec["burst_retries"] = retries
            return rec
        q = poll_once()
        calls_done = max(calls_done, int(q.get("calls", 0)), int(q.get("fetch_calls", 0)))
        if calls_done >= n_queries:
            break
        # Press Run; if no new pg_stat_statements call appears within 250 ms,
        # press again (max 30 s for this query). Each server call is counted once
        # by comparing against calls_done observed before the press.
        attempt_start = time.monotonic()
        first_press = True
        got_call = False
        while time.monotonic() - attempt_start < 30.0:
            err = watch()
            if err:
                rec["error"] = err
                rec["pss_before_mb"] = round(pss_before, 1)
                rec["queries_reached_server"] = calls_done
                rec["burst_presses"] = presses
                rec["burst_retries"] = retries
                return rec
            presses += 1
            if not first_press:
                retries += 1
            first_press = False
            a0 = time.monotonic()
            tool.execute(sess.ui)
            action_ms_total += (time.monotonic() - a0) * 1000.0
            wp0 = time.monotonic()
            while time.monotonic() - wp0 < grace_s:
                err = watch()
                if err:
                    rec["error"] = err
                    rec["pss_before_mb"] = round(pss_before, 1)
                    rec["queries_reached_server"] = calls_done
                    rec["burst_presses"] = presses
                    rec["burst_retries"] = retries
                    return rec
                q = poll_once()
                new = max(int(q.get("calls", 0)), int(q.get("fetch_calls", 0)))
                if new > calls_done:
                    calls_done = new
                    got_call = True
                    break
                time.sleep(0.02)
            if got_call:
                harness_wait_total += time.monotonic() - wp0
                # Wait for this marker query to finish on the server.
                done_deadline = time.monotonic() + 30.0
                while time.monotonic() < done_deadline:
                    err = watch()
                    if err:
                        rec["error"] = err
                        rec["queries_reached_server"] = calls_done
                        rec["burst_presses"] = presses
                        rec["burst_retries"] = retries
                        return rec
                    q = poll_once()
                    new = max(int(q.get("calls", 0)), int(q.get("fetch_calls", 0)))
                    if new > calls_done:
                        calls_done = new
                    if int(q.get("active", 0)) == 0:
                        break
                    time.sleep(0.02)
                break
            harness_wait_total += time.monotonic() - wp0
        if not got_call:
            rec["error"] = "harness: query never sent"
            rec["harness_error"] = True
            rec["pss_before_mb"] = round(pss_before, 1)
            rec["queries_reached_server"] = calls_done
            rec["burst_presses"] = presses
            rec["burst_retries"] = retries
            rec["screenshot"] = sess.screenshot("burst_failed")
            return rec

    settle = sess.ui.wait_settled(timeout=60.0)
    if not settle.get("ok"):
        rec["error"] = str(settle.get("error"))
        return rec
    settle_anchor = None
    if settle.get("ok") and settle.get("settled_mono") is not None:
        settle_anchor = max(t0, float(settle["settled_mono"]))
    if settle_anchor is not None:
        end_mono = settle_anchor
        end = sess.sampler.mark_nearest(end_mono)
        total_s = max(0.0, end_mono - t0)
    else:
        end = sess.sampler.mark()
        total_s = time.monotonic() - t0
    win = sess.sampler.window(start, end)
    try:
        tool.reconnect_cdp(sess.ui)
    except Exception:
        pass
    q = poll_once()
    rec.update({
        "total_time_s": round(total_s, 3),
        "cpu_seconds": win["cpu_seconds"],
        "pss_before_mb": round(pss_before, 1),
        "pss_after_mb": round(end.get("pss_mb", 0.0), 1),
        "memory_growth_mb": round(end.get("pss_mb", 0.0) - pss_before, 1),
        "queries_reached_server": calls_done,
        "rows_sent": int(q.get("rows", 0)),
        "peak_pss_mb": win["peak_pss_mb"],
        "harness_wait_s": round(harness_wait_total, 3),
        "harness_poll_calls": poll_calls_total,
        "harness_poll_cost_ms": round(poll_cost_ms_total, 2),
        "execute_action_ms_total": round(action_ms_total, 2),
        "execute_action_ms_mean": round(action_ms_total / max(1, presses), 2),
        "burst_presses": presses,
        "burst_retries": retries,
        "poll_interval_s": 0.02,
        "burst_first_press_grace_s": grace_s,
    })
    rec["screenshot"] = sess.screenshot("burst_after")
    dlg = blocking_dialog(tool, sess.ui)
    if dlg:
        rec["error"] = f"error dialog: {dlg}"
        return rec
    return _finalize_failure(sess, rec, None)


# ---------------------------------------------------------------------------
# runner + summary
# ---------------------------------------------------------------------------

def estimate_duration(selected: list[str], scenarios: list[str], runs: int, ladder_ns: list[int]) -> float:
    sec = 0.0
    per = {"connect": 18.0, "shipped_1m": 20.0, "ladder": 12.0 + len(ladder_ns) * 24.0,
           "scroll": 30.0, "burst": 45.0}
    for _k in selected:
        for s in scenarios:
            sec += per.get(s, 30.0) * max(1, runs)
    return sec / 60.0


def stress_caveats(mem_limit: str) -> list[str]:
    return [
        f"Every app runs inside a systemd user scope: systemd-run --user --scope --quiet --collect "
        f"--unit=nexql-bench-<unique> -p MemoryMax={mem_limit} -p MemorySwapMax=0; all app helpers "
        "(JVM, Python server, Electron children) inherit the scope cgroup.",
        "MemAvailable must be >= MemoryMax + 2 GB before each run. OOM detection reads the scope's "
        "memory.events oom_kill; a killed child/renderer is reported as 'hit the <limit> limit', not a crash.",
        "PSS is summed over the scope cgroup pids (smaps_rollup); CPU is cgroup cpu.stat usage_usec "
        "delta (total CPU seconds) and 5 Hz interval percentages of one core; PSS sampled at 2 Hz. "
        "Sampling cost is recorded per run.",
        "Per-run temp dirs/profiles live under bench/.tmp/ on disk and are removed after each run. "
        "Gamescope runs headless at 1920x1080; screenshots use maim + ImageMagick (no X11 delegate here).",
        "Done = server finished sending (pg_stat_statements rows/calls; cursor FETCH included) AND "
        "the window stopped changing (4 stable frames with blinking-cursor/timer tolerance).",
        "Row limits: shipped defaults are untouched; uncapped raises/removes the tool limit via its "
        "preseeded profile. Paged/server-cursor tools (pgAdmin/DBeaver) keep their design maximum; "
        "rows_sent is always the server-side pg_stat_statements rows value, never a paged UI row count.",
        "Scroll capture rate is limited to ~4 frames/s by maim+magick; frames_changed_per_s is a rough "
        "smoothness figure with that stated ceiling.",
        "NexQL Desktop is built with connect_at_startup default off (bench/apps/nexql/nexql-desktop); "
        "the driver clicks its Connect button and waits for a backend. Preparation (typing/SQL API, "
        "settle, CPU-idle wait) is outside the measured window; execute is one click/key. Burst "
        "records harness_wait_s, harness_poll_cost_ms (20 ms poll) and execute_action_ms so harness "
        "overhead can be separated from tool time.",
    ]


def summarize_values(values: list[float]) -> str:
    vals = [v for v in values if isinstance(v, (int, float)) and not (isinstance(v, float) and math.isnan(v))]
    if not vals:
        return "—"
    med = metrics.median_min_max(vals)["median"]
    lo, hi = min(vals), max(vals)
    def f(x):
        if abs(x - round(x)) < 1e-9:
            return str(int(round(x)))
        return f"{x:.2f}" if abs(x) < 10 else f"{x:.1f}"
    if len(vals) == 1:
        return f"**{f(med)}**"
    return f"**{f(med)}**<br><sub>{f(lo)}–{f(hi)}</sub>"


def render_stress_summary(raw: dict) -> str:
    lines: list[str] = ["# Phase 2 stress summary", ""]
    lines.append(f"- Timestamp: {raw.get('timestamp', '')}")
    lines.append(f"- Memory limit: {raw.get('mem_limit', '')} per app scope; runs per scenario: {raw.get('runs', 1)}")
    lines.append(f"- Ladder n values: {', '.join(str(x) for x in raw.get('ladder_ns', []))}")
    lines.append(f"- Load average at start: {raw.get('loadavg_start', [])}")
    machine = raw.get("machine", {})
    lines.append(f"- Machine: {machine.get('cpu', '?')} / {machine.get('cores', '?')} cores / "
                 f"{machine.get('ram_gb', '?')} GB RAM / {machine.get('kernel', '?')}")
    lines.append("")
    scenarios = ["connect", "shipped_1m", "ladder", "scroll", "burst"]
    for sc in scenarios:
        lines.append(f"## {sc}")
        lines.append("")
        if sc == "connect":
            lines.append("| Tool | Runs (ok/total) | t_connected ms | t_settled ms | catalog queries | CPU s | PSS after MB | Peak PSS MB |")
            lines.append("| --- | --- | --- | --- | --- | --- | --- | --- |")
            for key, tool in raw.get("tools", {}).items():
                runs = tool.get("scenarios", {}).get(sc, [])
                if not runs:
                    continue
                ok = [r for r in runs if r.get("ok")]
                lines.append(f"| {tool.get('name', key)} | {len(ok)}/{len(runs)} | "
                             f"{summarize_values([r.get('t_connected_ms', 0) for r in ok])} | "
                             f"{summarize_values([r.get('t_settled_ms', 0) for r in ok])} | "
                             f"{summarize_values([r.get('catalog_queries', 0) for r in ok])} | "
                             f"{summarize_values([r.get('cpu_seconds', 0) for r in ok])} | "
                             f"{summarize_values([r.get('pss_after_mb', 0) for r in ok])} | "
                             f"{summarize_values([r.get('peak_pss_mb', 0) for r in ok])} |")
        elif sc == "shipped_1m":
            lines.append("| Tool | Runs (ok/total) | total s | rows sent | server ms | CPU s | peak CPU % | peak PSS MB |")
            lines.append("| --- | --- | --- | --- | --- | --- | --- | --- |")
            for key, tool in raw.get("tools", {}).items():
                runs = tool.get("scenarios", {}).get(sc, [])
                if not runs:
                    continue
                ok = [r for r in runs if r.get("ok")]
                lines.append(f"| {tool.get('name', key)} | {len(ok)}/{len(runs)} | "
                             f"{summarize_values([r.get('total_time_s', 0) for r in ok])} | "
                             f"{summarize_values([r.get('rows_sent', 0) for r in ok])} | "
                             f"{summarize_values([r.get('server_time_ms', 0) for r in ok])} | "
                             f"{summarize_values([r.get('cpu_seconds', 0) for r in ok])} | "
                             f"{summarize_values([r.get('peak_cpu_pct', 0) for r in ok])} | "
                             f"{summarize_values([r.get('peak_pss_mb', 0) for r in ok])} |")
        elif sc == "ladder":
            lines.append("| Tool | Runs (ok/total) | max load | failure reason | last pass time s | last pass rows sent | last pass CPU s | last pass peak PSS MB |")
            lines.append("| --- | --- | --- | --- | --- | --- | --- | --- |")
            for key, tool in raw.get("tools", {}).items():
                runs = tool.get("scenarios", {}).get(sc, [])
                if not runs:
                    continue
                ok_runs = [r for r in runs if r.get("ok")]
                maxloads = [r.get("max_load", 0) for r in runs]
                reasons = []
                for r in runs:
                    f = r.get("ladder_failure")
                    if f:
                        reasons.append(f"{f.get('n')}: {f.get('error')}")
                    else:
                        reasons.append("completed all steps")
                last_steps = []
                for r in ok_runs:
                    passed = [s for s in r.get("steps", []) if s.get("ok")]
                    if passed:
                        last_steps.append(passed[-1])
                lines.append(f"| {tool.get('name', key)} | {len(ok_runs)}/{len(runs)} | "
                             f"{summarize_values(maxloads)} | {'; '.join(reasons)} | "
                             f"{summarize_values([s.get('total_time_s', 0) for s in last_steps])} | "
                             f"{summarize_values([s.get('rows_sent', 0) for s in last_steps])} | "
                             f"{summarize_values([s.get('cpu_seconds', 0) for s in last_steps])} | "
                             f"{summarize_values([s.get('peak_pss_mb', 0) for s in last_steps])} |")
        elif sc == "scroll":
            lines.append("| Tool | Runs (ok/total) | rows in result | CPU % | frames changed/s | capture ceiling Hz |")
            lines.append("| --- | --- | --- | --- | --- | --- |")
            for key, tool in raw.get("tools", {}).items():
                runs = tool.get("scenarios", {}).get(sc, [])
                if not runs:
                    continue
                ok = [r for r in runs if r.get("ok")]
                lines.append(f"| {tool.get('name', key)} | {len(ok)}/{len(runs)} | "
                             f"{summarize_values([r.get('rows_in_result', 0) for r in ok])} | "
                             f"{summarize_values([r.get('cpu_pct', 0) for r in ok])} | "
                             f"{summarize_values([r.get('frames_changed_per_s', 0) for r in ok])} | "
                             f"{summarize_values([r.get('capture_hz_ceiling', 0) for r in ok])} |")
        elif sc == "burst":
            lines.append("| Tool | Runs (ok/total) | total s | CPU s | PSS before MB | PSS after MB | growth MB | queries reached server | rows sent |")
            lines.append("| --- | --- | --- | --- | --- | --- | --- | --- | --- |")
            for key, tool in raw.get("tools", {}).items():
                runs = tool.get("scenarios", {}).get(sc, [])
                if not runs:
                    continue
                ok = [r for r in runs if r.get("ok")]
                lines.append(f"| {tool.get('name', key)} | {len(ok)}/{len(runs)} | "
                             f"{summarize_values([r.get('total_time_s', 0) for r in ok])} | "
                             f"{summarize_values([r.get('cpu_seconds', 0) for r in ok])} | "
                             f"{summarize_values([r.get('pss_before_mb', 0) for r in ok])} | "
                             f"{summarize_values([r.get('pss_after_mb', 0) for r in ok])} | "
                             f"{summarize_values([r.get('memory_growth_mb', 0) for r in ok])} | "
                             f"{summarize_values([r.get('queries_reached_server', 0) for r in ok])} | "
                             f"{summarize_values([r.get('rows_sent', 0) for r in ok])} |")
        lines.append("")
    lines.append("## Max load")
    lines.append("")
    lines.append("| Tool | Max n passed | Failure reason |")
    lines.append("| --- | --- | --- |")
    for key, tool in raw.get("tools", {}).items():
        maxloads = [r.get("max_load", 0) for r in tool.get("scenarios", {}).get("ladder", [])]
        if not maxloads:
            lines.append(f"| {tool.get('name', key)} | — | not run |")
            continue
        reasons = []
        for r in tool.get("scenarios", {}).get("ladder", []):
            f = r.get("ladder_failure")
            if f:
                reasons.append(f"n={f.get('n')}: {f.get('error')}")
            else:
                reasons.append("all steps passed")
        lines.append(f"| {tool.get('name', key)} | {summarize_values(maxloads)} | {'; '.join(reasons)} |")
    lines.append("")
    lines.append("## Caveats")
    lines.append("")
    for c in raw.get("caveats", []):
        lines.append(f"- {c}")
    lines.append("")
    return "\n".join(lines)


def run_stress(args, tool_order: list[str]) -> int:
    selected = tool_order
    if args.tools:
        selected = [t.strip() for t in args.tools.split(",") if t.strip()]
        unknown = [t for t in selected if t not in bench_tools.TOOLS]
        if unknown:
            print(f"unknown tool(s): {', '.join(unknown)}", file=sys.stderr)
            return 2
    scenarios = ["connect", "shipped_1m", "ladder", "scroll", "burst"]
    if getattr(args, "scenarios", None):
        scenarios = [s.strip() for s in args.scenarios.split(",") if s.strip()]
    for s in scenarios:
        if s not in ("connect", "shipped_1m", "ladder", "scroll", "burst"):
            print(f"unknown scenario: {s}", file=sys.stderr)
            return 2
    runs = max(1, int(getattr(args, "runs", 1)))
    mem_limit = getattr(args, "mem_limit", "6G")
    parse_size(mem_limit)  # validate
    ladder_ns = LADDER_DEFAULT
    if getattr(args, "ladder_ns", None):
        ladder_ns = [int(x.strip()) for x in args.ladder_ns.split(",") if x.strip()]
    est = estimate_duration(selected, scenarios, runs, ladder_ns)
    print(f"estimated duration: {est:.1f} min (--runs {runs}, mem limit {format_limit(mem_limit)})", flush=True)
    pg.up()
    if pg.seed_version_present() != pg.SEED_VERSION:
        raise RuntimeError("bench Postgres is not seeded; run: python3 bench/bench.py pg seed")
    TMP_DIR.mkdir(parents=True, exist_ok=True)
    stamp = utc_stamp()
    results_root = RESULTS_DIR / f"stress-{stamp}"
    results_root.mkdir(parents=True, exist_ok=False)
    raw: dict = {
        "schema": 2, "kind": "stress", "timestamp": utc_iso(),
        "mem_limit": mem_limit, "runs": runs, "ladder_ns": ladder_ns,
        "scenarios": scenarios, "loadavg_start": list(os.getloadavg()),
        "machine": report.collect_machine_info(), "caveats": stress_caveats(mem_limit),
        "tools": {},
    }
    raw_path = results_root / "raw.json"
    lock = bench_tools.load_lock()
    tmp_stamp = f"{stamp}-{uuid.uuid4().hex[:6]}"
    profile_root = TMP_DIR / f"profiles-{tmp_stamp}"
    try:
        for key in selected:
            tool = bench_tools.TOOLS[key]
            version = str(lock.get(key, {}).get("version", tool.version))
            entry = {
                "name": tool.name, "version": version, "scenarios": {},
                "limits": {"shipped": tool.default_result_fetch_limit, "uncapped": ""},
            }
            raw["tools"][key] = entry
            print(f"[{key}] {tool.name} {version}", flush=True)
            preflight = tool.preflight()
            if preflight:
                entry["skipped"] = preflight
                print(f"[{key}] skipped: {preflight}", flush=True)
                continue
            base = profile_root / key / "base-home"
            prepare_profile(tool, base)
            for sc in scenarios:
                entry["scenarios"].setdefault(sc, [])
                for ri in range(1, runs + 1):
                    run_dir = results_root / key / f"{sc}-r{ri}"
                    run_dir.mkdir(parents=True, exist_ok=True)
                    tmp_run = TMP_DIR / f"run-{tmp_stamp}-{key}-{sc}-{ri}"
                    home = tmp_run / "home"
                    if tmp_run.exists():
                        shutil.rmtree(tmp_run, ignore_errors=True)
                    tmp_run.mkdir(parents=True)
                    copy_profile(base, home)
                    limit_mode = "uncapped" if sc in ("shipped_1m", "ladder", "scroll", "burst") and sc != "shipped_1m" else "shipped"
                    if sc in ("ladder", "scroll", "burst"):
                        limit_mode = "uncapped"
                    elif sc == "shipped_1m":
                        limit_mode = "shipped"
                    rec = _base_record(ri)
                    rec["scenario"] = sc
                    app = None
                    t_run = time.monotonic()
                    try:
                        app = AppSession(tool, results_root, run_dir, home, mem_limit, limit_mode, ri)
                        if sc == "connect":
                            pg.pg_stat_reset()
                        app.start()
                        if sc == "connect":
                            rec = scenario_connect(tool, app, ri)
                        elif sc == "shipped_1m":
                            rec = scenario_shipped_1m(tool, app, ri)
                        elif sc == "ladder":
                            rec = scenario_ladder(tool, app, ri, ladder_ns)
                        elif sc == "scroll":
                            rec = scenario_scroll(tool, app, ri)
                        elif sc == "burst":
                            rec = scenario_burst(tool, app, ri)
                    except Exception as exc:
                        rec["ok"] = False
                        rec["error"] = str(exc)
                    finally:
                        base_meta = {}
                        if app is not None:
                            try:
                                base_meta = app.stop()
                            except Exception:
                                pass
                        total_s = round(time.monotonic() - t_run, 2)
                        rec["elapsed_s"] = total_s
                        if base_meta:
                            rec.setdefault("cpu_seconds", base_meta.get("cpu_seconds"))
                            rec.setdefault("peak_cpu_pct", base_meta.get("peak_cpu_pct"))
                            rec.setdefault("peak_pss_mb", base_meta.get("peak_pss_mb"))
                            rec["sampling"] = {k: base_meta.get(k) for k in (
                                "sample_count", "cpu_samples", "pss_samples", "sampling_cost_ms",
                                "sampling_duty_pct", "frame_cost_ms", "frame_count", "oom_kill")}
                            if base_meta.get("oom_kill", 0) > 0 and rec.get("ok"):
                                rec["ok"] = False
                                rec["error"] = f"hit the {format_limit(mem_limit)} limit"
                        # Only the connect run may warm the base profile. Later
                        # runs leave open query tabs behind, which pgAdmin,
                        # Beekeeper and Antares would restore in the next run.
                        if rec.get("ok") and sc == "connect":
                            copy_profile(home, base)
                        shutil.rmtree(tmp_run, ignore_errors=True)
                    entry["scenarios"].setdefault(sc, []).append(rec)
                    status = "ok" if rec.get("ok") else f"FAILED: {rec.get('error')}"
                    extra = f"backends={pg.pg_backends()}" if sc == "connect" else ""
                    print(f"[{key}] scenario={sc} run={ri} {status} elapsed={rec.get('elapsed_s', 0):.1f}s {extra}".rstrip(), flush=True)
                    raw_path.write_text(json.dumps(raw, indent=2) + "\n")
        (results_root / "summary.md").write_text(render_stress_summary(raw))
        raw_path.write_text(json.dumps(raw, indent=2) + "\n")
        print(f"results: {results_root}")
        print(f"raw:     {raw_path}")
        print(f"summary: {results_root / 'summary.md'}")
        return 0
    finally:
        shutil.rmtree(profile_root, ignore_errors=True)
