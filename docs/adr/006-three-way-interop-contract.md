# ADR-006: Three-Way Interoperability Contract (Extension <-> MCP <-> Desktop)

- **Status:** Accepted (2026-12-10)
- **Context:** Users run the NexQL VS Code Extension, `nexql-mcp`, and NexQL Desktop side by side against the same databases, profiles, schema indexes, and NexQL Cloud Sync accounts.
- **Decision:** Standardize canonical shared locations and contracts:
  1. **Profiles:** `~/.config/nexql/config.toml` (migrated from `~/.config/nexql-mcp/config.toml` with symlink compatibility for 1 release) + repo `.nexql/config.toml`, edited losslessly via `toml_edit` preserving `[profiles.<name>.vscode]` and `[profiles.<name>.desktop]` namespaces under `fs2` advisory locks + atomic rename + file-watch reload.
  2. **Credentials:** Shared OS keyring service `nexql` + `.pgpass` + `password_command` + encrypted file fallback; Extension adds opt-in "Share credentials with NexQL Desktop/MCP" export.
  3. **Schema Index:** Byte-compatible `~/.local/share/nexql/dbindex/` (`fs2` `.lock`, `writer` tag in `manifest.json`).
  4. **Sync & Account:** Shared `backend/` endpoints (`/api/auth`, `/api/license`, `/api/ai`, `/api/sync`) and versioned `BlobCodec` (`v1` plaintext, `v2` XChaCha20-Poly1305) shipped in TS and Rust simultaneously.
  5. **CI Gate:** Shared `interop-fixtures/` suite executed by both TS Mocha and Rust `cargo test` against N and N-1 peer versions.
- **Consequences:** Zero migration friction across all three NexQL surfaces; cross-repo fixture gate prevents silent format drift.
- **Revisit Trigger / Kill Date:** Phase 1 completion (must pass TS + Rust interop fixtures before v0.5 beta).
