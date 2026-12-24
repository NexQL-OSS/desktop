# NexQL Desktop performance benchmark

Runs: 2026-12-21 (startup) and 2026-12-22 (stress) for the other tools, 2026-12-24 for NexQL Desktop 0.3.0 (see [NexQL version](#nexql-version)). Machine: Intel Core i5-9300H (8 threads, 15.4 GB RAM), CachyOS Linux (kernel 7.3.9-1-cachyos), NVIDIA GTX 1660 Ti (not used by the headless displays).

## Summary

| Tool | Ready (s) | First window (ms) | Idle RAM (MB) | Idle CPU (%) | Install (MB) | Max rows loaded | Peak RAM at 100k rows (MB) | Time at 100k rows (s) | 1M-row query, default settings: time (s) / rows received | Scroll CPU (s) | 30-query burst CPU (s) | Feature score |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| NexQL Desktop 0.3.0 | **0.53** | **277** | **175.0** | **0.23** | **81.3** | **1,000,000** | **214.4** | **0.56** | 3.97 / 1,000,000 | **1.36** | **0.84** | **46.0** |
| [DbGate CE 7.4.0](https://dbgate.org) | 1.53 | **277** | 396.4 | 0.73 | 551.4 | **1,000,000** | 737.0 | 2.20 | 12.77 / 1,000,000 | 4.42 | 8.91 | 24.5 |
| [Antares SQL 1.0.0](https://antares-sql.app) | 1.77 | 770 | 445.4 | 0.97 | 360.2 | **1,000,000** | 916.3 | 2.89 | 4.66 / 102,000 | 3.56 | 12.80 | 29.0 |
| [Beekeeper Studio CE 6.3.5](https://www.beekeeperstudio.io) | 3.47 | 2,471 | 877.7 | 1.80 | 1,131.5 | 500,000 | 1,863.4 | 9.12 | 9.82 / 1,000,000 | 12.77 | 6.65 | 23.0 |
| [pgAdmin 4 9.20](https://www.pgadmin.org) | 5.16 | 334 | 608.8 | 1.40 | 711.4 | 250,000 | 2,663.0 | 16.35 | 3.26 / 1,000,000 | 13.91 | 14.32 | 40.0 |
| [DBeaver CE 26.3.1](https://dbeaver.io) | 6.07 | 3,316 | 623.6 | 0.97 | 222.2 | 250,000 | 1,086.0 | 48.35 | 2.48 / 200 | 3.33 | 33.27 | 38.5 |

Medians: 5 warm runs (startup) / 3 runs (stress). Bold = lowest in each column (highest for max rows and feature score); the 1M-row column is not ranked because DBeaver fetches 200 rows by default and pgAdmin shows 1,000 per page. Feature score: 57 features, 54 from the rivals' own feature lists and 3 that only NexQL lists (yes = 1, partial = 0.5). NexQL's entries were checked again for 0.3.0 on 2026-12-24. Full data in `data/`.

## Charts

![Horizontal bars of startup ready time: NexQL Desktop reaches a usable screen in 0.53 s, 2.9× faster than DbGate CE at 1.53 s.](charts/startup-ready.svg)

![Horizontal bars of idle memory: NexQL Desktop idles at 175.0 MB, 2.3× less than DbGate CE at 396.4 MB.](charts/startup-idle.svg)

![Line chart of peak memory vs rows loaded on a log scale: at 100,000 rows NexQL Desktop peaks at 214.4 MB, 3.4× lower than DbGate CE at 737.0 MB.](charts/ladder-peak.svg)

![Line chart of time to show rows vs rows loaded on a log scale: at 100,000 rows NexQL Desktop shows the rows in 0.56 s, 3.9× faster than DbGate CE at 2.20 s.](charts/ladder-time.svg)

![Scatter plot of feature score vs idle memory: NexQL Desktop scores 46.0 at 175.0 MB idle; pgAdmin 4 scores 40.0 (up to 45.0) at 608.8 MB.](charts/features-vs-idle.svg)

## Where NexQL does not lead

- DbGate draws its first window as fast as NexQL (277 ms each); NexQL leads only on a usable screen.
- Beekeeper Studio finishes the 30-query burst sooner (5.19 s vs 6.84 s), with more CPU time.
- At 500,000 rows NexQL 0.3.0 is slower than 0.2.3 was (2.03 s vs 1.71 s).
- Feature score is close to pgAdmin 4 (46.0 vs 40.0–45.0).
- NexQL lacks 7 features that at least one rival has:

| Feature | Category | Rivals with it | Rivals |
| --- | --- | ---: | --- |
| Localization / translated UI | platform | 5 | Antares SQL, Beekeeper Studio CE, DBeaver CE, DbGate CE, pgAdmin 4 Desktop |
| Multiple database engines (beyond PostgreSQL) | platform | 4 | Antares SQL, Beekeeper Studio CE, DBeaver CE, DbGate CE |
| PostGIS geometry / spatial viewer | data | 3 | Beekeeper Studio CE, DBeaver CE, pgAdmin 4 Desktop |
| Mock / fake data generation | data | 2 | Antares SQL, Beekeeper Studio CE |
| Web / server deployment mode | platform | 2 | DbGate CE, pgAdmin 4 Desktop |
| Grouping rows in result grid | query | 1 | DBeaver CE |
| PL/pgSQL procedural debugger | schema | 1 | pgAdmin 4 Desktop |

## How to read the stress numbers

- The load test removes row limits in DBeaver (default 200 rows) and pgAdmin 4 (default 1,000 rows per page); the "1M rows, default settings" column shows defaults.
- DBeaver measures every cell to size columns, freezing at large results.
- Antares draws a blank grid while Page Down is held, so its scroll CPU understates the work.
- Burst time includes the harness's clicking, so compare CPU.
- Connect is not compared: the work differs. NexQL runs no schema queries when connecting, while the others load the schema.
- A background app used about 7% CPU during the stress runs.
- NexQL keeps part of a large result in encrypted files on disk (about 490 pages at 1M rows). That is part of why its memory stays low.
- One machine, Linux only.

## Method

- Each app ran headless in its own gamescope display.
- Memory is the summed PSS of the app's processes; CPU comes from its cgroup.
- A hard 6 GB memory limit applied per app.
- PostgreSQL 17 ran on localhost with a 1M-row table.
- Rows were confirmed on the server with pg_stat_statements.
- A run counts only if the result is on screen.
- No app connects at startup.
- "Max rows loaded" is the largest of 10k/50k/100k/250k/500k/1M that passed in most runs; a step fails on crash, the memory limit, >120 s, or >5 s of unresponsiveness.

## Reproduce

```bash
python3 bench/fetch_apps.py          # download the pinned app versions
python3 bench/bench.py pg seed       # start PostgreSQL 17 in podman and load the data
python3 bench/bench.py run
python3 bench/bench.py stress --runs 3
python3 bench/dashboard.py publish --stress <raw.json files>
```

## NexQL version

NexQL Desktop 0.3.0, the published Linux build, measured on 2026-12-24 with kernel 7.4.0. The other tools were measured on the same machine with kernel 7.3.9. Install size is the program file.

Before 0.3.0 this page showed 0.2.3 (measured 2026-12-21 and 2026-12-22): 725.6 MB peak and 4.20 s at 1M rows, 279.1 MB and 0.76 s at 100k rows, 180.9 MB idle. The full data is in the history of this folder.
