## Release checks (fill in before publishing)

Steps and cell values: `docs/qa-matrix.md`. Every cell needs a value.

| Check | macos-arm64 | macos-x86_64 | windows-x64 | linux-x11 | linux-wayland |
|---|---|---|---|---|---|
| INSTALL: install, upgrade in the app from the last release, uninstall | | | | | |
| CONN-PW: password kept in the system keyring | | | | | |
| CONN-SSL, CONN-CERT: verify-full, client certificate | | | | | |
| CONN-SSH: ssh-agent | n/a | n/a | | n/a | n/a |
| CONN-CLOUD: one cloud sign-in | | | | | |
| BACKUP: back up and restore the demo shop | | | | | |
| PSQL: line editing, Ctrl+C, resize | | | | | |
| NOTEBOOK: double-click a `.pgsql` file | | | | | |
| BOT: one question, one approval, a real provider | | | | | |
| AGENT: attach an outside AI tool | | | known gap | | |
| FIRST-GPU: start without a usable GPU | | | | | |
| FIRST-TOOLS: start without the PostgreSQL client tools | | | | | |
| Result grid: a very wide, a very long and a NULL-heavy result; copy, export, edit | | | | | |
| Shortcuts: Run, palette, find, sidebar from the editor | | | | | |
| Tester, date | | | | | |
