#!/usr/bin/env python3
"""Phase 1 benchmark harness for PostgreSQL GUI clients (stdlib only).

Commands:
    selftest
    pg up|seed|down
    fetch [tool ...]
    run [--tools a,b] [--runs N] [--modes first,warm]
    report <results-dir>
    stress [--tools] [--scenarios] [--runs N] [--mem-limit 6G] [--ladder-ns ...]

Every app launch happens inside its own ``gamescope --backend headless`` nested
display.  The harness refuses to launch if DISPLAY did not come from the
gamescope wrapper's file or if WAYLAND_DISPLAY is present in the env.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path

BENCH_DIR = Path(__file__).resolve().parent
RESULTS_DIR = BENCH_DIR / "results"
sys.path.insert(0, str(BENCH_DIR))

import pg  # noqa: E402
import tools as bench_tools  # noqa: E402
from lib import metrics, report  # noqa: E402

DISPLAY_W = 1920
DISPLAY_H = 1080
WINDOW_TIMEOUT_S = 45.0
SETTLE_TIMEOUT_S = 60.0
SETTLE_STABLE = 4
SETTLE_INTERVAL_S = 0.25
IDLE_DELAY_S = 5.0
IDLE_SAMPLES = 31  # t=0..30 at 1 Hz => a 30 s CPU window
FRAME_W, FRAME_H = 480, 270

TOOL_ORDER = ["nexql", "pgadmin4", "dbeaver", "beekeeper", "dbgate", "antares"]


def utc_stamp() -> str:
    return datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")


def utc_iso() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="seconds")


class RunError(RuntimeError):
    pass


@dataclass
class DisplaySession:
    proc: subprocess.Popen
    display: str
    display_file: Path
    log_handle: object


def owned_pids(root_pid: int) -> set[int]:
    """Pids we started: root's process group/session and their descendants.

    start_new_session makes the root pid both pgid and session id, so this
    finds children even after the root exited or was reparented. It never
    matches by name.
    """
    entries: dict[int, metrics.PidStat] = {}
    try:
        names = os.listdir("/proc")
    except OSError:
        return set()
    for name in names:
        if not name.isdigit():
            continue
        try:
            raw = Path(f"/proc/{name}/stat").read_text(encoding="utf-8", errors="replace")
            st = metrics.parse_proc_pid_stat(raw)
        except (OSError, ValueError, IndexError):
            continue
        entries[st.pid] = st
    members = {
        pid
        for pid, st in entries.items()
        if pid == root_pid or st.pgrp == root_pid or st.session == root_pid
    }
    changed = True
    while changed:
        changed = False
        for pid in list(members):
            try:
                tids = os.listdir(f"/proc/{pid}/task")
            except OSError:
                continue
            for tid in tids:
                try:
                    raw = Path(f"/proc/{pid}/task/{tid}/children").read_text()
                except OSError:
                    continue
                for token in raw.split():
                    if token.isdigit() and int(token) in entries and int(token) not in members:
                        members.add(int(token))
                        changed = True
    return members


def _signal_owned(root_pid: int, sig: int) -> None:
    try:
        os.killpg(root_pid, sig)
    except (ProcessLookupError, PermissionError):
        pass
    for pid in owned_pids(root_pid):
        try:
            os.kill(pid, sig)
        except (ProcessLookupError, PermissionError):
            pass


def stop_group(proc: subprocess.Popen | None, grace: float = 4.0) -> None:
    """Stop the session we started, escalating to SIGKILL for late children."""
    if proc is None:
        return
    root = proc.pid
    _signal_owned(root, signal.SIGTERM)
    try:
        proc.wait(timeout=grace)
    except (subprocess.TimeoutExpired, Exception):
        pass
    # Always escalate: gamescope can ignore SIGTERM and leave gamescopereaper.
    if proc.poll() is None or owned_pids(root):
        _signal_owned(root, signal.SIGKILL)
    try:
        proc.wait(timeout=3)
    except (subprocess.TimeoutExpired, Exception):
        pass
    for pid in owned_pids(root):
        try:
            os.kill(pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass


def start_display(run_dir: Path) -> DisplaySession:
    disp_dir = run_dir / "display"
    disp_dir.mkdir(parents=True, exist_ok=True)
    disp_file = disp_dir / "display.txt"
    wrapper = disp_dir / "wrapper.sh"
    wrapper.write_text(
        "#!/bin/sh\n"
        f"printf '%s' \"$DISPLAY\" > {shlex.quote(str(disp_file))}\n"
        "exec sleep infinity\n"
    )
    os.chmod(wrapper, 0o755)
    gs_log = disp_dir / "gamescope.log"
    log_handle = open(gs_log, "w")
    proc = subprocess.Popen(
        [
            "gamescope",
            "--backend",
            "headless",
            "-W",
            str(DISPLAY_W),
            "-H",
            str(DISPLAY_H),
            "--",
            str(wrapper),
        ],
        stdout=log_handle,
        stderr=subprocess.STDOUT,
        start_new_session=True,
        close_fds=True,
    )
    deadline = time.monotonic() + 20
    display = ""
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            break
        try:
            display = disp_file.read_text().strip()
        except OSError:
            display = ""
        if display:
            break
        time.sleep(0.05)
    if not display:
        log_handle.close()
        stop_group(proc)
        tail = ""
        try:
            tail = gs_log.read_text(errors="replace")[-500:]
        except OSError:
            pass
        raise RunError(f"gamescope did not report DISPLAY: {tail}")
    if not re.match(r"^[A-Za-z0-9._-]*:\d+(\.\d+)?$", display):
        log_handle.close()
        stop_group(proc)
        raise RunError(f"unexpected nested DISPLAY value {display!r}")

    probe_env = {
        "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "DISPLAY": display,
    }
    xdeadline = time.monotonic() + 10
    ready = False
    while time.monotonic() < xdeadline:
        if proc.poll() is not None:
            break
        res = subprocess.run(
            ["xdotool", "getdisplaygeometry"],
            env=probe_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            timeout=5,
            check=False,
        )
        if res.returncode == 0:
            ready = True
            break
        time.sleep(0.1)
    if not ready:
        log_handle.close()
        stop_group(proc)
        raise RunError(f"nested X display {display} did not respond to xdotool")
    return DisplaySession(proc=proc, display=display, display_file=disp_file, log_handle=log_handle)


def close_display(sess: DisplaySession | None) -> None:
    if sess is None:
        return
    stop_group(sess.proc)
    try:
        sess.log_handle.close()
    except Exception:
        pass


def xdotool_env(display: str) -> dict[str, str]:
    return {
        "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "DISPLAY": display,
        "LANG": "C.UTF-8",
    }


def visible_windows(env: dict[str, str]) -> list[dict]:
    try:
        res = subprocess.run(
            ["xdotool", "search", "--onlyvisible", "--name", "."],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            timeout=5,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return []
    wins: list[dict] = []
    for wid in res.stdout.split():
        try:
            name = subprocess.run(
                ["xdotool", "getwindowname", wid],
                env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                text=True, timeout=3, check=False,
            ).stdout.strip()
            geo = subprocess.run(
                ["xdotool", "getwindowgeometry", "--shell", wid],
                env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                text=True, timeout=3, check=False,
            ).stdout
        except subprocess.TimeoutExpired:
            continue
        info = {}
        for line in geo.splitlines():
            if "=" in line:
                k, v = line.split("=", 1)
                info[k.strip()] = v.strip()
        try:
            w = int(info.get("WIDTH", "0"))
            h = int(info.get("HEIGHT", "0"))
            x = int(info.get("X", "0"))
            y = int(info.get("Y", "0"))
        except ValueError:
            continue
        if w * h < 1000 or w < 40 or h < 40:
            continue
        wins.append({"id": wid, "title": name, "x": x, "y": y, "w": w, "h": h})
    return wins


def search_windows_by_regex(env: dict[str, str], regex: str) -> list[str]:
    try:
        res = subprocess.run(
            ["xdotool", "search", "--onlyvisible", "--name", regex],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            text=True, timeout=5, check=False,
        )
    except subprocess.TimeoutExpired:
        return []
    return [w for w in res.stdout.split() if w.strip()]


def window_title(env: dict[str, str], wid: str) -> str:
    try:
        return subprocess.run(
            ["xdotool", "getwindowname", wid], env=env,
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
            timeout=3, check=False,
        ).stdout.strip()
    except subprocess.TimeoutExpired:
        return ""


def wait_for_window(
    env: dict[str, str], regex: str, proc: subprocess.Popen, t0: float
) -> dict:
    deadline = t0 + WINDOW_TIMEOUT_S
    first_any: tuple[float, dict] | None = None
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            return {"ok": False, "error": f"app exited before showing a window (rc={proc.returncode})"}
        ids = search_windows_by_regex(env, regex)
        if ids:
            wid = ids[-1]
            return {
                "ok": True,
                "t_window_ms": (time.monotonic() - t0) * 1000.0,
                "window_id": wid,
                "title": window_title(env, wid),
                "fallback": False,
            }
        wins = visible_windows(env)
        if wins:
            now = time.monotonic()
            if first_any is None:
                first_any = (now, wins[-1])
            elif now - first_any[0] >= 1.0:
                wid = wins[-1]["id"]
                return {
                    "ok": True,
                    "t_window_ms": (first_any[0] - t0) * 1000.0,
                    "window_id": wid,
                    "title": window_title(env, wid) or wins[-1]["title"],
                    "fallback": True,
                }
        time.sleep(0.05)
    return {"ok": False, "error": f"no visible window within {WINDOW_TIMEOUT_S:.0f}s"}


def capture_window(env: dict[str, str], win_id: str, out_path: Path) -> bool:
    try:
        res = subprocess.run(
            ["maim", "--hidecursor", "-i", str(win_id), str(out_path)],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            timeout=10, check=False,
        )
    except subprocess.TimeoutExpired:
        return False
    return res.returncode == 0 and out_path.exists() and out_path.stat().st_size > 0


def frame_hash(env: dict[str, str], win_id: str, tmp_png: Path) -> tuple[str, bool] | None:
    """Return (sha256 of the 480x270 gray frame, whether it has visible content)."""
    if not capture_window(env, win_id, tmp_png):
        return None
    try:
        res = subprocess.run(
            [
                "magick", str(tmp_png), "-resize", f"{FRAME_W}x{FRAME_H}!",
                "-colorspace", "Gray", "-depth", "8", "gray:-",
            ],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            timeout=10, check=False,
        )
    except subprocess.TimeoutExpired:
        return None
    if res.returncode != 0 or not res.stdout:
        return None
    raw = res.stdout
    informative = (max(raw) - min(raw)) > 16
    return hashlib.sha256(raw).hexdigest(), informative


def settle_and_screenshot(
    env: dict[str, str],
    proc: subprocess.Popen,
    t0: float,
    out_png: Path,
    tmp_png: Path,
    min_width: int = 0,
    min_height: int = 0,
) -> dict:
    deadline = t0 + SETTLE_TIMEOUT_S
    hashes: list[str] = []
    frame_times: list[float] = []  # capture start of each hashed frame
    blank_frames = 0
    last_target: dict | None = None
    while time.monotonic() < deadline:
        tick = time.monotonic()
        if proc.poll() is not None:
            return {"ok": False, "error": f"app exited during settle (rc={proc.returncode})"}
        wins = visible_windows(env)
        if min_width or min_height:
            wins = [
                w for w in wins
                if w["w"] >= min_width and w["h"] >= min_height
            ]
        if not wins:
            time.sleep(0.1)
            continue
        target = wins[-1]  # topmost visible window
        got = frame_hash(env, target["id"], tmp_png)
        if got is None:
            time.sleep(0.1)
            continue
        digest, informative = got
        if not informative:
            # Pre-paint white/blank window: do not count it as settled content.
            blank_frames += 1
            elapsed_tick = time.monotonic() - tick
            if elapsed_tick < SETTLE_INTERVAL_S:
                time.sleep(SETTLE_INTERVAL_S - elapsed_tick)
            continue
        hashes.append(digest)
        frame_times.append(tick)
        last_target = target
        settled_at = metrics.settle_index(hashes, SETTLE_STABLE)
        if settled_at is not None:
            # The first stable frame, not the end of the confirmation window.
            elapsed = (frame_times[settled_at - SETTLE_STABLE + 1] - t0) * 1000.0
            saved = capture_window(env, target["id"], out_png)
            if not saved:
                time.sleep(0.1)
                saved = capture_window(env, target["id"], out_png)
            return {
                "ok": True,
                "t_settled_ms": elapsed,
                "frames": len(hashes),
                "blank_frames_skipped": blank_frames,
                "window_id": target["id"],
                "title": target["title"],
                "screenshot_saved": saved,
            }
        elapsed_tick = time.monotonic() - tick
        if elapsed_tick < SETTLE_INTERVAL_S:
            time.sleep(SETTLE_INTERVAL_S - elapsed_tick)
    return {
        "ok": False,
        "error": f"screen did not settle within {SETTLE_TIMEOUT_S:.0f}s",
        "blank_frames_skipped": blank_frames,
    }


def _read_stat_ticks(pid: int) -> int | None:
    try:
        raw = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8", errors="replace")
        return metrics.parse_proc_pid_stat(raw).ticks
    except (OSError, ValueError, IndexError):
        return None


def _read_pss_kb(pid: int) -> int:
    try:
        raw = Path(f"/proc/{pid}/smaps_rollup").read_text(encoding="utf-8", errors="replace")
        return metrics.parse_smaps_pss(raw)
    except OSError:
        return 0


def tree_pids(root_pid: int, last_pids: list[int]) -> list[int]:
    pids = metrics.walk_process_tree("/proc", root_pid)
    if not pids:
        for cand in sorted(last_pids):
            if Path(f"/proc/{cand}").exists():
                pids = metrics.walk_process_tree("/proc", cand)
                if pids:
                    break
    if not pids:
        pids = [p for p in last_pids if Path(f"/proc/{p}").exists()]
    return pids


def idle_window(proc: subprocess.Popen) -> dict:
    time.sleep(IDLE_DELAY_S)
    clk_tck = os.sysconf("SC_CLK_TCK")
    pss_mb_samples: list[float] = []
    count_samples: list[int] = []
    prev_ticks: dict[int, int] = {}
    cpu_delta_ticks = 0
    last_pids: list[int] = []
    start: float | None = None
    timeline: list[float] = []
    for i in range(IDLE_SAMPLES):
        now = time.monotonic()
        if start is None:
            start = now
        pids = tree_pids(proc.pid, last_pids)
        last_pids = pids
        pss_kb = 0
        ticks: dict[int, int] = {}
        for pid in pids:
            pss_kb += _read_pss_kb(pid)
            t = _read_stat_ticks(pid)
            if t is not None:
                ticks[pid] = t
        for pid, t in ticks.items():
            if pid in prev_ticks:
                delta = t - prev_ticks[pid]
                if delta > 0:
                    cpu_delta_ticks += delta
        prev_ticks = dict(ticks)
        pss_mb_samples.append(pss_kb / 1024.0)
        count_samples.append(len(pids))
        timeline.append(now - start)
        target = start + (i + 1)
        delay = target - time.monotonic()
        if delay > 0:
            time.sleep(delay)
    wall = (timeline[-1] - timeline[0]) if len(timeline) > 1 else 0.0
    cpu_pct = (cpu_delta_ticks / (wall * clk_tck) * 100.0) if wall > 0 else 0.0
    pss_stats = metrics.median_min_max(pss_mb_samples)
    count_med = metrics.median_min_max(count_samples)["median"]
    return {
        "idle_pss_mb": pss_stats["median"],
        "peak_pss_mb": pss_stats["max"],
        "idle_cpu_pct": cpu_pct,
        "process_count": int(round(count_med)),
        "pss_samples_mb": [round(v, 3) for v in pss_mb_samples],
        "process_count_samples": count_samples,
        "cpu_delta_ticks": cpu_delta_ticks,
        "cpu_window_s": round(wall, 3),
    }


def kill_app(proc: subprocess.Popen) -> None:
    """Kill the app's session/group tree, escalating to SIGKILL."""
    pids = owned_pids(proc.pid)
    try:
        pids.update(metrics.walk_process_tree("/proc", proc.pid))
    except Exception:
        pass
    for pid in pids:
        if pid == proc.pid:
            continue
        try:
            os.kill(pid, signal.SIGTERM)
        except (ProcessLookupError, PermissionError):
            pass
    stop_group(proc, grace=5.0)
    for pid in pids | owned_pids(proc.pid):
        try:
            os.kill(pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass


def copy_profile(src: Path, dst: Path) -> None:
    if dst.exists():
        shutil.rmtree(dst)
    try:
        shutil.copytree(
            src, dst, symlinks=True, ignore_dangling_symlinks=True,
            ignore=shutil.ignore_patterns("run"),
        )
    except shutil.Error:
        # Some runtime files (locks, sockets) can disappear while copying;
        # copy what is there and continue.
        pass


def run_tool_once(
    tool: bench_tools.Tool,
    mode: str,
    run_idx: int,
    results_root: Path,
    snapshot: Path | None,
    snapshot_out: Path | None = None,
) -> dict:
    """Run one launch, measure it, kill it, and return the raw run record."""
    out_dir = results_root / tool.key / f"{mode}-{run_idx}"
    out_dir.mkdir(parents=True, exist_ok=True)
    run_tmp = Path(tempfile.mkdtemp(prefix=f"nexql-bench-{tool.key}-{mode}-{run_idx}-"))
    home = run_tmp / "home"
    display_sess: DisplaySession | None = None
    app_proc: subprocess.Popen | None = None
    log_handle = None
    t_start = time.monotonic()
    record: dict = {
        "run": run_idx,
        "mode": mode,
        "ok": False,
        "error": None,
        "loadavg_before": list(os.getloadavg()),
    }
    try:
        if mode == "warm" and snapshot is not None and snapshot.exists():
            copy_profile(snapshot, home)
        else:
            home.mkdir(parents=True, exist_ok=True)
        for sub in (".config", ".local/share", ".local/state", ".cache", "run", "tmp"):
            p = home / sub
            p.mkdir(parents=True, exist_ok=True)
        os.chmod(home / "run", 0o700)
        tool.preseed(home, mode)

        display_sess = start_display(run_tmp)
        display_env = xdotool_env(display_sess.display)
        # Assert DISPLAY came from the gamescope file before every launch.
        display_from_file = display_sess.display_file.read_text().strip()
        extra_env = tool.env_extra(home, mode)
        launch_env = metrics.build_launch_env(
            display_sess.display,
            display_from_file,
            str(home),
            xdg_config=str(home / ".config"),
            xdg_data=str(home / ".local/share"),
            xdg_cache=str(home / ".cache"),
            xdg_state=str(home / ".local/state"),
            xdg_runtime=str(home / "run"),
            extra=extra_env,
        )
        if launch_env.get("WAYLAND_DISPLAY") is not None:
            raise RunError("launch env carries WAYLAND_DISPLAY")
        if launch_env.get("DISPLAY") != display_from_file:
            raise RunError("launch env DISPLAY does not match gamescope file")

        app_log_path = out_dir / "app.log"
        log_handle = open(app_log_path, "w")
        argv = tool.launch_argv(home, mode)
        t0 = time.monotonic()
        app_proc = subprocess.Popen(
            argv,
            env=launch_env,
            cwd=str(home),
            stdout=log_handle,
            stderr=subprocess.STDOUT,
            start_new_session=True,
            close_fds=True,
        )

        win = wait_for_window(display_env, tool.window_title_regex, app_proc, t0)
        if not win.get("ok"):
            raise RunError(win.get("error", "no window"))
        record["t_window_ms"] = win["t_window_ms"]
        record["window_fallback"] = win.get("fallback", False)
        record["window_title"] = win.get("title", "")

        settle_png = out_dir / "settled.png"
        tmp_png = run_tmp / "frame.png"
        settle = settle_and_screenshot(
            display_env,
            app_proc,
            t0,
            settle_png,
            tmp_png,
            min_width=tool.min_window_width,
            min_height=tool.min_window_height,
        )
        if not settle.get("ok"):
            raise RunError(settle.get("error", "settle failed"))
        record["t_settled_ms"] = settle["t_settled_ms"]
        record["settle_frames"] = settle.get("frames")
        record["settled_title"] = settle.get("title", "")
        record["settled_png"] = str(settle_png.relative_to(results_root))
        if not settle.get("screenshot_saved"):
            raise RunError("settled screenshot could not be saved")

        idle = idle_window(app_proc)
        record.update(idle)

        # Fairness rule: measure Postgres backends for every tool/mode, not
        # only tools expected to auto-connect. The harness's own psql session
        # is excluded in pg.pg_backends().
        record["pg_backends"] = pg.pg_backends()

        classified_ok, why = bench_tools.classify_settled(
            tool, mode, record.get("settled_title"), record.get("pg_backends")
        )
        if not classified_ok:
            record["ok"] = False
            record["error"] = why
            return record
        record["ok"] = True
        return record
    except Exception as exc:  # keep the run record, mark failed
        record["ok"] = False
        record["error"] = str(exc)
        return record
    finally:
        record["elapsed_s"] = round(time.monotonic() - t_start, 3)
        try:
            if app_proc is not None:
                kill_app(app_proc)
        except Exception:
            pass
        if log_handle is not None:
            try:
                log_handle.close()
            except Exception:
                pass
        if app_proc is not None:
            # Keep a short stderr tail as evidence for failed runs.
            try:
                tail = (out_dir / "app.log").read_text(errors="replace")[-2000:]
                if not record.get("ok") and tail:
                    (out_dir / "stderr_tail.txt").write_text(tail)
            except OSError:
                pass
        close_display(display_sess)
        if record.get("ok") and snapshot_out is not None:
            try:
                copy_profile(home, snapshot_out)
            except Exception:
                pass
        shutil.rmtree(run_tmp, ignore_errors=True)


CAVEATS = [
    "The page cache is not dropped between runs (needs root); warm runs reuse the "
    "isolated profile left by the first run, including its caches.",
    "The nested display is gamescope --backend headless (1920x1080). This host's "
    "ImageMagick is built without the X11 delegate (`import -window root` fails) and "
    "the gamescope headless X root is blank, so frames and settled.png use "
    "`maim --hidecursor -i <topmost visible window>` + `magick -resize 480x270 gray:-`.",
    "install_bytes is apparent size (`du -sb`) of the extracted app dir; AppImages are "
    "unpacked with --appimage-extract, so their install size is the unpacked tree, "
    "not the compressed AppImage (download_bytes is the verified download).",
    "Electron apps are launched with --no-sandbox (no setuid helper in the extracted tree).",
    "DbGate and Antares AppImage AppRun wrappers gate launch on a GPL EULA marker "
    "($XDG_CONFIG_HOME/DbGate/eulaAccepted and .../Antares/eulaAccepted); the harness "
    "pre-accepts that packaging prompt. DbGate's own first-run analytics consent modal "
    "is left in `first` mode and declined via USAGE_ANALYTICS=false in `warm`.",
    "DBeaver's JVM takes user.home from passwd, not $HOME; JAVA_TOOL_OPTIONS sets "
    "-Duser.home to the isolated home. It is launched without `-con`: `bench` is a "
    "saved connection with no connect-on-startup flag. Its first-run Product "
    "Configuration wizard is part of `first`; `warm` writes product-config.json "
    "(wizard complete). DBeaver is a JVM app with bundled JRE, so JIT/warm-up is part "
    "of its numbers, and its launcher re-execs java (the process-tree walk follows it). "
    "DBeaver normally asks before downloading its PostgreSQL JDBC driver; the harness "
    "prestages the pinned Maven driver graph (37 jar/pom files in apps.lock.json) "
    "into the profile's cache.",
    "NexQL Desktop is a local release build passed through NEXQL_BIN (no download bytes). It is "
    "0.2.3 plus the unreleased `connect_at_startup` setting (default off), so it opens with bench "
    "selected but not connected. Released 0.2.3 always connects at launch.",
    "Antares first run shows its changelog modal (cached_version unset); the first run "
    "persists cached_version=1.0.0 so warm runs skip it. Beekeeper first run shows the "
    "onboarding toast; warm snapshots mark onboardingNotyShown in app.db.",
    "Fairness rule: no tool may connect to Postgres at startup. Every run samples "
    "Postgres backends after its idle window (harness sessions excluded); any run with "
    "pg_backends > 0 fails with `connected at startup`. DBeaver, Beekeeper, DbGate, "
    "Antares, pgAdmin and NexQL have their bench connection saved but do not connect at startup.",
    "pgAdmin 4 desktop's bundled venv python3 pointed at missing /usr/bin/python3.12; "
    "fetch_apps.py installs a standalone CPython 3.12 under bench/apps/pgadmin4/python "
    "and repoints only the extracted venv (a distro normally supplies it), and that "
    "Python is included in pgAdmin's install_bytes.",
    "A run is ok only when the settled top-level window matches the tool's main window "
    "(or its expected first-run dialog in `first`), is not a blocking dialog/error, and "
    "has pg_backends == 0; failed runs are excluded from medians. raw.json records "
    "os.getloadavg() before every run.",
    "Warm profiles copy the previous run's profile but drop reopen-last-session UI "
    "state: NexQL removes its encrypted state DB (saved tabs/workspace), and no tool "
    "is launched with a connect flag; saved connections are not auto-opened.",
]


def build_caveats(raw: dict) -> list[str]:
    caveats = list(CAVEATS)
    for tool_key, tool in raw["tools"].items():
        if tool.get("skipped"):
            caveats.append(
                f"{tool.get('name', tool_key)} skipped: {tool['skipped'].get('reason', 'unknown')}"
            )
    return caveats


def write_raw(raw: dict, raw_path: Path) -> None:
    raw["caveats"] = build_caveats(raw)
    tmp = raw_path.with_suffix(".tmp")
    tmp.write_text(json.dumps(raw, indent=2) + "\n")
    os.replace(tmp, raw_path)


def ensure_pg_seeded() -> None:
    pg.up()
    if pg.seed_version_present() != pg.SEED_VERSION:
        raise RunError(
            "bench Postgres is not seeded; run: python3 bench/bench.py pg seed"
        )


def cmd_run(args: argparse.Namespace) -> int:
    selected = TOOL_ORDER
    if args.tools:
        selected = [t.strip() for t in args.tools.split(",") if t.strip()]
        unknown = [t for t in selected if t not in bench_tools.TOOLS]
        if unknown:
            print(f"unknown tool(s): {', '.join(unknown)}", file=sys.stderr)
            return 2
    modes = [m.strip() for m in args.modes.split(",") if m.strip()]
    for m in modes:
        if m not in ("first", "warm"):
            print(f"unknown mode: {m}", file=sys.stderr)
            return 2
    runs = max(1, args.runs)
    ensure_pg_seeded()

    stamp = utc_stamp()
    results_root = RESULTS_DIR / stamp
    results_root.mkdir(parents=True, exist_ok=False)
    raw_path = results_root / "raw.json"
    raw: dict = {
        "schema": 1,
        "timestamp": utc_iso(),
        "modes": modes,
        "warm_runs": runs if "warm" in modes else 0,
        "machine": report.collect_machine_info(),
        "caveats": [],
        "tools": {},
    }
    lock = bench_tools.load_lock()
    profile_root = Path(tempfile.mkdtemp(prefix="nexql-bench-profiles-"))
    try:
        for key in selected:
            tool = bench_tools.TOOLS[key]
            version = str(lock.get(key, {}).get("version", tool.version))
            tool_entry = {
                "name": tool.name,
                "version": version,
                "download_bytes": bench_tools.download_bytes(key),
                "install_bytes": bench_tools.tool_install_bytes(tool),
                "autoconnect": tool.autoconnect,
                "window_title_regex": tool.window_title_regex,
                "default_result_fetch_limit": tool.default_result_fetch_limit,
                "skipped": None,
                "modes": {},
            }
            raw["tools"][key] = tool_entry
            print(f"[{key}] {tool.name} {version}")

            skip_reason = tool.preflight()
            if skip_reason:
                tool_entry["skipped"] = {"reason": skip_reason}
                print(f"  skipped: {skip_reason}")
                write_raw(raw, raw_path)
                continue

            snapshot = profile_root / key / "first-home"
            ok_any = False
            last_error = None

            if "first" in modes:
                rec = run_tool_once(
                    tool, "first", 1, results_root, None, snapshot_out=snapshot
                )
                tool_entry["modes"].setdefault("first", []).append(rec)
                if rec.get("ok"):
                    ok_any = True
                    print(
                        f"[{key}] mode=first run=1 ok=ok elapsed={rec.get('elapsed_s', 0):.1f}s "
                        f"window={rec.get('t_window_ms', 0):.0f}ms settled={rec.get('t_settled_ms', 0):.0f}ms",
                        flush=True,
                    )
                else:
                    last_error = rec.get("error")
                    print(
                        f"[{key}] mode=first run=1 ok=false elapsed={rec.get('elapsed_s', 0):.1f}s "
                        f"error={rec.get('error')}",
                        flush=True,
                    )
                write_raw(raw, raw_path)

            if "warm" in modes:
                if not snapshot.exists():
                    # No successful first run: build a base profile from the
                    # preseeded fresh profile so warm still means "profile reused".
                    base = profile_root / key / "base-home"
                    base.mkdir(parents=True, exist_ok=True)
                    for sub in (".config", ".local/share", ".local/state", ".cache", "run", "tmp"):
                        (base / sub).mkdir(parents=True, exist_ok=True)
                    os.chmod(base / "run", 0o700)
                    tool.preseed(base, "first")
                    copy_profile(base, snapshot)
                for i in range(1, runs + 1):
                    rec = run_tool_once(
                        tool, "warm", i, results_root, snapshot,
                        snapshot_out=snapshot,
                    )
                    tool_entry["modes"].setdefault("warm", []).append(rec)
                    if rec.get("ok"):
                        ok_any = True
                        print(
                            f"[{key}] mode=warm run={i} ok=ok elapsed={rec.get('elapsed_s', 0):.1f}s "
                            f"window={rec.get('t_window_ms', 0):.0f}ms settled={rec.get('t_settled_ms', 0):.0f}ms",
                            flush=True,
                        )
                    else:
                        last_error = rec.get("error")
                        print(
                            f"[{key}] mode=warm run={i} ok=false elapsed={rec.get('elapsed_s', 0):.1f}s "
                            f"error={rec.get('error')}",
                            flush=True,
                        )
                    write_raw(raw, raw_path)

            if not ok_any and last_error:
                tool_entry["skipped"] = {"reason": last_error}
            write_raw(raw, raw_path)

        summary_path = results_root / "summary.md"
        summary_path.write_text(report.render_summary(raw))
        write_raw(raw, raw_path)
        print(f"results: {results_root}")
        print(f"raw:     {raw_path}")
        print(f"summary: {summary_path}")
        return 0
    finally:
        shutil.rmtree(profile_root, ignore_errors=True)


def cmd_stress(args: argparse.Namespace) -> int:
    from lib import stress

    return stress.run_stress(args, TOOL_ORDER)


def cmd_pg(args: argparse.Namespace) -> int:
    import pg as pg_mod

    if args.action == "up":
        pg_mod.up()
    elif args.action == "seed":
        pg_mod.up()
        pg_mod.seed()
    elif args.action == "down":
        pg_mod.down()
    return 0


def cmd_fetch(args: argparse.Namespace) -> int:
    import fetch_apps

    selected = args.tools or None
    results = fetch_apps.fetch_all(selected)
    failed = [(name, err) for name, err in results if err]
    if failed:
        print("\nFailures:")
        for name, err in failed:
            print(f"  {name}: {err}")
        return 1
    return 0


def cmd_report(args: argparse.Namespace) -> int:
    results_dir = Path(args.dir)
    raw = json.loads((results_dir / "raw.json").read_text())
    (results_dir / "summary.md").write_text(report.render_summary(raw))
    print(f"wrote {results_dir / 'summary.md'}")
    return 0


def cmd_selftest(args: argparse.Namespace) -> int:
    import selftest

    suite = unittest.defaultTestLoader.loadTestsFromModule(selftest)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    sub.add_parser("selftest", help="run stdlib unittest tests").set_defaults(func=cmd_selftest)

    p_pg = sub.add_parser("pg", help="manage the bench Postgres")
    p_pg.add_argument("action", choices=["up", "seed", "down"])
    p_pg.set_defaults(func=cmd_pg)

    p_fetch = sub.add_parser("fetch", help="download and extract contenders")
    p_fetch.add_argument("tools", nargs="*")
    p_fetch.set_defaults(func=cmd_fetch)

    p_run = sub.add_parser("run", help="run the benchmark")
    p_run.add_argument("--tools", default=None, help="comma-separated tool keys")
    p_run.add_argument("--runs", type=int, default=1, help="warm runs per tool")
    p_run.add_argument(
        "--modes", default="first,warm", help="comma-separated modes: first,warm"
    )
    p_run.set_defaults(func=cmd_run)

    p_stress = sub.add_parser("stress", help="run phase 2 stress scenarios")
    p_stress.add_argument("--tools", default=None, help="comma-separated tool keys")
    p_stress.add_argument("--scenarios", default=None,
                          help="comma-separated: connect,shipped_1m,ladder,scroll,burst")
    p_stress.add_argument("--runs", type=int, default=1, help="runs per scenario")
    p_stress.add_argument("--mem-limit", default="6G", help="MemoryMax per app scope (default 6G)")
    p_stress.add_argument("--ladder-ns", default=None,
                          help="comma-separated ladder n values for smoke/debug")
    p_stress.set_defaults(func=cmd_stress)

    p_report = sub.add_parser("report", help="render summary.md from raw.json")
    p_report.add_argument("dir")
    p_report.set_defaults(func=cmd_report)
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return int(args.func(args))
    except RunError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
