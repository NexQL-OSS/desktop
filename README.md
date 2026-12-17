# NexQL Desktop

Fast, native PostgreSQL workbench built in Rust + GPUI. It shares its connection, policy, schema-index and MCP code with `nexql-mcp`, and works with the same files as the NexQL VS Code extension.

## Status

Phases 0–4 (Workbench MVP, AI Planner & Visual EXPLAIN/ERD, PG CLI resolver, diagnostics bundle, and cross-platform packaging scaffolding) are in place. Developed and tested on Linux; macOS and Windows builds are defined in [release.yml](.github/workflows/release.yml).

| Area | What works |
|---|---|
| Querying | Multi-statement scripts with one result tab each, every column type, server error details, cancel, EXPLAIN, EXPLAIN ANALYZE for read-only statements |
| Safety | Starts in READ mode (checked by the shared policy and by a read-only transaction on the server), per-profile access ceiling, audit log for writes |
| Results | Paged grid that spills to an encrypted file, cell editing with SQL preview and commit, CSV and JSON export |
| Editor | Tabs restored after restart, autocomplete, syntax diagnostics, saved queries, history, command palette |
| Explorer & ERD | Live object tree, object properties, foreign-key ERD explorer, guided create/alter dialogs (table, index, view, schema, sequence, function, procedure, type, role, trigger, grant, policy, database) with a SQL preview, CSV export and import of whole tables |
| Notebooks | Open, edit, run and save `.pgsql` files (outputs are never written to the file) |
| NexQL Bot | Side panel with streamed answers, steps that fold, cards for results, plans and approvals, and links from names to their tables; `Explain error` / `Fix query` on a failed statement and `Ask AI` on a plan. PrivacyBoundary (SQL literal scrubbing + PHI redaction), cost budget tracker, offline advisor, Anthropic, OpenAI, Gemini, DeepSeek, Moonshot, Mistral, OpenRouter, Ollama, LM Studio or any OpenAI-compatible endpoint, `hypopg` what-if + approval gate |
| Visual EXPLAIN | Plan outline tree with bottleneck detection, baseline pinning, and `PlanDiff` metrics |
| DBA | Dashboard, activity, lock tree, maintenance, backup and restore (`user_dir` -> `cached pg-tools` -> `PATH`) |
| psql | Built-in terminal running your `psql` |
| Connections | Add by URL, import from pgAdmin, `pg_service.conf`, DBeaver, `.pgpass` or VS Code settings, SSH tunnels with a jump host, sidebar connection groups (`[profiles.<name>.desktop].group`) |
| MCP | Local socket server for AI tools: read-only database access for programs you approve, and control of the app for those you allow (Linux; macOS untested) |
| Diagnostics | `--doctor`, `--gpu-info`, `--diagnostics-bundle` (`0600` secret-free JSON), opt-in telemetry toggle (off by default) |
| Account & Updater | `nexql-account` Ed25519 license verification, tier gates (`Free` / `Sponsor` / `Singularity`), HKDF-SHA256 + ChaCha20-Poly1305 encrypted sync envelopes, signed staged updater (`Stable`/`Beta`/`Nightly`) with kill switch, package-manager guard, and `.boot-pending` crash-loop rollback |
| Settings | Nine pages, each also in the palette (`Settings: ...`): General (update channel, telemetry, diagnostics, every config path), Appearance (interface and editor font and size, zoom, theme gallery, custom theme reload), Editor & keys (Vim / Standard, autocomplete, indentation, word wrap, format on save, a searchable shortcuts window that records keys and writes `keymap.json`), Connections (add, import, open), Privacy & data (HIPAA strict / Standard with confirmation, result memory), NexQL Bot (provider, model, base URL, key variable name with set / not-set status, budget, cloud-under-HIPAA consent), Integrations (MCP clients, `pg_tools_dir` with a tool check), Account, Help |
| Keymaps | `keymap.json` overrides plus `Standard` / `Vim` preset selector in Settings. The Vim preset gives the SQL and notebook editors Normal / Insert / Visual / V-Line modes (shown in the status bar): `hjkl w b e W B E 0 ^ $ gg G f F t T ; ,` with counts, `d c y` with motions and text objects, `dd yy cc D C x X s S r p P`, `i a I A o O` (with counts), `.`, `/ ? n N * #`, marks, named registers, `u` / `Ctrl+R`, and `:w` (save), `:q` (close tab), `:wq`, `:run`, `:explain`, `:<line>`. See [Vim preset](#vim-preset) |

Documentation:

- [Running Against PHI (HIPAAStrict & PrivacyBoundary)](docs/running-against-phi.md)
- [Migrating from pgAdmin 4](docs/migrating-from-pgadmin.md)

Remaining release hardening:

- Code signing certificates (Apple Developer / Windows Authenticode; unsigned beta builds first).
- Screen reader support, translations.
- Vim preset: no macros (`q` / `@`) and no uppercase (file) marks. Search patterns cover Vim's common syntax (below) but not back-references, `\{-}`, `\zs`, `\%` atoms or look-around; those give `E486: Invalid pattern`. A Visual-mode `p` is not repeated by `.`.
- Guided dialogs for domains, event triggers, rules, casts, extensions and foreign objects.

Known limits:

- Behind a transaction-mode pooler, column types are shown only for SELECT and VALUES. The grid can be edited only when the SELECT reads one table and lists plain columns or `*`. Expressions stay read-only. On servers older than PostgreSQL 14 no column types are shown.
- A passphrase typed for an SSH key is kept in memory until NexQL quits. It is not saved, so you type it again after a restart, unless the key is in `ssh-agent`.

## Build

Check out `mcp/` and `vsc-themes/` next to this directory.

The shared `nexql-*` crates are pinned to an `nexql-oss/mcp` release tag in `Cargo.toml` (ADR-002). A `[patch]` section at the end of `Cargo.toml` builds them from `../mcp/crates/*` instead, so changes there show up here without a release. To build from the pinned tag alone, delete that section. When you bump the tag, change it in `Cargo.toml` and the `ref:` of the `mcp` checkout in both workflows.

Linux needs clang/libclang, OpenSSL headers (for SQLCipher) and the Vulkan, Wayland, xkbcommon, xcb and D-Bus development libraries. The psql terminal and backup/restore use `psql`, `pg_dump` and `pg_restore` from your `PATH`.

```bash
cargo run --release -p nexql-desktop
```

```bash
./target/release/nexql-desktop --doctor
```

## Files

| Path | Contents |
|---|---|
| `~/.config/nexql/config.toml` | Connection profiles, shared with `nexql-mcp` |
| `~/.config/nexql/settings.json` | Everything on the Settings page: theme, privacy mode, result memory, autocomplete, keymap preset, telemetry, update channel, notifications for long queries (on, over 10 s), `pg_tools_dir`, AI provider (never the key itself). Comments and trailing commas are allowed; saving from Settings rewrites only the values that changed |
| `~/.config/nexql/keymap.json` | Key overrides, for example `{"run": "f5"}`. Settings > Editor & keys edits it in place, and changes made there apply at once; edits made to the file by hand apply on the next launch |
| `~/.config/nexql/themes/` | Custom themes |
| `~/.config/nexql/mcp-clients.json` | Approved MCP client programs |
| `~/.local/share/nexql/` | Encrypted state database (history, saved queries, open tabs, audit log) |

The state database is encrypted with a random key kept in your OS keyring (or an encrypted file if there is none). With the default `hipaa_strict` privacy mode, history is stored with literals and comments removed. Open tabs and saved queries hold your SQL as you wrote it, inside the encrypted database.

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

## Keys

| Key | Action |
|---|---|
| `Ctrl+K` | Command palette |
| `Ctrl+Enter` | Run the selection, or the statement at the cursor |
| `Ctrl+Shift+Enter` | Explain |
| `Ctrl+S` | Save query |
| `Ctrl+Shift+F` | Format SQL (selection or tab) |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Zoom in / out / reset |
| `Ctrl+T` / `Ctrl+W` | New tab / close tab |
| `Ctrl+Shift+W` | New window |
| `Esc` | Close overlay |

### Vim preset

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

## Create and alter dialogs

The `+ Table`, `+ View`, `+ Index`, `+ Sequence`, `+ Function`, `+ Procedure`, `+ Type` and `+ Schema` chips above the object tree, the `Alter table` and `Create index` buttons on a table's properties, the `Alter sequence` button on a sequence's properties, and the pencil on a schema row open guided dialogs. Each one shows the SQL it will write. `Open in editor` puts it in a new tab; `Run` does the same and then runs that tab, so READ mode, the access ceiling, the shared policy and the audit log apply exactly as for SQL you type. Names are quoted for you; type them plainly (a name already in double quotes is read as a quoted identifier). Data types, defaults, conditions and view queries are checked with the PostgreSQL parser and cannot add a statement. Sequence numbers are checked against the chosen type's range. A function or procedure body is put in a dollar quote whose tag does not occur in it, and is checked with the PostgreSQL parser (SQL) or the PL/pgSQL parser (`plpgsql`). A type is an enum (labels), a composite (attributes with checked data types) or a range (a checked subtype).

## MCP

Point your AI tool at the command `nexql-desktop` with the argument `attach` while the app is running. The first connection from a new program is refused until you approve it in Settings.

Approval gives read-only access to your databases. `Allow control`, next to an approved program, also lets it drive the window: open pages and objects, read and write the editor, run SQL. Those tools start with `app_`; reconnect the program to see them. Anything that changes something shows a card with the full SQL and waits for `Allow once`. Control ends when the app closes and is not available in HIPAA strict mode (ADR-012).

## NexQL Bot

The chat panel opens from the title bar, the activity bar or the command palette. `Explain error` and `Fix query` appear in the Messages tab when a statement fails, and the Explain tab has `Ask AI` and `Test hypopg`. Prompts leave the machine only through the privacy boundary, and SQL the bot proposes runs only after you approve it, through the normal run path (READ mode, access ceiling, policy and audit log all apply).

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

## Design

Architecture decision records are in [`docs/adr/`](docs/adr/).
