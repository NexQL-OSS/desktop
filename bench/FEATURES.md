# PostgreSQL GUI clients: feature matrix (December 2026)

As of **2026-12-21**. NexQL Desktop is this repository: only what `README.md`,
`CHANGELOG.md`, `docs/roadmap-0.2.md`, `docs/qa-matrix.md`, `docs/migrating-from-*.md`
and the source show as implemented is claimed; roadmap items are marked **planned**.
For every other tool, each cell carries a source footnote; `?` means not verified.
Status legend: **yes** / **partial** / **no** / **paid-only** / **planned** / **?**.

## 1. Facts

| | NexQL Desktop | pgAdmin 4 | DBeaver Community | Beekeeper Studio Community | DbGate Community | Antares SQL |
|---|---|---|---|---|---|---|
| Latest stable (date) | 0.2.3 (2026-12-21)[^nx][^nx-chg] | 9.20 (2026-12-10)[^pga-rel] | 26.3.1 (2026-12-20)[^dbe-rel][^dbe-dl] | 6.3.5 (2026-12-04)[^bk-rel] | 7.4.0 (2026-12-17)[^dg-rel] | 1.0.0 (2026-12-14)[^ant-rel] |
| License | Apache-2.0 OR GPL-3.0-only[^nx-cargo] | PostgreSQL Licence[^pga-dl] | Apache-2.0 (CE)[^dbe-lic] | GPL-3.0 (Community; paid features source-available)[^bk-comm][^bk-lic] | GPL-3.0 (Community; Premium proprietary)[^dg-lic] | MIT[^ant-lic] |
| Stack | Native Rust + GPUI (GPU-drawn, single binary)[^nx][^nx-cargo] | Python + React/JS; Electron desktop runtime (web server mode)[^pga-dl] | Java / Eclipse RCP (bundled OpenJDK 25)[^dbe-dl] | Electron (Vue/TypeScript)[^bk-stack] | Electron / Node.js; same app as web[^dg-stack] | Electron + Vue[^ant-readme] |
| Engines supported | PostgreSQL only[^nx] | PostgreSQL + EDB Postgres Advanced Server[^pga-feat] | 100+ JDBC drivers (PostgreSQL, MySQL/MariaDB, SQL Server, Oracle, SQLite, MongoDB, Redis, BigQuery, …)[^dbe-ce] | PostgreSQL, MySQL, MariaDB, SQLite, SQL Server, Redshift, CockroachDB, BigQuery, Redis, TiDB, GreengageDB, ScyllaDB[^bk-price] | MySQL, PostgreSQL, SQL Server, Oracle, SQLite, MongoDB, Cassandra, ClickHouse, Redis, MariaDB, CockroachDB, DuckDB[^dg-cmp] | MySQL/MariaDB, PostgreSQL, SQLite, Firebird, SQL Server/Azure SQL, DuckDB (preview)[^ant-readme] |
| Linux packaging | AppImage, .deb, .tar.gz (x86_64 + arm64); Flatpak/AUR manifests in repo, not published[^nx][^nx-pack] | APT (.deb), RPM, Python wheel, Docker container[^pga-dl][^pga-rel] | .deb, .rpm, .tar.gz, Snap, Flatpak, PPA/repo[^dbe-dl] | AppImage, .deb, .rpm, pacman, Flatpak, Snap[^bk-linux] | AppImage, .deb, Snap, Flathub, arm64 AppImage[^dg-dl] | AppImage, .deb, Flathub, Snap, AUR, PPA[^ant-readme] |

## 2. Feature matrix

| Feature | NexQL Desktop | pgAdmin 4 | DBeaver Community | Beekeeper Studio Community | DbGate Community | Antares SQL |
|---|---|---|---|---|---|---|
| Schema-aware autocomplete | yes[^nx] | yes[^pga-qt] | yes[^dbe-sql] | yes[^bk-qt] | yes[^dg-sql] | yes[^ant-rel] |
| EXPLAIN visualiser | yes[^nx] (tree, cost marks, baseline, hypopg) | yes[^pga-qt] (graphical, table, text) | yes[^dbe-plan] (graph plan view) | partial[^bk-plugin] (community plugin; no built-in diagram) | no[^dg-feat] | no[^ant-readme] |
| ER diagram | yes[^nx] (ERD explorer, FK walk, SVG, guided DDL editing: New table/Edit table/Add relationship) | yes[^pga-feat] (view + design + SQL) | yes[^dbe-erd] (read-only diagrams; edit mode paid-only) | paid-only[^bk-erd] | yes[^dg-cmp] | yes[^ant-readme] (schema diagram) |
| Inline data editing | yes[^nx] (staged, SQL preview, commit) | yes[^pga-qt] (updatable result + View/Edit Data) | yes[^dbe-ce] | yes[^bk-price] (table data free; query-result editing paid-only) | yes[^dg-cmp] (table data free; query-result editing Premium[^dg-sql]) | yes[^ant-readme] |
| CSV/JSON/SQL import + export | yes[^nx] (CSV/JSON/Excel/SQL INSERT/Markdown/HTML out; CSV/JSON/xlsx in) | partial[^pga-exp][^pga-io] (CSV/text/binary + CSV result save; SQL via backup/restore; no JSON) | yes[^dbe-ce] (data transfer: CSV, JSON, SQL, XML, …) | partial[^bk-exp][^bk-imp][^bk-price] (result download CSV/JSON/Markdown; table import/export paid-only) | yes[^dg-feat] (SQL, CSV, JSON, XML, NDJSON, Excel, DBF, YAML) | yes[^ant-readme][^ant-docs] (results JSON/CSV/Markdown/SQL INSERT; SQL dumps) |
| Schema diff | yes[^nx] (`Ctrl+G S`) | yes[^pga-feat] | paid-only[^dbe-schema] (schema compare Enterprise/Ultimate; data compare in CE[^dbe-data]) | partial[^bk-plugin] (community plugin DB Manager Pro) | paid-only[^dg-cmp] (Premium) | no[^ant-readme] |
| pg_dump/restore UI | yes[^nx] (pg_dump/pg_restore/pg_dumpall, parallel, TLS, version guard) | yes[^pga-feat] | yes[^dbe-backup] (native tools for PostgreSQL/MySQL/H2) | paid-only[^bk-bkup][^bk-price] | partial[^dg-cmp] (table backup/restore free; native backup & restore Premium) | partial[^ant-docs] (SQL dump import/export, not pg_dump binary) |
| SSH tunnel | yes[^nx] (agent, key passphrase, jump host, proxy) | yes[^pga-srv] | yes[^dbe-ssh] | yes[^bk-conn] (incl. jump host) | yes[^dg-conn] | yes[^ant-readme] |
| SSL/TLS | yes[^nx][^nx-qa] (verify-full, CA, client cert/key) | yes[^pga-srv] | yes[^dbe-ssl] | yes[^bk-conn] | yes[^dg-conn] | yes[^ant-docs] |
| Query history | yes[^nx] (encrypted) | yes[^pga-qt] (last 20 per DB by default) | yes[^dbe-ce] (Query Manager) | yes[^bk-qt] (per connection) | yes[^dg-feat] | yes[^ant-readme] (searchable; size setting) |
| Saved snippets | partial[^nx] (saved queries; snippets/templates planned[^nx-mig]) | yes[^pga-qt] (Macros) | yes[^dbe-ce] (SQL templates) | partial[^bk-saved] (saved queries, no snippet library) | partial[^dg-query] (saved queries, no snippet library) | partial[^ant-readme] (scratchpad named queries) |
| AI assistant | yes[^nx] (NexQL Bot: local/cloud/agent CLI; Ask/Plan; approval; HIPAA strict) | yes[^pga-qt][^pga-ai] (AI Assistant + AI Reports; off by default; BYO provider) | partial[^dbe-ai][^dbe-sql] (CE AI chat + `@ai`, OpenAI/Copilot/Ollama; Explain/Fix/Claude/tools paid-only) | paid-only[^bk-price] (AI Shell, Professional+) | paid-only[^dg-cmp] (Database chat, SQL AI Assistant) | yes[^ant-readme][^ant-docs] (Claude/Copilot/Ollama agents; write SQL, never run it) |
| Vim / keyboard-first | yes[^nx] (Vim preset, every binding rebindable, command palette) | partial[^pga-qt] (shortcuts; no Vim mode documented) | partial[^dbe-keys] (shortcuts; Vim only via external Eclipse plugin) | yes[^bk-qt] (Vim mode, remappable) | yes[^dg-set][^dg-chg] (Vim keybindings; editor keybind mode) | partial[^ant-readme][^ant-rel] (command palette, full keyboard access, custom shortcuts; no Vim mode) |
| Role/permission management | yes[^nx] (role, grant/revoke, RLS policy dialogs; per-object, no Grant Wizard) | yes[^pga-feat] (Login/Group Roles, Grant Wizard, RLS policies) | yes[^dbe-ce] (database object editor) | no[^bk-feat] (not listed) | no[^dg-cmp] (only DbGate app users/roles in Team Premium, not DB roles) | yes[^ant-readme] (users and privileges; all engines except SQLite) |
| Server activity monitor | yes[^nx] (activity monitor, lock tree, server log) | yes[^pga-feat] (Processes/Activity, dashboard) | yes[^dbe-sess] (Session Manager: view, kill, disconnect) | no[^bk-feat] (not listed) | yes[^dg-chg] (process list + kill, Server summary) | yes[^ant-readme] (running processes + kill) |
| Dashboards/charts | yes[^nx] (server dashboard; result/notebook/bot charts) | yes[^pga-feat][^pga-qt] (monitoring dashboard; Graph Visualiser bar/line/pie) | partial[^dbe-dash][^dbe-ce] (Dashboards in CE; query-result analytical charts paid-only) | no[^bk-feat] (not listed) | paid-only[^dg-cmp] (Charts in Premium; 7.4 adds table/view charts[^dg-rel]) | no[^ant-readme] (not in the official feature list or docs) |
| Offline schema index | partial[^nx-res] (`~/.local/share/nexql/dbindex` built by the assistant and shown in Settings; explorer/editor still use the in-memory index; shared with MCP + VS Code) | no[^pga-feat] | no[^dbe-ce] | no[^bk-feat] | no[^dg-feat] | no[^ant-readme] |
| PHI / read-only safety guards | yes[^nx] (READ default client+server, profile ceiling, HIPAA strict masking/redaction, encrypted audit log) | partial[^pga-ai] (AI queries run read-only ≤1000 rows; no PHI masking, not read-only by default) | partial[^dbe-sec] (read-only connection option; no PHI guards) | partial[^bk-ro] (read-only connection mode; no PHI guards) | partial[^dg-conn] ("Is read only" connection option; no PHI guards) | partial[^ant-readme] (read-only connection mode; no PHI guards) |
| Multi-engine | no[^nx] (PostgreSQL only by design) | no[^pga-feat] (PostgreSQL + EDB Advanced Server) | yes[^dbe-ce] | yes[^bk-price] | yes[^dg-cmp] | yes[^ant-readme] |
| Open source | yes[^nx-cargo] (Apache-2.0 OR GPL-3.0-only; private pro extension boundary) | yes[^pga-dl] | yes[^dbe-lic] | yes[^bk-comm] (Community GPLv3; paid features source-available) | yes[^dg-lic] (Community GPL-3.0; Premium proprietary) | yes[^ant-lic] |

`no` in "Offline schema index" means no persisted offline index is documented in that tool's feature list or docs; schemas are read from the live connection.

## 3. Default result fetch limit (benchmark fairness)

| Tool | Default limit | Setting / where | Source |
|---|---|---|---|
| NexQL Desktop | Unlimited (blank) | Per-profile `max_rows`; connection dialog field "Max rows" (`e.g. 5000 (blank = unlimited)`); `None` by default | `crates/nexql-desktop/src/app/connection_form.rs`, `connect.rs`, `crates/nexql-desktop-engine/src/session.rs`[^nx] |
| pgAdmin 4 | 1,000 rows per page in Query Tool | Preferences → Query Tool → Results grid → "Data result rows per page" (`data_result_rows_per_page`; default `DATA_RESULT_ROWS_PER_PAGE = 1000`); View Data "Default row limit for View Data" defaults to 0 (unlimited) | [^pga-pref] |
| DBeaver Community | 200 rows per fetch page; next page fetched on scroll | Toolbar "Maximum result-set size"; Preferences → Editors → Data Editor → "ResultSet fetch size" (default 200) | [^dbe-nav][^dbe-pref] |
| Beekeeper Studio CE | 50,000 rows (`maxResults` config reference); docs state 20,000 default — conflicting, check your install | `user.config.ini` → `[ui.queryEditor] maxResults = 50000`; table view `[ui.tableTable] pageSize = 200` | [^bk-conf][^bk-exp] |
| DbGate Community | No limit by default | Settings → SQL editor → "Return only N rows from query" (`sqlEditor.limitRows`; blank = no rows limit) | [^dg-set] |
| Antares SQL | 100,000 rows | Settings → Rows of query results (1,000 to no limit); "First N rows" badge when cut off | [^ant-beta][^ant-chg] |

## 4. Where NexQL is behind / ahead

### Where NexQL is behind (from the matrix)

- **Multi-engine support:** NexQL is PostgreSQL-only; all five contenders connect to multiple engines (DBeaver CE: 100+ JDBC drivers).
- **Saved snippets/templates:** NexQL has saved queries but no snippet/template expansion (planned); DBeaver ships SQL templates, pgAdmin has Macros, and Antares/Beekeeper/DbGate offer saved queries or scratchpads.
- **Localization:** NexQL's UI is English-only; all five competitors ship translated interfaces (Antares 21 languages, pgAdmin translations, etc.).
- **Linux distribution reach:** NexQL ships AppImage/.deb/.tar.gz only (Flatpak/AUR manifests unpublished); all five others offer additional channels such as Snap, Flatpak, rpm, arch packages and distro repos.
- **PL/pgSQL debugger:** pgAdmin ships a procedural language debugger; NexQL has function templates and editing but no debugger.

### Where NexQL is ahead (from the matrix)

- **READ-by-default safety:** policy + server read-only transaction on every connection, a per-profile hard read-only ceiling, staged edits with SQL preview, encrypted audit log, and HIPAA-strict PHI redaction/masking — the others only offer a read-only connection toggle.
- **Persisted schema index (partial):** `~/.local/share/nexql/dbindex/` is built by the assistant, shown in Settings and shared with NexQL MCP and the VS Code extension; the explorer/editor still read the in-memory index. No other tool documents an offline schema index.
- **AI safety and provider freedom:** NexQL Bot supports local/cloud/agent-CLI models, Ask/Plan modes cannot change data, writes need approval and still pass READ mode/policy/audit, and HIPAA strict blocks cloud models while masking identifier columns.
- **Native stack:** the only client here that is neither Electron, Java nor Python — a single native Rust/GPUI binary (others need a Chromium, JVM or Python+Electron runtime).
- **No paid-only cells today:** every feature in the matrix is available in the current free beta (pricing being finalised), whereas Beekeeper gates ERD/AI/backup, DbGate gates charts/AI/schema compare, and DBeaver gates schema compare/advanced AI behind paid tiers.

## Sources

[^nx]: NexQL Desktop repo: `README.md`, `CHANGELOG.md`, `docs/roadmap-0.2.md`, `docs/qa-matrix.md`, `docs/migrating-from-pgadmin.md`, `docs/migrating-from-dbeaver.md` (https://github.com/NexQL-OSS/desktop).
[^nx-chg]: `CHANGELOG.md` — `[0.2.3] - 2026-12-21`.
[^nx-cargo]: `Cargo.toml` — workspace `version = "0.2.3"`, `license = "Apache-2.0 OR GPL-3.0-only"`; stack GPUI per `README.md` / `CLAUDE.md` / ADR-003.
[^nx-mig]: `docs/migrating-from-dbeaver.md` ("Snippets and templates are planned"; ERD design/DDL generation planned) and `docs/migrating-from-pgadmin.md` ("Macros, snippets — planned").
[^nx-pack]: `README.md` — "Manifests for Homebrew, winget, Flatpak and the AUR are in `packaging/`; they are not published yet."
[^nx-qa]: `docs/qa-matrix.md` — CONN-SSL (verify-full + CA, host mismatch), CONN-CERT (client certificate/key), CONN-SSH, CONN-JUMP, CONN-PROXY, CONN-CLOUD, BACKUP.
[^nx-res]: `crates/nexql-desktop/src/app/settings_view.rs` ("Schema index — Shared with the MCP server and the extension" at `<data_dir>/dbindex`); `docs/adr/006-three-way-interop-contract.md`.

[^pga-rel]: https://www.postgresql.org/about/news/pgadmin-4-v920-released-3481/
[^pga-dl]: https://www.pgadmin.org/download/
[^pga-feat]: https://www.pgadmin.org/features/
[^pga-qt]: https://www.pgadmin.org/docs/pgadmin4/latest/query_tool.html
[^pga-ai]: https://www.pgadmin.org/docs/pgadmin4/latest/ai_tools.html
[^pga-srv]: https://www.pgadmin.org/docs/pgadmin4/latest/server_dialog.html
[^pga-io]: https://www.pgadmin.org/docs/pgadmin4/latest/import_export_data.html
[^pga-exp]: https://www.pgadmin.org/docs/pgadmin4/latest/export_data_using_query.html
[^pga-pref]: https://raw.githubusercontent.com/pgadmin-org/pgadmin4/master/web/config.py (`DATA_RESULT_ROWS_PER_PAGE = 1000`) and https://raw.githubusercontent.com/pgadmin-org/pgadmin4/master/web/pgadmin/tools/sqleditor/utils/query_tool_preferences.py (`data_result_rows_per_page`, `view_data_default_row_limit`).

[^dbe-rel]: https://github.com/dbeaver/dbeaver/releases/tag/26.3.1
[^dbe-dl]: https://dbeaver.io/download/
[^dbe-lic]: https://github.com/dbeaver/dbeaver/blob/devel/LICENSE.md
[^dbe-ce]: https://github.com/dbeaver/dbeaver/wiki/Community-Edition
[^dbe-ai]: https://dbeaver.com/docs/dbeaver/AI-Smart-Assistance/
[^dbe-sql]: https://dbeaver.com/docs/dbeaver/SQL-Editor
[^dbe-nav]: https://dbeaver.com/docs/dbeaver/Navigation
[^dbe-pref]: https://dbeaver.com/docs/dbeaver/Data-Editor-preferences
[^dbe-plan]: https://dbeaver.com/docs/dbeaver/Query-Execution-Plan
[^dbe-erd]: https://dbeaver.com/docs/dbeaver/ER-Diagrams
[^dbe-sec]: https://dbeaver.com/docs/dbeaver/Managing-security-restrictions-for-database-connection
[^dbe-dash]: https://dbeaver.com/docs/dbeaver/Dashboards/
[^dbe-sess]: https://dbeaver.com/docs/dbeaver/Session-Manager-Guide/
[^dbe-schema]: https://dbeaver.com/docs/dbeaver/Schema-compare
[^dbe-data]: https://dbeaver.com/docs/dbeaver/Structure-and-Data-Compare
[^dbe-backup]: https://dbeaver.com/docs/dbeaver/Backup-Restore
[^dbe-ssh]: https://dbeaver.com/docs/dbeaver/SSH-Configuration
[^dbe-ssl]: https://dbeaver.com/docs/dbeaver/SSL-Configuration
[^dbe-keys]: https://dbeaver.com/docs/dbeaver/Shortcuts/

[^bk-rel]: https://github.com/beekeeper-studio/beekeeper-studio/releases/tag/v6.3.5
[^bk-comm]: https://www.beekeeperstudio.io/community/
[^bk-price]: https://www.beekeeperstudio.io/pricing/
[^bk-feat]: https://www.beekeeperstudio.io/features
[^bk-qt]: https://docs.beekeeperstudio.io/user_guide/sql_editor/editor/
[^bk-conf]: https://docs.beekeeperstudio.io/user_guide/configuration/
[^bk-conn]: https://docs.beekeeperstudio.io/user_guide/connecting/connecting/
[^bk-erd]: https://docs.beekeeperstudio.io/user_guide/entity-relationship-diagrams-erd/
[^bk-ro]: https://www.beekeeperstudio.io/blog/release-6.1-free-folders-readonly
[^bk-bkup]: https://docs.beekeeperstudio.io/user_guide/backup-restore/
[^bk-imp]: https://docs.beekeeperstudio.io/user_guide/importing-data-csv-json-etc/
[^bk-exp]: https://docs.beekeeperstudio.io/user_guide/data-export/
[^bk-saved]: https://docs.beekeeperstudio.io/user_guide/sql_editor/saving_queries/
[^bk-linux]: https://docs.beekeeperstudio.io/installation/linux/
[^bk-plugin]: https://www.beekeeperstudio.io/plugins/explain-visualizer/ and https://www.beekeeperstudio.io/plugins/t3zca-db-manager/
[^bk-lic]: https://github.com/beekeeper-studio/beekeeper-studio/blob/master/LICENSE.md
[^bk-stack]: https://github.com/beekeeper-studio/beekeeper-studio (Electron build scripts in `package.json`).

[^dg-rel]: https://github.com/dbgate/dbgate/releases/tag/v7.4.0
[^dg-dl]: https://www.dbgate.io/download-community/
[^dg-cmp]: https://www.dbgate.io/compare/
[^dg-feat]: https://www.dbgate.io/features/
[^dg-query]: https://www.dbgate.io/features/query/
[^dg-sql]: https://docs.dbgate.io/dbgate/sql-and-queries/sql-editor
[^dg-conn]: https://docs.dbgate.io/dbgate/getting-started/connection
[^dg-set]: https://github.com/dbgate/dbgate/blob/master/packages/web/src/settings/SQLEditorSettings.svelte (`sqlEditor.limitRows`, editor keybind mode).
[^dg-chg]: https://github.com/dbgate/dbgate/blob/master/CHANGELOG.md (Vim keyboard bindings; process list + kill #1178; query history).
[^dg-lic]: https://github.com/dbgate/dbgate (GitHub license: GPL-3.0).
[^dg-stack]: https://github.com/dbgate/dbgate (JavaScript/Node.js) and https://www.dbgate.io/features/ ("web-based app is the same as desktop app").

[^ant-rel]: https://github.com/antares-sql/antares/releases/tag/v1.0.0
[^ant-readme]: https://github.com/antares-sql/antares
[^ant-docs]: https://antares-sql.app/docs/
[^ant-beta]: https://github.com/antares-sql/antares/releases/tag/v0.7.36-beta.5 (100,000-row default, Settings → Rows of query results).
[^ant-lic]: https://github.com/antares-sql/antares/blob/master/LICENSE
[^ant-chg]: https://github.com/antares-sql/antares/blob/master/CHANGELOG.md
