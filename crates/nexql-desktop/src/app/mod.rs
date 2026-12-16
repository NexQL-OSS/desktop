//! The workbench window: state, event handling and the root layout. Each area
//! of the screen lives in its own submodule.

mod agent_host;
mod agent_ui;
mod ai_chat;
mod ai_setup;
mod ai_thread;
mod ai_view;
mod bot_marks;
mod chat_links;
mod config_view;
mod connect;
mod connection_editor;
mod connection_form;
mod dashboard_view;
mod dba_view;
mod ddl_dialog;
mod erd_view;
mod explain_view;
mod explorer;
#[cfg(feature = "test-support")]
pub mod harness;
mod history_view;
mod layout;
mod maint_view;
mod notebook_view;
mod object_menu;
mod object_view;
mod persist;
mod psql_view;
mod query;
mod result_view;
mod schema_diff_view;
#[cfg(test)]
mod screenshots;
mod server_tree;
mod sessions_view;
mod settings_pages;
mod settings_view;
mod shell;
mod shortcuts_view;
mod table_copy;
mod table_tree;
#[cfg(test)]
mod tests;
mod toast;
mod ui;
mod update_ui;
mod vim_view;
mod viz_view;
mod welcome_view;
mod widgets;
mod workspace_view;

use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::{
    h_flex,
    input::{EditorState, InputEvent, InputState},
    table::{TableEvent, TableState},
    v_flex,
};
use gpui_kit::{
    Animation, AnimationExt as _, AppContext as _, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, Styled as _,
    Subscription, Window, div, ease_out_quint, prelude::FluentBuilder as _, px,
};
use nexql_conn::ConfigFile;
use nexql_desktop_engine::{
    ActiveQueryRegistry, CatalogColumn, DbObject, EditTarget, ForeignKeyEdge, QueryEvent,
    ServerEvent,
};
use nexql_hub::{ClientAllowlist, McpHubServer};
use nexql_planner::{ExplainPlan, WhatIfResult};
use nexql_policy::AccessMode;
use nexql_state::{HistoryEntry, SavedQuery, StateStore};
use nexql_theme::{ThemePalette, apply_palette_to_gpui, find_theme, load_custom_themes};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::commands::{Keymap, RunCommand};
use crate::completion::{SchemaIndex, SqlCompletion, SyntaxProblem, syntax_problem};
use crate::diagnostics::read_vm_rss_mb;
use crate::grid::{ResultGridDelegate, SpillConfig};
use crate::notebook::NotebookDocument;
use crate::profiles::{ConnectError, Opened};
use crate::psql::PsqlTerminal;
use crate::settings::Settings;
use crate::staging::StagingBuffer;

use connect::{ConnState, HostKeyPrompt, PassphrasePrompt};
use dba_view::DbaState;
use explorer::ObjectDetail;
pub use layout::PanelAlign;
use query::{QueryFailure, Running};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RailSection {
    Sql,
    Notebooks,
    Dashboard,
    Erd,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResultTab {
    Results,
    Explain,
    Object,
    History,
    Messages,
    Psql,
}

#[derive(Clone)]
struct QueryTab {
    id: Uuid,
    title: String,
    sql: String,
}

/// Everything the window needs from the outside world. Paths are passed in so
/// tests can run against temporary directories.
pub struct AppEnv {
    pub config_path: PathBuf,
    /// Holds `settings.json` and custom themes.
    pub config_dir: PathBuf,
    /// Holds exports, backups, notebooks and spill files.
    pub data_dir: PathBuf,
    pub runtime: Arc<Runtime>,
    pub state_store: Arc<StateStore>,
    pub hub: Option<Arc<McpHubServer>>,
    /// Why there is no MCP hub, when there is none.
    pub hub_note: String,
    pub allowlist: ClientAllowlist,
    pub settings: Settings,
    pub startup_messages: Vec<String>,
    pub smoke_mode: bool,
    pub startup_at: Instant,
    /// Features added by the build that started the app.
    pub extensions: crate::ext::Extensions,
}

pub(super) type CatalogSnapshot = (Vec<DbObject>, Vec<CatalogColumn>, Vec<ForeignKeyEdge>);

/// Results of background work, delivered to the window in order. `generation`
/// identifies the connection that produced them so late results are dropped.
enum UiEvent {
    Connected {
        generation: u64,
        opened: Box<Opened>,
    },
    ConnectFailed {
        generation: u64,
        error: ConnectError,
    },
    Server {
        generation: u64,
        event: ServerEvent,
    },
    Catalog {
        generation: u64,
        result: Result<CatalogSnapshot, String>,
    },
    ObjectDetail {
        generation: u64,
        oid: u32,
        detail: Box<ObjectDetail>,
    },
    Query {
        generation: u64,
        id: Uuid,
        event: QueryEvent,
    },
    QueryDone {
        generation: u64,
        id: Uuid,
        result: Result<(), QueryFailure>,
    },
    EditTarget {
        generation: u64,
        result_index: usize,
        sql: String,
        target: Result<EditTarget, String>,
    },
    EditsApplied {
        generation: u64,
        statements: Vec<String>,
        result: Result<u64, String>,
    },
    Dba {
        generation: u64,
        reply: dba_view::DbaReply,
    },
    Update(update_ui::UpdateEvent),
    /// The columns, indexes, constraints and triggers of a table opened in
    /// the explorer.
    TableParts {
        generation: u64,
        oid: u32,
        result: Box<Result<nexql_desktop_engine::TableInfo, String>>,
    },
    /// Roles or extensions, for the explorer.
    ServerList {
        generation: u64,
        list: server_tree::ServerList,
    },
    /// A script built in the background, for a new editor tab.
    OpenScript {
        generation: u64,
        title: String,
        sql: String,
    },
    ToolLog(String),
    ToolFinished,
    Copied(String),
    ConnectionSaved(Result<(String, bool), String>),
    ConnectionTestDone(Result<String, String>),
    /// The assistant wants the window to do something.
    AppCommand(nexql_ai::agent::AppRequest),
    ProfileTestDone {
        name: String,
        result: Result<String, String>,
    },
    /// From the assistant's running turn. `turn` drops late events from a
    /// chat that has since been cleared.
    Chat {
        turn: u64,
        event: ai_chat::ChatEvent,
    },
    WhatIfDone {
        generation: u64,
        result: Box<Result<WhatIfResult, String>>,
    },
    /// Which providers have a saved key.
    AiKeys(std::collections::BTreeMap<nexql_ai::AiProviderKind, crate::ai_keys::KeyHome>),
    AiKeySaved {
        kind: nexql_ai::AiProviderKind,
        result: Result<crate::ai_keys::KeyHome, String>,
    },
    AiModels {
        kind: nexql_ai::AiProviderKind,
        result: Result<Vec<String>, String>,
    },
    AiTest {
        kind: nexql_ai::AiProviderKind,
        result: Result<String, String>,
    },
}

/// What the cached result snapshot was taken from: the run, the active
/// set, how many sets and how many rows had arrived.
type SnapshotKey = (u64, usize, usize, usize);

pub struct NexqlDesktopApp {
    env: AppEnv,
    palette: ThemePalette,
    custom_themes: Vec<ThemePalette>,
    events: mpsc::UnboundedSender<UiEvent>,
    registry: ActiveQueryRegistry,

    config: ConfigFile,
    profile_names: Vec<String>,
    profile_groups: std::collections::BTreeMap<String, String>,
    active_profile: Option<String>,
    /// Another database of the active profile's server, when switched to one.
    database_override: Option<String>,
    conn: ConnState,
    /// Opens once the database being connected to is ready.
    pending_tool: Option<connect::DatabaseTool>,
    generation: u64,
    access_mode: AccessMode,
    access_ceiling: AccessMode,
    host_key_prompt: Option<HostKeyPrompt>,
    confirmed_fingerprints: Vec<String>,
    passphrase_prompt: Option<PassphrasePrompt>,
    /// SSH key passphrases typed this run, by profile. Memory only.
    ssh_passphrases: std::collections::HashMap<String, nexql_desktop_engine::SshPassphrase>,
    ssh_passphrase_input: Entity<InputState>,
    /// Latest Test result for each saved connection, by name.
    profile_tests: std::collections::HashMap<String, connection_form::ProfileTest>,

    running: Option<Running>,
    last_exec_ms: Option<u128>,
    last_error: Option<String>,
    /// What READ mode last refused, while it can still be run.
    blocked_run: Option<toast::BlockedRun>,
    toasts: Vec<toast::Toast>,
    toast_seq: u64,
    /// The shortcuts in force, by command id.
    keymap: Keymap,
    shortcuts: shortcuts_view::ShortcutsUi,
    shortcuts_input: Entity<InputState>,

    tabs: Vec<QueryTab>,
    active_tab: usize,
    editor: Entity<EditorState>,
    filter_input: Entity<InputState>,
    palette_input: Entity<InputState>,
    table: Entity<TableState<ResultGridDelegate>>,
    syntax: Option<SyntaxProblem>,
    statement_count: usize,

    active_rail: RailSection,
    active_result_tab: ResultTab,
    sidebar_open: bool,
    /// The results panel under the editor.
    panel_open: bool,
    /// The results panel fills the editor area.
    panel_maximized: bool,
    /// What the results panel spans.
    panel_align: layout::PanelAlign,
    ai_drawer_open: bool,
    palette_open: bool,
    palette_query: String,
    /// Highlighted row in the command palette.
    palette_selected: usize,
    palette_scroll: ScrollHandle,
    /// Sidebar sections the user folded away.
    collapsed_sections: BTreeSet<&'static str>,
    table_filter: String,

    schema_index: Rc<RefCell<SchemaIndex>>,
    catalog_loading: bool,
    expanded_schemas: BTreeSet<String>,
    table_tree: table_tree::TableTree,
    server_tree: server_tree::ServerTree,
    selected_object: Option<DbObject>,
    object_detail: Option<ObjectDetail>,
    saved_queries: Vec<SavedQuery>,

    explain_text: String,
    explain_plan: Option<ExplainPlan>,
    baseline_plan: Option<ExplainPlan>,
    explain_raw_mode: bool,
    erd_schema: Option<String>,
    erd_selected: Option<String>,
    messages: Vec<String>,
    history_rows: Vec<HistoryEntry>,
    history_ui: history_view::HistoryUi,
    history_focus: FocusHandle,
    object_focus: FocusHandle,

    edit_mode: bool,
    edit_target: Option<EditTarget>,
    edit_blocked: String,
    staging: StagingBuffer,
    staging_preview: Option<String>,
    selected_cell: Option<(usize, usize)>,
    cell_edit_input: Entity<InputState>,
    committing: bool,

    notebook: NotebookDocument,
    notebook_editor: Entity<EditorState>,
    /// Edits the active note cell; notes get no SQL colouring.
    notebook_md_editor: Entity<EditorState>,
    /// The whole notebook as one SQL text, in the plain view.
    notebook_text_editor: Entity<EditorState>,
    notebook_queue: VecDeque<Uuid>,
    notebook_ui: notebook_view::NotebookUi,
    notebook_focus: FocusHandle,
    /// How each result is looked at: the panel's (`None`) and each
    /// notebook cell's.
    result_views: std::collections::HashMap<Option<Uuid>, result_view::ResultViewState>,
    /// Filters the rows of the result whose filter box is open.
    result_filter_input: Entity<InputState>,
    result_filter_target: Option<Option<Uuid>>,
    /// Bumped whenever the results panel is cleared for a new run.
    results_gen: u64,
    result_snapshot: RefCell<Option<(SnapshotKey, Rc<crate::notebook::CellOutput>)>>,
    /// What the last finished run sent, for `INSERT` exports of its rows.
    last_sql: String,
    notebook_scroll: ScrollHandle,
    /// Vim modes for both editors, used with the `vim` keymap preset.
    vim: vim_view::VimStates,

    dba: DbaState,
    ai: ai_chat::AiDrawerState,
    /// The extension's agent panel, once opened. Replaces the built-in drawer.
    agent_panel: Option<std::rc::Rc<dyn crate::ext::AgentPanel>>,
    /// The open create/alter dialog, if any.
    ddl_dialog: Option<ddl_dialog::DdlDialog>,

    psql: Option<PsqlTerminal>,
    psql_focus: FocusHandle,
    psql_error: Option<String>,
    /// Identifies the loop redrawing the current terminal.
    psql_epoch: u64,

    conn_form: connection_form::ConnectionFormState,
    license_key_input: Entity<InputState>,
    device_id: String,
    account_tier: nexql_account::AccountTier,
    settings_note: String,
    settings_page: settings_view::SettingsPage,
    settings_form: settings_view::SettingsForm,
    ai_setup: ai_setup::AiSetup,

    /// What the assistant just did, shown briefly under the title bar.
    agent_note: Option<(String, Instant)>,
    bot_marks: bot_marks::BotMarks,
    /// Width of the window's right side that the chat takes, as last drawn.
    chat_inset: Rc<std::cell::Cell<gpui_kit::Pixels>>,
    update: update_ui::UpdateState,
    /// Release whose notification was closed with Later.
    update_dismissed: Option<String>,
    /// An assistant call waiting for the query it started to finish.
    agent_wait: Option<(
        Uuid,
        tokio::sync::oneshot::Sender<nexql_ai::agent::ToolResult>,
    )>,

    workspace_dirty: bool,
    /// Pane sizes in pixels; what the user last dragged them to.
    sidebar_w: f32,
    drawer_w: f32,
    results_h: f32,
    /// Layout as last written to disk.
    last_ui: persist::SavedUi,
    /// The window as it is now, and as last written to disk.
    window_now: Option<crate::window_state::SavedWindow>,
    last_window: Option<crate::window_state::SavedWindow>,
    smoke_scheduled: bool,
    _subs: Vec<Subscription>,
}

impl NexqlDesktopApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, env: AppEnv) -> Self {
        let mut messages = env.startup_messages.clone();

        let config = connect::load_config(&env.config_path, &mut messages);
        let profile_names = connect::sorted_profile_names(&config);
        let profile_groups = connect::load_profile_groups(&env.config_path, &profile_names);

        let custom_themes = load_custom_themes(&env.config_dir.join("themes"));
        let palette =
            shell::find_palette(&env.settings.theme, &custom_themes).unwrap_or_else(|| {
                messages.push(format!(
                    "Theme \"{}\" was not found; using the default.",
                    env.settings.theme
                ));
                ThemePalette::from(
                    find_theme(crate::settings::DEFAULT_THEME).expect("default theme is built in"),
                )
            });
        apply_palette_to_gpui(&palette, cx);

        let restored = persist::restore(&env.state_store);
        let tabs = persist::tabs_from(restored.as_ref());
        let active_tab = restored
            .as_ref()
            .map_or(0, |w| w.active_tab.min(tabs.len().saturating_sub(1)));
        let notebook = persist::notebook_from(restored.as_ref());
        let active_profile = restored
            .as_ref()
            .and_then(|w| w.profile.clone())
            .or_else(|| config.default_profile.clone())
            .filter(|p| config.profiles.contains_key(p))
            .or_else(|| profile_names.first().cloned());
        let sidebar_open = restored.as_ref().is_none_or(|w| w.sidebar_open);
        let ui = restored
            .as_ref()
            .map(|w| w.ui.clone())
            .unwrap_or_default()
            .clamped();
        let env_state_store = env.state_store.clone();
        let last_rail = ui.rail();
        let last_result_tab = ui.result_tab();

        let initial_sql = tabs
            .get(active_tab)
            .map(|t| t.sql.clone())
            .unwrap_or_default();
        let schema_index = Rc::new(RefCell::new(SchemaIndex::default()));
        let autocomplete = env.settings.autocomplete;
        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("sql")
                .default_value(initial_sql.clone());
            if autocomplete {
                state.lsp_mut().completion_provider = Some(Rc::new(SqlCompletion {
                    index: Rc::clone(&schema_index),
                }));
            }
            state
        });
        let notebook_sql = notebook
            .active_cell()
            .map(|c| c.cell.value.clone())
            .unwrap_or_default();
        let notebook_editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("sql")
                .default_value(notebook_sql);
            if autocomplete {
                state.lsp_mut().completion_provider = Some(Rc::new(SqlCompletion {
                    index: Rc::clone(&schema_index),
                }));
            }
            state
        });
        let notebook_md_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(false)
                .soft_wrap(true)
        });
        let notebook_text_editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx).language("sql");
            if autocomplete {
                state.lsp_mut().completion_provider = Some(Rc::new(SqlCompletion {
                    index: Rc::clone(&schema_index),
                }));
            }
            state
        });

        let mut input = |placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let filter_input = input("Filter objects...", cx);
        let shortcuts_input = input("Search commands or keys", cx);
        let result_filter_input = input("Filter rows", cx);
        let palette_input = input("Type > action, : theme, # connection, @ object", cx);
        let cell_edit_input = input("New value for the selected cell", cx);
        let ssh_passphrase_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("SSH key passphrase")
                .masked(true)
        });
        let license_key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("NXQL-XXXX-XXXX-XXXX or PGST-XXXX-XXXX-XXXX")
                .masked(true)
        });
        crate::kit::set_reduce_motion(env.settings.reduce_motion);
        let settings_form = settings_view::SettingsForm::new(&env.settings, window, cx);
        let device_id = nexql_account::load_or_create_device_id(&env.data_dir)
            .unwrap_or_else(|_| "ephemeral-device".to_string());
        let account_tier = nexql_account::AccountTier::Free;
        let dba = DbaState::new(window, cx, &env.data_dir);
        let ai = ai_chat::AiDrawerState::new(window, cx, env.settings.ai.monthly_budget_usd);
        let ai_prompt_input = ai.prompt_input.clone();
        let ai_setup = ai_setup::AiSetup::new(window, cx);

        let (keymap, _) = crate::settings::load_keymap(&env.config_dir.join("keymap.json"), |k| {
            crate::commands::is_stroke(k, cx)
        });

        let spill = SpillConfig {
            dir: env.data_dir.join("spill"),
            budget_bytes: env.settings.results_budget_bytes(),
        };
        let table = cx.new(|cx| {
            TableState::new(ResultGridDelegate::empty(&palette, spill), window, cx)
                .cell_selectable(true)
        });
        {
            let weak = cx.weak_entity();
            table.update(cx, |table, _| {
                table.delegate_mut().set_cell_menu(std::rc::Rc::new(
                    move |row, col, menu, _, cx| object_menu::cell_menu(&weak, row, col, menu, cx),
                ));
            });
        }

        let mut subs = vec![
            cx.observe_window_bounds(window, |this, window, _| {
                this.fit_psql(window);
                this.window_now = Some(crate::window_state::SavedWindow::from_bounds(
                    window.window_bounds(),
                ));
            }),
            cx.subscribe(&editor, |this, editor, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let sql = editor.read(cx).value().to_string();
                    if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                        tab.sql = sql.clone();
                    }
                    this.workspace_dirty = true;
                    this.check_syntax(&sql, cx);
                    cx.notify();
                }
            }),
            cx.subscribe(&notebook_editor, |this, editor, event, cx| {
                if matches!(event, InputEvent::Change)
                    && this.notebook.active_cell().is_some_and(|c| c.is_sql())
                {
                    let sql = editor.read(cx).value().to_string();
                    let active = this.notebook.active_cell;
                    this.notebook.update_cell_value(active, sql);
                    this.workspace_dirty = true;
                    cx.notify();
                }
            }),
            cx.subscribe(&notebook_md_editor, |this, editor, event, cx| {
                if matches!(event, InputEvent::Change)
                    && this.notebook.active_cell().is_some_and(|c| c.is_markdown())
                {
                    let text = editor.read(cx).value().to_string();
                    let active = this.notebook.active_cell;
                    this.notebook.update_cell_value(active, text);
                    this.workspace_dirty = true;
                    cx.notify();
                }
            }),
            cx.subscribe(&notebook_text_editor, |this, editor, event, cx| {
                if matches!(event, InputEvent::Change) && this.notebook_ui.text_view {
                    let text = editor.read(cx).value().to_string();
                    this.notebook.apply_text(&text);
                    this.workspace_dirty = true;
                    cx.notify();
                }
            }),
            cx.subscribe(&result_filter_input, |this, input, event, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(target) = this.result_filter_target
                {
                    let text = input.read(cx).value().to_string();
                    let view = this.result_views.entry(target).or_default();
                    view.filter = text;
                    view.shown = result_view::PAGE_ROWS;
                    cx.notify();
                }
            }),
            cx.subscribe(&shortcuts_input, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.shortcuts.reselect();
                    cx.notify();
                }
            }),
            cx.subscribe(&filter_input, |this, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.table_filter = input.read(cx).value().trim().to_ascii_lowercase();
                    cx.notify();
                }
            }),
            cx.subscribe_in(&palette_input, window, |this, input, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.confirm_palette(window, cx);
                } else if matches!(event, InputEvent::Change) {
                    this.palette_query = input.read(cx).value().to_string();
                    this.palette_selected = 0;
                    cx.notify();
                }
            }),
            cx.subscribe_in(&table, window, |this, _, event, window, cx| match event {
                TableEvent::SelectCell(row, col) => {
                    this.select_cell(*row, *col, false, window, cx);
                }
                TableEvent::DoubleClickedCell(row, col) => {
                    this.select_cell(*row, *col, true, window, cx);
                }
                _ => {}
            }),
            cx.subscribe_in(
                &ssh_passphrase_input,
                window,
                |this, _, event, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.submit_ssh_passphrase(window, cx);
                    }
                },
            ),
            cx.subscribe(&cell_edit_input, |this, _, event, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.stage_selected_cell(false, cx);
                }
            }),
            cx.subscribe_in(
                &ai_prompt_input,
                window,
                |this, _input, event, window, cx| match event {
                    // Enter picks from the pop-up when one is open, else
                    // sends. Shift+Enter is a new line.
                    InputEvent::PressEnter { shift: false, .. } => {
                        if !this.accept_popup(this.ai.popup_index, window, cx) {
                            this.submit_chat(window, cx);
                        }
                    }
                    other => ai_chat::composer_changed(this, other, cx),
                },
            ),
        ];

        // Runs before key bindings, so Vim sees Escape, Enter and every
        // character before the editor or the workbench does.
        let vim_target = cx.weak_entity();
        // Settings shows Save / Apply only once a field changes, so redraw on input.
        for input in settings_form
            .inputs()
            .into_iter()
            .chain([license_key_input.clone(), ai_setup.key_input.clone()])
        {
            subs.push(cx.subscribe(&input, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) && this.active_rail == RailSection::Settings
                {
                    cx.notify();
                }
            }));
        }
        let popup_target = cx.weak_entity();
        subs.push(cx.intercept_keystrokes(move |event, window, cx| {
            let taken = popup_target
                .update(cx, |app, cx| {
                    app.shortcuts_keystroke(&event.keystroke, window, cx)
                        // The rest of a chord belongs to the shortcut.
                        || (!window.has_pending_keystrokes()
                            && app.composer_keystroke(&event.keystroke, window, cx))
                })
                .unwrap_or(false);
            if taken {
                cx.stop_propagation();
            }
        }));
        subs.push(cx.intercept_keystrokes(move |event, window, cx| {
            // Notebook cell keys (Esc, Shift+Enter, Alt+Enter) come first, so
            // the editor does not take them as text.
            let consumed = vim_target
                .update(cx, |app, cx| {
                    !window.has_pending_keystrokes()
                        && (app.notebook_edit_keystroke(&event.keystroke, window, cx)
                            || app.vim_keystroke(&event.keystroke, window, cx))
                })
                .unwrap_or(false);
            if consumed {
                cx.stop_propagation();
            }
        }));

        let (events, mut event_rx) = mpsc::unbounded_channel();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = event_rx.recv().await {
                if this
                    .update_in(cx, |app, window, cx| app.handle_event(event, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let bounds = crate::window_state::SavedWindow::from_bounds(window.window_bounds());
            let _ = weak.update(cx, |app, _| {
                app.window_now = Some(bounds);
                app.note_ui_changes();
                app.save_workspace_now();
            });
            true
        });

        let history_rows = env.state_store.list_history(50).unwrap_or_default();
        let saved_queries = env.state_store.list_saved_queries().unwrap_or_default();
        let onboarding = !env.settings.onboarding_done;
        let smoke_mode = env.smoke_mode;
        messages.push(format!(
            "NexQL Desktop ready. Privacy mode: {:?}.",
            env.state_store.privacy()
        ));

        let mut app = Self {
            env,
            palette,
            custom_themes,
            events,
            registry: ActiveQueryRegistry::default(),
            config,
            profile_names,
            profile_groups,
            active_profile,
            database_override: None,
            conn: ConnState::Offline,
            pending_tool: None,
            generation: 0,
            access_mode: AccessMode::Read,
            access_ceiling: AccessMode::Read,
            host_key_prompt: None,
            confirmed_fingerprints: Vec::new(),
            passphrase_prompt: None,
            ssh_passphrases: std::collections::HashMap::new(),
            ssh_passphrase_input: ssh_passphrase_input.clone(),
            profile_tests: std::collections::HashMap::new(),
            running: None,
            last_exec_ms: None,
            last_error: None,
            blocked_run: None,
            toasts: Vec::new(),
            toast_seq: 0,
            keymap,
            shortcuts: Default::default(),
            shortcuts_input,
            tabs,
            active_tab,
            editor,
            filter_input,
            palette_input,
            table,
            syntax: None,
            statement_count: 0,
            active_rail: if onboarding {
                RailSection::Settings
            } else {
                last_rail
            },
            active_result_tab: last_result_tab,
            sidebar_open,
            panel_open: ui.panel_open,
            panel_maximized: ui.panel_maximized,
            panel_align: ui.panel_align(),
            ai_drawer_open: ui.ai_drawer_open,
            palette_open: false,
            palette_query: String::new(),
            palette_selected: 0,
            palette_scroll: ScrollHandle::new(),
            collapsed_sections: ui.collapsed_sections(),
            table_filter: String::new(),
            schema_index,
            catalog_loading: false,
            expanded_schemas: ui.expanded_schemas.iter().cloned().collect(),
            table_tree: Default::default(),
            server_tree: Default::default(),
            selected_object: None,
            object_detail: None,
            saved_queries,
            explain_text: "Explain a query to see its plan here.".into(),
            explain_plan: None,
            baseline_plan: None,
            explain_raw_mode: false,
            erd_schema: None,
            erd_selected: None,
            messages,
            history_rows,
            history_ui: Default::default(),
            history_focus: cx.focus_handle(),
            object_focus: cx.focus_handle(),
            edit_mode: false,
            edit_target: None,
            edit_blocked: "Run a query on one table to edit its rows.".into(),
            staging: StagingBuffer::default(),
            staging_preview: None,
            selected_cell: None,
            cell_edit_input,
            committing: false,
            notebook,
            notebook_editor,
            notebook_md_editor,
            notebook_text_editor,
            notebook_queue: VecDeque::new(),
            notebook_ui: notebook_view::NotebookUi::default(),
            result_views: Default::default(),
            result_filter_input,
            result_filter_target: None,
            results_gen: 0,
            result_snapshot: RefCell::new(None),
            last_sql: String::new(),
            notebook_focus: cx.focus_handle(),
            notebook_scroll: ScrollHandle::new(),
            vim: vim_view::VimStates::default(),
            dba,
            ai,
            agent_panel: None,
            ddl_dialog: None,
            psql: None,
            psql_focus: cx.focus_handle(),
            psql_error: None,
            psql_epoch: 0,
            conn_form: connection_form::ConnectionFormState::new(window, cx),
            license_key_input,
            device_id,
            account_tier,
            settings_note: String::new(),
            settings_page: ui.settings_page(),
            settings_form,
            ai_setup,
            agent_note: None,
            bot_marks: Default::default(),
            chat_inset: Default::default(),
            update: update_ui::UpdateState::Idle,
            update_dismissed: None,
            agent_wait: None,
            workspace_dirty: false,
            sidebar_w: ui.sidebar_w,
            drawer_w: ui.drawer_w,
            results_h: ui.results_h,
            last_ui: ui,
            window_now: Some(crate::window_state::SavedWindow::from_bounds(
                window.window_bounds(),
            )),
            last_window: crate::window_state::load(&env_state_store),
            smoke_scheduled: false,
            _subs: subs,
        };

        app.check_syntax(&initial_sql, cx);
        app.load_slash_commands();
        if !smoke_mode {
            let _ = nexql_account::BootGuard::confirm_boot_healthy(&app.env.data_dir);
            app.start_background_ticks(cx);
            app.start_update_checks(cx);
            app.scan_ai_keys(cx);
            app.start_dashboard_ticker(cx);
            if let Some(profile) = app.active_profile.clone() {
                app.connect_profile(&profile, cx);
            }
        }
        app
    }

    /// Saves open tabs periodically and notices new MCP clients.
    fn start_background_ticks(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut waiting_clients = 0;
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let alive = this.update(cx, |app, cx| {
                    app.note_ui_changes();
                    if app.workspace_dirty {
                        app.save_workspace_now();
                    }
                    let waiting = app.env.allowlist.pending().len();
                    if waiting != waiting_clients {
                        if waiting > waiting_clients {
                            app.log("An MCP client is waiting for approval. Open Settings.");
                        }
                        waiting_clients = waiting;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn handle_event(&mut self, event: UiEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            UiEvent::Connected { generation, opened } if generation == self.generation => {
                self.on_connected(*opened);
                self.open_pending_tool(window, cx);
            }
            UiEvent::ConnectFailed { generation, error } if generation == self.generation => {
                self.on_connect_failed(error);
            }
            UiEvent::Server { generation, event } if generation == self.generation => {
                self.on_server_event(event);
            }
            UiEvent::Catalog { generation, result } if generation == self.generation => {
                self.on_catalog(result);
            }
            UiEvent::ObjectDetail {
                generation,
                oid,
                detail,
            } if generation == self.generation => {
                if self.selected_object.as_ref().is_some_and(|o| o.oid == oid) {
                    self.object_detail = Some(*detail);
                }
            }
            UiEvent::Query {
                generation,
                id,
                event,
            } if generation == self.generation => self.on_query_event(id, event, cx),
            UiEvent::TableParts {
                generation,
                oid,
                result,
            } if generation == self.generation => {
                self.table_tree.parts.insert(oid, *result);
            }
            UiEvent::ServerList { generation, list } if generation == self.generation => {
                self.on_server_list(list)
            }
            UiEvent::OpenScript {
                generation,
                title,
                sql,
            } if generation == self.generation => self.open_script_tab(title, sql, window, cx),
            UiEvent::QueryDone {
                generation,
                id,
                result,
            } if generation == self.generation => {
                self.on_query_done(id, result, window, cx);
                self.finish_agent_wait(id, cx);
            }
            UiEvent::EditTarget {
                generation,
                result_index,
                sql,
                target,
            } if generation == self.generation => {
                self.on_edit_target(result_index, &sql, target, cx)
            }
            UiEvent::EditsApplied {
                generation,
                statements,
                result,
            } if generation == self.generation => self.on_edits_applied(statements, result, cx),
            UiEvent::Dba { generation, reply } if generation == self.generation => {
                self.on_dba_reply(reply);
            }
            UiEvent::Update(event) => self.on_update_event(event, cx),
            UiEvent::ToolLog(line) => self.dba.log(line),
            UiEvent::ToolFinished => self.dba.tool_running = false,
            UiEvent::Copied(message) => self.warn(message, cx),
            UiEvent::AppCommand(request) => self.run_app_command(request, window, cx),
            UiEvent::ConnectionSaved(result) => self.on_connection_saved(result, window, cx),
            UiEvent::ProfileTestDone { name, result } => {
                self.on_profile_test_done(name, result, cx)
            }
            UiEvent::ConnectionTestDone(result) => {
                self.on_connection_test_done(result);
                cx.notify();
            }
            UiEvent::Chat { turn, event } => self.on_chat_event(turn, event, cx),
            UiEvent::WhatIfDone { generation, result } if generation == self.generation => {
                self.on_what_if_done(*result, cx);
            }
            UiEvent::AiKeys(keys) => self.on_ai_keys(keys, cx),
            UiEvent::AiKeySaved { kind, result } => self.on_ai_key_saved(kind, result, window, cx),
            UiEvent::AiModels { kind, result } => self.on_ai_models(kind, result, cx),
            UiEvent::AiTest { kind, result } => self.on_ai_test(kind, result, cx),
            // From a connection that has since been replaced.
            _ => return,
        }
        cx.notify();
    }

    fn log(&mut self, message: impl Into<String>) {
        self.messages.push(message.into());
        if self.messages.len() > 500 {
            self.messages.drain(..100);
        }
    }

    /// Logs a message and brings the Messages tab forward.
    fn warn(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.log(message);
        self.show_result_tab(ResultTab::Messages);
        cx.notify();
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        self.workspace_dirty = true;
        cx.notify();
    }

    fn toggle_panel(&mut self, cx: &mut Context<Self>) {
        self.panel_open = !self.panel_open;
        if !self.panel_open {
            self.panel_maximized = false;
        }
        cx.notify();
    }

    /// Shows a result-panel tab, opening the panel if it was hidden.
    fn show_result_tab(&mut self, tab: ResultTab) {
        self.active_result_tab = tab;
        self.panel_open = true;
    }

    fn check_syntax(&mut self, sql: &str, cx: &mut Context<Self>) {
        self.syntax = syntax_problem(sql);
        self.statement_count = pg_query::split_with_scanner(sql).map_or(0, |s| s.len());
        let problem = self.syntax.clone();
        self.editor.update(cx, |editor, cx| {
            workspace_view::show_problem(editor, problem, cx)
        });
    }
}

impl Render for NexqlDesktopApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.env.smoke_mode && !self.smoke_scheduled {
            self.smoke_scheduled = true;
            let startup_at = self.env.startup_at;
            window.on_next_frame(move |_window, cx| {
                let elapsed_ms = startup_at.elapsed().as_millis();
                let rss_mb = read_vm_rss_mb().unwrap_or(0.0);
                println!("first_frame_ms={elapsed_ms} vm_rss_mb={rss_mb:.2}");
                cx.quit();
            });
        }

        self.sync_bot_marks();
        self.glide_chat(window);
        // Settings is a page of its own: the agent drawer steps aside and
        // comes back, at its saved width, when Settings closes.
        let show_drawer = self.chat_visible();
        if !show_drawer {
            self.chat_inset.set(px(0.));
        }
        let center = match self.active_rail {
            RailSection::Settings => self.render_settings(cx).into_any_element(),
            _ => self.render_center(cx).into_any_element(),
        };
        let rail_no = self.active_rail as usize;
        let page = bot_marks::BotSurface::Page(self.active_rail);
        let center = div()
            .size_full()
            .relative()
            .child(self.floating(center))
            .capture_any_mouse_down(cx.listener(move |this, _, _, cx| {
                this.use_bot_surface(page, cx);
            }))
            .children(self.bot_ring(page, crate::kit::CARD_RADIUS).map(|ring| {
                div().absolute().inset(px(3.)).child(ring).child(
                    h_flex()
                        .absolute()
                        .bottom_3()
                        .w_full()
                        .justify_center()
                        .children(self.bot_tag(page).map(|tag| {
                            // Solid, since it floats over the page.
                            div()
                                .rounded(px(10.))
                                .bg(self.c(self.palette.bg2))
                                .shadow_md()
                                .child(tag)
                        })),
                )
            }));
        let center = center.with_animation(
            ("rail-transition", rail_no),
            Animation::new(std::time::Duration::from_millis(crate::kit::TRANSITION_MS))
                .with_easing(ease_out_quint()),
            |el, t| {
                if crate::kit::reduce_motion() {
                    el
                } else {
                    el.opacity(0.35 + 0.65 * t)
                }
            },
        );
        let drawer = show_drawer.then(|| {
            let drawer = match self.ensure_agent_panel(window, cx) {
                Some(panel) => panel.view().into_any_element(),
                None => self.render_ai_drawer(cx).into_any_element(),
            };
            self.floating(drawer)
                .child(self.measure_chat(cx))
                .into_any_element()
        });
        let workspace = self.render_workspace(center.into_any_element(), drawer, cx);
        let corner: Vec<gpui_kit::AnyElement> = self
            .render_update_card(cx)
            .map(|card| card.into_any_element())
            .into_iter()
            .chain(self.render_toasts(cx))
            .collect();

        v_flex()
            .id("nexql-workspace-root")
            .key_context("NexqlWorkspace")
            .on_action(cx.listener(|this, command: &RunCommand, window, cx| {
                this.run_command(command.id, window, cx);
            }))
            .size_full()
            .relative()
            .bg(self.c(self.palette.bg1))
            .text_color(self.c(self.palette.fg0))
            .text_size(px(13.))
            .child(self.render_top_bar(cx))
            .child(div().flex_1().min_h_0().child(workspace))
            .child(self.render_status_bar(cx))
            .when(self.ddl_dialog.is_some(), |el| {
                el.child(self.render_ddl_dialog(cx))
            })
            .when(self.conn_form.open, |el| {
                el.child(self.render_connection_editor(cx))
            })
            .when(self.palette_open, |el| {
                el.child(self.render_palette_overlay(cx))
            })
            .when(self.shortcuts.open, |el| {
                el.child(self.render_shortcuts(cx))
            })
            .children(self.render_agent_note())
            .when(!corner.is_empty(), |el| {
                el.child(
                    v_flex()
                        .absolute()
                        .bottom(px(36.))
                        // Beside the chat, not over its composer.
                        .right(self.chat_inset.get() + px(16.))
                        .w(px(460.))
                        .gap_2()
                        .children(corner),
                )
            })
    }
}
