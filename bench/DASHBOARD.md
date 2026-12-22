# Benchmark dashboard

Build the CSV datasets and dashboard page (stdlib Python only, no network):

```bash
python3 bench/dashboard.py build [--phase1 FILE] [--stress FILE ...] [--features FILE] [--out DIR]
```

Publish the public GitHub results page (`README.md`, static SVG charts, data CSVs):

```bash
python3 bench/dashboard.py publish [--phase1 FILE] [--stress FILE ...] [--features FILE] [--out bench/public]
```

`--phase1`, `--stress` and `--features` default to the development/trial inputs. Several
stress files are merged per tool and scenario, with later files winning. `build` defaults to
`bench/results/dashboard/` (gitignored); `publish` defaults to `bench/public/`.

Run the self-test (builds and publishes into a temporary directory, leaving
`bench/results/` untouched, and validates medians, scores, rows, max-load synthesis, page
rules, publish outputs, privacy, and `node --check` on each script):

```bash
python3 bench/dashboard.py selftest
```
