//! The workbench window: state, event handling and the root layout. Each area
//! of the screen lives in its own submodule.

mod agent_host;
mod agent_ui;
mod ai_chat;
mod ai_setup;
mod ai_thread;
mod ai_view;
mod appearance;
mod backup_view;
mod bot_marks;
mod changelog_view;
mod chat_links;
mod chat_sql;
mod columns_ui;
mod config_view;
mod conn_bar;
mod conn_workspace;
mod connect;
mod connection_editor;
mod connection_form;
mod control;
mod cron_view;
mod dashboard_view;
mod data_compare_view;
mod data_search_view;
mod database_folds;
mod dba_view;
mod ddl_dialog;
mod ddl_more_dialog;
mod dep_trail;
mod drag_drop;
mod dry_run_view;
mod editor_keys;
mod erd_view;
mod explain_view;
mod explorer;
mod exports_view;
mod find_bar;
mod focus_areas;
mod grid_filter_bar;
#[cfg(feature = "test-support")]
pub mod harness;
mod health_view;
mod history_view;
mod key_nav;
mod layout;
mod lock_forecast_view;
mod maint_view;
mod named;
mod notebook_view;
mod notifications_view;
mod notify;
mod object_menu;
mod object_view;
mod onboarding_view;
mod params_prompt;
mod persist;
mod pins;
mod psql_view;
mod query;
mod quit_guard;
mod result_pane;
mod result_view;
mod reveal;
mod row_edit;
mod run_guard;
mod schema_diff_view;
#[cfg(test)]
mod screenshots;
mod search_view;
mod server_log_view;
mod server_tree;
mod sessions_view;
mod settings_pages;
mod settings_view;
mod shell;
mod shortcuts_view;
mod snippets_ui;
mod table_copy;
mod table_tree;
#[cfg(test)]
mod tests;
mod toast;
mod transfer_view;
mod ui;
mod update_ui;
mod value_panel;
mod vim_view;
mod viz_view;
mod watch;
mod welcome_view;
mod widgets;
mod windows;
mod workspace_view;

pub(crate) use control::{ControlBackend, ControlCall, ControlClient};
pub(crate) use windows::{serve_control, serve_files, window_options};

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::{
    h_flex,
    input::{EditorState, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{
    Animation, AnimationExt as _, AppContext as _, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, Styled as _,
    Subscription, Window, div, ease_out_quint, prelude::FluentBuilder as _, px,
};
use nexql_conn::ConfigFile;
use nexql_desktop_engine::{
    ActiveQueryRegistry, CatalogColumn, DbObject, EditTarget, ForeignKeyEdge, QueryEvent,
    ServerEvent,
};
use nexql_hub::{ClientAllowlist, McpHubServer};
use nexql_planner::WhatIfResult;
use nexql_state::{HistoryEntry, SavedQuery, StateStore};
use nexql_theme::{ThemePalette, apply_palette_to_gpui, find_theme, load_custom_themes};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::commands::{Keymap, RunCommand};
use crate::completion::{SyntaxProblem, syntax_problem};
use crate::diagnostics::read_vm_rss_mb;
use crate::grid::SpillConfig;
use crate::notebook::NotebookDocument;
use crate::profiles::{ConnectError, Opened};
use crate::settings::Settings;

use conn_workspace::{Workspace, WorkspaceId, WorkspaceKey};
use dba_view::DbaState;
use explorer::ObjectDetail;
pub use layout::PanelAlign;
use query::QueryFailure;
use result_pane::{PaneKey, ResultPane};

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
    Exports,
}

#[derive(Clone)]
struct QueryTab {
    id: Uuid,
    title: String,
    sql: String,
    /// The connection it runs on. `None` until there is one to take.
    conn: Option<WorkspaceKey>,
    /// The file on disk it was opened from, which saving writes back to.
    file: Option<crate::open_files::SqlFile>,
    /// Result columns hidden, pinned or moved here.
    columns: Option<crate::column_layout::SavedColumns>,
    /// Higher for the tab chosen more recently.
    used: u64,
}

/// Everything the window needs from the outside world. Paths are passed in so
/// tests can run against temporary directories.
#[derive(Clone)]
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

/// Results of background work, delivered to the window in order. `workspace`
/// identifies the connection attempt that produced them: they go to its
/// workspace, and are dropped once that connection was replaced.
enum UiEvent {
    /// A server was read for search.
    SearchIndexed,
    Connected {
        workspace: WorkspaceId,
        opened: Box<Opened>,
    },
    ConnectFailed {
        workspace: WorkspaceId,
        error: ConnectError,
    },
    Server {
        workspace: WorkspaceId,
        event: ServerEvent,
    },
    Catalog {
        workspace: WorkspaceId,
        result: Result<CatalogSnapshot, String>,
    },
    ObjectDetail {
        workspace: WorkspaceId,
        oid: u32,
        detail: Box<ObjectDetail>,
    },
    /// Index, constraint, trigger and policy names, ahead of the catalog they
    /// go with.
    CatalogParts {
        workspace: WorkspaceId,
        parts: Vec<nexql_desktop_engine::CatalogPart>,
    },
    /// The names of everything else an answer can link to.
    CatalogNames {
        workspace: WorkspaceId,
        names: Vec<nexql_desktop_engine::CatalogName>,
    },
    /// A revealed object turned out to be dropped or renamed.
    ObjectGone {
        workspace: WorkspaceId,
        oid: u32,
    },
    Query {
        workspace: WorkspaceId,
        id: Uuid,
        event: QueryEvent,
    },
    QueryDone {
        workspace: WorkspaceId,
        id: Uuid,
        result: Result<(), QueryFailure>,
    },
    /// How many rows a statement without a condition would change.
    RowEstimates {
        workspace: WorkspaceId,
        id: Uuid,
        estimates: Vec<Option<i64>>,
    },
    /// What the server says about the tables a schema change would lock.
    LockFacts {
        workspace: WorkspaceId,
        id: Uuid,
        result: Result<Vec<lock_forecast_view::Facts>, String>,
    },
    DryRunDone {
        workspace: WorkspaceId,
        id: Uuid,
        result: Result<nexql_desktop_engine::DryRun, String>,
    },
    EditTarget {
        workspace: WorkspaceId,
        pane: PaneKey,
        results_gen: u64,
        result_index: usize,
        sql: String,
        target: Result<EditTarget, String>,
    },
    /// The foreign keys of the tables behind a result.
    KeyLinks {
        workspace: WorkspaceId,
        request: key_nav::LinkRequest,
        found: key_nav::ResultLinks,
    },
    EditsApplied {
        workspace: WorkspaceId,
        pane: PaneKey,
        results_gen: u64,
        statements: Vec<String>,
        result: Result<u64, String>,
    },
    /// From the listening connection numbered `generation`.
    Notify {
        workspace: WorkspaceId,
        generation: u64,
        event: notifications_view::NotifyEvent,
    },
    Dba {
        workspace: WorkspaceId,
        reply: dba_view::DbaReply,
    },
    /// The columns, indexes, constraints and triggers of a table opened in
    /// the explorer.
    TableParts {
        workspace: WorkspaceId,
        oid: u32,
        result: Box<Result<nexql_desktop_engine::TableInfo, String>>,
    },
    /// Roles or extensions, for the explorer.
    ServerList {
        workspace: WorkspaceId,
        list: server_tree::ServerList,
    },
    /// A script built in the background, for a new editor tab.
    OpenScript {
        workspace: WorkspaceId,
        title: String,
        sql: String,
    },
    ToolLog {
        workspace: WorkspaceId,
        line: String,
    },
    ToolFinished {
        workspace: WorkspaceId,
        done: notify::Finished,
    },
    Copied(String),
    /// The answer to a history search, dropped when a newer search exists.
    HistorySearch {
        generation: u64,
        rows: Vec<HistoryEntry>,
    },
    ConnectionSaved(Result<(String, bool), String>),
    ConnectionTestDone(Result<String, String>),
    /// The assistant wants the window to do something.
    AppCommand(nexql_ai::agent::AppRequest),
    /// The same from an agent CLI that this window started.
    Control(control::ControlCall),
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
        workspace: WorkspaceId,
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
    /// Progress of the NexQL AI sign-in.
    NexqlAi(ai_setup::NexqlAiEvent),
}

impl UiEvent {
    /// The workspace the event belongs to; `None` for the window as a whole.
    fn workspace(&self) -> Option<WorkspaceId> {
        match self {
            Self::Connected { workspace, .. }
            | Self::ConnectFailed { workspace, .. }
            | Self::Server { workspace, .. }
            | Self::Catalog { workspace, .. }
            | Self::ObjectDetail { workspace, .. }
            | Self::ObjectGone { workspace, .. }
            | Self::CatalogParts { workspace, .. }
            | Self::CatalogNames { workspace, .. }
            | Self::Query { workspace, .. }
            | Self::QueryDone { workspace, .. }
            | Self::RowEstimates { workspace, .. }
            | Self::LockFacts { workspace, .. }
            | Self::DryRunDone { workspace, .. }
            | Self::EditTarget { workspace, .. }
            | Self::KeyLinks { workspace, .. }
            | Self::EditsApplied { workspace, .. }
            | Self::Dba { workspace, .. }
            | Self::Notify { workspace, .. }
            | Self::TableParts { workspace, .. }
            | Self::ServerList { workspace, .. }
            | Self::OpenScript { workspace, .. }
            | Self::WhatIfDone { workspace, .. }
            | Self::ToolLog { workspace, .. }
            | Self::ToolFinished { workspace, .. } => Some(*workspace),
            Self::Copied(_)
            | Self::HistorySearch { .. }
            | Self::ConnectionSaved(_)
            | Self::ConnectionTestDone(_)
            | Self::AppCommand(_)
            | Self::Control(_)
            | Self::ProfileTestDone { .. }
            | Self::Chat { .. }
            | Self::AiKeys(_)
            | Self::AiKeySaved { .. }
            | Self::AiModels { .. }
            | Self::NexqlAi(_)
            | Self::SearchIndexed
            | Self::AiTest { .. } => None,
        }
    }
}

/// What the cached result snapshot was taken from: the run, the active
/// set, how many sets and how many rows had arrived.
type SnapshotKey = (u64, usize, usize, usize);

pub struct NexqlDesktopApp {
    env: AppEnv,
    palette: ThemePalette,
    /// The system asks for dark windows.
    system_dark: bool,
    custom_themes: Vec<ThemePalette>,
    /// The fonts to choose from, and the theme's own.
    fonts: appearance::Fonts,
    events: mpsc::UnboundedSender<UiEvent>,
    registry: ActiveQueryRegistry,

    config: ConfigFile,
    profile_names: Vec<String>,
    profile_groups: std::collections::BTreeMap<String, String>,
    /// The connection and database the window shows.
    ws: Workspace,
    /// Other open ones. Events still reach them.
    parked: HashMap<WorkspaceKey, Workspace>,
    last_workspace_id: WorkspaceId,
    /// Set while a handler runs for a parked workspace.
    background: bool,
    /// Set while a handler runs for a hidden result pane.
    pane_hidden: bool,
    /// Results that are not on screen are being moved to disk.
    spilling: bool,
    /// The number of the last run, for `ResultPane::results_gen`.
    last_results_gen: u64,
    /// The connection the notebook runs on.
    notebook_conn: Option<WorkspaceKey>,
    /// Counts tab choices, for `QueryTab::used`.
    tab_seq: u64,
    /// The page as last drawn, to notice a change.
    shown_rail: RailSection,
    /// The connection the assistant believes it is working on.
    agent_target: std::cell::RefCell<Option<WorkspaceKey>>,
    /// Every connection the extension's agent panel was given tools for: what
    /// its proposals may have been made on.
    panel_targets: std::cell::RefCell<std::collections::BTreeSet<WorkspaceKey>>,
    /// Profile environments (`production`, ...), for connection colours.
    profile_envs: std::collections::BTreeMap<String, String>,
    confirmed_fingerprints: Vec<String>,
    /// SSH key passphrases typed this run, by profile. Memory only.
    ssh_passphrases: std::collections::HashMap<String, nexql_desktop_engine::SshPassphrase>,
    ssh_passphrase_input: Entity<InputState>,
    /// Latest Test result for each saved connection, by name.
    profile_tests: std::collections::HashMap<String, connection_form::ProfileTest>,

    /// Local server discovery and the demo database on the welcome page.
    onboarding: onboarding_view::Onboarding,
    toasts: Vec<toast::Toast>,
    toast_seq: u64,
    /// The shortcuts in force, by command id.
    keymap: Keymap,
    shortcuts: shortcuts_view::ShortcutsUi,
    shortcuts_input: Entity<InputState>,

    tabs: Vec<QueryTab>,
    closed_tabs: Vec<QueryTab>,
    renaming_tab: Option<usize>,
    tab_rename_input: Entity<InputState>,
    selection_history: Vec<std::ops::Range<usize>>,
    preview_origin: Option<ThemePalette>,
    changelog_open: bool,
    changelog_version: Option<String>,
    changelog_category: crate::changelog::CategoryFilter,
    changelog_search_input: Entity<InputState>,
    changelog_scroll: ScrollHandle,
    active_tab: usize,
    editor: Entity<EditorState>,
    /// Find and replace over the SQL or notebook editor; made on first use.
    find: Option<find_bar::FindBar>,
    filter_input: Entity<InputState>,
    palette_input: Entity<InputState>,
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
    sidebar_scroll: ScrollHandle,
    pins: pins::Pins,
    /// Databases unfolded in the explorer, by `profile/database`.
    unfolded_dbs: std::collections::HashSet<String>,
    /// Open connections folded away in the explorer.
    folded_conns: std::collections::HashSet<String>,
    /// Connection folders (`prod/eu`) folded away in the explorer.
    folded_folders: std::collections::HashSet<String>,
    /// Trees of the other open databases, built for the explorer being drawn.
    other_trees: std::cell::RefCell<std::collections::HashMap<String, gpui_kit::AnyElement>>,
    /// The same for what hangs off the other open connections.
    other_connections: std::cell::RefCell<std::collections::HashMap<String, gpui_kit::AnyElement>>,
    /// Saved catalogs, read when a search starts.
    search_cache: std::cell::RefCell<Option<Vec<crate::search::Catalog>>>,
    /// Servers already read for search, and whether they were connected then.
    search_indexed: std::cell::RefCell<std::collections::HashSet<(String, bool)>>,
    /// The explorer row to scroll into view once it is drawn.
    reveal_row: Rc<Cell<Option<u32>>>,
    /// Set until the explorer has scrolled to a focused named row.
    reveal_named: Rc<Cell<bool>>,
    /// A chat link waiting for its connection's schema.
    pending_reveal: Option<chat_links::ObjectRef>,
    /// The waiting link was followed from the bot's chat.
    pending_by_bot: bool,
    /// A link from outside that waits for a yes before it connects.
    asked_link: Option<(conn_workspace::WorkspaceKey, chat_links::ObjectRef)>,
    /// The part row the explorer still has to scroll to.
    reveal_part: Rc<std::cell::RefCell<Option<chat_links::Part>>>,
    /// Sidebar sections the user folded away.
    collapsed_sections: BTreeSet<&'static str>,
    table_filter: String,

    saved_queries: Vec<SavedQuery>,
    snippets: std::rc::Rc<std::cell::RefCell<Vec<crate::snippets::Snippet>>>,
    snippets_offered: crate::completion::OfferedSnippets,
    snippet_session: Option<snippets_ui::SnippetSession>,
    word_prompt: Option<snippets_ui::WordPrompt>,

    explain_raw_mode: bool,
    exports: exports_view::ExportsUi,
    messages: Vec<String>,
    /// What a screen reader says next.
    announcements: [String; 3],
    next_announcement: usize,
    /// Error-jump metadata parallel to `messages` (`None` for non-positioned lines).
    message_marks: Vec<Option<params_prompt::ErrorMark>>,
    /// Last parameter values used in each SQL tab. Memory only; never persisted.
    tab_params: HashMap<Uuid, crate::sql_params::Values>,
    /// Open parameter prompt modal, if any.
    params_prompt: Option<params_prompt::ParamsPrompt>,
    /// Active server error mark shown in the SQL editor, cleared on edit or run.
    query_error: Option<params_prompt::ErrorMark>,
    history_rows: Vec<HistoryEntry>,
    history_ui: history_view::HistoryUi,
    history_search_input: Entity<InputState>,
    history_focus: FocusHandle,
    object_focus: FocusHandle,
    /// The query that is run again every few seconds, if any.
    watch: Option<watch::Watch>,
    watch_gen: u64,
    watch_last_secs: u64,
    run_ticker_epoch: u64,

    cell_edit_input: Entity<InputState>,

    notebook: NotebookDocument,
    notebook_editor: Entity<EditorState>,
    /// Edits the active note cell; notes get no SQL colouring.
    notebook_md_editor: Entity<EditorState>,
    /// The whole notebook as one SQL text, in the plain view.
    notebook_text_editor: Entity<EditorState>,
    notebook_ui: notebook_view::NotebookUi,
    notebook_focus: FocusHandle,
    /// Holds focus when nothing on screen has it, so shortcuts still work.
    workspace_focus: FocusHandle,
    focus_areas: focus_areas::FocusAreas,
    /// Filters the rows of the result whose filter box is open.
    result_filter_input: Entity<InputState>,
    /// The WHERE clause box for the results: re-runs the query with it.
    where_clause_input: Entity<InputState>,
    notebook_scroll: ScrollHandle,
    /// Vim modes for both editors, used with the `vim` keymap preset.
    vim: vim_view::VimStates,

    ai: ai_chat::AiDrawerState,
    /// The extension's agent panel, once opened. Replaces the built-in drawer.
    agent_panel: Option<std::rc::Rc<dyn crate::ext::AgentPanel>>,
    /// The open create/alter dialog, if any.
    ddl_dialog: Option<ddl_dialog::DdlDialog>,
    /// Set while quitting waits for an answer about unfinished work.
    quit_prompt: Option<quit_guard::QuitKind>,

    psql_focus: FocusHandle,
    /// Identifies the loop redrawing the current terminal.
    psql_epoch: u64,

    conn_form: connection_form::ConnectionFormState,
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
    /// Agent calls waiting for the query they started to finish.
    agent_waits: Vec<(
        Uuid,
        tokio::sync::oneshot::Sender<nexql_ai::agent::ToolResult>,
    )>,
    /// What an agent outside the app wants to do, until the person answers.
    control_ask: Option<control::ControlAsk>,

    workspace_dirty: bool,
    /// Pane sizes in pixels; what the user last dragged them to.
    sidebar_w: f32,
    drawer_w: f32,
    results_h: f32,
    saved_h: f32,
    /// Layout as last written to disk.
    last_ui: persist::SavedUi,
    /// The window as it is now, and as last written to disk.
    window_now: Option<crate::window_state::SavedWindow>,
    last_window: Option<crate::window_state::SavedWindow>,
    smoke_scheduled: bool,
    /// This window's number; publishing names it.
    seq: u64,
    /// Carries shared changes to the other windows.
    bus: mpsc::UnboundedSender<windows::Message>,
    /// The first window: the only one whose tabs, layout and position are
    /// saved and restored.
    primary: bool,
    /// Whether this is a Mac, which decides the modifier of shortcuts. A
    /// field so that tests elsewhere can act as one.
    mac: bool,
    /// Names this window's entries in the saved queries; see
    /// `keep_unsaved_text`.
    recovery_id: Uuid,
    /// The text those entries hold.
    kept_text: std::collections::HashMap<Uuid, String>,
    _subs: Vec<Subscription>,
}

impl NexqlDesktopApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, env: AppEnv) -> Self {
        Self::build(window, cx, env, None)
    }

    /// The first window when `inherit` is `None`, else one opened from another.
    fn build(
        window: &mut Window,
        cx: &mut Context<Self>,
        env: AppEnv,
        inherit: Option<windows::Inherit>,
    ) -> Self {
        let primary = inherit.is_none();
        let mut messages = env.startup_messages.clone();

        let config = connect::load_config(&env.config_path, &mut messages);
        let profile_names = connect::sorted_profile_names(&config);
        let profile_groups = connect::load_profile_groups(&env.config_path, &profile_names);

        let custom_themes = load_custom_themes(&env.config_dir.join("themes"));
        let system_dark = is_dark(window.appearance());
        let wanted = env.settings.theme_for(system_dark);
        let palette = shell::find_palette(wanted, &custom_themes).unwrap_or_else(|| {
            messages.push(format!(
                "Theme \"{wanted}\" was not found; using the default."
            ));
            ThemePalette::from(
                find_theme(crate::settings::DEFAULT_THEME).expect("default theme is built in"),
            )
        });
        // Before anything is measured or laid out.
        let fonts = windows::fonts(cx);
        let (seq, bus) = windows::register(window.window_handle(), cx.weak_entity(), &fonts, cx);
        appearance::set_scale(&env.settings);
        apply_palette_to_gpui(&palette, cx);

        let restored = primary
            .then(|| persist::restore(&env.state_store))
            .flatten();
        let mut tabs = if primary {
            persist::tabs_from(restored.as_ref())
        } else {
            vec![QueryTab {
                id: Uuid::new_v4(),
                title: "query_1.sql".into(),
                sql: String::new(),
                conn: None,
                file: None,
                columns: None,
                used: 0,
            }]
        };
        let active_tab = restored
            .as_ref()
            .map_or(0, |w| w.active_tab.min(tabs.len().saturating_sub(1)));
        let notebook = persist::notebook_from(restored.as_ref());
        let inherited_key = inherit.as_ref().and_then(|i| i.key.clone());
        let active_profile = inherited_key
            .as_ref()
            .and_then(|k| k.profile.clone())
            .or_else(|| restored.as_ref().and_then(|w| w.profile.clone()))
            .or_else(|| config.default_profile.clone())
            .filter(|p| config.profiles.contains_key(p))
            .or_else(|| profile_names.first().cloned());
        // Tabs saved before they had a connection ran on the startup one.
        let startup_key = WorkspaceKey {
            profile: active_profile.clone(),
            database: inherited_key
                .filter(|k| k.profile == active_profile)
                .and_then(|k| k.database),
        };
        if active_profile.is_some() {
            for tab in tabs.iter_mut().filter(|t| t.conn.is_none()) {
                tab.conn = Some(startup_key.clone());
            }
        }
        let notebook_conn = restored
            .as_ref()
            .and_then(|w| w.notebook_conn.clone())
            .or_else(|| active_profile.is_some().then(|| startup_key.clone()));
        // Start on the open tab's connection, while its profile exists.
        let first_key = tabs
            .get(active_tab)
            .and_then(|t| t.conn.clone())
            .filter(|k| {
                k.profile
                    .as_ref()
                    .is_some_and(|p| config.profiles.contains_key(p))
            })
            .unwrap_or(startup_key);
        let profile_envs = connect::load_profile_envs(&env.config_path, &profile_names);
        let sidebar_open = inherit.as_ref().map_or_else(
            || restored.as_ref().is_none_or(|w| w.sidebar_open),
            |i| i.sidebar_open,
        );
        let ui = inherit
            .as_ref()
            .map(|i| i.ui.clone())
            .or_else(|| restored.as_ref().map(|w| w.ui.clone()))
            .unwrap_or_default()
            .clamped();
        let env_state_store = env.state_store.clone();
        let collapsed = ui.collapsed_sections();
        let last_rail = ui.rail();
        let last_result_tab = ui.result_tab();

        let initial_sql = tabs
            .get(active_tab)
            .map(|t| t.sql.clone())
            .unwrap_or_default();
        let last_workspace_id = WorkspaceId::default();
        let dba = DbaState::new(window, cx, &env.data_dir);
        let spill = SpillConfig {
            dir: env.data_dir.join("spill"),
            budget_bytes: env.settings.results_budget_bytes(),
        };
        let pane = ResultPane::new(&palette, spill.clone(), window, cx);
        // Every page but the notebooks shows the results of the open tab.
        let initial_key = tabs
            .get(active_tab)
            .map(|tab| PaneKey::Tab(tab.id))
            .unwrap_or(PaneKey::Shared);
        let mut ws = Workspace::new(last_workspace_id, first_key.profile, dba, pane, initial_key);
        if initial_key != PaneKey::Shared {
            let shared = ResultPane::new(&palette, spill, window, cx);
            ws.hidden_panes.insert(PaneKey::Shared, shared);
        }
        ws.database_override = first_key.database.clone();
        ws.load_explorer_prefs(&env.state_store);
        ws.database_override = first_key.database;
        ws.expanded_schemas = ui.expanded_schemas.iter().cloned().collect();
        ws.collapsed_sections = collapsed
            .iter()
            .copied()
            .filter(|k| *k != "sec-saved")
            .collect();
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .searchable(false)
                .default_value(initial_sql.clone())
        });
        let notebook_sql = notebook
            .active_cell()
            .map(|c| c.cell.value.clone())
            .unwrap_or_default();
        let notebook_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .searchable(false)
                .default_value(notebook_sql)
        });
        let notebook_md_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(false)
                .searchable(false)
                .soft_wrap(true)
        });
        let notebook_text_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .searchable(false)
        });

        let mut input = |placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let filter_input = input("Filter objects, or tag:prod", cx);
        let tab_rename_input = input("Tab name", cx);
        let changelog_search_input = input("Search releases, features, shortcuts…", cx);
        let history_search_input = input("Search history", cx);
        let shortcuts_input = input("Search commands or keys", cx);
        let result_filter_input = input("Filter rows", cx);
        let where_clause_input =
            input(r"Filter rows by WHERE ... (e.g. `id > 5`), press Enter", cx);
        let palette_input = input("Type > action, : theme, # connection, @ object", cx);
        let cell_edit_input = input("New value for the selected cell", cx);
        let ssh_passphrase_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("SSH key passphrase")
                .masked(true)
        });
        crate::kit::set_reduce_motion(env.settings.reduce_motion);
        let settings_form = settings_view::SettingsForm::new(&env.settings, window, cx);
        let ai = ai_chat::AiDrawerState::new(window, cx, env.settings.ai.monthly_budget_usd);
        let ai_prompt_input = ai.prompt_input.clone();
        let ai_setup = ai_setup::AiSetup::new(window, cx);

        let mac = cfg!(target_os = "macos");
        let (keymap, _) = crate::settings::load_keymap(
            &env.config_dir.join("keymap.json"),
            env.settings.key_set_on(mac),
            |k| crate::commands::is_stroke(k, cx),
        );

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
                    let tab = this.tabs.get_mut(this.active_tab).map(|tab| {
                        tab.sql = sql.clone();
                        tab.id
                    });
                    if let Some(tab) = tab {
                        this.watch_text_changed(tab, &sql, cx);
                    }
                    this.query_error = None;
                    this.workspace_dirty = true;
                    // Completion needs it.
                    this.want_schema();
                    this.check_syntax(&sql, cx);
                    this.follow_snippet(&editor, cx);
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
                    this.want_schema();
                    this.follow_snippet(&editor, cx);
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
                    this.want_schema();
                    cx.notify();
                }
            }),
            cx.subscribe(&result_filter_input, |this, input, event, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(target) = this.ws.result_filter_target
                {
                    let text = input.read(cx).value().to_string();
                    let view = match target {
                        None => &mut this.ws.pane.result_view,
                        Some(_) => this.ws.result_views.entry(target).or_default(),
                    };
                    view.filter = text;
                    view.shown = result_view::PAGE_ROWS;
                    cx.notify();
                }
            }),
            cx.subscribe(&where_clause_input, |this, input, event, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let text = input.read(cx).value().trim().to_string();
                    if !text.is_empty() {
                        this.apply_result_where(text, cx);
                    }
                }
                InputEvent::Change => {
                    let text = input.read(cx).value().trim().to_string();
                    if text.is_empty() {
                        this.ws.pane.result_where = None;
                        cx.notify();
                    }
                }
                _ => {}
            }),
            cx.subscribe(&shortcuts_input, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.shortcuts.reselect();
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &ai_setup.model_search,
                window,
                |this, _, event, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.pick_first_model(window, cx);
                    } else if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                },
            ),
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
        // character before the editor or the workbench does. Interceptors see
        // the keys of every window, so each takes only its own.
        let own_window = window.window_handle();
        subs.push(cx.subscribe(&tab_rename_input, |this, _, event, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.commit_tab_rename(cx);
            }
        }));
        subs.push(cx.subscribe(&changelog_search_input, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) && this.changelog_open {
                cx.notify();
            }
        }));
        subs.push(
            cx.subscribe(&history_search_input, |this, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.history_ui.search = input.read(cx).value().to_string();
                    this.refresh_history_search(cx);
                }
            }),
        );
        let vim_target = cx.weak_entity();
        // Settings shows Save / Apply only once a field changes, so redraw on input.
        for input in settings_form
            .inputs()
            .into_iter()
            .chain([ai_setup.key_input.clone()])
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
            if window.window_handle() != own_window {
                return;
            }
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
            if window.window_handle() != own_window {
                return;
            }
            // Notebook cell keys (Esc, Shift+Enter, Alt+Enter) come first, so
            // the editor does not take them as text.
            let consumed = vim_target
                .update(cx, |app, cx| {
                    !window.has_pending_keystrokes()
                        && (app.notebook_edit_keystroke(&event.keystroke, window, cx)
                            || app.vim_keystroke(&event.keystroke, window, cx)
                            || app.editor_vscode_keystroke(&event.keystroke, window, cx)
                            || app.grid_keystroke(&event.keystroke, window, cx))
                })
                .unwrap_or(false);
            if consumed {
                cx.stop_propagation();
            }
        }));

        let (events, mut event_rx) = mpsc::unbounded_channel();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = event_rx.recv().await {
                // Through this window, not the one the app was last touched
                // from (`update_in`): that one may have closed, and nothing
                // would be received here any more.
                let handled = cx.update(|window, cx| {
                    this.update(cx, |app, cx| app.handle_event(event, window, cx))
                });
                if !matches!(handled, Ok(Ok(()))) {
                    break;
                }
            }
        })
        .detach();

        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |app, cx| {
                let close = app.may_quit(quit_guard::QuitKind::CloseWindow, cx);
                if close {
                    app.close_down(window, cx);
                }
                close
            })
            .unwrap_or(true)
        });

        subs.push(crate::access::reveal_focus_on_keys(window, cx));
        subs.push(cx.observe_window_appearance(window, |app, window, cx| {
            app.on_system_theme(is_dark(window.appearance()), cx);
        }));
        subs.push(cx.observe_window_activation(window, |app, window, cx| {
            if window.is_window_active() {
                windows::focused(app.seq, cx);
            }
        }));

        let history_rows = env.state_store.list_history(50).unwrap_or_default();
        let saved_queries = env.state_store.list_saved_queries().unwrap_or_default();
        let onboarding = !env.settings.onboarding_done;
        let smoke_mode = env.smoke_mode;
        let seen_version = crate::first_run::last_seen_version(&env.state_store);
        let changelog_open = !smoke_mode
            && crate::changelog::should_auto_open(
                seen_version.as_deref(),
                crate::updater::CURRENT_VERSION,
                onboarding,
            );
        if !onboarding && seen_version.as_deref() != Some(crate::updater::CURRENT_VERSION) {
            let _ = crate::first_run::mark_changelog_seen(
                &env.state_store,
                crate::updater::CURRENT_VERSION,
            );
        }
        let startup_connect = !primary || env.settings.connect_at_startup;
        if !primary {
            messages.push(
                "This window is not restored after a restart. Its unsaved text is kept in Saved queries."
                    .into(),
            );
        }
        messages.push(format!(
            "NexQL Desktop ready. Privacy mode: {:?}.",
            env.state_store.privacy()
        ));
        let mut exports = exports_view::ExportsUi::default();
        exports.refresh(&env.data_dir);
        let active_rail = if onboarding {
            RailSection::Settings
        } else {
            last_rail
        };

        let mut app = Self {
            env,
            palette,
            system_dark,
            custom_themes,
            fonts,
            events,
            registry: ActiveQueryRegistry::default(),
            config,
            profile_names,
            profile_groups,
            ws,
            parked: HashMap::new(),
            last_workspace_id,
            background: false,
            pane_hidden: false,
            spilling: false,
            last_results_gen: 0,
            notebook_conn,
            tab_seq: 0,
            // A restored notebook page brings its connection on first draw,
            // unless a launch waits for the person to connect.
            shown_rail: if startup_connect {
                RailSection::Sql
            } else {
                active_rail
            },
            agent_target: Default::default(),
            panel_targets: Default::default(),
            profile_envs,
            confirmed_fingerprints: Vec::new(),
            ssh_passphrases: std::collections::HashMap::new(),
            ssh_passphrase_input: ssh_passphrase_input.clone(),
            profile_tests: std::collections::HashMap::new(),
            onboarding: Default::default(),
            toasts: Vec::new(),
            toast_seq: 0,
            keymap,
            shortcuts: Default::default(),
            shortcuts_input,
            tabs,
            closed_tabs: Vec::new(),
            renaming_tab: None,
            tab_rename_input,
            selection_history: Vec::new(),
            preview_origin: None,
            changelog_open,
            changelog_version: None,
            changelog_category: crate::changelog::CategoryFilter::All,
            changelog_search_input,
            changelog_scroll: ScrollHandle::new(),
            active_tab,
            editor,
            filter_input,
            palette_input,
            syntax: None,
            statement_count: 0,
            active_rail,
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
            sidebar_scroll: ScrollHandle::new(),
            pins: Default::default(),
            unfolded_dbs: Default::default(),
            folded_conns: Default::default(),
            folded_folders: Default::default(),
            other_trees: Default::default(),
            other_connections: Default::default(),
            search_cache: Default::default(),
            search_indexed: Default::default(),
            reveal_row: Default::default(),
            reveal_named: Default::default(),
            pending_reveal: None,
            pending_by_bot: false,
            asked_link: None,
            reveal_part: Default::default(),
            collapsed_sections: collapsed
                .iter()
                .copied()
                .filter(|k| *k == "sec-saved")
                .collect(),
            table_filter: String::new(),
            saved_queries,
            snippets: Default::default(),
            snippets_offered: Default::default(),
            snippet_session: None,
            word_prompt: None,
            explain_raw_mode: false,
            exports,
            message_marks: vec![None; messages.len()],
            messages,
            announcements: Default::default(),
            next_announcement: 0,
            tab_params: HashMap::new(),
            params_prompt: None,
            query_error: None,
            history_rows,
            history_ui: Default::default(),
            history_search_input,
            history_focus: cx.focus_handle(),
            object_focus: cx.focus_handle(),
            watch: None,
            watch_gen: 0,
            watch_last_secs: 5,
            run_ticker_epoch: 0,
            cell_edit_input,
            notebook,
            notebook_editor,
            notebook_md_editor,
            notebook_text_editor,
            notebook_ui: notebook_view::NotebookUi::default(),
            find: None,
            result_filter_input,
            where_clause_input,
            notebook_focus: cx.focus_handle(),
            workspace_focus: cx.focus_handle(),
            focus_areas: focus_areas::FocusAreas::new(cx),
            notebook_scroll: ScrollHandle::new(),
            vim: vim_view::VimStates::default(),
            ai,
            agent_panel: None,
            ddl_dialog: None,
            quit_prompt: None,
            psql_focus: cx.focus_handle(),
            psql_epoch: 0,
            conn_form: connection_form::ConnectionFormState::new(window, cx),
            settings_note: String::new(),
            settings_page: ui.settings_page(),
            settings_form,
            ai_setup,
            agent_note: None,
            bot_marks: Default::default(),
            chat_inset: Default::default(),
            update: update_ui::UpdateState::Idle,
            update_dismissed: None,
            agent_waits: Vec::new(),
            control_ask: None,
            workspace_dirty: false,
            sidebar_w: ui.sidebar_w,
            drawer_w: ui.drawer_w,
            results_h: ui.results_h,
            saved_h: ui.saved_h,
            last_ui: ui,
            window_now: Some(crate::window_state::SavedWindow::from_bounds(
                window.window_bounds(),
            )),
            last_window: crate::window_state::load(&env_state_store),
            smoke_scheduled: false,
            seq,
            bus,
            primary,
            mac,
            recovery_id: Uuid::new_v4(),
            kept_text: Default::default(),
            _subs: subs,
        };
        if let Some(inherit) = inherit {
            app.confirmed_fingerprints = inherit.confirmed_fingerprints;
            app.ssh_passphrases = inherit.ssh_passphrases;
            app.ai.budget.spent_usd = inherit.ai_spent_usd;
            app.update = inherit.update;
            app.update_dismissed = inherit.update_dismissed;
            let editor = app.editor.clone();
            window.defer(cx, move |window, cx| {
                editor.update(cx, |editor, cx| editor.focus_handle(cx).focus(window, cx));
            });
        }
        // Nothing is left running on a server after the app goes.
        app._subs.push(cx.on_app_quit(|app, _| {
            app.cancel_all_running();
            app.note_it_runs();
            async {}
        }));

        app.apply_fonts(cx);
        app.apply_editor_options(window, cx);
        app.install_completion(cx);
        app.reload_snippets();
        app.check_syntax(&initial_sql, cx);
        app.load_slash_commands();
        if !smoke_mode {
            if primary {
                app.watch_whether_it_runs(cx);
                app.offer_ctrl_keys_once(cx);
            }
            app.start_background_ticks(cx);
            windows::start_update_checks(cx);
            if primary {
                app.tell_what_changed(cx);
            }
            if primary && let Ok(exe) = std::env::current_exe() {
                app.offer_whole_app(&exe, cx);
            }
            app.scan_ai_keys(cx);
            if app.env.settings.ai.kind.needs_sign_in() {
                app.scan_nexql_session(cx);
            }
            app.start_dashboard_ticker(cx);
            if startup_connect {
                app.connect_current(false, cx);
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
                    app.close_idle_connections(Instant::now(), cx);
                    if app.workspace_dirty {
                        app.save_workspace_now();
                    }
                    if !app.primary {
                        app.keep_unsaved_text(false, cx);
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
        // Before routing: it is worth saying even if the tab has gone.
        if let UiEvent::ToolFinished { done, .. } = &event {
            self.notify_finished(done, window, cx);
        }
        let Some(mut id) = event.workspace() else {
            self.apply_event(event, window, cx);
            cx.notify();
            return;
        };
        // A tool can outlive the connection it was started on, and still has
        // to report that it ended: to the workspace that started it, never to
        // another one.
        let tool = matches!(
            event,
            UiEvent::ToolLog { .. } | UiEvent::ToolFinished { .. }
        );
        if tool && !self.has_workspace(id) {
            let owner = self.workspaces().find(|ws| ws.tool_id == Some(id));
            match owner {
                Some(ws) => id = ws.id,
                None if matches!(event, UiEvent::ToolLog { .. }) => id = self.ws.id,
                None => return,
            }
        }
        // The assistant waits for this one, whatever became of its connection.
        if matches!(event, UiEvent::WhatIfDone { .. }) && !self.has_workspace(id) {
            self.on_what_if_dropped();
            cx.notify();
            return;
        }
        // Nothing runs for a connection that has since been replaced.
        if self.in_workspace(id, |this| this.apply_event(event, window, cx)) {
            cx.notify();
        }
    }

    /// Applies an event to the window and to `self.ws`.
    fn apply_event(&mut self, event: UiEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            UiEvent::Connected { opened, .. } => {
                self.on_connected(*opened, cx);
                // A parked one opens its tool when it comes on screen.
                if !self.background {
                    self.open_pending_tool(window, cx);
                }
            }
            UiEvent::ConnectFailed { error, .. } => {
                self.on_connect_failed(error);
            }
            UiEvent::HistorySearch { generation, rows } => {
                if self.history_ui.search_gen == generation {
                    self.history_ui.truncated = rows.len() >= 200;
                    self.history_ui.results = Some(rows);
                }
            }
            UiEvent::Server { event, .. } => {
                let run = self
                    .ws
                    .running
                    .as_ref()
                    .map(|r| (r.id, r.origin, r.started, r.watch));
                self.on_server_event(event, cx);
                // A lost connection ends the run without a result.
                if self.ws.running.is_none()
                    && let Some((id, origin, started, watch)) = run
                {
                    if watch != query::WatchRun::Repeat {
                        self.notify_run_ended(origin, started, false, window, cx);
                    }
                    if watch == query::WatchRun::Repeat {
                        self.resolve_edit_target(cx);
                    }
                    self.watch_run_ended(id, false, cx);
                }
            }
            UiEvent::SearchIndexed => self.forget_search_cache(),
            UiEvent::Catalog { result, .. } => {
                let failed = result.is_err();
                self.on_catalog(result);
                self.reveal_after_catalog(failed, window, cx);
            }
            UiEvent::ObjectGone { oid, .. } => self.on_object_gone(oid),
            UiEvent::CatalogParts { parts, .. } => self.ws.parts = parts,
            UiEvent::CatalogNames { names, .. } => self.ws.names = names,
            UiEvent::ObjectDetail { oid, detail, .. } => {
                if self
                    .ws
                    .selected_object
                    .as_ref()
                    .is_some_and(|o| o.oid == oid)
                {
                    if let Some(info) = detail.info.as_ref() {
                        self.ws
                            .schema_index
                            .borrow_mut()
                            .table_info
                            .insert((info.schema.clone(), info.name.clone()), info.clone());
                    }
                    self.ws.object_detail = Some(*detail);
                }
            }
            UiEvent::Query { id, event, .. } => {
                self.in_run_pane(id, window, cx, |this, _, cx| {
                    this.on_query_event(id, event, cx)
                });
            }
            UiEvent::TableParts { oid, result, .. } => {
                if let Ok(info) = result.as_ref() {
                    self.ws
                        .schema_index
                        .borrow_mut()
                        .table_info
                        .insert((info.schema.clone(), info.name.clone()), info.clone());
                }
                self.ws.table_tree.parts.insert(oid, *result);
            }
            UiEvent::ServerList { list, .. } => {
                self.on_server_list(list);
                if !self.background {
                    self.reveal_system_relation(window, cx);
                }
            }
            UiEvent::OpenScript { title, sql, .. } => self.open_script_tab(title, sql, window, cx),
            UiEvent::QueryDone { id, result, .. } => {
                // Idle from when its work ended, not from when it was left.
                self.ws.last_used = Instant::now();
                self.in_run_pane(id, window, cx, |this, window, cx| {
                    this.on_query_done(id, result, window, cx);
                    // It reports the rows of this run.
                    this.finish_agent_wait(id, cx);
                });
            }
            UiEvent::EditTarget {
                pane,
                results_gen,
                result_index,
                sql,
                target,
                ..
            } => {
                self.in_pane(pane, |this| {
                    this.on_edit_target(results_gen, result_index, &sql, target, cx)
                });
            }
            UiEvent::RowEstimates { id, estimates, .. } => self.on_row_estimates(id, estimates),
            UiEvent::LockFacts { id, result, .. } => self.on_lock_facts(id, result, cx),
            UiEvent::DryRunDone { id, result, .. } => self.on_dry_run_done(id, result),
            UiEvent::KeyLinks { request, found, .. } => self.on_key_links(request, found, cx),
            UiEvent::EditsApplied {
                pane,
                results_gen,
                statements,
                result,
                ..
            } => {
                self.in_pane(pane, |this| {
                    if this.ws.pane.results_gen == results_gen {
                        this.on_edits_applied(statements, result, cx);
                    }
                });
            }
            UiEvent::Notify {
                generation, event, ..
            } => self.on_notify_event(generation, event),
            UiEvent::Dba { reply, .. } => {
                self.on_dba_reply(reply);
            }
            UiEvent::ToolLog { line, .. } => self.ws.dba.log(line),
            UiEvent::ToolFinished { .. } => {
                self.ws.last_used = Instant::now();
                self.ws.dba.tool_running = false;
            }
            UiEvent::Copied(message) => self.warn(message, cx),
            UiEvent::AppCommand(request) => self.run_app_command(request, window, cx),
            UiEvent::Control(call) => self.on_control_call(call, window, cx),
            UiEvent::ConnectionSaved(result) => self.on_connection_saved(result, window, cx),
            UiEvent::ProfileTestDone { name, result } => {
                self.on_profile_test_done(name, result, cx)
            }
            UiEvent::ConnectionTestDone(result) => {
                self.on_connection_test_done(result);
                cx.notify();
            }
            UiEvent::Chat { turn, event } => {
                let is_done = matches!(event, ai_chat::ChatEvent::Done(_));
                self.on_chat_event(turn, event, cx);
                if is_done {
                    self.auto_cleanup_bot_tabs(window, cx);
                }
            }
            UiEvent::WhatIfDone { result, .. } => {
                self.on_what_if_done(*result, cx);
            }
            UiEvent::AiKeys(keys) => self.on_ai_keys(keys, cx),
            UiEvent::AiKeySaved { kind, result } => self.on_ai_key_saved(kind, result, window, cx),
            UiEvent::AiModels { kind, result } => self.on_ai_models(kind, result, cx),
            UiEvent::AiTest { kind, result } => self.on_ai_test(kind, result, cx),
            UiEvent::NexqlAi(event) => self.on_nexql_ai(event, window, cx),
        }
    }

    /// What is read out when it is new: the newest messages and changes, each
    /// in a place of its own, so that two at once are both heard.
    fn render_announcements(&self) -> impl IntoElement + use<> {
        use crate::access::{Control as _, unseen};
        const PLACES: [&str; 3] = ["announcement-1", "announcement-2", "announcement-3"];
        div().absolute().size_0().children(
            self.announcements
                .iter()
                .zip(PLACES)
                .map(|(text, place)| unseen(place).announced(text.clone(), false)),
        )
    }

    pub(super) fn announce(&mut self, text: impl Into<String>) {
        self.announcements[self.next_announcement] = text.into();
        self.next_announcement = (self.next_announcement + 1) % self.announcements.len();
    }

    fn log(&mut self, message: impl Into<String>) {
        self.log_with_mark(message, None);
    }

    fn log_with_mark(
        &mut self,
        message: impl Into<String>,
        mark: Option<params_prompt::ErrorMark>,
    ) {
        let mut message = message.into();
        if self.background {
            message = format!("[{}] {message}", self.target_name(&self.ws.key()));
        }
        if self.message_marks.len() != self.messages.len() {
            self.message_marks.resize(self.messages.len(), None);
        }
        if !self.pane_hidden {
            self.announce(message.clone());
        }
        self.messages.push(message);
        self.message_marks.push(mark);
        if self.messages.len() > 500 {
            self.messages.drain(..100);
            self.message_marks.drain(..100);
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
        if self.background || self.pane_hidden {
            return;
        }
        self.active_result_tab = tab;
        self.panel_open = true;
        if tab == ResultTab::Exports {
            self.exports.refresh(&self.env.data_dir);
        }
    }

    fn check_syntax(&mut self, sql: &str, cx: &mut Context<Self>) {
        let checked = if self.env.settings.ask_parameters {
            std::borrow::Cow::Owned(crate::sql_params::masked(sql))
        } else {
            std::borrow::Cow::Borrowed(sql)
        };
        let server = self.live().and_then(|l| l.session.server_major());
        self.syntax = syntax_problem(&checked).map(|problem| problem.on_server(server));
        self.statement_count = pg_query::split_with_scanner(&checked).map_or(0, |s| s.len());
        self.apply_editor_diagnostics(cx);
    }
}

fn is_dark(appearance: gpui_kit::WindowAppearance) -> bool {
    use gpui_kit::WindowAppearance::{Dark, VibrantDark};
    matches!(appearance, Dark | VibrantDark)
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

        // Deferred: what has focus is known only once this frame is drawn.
        let focused = window.focused(cx);
        cx.defer_in(window, move |app, window, cx| {
            app.keep_focus(focused, window, cx);
        });
        if self.page_needs_schema() {
            self.want_schema();
        }
        self.prepare_params_prompt(window, cx);
        self.prepare_value_panel(window, cx);
        self.sync_bot_marks();
        if self.shown_rail != self.active_rail {
            self.shown_rail = self.active_rail;
            cx.defer_in(window, |app, window, cx| app.on_rail_changed(window, cx));
        }
        self.glide_chat(window);
        crate::access::start_frame();
        crate::access::set_focus_color(self.c(self.palette.accent));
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
            .child(self.floating(self.area(focus_areas::Area::Main, center)))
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
                Some(panel) => {
                    self.want_schema();
                    panel.view().into_any_element()
                }
                None => self.render_ai_drawer(cx).into_any_element(),
            };
            self.floating(self.area(focus_areas::Area::Assistant, drawer))
                .child(self.measure_chat(cx))
                .into_any_element()
        });
        self.draw_other_trees(cx);
        self.follow_dialogs(window, cx);
        let workspace = self.render_workspace(center.into_any_element(), drawer, cx);
        let corner: Vec<gpui_kit::AnyElement> = self
            .render_update_card(cx)
            .map(|card| card.into_any_element())
            .into_iter()
            .chain(self.render_toasts(cx))
            .chain(self.render_control_ask(cx))
            .collect();

        v_flex()
            .id("nexql-workspace-root")
            .key_context("NexqlWorkspace")
            .capture_action(cx.listener(Self::on_tab_in_snippet))
            .on_action(cx.listener(|this, command: &RunCommand, window, cx| {
                this.run_command(command.id, window, cx);
            }))
            .size_full()
            .relative()
            .bg(self.c(self.palette.bg1))
            .text_color(self.c(self.palette.fg0))
            .text_size(px(13.))
            // Not on the root: a click on any empty space would then take
            // focus from the editor.
            .child(div().absolute().size_0().track_focus(&self.workspace_focus))
            .child(self.render_announcements())
            .child(self.render_top_bar(cx))
            .child(div().flex_1().min_h_0().child(workspace))
            .child(self.render_status_bar(cx))
            .children(self.render_dialogs(cx))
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
