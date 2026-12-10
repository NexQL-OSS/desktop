# NexQL Desktop

Fast, native PostgreSQL workbench built in Rust + GPUI. It shares its connection, policy, schema-index and MCP code with `nexql-mcp`, and works with the same files as the NexQL VS Code extension.

## Status

The Phase 0–2 workbench is in place. Phase 3 (AI and visual intelligence) is next. Developed and tested on Linux only.

| Area | What works |
|---|---|
| Querying | Multi-statement scripts with one result tab each, every column type, server error details, cancel, EXPLAIN, EXPLAIN ANALYZE for read-only statements |
| Safety | Starts in READ mode (checked by the shared policy and by a read-only transaction on the server), per-profile access ceiling, audit log for writes |
| Results | Paged grid that spills to an encrypted file, cell editing with SQL preview and commit, CSV and JSON export |
| Editor | Tabs restored after restart, autocomplete, syntax diagnostics, saved queries, history, command palette |
| Explorer | Live object tree, object properties, SQL templates, CSV export and import of whole tables |
| Notebooks | Open, edit, run and save `.pgsql` files (outputs are never written to the file) |
| DBA | Dashboard, activity, lock tree, maintenance, backup and restore |
| psql | Built-in terminal running your `psql` |
| Connections | Add by URL, import from pgAdmin, `pg_service.conf`, DBeaver, `.pgpass` or VS Code settings, SSH tunnels with a jump host |
| MCP | Local socket server for AI tools, read-only, each client program approved by you |

Not built yet:

- Phase 3: AI assistant, index advisor, visual EXPLAIN and plan diff, ERD.
- Vim mode, screen reader support, translations.
- Guided create/alter dialogs (the explorer offers SQL templates instead).
- Connection groups in the sidebar.
- Packaging, updates and macOS/Windows builds.
- ADR-002 pinned dependencies: the shared crates are still plain path dependencies.

Known limits:

- Behind a transaction-mode pooler, column types are not shown and the grid is read-only.
- SSH keys with a passphrase must be loaded into `ssh-agent`. Wildcard entries in `known_hosts` are not matched.
- Saving from the Settings screen drops comments in `settings.json`.

## Build

Check out `mcp/` and `vsc-themes/` next to this directory.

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
| `~/.config/nexql/settings.json` | Theme, privacy mode, result memory, autocomplete |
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

## MCP

Point your AI tool at the command `nexql-desktop` with the argument `attach` while the app is running. The first connection from a new program is refused until you approve it in Settings.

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

The SSH tunnel test starts a throwaway `sshd` as your user:

```bash
NEXQL_TEST_PG_URL='postgres://postgres@127.0.0.1:55439/postgres?sslmode=disable' scripts/test-ssh.sh
```

## Design

Architecture decision records are in [`docs/adr/`](docs/adr/).
