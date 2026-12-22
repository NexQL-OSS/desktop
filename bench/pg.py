#!/usr/bin/env python3
"""Start, seed and query the benchmark Postgres (podman container, port 55432).

Seeding is idempotent: a marker table `bench_meta(seed_version)` records the
fixture version and seeding is skipped when it already matches.
"""

from __future__ import annotations

import shutil
import socket
import subprocess
import sys
import time
from pathlib import Path

CONTAINER = "nexql-bench-pg"
IMAGE = "postgres:17"
HOST = "127.0.0.1"
PORT = 55432
DB = "bench"
USER = "postgres"
PASSWORD = "bench"
SEED_VERSION = "1"
HARNESS_APP = "bench-harness"

BENCH_DIR = Path(__file__).resolve().parent


def _run(cmd: list[str], *, input_text: str | None = None, check: bool = True,
         timeout: int = 600) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        input=input_text,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=check,
        timeout=timeout,
    )


def container_exists() -> bool:
    return _run(["podman", "container", "exists", CONTAINER], check=False).returncode == 0


def container_running() -> bool:
    res = _run(["podman", "inspect", "-f", "{{.State.Running}}", CONTAINER], check=False)
    return res.returncode == 0 and res.stdout.strip() == "true"


def _detached() -> list[str]:
    """Prefix that starts the container under the user's systemd instance.

    A container started from a sandboxed shell (e.g. a coding agent) inherits its
    seccomp filter; when that sandbox exits, open() in Postgres fails with ENOSYS.
    """
    if shutil.which("systemd-run"):
        # KillMode=process: otherwise systemd kills podman's rootless port
        # forwarder when `podman start` returns, and the host port refuses.
        return ["systemd-run", "--user", "--wait", "--collect", "-q",
                "-p", "KillMode=process"]
    return []


def _host_port_open() -> bool:
    try:
        with socket.create_connection((HOST, PORT), timeout=1):
            return True
    except OSError:
        return False


def up() -> None:
    if not container_exists():
        _run(
            [
                *_detached(),
                "podman",
                "run",
                "-d",
                "--name",
                CONTAINER,
                "-p",
                f"{HOST}:{PORT}:5432",
                "-e",
                f"POSTGRES_PASSWORD={PASSWORD}",
                "-e",
                f"POSTGRES_DB={DB}",
                IMAGE,
                "-c",
                "shared_preload_libraries=pg_stat_statements",
                "-c",
                "pg_stat_statements.track=all",
            ]
        )
    elif not container_running():
        _run([*_detached(), "podman", "start", CONTAINER])

    deadline = time.monotonic() + 90
    while time.monotonic() < deadline:
        res = psql_raw("SELECT 1;", check=False)
        if res.returncode == 0 and res.stdout.strip() == "1" and _host_port_open():
            print(f"{CONTAINER} ready on {HOST}:{PORT}, database {DB}")
            return
        time.sleep(0.5)
    raise RuntimeError(f"{CONTAINER} did not become ready (podman logs {CONTAINER})")


def down() -> None:
    if container_exists() and container_running():
        _run(["podman", "stop", "-t", "10", CONTAINER])
        print(f"stopped {CONTAINER}")
    else:
        print(f"{CONTAINER} is not running")


def psql_raw(sql: str, *, application_name: str = HARNESS_APP,
              check: bool = True, timeout: int = 3600) -> subprocess.CompletedProcess[str]:
    return _run(
        [
            "podman",
            "exec",
            "-i",
            "-e",
            f"PGPASSWORD={PASSWORD}",
            "-e",
            f"PGAPPNAME={application_name}",
            CONTAINER,
            "psql",
            "-h",
            HOST,
            "-U",
            USER,
            "-d",
            DB,
            "-X",
            "-q",
            "-A",
            "-t",
            "-v",
            "ON_ERROR_STOP=1",
            "-f",
            "-",
        ],
        input_text=sql,
        check=check,
        timeout=timeout,
    )


def psql(sql: str, *, application_name: str = HARNESS_APP, check: bool = True,
         timeout: int = 3600) -> str:
    res = psql_raw(sql, application_name=application_name, check=check, timeout=timeout)
    return res.stdout.strip()


def wide_sql() -> str:
    return """
DROP TABLE IF EXISTS public.wide;
CREATE TABLE public.wide (
    id bigint PRIMARY KEY,
    c_int int,
    c_bigint bigint,
    c_numeric numeric(12,2),
    c_text text,
    c_varchar varchar(64),
    c_ts timestamptz,
    c_date date,
    c_bool boolean,
    c_jsonb jsonb,
    c_uuid uuid,
    c_arr text[],
    c_int2 smallint,
    c_big2 bigint,
    c_num2 numeric(18,4),
    c_text2 text,
    c_vc2 varchar(32),
    c_ts2 timestamptz,
    c_date2 date,
    c_bool2 boolean
);
INSERT INTO public.wide
SELECT g,
       (g % 1000)::int,
       g::bigint * 1000003,
       round(((g % 100000) / 100.0)::numeric, 2),
       'text-' || g,
       'vc-' || (g % 10000),
       timestamptz '2020-01-01 00:00:00+00' + (g || ' seconds')::interval,
       date '2020-01-01' + (g % 3650),
       (g % 2 = 0),
       jsonb_build_object('id', g, 'tag', 'v' || (g % 100), 'ok', (g % 2 = 0)),
       md5(g::text)::uuid,
       ARRAY['a' || (g % 10), 'b' || (g % 5), 'c'],
       (g % 32767)::smallint,
       g::bigint * 7,
       round((g % 1000)::numeric / 1000, 4),
       'more-' || (g % 50000),
       'v2-' || (g % 1000),
       timestamptz '2021-06-01 00:00:00+00' + ((g % 100000) || ' seconds')::interval,
       date '2021-01-01' + (g % 1000),
       (g % 3 = 0)
FROM generate_series(1, 1000000) g;
ANALYZE public.wide;
"""


def catalog_load_sql() -> str:
    lines = [
        "DROP SCHEMA IF EXISTS catalog_load CASCADE;",
        "CREATE SCHEMA catalog_load;",
        "BEGIN;",
    ]
    for i in range(1, 501):
        t = f"catalog_load.t{i:03d}"
        lines.append(
            f"CREATE TABLE {t} ("
            "id bigint PRIMARY KEY, c1 int, c2 bigint, c3 text, c4 varchar(32), "
            "c5 timestamptz, c6 date, c7 bool, c8 numeric(10,2), c9 jsonb);"
        )
        lines.append(f"CREATE INDEX idx_t{i:03d}_c3 ON {t} (c3);")
    for i in range(1, 101):
        src = f"catalog_load.t{(i % 500) + 1:03d}"
        lines.append(
            f"CREATE VIEW catalog_load.v{i:03d} AS "
            f"SELECT id, c1, c3, c8 FROM {src} WHERE c7;"
        )
    for i in range(1, 201):
        lines.append(
            f"CREATE FUNCTION catalog_load.f{i:03d}(x integer) RETURNS integer "
            f"LANGUAGE plpgsql AS $$ BEGIN RETURN x + {i}; END $$;"
        )
    lines.append("COMMIT;")
    return "\n".join(lines) + "\n"


def seed_version_present() -> str | None:
    res = psql_raw(
        "SELECT seed_version FROM bench_meta LIMIT 1;",
        check=False,
    )
    if res.returncode != 0:
        return None
    return res.stdout.strip() or None


def seed() -> None:
    # Deterministic row order for every tool (idempotent, also applied to an
    # already-seeded database). New connections inherit these database settings.
    psql(
        "ALTER DATABASE bench SET synchronize_seqscans = off;\n"
        "ALTER DATABASE bench SET max_parallel_workers_per_gather = 0;\n"
    )
    current = seed_version_present()
    if current == SEED_VERSION:
        print(f"seed v{SEED_VERSION} already present; skipping")
        return

    print("seeding: pg_stat_statements, pgbench -i -s 20, wide (1M rows), catalog_load")
    psql("CREATE EXTENSION IF NOT EXISTS pg_stat_statements;")

    res = _run(
        [
            "podman",
            "exec",
            "-e",
            f"PGPASSWORD={PASSWORD}",
            "-e",
            f"PGAPPNAME={HARNESS_APP}",
            CONTAINER,
            "pgbench",
            "-h",
            HOST,
            "-U",
            USER,
            "-i",
            "-s",
            "20",
            DB,
        ],
        check=False,
        timeout=1800,
    )
    if res.returncode != 0:
        raise RuntimeError(f"pgbench -i failed: {res.stderr[-2000:]}")
    print("  pgbench scale 20 done")

    psql(wide_sql())
    print("  public.wide done")
    psql(catalog_load_sql())
    print("  catalog_load done")

    psql(
        "CREATE TABLE IF NOT EXISTS bench_meta (seed_version text PRIMARY KEY);\n"
        "DELETE FROM bench_meta;\n"
        f"INSERT INTO bench_meta VALUES ('{SEED_VERSION}');\n"
        "ANALYZE;\n"
    )
    print(f"seed v{SEED_VERSION} complete")


# --- metrics helpers -------------------------------------------------------


def psql_query(sql: str) -> str:
    """Run a harness query (tagged application_name=bench-harness)."""
    return psql(sql, application_name=HARNESS_APP)


def pg_stat_reset() -> None:
    psql_query("SELECT pg_stat_statements_reset();")


def pg_stat_totals() -> tuple[int, float]:
    out = psql_query(
        "SELECT COALESCE(sum(calls), 0) || '|' || COALESCE(sum(total_exec_time), 0) "
        "FROM pg_stat_statements;"
    )
    calls, ms = out.split("|", 1)
    return int(calls), float(ms)


def pg_backends() -> int:
    out = psql_query(
        "SELECT count(*) FROM pg_stat_activity "
        f"WHERE datname = '{DB}' AND pid <> pg_backend_pid() "
        f"AND coalesce(application_name, '') <> '{HARNESS_APP}';"
    )
    return int(out)


def measure_harness_baseline() -> tuple[int, float]:
    """Footprint of the harness's own reset+read sequence with no app running."""
    pg_stat_reset()
    return pg_stat_totals()


def main(argv: list[str]) -> int:
    if len(argv) < 2 or argv[1] not in ("up", "seed", "down"):
        print("usage: bench.py pg up|seed|down", file=sys.stderr)
        return 2
    action = argv[1]
    if action == "up":
        up()
    elif action == "seed":
        up()
        seed()
    elif action == "down":
        down()
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
