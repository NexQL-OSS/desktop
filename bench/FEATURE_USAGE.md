# Feature score vs resource usage

Generated from `bench/features.json` (57 features) and Phase 1 `raw.json` (2026-12-21T14:16:29+00:00); medians over ok **warm** runs only (run failures excluded).

Machine: Intel(R) Core(TM) i5-9300H CPU @ 2.40GHz (8 cores), 15.4 GB RAM, 7.3.9-1-cachyos.

Scoring: `yes` = 1, `partial` = 0.5, all other values (`paid`, `planned`, `no`, `unknown`) = 0. Free editions only; `paid` counts as not available. `coverage %` = score / number of rows in the set (partial counts 0.5).

Feature sets: **all** = every row; **2+ tools** = rows that at least 2 of the 6 tools have (`yes` or `partial`); **PostgreSQL-only** = all rows minus `platform` category and the `multi-engine` row.

**Per-feature numbers are a rough efficiency index** (metric divided by feature score), not a measured cost of each feature; a tool with more features divides the same launch/idle cost over more features. A dash means the score is 0.

## Measured medians (ok warm runs only)

| Tool | Version | Install MB | Idle PSS MB | Ready ms | Idle CPU % | OK warm runs |
|---|---|---:|---:|---:|---:|---:|
| NexQL Desktop | 0.2.3 | 76.1 | 180.9 | 533 | 0.23 | 5/5 |
| pgAdmin 4 | 9.20 | 711.4 | 608.8 | 5160 | 1.40 | 5/5 |
| DBeaver CE | 26.3.1 | 222.2 | 623.6 | 6070 | 0.97 | 5/5 |
| Beekeeper Studio CE | 6.3.5 | 1131.5 | 877.7 | 3473 | 1.80 | 5/5 |
| DbGate CE | 7.4.0 | 551.4 | 396.4 | 1529 | 0.73 | 5/5 |
| Antares SQL | 1.0.0 | 360.2 | 445.4 | 1773 | 0.97 | 5/5 |

## Set: All rows (57 rows)

| Rank | Tool | Score | Coverage % | Score range (unknown 0..1) | Idle MB/feature* | Installed MB/feature* | Ready ms/feature* | Idle CPU %/feature* |
|---|---|---:|---:|---|---:|---:|---:|---:|
| 1 | NexQL Desktop | 43.5 | 76.3% | 43.5–43.5 | 4.2 | 1.7 | 12 | 0.005 |
| 2 | pgAdmin 4 | 40.0 | 70.2% | 40.0–45.0 | 15.2 | 17.8 | 129 | 0.035 |
| 3 | DBeaver CE | 38.5 | 67.5% | 38.5–41.5 | 16.2 | 5.8 | 158 | 0.025 |
| 4 | Antares SQL | 29.0 | 50.9% | 29.0–31.0 | 15.4 | 12.4 | 61 | 0.033 |
| 5 | DbGate CE | 24.5 | 43.0% | 24.5–29.5 | 16.2 | 22.5 | 62 | 0.030 |
| 6 | Beekeeper Studio CE | 23.0 | 40.4% | 23.0–26.0 | 38.2 | 49.2 | 151 | 0.078 |

Range check: ranking changes when all unknowns count as 1 — nexql > pgadmin4 > dbeaver > antares > dbgate > beekeeper (unknown=0) -> pgadmin4 > nexql > dbeaver > antares > dbgate > beekeeper (unknown=1).

## Set: Rows at least 2 tools have (50 rows)

| Rank | Tool | Score | Coverage % | Score range (unknown 0..1) | Idle MB/feature* | Installed MB/feature* | Ready ms/feature* | Idle CPU %/feature* |
|---|---|---:|---:|---|---:|---:|---:|---:|
| 1 | NexQL Desktop | 40.0 | 80.0% | 40.0–40.0 | 4.5 | 1.9 | 13 | 0.006 |
| 2 | pgAdmin 4 | 39.0 | 78.0% | 39.0–44.0 | 15.6 | 18.2 | 132 | 0.036 |
| 3 | DBeaver CE | 37.5 | 75.0% | 37.5–40.5 | 16.6 | 5.9 | 162 | 0.026 |
| 4 | Antares SQL | 29.0 | 58.0% | 29.0–31.0 | 15.4 | 12.4 | 61 | 0.033 |
| 5 | DbGate CE | 24.5 | 49.0% | 24.5–29.5 | 16.2 | 22.5 | 62 | 0.030 |
| 6 | Beekeeper Studio CE | 23.0 | 46.0% | 23.0–26.0 | 38.2 | 49.2 | 151 | 0.078 |

Range check: ranking changes when all unknowns count as 1 — nexql > pgadmin4 > dbeaver > antares > dbgate > beekeeper (unknown=0) -> pgadmin4 > dbeaver > nexql > antares > dbgate > beekeeper (unknown=1).

## Set: PostgreSQL-only rows (no multi-engine, no platform rows) (49 rows)

| Rank | Tool | Score | Coverage % | Score range (unknown 0..1) | Idle MB/feature* | Installed MB/feature* | Ready ms/feature* | Idle CPU %/feature* |
|---|---|---:|---:|---|---:|---:|---:|---:|
| 1 | NexQL Desktop | 39.5 | 80.6% | 39.5–39.5 | 4.6 | 1.9 | 14 | 0.006 |
| 2 | pgAdmin 4 | 38.0 | 77.6% | 38.0–40.0 | 16.0 | 18.7 | 136 | 0.037 |
| 3 | DBeaver CE | 36.0 | 73.5% | 36.0–37.0 | 17.3 | 6.2 | 169 | 0.027 |
| 4 | Antares SQL | 24.5 | 50.0% | 24.5–26.5 | 18.2 | 14.7 | 72 | 0.039 |
| 5 | DbGate CE | 20.5 | 41.8% | 20.5–23.5 | 19.3 | 26.9 | 75 | 0.036 |
| 6 | Beekeeper Studio CE | 18.5 | 37.8% | 18.5–20.5 | 47.4 | 61.2 | 188 | 0.097 |

Range check: ranking changes when all unknowns count as 1 — nexql > pgadmin4 > dbeaver > antares > dbgate > beekeeper (unknown=0) -> pgadmin4 > nexql > dbeaver > antares > dbgate > beekeeper (unknown=1).

## Ranking stability

Baseline ranking (partial = 0.5, unknowns = 0):

- `all`: nexql > pgadmin4 > dbeaver > antares > dbgate > beekeeper
- `shared2`: nexql > pgadmin4 > dbeaver > antares > dbgate > beekeeper
- `pg_only`: nexql > pgadmin4 > dbeaver > antares > dbgate > beekeeper

- Partial at 0.25: ranking changes — `shared2`: nexql > pgadmin4 > dbeaver > antares > dbgate > beekeeper -> pgadmin4 > nexql > dbeaver > antares > dbgate > beekeeper.
- Partial at 0.75: no ranking change in any set (baseline order holds).
- Category-equal weighting: no ranking change in any set (baseline order holds).

## Unknown cells per tool

- NexQL Desktop: 0 of 57
- pgAdmin 4: 5 of 57
- DBeaver CE: 3 of 57
- Beekeeper Studio CE: 3 of 57
- DbGate CE: 5 of 57
- Antares SQL: 2 of 57

## Features NexQL lacks that at least 2 competitors have

Ordered by how many competitors have them (`yes`/`partial`):

- **Localization / translated UI** (`i18n`, NexQL: `no`) — 5/5: pgAdmin 4, DBeaver CE, Beekeeper Studio CE, DbGate CE, Antares SQL
- **Multiple database engines (beyond PostgreSQL)** (`multi-engine`, NexQL: `no`) — 4/5: DBeaver CE, Beekeeper Studio CE, DbGate CE, Antares SQL
- **Import from other tools (connections/settings)** (`import-from-other-tools`, NexQL: `no`) — 3/5: DBeaver CE, DbGate CE, Antares SQL
- **PostGIS geometry / spatial viewer** (`geometry-viewer`, NexQL: `no`) — 3/5: pgAdmin 4, DBeaver CE, Beekeeper Studio CE
- **Mock / fake data generation** (`mock-data`, NexQL: `no`) — 2/5: Beekeeper Studio CE, Antares SQL
- **Web / server deployment mode** (`web-server-mode`, NexQL: `no`) — 2/5: pgAdmin 4, DbGate CE

## Features only NexQL has

- **SQL notebooks (cell-based, .pgsql)** (`sql-notebooks`, NexQL: `yes`)
- **Table data comparison** (`data-compare`, NexQL: `yes`)
- **PHI redaction and encrypted audit log** (`phi-redaction`, NexQL: `yes`)
- **Persisted/offline schema index** (`offline-schema-index`, NexQL: `partial`)

## Sensitivity details (all rows)

| Tool | Base (0.5) | Partial 0.25 | Partial 0.75 | Category-equal |
|---|---:|---:|---:|---:|
| NexQL Desktop | 43.50 | 41.25 | 45.75 | 0.81 |
| pgAdmin 4 | 40.00 | 39.50 | 40.50 | 0.73 |
| DBeaver CE | 38.50 | 37.75 | 39.25 | 0.63 |
| Antares SQL | 29.00 | 27.50 | 30.50 | 0.61 |
| DbGate CE | 24.50 | 23.75 | 25.25 | 0.39 |
| Beekeeper Studio CE | 23.00 | 21.00 | 25.00 | 0.36 |

