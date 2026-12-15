# NexQL viz spec

Charts, stat tiles and tables the assistant can put in a reply. One compact JSON
document in a fenced block tagged `viz`:

````
```viz
{"type":"bar","title":"Errors per hour","x":[10,11,12,13],"y":[4,3,1180,1225],"mark":[{"from":12,"to":13}]}
```
````

The parser lives in `crates/nexql-viz` (pure Rust, `serde_json` only, no UI code).
The desktop renderer is `crates/nexql-desktop/src/app/viz_view.rs`. Why this format
and not Vega-Lite: [ADR-011](adr/011-chat-visuals-viz-spec.md).

## A document

A block, an array of blocks, or `{"blocks":[…]}`. At most 12 blocks.

| `type` | What | Notes |
|---|---|---|
| `line`, `area` | trend over x | zero baseline unless the data is nearly flat far from zero |
| `bar` (`column`) | vertical bars | grouped, or `"stack":true` |
| `hbar` (`barh`) | ranked list | value labels on by default; `text` overrides them |
| `pie`, `donut` | share of a whole | one series; `x` = slice names |
| `stats` (`kpi`, `tiles`) | KPI tiles | `items:[[value,label,tone?],…]` or `{value,label,note,tone}` |
| `table` | small table | `cols`, `rows`, `tone:{col:tone}`; 50 rows, 10 columns max |

## Chart keys

| key | meaning |
|---|---|
| `title`, `unit`, `h` | heading, suffix for axis numbers, height in px (80–420) |
| `x` | labels or numbers, **or** a column name when data comes from a tool result |
| `y` | `[numbers]` (one series), `{"name":[…]}` (several), or `["col",…]` with `x` a column name |
| `y2` | names of series drawn on a right-hand scale |
| `by` | column name: long rows (x, by, y) become one series per value |
| `tone`, `tones` | color for the chart or per series: `accent muted good warn bad blue purple teal` |
| `labels`, `text` | value labels on bars; `text:["7.9 s",…]` replaces them |
| `legend`, `stack`, `donut` | booleans; legend defaults to on when there is more than one series |
| `mark` | `[{"from":14,"to":16,"label":"…","tone":"bad"}]` shaded band by x value or label; points and bars inside take the tone (default `bad`) |
| `rule` | `[{"x":"06:10","label":"…"}]` dashed vertical line, `[{"y":30,"label":"limit"}]` horizontal; `"HH:MM"` works on a numeric hour axis |
| `from` | where `x`/`y` column names are read: `last` (default), a tool name, or `#n` |

Limits: 8 series, 400 points. The parser is lenient: aliases are accepted, short
series are padded, long ones cut, and each fix is a warning. A real problem comes
back as an error that says what to change.

## Data from tool results

`run_select` returns `{"columns":[…],"rows":[[…]]}`. The desktop keeps the 12 newest
tables of the chat in memory (`AiDrawerState.tables`), so the assistant writes

```viz
{"type":"line","title":"Orders per day","x":"day","y":["orders","refunds"],"y2":["refunds"]}
```

instead of copying rows into its reply. Rows never re-enter the model's context. Tables
are not saved with a chat: a reopened chat keeps inline-data specs, and specs that read
columns show a short message.

## Examples

`crates/nexql-viz/fixtures/*.viz.json` are the golden inputs. Each must parse with no
warnings (`tests/fixtures.rs`). They cover a dual-axis line with a highlighted band and
KPI tiles, bars with value labels plus a table, a ranked hbar with unit text, a line
with a dashed event rule, a donut, an area with a limit line, and spec-from-tool-result.
Desktop screenshots of them: `app/screenshots.rs` (shots 19 to 22).

## Porting to the VS Code extension

The spec has no desktop dependency. To render it in the extension's chat webview:

1. Detect the ```` ```viz ```` fence in the assistant message (while streaming, show a placeholder until the JSON parses).
2. Port `parse.rs` to TypeScript (about 800 lines) or compile `nexql-viz` to WASM; keep the same `Doc` model (`model.rs`).
3. Resolve `from` against tool results the extension already holds.
4. Render with SVG or a small canvas. Reuse `Chart::ticks`, `nice_ticks` and `fmt_num` logic so axes match.
5. Use the fixtures as golden inputs.
