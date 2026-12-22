# NexQL Desktop benchmark harness — Phase 1

Reproducible Linux benchmark of PostgreSQL GUI clients:
NexQL Desktop, pgAdmin 4 Desktop, DBeaver CE, Beekeeper Studio CE, DbGate CE
and Antares SQL. Phase 1 measures install size, startup time, idle memory/CPU
and the catalog query load an app puts on Postgres when it connects at startup.
GUI-driven scenarios (typing a query, 1M-row result) are Phase 2 and deliberately
not built here.

## Quick start

```bash
python3 bench/bench.py selftest          # pure stdlib unit tests, launches nothing
python3 bench/bench.py fetch             # download/extract into bench/apps/ (sha256 verified)
python3 bench/bench.py pg up
python3 bench/bench.py pg seed           # idempotent fixture (marker bench_meta.seed_version)
python3 bench/bench.py run --runs 3      # 1 `first` + 3 `warm` runs per tool
python3 bench/bench.py report <results-dir>   # re-render summary.md from raw.json
```

`run` options: `--tools nexql,dbeaver` (subset), `--runs N` (warm runs per tool,
default 1), `--modes first,warm` (default both). Results land in
`results/<UTC timestamp>/`: `raw.json` (all samples), `summary.md`, and
`<tool>/<mode>-<run>/settled.png` plus `app.log` (and `stderr_tail.txt` on
failure). `run` prints flushed progress lines with tool, mode, run, ok/error
and elapsed seconds, so a background run can be followed. `results/*` is
gitignored except `.gitkeep`; `bench/apps/` is gitignored too.

NexQL Desktop is not downloaded: `NEXQL_BIN` defaults to
`bench/apps/nexql/nexql-desktop` (the worktree's release build; override with
`NEXQL_BIN=<path>`). If it is missing, NexQL is marked `skipped`.

Requirements: Linux, Python 3.12+ stdlib only (no third-party Python packages),
`gamescope` 3.17, `xdotool`, `maim`, ImageMagick `magick`, `podman` with
`docker.io/library/postgres:17` pulled, `bsdtar`/`zstd`/`tar --zstd` for
`.deb` extraction, and `uv` (only for pgAdmin's standalone CPython 3.12).
No sudo, no system installs. `bench/install_pgadmin_aur.sh` is an optional
user-run AUR alternative (`yay -S pgadmin4-desktop`, launch path
`/usr/pgadmin4/bin/pgadmin4`).

## What each metric means

For every (tool, mode, run) the harness records:

| Metric | Meaning |
| --- | --- |
| `install_bytes` | apparent size (`du -sb`) of the extracted app dir; for NexQL, the binary size. AppImages are unpacked once with `--appimage-extract` and `AppRun` is launched from `squashfs-root`. pgAdmin includes `bench/apps/pgadmin4/python` (standalone CPython 3.12). |
| `download_bytes` | verified download size from `apps.lock.json` (0 for NexQL, which is a local build; includes pgAdmin's server/libpq5 debs and DBeaver's Maven driver graph). |
| `t_window_ms` | spawn → first visible top-level window: `xdotool search --onlyvisible --name <adapter regex>`; if the title never matches, falls back to the first visible window (recorded as `window_fallback`). |
| `t_settled_ms` | spawn → screen stops changing: every 250 ms capture the topmost visible app window, resize to 480×270 gray (`magick ... gray:-`), hash; uniform/blank pre-paint frames are skipped; settled at the first of 4 identical frames in a row (1 s stable). pgAdmin waits for a ≥900 px-wide window so its smaller same-title splash does not count. Timeout 60 s. `settled.png` is the full-size topmost window at settle time. |
| `idle_pss_mb` / `peak_pss_mb` | 5 s after settle, sample PSS (`/proc/<pid>/smaps_rollup`) summed over the whole process tree (children via `/proc/<pid>/task/*/children` plus every pid in the root's process group/session, closure) once a second for 30 s. Reported values are the median sample (idle) and max sample (peak); `process_count` is the median pid count. |
| `idle_cpu_pct` | over the same 30 s window, sum of positive per-pid `utime+stime` deltas (`/proc/<pid>/stat`, missing/exiting pids skipped) divided by wall time × `SC_CLK_TCK`, as % of one core. |
| `pg_backends` | sampled after the idle window for EVERY tool in both modes: `pg_stat_activity` rows for database `bench`, excluding the harness's own psql session (`application_name='bench-harness'`) and `pg_backend_pid()`. Must be `0`; any startup connection fails the run. PG queries/exec ms are no longer measured or shown in `summary.md`. |

All samples (`pss_samples_mb`, `process_count_samples`, CPU tick delta, window
and settle timings) plus `loadavg_before` (`os.getloadavg()` before each run)
are kept in `raw.json`. `summary.md` reports the median and min–max across
successful runs per mode; failed runs are excluded from medians.

## Isolation, classification and safety

- Every app runs inside its own `gamescope --backend headless -W 1920 -H 1080`
  nested display. A wrapper writes `$DISPLAY` to a file; the harness reads that
  file and refuses to launch unless `DISPLAY` equals it and `WAYLAND_DISPLAY`
  is absent from the launch env. It never falls back to the real display.
- Each (tool, run) gets a fresh temp `HOME`, `XDG_CONFIG_HOME`,
  `XDG_DATA_HOME`, `XDG_CACHE_HOME`, `XDG_STATE_HOME` and a private
  `XDG_RUNTIME_DIR`. The user's real configs are not read or written.
- Apps are started in their own session (`start_new_session=True`); cleanup
  signals the app's process group/session and descendants (pids only, never by
  name), escalates to SIGKILL after the grace timeout, then does the same for
  gamescope and its gamescopereaper child.
- `first` = fresh profile (first-run dialogs kept). `warm` = a copy of the
  profile left by the previous run (first warm = the successful first run;
  each warm run updates the snapshot), including its caches, with first-run
  blockers marked handled as a user who clicked through them once would have
  them. Page cache is not dropped (needs root).
- A run is `ok` only if the settled top-level window matches the tool's
  `main_title_regex` (or its expected first-run dialog in `first` mode only),
  does not match `blocking_title_regex` (e.g. `Driver settings`, `Fatal
  Error`, `Authentication`), and has `pg_backends == 0`. Any `pg_backends > 0`
  fails with `connected at startup`; a blocking dialog still fails as
  `blocked by dialog: <title>`. Failed runs are listed in `summary.md` but
  excluded from its medians.

## Per-tool adapters and preseeded connection

All tools get one preseeded connection: `127.0.0.1:55432`, user `postgres`,
password `bench`, database `bench`.

| Tool | Version | Launch | Native preseed | Startup connect | Default result fetch limit |
| --- | --- | --- | --- | --- | --- |
| NexQL Desktop | 0.2.3 | `NEXQL_BIN` (default `bench/apps/nexql/nexql-desktop`) | `~/.config/nexql/config.toml` with `[profiles.bench]` (`password_file` in isolated home); warm writes `settings.json` `onboarding_done=true` and drops the encrypted UI state saved by onboarding | none (`connect_at_startup` defaults off; stress clicks Connect) | unlimited by default (`max_rows` blank = unlimited) |
| pgAdmin 4 Desktop | 9.20 | `usr/pgadmin4/bin/pgadmin4 --no-sandbox` | `~/.pgadmin/servers.json` + `~/.pgpass`; warm disables the master-password modal via `config_distro.py` and imports `servers.json` with pgAdmin's `setup.py load-servers` CLI when the profile DB exists | no | 1000 rows per batch (`DATA_RESULT_ROWS_PER_PAGE` in `web/config.py`) |
| DBeaver CE | 26.3.1 | `dbeaver -nosplash -reuseWorkspace -data <home>/.../workspace6` (no `-con`) | `<workspace6>/General/.dbeaver/data-sources.json` with `configuration.user`/`configuration.password`, saved connection `bench`, no connect-on-startup flag; pinned Maven driver jar/pom graph + `<workspace6>/.metadata/.config/drivers.xml`; `JAVA_TOOL_OPTIONS=-Duser.home=<home>` isolates JVM paths; warm drops workbench restore files | no | 200 rows per result segment; JDBC fetch size 200 (`resultset.maxrows`, `resultset.fetch.size`) |
| Beekeeper Studio CE | 6.3.5 | `squashfs-root/AppRun --no-sandbox` | `~/.config/beekeeper-studio/app.db` SQLite `saved_connection` row; warm clears `used_connection` and sets `onboardingNotyShown` when tables exist | no | 50000 (`[ui.queryEditor] maxResults` in bundled `default.config.ini`) |
| DbGate CE | 7.4.0 | `squashfs-root/AppRun --no-sandbox` | `~/.dbgate/connections.jsonl` + `~/.dbgate/settings.json` (`app.autoUpdateMode=skip`); EULA marker `~/.config/DbGate/eulaAccepted`; warm clears Electron Local/Session Storage | no | unlimited by default (`sqlEditor.limitRows` empty) |
| Antares SQL | 1.0.0 | `squashfs-root/AppRun --no-sandbox` | `~/.config/Antares/connections.json` with empty `lastConnections` + `session` key file; EULA marker `~/.config/Antares/eulaAccepted`; warm clears Electron Local/Session Storage | no | 100000 rows (`query_results_limit` default `1e5`) |

`tools.py` holds each adapter, including a docstring with the source URL for
its default result fetch limit.

## Known caveats and fairness notes

- **No page-cache drop** (needs root). Warm runs reuse the previous profile
  and caches; startup is genuinely warm, idle memory is from a settled app.
- **Screen capture**: this host's ImageMagick 7.1.2 is built without the X11
  delegate, so `import -window root` fails; in addition the gamescope headless X
  root does not composite Xwayland client windows and is blank. The harness
  therefore captures the topmost visible app window with
  `maim --hidecursor -i <id>` and resizes to 480×270 gray with `magick`.
  The spec's `import -window root -resize 480x270 gray:-` is not usable here.
- **AppImage extraction**: install size includes the unpacked squashfs tree
  (Beekeeper ~1.2 GB, DbGate ~553 MB, Antares ~361 MB), not the compressed
  AppImage; `download_bytes` is the compressed verified download. AppRun is
  launched directly, avoiding FUSE.
- **Electron sandbox**: all Electron apps run with `--no-sandbox` (no setuid
  helper in the extracted tree).
- **AppImage wrapper EULA**: DbGate and Antares AppRuns gate first launch on a
  GPL EULA marker (`$XDG_CONFIG_HOME/<App>/eulaAccepted`); the harness
  pre-accepts that packaging prompt so the app itself can start. This is not
  the app's own first-run UI.
- **DbGate**: `first` shows the New Connection tab + anonymous-usage-analytics
  consent modal (part of first-run); `warm` passes `USAGE_ANALYTICS=false`
  (documented override) so the modal does not block the UI. DbGate does not
  auto-connect on startup; PG backends are sampled and expected to be 0.
- **DBeaver**: the JVM takes `user.home` from passwd, so the harness sets
  `JAVA_TOOL_OPTIONS=-Duser.home=<isolated home>`; the launcher re-execs java
  and the process-tree walk follows it. `first` shows the mandatory Product
  Configuration wizard (blocking the workbench and thus startup connection;
  it is the expected first-run dialog and is allowed only in `first`); `warm`
  writes `DBeaverData/settings/product-config.json` so the wizard is complete.
  DBeaver normally prompts before downloading its PostgreSQL JDBC driver; the
  harness prestages the exact pinned resolved Maven graph (15 jars + 22 POMs,
  `apps.lock.json` `extra_artifacts`) and the workspace `drivers.xml` that
  references those files so a later manual connection needs no download dialog.
  DBeaver is launched without `-con`, and the saved `bench` connection has no
  connect-on-startup flag; warm runs also drop Eclipse workbench restore state.
  The bundled JRE means JVM/JIT warm-up is part of the numbers.
- **pgAdmin 4 Desktop**: the extracted noble `.deb` ships no Ubuntu system
  libraries and its venv python3 symlink points to `/usr/bin/python3.12`
  (absent here). `fetch_apps.py` installs a standalone CPython 3.12 via `uv`
  into `bench/apps/pgadmin4/python` (`UV_PYTHON_INSTALL_DIR`, `--no-bin`),
  repoints only the extracted `venv/bin/python3`, rewrites `home`/`executable`
  in `venv/pyvenv.cfg`, and extracts the pgdg `libpq5` deb; `LD_LIBRARY_PATH`
  exposes libpq. That standalone Python is counted in pgAdmin's
  `install_bytes` (a distro normally supplies it). `first` shows the desktop
  master-password modal (part of first-run); `warm` sets
  `MASTER_PASSWORD_REQUIRED=False` / `USE_OS_SECRET_STORAGE=False` via
  `config_distro.py` and imports `servers.json` with `setup.py load-servers`
  when the profile DB exists. `bench/install_pgadmin_aur.sh` is the user-run
  AUR alternative.
- **NexQL Desktop**: first run shows the onboarding/settings screen; warm sets
  `onboarding_done=true` and drops the encrypted UI state saved by that
  onboarding run so no saved tabs/workspace reopen. The worktree build
  (`bench/apps/nexql/nexql-desktop`) has `connect_at_startup` default off:
  it opens on `bench` unconnected, so `pg_backends == 0` and Phase 1 passes.
  Stress clicks the Explorer Connect button and waits for a backend; warm
  state is dropped so it starts on the default workspace. Released 0.2.3
  still connects at launch; use `NEXQL_BIN` with the worktree build.
- **Antares**: first run shows the changelog settings modal once
  (`cached_version` empty); the first run persists `cached_version=1.0.0`, so
  warm runs skip it. No startup auto-connect.
- **Beekeeper**: first run shows the Welcome pane and onboarding toast; the
  preseeded `bench` connection appears in Saved. Warm snapshots reuse the first
  run's DB and mark `onboardingNotyShown`; a synthetic warm-only profile (no
  first run) may still show the non-blocking onboarding toast. No startup
  auto-connect.

## apps.lock.json

Pins each contender as `{version, url, sha256, size_bytes, kind}` (+
`extra_artifacts`: pgAdmin's server and libpq5 debs, DBeaver's 37-file Maven
driver jar/pom graph). `fetch_apps.py` downloads into
`bench/apps/<tool>/download/`, verifies sha256/size, and extracts into
`bench/apps/<tool>/app/` idempotently. NexQL is `kind: local-binary` (sha256
checked in place, not copied). pgAdmin's standalone CPython 3.12.16 is
installed with `uv python install 3.12 --no-bin` into
`bench/apps/pgadmin4/python`. Versions fetched on 2026-12-21:

- pgAdmin 4: 9.20 (pgadmin4-desktop + pgadmin4-server + libpq5 noble .debs, official apt pool)
- DBeaver CE: 26.3.1 (`dbeaver-ce-26.3.1-linux-x86_64.tar.gz`)
- Beekeeper Studio CE: 6.3.5 (`Beekeeper-Studio-6.3.5.AppImage`)
- DbGate CE: 7.4.0 (`dbgate-7.4.0-linux_x86_64.AppImage`)
- Antares SQL: 1.0.0 (`Antares-1.0.0-linux_x86_64.AppImage`)

## Phase 2 stress tests

`python3 bench/bench.py stress [--tools a,b] [--scenarios connect,shipped_1m,ladder,scroll,burst] [--runs N] [--mem-limit 6G] [--ladder-ns 10000,50000,100000,250000,500000,1000000]`
runs memory-guarded UI scenarios and writes `results/stress-<stamp>/raw.json`, `summary.md`
and per-step screenshots. Every app and its helpers run inside
`systemd-run --user --scope --quiet --collect --unit=nexql-bench-<unique> -p MemoryMax=<limit>
-p MemorySwapMax=0 -- <argv>`; `MemAvailable` must be >= limit + 2 GB before each run.
The scope cgroup `memory.events` (including a 20 ms watchdog so an OOM is caught before
`--collect` removes the scope), `cpu.stat` usage_usec and `cgroup.procs` PSS are sampled
(5 Hz CPU, 2 Hz PSS, sampling cost recorded). Per-run tmp/profile dirs are under
`bench/.tmp/` (gitignored) and removed after each run.

Scenarios: `connect` (backend + settled + catalog queries), `shipped_1m` (shipped limits
`SELECT * FROM public.wide`), `ladder` (uncapped `LIMIT n` ascending, stops at first
failure; row cap/OOM/timeout/unresponsive classify max load), `scroll` (hold Page Down
10 s on the 100k result; frames changed/s with ~4 Hz capture ceiling), `burst` (30
back-to-back `LIMIT 1000` queries; PSS before/after, queries reached server).
Server verification resets `pg_stat_statements` before each query and counts rows sent
including cursor FETCH; active queries are matched in `pg_stat_activity`. `summary.md`
has one table per scenario (medians/min-max, failed runs excluded), a max-load table with
failure reasons, and caveats; Phase 1 `summary.md` output is unchanged.

### Phase 2b measurement and drivers

The adapter API is `prepare_sql(ui, sql)` (editor holds exactly the one statement;
old text is cleared) and `execute(ui)` (one real click or key). Scenarios run
`prepare_sql` -> close CDP -> `wait_settled` -> CPU-idle wait (<5% of a core for 1 s,
max 15 s) -> reset pg stats -> mark/t0 -> `execute` -> wait -> mark/end, so typing,
API calls and CDP setup are outside the measured window. Burst prepares once and
records `harness_wait_s`, `harness_poll_cost_ms` (persistent psql poller, 20 ms
interval), `execute_action_ms` per action and `prepare_*`; raw.json carries these
so harness overhead is separable from tool time.

CDP tools (`bench/lib/cdp.py`, stdlib HTTP `/json` + RFC6455 client; masked client
frames, 126/127 lengths, fragmented messages, request ids) are driven with
`Runtime.evaluate`, `Input.dispatchMouseEvent`, `Input.insertText` and
`Input.dispatchKeyEvent`; no Runtime/DOM/Network event domain is enabled. The
WebSocket is closed before each measured window and reconnected after it.
`--remote-debugging-port=<free port>` and `--ozone-platform=x11` are added only by
stress, never Phase 1.

- **DbGate**: connect double-clicks the saved `bench` row; New query -> Query menu ->
  Ace `setValue`; execute clicks `QueryTab_executeButton`. Limit `sqlEditor.limitRows`
  (`~/.dbgate/settings.json`; blank = unlimited; shipped untouched).
- **Beekeeper**: connect double-clicks `bench`; Ctrl+T opens a query; CodeMirror
  content is replaced via CDP select-all + `Input.insertText`; execute F5
  (`[keybindings.queryEditor] primaryQueryAction = f5`). Limit
  `[ui.queryEditor] maxResults` in `~/.config/beekeeper-studio/user.config.ini`
  (bundled default 50000; uncapped 10000000).
- **Antares**: Connect button; `a.tab-add`; CodeMirror replace + F5 (Run or reload).
  Limit `query_results_limit` in `~/.config/Antares/settings.json` (default 1e5;
  uncapped 0 = no limit).
- **NexQL Desktop**: `connect_at_startup` is off in the worktree build; the driver
  clicks Connect, clears the editor with End/Down/End/BackSpace, types SQL (KP_Multiply
  for `*`) and executes with one click on Run. No cap.
- **DBeaver**: double-click `bench`, SQL toolbar opens the script, clear/type SQL and
  click Execute SQL Statement. Limits in
  `org.jkiss.dbeaver.core.prefs`: `resultset.maxrows` 200->0 and
  `resultset.fetch.size` 200->10000. Settle compares only the results-grid crop
  `(330,430,780,300)` at `FRAME_TOL = 0.0006` (4 stable frames) to ignore editor
  blinking while still catching grid changes.
- **pgAdmin 4**: connect expands Servers, selects `bench`, clicks Connect & Open Query
  Tool and fills the password modal; limits `DATA_RESULT_ROWS_PER_PAGE = 1000000` in
  `~/.config/pgadmin4/config_distro.py` (default 1000 in web/config.py). Query Tool
  opening/CodeMirror driving is NOT yet working end to end (see REPORT.md).

Modifier shortcuts and clipboard paste do not reach GPUI/SWT through this nested
gamescope Xwayland, so NexQL/DBeaver type unmodified SQL (with `KP_Multiply` for `*`).
