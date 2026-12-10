# ADR-004: `.pgsql` Notebook Format & Git Hygiene

- **Status:** Accepted (2026-12-10)
- **Context:** NexQL VS Code extension uses `.pgsql` JSON files (`{ cells, metadata }`, stripping credentials on save/load). Embedding query outputs or baselines inside `.pgsql` causes noisy git diffs and risks leaking PHI into version control.
- **Decision:** Keep `.pgsql` 100% round-trip compatible with VS Code NexQL (`PostgresNotebookProvider.ts`). Store Desktop-specific non-sensitive metadata (`access_mode`, `privacy_profile`, `parameters`, `schema_version`) under an optional top-level `nexql_desktop` object preserved untouched by VS Code. Never write execution outputs, row snapshots, or baselines into `.pgsql`; store them in `state.db` (`nexql-state`) keyed by `cell_id` (encrypted under `HipaaStrict`).
- **Consequences:** Seamless bidirectional notebook sharing between VS Code and Desktop with clean git diffs and zero accidental PHI commits.
- **Revisit Trigger / Kill Date:** Revisit only if `.pgsql` v2 requires breaking cell schema changes (must preserve N-1 compatibility per ADR-007).
