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

<sub>Screenshots show a demo database. The bot conversations are staged samples, with figures taken from that database.</sub>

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

## See why it's slow

Visual EXPLAIN draws the plan as a tree and marks the steps worth looking at. Pin a baseline and compare the next plan with it, or test an index with [`hypopg`](https://github.com/HypoPG/hypopg): the index is hypothetical, so nothing is built on disk.

![Visual EXPLAIN of a join, with the sequential scan marked](docs/images/explain.webp)

## Ask the bot. Keep the data.

NexQL Bot reads your schema, runs read-only queries, explains plans and errors, and draws charts. SQL that changes something waits for your approval, and then still goes through READ mode, the access ceiling, the policy and the audit log.

<table>
<tr>
<th width="50%">Ask a question, get the query and a chart</th>
<th width="50%">Find the cause, approve the fix</th>
</tr>
<tr>
<td valign="top"><img src="docs/images/bot-answer.webp" alt="Sample chat: the bot queries paid revenue by country and answers with a bar chart"></td>
<td valign="top"><img src="docs/images/bot-approval.webp" alt="Sample chat: the bot finds a missing index and waits for approval to create it"></td>
</tr>
</table>

- **Start from where you are.** `Explain error` and `Fix query` appear on a failed statement, and `Ask AI` on a plan. Type `/` for commands and `@` to add tables, files or queries.
- **Follow the names.** Tables and columns in an answer link to the object in the explorer.
- **Bring your own model.**

| Where | Models |
|---|---|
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

![Server dashboard with live sessions, transactions and table sizes](docs/images/dashboard.webp)

**Notebooks with charts**

![A notebook cell with its result drawn as a bar chart](docs/images/notebook.webp)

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
