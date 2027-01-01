# Changelog

## [Unreleased]

## [0.4.0] - 2027-01-01

Every tab now keeps its own results: pin them, select blocks of cells, search them and load more rows. The editor suggests joins and explains tables on hover, and saved queries and settings can be exported and backed up.

### New
- **Links to a table.** `nexql://connection/database/object/schema/name` shows a table, view or function in the explorer. It is the address NexQL MCP uses. A link works only for a connection you have saved, asks before it connects, and never runs SQL.
- **Export and import saved queries** in Settings › General, as one JSON file that the VS Code extension reads and writes too. Importing the same file again updates its queries. A query that only shares its name with one of yours is added next to it.
- **Back up and restore settings** in Settings › General: settings, shortcuts, snippets and custom themes in one file. Connections and passwords are left out, a restore never changes your privacy choices, and a copy of your current settings is saved first.
- **Every tab has its own results.** Rows, sort, filters, selection and staged edits stay with their tab, and a query keeps running while you work in another one; the tab shows when it is done. A tab with staged edits does not close until you commit or discard them. Results you are not looking at move to disk, encrypted, when they need too much memory, and those of the tabs you used longest ago are let go when more than 20 are open.
- **Pin a result** to keep it when you run something else in the tab, up to 5 per tab. Use the pin above the results or the cell menu. Pins go when you close the connection or quit.
- **Select a block of cells** in the results: drag, `Shift`+click or `Shift`+arrows, and `Ctrl+A` for all. `Ctrl+C` copies it as a table that pastes into a spreadsheet, the cell menu also copies it with column names, and the status bar shows its count, sum and average. Dragging the selected cell still drops its value into the editor.
- **Find in results.** `Ctrl+F` in the grid searches every row that was read, with the same options as in the editor; `F3` goes to the next match.
- **Run again every N seconds.** The **Every…** menu next to Run repeats a read-only query every 2 to 60 seconds, always in READ mode. Sort, filters, selection and scroll position stay. It stops when you edit the query, switch tab or connection, or when a run fails.
- **Search all of your query history**, by words in any order, by connection and by failed queries. Press `/` in the History list.
- **Join suggestions.** After `JOIN orders o ON` the editor suggests the condition from the foreign keys.
- **Hover and `Ctrl`+click in the editor.** Hover a table or column to see its columns, type and keys; `Ctrl`+click a table, view or function to open its page.
- **A running query shows how long it has taken** and how many rows have arrived.
- **Load more rows.** A result that was cut says "First 10,000 rows" and, in READ mode, offers **Load 10× more** and **Load all**. Exports, copies and charts say it too.
- **`nexql-desktop --help`** lists the command-line options.

### Changed
- **Results stop at 10,000 rows by default**, in the editor and in notebooks. Change it, or set 0 for no limit, in Settings › Editor & keys; a connection's own Max rows still wins. A statement that can change data always runs to its end: only the rows shown are limited.
- The GitHub sign-in code for NexQL AI is copied for you and shown in a clearer panel.

### Fixed
- On macOS, `.sql` files and notebooks opened from Finder now reach the app.
- NexQL Bot is more careful with a tool call that a DeepSeek model wrote as text: a call that was cut off does not run, and an example inside a code block stays text.
- NexQL AI sends the gateway a tool list that fits its limits.
- **Cancel** right after a query starts now stops it. It could be missed before, and the query ran on.

## [0.3.6] - 2027-01-01

0.3.5 was tagged on Dec 31 but never published, so its changes ship here. NexQL AI brings zero-setup assistant access with GitHub and license sign-in, alongside a redesigned model picker, clipboard image pasting, and a more autonomous Agent mode.

### New
- **NexQL AI.** The assistant can use NexQL's own gateway, the same one as the VS Code extension: no API key, free models first, and a low-cost model (DeepSeek V4.1 Flash) when the free ones are busy. Free users sign in with GitHub in Settings › AI assistant; Sponsor and Singularity users paste their license key. The session lives in your OS keyring, renews itself, and Settings shows how much of the month's allowance is left. A first run starts on NexQL AI; nothing leaves your machine until you sign in, and existing installs keep the provider they chose.
- **Redesigned model picker & AI settings.** Replaced text-based model selection with a compact, searchable floating dropdown combobox with a visible scrollbar and isolated scroll wheel in both the chat composer and Settings › AI assistant.
- **Clipboard image pasting in NexQL Bot.** Paste screenshots and images directly into the chat composer with attachment preview chips, supported across all AI provider wires.
- **Autonomous Agent mode & `hypopg` workflow.** Agent mode can now connect offline databases mid-turn and attach live database tools immediately, test proposed indexes with `test_index_hypopg`, and offer an **Install hypopg with Agent** action when `hypopg` is missing.
- **Automatic cleanup of temporary agent tabs.** NexQL Bot now closes scratch SQL tabs and clears temporary results it opened automatically to check or verify, while keeping tabs you asked it to open.

### Changed
- **Higher default Agent step limit.** Raised the default tool-call step limit from `20` to `100` (configurable up to `500` in Settings › AI assistant).
- **Clearer access-mode guidance.** When a command such as `CREATE EXTENSION` needs `ADMIN` access on a `WRITE` or `READ` connection, NexQL Bot now tells you which mode to switch to in the title bar and provides the exact SQL command to run.

### Fixed
- **Security updates.** Updated `zbus` and `zgvariant` for RUSTSEC-2026-0751 and RUSTSEC-2026-0752 (Linux).
- **Leaked DeepSeek DSML tool calls.** Suppressed raw DSML tool-call markup from streaming replies and recovered tool calls cleanly.
- **Stalled streams & truncation reporting.** Improved empty-response `finish_reason: "length"` error reporting, eliminated duplicate assistant replies when hitting the step limit, and paired with backend 2× tier token caps and automatic free-model stall failover.

## [0.3.2] - 2026-12-28

### New
- **Explorer & grid drag-and-drop.** Drag tables, views, columns, schemas, saved queries, query errors, and result cells into the SQL/Notebook editors or NexQL Bot to insert SQL or attach context. Hold `Shift` while dropping a table to insert a foreign-key-aware `JOIN ... ON ...` (when linked to a table in the query) or an explicit-column `SELECT ... LIMIT 100;` snippet.
- **VS Code editor shortcuts & Tab autocomplete.** Press `Tab` to accept open SQL completion suggestions. Added surround selection (`'`, `"`, `` ` ``, `(`, `[`, `{`), first/last-line `Up`/`Down` edge jumps, `Ctrl+D`/`Cmd+D` next occurrence, `Ctrl+Shift+L` all occurrences, `Alt+Up`/`Down` move lines, `Shift+Alt+Up`/`Down` duplicate lines, `Shift+Alt+A` block comment, `Shift+Alt+U`/`L` case transform, `Shift+Alt+S`/`D` sort/deduplicate lines, `Shift+Alt+V` paste clipboard as SQL `IN (...)`, `Shift+Alt+Right`/`Left` AST expand/shrink selection, `Ctrl+Shift+\` matching bracket, Smart Home, and `Ctrl+Shift+Z` redo. All built-in shortcuts are searchable in `F1`.
- **Auto theme switcher & live preview.** Added explicit Light and Dark mode theme dropdown pickers in Settings › Appearance, `Light`/`Dark` swatch badges, **Toggle auto theme (follow system)** (`Ctrl+G Shift+T`), a status bar quick mode cycle (`Auto`/`Light`/`Dark`), and live hover preview in Settings and the Command Palette (`:`).
- **Tabs, grid & explorer quality of life.** Added a statement-level Run/Explain CodeLens strip for multi-statement tabs, double-click tab rename, drag-to-reorder tabs, reopen closed tab stack, dirty indicator (`•`) on modified file tabs, `Ctrl+1..9` tab quick-jump, column quick stats (`Count`/`Sum`/`Avg`/`Min`/`Max`/`Nulls`) in the status bar, JSON/timestamp/UUID hover preview tooltips, **Copy column as `IN (...)`**, **Ask NexQL Bot about this row**, **Auto-fit column width** / **Auto-fit all columns**, a per-connection color stripe on the editor toolbar, and persisted per-connection Favorites plus Recent Objects MRU boost in `Ctrl+P`.
- **What's New (Changelog) page.** Opens automatically after upgrading to a new version (like VS Code) and is always available from `Ctrl+K` (`Ctrl+G Shift+C`). Features a searchable two-pane layout across all releases including `Unreleased`, category filter chips, inline code/bold formatting, and clickable links to features and settings.

## [0.3.1] - 2026-12-28

### New
- **Multi-database chat.** Attach multiple open or saved connections and databases to one conversation using the `+ DB` picker and composer chips. Disconnected saved profiles connect in the background with a loader spinner on the chip. `@` mentions span all attached databases, tool steps and approval cards badge the target database (highlighting production targets), and writes are gated and audited per target connection and access mode.
- **Pinned chat scope with switch suggestion.** Conversations stay pinned to their attached database(s) when you switch connections in the workbench. A small, dismissible suggestion pill above the composer offers to switch or add the active connection.
- **Follow-up suggestions.** Completed assistant replies include clickable model-generated follow-up question pills grounded in the conversation's tables, columns, and databases.

### Changed
- Uses NexQL MCP `0.8.1` with per-call `connection_id` / `database` scoping across read, DBA, and write tools and cross-connection `schema_diff`.

## [0.3.0] - 2026-12-24

NexQL checks a write before it runs, works with PostgreSQL 15 to 19 and with a screen reader, follows macOS shortcuts, and can go back to the version before an update. Updating is recommended for everyone: READ mode and the AI tools get the security fixes of NexQL MCP 0.8.

### Security

- **READ mode uses the stricter SQL check of NexQL MCP 0.8.** It covers the editor, NexQL Bot and AI tools that attach to the app. Outside agents that start the MCP server through `npx` get 0.8.0 too. HIPAA strict mode uses the same check to tell catalog look-ups from queries that read your data.
- An update has to run on your computer before it replaces the old version.
- An approval for an AI tool does not count when the connection changed while the question was open.

### New

- **PostgreSQL 18 and 19.** PostgreSQL 18 syntax is understood in the editor and in READ mode. NexQL is tested on 15 to 19. Syntax that is new in 19 is not marked as an error when you are connected to a 19 server, but READ mode cannot check it: run it in WRITE.
- **A question before a whole table changes.** `UPDATE` or `DELETE` without `WHERE`, and `TRUNCATE`, name the table and about how many rows it has before they run. You can turn it off per connection, but not on a production one.
- **Dry run** (`Ctrl+E D`) runs a change, shows the rows it touched and rolls it back. Sequences still advance and triggers still run; the dialog says so first.
- **Lock forecast** before a schema change: which lock it takes, whether the table is rewritten and who would wait. Measured on PostgreSQL 15 to 19; a statement without a measured answer says "not known".
- **Health page** (`Ctrl+G I`): bloat, unused and duplicate indexes, vacuum age, replication lag and cache hit rate, each with a statement to review. It works without superuser rights and names what it could not read.
- **Notifications** (`Ctrl+G Shift+N`): subscribe to channels, filter what arrives, and send. Does not work through a transaction pooler.
- **Screen reader and keyboard support** for connecting, the explorer, the editor, results, dialogs and settings. `F6` goes to the next part of the window, the arrow keys go through the explorer and the results, and `F2` edits a cell. New results, errors and changes are read out. Diagrams and charts can be read as lists.
- **Cmd shortcuts on macOS.** Cmd+Enter runs, Cmd+K opens the command palette, and Cmd+G finds the next match. Prefer the old keys? Choose Ctrl in Settings › Editor & keys. Your own entries in `keymap.json` still win.
- **Hide, pin and reorder columns** in results: right-click a cell, or drag a header. The choice stays with the tab. Copy and export write the columns you see, or all of them if you ask.
- **Snippets.** Give a saved query a short word and complete it in the editor. `$1` and `${1:text}` are places `Tab` stops at. `*.code-snippets` files from VS Code work in `~/.config/nexql/snippets`.
- **Back to the previous version.** If NexQL fails to start three times in a row after an update, it offers the version you had, and does not offer the failed one again. `nexql-desktop --rollback` does it by hand.
- **Follow the system theme:** Settings › Appearance takes one theme for light and one for dark. Two colorblind-friendly themes are new.
- **Connect at startup** is a setting (Settings › Connections), off by default. NexQL opens with your last connection selected and waits for you.
- On Windows, passwords are also read from `%APPDATA%\postgresql\pgpass.conf`, where PostgreSQL keeps them.
- **Homebrew, winget and Flatpak** packages are ready to publish. An app that a package manager installed is updated by it.

### Changed

- **Large results use less memory.**
- **14 built-in themes are gone.** If you used one, the closest theme that stays is used. The least readable colors of the others have more contrast.
- **What stays the same from here on** is in [docs/stable.md](docs/stable.md): command ids, settings, profiles, notebooks and local data.
- **Settings are read key by key.** One bad value no longer resets the rest, and it stays in the file for you to fix.
- Some functions that run SQL given to them as text, such as `crosstab` and `ts_stat`, are refused in READ mode. The message names WRITE as the way on, and the notice offers to run the statement there. `SHOW` works in READ mode.
- In tools that only read, AI agents can call only functions known to change nothing. SQL you type yourself is not affected.
- The local database is copied (encrypted) before an update changes it, and a database from a much newer version is left alone instead of being changed.
- SSH tunnels use a current SSH library. RSA keys always sign with SHA-2. Very old servers may need newer algorithms turned on; the error names what is missing.
- `Tab` now reaches every button. A click on a button leaves the cursor in the editor.
- On macOS, updating from inside the app replaces the whole app, not only the program in it. If you came from 0.2 that way, NexQL asks you once to install the .dmg over it. An installation from the .msi is updated by its installer or winget, also when NexQL runs as an administrator.
- PostgreSQL 14 and older still connect, but are no longer tested. NexQL says so once per connection.
- NexQL runs on version 1 of its UI toolkit. The spreadsheet import and the encrypted local database use current libraries.
- The Account page is gone. It never did anything. New app icon.

### Fixed

- With two windows open, closing one could leave the other without results, connections or messages until a restart.
- Reading a foreign table whose server cannot be reached no longer closes your connection, and an open transaction with it.
- An AI program that cancels a request through the app also stops its query in PostgreSQL.
- A connection with NexQL MCP's own SSH settings (`ssh_host`) goes through that SSH server. Settings made in this app come first, and turning SSH off for the connection removes both.
- Settings, Integrations: a waiting AI program with a long path pushed **Approve** and **Dismiss** out of reach. Most paths on macOS were long enough.
- Windows: the psql terminal showed nothing, and did not notice when psql had ended.
- A very long expression in a query no longer closes the app.
- macOS: Run, the command palette, Find and the sidebar shortcut work from the editor.
- An open database no longer disappears from the explorer while the server's list of databases is older than it.
- A local database that is only locked by another program is no longer treated as one with a wrong key and moved aside.
- The table menu no longer lists "Export data…" twice, and opening the Dashboard from the explorer's menu switches the sidebar to it.
- Closing the command palette goes back to where you were, not always to the editor.
- Checking for an agent CLI no longer waits for a program that reads input.

## [0.2.3] - 2026-12-21

### Changed

- **OpenAI uses the Responses API.** `gpt-4o` and `gpt-4.1` leave the Chat Completions API on 2027-01-14, and the GPT-6 models only call tools through Responses. Streaming, tool calls and reasoning items carry across turns. A provider whose base URL ends in `/chat/completions` keeps the old wire.
- **Default models are refreshed:** OpenAI `gpt-6.1-sol`, Anthropic `claude-sonnet-5-5`, Gemini `gemini-3.8-flash`, DeepSeek `deepseek-flash`, OpenRouter `anthropic/claude-sonnet-5.5`. Moonshot and Mistral keep their defaults.

### Fixed

- A flaky live-server test no longer fails when the refreshed list arrives late.

## [0.2.2] - 2026-12-18

0.2.1 was never released on its own; everything in it ships here, listed under "From 0.2.1" below.

### New since 0.2.1

- **Find and replace** in the SQL editor and in notebooks: `Ctrl+F` finds, `Ctrl+H` replaces, `F3` and `Shift+F3` move between matches. Match case, whole word and regular expressions are options, the count reads "3 of 12", and Replace all is one undo step. Vim mode keeps its own `/` search.
- **Result grid filter and sort.** A filter bar above the grid filters rows by a value per column and shows "N of M rows" with a chip for each filtered column. Column headers sort the rows. A WHERE box runs the query again on the server with your condition; only a single condition is accepted, and READ mode still applies.
- **Cell value panel** (`Ctrl+E V`, or right-click a cell): JSON and JSONB are indented and can be edited and saved, XML is indented, bytea shows as a hex dump, and PNG, JPEG, GIF and WebP are recognised with their size. Values over 1 MiB are cut for display; Copy value always copies all of it.
- **Export and copy results** as SQL INSERT, Markdown and HTML, besides CSV, JSON and Excel. INSERT can be one statement per row or batched, and the same formats are in the table export dialog.
- **Connection folders and tags.** The connection dialog has a Folder field (`prod/eu`, with the folders already in use offered as you type) and a Tags field. The explorer lists connections in nested folders that fold, shows each connection's tags, and `tag:prod` in the explorer filter shows only connections with that tag (`tag:bill*` matches a prefix; the rest of the filter still filters objects). Both are saved as shared `folder` and `tags` keys in `config.toml`; a group set in an earlier version shows as a folder. Older nexql-mcp versions keep reading the file, but drop the two keys if they save it.
- **Object dependencies.** The object page lists what an object depends on and what uses it, with column-level links, and a Transitive switch that follows the chain up to five steps. A breadcrumb shows the path you took (`orders › v_orders › v_report`; click a crumb to go back), and in Transitive mode each row shows its full chain with the columns it goes through. A breadcrumb above the lists shows the path you took (`orders › v_orders › v_report`); click a crumb to go back to it. In Transitive mode each row shows its full chain, with the columns each step goes through (`top › big (id) › orders (id, total)`), and opening a row adds that whole chain to the breadcrumb. Also under **Show object dependencies** (`Ctrl+G Shift+D`) and the right-click menu of triggers, constraints, types and extensions.
- **First run.** The welcome page lists PostgreSQL servers found on this machine (local ports, sockets, Docker and Podman containers, `pg_service.conf`); Connect opens the connection form filled in and saves nothing. With your confirmation, **Create demo database** loads a small shop into `nexql_demo` and opens it in READ mode. A tip explains READ mode on your first connection. A profile marked "development" starts in WRITE.
- The psql pane uses the tools folder from Settings, like backup does.

### From 0.2.1

- **Data compare** of two tables or queries by key, with a reviewable sync script (deletes are commented out), and **Table transfer** between connections with progress, cancel and one transaction on the target.
- **Search data** looks for a text in the rows of many tables, one read-only statement per table.
- Results: export to Excel (`.xlsx`); import `.xlsx` and JSON into a table; add, duplicate and remove rows in the grid; follow a foreign key from a cell, in either direction.
- SQL tabs ask for `:name` and `$1` parameters. Values stay in memory, and each becomes one quoted literal. An error position leads back to the text you wrote.
- Manual commit mode with Commit and Rollback for the open transaction.
- Server log viewer, and a scheduled jobs page for pg_cron and pgAgent.
- Connect through a SOCKS5 or HTTP proxy, or with a cloud login (AWS, Azure, GCP) instead of a stored password.
- Guided dialogs for domains, rules, event triggers, extensions and foreign data; ERD export to SVG; backup and restore moved to its own page.
- Explorer: connections and databases stay open side by side. Opening one no longer folds or hides another, and the "Collapse other databases" setting is gone.
- Explorer: connecting only lists the databases. A database, the default one included, is read when you open it or when something needs its schema, such as typing SQL.
- Explorer: a click on a table or view only unfolds it. A double-click still shows the first 100 rows, and **Properties** in the right-click menu shows its details.
- Update checks run every hour instead of every six, also after the computer has slept, and a check that fails is tried again after five minutes. A newer release replaces the one already on the update card.
- **New SQL file** in a database's right-click menu opens an empty file on that database.
- SQL files and notebooks show the database they run on, also for a connection's own database: `Falcon DB/postgres` instead of `Falcon DB`. Editing a connection's database no longer moves files written for the old one.
- Windows: NexQL Bot can drive the app when it runs on an agent CLI (Claude Code, Codex and others), as it already could on Linux. Before, it only had database tools and said it could not open anything.
- NexQL Bot changes nothing in Ask and Plan mode, also when it runs on an agent CLI: it gets only read tools, on a read-only database session. Leaving Agent mode takes effect at once, also for an answer still running. Switching the theme now asks first.
- NexQL Bot can open one database of a connection, start an empty notebook, and find and open your saved notebooks by name.
- Windows: indexing the schema no longer fails with "Access is denied". The index was written to the folder the app was started in; it now goes under your user folder.
- Windows installer: choose the folder, a desktop shortcut and which files NexQL opens (`.sql` files, notebooks), and start the app from the last page.
- Windows: the program, its window and the taskbar show the NexQL logo. The top bar shows it on every system.
- `.sql` files and notebooks open in NexQL from the file manager, in the window that is already open. Saving a `.sql` tab opened this way writes back to the file.

## [0.2.0] - 2026-12-17

### Connections, databases and windows

- Keep several connections and databases open at once. Each keeps its own access mode, results, running query, explorer state and psql session.
- Each SQL tab and notebook belongs to a connection, shown by its colour. Choosing a tab switches to that connection, so a query does not run against another server by mistake.
- Connections left in the background close after being idle (30 minutes by default).
- **New window** (`Ctrl+Shift+W`) opens another window with its own tabs and connections. Text left in a window you close is kept under Saved queries.
- NexQL asks before closing a window or quitting would lose staged edits, a commit or an open transaction, a running backup or restore, or a psql session.

### Explorer

- The explorer filter also searches the other connections read so far.
- The rows you are inside stay pinned at the top while you scroll, and a click folds them.
- Long names end in an ellipsis and show in full on hover.

### NexQL Bot

- The assistant is now called NexQL Bot, with a new chat: grouped tool steps, folding reasoning, result, plan and approval cards, highlighted SQL and "Jump to latest".
- Tables, columns and other objects named in an answer are links. A link reveals the object in the explorer, on the connection the answer came from.
- Use an agent CLI you have installed as the model: Claude Code, Codex, OpenCode, Copilot, Cursor or Gemini CLI.
- Dialogs, pages and tabs the bot opens are marked, and the chat stays usable beside them.

### Agents outside the app

- You can let an approved MCP program drive the window: open pages and objects, read and write the editor, run SQL. It is off until you press `Allow control` in Settings > Integrations, and ends when the app closes.
- Every change an agent asks for shows the full SQL and waits for `Allow once`.
- Not available in HIPAA strict mode.
- On Linux and macOS, an agent CLI used as NexQL Bot's model has the same window commands. macOS is untested; on Windows the CLI keeps using `nexql-mcp`.
- The MCP server now works on macOS, where it turned every program away (untested on a Mac).
- MCP programs can no longer save, import or export connection profiles through NexQL, and revoking a program also cuts its open connections.

### Editor and shortcuts

- **Run** and **Explain** work on the selection, or on the statement at the cursor, instead of the whole tab. Right-click the tab and choose **Run all** for everything in it.
- The Results tab says what a statement without rows did, such as "3 rows updated".
- **Format SQL** (`Ctrl+Shift+F`) for the selection or the whole tab, with an optional format on save.
- **Toggle comment** (`Ctrl+/`).
- Press `F1` to search, record and reset shortcuts. Every command can have one, and changes apply without a restart.

### Appearance and layout

- Choose the interface and editor fonts and sizes, indentation and word wrap.
- Zoom the app with `Ctrl+=`, `Ctrl+-` and `Ctrl+0`.
- Lay out the bottom panel Center, Left, Right, Justify or Full.

### Running queries

- When READ mode blocks a statement, run it once in WRITE mode or switch and run, from the notification or the Messages tab.
- A system notification tells you when a long query, notebook run, backup or restore ends while NexQL is not focused (over 10 seconds by default; it can be turned off). It never contains SQL or data.
