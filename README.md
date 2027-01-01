<div align="center">

<img src="packaging/icons/nexql-desktop.png" width="88" alt="NexQL Desktop icon">

# NexQL Desktop

### Postgres at the speed of _your keyboard._

A native PostgreSQL workbench, written in Rust and drawn on the GPU.<br>
It opens every connection in READ mode, keeps your history encrypted, and shares one config with NexQL for VS Code and NexQL MCP.

**Public beta · Linux, macOS, Windows**

[Website](https://nexql.astrx.dev/desktop) · [Download](#download-the-beta) · [NexQL Bot](#ask-the-bot-keep-the-data) · [Keys](#keys) · [Changelog](CHANGELOG.md) · [Report an issue](https://github.com/NexQL-OSS/desktop/issues)

</div>

![NexQL Desktop: explorer, SQL editor, results and NexQL Bot in one window](docs/images/workbench.webp)

<sub>Screenshots are from 0.3.0 and show a made-up shop; only the small approval card further down is older. The bot conversations are real, recorded with Claude Sonnet through Claude Code.</sub>

## Download the beta

| | x86_64 | ARM64 |
|---|---|---|
| **Linux** | [AppImage](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-linux-x86_64.AppImage) · [deb](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-linux-amd64.deb) · [tar.gz](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-linux-x86_64.tar.gz) | [AppImage](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-linux-aarch64.AppImage) · [deb](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-linux-arm64.deb) · [tar.gz](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-linux-aarch64.tar.gz) |
| **macOS** | [dmg](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-macos-x86_64.dmg) · [tar.gz](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-macos-x86_64.tar.gz) | [dmg](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-macos-arm64.dmg) · [tar.gz](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-macos-arm64.tar.gz) |
| **Windows** | [msi](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-windows-x86_64.msi) · [zip](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-windows-x86_64.zip) | [msi](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-windows-arm64.msi) · [zip](https://github.com/NexQL-OSS/desktop/releases/latest/download/nexql-desktop-windows-arm64.zip) |

Every release ships [`SHA256SUMS.txt`](https://github.com/NexQL-OSS/desktop/releases/latest/download/SHA256SUMS.txt). Linux needs a Vulkan driver and a Wayland or X11 session.

Manifests for Homebrew, winget, Flatpak and the AUR are in [`packaging/`](packaging/README.md); they are not published yet.

> [!NOTE]
> Builds that are not code-signed yet show a warning when you open them. A signed Windows build may show one too until enough people have downloaded it. On macOS, allow the app under System Settings › Privacy & Security › Open Anyway. On Windows, choose More info › Run anyway. NexQL Desktop is developed and tested on Linux; macOS and Windows have had less testing.

**Check it before you connect anything.** The doctor prints where NexQL keeps its files, how many profiles it found, and which PostgreSQL tools it will use.

```bash
nexql-desktop --doctor
```

`nexql-desktop --help` lists the other options. To link to a table from a wiki or a ticket, write `nexql://connection/database/object/schema/name`: NexQL shows it in the explorer, and asks first when it has to connect.

### From open to first plan

| | | |
|---|---|---|
| `+` | **Add a connection** | Paste a URL, or import from another tool. |
| `READ` | **It opens read-only** | Every connection starts in READ. A profile's ceiling can keep it there. |
| `Ctrl` `Enter` | **Run** | Runs the selection, or the statement at the cursor. |
| `Ctrl` `Shift` `Enter` | **Explain** | The plan as a tree, with the costly steps marked. |

## READ by default. See the SQL first.

Two locks, not one: NexQL's shared policy checks each statement in the app, and a read-only transaction enforces it on the server.

- **Per-profile ceiling.** With `access_mode = "read"` in a profile, a session on it cannot switch to WRITE.
- **Edit a cell, see the statement.** Grid edits are staged, shown as SQL, then committed.
- **Writes are audited** on your machine, in an encrypted database.

When READ mode stops a statement, nothing has changed. You can run it once in WRITE, or switch.

In WRITE, an `UPDATE` or `DELETE` without `WHERE` asks first and says how many rows it would touch. **Dry run** (`Ctrl+E D`) shows what a change does and rolls it back. Before a schema change on an existing table, the **lock forecast** (`Ctrl+E L`) says which lock it takes, whether the table is rewritten and who would wait.

![READ mode blocks an UPDATE and offers Run once in WRITE](docs/images/read-mode.webp)

![Dry run of an UPDATE: 517 rows affected, everything rolled back](docs/images/dry-run.webp)

## See why it's slow

Visual EXPLAIN draws the plan as a tree and marks the steps worth looking at. Pin a baseline and compare the next plan with it, or test an index with [`hypopg`](https://github.com/HypoPG/hypopg): the index is hypothetical, so nothing is built on disk.

![Visual EXPLAIN of a join, with the share of time each step takes](docs/images/explain.webp)

## Ask the bot. Keep the data.

![Recorded session: NexQL Bot finds out why refunds were paid more than once, then marks 517 rows after approval](docs/images/refund-case.gif)

<sub>A real session, recorded in 0.3.0 with Claude Sonnet through Claude Code. The shop and its data are made up, with a planted bug so the answer could be checked. Waiting times are shortened. [Watch it as a video](https://nexql.astrx.dev/desktop#case).</sub>

NexQL Bot reads your schema, runs read-only queries, explains plans and errors, and draws charts. SQL that changes something waits for your approval, and then still goes through READ mode, the access ceiling, the policy and the audit log.

<table>
<tr>
<th width="50%">Ask a question, get the cause and the cost</th>
<th width="50%">See the SQL, then allow it or not</th>
</tr>
<tr>
<td valign="top"><img src="docs/images/bot-answer.webp" alt="The bot explains that refunds were recorded more than once: 262 refunds, 517 extra rows, 207,105.21"></td>
<td valign="top"><img src="docs/images/bot-approval.webp" alt="The bot wants to update the extra refunds; a card shows the SQL with Decline and Allow once"></td>
</tr>
</table>

- **Start from where you are.** `Explain error` and `Fix query` appear on a failed statement, and `Ask AI` on a plan. Type `/` for commands and `@` to add tables, files or queries.
- **Follow the names.** Tables and columns in an answer link to the object in the explorer.
- **Bring your own model.**

| Where | Models |
|---|---|
| NexQL AI | Free models to start, then low-cost ones. No API key: sign in with GitHub, or with a Sponsor or Singularity license key |
| On your machine | Ollama, LM Studio, or the built-in offline advisor |
| Cloud | Anthropic, OpenAI, Gemini, DeepSeek, Moonshot, Mistral, OpenRouter |
| Your own endpoint | Any OpenAI-compatible server |
| An agent CLI you have installed | Claude Code, Codex, OpenCode, Copilot, Cursor, Gemini CLI |

**What the model sees** depends on the privacy mode, in Settings › Privacy & data:

| | Standard (default) | HIPAA strict |
|---|---|---|
| Emails, phone and SSN-like numbers | Redacted | Redacted |
| Rows the bot reads | Can be sent to the model | Values in columns that look like identifiers (names, contact details, record numbers) are masked |
| SQL in the editor, saved queries and plans | Sent, with the redactions above | Values are masked too |
| Cloud models | Allowed | Blocked until you allow them |
| Query history | Encrypted | Encrypted, with literals and comments removed |

API keys are kept in your OS keyring or read from an environment variable, never written to `settings.json`. Telemetry is opt-in.

## One config. Three ways in.

Add a connection once and the VS Code extension, the MCP server and the desktop app all see it. Passwords stay in your OS keyring.

| | |
|---|---|
| **[NexQL for VS Code](https://nexql.astrx.dev/vscode)** | Opens the same `.pgsql` notebooks. Results are never written into the file. |
| **NexQL Desktop** | You are here. SSH tunnels with a jump host, and a pooler mode per connection. |
| **[NexQL MCP](https://nexql.astrx.dev/mcp)** | Gives AI tools access to your databases. |

### Let your AI tools attach

While the app is running, point your AI tool at the command `nexql-desktop` with the argument `attach`. A new program is refused until you approve it in Settings.

- **Approved** programs can read your databases.
- **`Allow control`** also lets a program drive the window: open pages and objects, use the editor, run SQL. These tools start with `app_`; reconnect the program to see them.
- **Every change asks.** A card shows the full SQL and waits for `Allow once`. Control ends when the app closes, and is not available in HIPAA strict mode ([ADR-012](docs/adr/012-agent-control-of-the-app.md)).

This works on Linux. macOS is untested, and Windows is not supported yet.

<img src="docs/images/agent-approval.webp" width="460" alt="A card asking whether to allow claude to run an UPDATE, with Decline and Allow once">

## Bring your connections. Leave the passwords.

Import from **pgAdmin**, **DBeaver**, **`pg_service.conf`**, **`.pgpass`**, **VS Code settings** or a **`.env` file** in Settings › Connections. Passwords are never imported; you are asked on first connect. Coming from pgAdmin? Read the [pgAdmin guide](docs/migrating-from-pgadmin.md). Coming from DBeaver? Read the [DBeaver guide](docs/migrating-from-dbeaver.md).

## The rest of the workbench, one palette away

`Ctrl` `K` finds every command, object, connection and theme.

![The command palette](docs/images/palette.webp)

| | |
|---|---|
| **Editor** | Autocomplete, snippets, syntax diagnostics, formatting, saved queries, history, dry run, tabs restored after a restart |
| **Results** | One result tab per statement, every column type, cancel, hide, pin and reorder columns, charts, statistics, pivot and transpose, CSV and JSON export |
| **Connections** | Several servers and databases open at once, each with its own access mode, results and psql session |
| **ERD** | Walk the schema by its foreign keys, from any table |
| **DBA** | Dashboard, health page, LISTEN/NOTIFY, activity, lock tree, server configuration, schema diff |
| **Maintenance and backup** | `VACUUM`, `ANALYZE`, `REINDEX`, and backup and restore with your own `pg_dump` and `pg_restore` |
| **psql** | Your own `psql`, in a pane beside the editor |
| **Guided dialogs** | Create and alter tables, views, indexes, functions, roles, triggers, grants, policies and more, always with the SQL shown first |
| **Notebooks** | Open, run and save `.pgsql` files. Outputs are never written to the file |
| **Keys** | Standard or Vim, and every shortcut can be changed (`F1`) |
| **Without a mouse** | Every control has a name for screen readers and is reached with the keyboard |

**ERD explorer**

![Entity relationship diagram of the demo shop](docs/images/erd.webp)

**Server dashboard**

![Server dashboard with live sessions, transactions, cache and locks](docs/images/dashboard.webp)

**Notebooks with charts**

![A notebook with a query result drawn as a bar chart](docs/images/notebook.webp)

## How it compares

Measured against five other free PostgreSQL tools on one Linux laptop (Core i5-9300H, 16 GB) with PostgreSQL 17, in December 2026. Bold is the best in the row.

| Startup and idle | NexQL | pgAdmin 4 | DBeaver CE | Beekeeper CE | DbGate CE | Antares SQL |
|---|---:|---:|---:|---:|---:|---:|
| Ready to use | **0.53 s** | 5.16 s | 6.07 s | 3.47 s | 1.53 s | 1.77 s |
| First window | **0.28 s** | 0.33 s | 3.32 s | 2.47 s | **0.28 s** | 0.77 s |
| Idle memory | **175 MB** | 609 MB | 624 MB | 878 MB | 396 MB | 445 MB |
| Idle CPU, one core | **0.23%** | 1.40% | 0.97% | 1.80% | 0.73% | 0.97% |
| Size on disk | **81 MB** | 711 MB | 222 MB | 1,132 MB | 551 MB | 360 MB |

| Large results | NexQL | pgAdmin 4 | DBeaver CE | Beekeeper CE | DbGate CE | Antares SQL |
|---|---:|---:|---:|---:|---:|---:|
| 100,000 rows: time to show | **0.56 s** | 16.4 s | 48.4 s | 9.12 s | 2.20 s | 2.89 s |
| 100,000 rows: peak memory | **214 MB** | 2,663 MB | 1,086 MB | 1,863 MB | 737 MB | 916 MB |
| 1,000,000 rows: time to show | **3.90 s** | not reached | not reached | not reached | 12.9 s | 27.5 s |
| 1,000,000 rows: peak memory | **328 MB** | not reached | not reached | not reached | 815 MB | 3,446 MB |
| Most rows shown | **1,000,000** | 250,000 | 250,000 | 500,000 | **1,000,000** | **1,000,000** |
| Scrolling 10 s: CPU time | **1.36 s** | 13.9 s | 3.33 s | 12.8 s | 4.42 s | 3.56 s |
| 30 queries in a row: CPU time | **0.84 s** | 14.3 s | 33.3 s | 6.65 s | 8.91 s | 12.8 s |
| 30 queries in a row: total time | 6.84 s | 19.0 s | 25.6 s | **5.19 s** | 12.1 s | 11.7 s |

- **What was measured.** Medians of 5 starts and of 3 runs with large results. No app connects at startup. Each step had a limit of 2 minutes and 6 GB of memory; "not reached" means the tool hit a limit or stopped responding at a smaller size.
- **Versions.** NexQL 0.3.0, pgAdmin 9.20, DBeaver 26.3.1, Beekeeper Studio 6.3.5, DbGate 7.4.0, Antares 1.0.0. NexQL was measured on 24 December, the others on 21 and 22 December.
- **Row limits were lifted.** By default DBeaver fetches 200 rows at a time and pgAdmin shows 1,000 per page, so everyday use of both is quicker than this table suggests.
- **Where NexQL does not lead.** DbGate opens its window as fast, and Beekeeper finishes 30 queries sooner. NexQL also keeps part of a large result in encrypted files on disk, which is part of why its memory stays low.

Charts, raw data and how to repeat it: [benchmark page](bench/public/README.md).

### Features

NexQL 0.3.0 was checked against its source and tests. The other tools were checked against their own documentation, not by hand, in December 2026. "Paid" means a paid edition has it, and "?" that the documentation does not say. The last 7 rows are everything on the list that NexQL lacks and another free edition has.

| Feature | NexQL | pgAdmin 4 | DBeaver CE | Beekeeper CE | DbGate CE | Antares SQL |
|---|:---:|:---:|:---:|:---:|:---:|:---:|
| Graphical EXPLAIN / execution plan viewer | Yes | Yes | Yes | Partly | No | No |
| SQL notebooks (cell-based, .pgsql) | Yes | No | No | No | No | No |
| AI assistant / chat | Yes | Yes | Partly | Paid | Paid | Yes |
| Directly edit query results | Yes | Yes | ? | Paid | Paid | ? |
| Table data comparison | Yes | No | Paid | No | Paid | No |
| Schema diff / compare | Yes | Yes | Paid | Partly | Paid | No |
| ER diagram viewer | Yes | Yes | Yes | Paid | Yes | Yes |
| Native backup/restore UI (pg_dump/pg_restore) | Yes | Yes | Yes | Paid | Partly | Partly |
| Job scheduling (pgAgent / pg_cron) | Yes | Yes | Paid | No | No | Partly |
| Role/user and permission management | Yes | Yes | Yes | No | No | Yes |
| Monitoring dashboard and result charts | Yes | Yes | Partly | No | Paid | No |
| Import from other tools (connections/settings) | Yes | No | Yes | No | Partly | Partly |
| Vim keybindings mode | Yes | No | No | Yes | Yes | No |
| Command palette | Yes | No | No | No | No | Yes |
| PHI redaction and encrypted audit log | Yes | No | No | No | No | No |
| Localization / translated UI | No | Yes | Yes | Yes | Yes | Yes |
| Multiple database engines (beyond PostgreSQL) | No | No | Yes | Yes | Yes | Yes |
| PostGIS geometry / spatial viewer | No | Yes | Yes | Partly | No | No |
| Mock / fake data generation | No | No | Paid | Partly | No | Yes |
| Web / server deployment mode | No | Yes | No | No | Yes | No |
| Grouping rows in result grid | No | No | Yes | No | Paid | No |
| PL/pgSQL procedural debugger | No | Yes | Paid | No | No | No |

<details>
<summary><b>All 57 features</b></summary>

**Editor and queries**

| Feature | NexQL | pgAdmin 4 | DBeaver CE | Beekeeper CE | DbGate CE | Antares SQL |
|---|:---:|:---:|:---:|:---:|:---:|:---:|
| Multi-tab SQL editor with syntax highlighting | Yes | Yes | Yes | Yes | Yes | Yes |
| Schema-aware SQL autocomplete | Yes | Yes | Yes | Yes | Yes | Yes |
| Graphical EXPLAIN / execution plan viewer | Yes | Yes | Yes | Partly | No | No |
| Searchable query history | Yes | Yes | Yes | Yes | Yes | Yes |
| Saved snippets / SQL templates | Yes | Yes | Yes | Partly | Partly | Partly |
| Visual query builder / query designer | No | No | Paid | No | Paid | No |
| Grouping rows in result grid | No | No | Yes | No | Paid | No |
| Scripting / macros (recorded macros or script automation) | Partly | Yes | Yes | No | Yes | No |
| SQL formatter | Yes | Partly | Yes | ? | Yes | Yes |
| Open/save .sql files and restore tabs | Yes | Yes | Yes | Yes | Yes | Yes |
| SQL notebooks (cell-based, .pgsql) | Yes | No | No | No | No | No |

**AI**

| Feature | NexQL | pgAdmin 4 | DBeaver CE | Beekeeper CE | DbGate CE | Antares SQL |
|---|:---:|:---:|:---:|:---:|:---:|:---:|
| AI assistant / chat | Yes | Yes | Partly | Paid | Paid | Yes |

**Data**

| Feature | NexQL | pgAdmin 4 | DBeaver CE | Beekeeper CE | DbGate CE | Antares SQL |
|---|:---:|:---:|:---:|:---:|:---:|:---:|
| Inline table data editing | Yes | Yes | Yes | Yes | Yes | Yes |
| Directly edit query results | Yes | Yes | ? | Paid | Paid | ? |
| Import data from files (CSV/JSON/SQL) | Yes | Yes | Yes | Paid | Yes | Partly |
| Export results (CSV/JSON and more) | Yes | Partly | Yes | Partly | Yes | Yes |
| Native backup/restore UI (pg_dump/pg_restore) | Yes | Yes | Yes | Paid | Partly | Partly |
| Table data comparison | Yes | No | Paid | No | Paid | No |
| Mock / fake data generation | No | No | Paid | Partly | No | Yes |
| PostGIS geometry / spatial viewer | No | Yes | Yes | Partly | No | No |
| Filter and sort data grid | Yes | Yes | Yes | Yes | Yes | Yes |
| Manual commit / transaction control | Yes | Yes | Yes | Yes | Yes | Yes |
| Foreign-key / master-detail navigation | Yes | ? | Yes | Yes | Paid | Yes |
| Import from other tools (connections/settings) | Yes | No | Yes | No | Partly | Partly |

**Schema**

| Feature | NexQL | pgAdmin 4 | DBeaver CE | Beekeeper CE | DbGate CE | Antares SQL |
|---|:---:|:---:|:---:|:---:|:---:|:---:|
| Database object browser / tree | Yes | Yes | Yes | Yes | Yes | Yes |
| ER diagram viewer | Yes | Yes | Yes | Paid | Yes | Yes |
| ERD design with DDL generation | Yes | Yes | Paid | No | ? | No |
| Schema diff / compare | Yes | Yes | Paid | Partly | Paid | No |
| No-code table creator / editor | Yes | Yes | Yes | Yes | Yes | Yes |
| Create/edit indexes, foreign keys and constraints | Yes | Yes | Yes | Yes | Yes | Yes |
| Partition management | Partly | Yes | Yes | ? | No | No |
| Tablespace management | Partly | Yes | Yes | No | No | No |
| Foreign data wrappers / foreign tables UI | Yes | Yes | Yes | No | No | No |
| Event trigger management | Yes | Yes | Yes | No | No | No |
| Extensions management UI | Yes | Yes | Yes | No | No | No |
| Maintenance dialogs (VACUUM/ANALYZE/REINDEX) | Yes | Yes | Yes | No | No | No |
| View/generate DDL scripts for objects | Yes | Yes | Yes | Partly | ? | ? |
| Role/user and permission management | Yes | Yes | Yes | No | No | Yes |
| Bulk grant wizard | Partly | Yes | No | No | No | No |
| PL/pgSQL procedural debugger | No | Yes | Paid | No | No | No |
| Persisted/offline schema index | Partly | No | No | No | No | No |

**Server**

| Feature | NexQL | pgAdmin 4 | DBeaver CE | Beekeeper CE | DbGate CE | Antares SQL |
|---|:---:|:---:|:---:|:---:|:---:|:---:|
| Server activity / session monitor with kill | Yes | Yes | Yes | No | Yes | Yes |
| Monitoring dashboard and result charts | Yes | Yes | Partly | No | Paid | No |
| Job scheduling (pgAgent / pg_cron) | Yes | Yes | Paid | No | No | Partly |

**Connections**

| Feature | NexQL | pgAdmin 4 | DBeaver CE | Beekeeper CE | DbGate CE | Antares SQL |
|---|:---:|:---:|:---:|:---:|:---:|:---:|
| SSH tunnel connections | Yes | Yes | Yes | Yes | Yes | Yes |
| SSL/TLS connections | Yes | Yes | Yes | Yes | Yes | Yes |
| Organize connections in folders | Yes | Yes | Yes | Yes | ? | Yes |
| Read-only connection mode | Yes | ? | Yes | Yes | Yes | Yes |
| PHI redaction and encrypted audit log | Yes | No | No | No | No | No |

**Platform**

| Feature | NexQL | pgAdmin 4 | DBeaver CE | Beekeeper CE | DbGate CE | Antares SQL |
|---|:---:|:---:|:---:|:---:|:---:|:---:|
| Multiple database engines (beyond PostgreSQL) | No | No | Yes | Yes | Yes | Yes |
| Web / server deployment mode | No | Yes | No | No | Yes | No |
| Plugin / extension system | Partly | ? | Partly | Partly | No | No |
| Multi-window / split workspace | Yes | ? | ? | Yes | ? | Partly |
| Localization / translated UI | No | Yes | Yes | Yes | Yes | Yes |
| Keyboard and screen-reader accessibility | Yes | ? | ? | ? | ? | Yes |
| Vim keybindings mode | Yes | No | No | Yes | Yes | No |
| Command palette | Yes | No | No | No | No | Yes |

</details>

The source for every cell is in [`bench/features.json`](bench/features.json). Something wrong or out of date? [Tell us](https://github.com/NexQL-OSS/desktop/issues).

## Keys

On macOS, read `Ctrl` as `Cmd`. The chords that start with `Ctrl+G` and `Ctrl+L`, and `Ctrl+Tab`, stay on `Ctrl`; replace is `Cmd+Alt+F`. **Settings › Editor & keys** can switch all of them back to `Ctrl`.

| Key | Action |
|---|---|
| `Ctrl+K` | Command palette |
| `Ctrl+Enter` | Run the selection, or the statement at the cursor |
| `Ctrl+Shift+Enter` | Explain |
| `Ctrl+Alt+Enter` | Explain analyze (read-only statements) |
| `Ctrl+E D` | Dry run: run a change, see what it did, roll it back |
| `Ctrl+E L` | Lock forecast: what a schema change would lock. Nothing is run |
| `Ctrl+Shift+X` | Cancel the running query |
| `Ctrl+P` | Find an object |
| `Ctrl+S` | Save query |
| `Ctrl+Shift+F` | Format SQL (selection or tab) |
| `Ctrl+/` | Toggle comment |
| `Ctrl+T` / `Ctrl+W` | New tab / close tab |
| `Ctrl+Shift+W` | New window |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Zoom in / out / reset |
| `F6` / `Shift+F6` | Next / previous part of the window |
| `F2` | Edit the selected cell |
| `F1` | Search, record and reset shortcuts |
| `Esc` | Close overlay |

<a id="vim-preset"></a>
<details>
<summary><b>Vim preset</b>: motions, text objects, registers, marks and commands</summary>

With the `Vim` keymap preset (Settings), the SQL and notebook editors are modal. The status bar shows the mode and any keys still waiting for more (`"a`, `2d`, `f`, `/pattern`).

| Keys | Action |
|---|---|
| `h j k l`, `w b e W B E`, `0 ^ $`, `gg G`, `{n}G` | Motions, with counts |
| `f{c} F{c} t{c} T{c}` | To (or just before) the next / previous `{c}` on the line; `;` repeats, `,` repeats backwards |
| `/pattern` `?pattern` then `Enter`, `n` `N` | Search forward / backward (case-sensitive, wraps around); `n` repeats in the same direction, `N` in the other. An empty pattern repeats the last one. The pattern is a Vim regular expression: `.` `*` `^` `$` `[a-z]` as usual, `\(` `\)` `\|` `\+` `\=` `\?` `\{n,m}` for groups, alternation and repeats (a bare `(` `+` `?` `\|` is plain text), `\<` `\>` word edges, `\d \w \s \a \l \u`, `\c` ignores case, `\v` starts very-magic syntax. Matching uses Rust's `regex` engine |
| `*` `#` | Search forward / backward for the whole word under the cursor |
| `m{a-z}`, `` `{a-z} ``, `'{a-z}` | Set a mark; jump to its exact position, or to the first non-blank of its line |
| `d c y` + motion or text object | Delete, change, yank (`dd cc yy` for lines; `D C x X s S Y` shortcuts) |
| `iw aw iW aW`, `i" a" i' a'`, `` i` a` ``, `i( a( ib ab`, `i[ a[`, `i{ a{ iB aB` | Text objects, after `d c y` or in Visual mode |
| `"{a-z}` before `y d c x p P` | Use a named register; `"{A-Z}` appends to it, `"_` discards |
| `p P`, `r{c}`, `u`, `Ctrl+R` | Put, replace, undo, redo, with counts |
| `i a I A o O` | Insert; a count types the text that many times (`3ihi<Esc>` gives `hihihi`) |
| `.` | Repeat the last change, including the text typed with it; `{n}.` replaces its count. After a Visual `d c x` the same amount of text is changed: the same number of characters, or the same number of lines (and in the last line, the same number of characters). A count does not apply to a Visual repeat |
| `v V`, then `o` | Visual and line-visual selection; `o` swaps the ends |
| `:w :q :wq :run :explain :{line}` | Save, close the tab, run, explain, go to a line |

</details>

<details>
<summary><b>Create and alter dialogs</b>: how the SQL is built and checked</summary>

The `+ Table`, `+ View`, `+ Index`, `+ Sequence`, `+ Function`, `+ Procedure`, `+ Type` and `+ Schema` chips above the object tree, the `Alter table` and `Create index` buttons on a table's properties, the `Alter sequence` button on a sequence's properties, and the pencil on a schema row open guided dialogs. Each one shows the SQL it will write. `Open in editor` puts it in a new tab; `Run` does the same and then runs that tab, so READ mode, the access ceiling, the shared policy and the audit log apply exactly as for SQL you type. Names are quoted for you; type them plainly (a name already in double quotes is read as a quoted identifier). Data types, defaults, conditions and view queries are checked with the PostgreSQL parser and cannot add a statement. Sequence numbers are checked against the chosen type's range. A function or procedure body is put in a dollar quote whose tag does not occur in it, and is checked with the PostgreSQL parser (SQL) or the PL/pgSQL parser (`plpgsql`). A type is an enum (labels), a composite (attributes with checked data types) or a range (a checked subtype).

</details>

## Files

| Path | Contents |
|---|---|
| `~/.config/nexql/config.toml` | Connection profiles, shared with `nexql-mcp` |
| `~/.config/nexql/settings.json` | Everything on the Settings page: theme (or one for light and one for dark), privacy mode, result memory, autocomplete, keymap preset, telemetry, update channel, notifications for long queries (on, over 10 s), `pg_tools_dir`, AI provider (never the key itself). Comments and trailing commas are allowed; saving from Settings rewrites only the values that changed |
| `~/.config/nexql/keymap.json` | Key overrides, for example `{"run": "f5"}`. Settings > Editor & keys edits it in place, and changes made there apply at once; edits made to the file by hand apply on the next launch |
| `~/.config/nexql/themes/` | Custom themes |
| `~/.config/nexql/snippets/` | `*.code-snippets` files in the format of VS Code. Read when NexQL starts |
| `~/.config/nexql/mcp-clients.json` | Approved MCP client programs |
| `~/.local/share/nexql/` | Encrypted state database (history, saved queries, open tabs, audit log) |

The state database is encrypted with a random key kept in your OS keyring (or an encrypted file if there is none). In HIPAA strict mode, history is stored with literals and comments removed. Open tabs and saved queries hold your SQL as you wrote it, inside the encrypted database.

Desktop-only profile settings:

```toml
[profiles.prod.desktop]
pooler_mode = "auto"          # auto | session | transaction

[profiles.prod.desktop.ssh]
host = "bastion.example.com"
user = "deploy"
identity_file = "~/.ssh/id_ed25519"   # omit to use ssh-agent
jump = "user@jump.example.com:22"     # optional
```

## Known limits, said plainly

Remaining release hardening:

- Code signing certificates (Apple Developer / Windows Authenticode; unsigned beta builds first).
- Translations.
- Vim preset: no macros (`q` / `@`) and no uppercase (file) marks. Search patterns cover the common syntax listed under [Vim preset](#vim-preset) but not back-references, `\{-}`, `\zs`, `\%` atoms or look-around; those give `E486: Invalid pattern`. A Visual-mode `p` is not repeated by `.`.
- Guided dialogs for domains, event triggers, rules, casts, extensions and foreign objects.

Known limits:

- Tested on PostgreSQL 15 to 19. The parser knows the syntax of 18: on a 19 server, READ mode refuses what is new in 19.
- A dry run cannot undo everything. Sequences advance, and functions that reach outside the database are not taken back.
- Behind a transaction-mode pooler, column types are shown only for SELECT and VALUES. The grid can be edited only when the SELECT reads one table and lists plain columns or `*`. Expressions stay read-only. On servers older than PostgreSQL 14 no column types are shown.
- A passphrase typed for an SSH key is kept in memory until NexQL quits. It is not saved, so you type it again after a restart, unless the key is in `ssh-agent`.

**If something is off:**

| Problem | Try |
|---|---|
| The window is blank or looks wrong | Update your graphics driver and check Vulkan, then share the output of `nexql-desktop --gpu-info` |
| psql or backup cannot find PostgreSQL tools | Install the client tools, or set `pg_tools_dir` in Settings. `nexql-desktop --doctor` shows what it found |
| Cells cannot be edited behind PgBouncer | Set `pooler_mode = "transaction"` under `[profiles.<name>.desktop]` if detection guesses wrong |
| Reporting an issue | `nexql-desktop --diagnostics-bundle` writes a JSON report with no passwords and no SQL |

## Free to use

The workbench is free, including EXPLAIN, NexQL Bot, the DBA tools and MCP. Paid plans are being finalised during the beta; see the [website](https://nexql.astrx.dev/desktop).

## Build

Check out `vsc-themes/` next to this directory, at the commit in `vsc-themes.ref` (or set `NEXQL_THEMES_DIR` to its path). Cargo fetches everything else.

The shared `nexql-*` crates come from one `nexql-oss/mcp` commit, pinned in `Cargo.toml` (ADR-002). To build them from a sibling `../mcp` checkout instead, add `--config dev/sibling-mcp.toml` to any cargo command. That rewrites `Cargo.lock`, so undo that file before you commit. `scripts/check-pins.sh` checks that every pin agrees.

Linux needs clang/libclang, OpenSSL headers (for SQLCipher) and the Vulkan, Wayland, xkbcommon, xcb and D-Bus development libraries. The psql terminal and backup/restore use `psql`, `pg_dump` and `pg_restore` from your `PATH`.

```bash
cargo run --release -p nexql-desktop
```

```bash
./target/release/nexql-desktop --doctor
```

### Extending the app

Other builds can replace the panel through `nexql_desktop::ext` (ADR-001): the app is also a library, `nexql_desktop::run(Extensions)` starts it, and an `AgentExtension` gets an `AgentHost` with the window's state, a read-only tool session, and `run_approved` for SQL the person approves. Panels draw with `nexql_desktop::kit` so they match the window. The `test-support` feature adds an offscreen window (`nexql_desktop::testing`) for their screenshot tests.

## Tests

```bash
cargo fmt --all -- --check
```

```bash
cargo clippy --workspace --all-targets -- -D warnings
```

```bash
cargo test --workspace
```

Tests that need a server are skipped unless `NEXQL_TEST_PG_URL` points at a **disposable** database; they create and drop objects.

```bash
docker run --rm -d --name nexql-test-pg -e POSTGRES_HOST_AUTH_METHOD=trust -p 127.0.0.1:55439:5432 postgres:17
```

```bash
NEXQL_TEST_PG_URL='postgres://postgres@127.0.0.1:55439/postgres?sslmode=disable' cargo test --workspace
```

CI also runs the ignored screenshot test offscreen on lavapipe and uploads the PNGs as the `desktop-screenshots` workflow artifact (kept 14 days).

The SSH tunnel test starts a throwaway `sshd` as your user:

```bash
NEXQL_TEST_PG_URL='postgres://postgres@127.0.0.1:55439/postgres?sslmode=disable' scripts/test-ssh.sh
```

## Design and license

Architecture decision records are in [`docs/adr/`](docs/adr/). The crates in this repository are licensed `Apache-2.0 OR GPL-3.0-only` ([Apache](LICENSE-APACHE), [GPL](LICENSE-GPL)). The shared `nexql-*` crates from [`nexql-oss/mcp`](https://github.com/NexQL-OSS/mcp), which every build includes, are `GPL-3.0-only`.
