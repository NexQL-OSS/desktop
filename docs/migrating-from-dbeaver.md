# Migrating from DBeaver to NexQL Desktop

NexQL Desktop is a PostgreSQL workbench only. If you use DBeaver for MySQL, SQL Server, Oracle, SQLite or anything else, keep DBeaver for those. Everything below covers your Postgres work.

Status words: **yes** is in the app today (named after the command or page you will see), **partial** has a limit stated, **planned** is not built yet.

## 1. Bring your connections

1. Find DBeaver's `data-sources.json`. On Linux it is usually `~/.local/share/DBeaverData/workspace6/General/.dbeaver/data-sources.json`. On macOS and Windows look under the `DBeaverData` folder (`~/Library/DBeaverData/...`, `%APPDATA%\DBeaverData\...`). These locations are from DBeaver, not NexQL: check yours.
2. In NexQL, open **Settings › Connections** (`Ctrl+G 3`) and import, choosing **DBeaver data-sources.json**.
3. Review the list and import. Profiles go into `~/.config/nexql/config.toml`, shared with NexQL for VS Code and NexQL MCP.

What comes across (`import_dbeaver_data_sources_json` in `crates/nexql-hub/src/importers.rs`):

| DBeaver | NexQL |
|---|---|
| Only connections whose provider is `postgresql` | Other engines are skipped silently |
| Name | Profile name |
| Folder | Profile group |
| Host, port, database, user | Same fields |

What does **not** come across, so set it again:

- **Passwords.** DBeaver keeps them in an encrypted `credentials-config.json`. NexQL never reads it. Enter the password once and it goes to your OS keyring.
- **SSL mode and certificates**, **SSH tunnels**, **proxies**, bootstrap queries, colours and connection types. Open each profile and fill them in: the SSH tunnel supports a jump host, and a connection can go through a SOCKS5 or HTTP proxy.
- Drivers. NexQL speaks to PostgreSQL itself; there is no driver manager.

Other import sources in the same dialog: pgAdmin `servers.json`, `pg_service.conf`, `.pgpass`, a `.env` file, and VS Code `settings.json`.

## 2. Concept mapping

| DBeaver | NexQL Desktop | Notes |
|---|---|---|
| Project and SQL scripts | `.pgsql` files, **notebooks** and **Saved queries** | A notebook (`Ctrl+Shift+N`) holds SQL cells and Markdown in one `.pgsql` file. Results are never written into the file. Scripts you already have as `.sql` open in NexQL from the file manager (**partial**: `.sql` tabs, not a project tree) |
| Connection navigator | **Explorer** | Several connections and databases stay open side by side. A database is read when you open it |
| SQL editor, `Ctrl+Enter` | SQL tab, `Ctrl+Enter` | Runs the selection or the statement at the cursor. Autocomplete is schema-aware; format with `Ctrl+Shift+F` |
| Result grid | **Results** panel | Sort, copy options, row staging, follow a foreign key from a cell, export CSV, JSON and Excel. **planned:** filter rows in the grid, a cell value viewer for JSON, XML, hex and images |
| Data editor | **Row editing** (`Ctrl+E R`) | Edits stage locally, show the SQL diff, and commit with `Ctrl+Shift+S` or discard with `Ctrl+Shift+U` |
| Auto/manual commit | **Toggle commit mode**, Commit and Rollback | `Ctrl+Shift+T M`, `C`, `R` |
| Explain plan | **Explain plan**, **Explain analyze** | Plan tree, bottleneck marks, baseline compare. Analyze runs only on read-only statements |
| ER diagrams | **Schema ERD** (`Ctrl+G E`) | Walk the schema by foreign keys and export SVG. **planned:** designing tables on the diagram and generating DDL, PNG export |
| Data compare | **Data compare** (`Ctrl+G V`) | By key, with a reviewable sync script. Deletes are commented out |
| Schema compare | **Schema diff** (`Ctrl+G S`) | |
| Data transfer / export to another database | **Table transfer** (`Ctrl+G Y`) | Between two NexQL connections, with progress and cancel, in one transaction on the target. **partial:** no export to other engines |
| Import from CSV | Import into a table | Also `.xlsx` and JSON |
| Search data in tables | **Data search** (`Ctrl+G F`) | One read-only statement per table |
| Dashboards, session manager, lock manager | **Dashboard**, **Activity monitor**, **Lock tree** (`Ctrl+G D`, `A`, `L`) | |
| Backup and restore tools | **Backup and restore** (`Ctrl+G B`) | `pg_dump`, `pg_restore`, and `pg_dumpall` for roles and tablespaces |
| Tasks and the scheduler | **planned** | There is no task scheduler in NexQL. Scheduled **database** jobs (pg_cron, pgAgent) show under **Scheduled jobs** (`Ctrl+G J`). For recurring analysis, ask **NexQL Bot**, which reads and explains but only changes things in Agent mode, after your approval |
| AI assistant | **NexQL Bot** (`Ctrl+Shift+B`) | Your own model, local or cloud, or an agent CLI. Ask and Plan mode change nothing |
| Variables and parameters | `:name` and `$1` prompt | Values stay in memory and become quoted literals |
| Mock data, query manager | Query history (`Ctrl+G H`) for the second. Mock data is **planned** | |
| Command palette `Ctrl+3` | `Ctrl+K` | Commands, objects, connections and themes |
| Terminal | **psql terminal** (`Ctrl+G P`) | |

## 3. Keyboard shortcuts

DBeaver keys are its defaults and can differ in your install. Every NexQL shortcut can be changed in **Keyboard shortcuts** (`F1`) or `~/.config/nexql/keymap.json` (for example `{"run": "f5"}`). A `Vim` keymap preset is in Settings.

| Task | DBeaver | NexQL Desktop |
|---|---|---|
| Run statement | `Ctrl+Enter` | `Ctrl+Enter` (selection or statement) |
| Run script | `Alt+X` | The tab's Run button runs every statement, one result tab each. No default key (**partial**) |
| Explain plan | `Ctrl+Shift+E` | `Ctrl+Shift+Enter` |
| Cancel query | | `Ctrl+Shift+X` |
| Format SQL | `Ctrl+Shift+F` | `Ctrl+Shift+F` |
| Toggle comment | `Ctrl+/` | `Ctrl+/` |
| Save | `Ctrl+S` | `Ctrl+S` (Save query) |
| New script | `Ctrl+]` | `Ctrl+T` (SQL tab), `Ctrl+Shift+N` (notebook) |
| Close tab | `Ctrl+W` | `Ctrl+W` |
| Next/previous tab | `Ctrl+PgDn` / `Ctrl+PgUp` | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| Find object | `Ctrl+Shift+N` | `Ctrl+P` |
| Command search | `Ctrl+3` | `Ctrl+K` |
| Refresh | `F5` | `Ctrl+Shift+R` (Refresh schema) |
| Switch connection | `Ctrl+9` | `Ctrl+Shift+O` |
| New connection | `Ctrl+Shift+N` in navigator | `Ctrl+G K` |
| Commit / rollback | toolbar | `Ctrl+Shift+T C` / `Ctrl+Shift+T R` |
| Export results | Export wizard | `Ctrl+E C` (CSV), `J` (JSON), `X` (Excel) |
| Settings | Window › Preferences | `Ctrl+,` |
| New window | | `Ctrl+Shift+W` |

Two-key chords such as `Ctrl+G D` mean: press `Ctrl+G`, release, then `D`.

**Find and replace in the editor** is **planned** (only the Vim `/` search exists today). Snippets and templates are **planned** too.

## 4. What NexQL does not do

- **No other engines.** PostgreSQL only: no MySQL, SQL Server, Oracle, SQLite, MongoDB, or JDBC drivers. This is a goal of the product, not a gap to close.
- No web or multi-user server mode.
- No task scheduler, mock data generator or spatial (PostGIS) map viewer yet (**planned**).
- No Kerberos or LDAP login yet (**planned**).
- Not yet: connection folders as a tree (an imported folder becomes a group label), reusable network profiles.

## 5. READ by default

DBeaver opens connections in the mode you set per connection type. NexQL opens **every** connection in **READ** mode, on both sides:

- The client policy refuses statements that write, and the session is a read-only transaction on the server.
- To write, change the access mode for that connection (`Ctrl+Shift+M`). A profile marked `access_mode = "read"` in `config.toml` (a production replica, for instance) has a hard ceiling that the UI cannot raise.
- Staged cell edits show the SQL before you commit, and writes are recorded in the local encrypted audit log.

Expect your first `INSERT` or `UPDATE` to ask you to switch the connection to a writable mode. This is on purpose.

## 6. Files and sharing

- `.pgsql` notebooks open in NexQL for VS Code too. Results are not stored in them, so they are safe to commit.
- Profiles are shared through `~/.config/nexql/config.toml` with NexQL for VS Code and NexQL MCP, so AI tools can use the connections you approve.
- Query history is stored encrypted on your machine.
