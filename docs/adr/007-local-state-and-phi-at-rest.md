# ADR-007: Local State Store, PHI at Rest & N-1 Rollback Safety

- **Status:** Accepted (2026-12-10)
- **Context:** Query history, hot-exit buffers, spill files, and pinned result snapshots can contain PHI/PII. Furthermore, the auto-updater's crash-loop rollback to version N-1 will corrupt local state if version N performs destructive schema migrations.
- **Decision:** Store local state in SQLite (`rusqlite`, bundled; `bundled-sqlcipher` option keyed in OS keyring, enabled by default when any profile has `hipaa = true`) at `~/.local/share/nexql/state.db`. Under `HipaaStrict`: query history strips literals via `pg_query` normalization (`$1`) with 30-day retention; result snapshots are off by default; disk spill files (Arrow IPC) are ChaCha20-encrypted with an ephemeral in-memory session key; crash dumps exclude heap/memory. All local schemas (`state.db`, `settings.json`, `config.toml`, `.pgsql`) follow **expand -> migrate -> contract** across >= 1 release, enforced by an "N writes, N-1 reads" CI test and pre-upgrade `state.db` snapshots.
- **Consequences:** Safe crash-loop rollback without data loss and HIPAA-clean local storage by default.
- **Revisit Trigger / Kill Date:** Revisit before v0.5 private beta when `nexql-state` migrations land.
