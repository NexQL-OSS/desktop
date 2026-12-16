# Roadmap: NexQL Desktop 0.2

Started 2026-12-16, from 0.1.3. Numbers in brackets are the items of the
original request.

| # | Milestone | Items | Size | Needs | Status |
|---|---|---|---|---|---|
| M1 | Read-mode recovery, toasts, panel layouts | 6, 7 | S | - | Built, in review |
| M2 | One command registry, every action bindable | 5 | M | - | Built, in review |
| M3 | Several connections open at once | 1 | L | - | Next |
| M4 | Bot stays usable over the dialogs it opens | 2 | M | - | Built, in review |
| M5 | NexQL Bot: new name, new chat UI | 3, 4 | L | M4 | Built, in review |

Each milestone ships on its own. The gates are `cargo fmt`, `clippy -D warnings`,
`cargo test --workspace`, the live tests, and screenshots of what changed.

## M1 - Read-mode recovery and panel layouts

- Toasts sit bottom-right above every dialog. Their buttons also have keys
  (`Alt+1`, `Alt+2`), which can be changed like any other shortcut.
- A statement blocked by READ mode offers **Run once in WRITE** (the mode stays
  READ) and **Switch to WRITE and run**. The Messages panel has the same buttons
  and keeps them after the toast closes.
- A connection whose profile is capped at read-only offers **Edit connection**,
  because switching mode cannot help there.
- Panel layouts: Center (under the editor), Left (explorer and editor), Right
  (editor and bot), Justify (all three), Full (the whole window, under the
  activity rail too).

## M2 - Shortcuts for every action

In 0.1.3, 9 commands could be bound, the palette listed about 40 actions from a
separate list, and a changed shortcut needed a restart.

- One table per command: id, label, group, default keys, action. The palette,
  `keymap.json` and tooltips all read from it. 59 commands, all with a default.
- Two-key shortcuts start with `Ctrl+G` (go to), `Ctrl+L` (layout) or `Ctrl+E`
  (edit and export).
- Shortcuts page (`Ctrl+/`): search by name or by pressing the keys, record a
  shortcut, see conflicts, reset one or all.
- Bindings apply at once, without a restart. An empty value in `keymap.json`
  means no shortcut, and a chosen key wins over a default that clashes with it.
- A test fails when an action has no entry in the table.

## M3 - Several connections open at once

Today the window holds one connection. Switching calls `drop_connection`, which
also clears results, the plan, the schema index and psql.

- A `Workspace` holds what belongs to one connection and database: session,
  access mode, schema index, explorer state, running query, results and psql.
  The window keeps a map of them and one active key.
- Each SQL tab and notebook belongs to a workspace. Choosing a tab activates its
  connection, so a query cannot run against the wrong server.
- `UiEvent.generation` becomes a workspace key, so results that finish in the
  background reach their own tab instead of being dropped.
- The title bar shows the open connections with status and mode. Each tab shows
  its connection colour.
- Limits: two server connections per workspace (as now), idle ones close after
  a setting, and quitting cancels what is running.

Main risk: about 30 UI files read connection state from the app struct. Move
the state first with no visible change, then allow more than one.

## M4 - What the bot opens

- A dialog opened by the bot covers the area left of the bot panel only, so the
  chat stays visible and usable. Dialogs opened by hand keep the full backdrop.
- Every dialog, tab and page records who opened it. Bot-opened ones get an
  animated accent ring and an "Opened by NexQL Bot" tag until first used. A
  dialog keeps a still ring and its tag until it closes. The ring rests after 12
  seconds, and does not move with Reduce motion on.
- Settings opened by the bot keeps the chat beside it.

## M5 - NexQL Bot

- Rename "Assistant" to "NexQL Bot" everywhere a person reads it. Config keys,
  audit actions and tool ids keep their names.
- Thread: streamed text with a cursor, grouped tool steps that fold with live
  status and time, reasoning that folds (from
  providers that stream it; none is asked for), smooth scrolling with "jump to latest".
- Annotations: chips for tables, columns, queries and files that open what they
  name, and cards for results, plans and approvals.
- Composer: one rounded box with mode, model and context chips inside it, and
  send turning into stop.

## Later
- Add ability to customize the app (font family from OS, Font size, App zoom, Indentation, Word wrap, Auto format, etc)
- Add SQL syntax highlighting to agent response
- When referring to a db object from db conncetions, provide a link to the same so user can click on it from chat and open it on the explorer exactly where it is in the connection
- The same connection open in two windows.
- Operating-system notifications for long queries.
