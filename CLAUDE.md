# CLAUDE.md — nexql-desktop

Rust workspace for **NexQL Desktop** (GPUI native PostgreSQL workbench).

## Architecture & Interop Rules
- Standalone repository reusing `nexql-conn`, `nexql-policy`, `nexql-index`, `nexql-tools`, and `nexql-proto` via pinned git deps; for co-development against `../mcp` add `--config dev/sibling-mcp.toml` to cargo commands and do not commit the `Cargo.lock` it writes (ADR-002).
- Never duplicate core PG policy/index/connection logic that belongs in `../mcp/crates/*` — extend shared crates upstream and consume them here.
- Respect the licensing boundary (ADR-001): dual-licensed `nexql-*` core crates + private `--features pro` crate; keep OSS builds compilable without `--features pro`.
- Respect the three-way interop contract (ADR-006): canonical `~/.config/nexql/config.toml` + `.nexql/config.toml`, `~/.local/share/nexql/dbindex/`, lossless `.pgsql` round-tripping (never embed outputs in `.pgsql`).

## Build & Verification Gates
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

**Build deps (Linux):** `pg_query` requires `clang` / `libclang`; GPUI (`wgpu` + `wayland`/`x11`) requires `vulkan`, `wayland-client`, `xkbcommon`, `xcb`, `dbus-1` dev libraries.

## Fewer tool calls

These override the "Required workflow" steps in the parent `CLAUDE.md`:

- Skip `index_health` unless a Gortex call fails.
- Use `get_editing_context` only for files over 500 lines.
- Batch independent reads and searches in one message.
- While working, run only the related tests (`cargo test -p <crate> <filter>`). Run the whole gate once, at the end, with `make agent-check`. It empties the test database, so don't run it while another session is testing.

## Safety
- Never run commands that could crash the live Wayland/Hyprland compositor unprompted.
- Never auto-commit or push; propose diffs and let the user commit.
- Never log or store PHI/credentials in plaintext logs, crash dumps, or telemetry.
