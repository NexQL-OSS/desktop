//! Lets the assistant drive the window.
//!
//! [`app_command_tools`] is the one list of what the assistant can do. A call
//! arrives as an [`AppRequest`] on the window's own thread, is performed with
//! the same functions the buttons and the command palette use, written to the
//! audit log and answered with a short text.
//!
//! What the assistant is never given:
//! - passwords, API keys, tokens, SSH keys and passphrases, certificate and
//!   key files, license keys and the keyring: no tool takes or returns them
//!   (and `nexql_ai::agent::AppControlBackend` refuses them again on the way
//!   in), so a connection is filled in by the person in the dialog;
//! - query results: `result_summary` has column names and counts, never rows
//!   or cell values;
//! - settings that widen what it can reach: the AI provider and keys, privacy
//!   mode, telemetry, tool paths, MCP approvals, and raising the access mode.

use crate::kit::zpx;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::{Context, IntoElement, ParentElement as _, Styled as _, Window, div};
use nexql_ai::agent::{APP_SERVER, AppRequest, ToolDef, ToolResult};
use nexql_desktop_engine::ensure_read_only;
use nexql_policy::AccessMode;
use nexql_state::PrivacyMode;
use serde_json::{Value, json};
use uuid::Uuid;

use super::conn_workspace::WorkspaceKey;
use super::connect::ConnState;
use super::control::ControlClient;
use super::ddl_dialog::DialogKind;
use super::query::{Origin, audit};
use super::settings_view::SettingsPage;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, ResultTab};
use crate::palette::PaletteAction;
use crate::profiles::mode_label;

/// How long the "the assistant did this" note stays up.
const NOTE_FOR: Duration = Duration::from_millis(3500);
const MAX_SQL_CHARS: usize = 20_000;

/// What a command hands back.
enum Reply {
    Text(String),
    /// A query was started; the answer is sent when it finishes.
    Wait(Uuid),
    /// An async operation runs in the background and replies when finished.
    Async(std::pin::Pin<Box<dyn std::future::Future<Output = ToolResult> + Send>>),
}

struct ActionSpec {
    id: &'static str,
    action: PaletteAction,
    about: &'static str,
    /// Runs without asking: it only moves around or reads.
    safe: bool,
}

fn action_specs() -> Vec<ActionSpec> {
    let a = |id, action, about, safe| ActionSpec {
        id,
        action,
        about,
        safe,
    };
    vec![
        a(
            "new_tab",
            PaletteAction::NewTab,
            "Open a new empty SQL tab",
            true,
        ),
        a(
            "toggle_sidebar",
            PaletteAction::ToggleSidebar,
            "Show or hide the schema explorer",
            true,
        ),
        a(
            "toggle_results_panel",
            PaletteAction::TogglePanel,
            "Show or hide the results panel",
            true,
        ),
        a(
            "maximize_results_panel",
            PaletteAction::MaximizePanel,
            "Let the results panel fill the editor area",
            true,
        ),
        a(
            "toggle_assistant",
            PaletteAction::ToggleAiDrawer,
            "Show or hide the assistant drawer",
            true,
        ),
        a(
            "refresh_schema",
            PaletteAction::RefreshSchema,
            "Read tables and functions again",
            true,
        ),
        a(
            "open_settings",
            PaletteAction::OpenSettings,
            "Open the settings page",
            true,
        ),
        a(
            "open_notebooks",
            PaletteAction::OpenNotebooks,
            "Open the notebook runner",
            true,
        ),
        a(
            "new_notebook",
            PaletteAction::OpenNotebooks,
            "Start an empty notebook on the active connection",
            true,
        ),
        a(
            "open_notebook_file",
            PaletteAction::OpenNotebookFile,
            "Ask the person to pick a .pgsql notebook file",
            true,
        ),
        a(
            "open_dashboard",
            PaletteAction::OpenDashboard,
            "Database size, connections and cache hits",
            true,
        ),
        a(
            "open_health",
            PaletteAction::OpenHealth,
            "Bloat, unused and duplicate indexes, vacuum age, replication, cache",
            true,
        ),
        a(
            "open_notifications",
            PaletteAction::OpenNotifications,
            "LISTEN and NOTIFY page",
            true,
        ),
        a(
            "open_erd",
            PaletteAction::OpenErd,
            "Tables, columns and foreign keys as a diagram",
            true,
        ),
        a(
            "open_activity_monitor",
            PaletteAction::OpenActivityMonitor,
            "Sessions in pg_stat_activity",
            true,
        ),
        a(
            "open_lock_tree",
            PaletteAction::OpenLocks,
            "Who is blocking whom",
            true,
        ),
        a(
            "open_maintenance",
            PaletteAction::OpenMaintenance,
            "VACUUM, ANALYZE and REINDEX page",
            true,
        ),
        a(
            "open_backup_restore",
            PaletteAction::OpenBackupRestore,
            "pg_dump and pg_restore page",
            true,
        ),
        a(
            "open_server_config",
            PaletteAction::OpenServerConfig,
            "server configuration (pg_settings) page",
            true,
        ),
        a(
            "open_schema_diff",
            PaletteAction::OpenSchemaDiff,
            "schema diff page: compare two schemas and script the changes",
            true,
        ),
        a(
            "open_data_compare",
            PaletteAction::OpenDataCompare,
            "data compare page: compare rows of a table or query between two databases",
            true,
        ),
        a(
            "open_transfer",
            PaletteAction::OpenTransfer,
            "table transfer page: stream table rows from one connection to another",
            true,
        ),
        a(
            "explain_plan",
            PaletteAction::ExplainQuery,
            "Show the plan of the SQL in the editor without running it",
            true,
        ),
        a(
            "explain_analyze",
            PaletteAction::ExplainAnalyze,
            "Run the editor's SQL inside a read-only transaction and show timings",
            true,
        ),
        a(
            "run_query",
            PaletteAction::RunQuery,
            "Run the SQL in the editor in the current access mode",
            false,
        ),
        a(
            "cancel_query",
            PaletteAction::CancelQuery,
            "Ask the server to stop the running query",
            false,
        ),
        a(
            "save_query",
            PaletteAction::SaveQuery,
            "Keep the editor's SQL under Saved queries",
            false,
        ),
        a(
            "toggle_row_editing",
            PaletteAction::ToggleEditMode,
            "Turn row editing of a single-table result on or off",
            false,
        ),
        a(
            "export_csv",
            PaletteAction::ExportCsv,
            "Write the visible result set to a CSV file",
            false,
        ),
        a(
            "export_json",
            PaletteAction::ExportJson,
            "Write the visible result set to a JSON file",
            false,
        ),
        a(
            "export_xlsx",
            PaletteAction::ExportXlsx,
            "Write the visible result set to an Excel (.xlsx) file",
            false,
        ),
        a(
            "open_psql",
            PaletteAction::OpenPsqlPane,
            "Open the interactive psql terminal",
            false,
        ),
    ]
}

const DDL_KINDS: &[(&str, DialogKind)] = &[
    ("create_table", DialogKind::CreateTable),
    ("alter_table", DialogKind::AlterTable),
    ("create_index", DialogKind::CreateIndex),
    ("create_view", DialogKind::CreateView),
    ("create_schema", DialogKind::CreateSchema),
    ("alter_schema", DialogKind::AlterSchema),
    ("create_sequence", DialogKind::CreateSequence),
    ("alter_sequence", DialogKind::AlterSequence),
    ("create_function", DialogKind::CreateFunction),
    ("create_procedure", DialogKind::CreateProcedure),
    ("create_type", DialogKind::CreateType),
];

const PALETTE_MODES: &[(&str, &str)] = &[
    ("actions", ">"),
    ("connections", "#"),
    ("objects", "@"),
    ("themes", ":"),
    ("all", ""),
];

/// Commands that only read the window's state; they are not worth an audit
/// line or a note.
const QUIET: &[&str] = &[
    "app_state",
    "app_list_actions",
    "list_connections",
    "list_databases",
    "list_notebooks",
    "list_saved_queries",
    "editor_get_sql",
    "result_summary",
];

fn tool(name: &str, about: &str, properties: Value, required: &[&str], safe: bool) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: about.into(),
        input_schema: json!({
            "type": "object",
            "properties": properties,
            "required": required,
        }),
        server: APP_SERVER.into(),
        read_only: safe,
        returns_rows: false,
    }
}

/// Every command the assistant can run. `read_only` ones run freely (they
/// move around or read the window); the others ask the person first.
pub(super) fn app_command_tools() -> Vec<ToolDef> {
    let safe_ids: Vec<&str> = action_specs()
        .iter()
        .filter(|s| s.safe)
        .map(|s| s.id)
        .collect();
    let write_ids: Vec<&str> = action_specs()
        .iter()
        .filter(|s| !s.safe)
        .map(|s| s.id)
        .collect();
    let kinds: Vec<&str> = DDL_KINDS.iter().map(|(k, _)| *k).collect();
    let pages: Vec<&str> = SettingsPage::ALL.iter().map(|p| p.key()).collect();
    let modes: Vec<&str> = PALETTE_MODES.iter().map(|(m, _)| *m).collect();
    let name = json!({"name": {"type": "string", "description": "Connection name"}});

    vec![
        tool(
            "app_state",
            "Where the person is in NexQL: the open page, tabs, connection and its state, access mode, which panels and dialogs are open. Contains no field contents and no results.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "app_list_actions",
            "Lists the ids that app_navigate and app_action accept, the settings pages, themes and dialog kinds.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "app_navigate",
            "Moves around the app or opens a page: tabs, panels, dashboards, the ERD and so on. Runs without asking.",
            json!({"id": {"type": "string", "enum": safe_ids}}),
            &["id"],
            true,
        ),
        tool(
            "app_action",
            "Does something that changes state or touches the connection: runs the editor's SQL, cancels a query, saves a query, exports results, opens psql. Asks the person first.",
            json!({"id": {"type": "string", "enum": write_ids}}),
            &["id"],
            false,
        ),
        tool(
            "open_settings_page",
            "Opens a page of Settings for the person.",
            json!({"page": {"type": "string", "enum": pages}}),
            &["page"],
            true,
        ),
        tool(
            "open_command_palette",
            "Opens the command palette, optionally limited to actions, connections, objects or themes.",
            json!({"mode": {"type": "string", "enum": modes}}),
            &[],
            true,
        ),
        tool(
            "close_overlays",
            "Closes the command palette and any open dialog (connection form, create/alter dialog) without saving.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "close_page",
            "Leaves the open page (settings, notebooks, dashboard, ERD) and goes back to the editor area.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "set_theme",
            "Switches the color theme. Use app_list_actions for the ids.",
            json!({"id": {"type": "string"}}),
            &["id"],
            false,
        ),
        tool(
            "switch_tab",
            "Shows an open SQL tab by its position (0 is the first).",
            json!({"index": {"type": "integer", "minimum": 0}}),
            &["index"],
            true,
        ),
        tool(
            "close_tab",
            "Closes a SQL tab by its position. Unsaved SQL in it is lost.",
            json!({"index": {"type": "integer", "minimum": 0}}),
            &["index"],
            false,
        ),
        tool(
            "editor_get_sql",
            "The SQL text in the active editor tab (string literals are masked under HIPAA strict mode).",
            json!({}),
            &[],
            true,
        ),
        tool(
            "editor_set_sql",
            "Replaces the SQL in the active editor tab (opens a tab if none is open). Does not run it.",
            json!({"sql": {"type": "string"}}),
            &["sql"],
            false,
        ),
        tool(
            "result_summary",
            "What the last run produced: column names and types, row count, timing, whether it is running or failed. Never the rows or cell values.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "open_object",
            "Selects a table, view or function in the explorer and shows its details.",
            json!({
                "name": {"type": "string"},
                "schema": {"type": "string", "description": "Optional; needed only when the name is ambiguous"},
            }),
            &["name"],
            true,
        ),
        tool(
            "list_connections",
            "Saved connections: name, group, host, port, database, access mode, default, and the last test result. No passwords.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "list_databases",
            "The databases on the server of the active connection, and which are open. Open one with connect_connection.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "list_notebooks",
            "The notebooks in the app's notebook folder, newest first.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "open_notebook",
            "Opens a notebook from list_notebooks on the active connection. Runs nothing. Unsaved changes in the open one are kept in a file.",
            json!({"name": {"type": "string"}}),
            &["name"],
            true,
        ),
        tool(
            "list_saved_queries",
            "Titles of saved queries.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "open_saved_query",
            "Opens a saved query in a tab, by title.",
            json!({"title": {"type": "string"}}),
            &["title"],
            true,
        ),
        tool(
            "open_connection_form",
            "Opens the new-connection dialog and fills in the details given. Never saves, and has no password field: after calling this, tell the person to type the password in the dialog and press Save.",
            json!({
                "name": {"type": "string"},
                "group": {"type": "string"},
                "folder": {"type": "string", "description": "Slash-separated folder, e.g. prod/eu"},
                "tags": {"type": "string", "description": "Comma-separated tags, e.g. prod, billing"},
                "platform": {"type": "string", "description": "PostgreSQL, Neon, Supabase, TimescaleDB, YugabyteDB, AWS RDS, AWS Aurora, Cloud SQL, AlloyDB or Azure PG"},
                "host": {"type": "string"},
                "port": {"type": "integer"},
                "database": {"type": "string"},
                "user": {"type": "string"},
                "environment": {"type": "string", "enum": ["development", "staging", "production"]},
                "access_mode": {"type": "string", "enum": ["read", "write"]},
                "sslmode": {"type": "string", "enum": ["disable", "allow", "prefer", "require", "verify-ca", "verify-full"]},
                "ssh_enabled": {"type": "boolean"},
                "ssh_host": {"type": "string"},
                "ssh_port": {"type": "integer"},
                "ssh_user": {"type": "string"},
                "ssh_jump": {"type": "string", "description": "Optional jump host"},
            }),
            &[],
            true,
        ),
        tool(
            "edit_connection_form",
            "Opens a saved connection in the edit dialog. The password stays blank for the person to type.",
            name.clone(),
            &["name"],
            true,
        ),
        tool(
            "test_connection_form",
            "Tests the details in the open connection dialog, using the password the person typed there (you never see it).",
            json!({}),
            &[],
            false,
        ),
        tool(
            "save_connection_form",
            "Saves the open connection dialog and connects, using the password the person typed there (you never see it).",
            json!({}),
            &[],
            false,
        ),
        tool(
            "test_connection",
            "Tests a saved connection. The result shows next to it in the sidebar and in list_connections.",
            name.clone(),
            &["name"],
            true,
        ),
        tool(
            "connect_connection",
            "Opens a saved connection, or one database on its server, and shows it in the explorer. What was open stays open.",
            json!({
                "name": {"type": "string", "description": "Connection name"},
                "database": {"type": "string", "description": "Optional: another database on the same server. Without it, the connection's own."},
            }),
            &["name"],
            false,
        ),
        tool(
            "disconnect",
            "Closes the active connection.",
            json!({}),
            &[],
            false,
        ),
        tool(
            "delete_connection",
            "Deletes a saved connection and its stored password. Cannot be undone.",
            name.clone(),
            &["name"],
            false,
        ),
        tool(
            "set_default_connection",
            "Makes a saved connection the default one.",
            name,
            &["name"],
            false,
        ),
        tool(
            "open_ddl_dialog",
            "Opens a create or alter dialog for the person to review and run. Only opens it.",
            json!({
                "kind": {"type": "string", "enum": kinds},
                "schema": {"type": "string"},
                "object": {"type": "string"},
            }),
            &["kind"],
            true,
        ),
        tool(
            "set_access_mode",
            "Lowers the access mode of the active connection (admin to write to read). It cannot raise it: if you need a higher mode, ask the person to switch it in the title bar.",
            json!({"mode": {"type": "string", "enum": ["read", "write"]}}),
            &["mode"],
            false,
        ),
        tool(
            "set_setting",
            "Changes a harmless preference: autocomplete or reduce_motion. Nothing else can be changed from here.",
            json!({
                "key": {"type": "string", "enum": ["autocomplete", "reduce_motion"]},
                "value": {"type": "boolean"},
            }),
            &["key", "value"],
            false,
        ),
        tool(
            "run_readonly_sql",
            "Runs a read-only statement in a new tab inside a read-only transaction and reports row count and timing. The person sees the rows in the results panel; you do not. Use run_select to read data yourself.",
            json!({"sql": {"type": "string"}}),
            &["sql"],
            true,
        ),
        tool(
            "run_sql",
            "Runs SQL in a new tab in the connection's current access mode (it may write). Reports row count and timing; the rows stay in the results panel.",
            json!({"sql": {"type": "string"}}),
            &["sql"],
            false,
        ),
        tool(
            "run_notebook_cell",
            "Runs one cell of the open notebook by position (0 is the first).",
            json!({"index": {"type": "integer", "minimum": 0}}),
            &["index"],
            false,
        ),
        tool(
            "test_index_hypopg",
            "Tests a proposed CREATE INDEX statement against a SELECT query using the hypopg extension (hypothetical index, no table writes). Uses query_sql if given, otherwise the active SQL editor. Returns cost and buffer reads before/after.",
            json!({
                "index_ddl": {"type": "string", "description": "Proposed CREATE INDEX statement to test."},
                "query_sql": {"type": "string", "description": "Optional target SELECT query. Defaults to the active SQL editor."},
            }),
            &["index_ddl"],
            true,
        ),
        tool(
            "cleanup_bot_tabs",
            "Closes untouched SQL tabs created automatically by the bot during this session and clears bot-created scratch results. Never closes tabs created or edited by the user. Pass tab_indices to close specific bot-created tabs, or omit to clean up all untouched bot-created tabs.",
            json!({
                "tab_indices": {
                    "type": "array",
                    "items": {"type": "integer", "minimum": 0},
                    "description": "Optional tab indices to close; user-created tabs are ignored."
                },
                "clear_results": {
                    "type": "boolean",
                    "description": "Optional (default true): clears and closes the results panel if the bot produced the current scratch results."
                },
            }),
            &[],
            true,
        ),
    ]
}

/// Whether `id` names an `app_action` the person is asked about.
pub(super) fn is_asking_action(id: &str) -> bool {
    action_specs().iter().any(|s| s.id == id && !s.safe)
}

pub(super) fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)?
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

fn index(args: &Value) -> Result<usize, String> {
    args.get("index")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .ok_or_else(|| "index must be a whole number, 0 or more.".to_string())
}

fn rank(mode: AccessMode) -> u8 {
    match mode {
        AccessMode::Read => 0,
        AccessMode::Write => 1,
        AccessMode::Admin => 2,
    }
}

fn rail_name(rail: RailSection) -> &'static str {
    match rail {
        RailSection::Sql => "editor",
        RailSection::Notebooks => "notebooks",
        RailSection::Dashboard => "dashboard",
        RailSection::Erd => "erd",
        RailSection::Settings => "settings",
    }
}

fn clip(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// A short phrase for the note under the title bar.
fn note_for(name: &str, args: &Value) -> String {
    let pretty = |s: &str| s.replace('_', " ");
    match name {
        "app_navigate" | "app_action" => {
            format!("did “{}”", pretty(text(args, "id").unwrap_or(name)))
        }
        "open_settings_page" => {
            let page = text(args, "page").unwrap_or("settings");
            let mut chars = page.chars();
            let first = chars.next().map(|c| c.to_uppercase().to_string());
            format!(
                "opened Settings › {}{}",
                first.unwrap_or_default(),
                chars.as_str()
            )
        }
        "open_connection_form" => "opened the new connection form".into(),
        "edit_connection_form" => "opened a connection to edit".into(),
        "run_sql" | "run_readonly_sql" => "ran a query in a new tab".into(),
        "test_index_hypopg" => "tested an index with hypopg".into(),
        "cleanup_bot_tabs" => "cleaned up temporary tabs".into(),
        "editor_set_sql" => "wrote SQL into the editor".into(),
        "connect_connection" => match (text(args, "name"), text(args, "database")) {
            (Some(name), Some(database)) => format!("opened {name}/{database}"),
            (name, _) => format!("opened {}", name.unwrap_or("…")),
        },
        "set_theme" => format!("switched theme to {}", text(args, "id").unwrap_or("…")),
        other => pretty(other),
    }
}

/// Commands that mean the same whatever connection is shown.
pub(super) fn works_anywhere(name: &str) -> bool {
    is_quiet(name)
        || matches!(
            name,
            "connect_connection" | "open_settings_page" | "set_theme"
        )
}

pub(super) fn is_quiet(name: &str) -> bool {
    QUIET.contains(&name)
}

/// Tells an agent that the person went somewhere else.
pub(super) fn switched(from: &WorkspaceKey, to: &WorkspaceKey) -> String {
    format!(
        "the person switched from {} to {}. Call app_state before going on.",
        from.label(),
        to.label()
    )
}

impl NexqlDesktopApp {
    /// Performs one command from the assistant and answers it.
    pub(super) fn run_app_command(
        &mut self,
        request: AppRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_app_command_for(None, request, window, cx);
    }

    /// The same for an agent outside the app (`client`), which has its own
    /// idea of where it is working.
    pub(super) fn run_app_command_for(
        &mut self,
        client: Option<&ControlClient>,
        request: AppRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let AppRequest { name, args, reply } = request;
        // Closed since the last draw: not what this command reopens.
        self.sync_bot_marks();
        let before = self.before_bot_command();
        // The person may have switched connection since the assistant last
        // looked: it must not run or change anything on a server it did not
        // mean.
        let anywhere = works_anywhere(&name);
        let moved = match client {
            _ if anywhere => None,
            Some(client) => client.moved(self.seq, &self.ws.key()),
            None => self
                .agent_target
                .borrow()
                .as_ref()
                .filter(|target| **target != self.ws.key())
                .map(|target| switched(target, &self.ws.key())),
        };
        let outcome = match moved {
            Some(why) => Err(why),
            None => self.dispatch_app_command(&name, &args, window, cx),
        };
        // What it did itself, or has now read, is where it is.
        if outcome.is_ok()
            && (!anywhere || matches!(name.as_str(), "app_state" | "connect_connection"))
        {
            match client {
                Some(client) => client.is_at(self.seq, self.ws.key()),
                None if self.agent_target.borrow().is_some() => {
                    self.agent_target.replace(Some(self.ws.key()));
                    self.sync_permission_scope();
                }
                None => {}
            }
        }
        if outcome.is_ok() {
            self.mark_bot_changes(&name, &before);
        }
        if !QUIET.contains(&name.as_str()) {
            let by = client.map(|c| c.label.as_str());
            let refused = outcome.is_err().then_some("refused");
            self.audit_app_command(&name, &args, refused, by);
            if outcome.is_ok() {
                let who = by.unwrap_or("NexQL Bot");
                self.show_agent_note(format!("{who} {}", note_for(&name, &args)), cx);
            }
        }
        match outcome {
            Ok(Reply::Text(text)) => {
                let _ = reply.send(ToolResult::ok(text));
            }
            Ok(Reply::Wait(id)) => self.agent_waits.push((id, reply)),
            Ok(Reply::Async(fut)) => {
                self.env.runtime.spawn(async move {
                    let result = fut.await;
                    let _ = reply.send(result);
                });
            }
            Err(why) => {
                let _ = reply.send(ToolResult::err(why));
            }
        }
        cx.notify();
    }

    /// Called when a query finishes: answers an assistant call that waited
    /// for it, with the summary and no rows.
    pub(super) fn finish_agent_wait(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if self.agent_waits.iter().any(|(waiting, _)| *waiting == id) {
            let summary = self.result_summary(cx);
            let result = if self.ws.pane.last_error.is_some() {
                ToolResult::err(summary.to_string())
            } else {
                ToolResult::ok(summary.to_string())
            };
            self.answer_agent_waits(id, &result);
        }
    }

    /// Answers every call that waits for the query `id`.
    pub(super) fn answer_agent_waits(&mut self, id: Uuid, result: &ToolResult) {
        for (_, reply) in self
            .agent_waits
            .extract_if(.., |(waiting, _)| *waiting == id)
        {
            let _ = reply.send(result.clone());
        }
    }

    /// `failed` says how a command that did not run ended; `by` names an
    /// agent outside the app.
    pub(super) fn audit_app_command(
        &mut self,
        name: &str,
        args: &Value,
        failed: Option<&str>,
        by: Option<&str>,
    ) {
        // Only the arguments the command has: anything else an agent sends is
        // not read, and could hold anything.
        let mut shown = args.clone();
        if let Some(fields) = shown.as_object_mut()
            && let Some(tool) = app_command_tools().iter().find(|t| t.name == name)
        {
            fields.retain(|key, _| tool.input_schema["properties"].get(key).is_some());
        }
        // SQL is logged with its literals masked: the run itself is audited
        // in full where the statement is executed.
        if let Some(sql) = args.get("sql").and_then(Value::as_str) {
            shown["sql"] = Value::String(nexql_ai::scrub_sql_literals(sql));
        }
        let mut action = match by {
            Some(_) => format!("mcp_app:{name}"),
            None => format!("agent_ui:{name}"),
        };
        if let Some(how) = failed {
            action = format!("{action}:{how}");
        }
        if let Some(by) = by {
            shown = json!({"client": by, "args": shown});
        }
        let profile = self.ws.profile.clone().unwrap_or_else(|| "-".into());
        let database = self.database_name();
        if let Err(why) = audit(
            &self.env.state_store,
            &profile,
            &database,
            self.ws.access_mode,
            &action,
            &shown.to_string(),
        ) {
            self.log(format!("Audit log warning: {why}"));
        }
    }

    fn show_agent_note(&mut self, note: String, cx: &mut Context<Self>) {
        self.agent_note = Some((note, Instant::now()));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTE_FOR).await;
            let _ =
                this.update(cx, |app, cx| {
                    if app.agent_note.as_ref().is_some_and(|(_, at)| {
                        at.elapsed() >= NOTE_FOR - Duration::from_millis(100)
                    }) {
                        app.agent_note = None;
                        cx.notify();
                    }
                });
        })
        .detach();
    }

    /// The floating note that says what the assistant just did.
    pub(super) fn render_agent_note(&self) -> Option<impl IntoElement> {
        let (note, _) = self.agent_note.as_ref()?;
        Some(
            div()
                .absolute()
                .bottom(zpx(44.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    h_flex()
                        .gap_2()
                        .px_3()
                        .h(zpx(32.))
                        .items_center()
                        .rounded(zpx(16.))
                        .bg(self.c(self.palette.bg2))
                        .border_1()
                        .border_color(self.ca(self.palette.accent, 0.6))
                        .text_ui()
                        .text_color(self.c(self.palette.fg0))
                        .child(
                            Icon::new(LucideIcon::Sparkles)
                                .size(zpx(14.))
                                .text_color(self.c(self.palette.accent)),
                        )
                        .child(note.clone()),
                ),
        )
    }

    pub(super) fn strict_privacy(&self) -> bool {
        self.env.settings.privacy == PrivacyMode::HipaaStrict
    }

    fn app_state_json(&self, cx: &Context<Self>) -> Value {
        let conn_state = match &self.ws.conn {
            ConnState::Offline => "offline",
            ConnState::Connecting => "connecting",
            ConnState::Live(_) => "connected",
            ConnState::Disconnected(_) => "disconnected",
            ConnState::Failed(_) => "failed",
        };
        json!({
            "page": rail_name(self.active_rail),
            "settings_page": (self.active_rail == RailSection::Settings)
                .then(|| self.settings_page.key()),
            "sidebar_open": self.sidebar_open,
            "results_panel_open": self.panel_open,
            "assistant_open": self.ai_drawer_open,
            "command_palette_open": self.palette_open,
            "connection_form_open": self.conn_form.open,
            "create_or_alter_dialog_open": self.ddl_dialog.is_some(),
            "tabs": self.tabs.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(),
            "bot_created_tabs": self
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, t)| self.bot_marks.is_bot_created_tab(t.id))
                .map(|(i, _)| i)
                .collect::<Vec<_>>(),
            "active_tab": (!self.tabs.is_empty()).then_some(self.active_tab),
            "connection": {
                "name": self.ws.profile,
                "state": conn_state,
                "database": self.live().map(|_| self.database_name()),
            },
            "access_mode": mode_label(self.ws.access_mode),
            "access_ceiling": mode_label(self.ws.access_ceiling),
            "privacy_mode": if self.strict_privacy() { "hipaa_strict" } else { "standard" },
            "query_running": self.ws.running.is_some(),
            "saved_connections": self.profile_names.len(),
            "has_result": self.ws.pane.table.read(cx).delegate().active().is_some(),
        })
    }

    fn result_summary(&self, cx: &Context<Self>) -> Value {
        let delegate = self.ws.pane.table.read(cx).delegate();
        let columns: Vec<Value> = delegate
            .schema()
            .iter()
            .map(|c| json!({"name": c.name, "type": c.pg_type}))
            .collect();
        let error = self.ws.pane.last_error.as_ref().map(|e| {
            if self.strict_privacy() {
                // Messages can quote row values.
                "the statement failed (message withheld under HIPAA strict mode)".to_string()
            } else {
                clip(e, 300)
            }
        });
        let mut summary = json!({
            "running": self.ws.running.is_some(),
            "columns": columns,
            "row_count": delegate.total_rows(),
            "statements": self.statement_count,
            "elapsed_ms": self.ws.pane.last_exec_ms,
            "error": error,
            "note": "Rows are shown to the person in the results panel and are not available to you.",
        });
        if let Some(limit) = delegate.active().and_then(|set| set.truncated_at) {
            summary["row_limit"] = json!(crate::row_limit::truncated_label(limit));
        }
        summary
    }

    /// `database` on the server of `profile`. Refuses one the server is known
    /// not to have.
    fn database_key(&self, profile: &str, database: &str) -> Result<WorkspaceKey, String> {
        // Every open database of the server has its own copy of the list, and
        // one read before a CREATE DATABASE lacks the new one.
        let lists: Vec<_> = self
            .workspaces()
            .filter(|ws| ws.profile.as_deref() == Some(profile))
            .filter_map(|ws| ws.server_tree.databases.as_ref()?.as_ref().ok())
            .collect();
        let usable = || {
            lists
                .iter()
                .copied()
                .flatten()
                .filter(|d| d.allow_connections)
        };
        let name = usable()
            .find(|d| d.name == database)
            .or_else(|| usable().find(|d| d.name.eq_ignore_ascii_case(database)))
            .map(|d| d.name.clone());
        let name = match name {
            Some(name) => name,
            // Nothing read yet: the server decides.
            None if lists.is_empty() => database.to_string(),
            None => {
                return Err(format!(
                    "no database \"{database}\" on {profile}. Use list_databases, or app_navigate refresh_schema first if it is new."
                ));
            }
        };
        Ok(WorkspaceKey {
            profile: Some(profile.to_string()),
            database: (name != self.profile_database(profile)).then_some(name),
        })
    }

    pub(super) fn require_connection_name(&self, args: &Value) -> Result<String, String> {
        let name = text(args, "name").ok_or("name is required.")?;
        self.profile_names
            .iter()
            .find(|n| n.eq_ignore_ascii_case(name))
            .cloned()
            .ok_or_else(|| {
                format!(
                    "no saved connection called \"{name}\". Saved: {}.",
                    self.profile_names.join(", ")
                )
            })
    }

    fn start_sql(
        &mut self,
        sql: &str,
        mode: AccessMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Reply, String> {
        if sql.trim().is_empty() {
            return Err("sql is empty.".into());
        }
        if sql.chars().count() > MAX_SQL_CHARS {
            return Err(format!("sql is longer than {MAX_SQL_CHARS} characters."));
        }
        if self.live().is_none() {
            return Err(
                "not connected. Use connect_connection, or ask the person to pick a connection."
                    .into(),
            );
        }
        if self.ws.running.is_some() {
            return Err("a query is already running. Wait for it or use cancel_query.".into());
        }
        self.active_rail = RailSection::Sql;
        self.open_tab(None, sql.to_string(), window, cx);
        self.ws.notebook_queue.clear();
        if !self.run(sql.to_string(), mode, Origin::Editor, cx) {
            return Err("the query did not start; see the Messages tab.".into());
        }
        self.show_result_tab(ResultTab::Results);
        if self.ws.whole_table.is_some() {
            return Ok(Reply::Text(
                "not run yet: it would change a whole table, so the person is asked first. \
                 Do not send it again; the result shows in the app once they agree."
                    .into(),
            ));
        }
        if self.ws.lock_forecast.is_some() {
            return Ok(Reply::Text(
                "not run yet: the app is checking which locks it takes, and asks the person \
                 if it would lock an existing table. Do not send it again; the result shows \
                 in the app."
                    .into(),
            ));
        }
        match self.ws.running.as_ref().map(|r| r.id) {
            Some(id) => Ok(Reply::Wait(id)),
            None => Ok(Reply::Text("started".into())),
        }
    }

    fn dispatch_app_command(
        &mut self,
        name: &str,
        args: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Reply, String> {
        let done = |s: &str| Ok(Reply::Text(s.to_string()));
        match name {
            "app_state" => Ok(Reply::Text(self.app_state_json(cx).to_string())),
            "app_list_actions" => {
                let themes: Vec<String> = self
                    .custom_themes
                    .iter()
                    .map(|t| t.id.clone())
                    .chain(
                        nexql_theme::builtin_themes()
                            .iter()
                            .map(|t| t.id.to_string()),
                    )
                    .collect();
                Ok(Reply::Text(
                    json!({
                        "actions": action_specs().iter().map(|s| json!({
                            "id": s.id,
                            "about": s.about,
                            "asks_first": !s.safe,
                        })).collect::<Vec<_>>(),
                        "settings_pages": SettingsPage::ALL.iter().map(|p| p.key()).collect::<Vec<_>>(),
                        "themes": themes,
                        "dialogs": DDL_KINDS.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
                    })
                    .to_string(),
                ))
            }
            "app_navigate" | "app_action" => {
                let id = text(args, "id").ok_or("id is required.")?;
                let spec = action_specs()
                    .into_iter()
                    .find(|s| s.id == id)
                    .ok_or_else(|| format!("unknown id \"{id}\". Use app_list_actions."))?;
                // The free tool cannot be used to reach an action that asks.
                if name == "app_navigate" && !spec.safe {
                    return Err(format!("\"{id}\" asks the person first; use app_action."));
                }
                if name == "app_action" && spec.safe {
                    return Err(format!("\"{id}\" needs no approval; use app_navigate."));
                }
                if spec.action == PaletteAction::RunQuery
                    && self.editor.read(cx).value().trim().is_empty()
                {
                    return Err("the editor is empty.".into());
                }
                let runs = spec.action == PaletteAction::RunQuery;
                if runs && self.live().is_none() {
                    return Err("not connected. Use connect_connection first.".into());
                }
                if runs && self.ws.running.is_some() {
                    return Err(
                        "a query is already running. Wait for it or use cancel_query.".into(),
                    );
                }
                if runs {
                    // The person approved the whole editor text.
                    self.run_whole_tab(cx);
                    return match self.ws.running.as_ref() {
                        Some(run) => Ok(Reply::Wait(run.id)),
                        None => Err("the query did not start; see the Messages tab.".into()),
                    };
                }
                if spec.id == "new_notebook" {
                    self.new_notebook(window, cx);
                } else {
                    self.perform_action(spec.action, window, cx);
                }
                Ok(Reply::Text(format!("done: {}", spec.about)))
            }
            "open_settings_page" => {
                let page = text(args, "page").ok_or("page is required.")?;
                let page = SettingsPage::from_key(page)
                    .ok_or_else(|| format!("unknown page \"{page}\"."))?;
                self.active_rail = RailSection::Settings;
                self.settings_page = page;
                done("opened")
            }
            "open_command_palette" => {
                let mode = text(args, "mode").unwrap_or("all");
                let prefix = PALETTE_MODES
                    .iter()
                    .find(|(m, _)| *m == mode)
                    .map(|(_, p)| *p)
                    .ok_or_else(|| format!("unknown mode \"{mode}\"."))?;
                self.open_palette_with(prefix, window, cx);
                done("opened the command palette")
            }
            "close_overlays" => {
                self.palette_open = false;
                self.close_connection_form(cx);
                self.close_ddl_dialog(cx);
                done("closed")
            }
            "close_page" => {
                self.active_rail = RailSection::Sql;
                done("back to the editor area")
            }
            "set_theme" => {
                let id = text(args, "id").ok_or("id is required.")?;
                if super::shell::find_palette(id, &self.custom_themes).is_none() {
                    return Err(format!("unknown theme \"{id}\". Use app_list_actions."));
                }
                self.switch_theme(id, cx);
                done("theme switched")
            }
            "switch_tab" => {
                let i = index(args)?;
                if i >= self.tabs.len() {
                    return Err(format!("there are {} tabs.", self.tabs.len()));
                }
                self.active_rail = RailSection::Sql;
                self.select_tab(i, window, cx);
                done("tab shown")
            }
            "close_tab" => {
                let i = index(args)?;
                if i >= self.tabs.len() {
                    return Err(format!("there are {} tabs.", self.tabs.len()));
                }
                self.close_tab(i, window, cx);
                done("tab closed")
            }
            "editor_get_sql" => {
                let sql = self.editor.read(cx).value().to_string();
                let sql = if self.strict_privacy() {
                    nexql_ai::scrub_sql_literals(&sql)
                } else {
                    sql
                };
                Ok(Reply::Text(clip(&sql, MAX_SQL_CHARS)))
            }
            "editor_set_sql" => {
                let sql = args
                    .get("sql")
                    .and_then(Value::as_str)
                    .ok_or("sql is required.")?;
                if sql.chars().count() > MAX_SQL_CHARS {
                    return Err(format!("sql is longer than {MAX_SQL_CHARS} characters."));
                }
                self.active_rail = RailSection::Sql;
                if self.tabs.is_empty() {
                    self.open_tab(None, sql.to_string(), window, cx);
                } else {
                    let sql = sql.to_string();
                    self.editor
                        .update(cx, |editor, cx| editor.set_value(sql, window, cx));
                }
                done("the editor now holds the SQL; it has not been run")
            }
            "result_summary" => Ok(Reply::Text(self.result_summary(cx).to_string())),
            "open_object" => {
                let wanted = text(args, "name").ok_or("name is required.")?;
                let schema = text(args, "schema");
                self.want_schema();
                let found: Vec<_> = self
                    .ws
                    .schema_index
                    .borrow()
                    .objects
                    .iter()
                    .filter(|o| {
                        o.name.eq_ignore_ascii_case(wanted)
                            && schema.is_none_or(|s| o.schema.eq_ignore_ascii_case(s))
                    })
                    .cloned()
                    .collect();
                let named = self.ws.names.iter().find(|n| {
                    n.name.eq_ignore_ascii_case(wanted)
                        && schema.is_none_or(|s| n.schema.eq_ignore_ascii_case(s))
                });
                match found.as_slice() {
                    [] if named.is_some() => {
                        let named = named.cloned().expect("just checked");
                        self.show_named(named, true, window, cx);
                        done("opened")
                    }
                    [] if self.ws.catalog_loading => {
                        Err("the schema is still being read. Try again in a moment.".into())
                    }
                    [] => Err(format!(
                        "no object named \"{wanted}\" in the loaded schema. Is a connection open?"
                    )),
                    [one] => {
                        self.active_rail = RailSection::Sql;
                        self.show_in_explorer(one.clone(), None, true, window, cx);
                        done("opened")
                    }
                    many => Err(format!(
                        "more than one match; pass schema. Candidates: {}.",
                        many.iter()
                            .map(|o| format!("{}.{}", o.schema, o.name))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                }
            }
            "list_connections" => {
                let rows: Vec<Value> = self
                    .profile_names
                    .iter()
                    .map(|name| {
                        let profile = self.config.profiles.get(name);
                        let test = self.profile_tests.get(name).map(|t| match t {
                            super::connection_form::ProfileTest::Running => "running".to_string(),
                            super::connection_form::ProfileTest::Passed(m) => {
                                format!("passed: {m}")
                            }
                            super::connection_form::ProfileTest::Failed(m) => {
                                format!("failed: {}", clip(m, 200))
                            }
                        });
                        json!({
                            "name": name,
                            "group": self.profile_groups.get(name),
                            "tags": profile.map(|p| p.tags.clone()).unwrap_or_default(),
                            "host": profile.and_then(|p| p.host.clone()),
                            "port": profile.and_then(|p| p.port),
                            "database": profile.and_then(|p| p.dbname.clone()),
                            "access_mode": profile.and_then(|p| p.access_mode.clone()),
                            "default": self.config.default_profile.as_deref() == Some(name.as_str()),
                            "active": self.ws.profile.as_deref() == Some(name.as_str()),
                            "last_test": test,
                        })
                    })
                    .collect();
                Ok(Reply::Text(json!({"connections": rows}).to_string()))
            }
            "list_databases" => {
                let Some(profile) = self.ws.profile.clone() else {
                    return Err("no connection is open. Use connect_connection first.".into());
                };
                let databases = match &self.ws.server_tree.databases {
                    Some(Ok(databases)) => databases,
                    Some(Err(why)) => {
                        return Err(format!("could not read the databases: {}", clip(why, 200)));
                    }
                    None => return Err("the databases are not read yet. Try again shortly.".into()),
                };
                let active = self.active_database();
                let open: Vec<String> = self
                    .open_connections()
                    .iter()
                    .filter(|ws| ws.profile.as_ref() == Some(&profile))
                    .map(|ws| {
                        ws.database_override
                            .clone()
                            .unwrap_or_else(|| self.profile_database(&profile))
                    })
                    .collect();
                let rows: Vec<Value> = databases
                    .iter()
                    .filter(|d| d.allow_connections)
                    .map(|d| {
                        json!({
                            "name": d.name,
                            "open": open.contains(&d.name),
                            "active": active.as_ref() == Some(&d.name),
                        })
                    })
                    .collect();
                Ok(Reply::Text(
                    json!({"connection": profile, "databases": rows}).to_string(),
                ))
            }
            "list_notebooks" => Ok(Reply::Text(
                json!({
                    "notebooks": self.notebook_files().iter().map(|(n, _)| n).collect::<Vec<_>>()
                })
                .to_string(),
            )),
            "open_notebook" => {
                let name = text(args, "name").ok_or("name is required.")?;
                // Only what the list holds: a path from outside is not read.
                let stem = |n: &str| n.trim_end_matches(".pgsql").to_lowercase();
                let path = self
                    .notebook_files()
                    .into_iter()
                    .find(|(n, _)| stem(n) == stem(name))
                    .map(|(_, path)| path)
                    .ok_or_else(|| {
                        format!(
                            "no notebook called \"{name}\". Use list_notebooks, or app_navigate open_notebook_file to let the person pick a file."
                        )
                    })?;
                self.open_notebook_file(&path, window, cx);
                if self.notebook.path.as_ref() != Some(&path) {
                    return Err("the notebook could not be read; see the Messages tab.".into());
                }
                self.active_rail = RailSection::Notebooks;
                done("opened")
            }
            "list_saved_queries" => Ok(Reply::Text(
                json!({
                    "saved_queries": self.saved_queries.iter().map(|q| &q.title).collect::<Vec<_>>()
                })
                .to_string(),
            )),
            "open_saved_query" => {
                let title = text(args, "title").ok_or("title is required.")?;
                let lower = title.to_ascii_lowercase();
                let found = self
                    .saved_queries
                    .iter()
                    .find(|q| q.title.eq_ignore_ascii_case(title))
                    .or_else(|| {
                        self.saved_queries
                            .iter()
                            .find(|q| q.title.to_ascii_lowercase().contains(&lower))
                    })
                    .map(|q| q.id.clone())
                    .ok_or_else(|| format!("no saved query called \"{title}\"."))?;
                self.active_rail = RailSection::Sql;
                self.open_saved_query(&found, window, cx);
                done("opened")
            }
            "open_connection_form" => {
                self.open_new_connection_form(window, cx);
                let filled = self.prefill_connection_form(args, window, cx);
                Ok(Reply::Text(format!(
                    "the connection form is open with: {}. The password is empty: tell the person to type it in the form and press Save. Do not ask them for it.",
                    if filled.is_empty() {
                        "nothing filled in".to_string()
                    } else {
                        filled.join(", ")
                    }
                )))
            }
            "edit_connection_form" => {
                let name = self.require_connection_name(args)?;
                self.open_connection_editor_for(&name, window, cx);
                done(
                    "the edit dialog is open; the password field is blank for the person to fill if they want to change it",
                )
            }
            "test_connection_form" => {
                if !self.conn_form.open {
                    return Err("the connection form is not open.".into());
                }
                self.test_connection_form(cx);
                self.form_outcome("testing started; the result appears in the dialog")
            }
            "save_connection_form" => {
                if !self.conn_form.open {
                    return Err("the connection form is not open.".into());
                }
                self.save_connection_form(cx);
                self.form_outcome("saving started; it connects when saved")
            }
            "test_connection" => {
                let name = self.require_connection_name(args)?;
                self.test_saved_profile(&name, cx);
                done("test started; read the result with list_connections in a moment")
            }
            "connect_connection" => {
                let name = self.require_connection_name(args)?;
                let key = match text(args, "database") {
                    Some(database) => self.database_key(&name, database)?,
                    None => WorkspaceKey {
                        profile: Some(name),
                        database: None,
                    },
                };
                self.sidebar_open = true;
                self.open_connection(key.clone(), window, cx);
                self.unfold_database(&key);
                if self.live().is_some() {
                    self.refresh_live_db_tools();
                }
                Ok(Reply::Text(format!(
                    "opening {}; check app_state for the result",
                    self.target_name(&key)
                )))
            }
            "disconnect" => {
                if !self.disconnect(cx) {
                    return Err("there is unfinished work on it; see the Messages tab.".into());
                }
                done("disconnected")
            }
            "delete_connection" => {
                let name = self.require_connection_name(args)?;
                if !self.delete_connection_profile(&name, cx) {
                    return Err("there is unfinished work on it; see the Messages tab.".into());
                }
                done("deleted")
            }
            "set_default_connection" => {
                let name = self.require_connection_name(args)?;
                self.set_default_connection_profile(&name, cx);
                done("default set")
            }
            "open_ddl_dialog" => {
                let kind = text(args, "kind").ok_or("kind is required.")?;
                let kind = DDL_KINDS
                    .iter()
                    .find(|(k, _)| *k == kind)
                    .map(|(_, d)| *d)
                    .ok_or_else(|| format!("unknown kind \"{kind}\"."))?;
                let schema = text(args, "schema").unwrap_or("public");
                let object = text(args, "object").unwrap_or("");
                self.open_ddl_dialog(kind, schema, object, window, cx);
                done("the dialog is open for the person to review and run")
            }
            "set_access_mode" => {
                let wanted: AccessMode = text(args, "mode")
                    .ok_or("mode is required.")?
                    .parse()
                    .map_err(|_| "mode must be read or write.".to_string())?;
                if rank(wanted) > rank(self.ws.access_mode) {
                    return Err(format!(
                        "the access mode is {} and cannot be raised from here. Ask the person to switch it in the title bar.",
                        mode_label(self.ws.access_mode)
                    ));
                }
                if wanted != self.ws.access_mode {
                    self.ws.access_mode = wanted;
                    self.remember_access_mode();
                    if self.ws.psql.is_some() {
                        self.stop_psql();
                    }
                    self.log(format!(
                        "NexQL Bot lowered the access mode to {}.",
                        mode_label(wanted)
                    ));
                }
                Ok(Reply::Text(format!(
                    "access mode is {}",
                    mode_label(self.ws.access_mode)
                )))
            }
            "set_setting" => {
                let key = text(args, "key").ok_or("key is required.")?;
                let value = args
                    .get("value")
                    .and_then(Value::as_bool)
                    .ok_or("value must be true or false.")?;
                match key {
                    "autocomplete" => {
                        if self.env.settings.autocomplete != value {
                            self.toggle_autocomplete(cx);
                        }
                    }
                    "reduce_motion" => {
                        self.env.settings.reduce_motion = value;
                        crate::kit::set_reduce_motion(value);
                        self.save_settings();
                    }
                    other => {
                        return Err(format!(
                            "\"{other}\" cannot be changed from here. Open its settings page for the person instead."
                        ));
                    }
                }
                done("saved")
            }
            "run_readonly_sql" => {
                let sql = args
                    .get("sql")
                    .and_then(Value::as_str)
                    .ok_or("sql is required.")?;
                ensure_read_only(sql).map_err(|e| format!("not read-only: {e}"))?;
                self.start_sql(sql, AccessMode::Read, window, cx)
            }
            "run_sql" => {
                let sql = args
                    .get("sql")
                    .and_then(Value::as_str)
                    .ok_or("sql is required.")?;
                let mode = self.ws.access_mode;
                self.start_sql(sql, mode, window, cx)
            }
            "run_notebook_cell" => {
                let i = index(args)?;
                if i >= self.notebook.cells.len() {
                    return Err(format!(
                        "the notebook has {} cells.",
                        self.notebook.cells.len()
                    ));
                }
                if let Some(why) = self.notebook_elsewhere() {
                    return Err(why);
                }
                self.active_rail = RailSection::Notebooks;
                // Its connection comes with it; the cell runs there only.
                self.on_rail_changed(window, cx);
                self.run_notebook_cell(i, cx);
                done("cell started")
            }
            "test_index_hypopg" => {
                let Some(index_ddl) = text(args, "index_ddl").map(str::to_string) else {
                    return Err("index_ddl is required.".into());
                };
                let Some(live) = self.live() else {
                    return Err(
                        "not connected. Call connect_connection first, then retry test_index_hypopg."
                            .into(),
                    );
                };
                let query_sql = text(args, "query_sql")
                    .map(str::to_string)
                    .unwrap_or_else(|| self.editor.read(cx).value().to_string());
                if query_sql.trim().is_empty() {
                    return Err("query_sql is required when the active SQL editor is empty.".into());
                }
                let session = std::sync::Arc::clone(&live.meta);
                Ok(Reply::Async(Box::pin(async move {
                    match nexql_planner::evaluate_what_if(&session, &query_sql, &index_ddl).await {
                        Ok(what_if) => ToolResult::ok(format!(
                            "hypopg simulated `{}`: cost {:.1} -> {:.1} ({:+.1}%), buffers read {} -> {}, improved={}. Safe migration SQL:\n{}",
                            what_if.index_ddl,
                            what_if.diff.cost_before,
                            what_if.diff.cost_after,
                            what_if.diff.cost_delta_pct,
                            what_if.diff.buffers_read_before,
                            what_if.diff.buffers_read_after,
                            what_if.diff.improved,
                            what_if.safe_migration_sql
                        )),
                        Err(err) => ToolResult::err(format!("hypopg failed: {err}")),
                    }
                })))
            }
            "cleanup_bot_tabs" => {
                let untouched = self.bot_marks.untouched_created_tabs();
                let filter: Option<Vec<usize>> = args
                    .get("tab_indices")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_u64().map(|n| n as usize))
                            .collect()
                    });
                let mut to_close: Vec<usize> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(i, t)| {
                        untouched.contains(&t.id)
                            && filter.as_ref().is_none_or(|wanted| wanted.contains(i))
                    })
                    .map(|(i, _)| i)
                    .collect();
                to_close.sort_unstable_by(|a, b| b.cmp(a));
                let closed = to_close.len();
                for idx in to_close {
                    self.close_tab(idx, window, cx);
                }
                let clear_results = args
                    .get("clear_results")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                // A closed tab takes its results with it; results of other
                // tabs stay. Only an empty panel is hidden.
                let cleared_results = clear_results
                    && self.bot_marks.clear_created_results()
                    && self.ws.pane.outcomes.is_empty();
                if cleared_results {
                    self.panel_open = false;
                }
                if closed == 0 && !cleared_results {
                    done("nothing to clean up")
                } else {
                    Ok(Reply::Text(format!(
                        "closed {closed} temporary tab(s){}",
                        if cleared_results {
                            " and cleared scratch results"
                        } else {
                            ""
                        }
                    )))
                }
            }
            other => Err(format!("unknown command \"{other}\".")),
        }
    }

    /// A cell run must not move to another connection than the one the
    /// person was asked about.
    pub(super) fn notebook_elsewhere(&self) -> Option<String> {
        let conn = self.notebook_conn.as_ref()?;
        (*conn != self.ws.key() && !self.notebook_is_blank()).then(|| {
            format!(
                "the notebook runs on {}, not the connection on screen. Open it with app_navigate open_notebooks first.",
                self.target_name(conn)
            )
        })
    }

    /// After a form action: a validation problem is an error for the model,
    /// anything else is the success text.
    fn form_outcome(&self, ok: &str) -> Result<Reply, String> {
        match &self.conn_form.status_message {
            Some((true, why)) => Err(why.clone()),
            _ => Ok(Reply::Text(ok.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_well_formed() {
        let tools = app_command_tools();
        let mut seen = std::collections::HashSet::new();
        for t in &tools {
            assert!(
                !t.name.is_empty()
                    && t.name.len() <= 64
                    && t.name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
                "bad tool name {}",
                t.name
            );
            assert!(seen.insert(t.name.clone()), "duplicate {}", t.name);
            assert_eq!(t.input_schema["type"], "object");
            assert!(!t.returns_rows, "{} must not return rows", t.name);
            assert_eq!(t.server, APP_SERVER);
        }
    }

    #[test]
    fn no_tool_takes_a_secret() {
        for t in app_command_tools() {
            let props = t.input_schema["properties"].as_object().unwrap();
            for key in props.keys() {
                assert!(
                    !nexql_ai::agent::is_sensitive_key(key),
                    "{} has a secret-looking parameter {key}",
                    t.name
                );
            }
        }
    }

    #[test]
    fn changes_ask_and_navigation_does_not() {
        let tools = app_command_tools();
        let by = |n: &str| tools.iter().find(|t| t.name == n).unwrap().read_only;
        for free in [
            "app_navigate",
            "open_settings_page",
            "run_readonly_sql",
            "result_summary",
        ] {
            assert!(by(free), "{free} should run freely");
        }
        for asks in [
            "app_action",
            "run_sql",
            "editor_set_sql",
            "delete_connection",
            "save_connection_form",
            "set_access_mode",
            "set_setting",
            "set_theme",
            "close_tab",
        ] {
            assert!(!by(asks), "{asks} should ask first");
        }
    }

    #[test]
    fn free_actions_cannot_change_data() {
        for spec in action_specs() {
            if spec.safe {
                assert!(
                    !matches!(
                        spec.action,
                        PaletteAction::RunQuery
                            | PaletteAction::SaveQuery
                            | PaletteAction::ExportCsv
                            | PaletteAction::ExportJson
                            | PaletteAction::ExportXlsx
                            | PaletteAction::OpenPsqlPane
                            | PaletteAction::CancelQuery
                    ),
                    "{} must ask first",
                    spec.id
                );
            }
        }
    }

    #[test]
    fn access_mode_ranks_only_go_down() {
        assert!(rank(AccessMode::Admin) > rank(AccessMode::Write));
        assert!(rank(AccessMode::Write) > rank(AccessMode::Read));
    }

    /// NexQL AI takes only a small part of the tools; the ones needed to answer
    /// about a database and to work with the editor have to be in it.
    #[test]
    fn nexql_ai_gets_the_tools_for_everyday_questions() {
        use nexql_ai::agent::{AgentMessage, build_agent_request, spec_to_tool_def};
        let mut tools: Vec<ToolDef> =
            nexql_tools::tools_for_profile(nexql_tools::ToolProfile::Full)
                .iter()
                .map(spec_to_tool_def)
                .collect();
        tools.extend(app_command_tools());
        let cfg =
            nexql_ai::AiProviderConfig::default().switched_to(nexql_ai::AiProviderKind::NexqlFree);
        let question = [AgentMessage::User("hi".into())];
        let request = build_agent_request(&cfg, "S", &question, &tools, Some("k")).unwrap();
        let names: Vec<&str> = request.body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        for name in [
            "run_select",
            "inspect_or_search",
            "describe_object",
            "orient",
            "refresh_index",
            "explain_query",
            "app_state",
            "editor_get_sql",
            "editor_set_sql",
            "run_sql",
            "result_summary",
        ] {
            assert!(names.contains(&name), "{name} is missing from {names:?}");
        }
    }
}
