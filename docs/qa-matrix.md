# Release QA matrix

What has to pass on each platform before a release is published, which part a
workflow checks and which part a person checks, and where the evidence goes.

- Automated runs: `.github/workflows/ci.yml` (Linux, every pull request) and
  `.github/workflows/qa-matrix.yml` (macOS and Windows, by hand under Actions >
  QA matrix > Run workflow). `release.yml` runs both on every `v*` tag, and makes
  no draft release unless both pass. After a runner or network failure, re-run
  the failed job; there is no switch to skip them.
- Manual runs: the steps below, on real hardware, with the installer built by
  `.github/workflows/release.yml` for the tag (not a `cargo run` build).

## Platforms

| Slug | Hardware / OS | Release asset | Automated by |
|---|---|---|---|
| `macos-arm64` | Apple silicon, macOS 14 or later | `nexql-desktop-macos-arm64.dmg`, `nexql-desktop-macos-arm64.tar.gz` | qa-matrix `qa (macos-15, macos-arm64)` |
| `macos-x86_64` | Intel Mac, macOS 13 or later | `nexql-desktop-macos-x86_64.dmg`, `nexql-desktop-macos-x86_64.tar.gz` | qa-matrix `qa (macos-15-intel, macos-x86_64)` |
| `windows-x64` | Windows 11 x64 | `nexql-desktop-windows-x86_64.msi`, `.zip` | qa-matrix `qa (windows-2025, windows-x64)` |
| `linux-x11` | X11 session, x86_64 | AppImage, `.deb` | ci `check`, ci `screenshots` |
| `linux-wayland` | Wayland session (GNOME or Hyprland), x86_64 | AppImage, `.deb` | ci `check`, ci `screenshots` |

## Legend

- **A** `job` - automated; the named job must be green for the tag.
- **A\*** `job` - automated but not gating (`continue-on-error`); read the log.
- **M** - manual, steps below.
- **A+M** - the logic is tested by `cargo test` on that platform, the real
  end-to-end path is manual.
- **n/a** - does not apply to that platform.

Job names: `check` = ci.yml `check` (unit, headless UI, live PostgreSQL, `Test
SSH tunnel`, `Test through PgBouncer`; PostgreSQL 15 and 19 on pull requests, 15 to 19 on main); `shots` = ci.yml `screenshots`; `qa` = qa-matrix.yml `qa` job for
that platform; `qa:ssh`, `qa:smoke`, `qa:shots` = its non-gating steps;
`installers` = installers.yml.

## Matrix

| ID | Scenario | macos-arm64 | macos-x86_64 | windows-x64 | linux-x11 / wayland |
|---|---|---|---|---|---|
| CONN-PW | Password connect, keyring storage | A+M `qa` | A+M `qa` | A+M `qa` | A+M `check` |
| CONN-SSL | `sslmode` verify-full with a CA | M | M | M | M |
| CONN-CERT | Client certificate and key | M | M | M | M |
| CONN-PGPASS | `.pgpass` password lookup and import | A+M `qa` | A+M `qa` | A+M `qa` | A+M `check` |
| CONN-SERVICE | `pg_service.conf` import | A+M `qa` | A+M `qa` | A+M `qa` | A+M `check` |
| CONN-SSH | SSH tunnel, host key check, ssh-agent | A `qa`, A\* `qa:ssh` | A `qa`, A\* `qa:ssh` | A `qa` + M (agent) | A `check` |
| CONN-JUMP | SSH through a jump host | A `qa` | A `qa` | A `qa` | A `check` |
| CONN-PROXY | SOCKS5 and HTTP CONNECT proxy | A+M `qa` | A+M `qa` | A+M `qa` | A+M `check` |
| CONN-CLOUD | AWS RDS IAM / Azure Entra / Google IAM sign-in | A+M `qa` | A+M `qa` | A+M `qa` | A+M `check` |
| BACKUP | Backup, restore, roles and tablespaces | A+M `qa` | A+M `qa` | A+M `qa` | A+M `check` |
| PSQL | Embedded psql terminal | M | M | M | A+M `check` |
| NOTEBOOK | Open, run, save, `.pgsql` round-trip, double-click open | A+M `qa`, A\* `qa:shots` | A+M `qa`, A\* `qa:shots` | A+M `qa` | A+M `check`, A\* `shots` |
| BOT | NexQL Bot chat, tool steps, approvals | A+M `qa`, A\* `qa:shots` | A+M `qa`, A\* `qa:shots` | A+M `qa` | A+M `check`, A\* `shots` |
| AGENT | Outside agent via `nexql-desktop attach`, Allow control | A+M `qa` | A+M `qa` | M (see gaps) | A `check` + M |
| INSTALL | Install, upgrade, uninstall, signature | M (+ `installers`) | M (+ `installers`) | M (+ `installers`) | M (+ `installers`) |
| FIRST-GPU | First run without a usable GPU / Vulkan | A\* `qa:smoke` + M | A\* `qa:smoke` + M | A\* `qa:smoke` + M | M |
| FIRST-TOOLS | First run with the PostgreSQL client tools missing | A `qa` (doctor) + M | A `qa` (doctor) + M | A `qa` (doctor) + M | M |
| ROLLBACK | A version that does not start gives way to the one before | A `qa` + M | A `qa` + M | A `qa` + M | A `rollback` + M |
| ACCESS | One task with a screen reader, without the mouse | M (VoiceOver) | M (VoiceOver) | M (NVDA) | M (Orca) |
| DIAG | `--doctor`, `--diagnostics-bundle` | A `qa` | A `qa` | A `qa` | M |

Every row with an **M** needs a screenshot per platform (see below), named
after the scenario ID in lower case.

## Screenshots

### Where they go

```
docs/qa/<version>/<platform>/<scenario>.png        manual, one per M cell
docs/qa/<version>/<platform>/<scenario>-<n>.png    several steps of one scenario
docs/qa/<version>/<platform>/auto/                  PNGs from the workflow artifact
```

For example `docs/qa/0.2.2/windows-x64/conn-ssh.png` and
`docs/qa/0.2.2/macos-arm64/auto/09-notebook.png`. Scenario IDs are lower-cased:
`conn-ssh`, `backup-2`, `first-tools`. Commit them with the release, or keep
them in the release's draft notes if the repository should stay small.

### Automated

- Linux: ci.yml `screenshots` uploads `desktop-screenshots` (lavapipe, so the
  colours are right but text antialiasing differs from a GPU).
- macOS: qa-matrix `qa:shots` uploads `qa-macos-*` with `screenshots/*.png`,
  rendered through Metal's headless renderer. The same test as Linux:
  `crates/nexql-desktop/src/app/screenshots.rs`, file names `01-editor.png` to
  `19-bot-steps.png`.
- Windows: none. GPUI has no headless renderer on Windows
  (`current_headless_renderer` returns `None` there), so the screenshot test
  cannot run. All Windows screenshots are manual.

Locally, on a Mac or Linux machine:

```bash
NEXQL_SCREENSHOT_DIR=/tmp/shots NEXQL_TEST_PG_URL=postgres://postgres@127.0.0.1:55439/postgres?sslmode=disable \
  cargo test -p nexql-desktop screenshots -- --ignored --nocapture
```

### Manual, per OS

Capture only the NexQL window, at 100% app zoom (`Ctrl+0`), default theme.
Use a throwaway database: no real host names, user names or data in a picture.

- **macOS**: `Cmd+Shift+4`, then `Space`, then click the window (hold `Option`
  while clicking to drop the shadow). Files land on the Desktop; rename and
  move them. From a terminal: `screencapture -o -W ~/Desktop/conn-ssh.png`.
- **Windows 11**: focus the window, `Alt+PrtScn` copies it; paste into Paint
  and save as PNG. Or `Win+Shift+S` > Window mode, then save from the Snipping
  Tool notification.
- **Linux X11**: `gnome-screenshot -w -f conn-ssh.png`, or
  `import -window "$(xdotool getactivewindow)" conn-ssh.png`.
- **Linux Wayland**: GNOME `Print` > Window; Hyprland
  `hyprshot -m window -o . -f conn-ssh.png` (or `grim -g "$(slurp)" conn-ssh.png`).

## Before starting the manual runs

1. Install the build under test from the tag's draft release (INSTALL first).
2. A disposable PostgreSQL 17 reachable from the machine, with the demo shop
   from ci.yml's `Seed the demo shop` step loaded (copy the SQL from there).
   With Docker: `make pg-up` on Linux/macOS, or
   `docker run -d -p 55439:5432 -e POSTGRES_HOST_AUTH_METHOD=trust postgres:17`.
3. PostgreSQL 17 client tools on `PATH` (macOS `brew install libpq` and add
   `$(brew --prefix libpq)/bin`; Windows: the EDB installer's "Command Line
   Tools" only; Linux: `postgresql-client-17`). FIRST-TOOLS removes them again.
4. Run `nexql-desktop --doctor` from a terminal and keep the output with the
   screenshots (on Windows, `"C:\Program Files\NexQL Desktop\nexql-desktop.exe" --doctor`
   from `cmd`; the release exe attaches to the calling console).

Shortcuts below are the defaults from `crates/nexql-desktop/src/commands.rs`
on Linux and Windows. macOS uses `Cmd` for most of them (`Cmd+K` for `Ctrl+K`;
the `Ctrl+G` and `Ctrl+L` chords stay on `Ctrl`) unless **Settings** >
**Editor & keys** > **Shortcut keys** is `Ctrl`. `Ctrl+K` opens the command
palette; every action below is also reachable by typing its name there.

## Scenarios

### CONN-PW: password connect

1. `Ctrl+G K` (**New connection**). Type: PostgreSQL. Fill Host, Port, Database,
   User, Password. **Test connection**, then **Save and connect**.
2. Quit the app and start it again; open the connection from the sidebar.

Expected: the test reports success; the explorer loads schemas; after the
restart it connects without asking for the password. The password is in the OS
keyring (macOS Keychain Access, Windows Credential Manager > Windows
Credentials, Linux Seahorse) and **not** in `config.toml` (path printed by
`--doctor`). `--doctor` reports no `migrated_plaintext_secrets`.

Automated part: `cargo test` live tests connect with `NEXQL_TEST_PG_URL`
(trust auth, no keyring).

### CONN-SSL: TLS with a CA

1. Server with `ssl = on` and a certificate signed by a private CA.
2. Edit the connection > **SSL / TLS**: mode `verify-full`, **CA certificate**
   pointing at the CA file. Test, then connect.
3. Change Host to the server's IP address instead of the name it was issued for.

Expected: step 2 connects; step 3 fails with a host name mismatch, not a silent
fallback to an unverified connection. Windows paths with spaces and
backslashes (`C:\Users\me\certs\root ca.crt`) work.

### CONN-CERT: client certificate

1. Server `pg_hba.conf` line with `hostssl ... cert`.
2. **SSL / TLS** > **Client certificate** and **Client key**. Connect.
3. Open **psql terminal** (`Ctrl+G P`) > **Start psql**, and **Backup**
   (`Ctrl+G B`) a small schema.

Expected: all three use the certificate (backup tools get the TLS settings,
see `backup_tools_get_tls_settings_and_never_the_password` in `dba.rs`). On
macOS/Linux a key file readable by others is refused by libpq for psql and
pg_dump; the message is shown, not swallowed.

### CONN-PGPASS: `.pgpass`

1. Create the file with `host:port:db:user:password` for the test server
   (`~/.pgpass`, mode 0600; on Windows also try
   `%APPDATA%\postgresql\pgpass.conf`, libpq's location there).
2. New connection with the password left blank. Connect.
3. **Settings** (`Ctrl+,`) > **Connections** > **Import** > `.pgpass`.

Expected: step 2 connects with the password from the file; step 3 lists the
entries without copying any password into `config.toml`
(`imports_pgpass_without_copying_passwords`). On Windows `%HOME%\.pgpass` is
used when it exists, otherwise `%APPDATA%\postgresql\pgpass.conf`
(`a_password_comes_from_the_windows_pgpass_file`).

### CONN-SERVICE: `pg_service.conf`

1. A `pg_service.conf` with one `[service]` section for the test server.
2. **Settings** > **Connections** > **Import** > `pg_service.conf`, pick the file.

Expected: one connection per section, with host, port, dbname and user filled.
Importing is the supported path; a `service=` key in a connection URL is not
resolved by the app.

### CONN-SSH: SSH tunnel

1. An SSH server that can reach the database, a key in the OS agent
   (macOS/Linux `ssh-add`; Windows: the **OpenSSH Authentication Agent**
   service running and `ssh-add` from `C:\Windows\System32\OpenSSH`).
2. Edit connection > **SSH tunnel** > **Connect through an SSH bastion**: SSH
   host, port, user; leave **Private key** blank to use the agent. Connect.
3. First connect: accept the host key. Then change the server's host key and
   connect again.
4. Repeat with **Private key** set to a passphrase-protected key file that is
   not in the agent.

Expected: unknown host key asks once and is written to `known_hosts`; a
changed key is refused with both fingerprints; the agent key works without a
prompt; the passphrase key asks for the passphrase. psql and backup go through
the same tunnel. Windows: the agent is reached over
`\\.\pipe\openssh-ssh-agent` (Pageant is not supported).

Automated part: `crates/nexql-desktop-engine/tests/ssh_server.rs` on every
platform (password, Ed25519, RSA and encrypted keys, jump host, unknown and
changed host keys, old servers), and `scripts/test-ssh.sh` on Linux and macOS (a
throwaway OpenSSH `sshd` and `ssh-agent`, a query through the tunnel). By hand
only the agent on Windows is left.

### CONN-JUMP: jump host

1. Bastion A reachable, B only reachable from A, database only reachable from B.
2. **SSH tunnel**: SSH host B, **Jump host (optional)** `user@A:22`. Connect.

Expected: connects; stopping A's sshd makes the next connect fail with "jump
host cannot reach ..." rather than hanging (20 s connect timeout).

### CONN-PROXY: SOCKS5 and HTTP proxy

1. A SOCKS5 proxy (`ssh -D 1080 host`, or `microsocks`) and an HTTP CONNECT
   proxy (e.g. `tinyproxy` with `ConnectPort 5432`).
2. Edit connection > **Proxy** > **Connect through a proxy**: Type SOCKS5,
   **Proxy host**, port blank (1080). Connect. Repeat with HTTP (port blank,
   8080) and with **Proxy user** / **Proxy password**.
3. Turn on both **SSH tunnel** and **Proxy**.
4. Point the proxy at a port with nothing listening.

Expected: 2 connects, with the real host name kept for TLS (verify-full still
passes through the proxy); 3 carries the SSH connection through the proxy;
4 fails before the session starts, never a direct connection. The proxy
password is in the keyring, not `config.toml`.

### CONN-CLOUD: cloud IAM sign-in

Per cloud, with that cloud's CLI installed and signed in (`aws sso login`,
`az login`, `gcloud auth login`):

1. New connection > Platform `AWS RDS` (or `Azure PG`, `Cloud SQL`) > **Sign-in**:
   AWS RDS IAM / Azure Entra ID / Google IAM. For AWS, region and profile.
2. SSL mode `require` or stricter. Connect. Disconnect, wait 16 minutes, connect.
3. Sign out of the CLI and connect.

Expected: connects with a fresh token every time; the token is never written to
`config.toml` or the logs; with the CLI signed out the error names the CLI and
the sign-in command. Windows runs the command through `cmd /C`: check a profile
or user name with a space or `&`. A cloud sign-in with `sslmode=disable` is
refused.

### BACKUP: backup and restore

1. `Ctrl+G B` (**Open backup and restore**) on the demo shop.
2. Backup: Custom format, **Schema and data**, Compression default,
   **Parallel jobs** 1, one table set to **Skip**. Save to a path with a space
   in it.
3. Backup again as Directory with **Parallel jobs** 4.
4. **Roles and tablespaces** > **Back up roles and tablespaces with pg_dumpall**,
   with **No role passwords** on.
5. Create an empty database; Restore the custom file into it with **Clean (if
   exists)** and **Single transaction**. Then restore a plain `.sql` file.
6. Put a client older than the server first on `PATH` (e.g. pg_dump 15 against
   server 17) and back up.

Expected: 2 and 3 write files `pg_restore --list` can read, without the skipped
table; 4 has roles without password hashes; 5 restores and the row counts
match; 6 is refused before running with a message that the tool is older than
the server (`check_tool_compatibility`). Progress and errors from the tools show
in the panel. No password appears in the process list (`ps`/Task Manager
command line): it travels in a 0600 temporary pgpass file.

Automated part: argument building and the version guard (`dba.rs`,
`pg_tools.rs` unit tests); qa `Doctor` step checks all four tools resolve.

### PSQL: psql terminal

1. Connect, `Ctrl+G P` (**Open psql terminal**), **Start psql**.
2. `\dt`, `\x`, `SELECT * FROM orders LIMIT 50;` (pager), arrow-up history,
   `Ctrl+C` on `SELECT pg_sleep(30);`.
3. Resize the window and the panel; then a READ-mode connection: `CREATE TABLE t();`.
4. **Stop psql**; start again; close the tab while psql runs.

Expected: line editing and history work; `Ctrl+C` cancels the query, not psql;
output reflows on resize; READ mode starts in read-only transactions so the
CREATE fails; closing asks before ending psql (`closing_asks_before_ending_psql`).
Windows: the terminal runs on ConPTY; check colours, `\x` output and that no
console window flashes up.

### NOTEBOOK: notebooks and `.pgsql`

1. `Ctrl+Shift+N` (**New notebook**). Add a SQL cell (`B`), a note (`M`),
   **Run all**. **Save** as `demo.pgsql`.
2. Open `demo.pgsql` in a text editor: cells and notes are there, results are
   **not** (ADR-006: outputs are never embedded).
3. Close, then `Ctrl+O` (**Open notebook file**) it again; run one cell.
4. Double-click `demo.pgsql` in Finder / Explorer / the file manager, with the
   app closed and with it running.
5. Open the same file in the VS Code extension, edit, save, reopen here.

Expected: identical cells after every round trip (lossless); double-click opens
it in the running window rather than a second app; the extension's unknown
fields survive (`notebooks_from_the_extension_keep_unknown_fields`).

### BOT: NexQL Bot

1. **Settings** > **AI**: add a key (or the hosted option), **Check key**.
2. `Ctrl+Shift+B` (**Toggle NexQL Bot**). Ask: "Which country has the most
   paid orders?"
3. Ask it to add an index on `orders(created_at)`.
4. Click a table chip in an answer.

Expected: streamed answer with folded tool steps; the change in 3 shows an
approval card and runs only after **Allow once**; a dialog the bot opens is
tagged "Opened by NexQL Bot" and leaves the chat usable; 4 reveals the table in
the explorer. Privacy: in HIPAA strict mode, no result rows are sent.

### AGENT: outside agent control

1. With the app running, configure an MCP client (Claude Code, VS Code) with
   command `nexql-desktop` and argument `attach` (README "Let your AI tools
   attach").
2. Start the client. **Settings** > **Integrations** > **AI clients (MCP hub)**:
   **Approve** it. Ask it to list tables.
3. **Allow control**, ask it to open a new SQL tab and run a `SELECT`; then ask
   it to delete a connection.
4. **Stop control**; ask again.

Expected: refused until approved; read-only queries after approval; with
control, harmless actions run, destructive ones show a card that waits for the
person; after **Stop control** the app tools are refused. **Windows: see gaps,
step 1 is expected to fail.**

### INSTALL: install, upgrade, uninstall

| OS | Install | Upgrade (previous release > this) | Uninstall |
|---|---|---|---|
| macOS | Open the `.dmg`, drag to Applications, open. No Gatekeeper warning on a signed build. | Replace the app in Applications. | Drag to Trash. |
| Windows | Run the `.msi`; Start menu and desktop shortcuts appear; `.pgsql` opens with NexQL. No SmartScreen warning on a signed build. | Run the new `.msi` over the old one: one entry in Apps, new version. Installing an older one is refused. | Settings > Apps > NexQL Desktop > Uninstall: shortcuts and the `.pgsql` association go. |
| Linux | `.deb`: `sudo apt install ./nexql-desktop_*.deb`; AppImage: `chmod +x` and run. | Install the newer `.deb`. | `sudo apt remove nexql-desktop`. |

Expected everywhere: connections, settings, keymap and saved queries survive
upgrade and uninstall (they live in the config and data directories printed by
`--doctor`, not in the install directory). Signature checks are in
`docs/code-signing.md` (Checking a signed build). In-app updates: **Settings** > **Check for updates** >
**Check now** reports the new version; installs from a package manager are left
to it (`package_manager_guard` in `--doctor`).

### ROLLBACK: back to the version before

`scripts/test-rollback.sh` does it with a build that crashes. By hand, with an
install that updates itself (.tar.gz, .zip, or the .dmg):

1. Update in the app from the last release to this one, and restart.
2. Within 30 seconds of the window opening, end the process hard (`kill -9`, or
   Task Manager > End task). Start it again and repeat, three times in all.
3. Start it once more. A dialog of the system asks whether to go back. Choose
   **Go back**.

Expected: the last release opens with the same tabs, connections and history.
From 1.0 on it also says which version did not start, and **Check now** in
Settings does not offer that version. **Not now** in step 3 opens the new
version, and the question comes back after three more failures.

### ACCESS: screen reader and keyboard

VoiceOver (macOS, `Cmd+F5`), NVDA (Windows) or Orca (Linux, `Super+Alt+S`).
Turn the reader on before NexQL starts, and put the mouse away. `F6` goes to
the next part of the window, `Tab` to the next control, `Shift+F10` opens the
menu of a row.

1. `F6` to the explorer, `Tab` to **Add connection**, `Enter`. Fill in the form
   for the demo shop and save. Every field says its name.
2. Open the connection: `Tab` to it, `Enter`. The new state is read out.
3. `F6` to the editor. Write `SELECT id, name, country FROM customers ORDER BY id LIMIT 5;`
   and run it (`Ctrl+Enter`). The number of rows is read out.
4. `F6` to the results. Arrow keys go from cell to cell, and each says its
   value and column.
5. Switch the connection to WRITE and turn on editing (command palette,
   `Ctrl+K`). Change one name and commit. The change is asked about and read out.
6. Open Settings, change one switch, and close it. Open the shortcuts (`F1`)
   and close them (`Escape`): the reader is back where it was.

Expected: the task can be done from start to end; nothing is only "button" or
silent; the focus is always visible; no dialog lets the focus out behind it.

### FIRST-GPU: no usable GPU

- Linux: in a VM without 3D acceleration, or `VK_ICD_FILENAMES=/nonexistent`,
  start the app. Then `nexql-desktop --gpu-info`.
- Windows: a VM without a GPU driver (Hyper-V default, basic display adapter).
- macOS: every supported Mac has Metal; only run the smoke step.

Expected: the app either renders on the software path (lavapipe / WARP) or
exits with a readable message, never a blank window or a silent crash;
`--gpu-info` lists ICD manifests and `vulkaninfo --summary`. Record which.

### FIRST-TOOLS: client tools missing

1. Remove the PostgreSQL client tools from `PATH` (new shell, or rename the
   folder). Start the app with a fresh config directory.
2. `nexql-desktop --doctor`: `tool_psql=not_found` and so on.
3. **Settings** > **Integrations** > **PostgreSQL client tools** > **Check tools**.
4. Open psql terminal and Backup.
5. Set **Folder holding psql, pg_dump and pg_restore** to a tools folder; check
   again, then retry psql and Backup.

Expected: 3 names each missing tool and how to get it; 4 shows that message
instead of failing silently; 5 finds the tools for **both** backup and psql.

### DIAG: diagnostics

`nexql-desktop --doctor` and `nexql-desktop --diagnostics-bundle out.json`.
Expected: the bundle is mode 0600 (Unix) and has no host names, passwords or
SQL. Automated on macOS and Windows by qa `Doctor and diagnostics bundle`
(artifact `qa-<platform>/diagnostics.json`).

## Known gaps found while writing this matrix

Check these first on the platforms named; each is a likely failure, not a
confirmed one.

- **Windows, AGENT**: the MCP hub does not listen on Windows
  (`crates/nexql-hub/src/ipc.rs`; Settings › Integrations says so), so `nexql-desktop attach` from an outside client cannot work. Agents
  the app starts itself use a named pipe (`pipe.rs`) and do work.
  `crates/nexql-desktop/tests/attach.rs` only runs on Linux.
- **Windows, PSQL**: the pseudo-terminal tests are `#[cfg(unix)]`; ConPTY is
  never exercised by a test.
- **Windows, screenshots**: no headless renderer, so no automated screenshots.
- **macOS, shortcuts**: defaults are `Cmd+...`, derived from the `Ctrl` table in
  `commands.rs`. Tested on Linux by simulation only; check them on a Mac, with
  both choices of **Shortcut keys**.
- **macOS/Windows, tests**: before qa-matrix.yml, `cargo test` ran on Linux
  only (ci.yml `portability` is `cargo check`). Expect the first run to surface
  platform-specific test failures.
- **All, CONN-SERVICE**: `pg_service.conf` is import-only; a `service=`
  connection parameter is not resolved.

## Sign-off

`release.yml` puts the table from [`qa-signoff.md`](qa-signoff.md) at the end of
the draft release notes. It has only the rows that no test covers. Fill it in
from the installers of that draft, with a screenshot per cell under
`docs/qa/<version>/<platform>/`, and **publish the release only when no cell is
empty**. Then remove the table from the notes or leave it, as you like.

Cell values: `pass`, `fail #<issue>`, `skip (<reason>)`, `known gap`. A `fail` on
a scenario the release notes advertise blocks the release; a known gap listed
above needs either a fix or a line in the release notes.
