# src/canvas — generated from the design canvas

The four NexQL sites (`nexql`, `nexql-mcp`, `nexql-themes`, `nexql-desktop`) share one design, kept as a
design canvas. Its pages live in `design/canvas/*.dc.html` (NexQL-OSS/Website): plain HTML with `{{holes}}`, `<sc-for>` /
`<sc-if>` blocks, and a small component class.

`dc2preact.mjs` turns each page into a Preact component (`src/canvas/<Name>.js`). Astro renders it to
static HTML at build time and hydrates it for the live demos. The component logic is the canvas code,
unchanged; only `brand()` is swapped for `runtime.js#brandOf`, which follows the site's existing
`nexql-theme` script.

```bash
node scripts/canvas/dc2preact.mjs design/canvas/Main.dc.html src/canvas
node scripts/canvas/lightcss.mjs design/canvas/nexql-web.css src/styles/nexql-web.css --scope
```

- `runtime.js` — `DCLogic` (component base), `R()` (canvas links → routes, see `src/canvas/routes.js`),
  `brandOf()` (theme). The first client render matches the server render; each component re-renders
  once after mount with the real theme.
- `lightcss.mjs --scope` — every shared class (`.card`, `.mono`, `.tb`…) applies only inside a `.th`
  root, so pages on the legacy styles (docs, legal) are untouched; `.th.light` rules also follow
  `html[data-theme="light"]` and the system preference.
- `Chrome.js` — the family header/footer for pages that keep their own layout.

Generated files are ordinary Preact and safe to edit by hand. If you regenerate, re-apply those edits.
