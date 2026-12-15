# ADR-011: Chat visuals as a compact `viz` JSON spec

Status: accepted (desktop), extension port pending.

## Context

The assistant should answer with charts, KPI tiles and small tables where they read
better than prose. Requirements: token-efficient, flexible, easy for a model to write,
rendered natively in GPUI, and reusable by the VS Code extension chat later.

## Decision

A small custom JSON spec in a ```` ```viz ```` fenced block, parsed by a pure crate
(`nexql-viz`) and drawn by the desktop app. Data may be inline or named by column from
an earlier tool result.

## Why not the alternatives

- **Vega-Lite / Chart.js JSON**: three to ten times more tokens for the same chart, a
  large surface the model gets subtly wrong, and no native GPUI renderer. Needs a webview.
- **Mermaid / ASCII**: no real numeric axes, no dual scale, no highlights.
- **Model-written SVG or HTML**: unbounded tokens, unsafe to render, inconsistent styling.
- **A tool per chart**: costs a round trip and puts the data in the model's context twice.

## Consequences

- A chart is usually 100 to 300 tokens; referencing columns keeps rows out of the reply.
- Strictly bounded (12 blocks, 400 points, 8 series): cannot be used to exhaust the UI.
- Styling follows the app theme. Highlights (`mark`, `rule`, tones) cover the common
  "what went wrong here" story without a full grammar of graphics.
- Two implementations (Rust, later TypeScript) must agree; fixtures are the contract.
- Tool-result tables are in memory only and are the sanitized results (PHI redacted,
  size-capped, blocked outright under HipaaStrict for row tools), the same text the model
  saw. They are never written to disk or logs, so the PHI rules hold.
