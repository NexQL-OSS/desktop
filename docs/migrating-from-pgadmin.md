# Migrating from pgAdmin 4 to NexQL Desktop

NexQL Desktop brings full PostgreSQL workbench features into a single native GPUI binary while preserving interoperability with `nexql-mcp` and the NexQL VS Code extension.

## 1. Importing Servers & Credentials

- Export your existing connections from pgAdmin 4 (**Tools → Import/Export Servers...**) into `servers.json`.
- Open **Settings → Connections → Import** in NexQL Desktop and select the pgAdmin `servers.json` file (you can also import `pg_service.conf`, DBeaver, `.pgpass`, or VS Code NexQL settings).
- Profiles are imported into `~/.config/nexql/config.toml` under `[profiles.<name>]` alongside desktop-only `[profiles.<name>.desktop]` settings (such as SSH bastion/jump hosts and `pooler_mode`), while plaintext passwords are never copied to `config.toml`.

## 2. Safety & Sentinel Mode

- Every new connection starts in **READ** mode enforced by both client policy (`nexql-policy`) and a read-only transaction on the server.
- Profiles marked `access_mode = "read"` (such as production replicas) enforce a hard read-only ceiling that cannot be overridden in the UI.
- Cell edits stage locally with a full transactional SQL diff preview before commit, and writes are recorded in the local encrypted audit log.

## 3. Replacing pgAdmin Tools

- **Query Tool:** Multi-statement scripts with one virtualized result tab per statement, SQL syntax diagnostics via `pg_query`, schema-aware autocomplete, and `Standard` / `Vim` keymap presets in Settings.
- **Explain & Visual Plan:** `EXPLAIN` and read-only-safe `EXPLAIN ANALYZE`, interactive plan tree, bottleneck highlighting, baseline pinning with `PlanDiff`, and an **AI Planner** drawer with `hypopg` index what-if checks behind an explicit approval card.
- **Schema Explorer & ERD:** Live object tree, SQL templates, foreign-key **ERD explorer**, and single-table CSV export/import.
- **Server Dashboard, Activity & Maintenance:** Live session viewer, blocked-lock tree, `VACUUM` / `ANALYZE` / `REINDEX`, integrated `psql` terminal pane, and on-demand SHA-256 verified `pg_dump` / `pg_restore`.

## 4. Three-Way Interoperability

- **`config.toml`** shares profiles cleanly with `nexql-mcp` and the VS Code extension.
- **`.pgsql` Notebooks** keep extension compatibility while persisting desktop metadata cleanly without storing result payloads in git-tracked files.
- **MCP Hub (`nexql-mcp --attach`)** lets local AI coding agents query your approved desktop connections read-only over Unix domain socket / named pipe.
