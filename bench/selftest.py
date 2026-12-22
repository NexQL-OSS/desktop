"""Stdlib unittest suite run by `bench.py selftest` (no apps, podman, network)."""

from __future__ import annotations

import json
import os
import tempfile
import unittest
from pathlib import Path

from lib import deb, metrics, report


class TestSmaps(unittest.TestCase):
    def test_parses_and_sums_pss_lines(self):
        fixture = (
            "0f7e0000-7ffe0000 r-xp 00000000 00:00 0 [vdso]\n"
            "Size:                132 kB\n"
            "KernelPageSize:        4 kB\n"
            "Rss:                  12 kB\n"
            "Pss:                  10 kB\n"
            "Pss_Anon:              0 kB\n"
            "Pss_File:             10 kB\n"
            "Pss_Shmem:             0 kB\n"
            "Shared_Clean:          8 kB\n"
            "Private_Dirty:         4 kB\n"
            "Pss:                  34 kB\n"
        )
        self.assertEqual(metrics.parse_smaps_pss(fixture), 44)

    def test_ignores_non_pss_lines(self):
        self.assertEqual(metrics.parse_smaps_pss("Rss: 500 kB\nPss: 12 kB\n"), 12)


class TestCpuTickParsers(unittest.TestCase):
    def test_proc_stat_aggregate_line(self):
        row = metrics.parse_proc_stat_line("cpu  1 2 3 4 5 6 7 8 9 10")
        self.assertEqual(row["user"], 1)
        self.assertEqual(row["nice"], 2)
        self.assertEqual(row["idle"], 4)
        self.assertEqual(row["guest"], 9)
        self.assertEqual(row["guest_nice"], 10)
        self.assertEqual(row["busy"], 1 + 2 + 3 + 6 + 7 + 8)
        self.assertEqual(row["total"], 1 + 2 + 3 + 4 + 5 + 6 + 7 + 8)

    def test_proc_pid_stat_with_spaces_and_parens_in_comm(self):
        # pid (comm) state ppid pgrp session tty tpgid flags minflt cminflt majflt cmajflt utime stime ...
        text = (
            "4321 (electron (main) helper) S 100 4320 4320 0 -1 4194304 "
            "1 2 3 4 55 66 0 0 20 0 7 0 123 456 789 0"
        )
        st = metrics.parse_proc_pid_stat(text)
        self.assertEqual(st.pid, 4321)
        self.assertEqual(st.comm, "electron (main) helper")
        self.assertEqual(st.ppid, 100)
        self.assertEqual(st.pgrp, 4320)
        self.assertEqual(st.session, 4320)
        self.assertEqual(st.utime, 55)
        self.assertEqual(st.stime, 66)
        self.assertEqual(st.ticks, 121)


class TestProcessTree(unittest.TestCase):
    def _stat(self, pid, comm, state, ppid, pgrp, session, utime=0, stime=0):
        return (
            f"{pid} ({comm}) {state} {ppid} {pgrp} {session} 0 -1 0 0 0 0 0 "
            f"{utime} {stime} 0 0 20 0 1 0 1 0 0 0"
        )

    def test_walks_children_and_process_group_and_session(self):
        with tempfile.TemporaryDirectory() as root:
            def add(pid, comm, ppid, pgrp, session, children=()):
                pdir = Path(root) / str(pid)
                (pdir / "task" / str(pid)).mkdir(parents=True)
                (pdir / "stat").write_text(
                    self._stat(pid, comm, "S", ppid, pgrp, session)
                )
                (pdir / "task" / str(pid) / "children").write_text(
                    " ".join(str(c) for c in children) + ("\n" if children else "")
                )

            # root 10 (session/pgrp 10), child 11 via children, 12 via another
            # task thread, 13 in the same process group (helper), 14 grandchild
            # of 11, 99 unrelated.
            add(10, "app", 1, 10, 10, children=(11,))
            add(11, "helper", 10, 10, 10, children=(14,))
            add(12, "worker", 10, 10, 10)
            add(13, "pgid-helper", 1, 10, 99)
            add(14, "grandchild", 11, 11, 11)
            add(99, "unrelated", 1, 99, 99)
            # Put 12 under a second thread's children file as Electron does.
            tdir = Path(root) / "10" / "task" / "77"
            tdir.mkdir(parents=True)
            (tdir / "children").write_text("12\n")
            self.assertEqual(
                metrics.walk_process_tree(root, 10), [10, 11, 12, 13, 14]
            )
            self.assertEqual(metrics.walk_process_tree(root, 12345), [])

    def test_missing_proc_entries_are_skipped(self):
        with tempfile.TemporaryDirectory() as root:
            pdir = Path(root) / "5"
            (pdir / "task" / "5").mkdir(parents=True)
            (pdir / "stat").write_text(self._stat(5, "x", "S", 1, 5, 5))
            # child 6 listed but has no /proc/6 directory (exited mid-walk)
            (pdir / "task" / "5" / "children").write_text("6\n")
            self.assertEqual(metrics.walk_process_tree(root, 5), [5])


class TestSettle(unittest.TestCase):
    def test_first_of_four_identical_frames(self):
        hashes = ["a", "a", "b", "b", "b", "b", "c"]
        self.assertEqual(metrics.settle_index(hashes, 4), 5)
        self.assertIsNone(metrics.settle_index(["a", "b", "c", "d"], 4))
        self.assertEqual(metrics.settle_index(["x", "x"], 1), 0)
        self.assertEqual(metrics.settle_index(["a", "b", "b", "b", "b"], 3), 3)


class TestMedian(unittest.TestCase):
    def test_odd_and_even(self):
        odd = metrics.median_min_max([3, 1, 2])
        self.assertEqual(odd, {"median": 2, "min": 1, "max": 3})
        even = metrics.median_min_max([1, 4, 2, 3])
        self.assertEqual(even, {"median": 2.5, "min": 1, "max": 4})
        one = metrics.median_min_max([7.5])
        self.assertEqual(one, {"median": 7.5, "min": 7.5, "max": 7.5})
        with self.assertRaises(ValueError):
            metrics.median_min_max([])


class TestDebAr(unittest.TestCase):
    def test_parses_tiny_archive(self):
        data = deb.build_ar(
            [
                ("debian-binary", b"2.0\n"),
                ("control.tar.gz", b"control-bytes"),
                ("data.tar.zst", b"data-bytes!"),
            ]
        )
        members = deb.parse_ar(data)
        self.assertEqual([n for n, _ in members], ["debian-binary", "control.tar.gz", "data.tar.zst"])
        self.assertEqual(dict(members)["debian-binary"], b"2.0\n")
        name, body = deb.deb_member(members, "data.tar")
        self.assertEqual(name, "data.tar.zst")
        self.assertEqual(body, b"data-bytes!")

    def test_odd_sized_member_padding(self):
        data = deb.build_ar([("a", b"123"), ("b", b"45")])
        members = deb.parse_ar(data)
        self.assertEqual(members, [("a", b"123"), ("b", b"45")])

    def test_rejects_non_ar(self):
        with self.assertRaises(ValueError):
            deb.parse_ar(b"not an archive")


class TestLaunchEnv(unittest.TestCase):
    def test_never_carries_wayland_and_display_matches(self):
        env = metrics.build_launch_env(
            ":99",
            " :99\n",
            "/tmp/home",
            extra={"WAYLAND_DISPLAY": "wayland-0"},
        )
        self.assertNotIn("WAYLAND_DISPLAY", env)
        self.assertEqual(env["DISPLAY"], ":99")
        self.assertEqual(env["GDK_BACKEND"], "x11")
        self.assertEqual(env["ELECTRON_OZONE_PLATFORM_HINT"], "x11")
        self.assertEqual(env["HOME"], "/tmp/home")
        self.assertTrue(env["XDG_CONFIG_HOME"].startswith("/tmp/home"))

    def test_display_must_come_from_gamescope_file(self):
        with self.assertRaises(RuntimeError):
            metrics.build_launch_env(":99", ":98", "/tmp/home")
        with self.assertRaises(RuntimeError):
            metrics.build_launch_env(":99", "   \n", "/tmp/home")


class TestSummaryRenderer(unittest.TestCase):
    def _fixture(self):
        return {
            "schema": 1,
            "timestamp": "2026-12-21T00:00:00Z",
            "modes": ["first", "warm"],
            "warm_runs": 2,
            "machine": {
                "cpu": "Test CPU",
                "cores": 8,
                "ram_gb": 16.0,
                "kernel": "6.x-test",
                "os": "Linux",
                "arch": "x86_64",
                "gpu": "test-gpu",
            },
            "caveats": ["no page cache drop", "second caveat"],
            "tools": {
                "nexql": {
                    "name": "NexQL Desktop",
                    "version": "0.2.3",
                    "install_bytes": 10 * 1024 * 1024,
                    "download_bytes": 0,
                    "autoconnect": True,
                    "default_result_fetch_limit": "unlimited",
                    "skipped": None,
                    "modes": {
                        "first": [
                            {
                                "run": 1, "mode": "first", "ok": True,
                                "t_window_ms": 900, "t_settled_ms": 1500,
                                "idle_pss_mb": 100.0, "peak_pss_mb": 110.0,
                                "idle_cpu_pct": 0.5, "process_count": 4,
                                "pg_backends": 0,
                            }
                        ],
                        "warm": [
                            {
                                "run": 1, "mode": "warm", "ok": True,
                                "t_window_ms": 500, "t_settled_ms": 900,
                                "idle_pss_mb": 80.0, "peak_pss_mb": 90.0,
                                "idle_cpu_pct": 0.2, "process_count": 3,
                                "pg_backends": 0,
                            },
                            {
                                "run": 2, "mode": "warm", "ok": True,
                                "t_window_ms": 700, "t_settled_ms": 1100,
                                "idle_pss_mb": 100.0, "peak_pss_mb": 110.0,
                                "idle_cpu_pct": 0.4, "process_count": 5,
                                "pg_backends": 0,
                            },
                            {
                                "run": 3, "mode": "warm", "ok": False,
                                "error": "connected at startup",
                                "t_window_ms": 9999, "t_settled_ms": 9999,
                                "idle_pss_mb": 9999.0, "peak_pss_mb": 9999.0,
                                "idle_cpu_pct": 99.0, "process_count": 9,
                                "pg_backends": 2,
                            },
                        ],
                    },
                },
                "pgadmin4": {
                    "name": "pgAdmin 4 Desktop",
                    "version": "9.20",
                    "install_bytes": 300 * 1024 * 1024,
                    "download_bytes": 200 * 1024 * 1024,
                    "autoconnect": False,
                    "default_result_fetch_limit": "1000 rows",
                    "skipped": {"reason": "bundled Python missing"},
                    "modes": {},
                },
            },
        }

    def test_renders_table_versions_machine_and_caveats(self):
        md = report.render_summary(self._fixture())
        self.assertIn("| Tool | Mode | Version |", md)
        self.assertIn("NexQL Desktop", md)
        self.assertIn("pgAdmin 4 Desktop", md)
        self.assertIn("Test CPU", md)
        self.assertIn("16.0 GB RAM", md)
        self.assertIn("no page cache drop", md)
        # warm median of 500 and 700 = 600, min-max in small text
        self.assertIn("600 <sub>500–700</sub>", md)
        # warm median PSS 90.0, range 80-100
        self.assertIn("90.0 <sub>80.0–100.0</sub>", md)
        self.assertIn("skipped: bundled Python missing", md)
        self.assertIn("unlimited", md)
        # PG query/exec columns were dropped; PG backends stays.
        self.assertIn("PG backends", md)
        self.assertNotIn("PG queries", md)
        self.assertNotIn("PG exec ms", md)
        # A failed run is excluded from medians/ranges.
        self.assertNotIn("9999", md)
        self.assertIn("failed (1: connected at startup)", md)

    def test_json_roundtrip_fixture(self):
        fixture = self._fixture()
        text = json.dumps(fixture)
        self.assertEqual(json.loads(text)["tools"]["nexql"]["version"], "0.2.3")


class TestDebBuildAr(unittest.TestCase):
    def test_roundtrip_and_error(self):
        with self.assertRaises(ValueError):
            deb.build_ar([("x" * 20, b"z")])
        self.assertEqual(deb.parse_ar(deb.build_ar([])), [])


class TestToolsMetadata(unittest.TestCase):
    def test_every_tool_has_limit_and_title_regex(self):
        import tools as bench_tools

        for key in ("nexql", "pgadmin4", "dbeaver", "beekeeper", "dbgate", "antares"):
            tool = bench_tools.TOOLS[key]
            self.assertTrue(tool.window_title_regex, key)
            self.assertTrue(tool.main_title_regex, key)
            self.assertTrue(tool.blocking_title_regex, key)
            self.assertTrue(tool.default_result_fetch_limit, key)
            self.assertTrue(tool.launch_argv(Path("/tmp"), "first"), key)


class TestRunClassification(unittest.TestCase):
    def setUp(self):
        import tools as bench_tools

        self.t = bench_tools.TOOLS

    def test_blocking_dialog_is_not_ok(self):
        import tools as bench_tools

        ok, why = bench_tools.classify_settled(
            self.t["dbeaver"], "warm", "Driver settings", 0
        )
        self.assertFalse(ok)
        self.assertEqual(why, "blocked by dialog: Driver settings")

    def test_fatal_error_is_not_ok(self):
        import tools as bench_tools

        ok, why = bench_tools.classify_settled(
            self.t["pgadmin4"], "warm", "Fatal Error", None
        )
        self.assertFalse(ok)
        self.assertEqual(why, "blocked by dialog: Fatal Error")

    def test_zero_backends_ok_and_any_backend_fails(self):
        import tools as bench_tools

        for tool_key, mode, title in (
            ("dbeaver", "warm", "DBeaver 26.3.1"),
            ("dbgate", "warm", "DbGate"),
            ("nexql", "warm", "NexQL Desktop"),
        ):
            ok, why = bench_tools.classify_settled(
                self.t[tool_key], mode, title, 0
            )
            self.assertTrue(ok, (tool_key, why))
            self.assertIsNone(why)
            ok, why = bench_tools.classify_settled(
                self.t[tool_key], mode, title, 1
            )
            self.assertFalse(ok, tool_key)
            self.assertEqual(why, "connected at startup")

    def test_blocking_dialog_still_fails_even_with_zero_backends(self):
        import tools as bench_tools

        ok, why = bench_tools.classify_settled(
            self.t["dbeaver"], "warm", "Driver settings", 0
        )
        self.assertFalse(ok)
        self.assertEqual(why, "blocked by dialog: Driver settings")
        ok, why = bench_tools.classify_settled(
            self.t["dbeaver"], "warm", "Driver settings", 2
        )
        self.assertFalse(ok)
        self.assertEqual(why, "blocked by dialog: Driver settings")

    def test_first_run_wizard_allowed_only_in_first(self):
        import tools as bench_tools

        ok, why = bench_tools.classify_settled(
            self.t["dbeaver"], "first", "Product Configuration", 0
        )
        self.assertTrue(ok, why)
        ok, why = bench_tools.classify_settled(
            self.t["dbeaver"], "warm", "Product Configuration", 0
        )
        self.assertFalse(ok)
        self.assertIn("blocked by dialog", why)


if __name__ == "__main__":
    unittest.main()


class TestStressGuard(unittest.TestCase):
    def test_escaped_pids_are_found(self):
        import tempfile
        from lib import stress
        with tempfile.TemporaryDirectory() as d:
            for pid, cg in ((1, "0::/user/nexql-bench-u1.scope"), (2, "0::/user/app-x-2.scope")):
                (Path(d) / str(pid)).mkdir()
                (Path(d) / str(pid) / "cgroup").write_text(cg)
            self.assertEqual(stress.escaped_pids([1, 2, 3], "nexql-bench-u1", d), [2])

    def test_scope_argv_limit_and_env_kept(self):
        from lib import stress

        argv = stress.scope_argv("nexql-bench-u1", ["app", "--x"], "1G", cwd="/home/u")
        self.assertEqual(argv[0], "systemd-run")
        self.assertIn("--user", argv)
        self.assertIn("--scope", argv)
        self.assertIn("--unit=nexql-bench-u1", argv)
        self.assertIn("MemoryMax=1G", argv)
        self.assertIn("MemorySwapMax=0", argv)
        self.assertIn("--working-directory=/home/u", argv)
        self.assertEqual(argv[argv.index("--") + 1:], ["app", "--x"])
        env = {"DISPLAY": ":12", "HOME": "/h", "WAYLAND_DISPLAY": None}
        env.pop("WAYLAND_DISPLAY")
        self.assertEqual(stress.scope_env(env), env)

    def test_memory_events_parsing(self):
        from lib import stress

        ev = stress.parse_memory_events(
            "low 0\nhigh 0\nmax 5\noom 1\noom_kill 3\noom_group_kill 2\n"
        )
        self.assertEqual(ev["oom_kill"], 3)
        self.assertEqual(ev["oom_group_kill"], 2)
        self.assertEqual(ev["max"], 5)

    def test_cpu_stat_delta_and_pct(self):
        from lib import stress

        a = stress.parse_cpu_stat("usage_usec 1000000\nuser_usec 800000\nsystem_usec 200000\n")
        b = stress.parse_cpu_stat("usage_usec 2500000\nuser_usec 2000000\nsystem_usec 500000\n")
        self.assertAlmostEqual(stress.cpu_seconds_delta(a, b), 1.5, places=6)
        self.assertAlmostEqual(stress.cpu_pct_between(500000, 1.0), 50.0, places=6)
        self.assertAlmostEqual(stress.cpu_pct_between(500000, 0.5), 100.0, places=6)

    def test_failure_classification(self):
        from lib import stress

        self.assertEqual(
            stress.classify_step_failure(oom_kill=1, limit_label="6 GB"),
            "hit the 6 GB limit",
        )
        self.assertEqual(
            stress.classify_step_failure(rows_sent=50000, expected_rows=100000),
            "row cap (sent 50000 of 100000)",
        )
        self.assertEqual(
            stress.classify_step_failure(timed_out=True),
            "timeout (>120 s)",
        )
        self.assertEqual(
            stress.classify_step_failure(unresponsive_s=5.2),
            "unresponsive UI (5.2 s > 5 s)",
        )
        self.assertEqual(
            stress.classify_step_failure(dialog_title="Fatal Error", rows_sent=1000, expected_rows=1000),
            "error dialog: Fatal Error",
        )
        self.assertEqual(
            stress.classify_step_failure(crashed=True, rows_sent=1, expected_rows=1000),
            "crash",
        )
        self.assertIsNone(
            stress.classify_step_failure(rows_sent=100000, expected_rows=100000, unresponsive_s=0.2)
        )

    def test_max_load_and_ladder_stop_rule(self):
        from lib import stress

        steps = [
            {"n": 10000, "ok": True},
            {"n": 50000, "ok": False, "error": "row cap (sent 50000 of 50000)"},
            {"n": 100000, "ok": True},
        ]
        best, failure = stress.max_load_from_steps(steps)
        self.assertEqual(best, 10000)
        self.assertIs(failure, steps[1])
        self.assertTrue(stress.ladder_should_stop(steps))
        self.assertFalse(stress.ladder_should_stop(steps[:1]))
        self.assertFalse(stress.ladder_should_stop([]))
        self.assertEqual(stress.max_load_from_steps([{"n": 1, "ok": True}]), (1, None))


class TestCdpFrames(unittest.TestCase):
    def test_masked_client_frame_roundtrip(self):
        from lib import cdp
        payload = b'{"id":1,"method":"Runtime.evaluate"}'
        wire = cdp.ws_encode_frame(1, payload, mask_key=b"\x01\x02\x03\x04")
        # client->server frames must carry the MASK bit (0x80 in byte 1)
        self.assertTrue(wire[1] & 0x80)
        frames, rest = cdp.ws_decode_frames(wire)
        self.assertEqual(rest, b"")
        self.assertEqual(len(frames), 1)
        self.assertEqual(frames[0]["opcode"], 1)
        self.assertEqual(frames[0]["payload"], payload)

    def test_extended_lengths(self):
        from lib import cdp
        for n in (125, 126, 65535, 65536, 70000):
            payload = b"x" * n
            wire = cdp.ws_encode_frame(2, payload, fin=True)
            frames, rest = cdp.ws_decode_frames(wire + b"tail")
            self.assertEqual(rest, b"tail")
            self.assertEqual(frames[0]["payload"], payload)

    def test_fragmented_server_message(self):
        from lib import cdp
        parts = [b"hello ", b"fragmented ", b"world"]
        wire = b""
        for i, p in enumerate(parts):
            wire += cdp.ws_encode_frame(1 if i == 0 else 0, p, fin=(i == len(parts) - 1),
                                        mask_key=None)
        frames, rest = cdp.ws_decode_frames(wire)
        self.assertEqual(rest, b"")
        msgs = cdp.reassemble_messages(frames)
        self.assertEqual(len(msgs), 1)
        self.assertEqual(msgs[0]["payload"], b"hello fragmented world")


class TestMeasurementWindow(unittest.TestCase):
    def test_prepare_is_outside_measured_window(self):
        from lib import stress

        class FakeSampler:
            def __init__(self):
                self.usage = 0
                self.live = False

            def mark(self):
                return {"usage_usec": self.usage, "pss_mb": 10.0}

            def window(self, a, b):
                return {"cpu_seconds": (b["usage_usec"] - a["usage_usec"]) / 1_000_000.0,
                        "peak_pss_mb": 10.0, "peak_cpu_pct": 0.0}

        class FakeTool:
            def __init__(self, sampler):
                self.sampler = sampler
                self.events = []

            def prepare_sql(self, ui, sql):
                self.events.append("prepare")
                self.sampler.usage += 5_000_000  # 5 CPU-s of typing/API work

            def close_cdp(self, ui):
                self.events.append("close_cdp")

            def execute(self, ui):
                self.events.append("execute")
                self.sampler.usage += 1_000_000  # 1 CPU-s run

            def reconnect_cdp(self, ui):
                self.events.append("reconnect")

        class FakeUi:
            def wait_settled(self, timeout=30.0):
                return {"ok": True, "elapsed_s": 0.0}

        sampler = FakeSampler()
        tool = FakeTool(sampler)
        ui = FakeUi()
        old_idle = stress.wait_cpu_idle
        stress.wait_cpu_idle = lambda *a, **k: {"ok": True, "waited_s": 0.0, "timed_out": False}
        try:
            prep = stress.prepare_statement(tool, ui, sampler, None, "SELECT 1")
            self.assertEqual(prep["prepare_cpu_seconds"], 5.0)
            res = stress.run_measured_action(
                tool, ui, sampler, lambda: tool.events.append("reset"),
                lambda: tool.execute(ui), lambda: {"ok": True, "rows": 1, "server_ms": 1.0},
            )
        finally:
            stress.wait_cpu_idle = old_idle
        self.assertEqual(res["window"]["cpu_seconds"], 1.0)
        self.assertEqual(
            tool.events,
            ["prepare", "close_cdp", "reset", "execute", "reconnect"],
        )

    def test_settled_mono_ends_measured_window(self):
        from lib import stress
        import time as _time

        class FakeSampler:
            def __init__(self):
                self.usage = 0
                self.anchor = None

            def mark(self):
                return {"mono": _time.monotonic(), "usage_usec": self.usage, "pss_mb": 10.0}

            def mark_nearest(self, mono):
                self.anchor = mono
                # usage at the settled instant, not the later confirmation usage
                return {"mono": mono, "usage_usec": 100, "pss_mb": 20.0}

            def window(self, start, end):
                return {"cpu_seconds": (end["usage_usec"] - start["usage_usec"]) / 1e6,
                        "peak_pss_mb": end["pss_mb"], "peak_cpu_pct": 0.0}

        class FakeTool:
            def prepare_sql(self, ui, sql):
                pass

            def close_cdp(self, ui):
                pass

            def execute(self, ui):
                pass

            def reconnect_cdp(self, ui):
                pass

        class FakeUi:
            def wait_settled(self, timeout=30.0):
                return {"ok": True}

        sampler = FakeSampler()
        tool, ui = FakeTool(), FakeUi()
        t_exec = {}

        def execute():
            t_exec["mono"] = _time.monotonic()

        def settle_fn(wait, elapsed):
            # Confirmation comes 0.4 s later; measured time must end at settled_mono.
            _time.sleep(0.4)
            return {"ok": True, "settled_mono": t_exec["mono"] + 0.15}

        res = stress.run_measured_action(
            tool, ui, sampler, lambda: None, execute,
            lambda: {"ok": True, "rows": 1, "server_ms": 1.0}, settle_fn=settle_fn,
        )
        self.assertTrue(0.10 <= res["measured_s"] <= 0.30, res["measured_s"])
        self.assertEqual(res["window"]["cpu_seconds"], 0.0001)
        self.assertEqual(res["window"]["peak_pss_mb"], 20.0)
        self.assertIsNotNone(sampler.anchor)

    def test_prepare_error_is_reported_not_raised(self):
        from lib import stress

        class FakeTool:
            def prepare_sql(self, ui, sql):
                raise RuntimeError("editor not found")

        class FakeSampler:
            def mark(self):
                return {"usage_usec": 0}

        old_idle = stress.wait_cpu_idle
        stress.wait_cpu_idle = lambda *a, **k: {"ok": True, "waited_s": 0.0}
        try:
            prep = stress.prepare_statement(FakeTool(), object(), FakeSampler(), None, "SELECT 1")
        finally:
            stress.wait_cpu_idle = old_idle
        self.assertEqual(prep["prepare_error"], "prepare failed: editor not found")
        self.assertFalse(prep["settle_ok"])
