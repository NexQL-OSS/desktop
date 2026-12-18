# Changelog

## [Unreleased]

- **Connection folders and tags.** The connection dialog has a Folder field (`prod/eu`, with the folders already in use offered as you type) and a Tags field. The explorer lists connections in nested folders that fold, shows each connection's tags, and `tag:prod` in the explorer filter shows only connections with that tag (`tag:bill*` matches a prefix; the rest of the filter still filters objects). Both are saved as shared `folder` and `tags` keys in `config.toml`; a group set in an earlier version shows as a folder. Older nexql-mcp versions keep reading the file, but drop the two keys if they save it.

## [0.2.1] - 2026-12-17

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
