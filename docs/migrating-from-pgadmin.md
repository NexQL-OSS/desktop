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

## 4. pgAdmin feature mapping

**yes** is in the app now (named after the command or page you will see), **partial** has the limit stated, **planned** is not built. Shortcuts are NexQL defaults; change any in **Keyboard shortcuts** (`F1`), for example `{"run": "f5"}` in `~/.config/nexql/keymap.json` to keep pgAdmin's `F5`.

| pgAdmin 4 | NexQL Desktop | Status |
|---|---|---|
| Object Explorer, server groups | **Explorer** with connections and databases side by side; `Ctrl+P` finds an object. Groups are labels only | yes, partial |
| Query Tool (`F5`) | SQL tab, `Ctrl+Enter` runs the selection or statement; one result tab per statement | yes |
| Explain (`F7`), Explain Analyze (`Shift+F7`) | **Explain plan** `Ctrl+Shift+Enter`, **Explain analyze** `Ctrl+Alt+Enter` (read-only statements only) | yes |
| Query history | **Show query history** (`Ctrl+G H`), stored encrypted | yes |
| Save and open scripts | **Save query**, `.sql` and `.pgsql` files, **notebooks** | yes |
| Find and replace in the editor | Only the Vim `/` search | planned |
| Macros, snippets | | planned |
| View/Edit Data, Filtered Rows | Double-click a table for the first 100 rows; **Filtered rows** builds a checked SELECT with columns, WHERE, order and limit | yes |
| Editing cells in the grid | **Row editing** (`Ctrl+E R`): stage, preview the SQL, commit (`Ctrl+Shift+S`) or discard. Add, duplicate and remove rows | yes |
| Auto-commit toggle, Commit, Rollback | **Toggle commit mode**, **Commit transaction**, **Rollback transaction** (`Ctrl+Shift+T M/C/R`) | yes |
| Download as CSV | **Export results** as CSV, JSON or Excel (`Ctrl+E C/J/X`) | yes |
| Import/Export Data (CSV) | Import CSV, `.xlsx` and JSON into a table | yes |
| Cell viewers for JSON, geometry and images | | planned |
| ERD tool (view) | **Schema ERD** (`Ctrl+G E`), SVG export | yes |
| ERD tool (design tables, generate SQL) | | planned |
| Schema Diff | **Schema diff** (`Ctrl+G S`) | yes |
| Dashboard | **Dashboard** (`Ctrl+G D`) | yes |
| Sessions, locks, and terminating backends | **Activity monitor** (`Ctrl+G A`) and **Lock tree** (`Ctrl+G L`) | yes |
| Server configuration | **Server configuration** (`Ctrl+G C`) | yes |
| Server log | **Server log** (`Ctrl+G G`) | yes |
| Backup, Restore, Backup Globals/Server | **Backup and restore** (`Ctrl+G B`): `pg_dump`, `pg_restore`, `pg_dumpall` for roles and tablespaces | yes |
| Maintenance (VACUUM, ANALYZE, REINDEX) | **Table maintenance** (`Ctrl+G M`) | yes |
| Create, Properties dialogs for tables, views, functions, roles | Guided DDL dialogs; domains, rules, event triggers, extensions and foreign data too | yes |
| Casts, operators, collations, FTS configuration dialogs | | planned |
| Grant Wizard (many objects at once) | Privilege dialog for one object, writes `GRANT` and `REVOKE` | partial |
| Dependencies and Dependents tab | | planned (verify before relying on it) |
| pgAgent jobs | **Scheduled jobs** (`Ctrl+G J`) lists pgAgent jobs, read-only | partial |
| pg_cron | **Scheduled jobs** lists jobs and runs and edits them | yes |
| Replication monitoring | The dashboard shows replication counts; no page of its own | partial |
| PSQL Tool | **psql terminal** (`Ctrl+G P`) | yes |
| Search Objects | `Ctrl+P`, and **Data search** (`Ctrl+G F`) for text in rows | yes |
| PL/pgSQL debugger | | planned |
| PostGIS geometry viewer | | planned |
| Storage Manager, file transfer to the server | | not planned |
| Web and multi-user server mode | Desktop only | not planned |
| Connection through SSH tunnel, SSL certificates | SSH tunnel with a jump host, SSL client certificates; also SOCKS5 and HTTP proxy | yes |
| Authentication: Kerberos, LDAP | Password, certificates and cloud login (AWS, Azure, GCP) only | planned |
| AI assistant | **NexQL Bot** (`Ctrl+Shift+B`), your own model | yes |

New in NexQL, with no pgAdmin equivalent: **Data compare** and **Table transfer** between connections, **Search data**, READ mode by default, and AI tools attached over MCP.

## 5. Three-Way Interoperability

- **`config.toml`** shares profiles cleanly with `nexql-mcp` and the VS Code extension.
- **`.pgsql` Notebooks** keep extension compatibility while persisting desktop metadata cleanly without storing result payloads in git-tracked files.
- **MCP Hub (`nexql-mcp --attach`)** lets local AI coding agents query your approved desktop connections read-only over Unix domain socket / named pipe.
