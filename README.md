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
| Explorer & ERD | Live object tree, object properties, foreign-key ERD explorer, guided create/alter dialogs (table, index, view, schema) with a SQL preview, CSV export and import of whole tables |
| Notebooks | Open, edit, run and save `.pgsql` files (outputs are never written to the file) |
| Assistant | Side panel with suggestions, code blocks you can copy or open in a tab, and approval cards; `Explain error` / `Fix query` on a failed statement and `Ask AI` on a plan. PrivacyBoundary (SQL literal scrubbing + PHI redaction), cost budget tracker, offline advisor, OpenAI/Anthropic/Gemini/OpenRouter/Ollama, `hypopg` what-if + approval gate |
| Visual EXPLAIN | Plan outline tree with bottleneck detection, baseline pinning, and `PlanDiff` metrics |
| DBA | Dashboard, activity, lock tree, maintenance, backup and restore (`user_dir` -> `cached pg-tools` -> `PATH`) |
| psql | Built-in terminal running your `psql` |
| Connections | Add by URL, import from pgAdmin, `pg_service.conf`, DBeaver, `.pgpass` or VS Code settings, SSH tunnels with a jump host, sidebar connection groups (`[profiles.<name>.desktop].group`) |
| MCP | Local socket server for AI tools, read-only, each client program approved by you |
| Diagnostics | `--doctor`, `--gpu-info`, `--diagnostics-bundle` (`0600` secret-free JSON), opt-in telemetry toggle (off by default) |
| Account & Updater | `nexql-account` Ed25519 license verification, tier gates (`Free` / `Sponsor` / `Singularity`), HKDF-SHA256 + ChaCha20-Poly1305 encrypted sync envelopes, signed staged updater (`Stable`/`Beta`/`Nightly`) with kill switch, package-manager guard, and `.boot-pending` crash-loop rollback |
| Keymaps | `keymap.json` overrides plus `Standard` / `Vim` preset selector in Settings. The Vim preset gives the SQL and notebook editors Normal / Insert / Visual / V-Line modes (shown in the status bar): `hjkl w b e W B E 0 ^ $ gg G` with counts, `d c y` with motions, `dd yy cc D C x X s S r p P`, `i a I A o O`, `u` / `Ctrl+R`, and `:w` (save), `:q` (close tab), `:wq`, `:run`, `:explain`, `:<line>` |

Documentation:

- [Running Against PHI (HIPAAStrict & PrivacyBoundary)](docs/running-against-phi.md)
- [Migrating from pgAdmin 4](docs/migrating-from-pgadmin.md)

Remaining release hardening:

- Code signing certificates (Apple Developer / Windows Authenticode; unsigned beta builds first).
- Screen reader support, translations.
- Vim preset: no `.` repeat, text objects (`iw`, `a(`), `f`/`t`, search, marks, macros, named registers or counted inserts yet.
- Guided dialogs for functions, sequences and other objects (the explorer offers a SQL template for functions).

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
| `~/.config/nexql/settings.json` | Theme, privacy mode, result memory, autocomplete. Comments and trailing commas are allowed; saving from Settings rewrites only the values that changed |
| `~/.config/nexql/keymap.json` | Key overrides, for example `{"run": "f5"}` |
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
| `Ctrl+Enter` | Run |
| `Ctrl+Shift+Enter` | Explain |
| `Ctrl+S` | Save query |
| `Ctrl+T` / `Ctrl+W` | New tab / close tab |
| `Esc` | Close overlay |

## Create and alter dialogs

The `+ Table`, `+ View`, `+ Index` and `+ Schema` chips above the object tree, the `Alter table` and `Create index` buttons on a table's properties, and the pencil on a schema row open guided dialogs. Each one shows the SQL it will write. `Open in editor` puts it in a new tab; `Run` does the same and then runs that tab, so READ mode, the access ceiling, the shared policy and the audit log apply exactly as for SQL you type. Names are quoted for you; type them plainly (a name already in double quotes is read as a quoted identifier). Data types, defaults, conditions and view queries are checked with the PostgreSQL parser and cannot add a statement.

## MCP

Point your AI tool at the command `nexql-desktop` with the argument `attach` while the app is running. The first connection from a new program is refused until you approve it in Settings.

## Assistant

The assistant panel opens from the title bar, the activity bar or the command palette. `Explain error` and `Fix query` appear in the Messages tab when a statement fails, and the Explain tab has `Ask AI` and `Test hypopg`. Prompts leave the machine only through the privacy boundary, and SQL the assistant proposes runs only after you approve it, through the normal run path (READ mode, access ceiling, policy and audit log all apply).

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
