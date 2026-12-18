# ADR-006: Three-Way Interoperability Contract (Extension <-> MCP <-> Desktop)

- **Status:** Accepted (2026-12-10)
- **Context:** Users run the NexQL VS Code Extension, `nexql-mcp`, and NexQL Desktop side by side against the same databases, profiles, schema indexes, and NexQL Cloud Sync accounts.
- **Decision:** Standardize canonical shared locations and contracts:
  1. **Profiles:** `~/.config/nexql/config.toml` (migrated from `~/.config/nexql-mcp/config.toml` with symlink compatibility for 1 release) + repo `.nexql/config.toml`, edited losslessly via `toml_edit` preserving `[profiles.<name>.vscode]` and `[profiles.<name>.desktop]` namespaces under `fs2` advisory locks + atomic rename + file-watch reload.
  2. **Credentials:** Shared OS keyring service `nexql` + `.pgpass` + `password_command` + encrypted file fallback; Extension adds opt-in "Share credentials with NexQL Desktop/MCP" export.
  3. **Schema Index:** Byte-compatible `~/.local/share/nexql/dbindex/` (`fs2` `.lock`, `writer` tag in `manifest.json`).
  4. **Sync & Account:** Shared `backend/` endpoints (`/api/auth`, `/api/license`, `/api/ai`, `/api/sync`) and versioned `BlobCodec` (`v1` plaintext, `v2` XChaCha20-Poly1305) shipped in TS and Rust simultaneously.
  5. **CI Gate:** Shared `interop-fixtures/` suite executed by both TS Mocha and Rust `cargo test` against N and N-1 peer versions.
- **Amendment (2026-12-18) — connection folders and tags:** `[profiles.<name>]` takes two optional, display-only shared keys: `folder = "prod/eu"` (slash-separated path; segments are trimmed and empty ones dropped) and `tags = ["prod", "billing"]`. They never affect how a profile connects. Rollout is expand → migrate → contract:
  - *Expand (Desktop 0.2.2, nexql-mcp after 0.7.4):* `nexql-conn::ProfileConfig` gains both keys with `serde(default, skip_serializing_if)`, so a file without them parses and saves byte-identical. Desktop writes `folder` and mirrors it to `[profiles.<name>.desktop] group`, which Desktop 0.2.1 and older group by; it reads `folder` first, then `desktop.group`.
  - *Compatibility:* nothing in the chain rejects unknown keys (no `deny_unknown_fields`; the extension picks known keys from `smol-toml` output). Old readers therefore load such files fine, but writers that re-serialize a typed struct drop keys they do not know: nexql-mcp 0.7.4 and older (`ConfigFile::save`: `profile add`, `setup`, `save_profile`), and the extension's export when it overwrites a same-named profile. Moving the keys to a separate table would not help, since those writers drop unknown tables too. Desktop edits through `toml_edit` and keeps every key.
  - *Contract (a later release, once N-1 peers understand `folder`):* stop mirroring to `desktop.group`.
- **Consequences:** Zero migration friction across all three NexQL surfaces; cross-repo fixture gate prevents silent format drift.
- **Revisit Trigger / Kill Date:** Phase 1 completion (must pass TS + Rust interop fixtures before v0.5 beta).
