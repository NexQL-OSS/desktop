# nexql-desktop.astrx.dev

Marketing site for NexQL Desktop: `/` (live keyboard-driven window, READ guard, Visual EXPLAIN,
privacy boundary, import, plans) and `/download` (per-OS release files, `--doctor`, first run,
files it keeps, known limits).

Astro 7, static. Pages are built from the shared NexQL design canvas — see `src/canvas/README.md`.

```bash
npm --prefix site install
npm --prefix site run dev      # http://localhost:4321
npm --prefix site run build    # → site/dist
```

Deploy: Vercel with the project root set to `site/` (`site/vercel.json`). The domain
(`nexql-desktop.astrx.dev`) is a placeholder until it is set up.

Facts the pages state come from this repo — release asset names (`.github/workflows/release.yml`),
`--doctor` / `--gpu-info` / `--diagnostics-bundle` output (`crates/nexql-desktop/src/diagnostics.rs`),
file paths and known limits (`README.md`). Keep them in step when those change.
