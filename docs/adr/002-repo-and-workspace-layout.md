# ADR-002: Repository & Cargo Workspace Layout

- **Status:** Accepted (2026-12-10)
- **Context:** NexQL is organized as sibling repositories under `/home/ric-v/Projects/nexql/` (`core/`, `pro/`, `mcp/`, `backend/`, `website/`, `vsc-themes/`). Desktop must maximize code reuse from `mcp/crates/*` while remaining an independent standalone repository (`NexQL-OSS/desktop`).
- **Decision:** Initialize `desktop/` as a standalone repository (`NexQL-OSS/desktop`) consuming `nexql-conn`, `nexql-policy`, `nexql-index`, `nexql-tools`, and `nexql-proto` via pinned versions/git tags in `Cargo.toml`, paired with a local workspace `[patch]` (or development path configuration) pointing to `../mcp/crates/*` for zero-friction co-development. Keep desktop-core crates (`nexql-desktop-engine`, `nexql-state`, `nexql-ai`, `nexql-planner`, `nexql-notebook`) UI-agnostic.
- **Implementation (2026-12-12):** `[workspace.dependencies]` pins the five crates as git deps on `NexQL-OSS/mcp` at tag `v0.7.4`; a `[patch."https://github.com/NexQL-OSS/mcp"]` section at the end of the root `Cargo.toml` overrides them with `../mcp/crates/*`. CI checks out `mcp` at the same tag and also runs `cargo check` with the `[patch]` section removed.
- **Consequences:** Independent CI, release cadence, and issue tracker for Desktop, while sharing 100% of connection, policy, schema index, and MCP logic with `nexql-mcp`.
- **Revisit Trigger / Kill Date:** At v0.5 private beta, ensure CI builds cleanly without local `../mcp` path overrides (pulling tagged `NexQL-OSS/mcp` git commits or published crates.io versions).
