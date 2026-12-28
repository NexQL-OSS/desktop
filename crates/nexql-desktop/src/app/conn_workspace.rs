//! What belongs to one connection and database. Not to be confused with the
//! window layout (`workspace_view`) or the saved tabs and notebook that
//! `persist` stores as the "workspace".

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{EditorState, InputState};
use gpui_kit::component::table::{TableEvent, TableState};
use gpui_kit::{AppContext as _, Context, Entity, Focusable as _, Subscription, Window};

use nexql_desktop_engine::{CommitMode, DbObject, EditTarget};
use nexql_hub::read_desktop_profile;
use nexql_planner::ExplainPlan;
use nexql_policy::AccessMode;
use nexql_theme::ThemePalette;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::connect::{ConnState, DatabaseTool, HostKeyPrompt, PassphrasePrompt};
use super::dba_view::DbaState;
use super::explorer::ObjectDetail;
use super::query::Running;
use super::server_tree::ServerTree;
use super::table_tree::TableTree;
use super::{NexqlDesktopApp, RailSection, SnapshotKey, object_menu, result_view, toast};
use crate::completion::{SchemaIndex, SqlCompletion};
use crate::grid::{ResultGridDelegate, SpillConfig};
use crate::notebook::{CellOutput, CellRunStatus, NotebookDocument};
use crate::psql::PsqlTerminal;
use crate::staging::StagingBuffer;

/// Stamps the background work of one connection attempt, so its results reach
/// the workspace that asked for them. A new attempt gets a new id, which makes
/// whatever the replaced one still sends stale.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct WorkspaceId(u64);

impl WorkspaceId {
    pub(super) fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// Which connection and database a workspace holds, and which one a tab or
/// the notebook runs on. `database` is `None` for the profile's own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) struct WorkspaceKey {
    pub profile: Option<String>,
    pub database: Option<String>,
}

impl WorkspaceKey {
    /// An id for maps and colours. What people read is
    /// `NexqlDesktopApp::target_name`, which always names the database.
    pub(super) fn label(&self) -> String {
        match (&self.profile, &self.database) {
            (Some(profile), Some(database)) => format!("{profile}/{database}"),
            (Some(profile), None) => profile.clone(),
            (None, _) => "no connection".into(),
        }
    }
}

/// The grid of one workspace's results, and the subscription to it.
pub(super) struct ResultTable {
    pub entity: Entity<TableState<ResultGridDelegate>>,
    _subs: [Subscription; 2],
}

pub(super) struct Workspace {
    pub id: WorkspaceId,
    pub profile: Option<String>,
    /// Another database of the profile's server, when switched to one.
    pub database_override: Option<String>,

    pub conn: ConnState,
    /// What the profile said when this was connected.
    pub settings: Option<u64>,
    /// The profile changed since then: redone as soon as nothing is lost.
    pub stale: bool,
    /// Opens once the database being connected to is ready.
    pub pending_tool: Option<DatabaseTool>,
    pub access_mode: AccessMode,
    pub access_ceiling: AccessMode,
    /// Per-connection commit mode (`Auto` default, or `Manual`).
    pub commit_mode: CommitMode,
    /// Profile's row cap (`None` = unlimited).
    pub max_rows: Option<usize>,
    /// Access mode preserved across an automatic or manual reconnect.
    pub reconnect_mode: Option<AccessMode>,
    /// A brand-new statement waiting for a reconnect to finish (never a
    /// statement that was already sent to the server).
    pub pending_run: Option<super::query::PendingRun>,
    /// The editor tab the results on screen came from.
    pub result_tab: Option<Uuid>,
    /// A run that changes a whole table, waiting for a yes.
    pub whole_table: Option<super::run_guard::WholeTablePrompt>,
    pub dry_run: Option<super::dry_run_view::DryRunView>,
    /// A schema change being looked up or waiting for a yes.
    pub lock_forecast: Option<super::lock_forecast_view::LockPrompt>,
    pub host_key_prompt: Option<HostKeyPrompt>,
    pub passphrase_prompt: Option<PassphrasePrompt>,

    pub running: Option<Running>,
    pub last_exec_ms: Option<u128>,
    /// What the last run's statements without a result set did.
    pub outcomes: Vec<super::query::Outcome>,
    pub last_error: Option<String>,
    /// What READ mode last refused, while it can still be run.
    pub blocked_run: Option<toast::BlockedRun>,
    pub notebook_queue: VecDeque<Uuid>,
    /// When the Run all in progress started.
    pub notebook_run: Option<Instant>,

    /// Shared with the editors' completion.
    pub schema_index: Rc<RefCell<SchemaIndex>>,
    pub catalog_loading: bool,
    /// The schema was asked for, so it is read as soon as it can be.
    pub schema_wanted: bool,
    /// Reading the schema was started on this connection.
    pub schema_read: bool,
    pub expanded_schemas: BTreeSet<String>,
    pub favorites: BTreeSet<(String, String)>,
    pub recent_objects: Vec<(String, String)>,
    /// Folded sections of this database's part of the tree, kept apart from
    /// the other open databases.
    pub collapsed_sections: BTreeSet<&'static str>,
    pub table_tree: TableTree,
    pub server_tree: ServerTree,
    pub selected_object: Option<DbObject>,
    pub object_detail: Option<ObjectDetail>,
    /// The path taken through the object's dependencies.
    pub dep_trail: super::dep_trail::DepTrail,
    /// What a link picked: the part of the selected object to show, and
    /// whether the bot's chat picked it.
    pub focus: Option<super::reveal::Focus>,
    pub parts: Vec<nexql_desktop_engine::CatalogPart>,
    /// The names of schemas, types, roles and the rest, for links.
    pub names: Vec<nexql_desktop_engine::CatalogName>,
    pub named_focus: Option<super::named::NamedFocus>,

    pub explain_text: String,
    pub explain_plan: Option<ExplainPlan>,
    pub baseline_plan: Option<ExplainPlan>,
    pub erd_schema: Option<String>,
    pub erd_selected: Option<String>,
    /// User-moved ERD table card positions (`schema.table` -> `(x, y)`), kept across refreshes.
    pub erd_positions: std::collections::BTreeMap<String, (f32, f32)>,
    /// Active ERD card drag: `(table_key, start_mouse_x, start_mouse_y, start_x, start_y)`.
    pub erd_drag: Option<(String, f32, f32, f32, f32)>,
    /// Active ERD "Add relationship" source column: `(schema, table, column)`.
    pub erd_link_from: Option<(String, String, String)>,
    /// Whether the ERD "Add relationship" picker mode is active.
    pub erd_link_mode: bool,

    pub edit_mode: bool,
    pub edit_target: Option<EditTarget>,
    pub edit_blocked: String,
    /// The foreign keys that can be followed from the visible result.
    pub key_links: super::key_nav::ResultLinks,
    pub staging: StagingBuffer,
    pub staging_preview: Option<String>,
    pub selected_cell: Option<(usize, usize)>,
    pub committing: bool,

    /// How each result is looked at: the panel's (`None`) and each
    /// notebook cell's.
    pub result_views: HashMap<Option<Uuid>, result_view::ResultViewState>,
    pub result_filter_target: Option<Option<Uuid>>,
    /// Active WHERE clause for re-querying the results grid.
    pub result_where: Option<String>,
    /// What the WHERE box filters and why it last refused a condition.
    pub where_state: crate::result_where::WhereState,
    /// The cell value side panel of the results grid.
    pub value_panel: super::value_panel::ValuePanel,
    /// Bumped whenever the results panel is cleared for a new run.
    pub results_gen: u64,
    pub result_snapshot: RefCell<Option<(SnapshotKey, Rc<CellOutput>)>>,
    /// What the last finished run sent, for `INSERT` exports of its rows.
    pub last_sql: String,
    /// The notebook cell whose rows the results panel holds.
    pub results_cell: Option<Uuid>,
    /// Open the rows of this cell for editing once its run finishes.
    pub edit_after: Option<Uuid>,

    pub dba: DbaState,

    pub psql: Option<PsqlTerminal>,
    pub psql_error: Option<String>,

    /// The rows of the last run. Each workspace has its own, so a result
    /// that arrives in the background never lands in the visible grid.
    pub table: Entity<TableState<ResultGridDelegate>>,
    _table_subs: [Subscription; 2],
    /// The id the running backup or restore was started under.
    pub tool_id: Option<WorkspaceId>,
    /// When the window last moved away from it.
    pub last_used: Instant,
}

impl Workspace {
    /// Persistence key for per-connection Explorer preferences (favorites, recents).
    pub(super) fn persist_key(&self) -> Option<String> {
        self.profile
            .as_ref()
            .map(|p| match &self.database_override {
                Some(db) => format!("{p}/{db}"),
                None => p.clone(),
            })
    }

    /// Loads persisted Explorer favorites and recent objects for this workspace.
    pub(super) fn load_explorer_prefs(&mut self, store: &nexql_state::StateStore) {
        if let Some(key) = self.persist_key() {
            self.favorites = crate::connection_marks::load_favorites(store, &key);
            self.recent_objects = crate::connection_marks::load_recents(store, &key);
        }
    }

    /// A workspace with nothing connected yet.
    pub(super) fn new(
        id: WorkspaceId,
        profile: Option<String>,
        dba: DbaState,
        table: ResultTable,
    ) -> Self {
        Self {
            id,
            profile,
            database_override: None,
            conn: ConnState::Offline,
            settings: None,
            stale: false,
            pending_tool: None,
            access_mode: AccessMode::Read,
            access_ceiling: AccessMode::Read,
            commit_mode: CommitMode::Auto,
            max_rows: None,
            reconnect_mode: None,
            pending_run: None,
            result_tab: None,
            whole_table: None,
            dry_run: None,
            lock_forecast: None,
            host_key_prompt: None,
            passphrase_prompt: None,
            running: None,
            last_exec_ms: None,
            outcomes: Vec::new(),
            last_error: None,
            blocked_run: None,
            notebook_queue: VecDeque::new(),
            notebook_run: None,
            schema_index: Default::default(),
            catalog_loading: false,
            schema_wanted: false,
            schema_read: false,
            expanded_schemas: BTreeSet::new(),
            favorites: BTreeSet::new(),
            recent_objects: Vec::new(),
            collapsed_sections: BTreeSet::new(),
            table_tree: Default::default(),
            server_tree: Default::default(),
            selected_object: None,
            object_detail: None,
            dep_trail: Default::default(),
            focus: None,
            parts: Vec::new(),
            names: Vec::new(),
            named_focus: None,
            explain_text: "Explain a query to see its plan here.".into(),
            explain_plan: None,
            baseline_plan: None,
            erd_schema: None,
            erd_selected: None,
            erd_positions: std::collections::BTreeMap::new(),
            erd_drag: None,
            erd_link_from: None,
            erd_link_mode: false,
            edit_mode: false,
            edit_target: None,
            edit_blocked: "Run a query on one table to edit its rows.".into(),
            key_links: Default::default(),
            staging: StagingBuffer::default(),
            staging_preview: None,
            selected_cell: None,
            committing: false,
            result_views: Default::default(),
            result_filter_target: None,
            // Active WHERE clause for re-querying the results grid.
            result_where: None,
            where_state: Default::default(),
            value_panel: Default::default(),
            results_gen: 0,
            result_snapshot: RefCell::new(None),
            last_sql: String::new(),
            results_cell: None,
            edit_after: None,
            dba,
            psql: None,
            psql_error: None,
            table: table.entity,
            _table_subs: table._subs,
            tool_id: None,
            last_used: Instant::now(),
        }
    }

    pub(super) fn key(&self) -> WorkspaceKey {
        WorkspaceKey {
            profile: self.profile.clone(),
            database: self.database_override.clone(),
        }
    }

    pub(super) fn connecting_or_live(&self) -> bool {
        matches!(self.conn, ConnState::Live(_) | ConnState::Connecting)
    }

    /// Something a person would miss if it went away with a switch.
    fn worth_keeping(&self, cx: &Context<NexqlDesktopApp>) -> bool {
        self.connecting_or_live()
            || matches!(self.conn, ConnState::Disconnected(_))
            || self.running.is_some()
            || self.psql.is_some()
            || self.dba.notify.subscribed()
            || !self.staging.is_empty()
            || !self.table.read(cx).delegate().results().is_empty()
    }

    /// What closing it would throw away or cut off half done.
    pub(super) fn unsaved(&self) -> Option<&'static str> {
        if !self.staging.is_empty() {
            Some("staged edits")
        } else if self.committing {
            Some("a commit in progress")
        } else if matches!(&self.conn, ConnState::Live(live) if live.session.in_transaction()) {
            Some("an open transaction")
        } else if self.dba.tool_running {
            Some("a backup or restore running")
        } else {
            None
        }
    }

    /// Nothing in it is working, so closing it loses only what is on screen.
    pub(super) fn idle(&self) -> bool {
        self.unsaved().is_none()
            && self.running.is_none()
            && self.whole_table.is_none()
            && self.dry_run.is_none()
            && self.lock_forecast.is_none()
            && self.notebook_queue.is_empty()
            && !self.psql.as_ref().is_some_and(PsqlTerminal::is_running)
    }
}

/// A new result grid that reports cell clicks to the window.
pub(super) fn new_result_table(
    palette: &ThemePalette,
    spill: SpillConfig,
    window: &mut Window,
    cx: &mut Context<NexqlDesktopApp>,
) -> ResultTable {
    let entity = cx.new(|cx| {
        TableState::new(ResultGridDelegate::empty(palette, spill), window, cx).cell_selectable(true)
    });
    let weak = cx.weak_entity();
    entity.update(cx, |table, _| {
        table
            .delegate_mut()
            .set_cell_menu(Rc::new(move |row, col, menu, window, cx| {
                object_menu::cell_menu(&weak, row, col, menu, window, cx)
            }));
    });
    let sub = cx.subscribe_in(&entity, window, |this, _, event, window, cx| match event {
        TableEvent::SelectCell(row, place) | TableEvent::DoubleClickedCell(row, place) => {
            let col = this.ws.table.read(cx).delegate().layout().source(*place);
            if let Some(col) = col {
                let edit = matches!(event, TableEvent::DoubleClickedCell(..));
                this.select_cell(*row, col, edit, window, cx);
            }
        }
        TableEvent::ClearSelection => {
            this.ws.selected_cell = None;
            set_value(&this.cell_edit_input, String::new(), window, cx);
            cx.notify();
        }
        TableEvent::MoveColumn(..) => this.keep_columns(cx),
        _ => {}
    });
    // The arrow keys go from cell to cell only once one is selected, and a
    // screen reader reads the selected one.
    let handle = entity.focus_handle(cx);
    let first_cell = cx.on_focus(&handle, window, |this, window, cx| {
        let table = this.ws.table.clone();
        table.update(cx, |table, cx| {
            if window.last_input_was_keyboard()
                && table.selected_cell().is_none()
                && !table.delegate().results().is_empty()
            {
                table.set_selected_cell(0, 0, cx);
            }
        });
    });
    ResultTable {
        entity,
        _subs: [sub, first_cell],
    }
}

impl NexqlDesktopApp {
    /// Where a file runs, as shown to people: always a database, never only
    /// the connection it is reached through.
    pub(super) fn target_name(&self, key: &WorkspaceKey) -> String {
        match (&key.profile, &key.database) {
            (Some(profile), None) if self.config.profiles.contains_key(profile) => {
                format!("{profile}/{}", self.profile_database(profile))
            }
            _ => key.label(),
        }
    }

    /// Files stay on their database when a connection's own database is
    /// edited. `before` has each connection's database until now.
    pub(super) fn keep_files_on_their_database(&mut self, before: &[(String, String)]) {
        for (profile, old) in before {
            if !self.config.profiles.contains_key(profile) {
                continue;
            }
            let new = self.profile_database(profile);
            if new == *old {
                continue;
            }
            let repin = |conn: &mut Option<WorkspaceKey>| {
                let Some(key) = conn else { return };
                if key.profile.as_ref() != Some(profile) {
                    return;
                }
                if key.database.is_none() {
                    key.database = Some(old.clone());
                } else if key.database.as_ref() == Some(&new) {
                    key.database = None;
                }
            };
            self.tabs
                .iter_mut()
                .filter(|t| !t.sql.trim().is_empty())
                .for_each(|t| repin(&mut t.conn));
            if !self.notebook_is_blank() {
                repin(&mut self.notebook_conn);
            }
            self.workspace_dirty = true;
        }
    }

    /// An id no connection attempt has had.
    pub(super) fn new_workspace_id(&mut self) -> WorkspaceId {
        self.last_workspace_id = self.last_workspace_id.next();
        self.last_workspace_id
    }

    pub(super) fn has_workspace(&self, id: WorkspaceId) -> bool {
        self.ws.id == id || self.parked.values().any(|ws| ws.id == id)
    }

    /// The active workspace and the parked ones.
    pub(super) fn workspaces(&self) -> impl Iterator<Item = &Workspace> {
        std::iter::once(&self.ws).chain(self.parked.values())
    }

    /// The open connections, in a stable order.
    pub(super) fn open_connections(&self) -> Vec<&Workspace> {
        let mut open: Vec<&Workspace> = self
            .workspaces()
            .filter(|ws| ws.profile.is_some())
            .collect();
        open.sort_by_key(|ws| ws.key());
        open
    }

    /// Runs `f` with the workspace stamped `id` in place of the active one, so
    /// handlers reach it through `self.ws`. `self.background` is set for a
    /// parked one, which must not move what is on screen. False when no
    /// workspace has that id any more: the connection was replaced.
    pub(super) fn in_workspace(&mut self, id: WorkspaceId, f: impl FnOnce(&mut Self)) -> bool {
        if self.ws.id == id {
            f(self);
            return true;
        }
        let parked = self.parked.iter().find(|(_, ws)| ws.id == id);
        let Some(key) = parked.map(|(key, _)| key.clone()) else {
            return false;
        };
        let Some(mut other) = self.parked.remove(&key) else {
            return false;
        };
        std::mem::swap(&mut self.ws, &mut other);
        let was = std::mem::replace(&mut self.background, true);
        f(self);
        self.background = was;
        std::mem::swap(&mut self.ws, &mut other);
        self.parked.insert(other.key(), other);
        true
    }

    /// A workspace with nothing connected yet, for `key`.
    pub(super) fn new_workspace(
        &mut self,
        key: &WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Workspace {
        let id = self.new_workspace_id();
        let dba = DbaState::new(window, cx, &self.env.data_dir);
        let spill = SpillConfig {
            dir: self.env.data_dir.join("spill"),
            budget_bytes: self.env.settings.results_budget_bytes(),
        };
        let table = new_result_table(&self.palette, spill, window, cx);
        let mut ws = Workspace::new(id, key.profile.clone(), dba, table);
        ws.database_override = key.database.clone();
        ws.load_explorer_prefs(&self.env.state_store);
        ws.database_override = key.database.clone();
        ws
    }

    /// Makes `key`'s workspace the one on screen and keeps the old one open.
    /// Returns `None` when it was already there or already open, else whether
    /// the new one is another database of the server that was on screen.
    /// Nothing is connected here.
    pub(super) fn show_workspace(
        &mut self,
        key: WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        if key == self.ws.key() {
            return None;
        }
        let (mut other, created) = match self.parked.remove(&key) {
            Some(ws) => (ws, None),
            None => {
                let sibling = key.profile.is_some() && key.profile == self.ws.profile;
                let mut ws = self.new_workspace(&key, window, cx);
                if sibling {
                    ws.server_tree = self.ws.server_tree.sibling();
                }
                (ws, Some(sibling))
            }
        };
        // A link that was waiting here is not followed somewhere else.
        self.pending_reveal = None;
        std::mem::swap(&mut self.ws, &mut other);
        self.ws.dep_trail.clear();
        if other.worth_keeping(cx) {
            other.last_used = Instant::now();
            self.parked.insert(other.key(), other);
        } else {
            self.release(&mut other);
        }
        self.after_switch(window, cx);
        created
    }

    /// Switches to `key` and connects it when it was not open yet: what
    /// choosing a tab or the notebook does.
    pub(super) fn activate_connection(
        &mut self,
        key: WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(sibling) = self.show_workspace(key, window, cx) {
            self.connect_current(sibling, cx);
        }
    }

    /// Points everything the workspaces share at the one now on screen.
    fn after_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ddl_dialog = None;
        self.clear_offers();
        self.workspace_dirty = true;
        self.install_completion(cx);

        let cell = self.ws.selected_cell.map(|(row, col)| {
            self.ws
                .cell_value(row, col, cx)
                .flatten()
                .unwrap_or_default()
        });
        let filter = self
            .ws
            .result_filter_target
            .and_then(|target| self.ws.result_views.get(&target))
            .map(|view| view.filter.clone());
        set_value(&self.cell_edit_input, cell.unwrap_or_default(), window, cx);
        set_value(&self.ssh_passphrase_input, String::new(), window, cx);
        set_value(
            &self.result_filter_input,
            filter.unwrap_or_default(),
            window,
            cx,
        );
        set_value(
            &self.where_clause_input,
            self.ws
                .result_where
                .as_deref()
                .unwrap_or_default()
                .to_string(),
            window,
            cx,
        );

        if !self.reconnect_stale(cx) && self.ws.stale {
            self.warn(stale_notice(&self.ws), cx);
        }

        // Stops the loop that redraws the other terminal.
        self.psql_epoch += 1;
        if self.ws.psql.is_some() {
            self.fit_psql(window);
            self.poll_psql(cx);
        }
        self.follow_workspace(window, cx);
        if self.live().is_some() {
            self.open_pending_tool(window, cx);
        }
        // Blocked while it was in the background: offer it now.
        if let Some(blocked) = self.ws.blocked_run.take() {
            self.offer_mode(
                AccessMode::Write,
                "This statement can change data. Nothing was changed.",
                Some(blocked),
                cx,
            );
        }
        cx.notify();
    }

    /// Completion reads the schema of the workspace on screen.
    pub(super) fn install_completion(&mut self, cx: &mut Context<Self>) {
        let editors: [&Entity<EditorState>; 3] = [
            &self.editor,
            &self.notebook_editor,
            &self.notebook_text_editor,
        ];
        for editor in editors {
            let index = Rc::clone(&self.ws.schema_index);
            let snippets = Rc::clone(&self.snippets);
            let offered = Rc::clone(&self.snippets_offered);
            let enabled = self.env.settings.autocomplete;
            editor.update(cx, |editor, _| {
                editor.lsp_mut().completion_provider = enabled.then(|| {
                    Rc::new(SqlCompletion {
                        index,
                        snippets,
                        offered,
                    }) as _
                });
            });
        }
    }

    /// Nothing in the notebook was written by the person: it is empty or as
    /// a new one starts.
    pub(super) fn notebook_is_blank(&self) -> bool {
        let scratch = NotebookDocument::new_scratch();
        self.notebook.path.is_none()
            && self.notebook.cells.iter().all(|c| {
                c.cell.value.trim().is_empty()
                    || scratch.cells.iter().any(|s| s.cell.value == c.cell.value)
            })
    }

    /// Keeps the open tab on the connection on screen: a tab never shows
    /// beside a connection it would not run on.
    pub(super) fn follow_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ws.profile.is_none() {
            return;
        }
        let key = self.ws.key();
        if self.notebook_conn.as_ref() != Some(&key) {
            if self.notebook_conn.is_none() || self.notebook_is_blank() {
                self.notebook_conn = Some(key.clone());
            } else if self.active_rail == RailSection::Notebooks {
                self.active_rail = RailSection::Sql;
                self.shown_rail = RailSection::Sql;
            }
        }
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        match &tab.conn {
            None => {
                tab.conn = Some(key);
                return;
            }
            Some(conn) if *conn == key => return,
            Some(_) => {}
        }
        let recent = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.conn.as_ref() == Some(&key))
            .max_by_key(|(_, t)| t.used)
            .map(|(index, _)| index);
        if let Some(index) = recent {
            self.select_tab(index, window, cx);
            return;
        }
        // An empty tab moves over; there is nothing in it to run by mistake.
        let blank = |index: usize| {
            self.tabs
                .get(index)
                .is_some_and(|t| t.sql.trim().is_empty())
        };
        let empty = Some(self.active_tab)
            .filter(|i| blank(*i))
            .or_else(|| (0..self.tabs.len()).find(|i| blank(*i)));
        match empty {
            Some(index) => {
                self.tabs[index].conn = Some(key);
                self.select_tab(index, window, cx);
            }
            None => self.open_tab(None, String::new(), window, cx),
        }
    }

    /// Showing the notebook page is choosing the notebook: its connection
    /// comes with it.
    pub(super) fn on_rail_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_rail != RailSection::Notebooks {
            return;
        }
        match self.notebook_conn.clone() {
            Some(key) if !self.notebook_is_blank() => self.activate_connection(key, window, cx),
            _ => self.follow_workspace(window, cx),
        }
    }

    /// Whether the open tab runs on the connection on screen. Says where it
    /// belongs when it does not.
    pub(super) fn tab_matches(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return true;
        };
        match &tab.conn {
            Some(conn) if *conn != self.ws.key() => {
                let why = format!(
                    "\"{}\" runs on {}. Choose the tab to switch to it.",
                    tab.title,
                    self.target_name(conn)
                );
                self.warn(why, cx);
                false
            }
            _ => true,
        }
    }

    /// Puts the open tab, or the notebook, on another connection. Only ever a
    /// person's choice, from the picker above the editor.
    pub(super) fn move_to_connection(
        &mut self,
        notebook: bool,
        key: WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if notebook {
            self.notebook_conn = Some(key.clone());
            // What waited to run on the old connection stays there unrun.
            self.ws.notebook_queue.clear();
            self.parked
                .values_mut()
                .for_each(|ws| ws.notebook_queue.clear());
            for cell in &mut self.notebook.cells {
                cell.status = CellRunStatus::Idle;
            }
        } else if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.conn = Some(key.clone());
        }
        // Choosing a connection, even the one already selected while offline,
        // connects it.
        self.open_connection(key, window, cx);
        self.workspace_dirty = true;
        cx.notify();
    }

    /// What `profile` says about how to connect and what is allowed there.
    pub(super) fn settings_fingerprint(&self, profile: &str) -> u64 {
        let desktop = read_desktop_profile(&self.env.config_path, profile)
            .ok()
            .map(|d| (d.pooler_mode, d.ssh, d.proxy));
        let mut hash = DefaultHasher::new();
        format!("{:?}|{desktop:?}", self.config.profiles.get(profile)).hash(&mut hash);
        hash.finish()
    }

    /// Holds every open connection of `profile` to what it is now allowed,
    /// never to more than it had, and marks it to be connected again.
    pub(super) fn mark_profile_changed(&mut self, profile: &str) {
        let ceiling = self
            .config
            .profiles
            .get(profile)
            .map_or(AccessMode::Read, |p| {
                crate::profiles::access_ceiling(p.access_mode.as_deref())
            });
        let mut notes = Vec::new();
        for ws in std::iter::once(&mut self.ws).chain(self.parked.values_mut()) {
            if ws.profile.as_deref() != Some(profile) {
                continue;
            }
            ws.access_ceiling = crate::profiles::limit_mode(ws.access_ceiling, ceiling);
            let mode = crate::profiles::limit_mode(ws.access_mode, ws.access_ceiling);
            // psql keeps the mode it was started in.
            if mode != ws.access_mode && ws.psql.take().is_some() {
                ws.psql_error = None;
                notes.push(format!(
                    "psql on {} was stopped because its access mode was lowered.",
                    ws.key().label()
                ));
            }
            ws.access_mode = mode;
            if ws.connecting_or_live() && !ws.stale {
                ws.stale = true;
                if !ws.idle() {
                    notes.push(stale_notice(ws));
                }
            }
        }
        // Their sessions were opened with the old settings.
        self.ai.tools = None;
        for note in notes {
            self.log(note);
        }
    }

    /// Connects the workspace on screen again when its profile changed and
    /// nothing in it would be lost. False when it was left as it is.
    pub(super) fn reconnect_stale(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.ws.stale || !self.ws.idle() {
            return false;
        }
        let Some(name) = self.ws.profile.clone() else {
            return false;
        };
        let psql = if self.ws.psql.is_some() {
            " psql was stopped."
        } else {
            ""
        };
        if self.config.profiles.contains_key(&name) {
            self.log(format!(
                "Reconnecting \"{name}\" with its new settings.{psql}"
            ));
            self.connect_current(false, cx);
        } else {
            self.log(format!(
                "\"{name}\" was deleted, so it was disconnected.{psql}"
            ));
            self.drop_connection(false, cx);
            self.ws.profile = None;
            self.ws.database_override = None;
        }
        true
    }

    /// Cancels what `ws` runs, before it goes away.
    pub(super) fn release(&mut self, ws: &mut Workspace) {
        self.forget_fold(&ws.key());
        if let Some(running) = ws.running.take() {
            self.answer_agent_waits(
                running.id,
                &nexql_ai::agent::ToolResult::err(
                    "the connection was closed and the query cancelled.",
                ),
            );
            let registry = self.registry.clone();
            self.env.runtime.spawn(async move {
                let _ = registry.cancel(running.id).await;
            });
        }
        if self.notebook_conn.as_ref() == Some(&ws.key()) {
            for cell in &mut self.notebook.cells {
                if cell.status == CellRunStatus::Running {
                    cell.status = CellRunStatus::Idle;
                }
            }
        }
    }

    /// Says why, and returns true, when a connection `close` picks holds
    /// work that closing it would lose.
    pub(super) fn refuse_close(
        &mut self,
        close: impl Fn(&Workspace) -> bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let held = self
            .workspaces()
            .filter(|ws| close(ws))
            .find_map(|ws| Some((self.target_name(&ws.key()), ws.unsaved()?)));
        let Some((label, what)) = held else {
            return false;
        };
        self.warn(
            format!("{label} has {what}. Finish or discard it before closing."),
            cx,
        );
        true
    }

    /// Closes the parked workspaces `close` picks.
    pub(super) fn close_parked(&mut self, close: impl Fn(&Workspace) -> bool) -> Vec<String> {
        let keys: Vec<WorkspaceKey> = self
            .parked
            .iter()
            .filter(|(_, ws)| close(ws))
            .map(|(key, _)| key.clone())
            .collect();
        keys.iter()
            .filter_map(|key| {
                let mut ws = self.parked.remove(key)?;
                self.release(&mut ws);
                Some(self.target_name(key))
            })
            .collect()
    }

    /// Closes one connection. Closing the one on screen moves to the one used
    /// last, when another is open.
    pub(super) fn close_connection(
        &mut self,
        key: WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_close(|ws| ws.key() == key, cx) {
            return;
        }
        if key != self.ws.key() {
            self.close_parked(|ws| ws.key() == key);
            cx.notify();
            return;
        }
        self.drop_connection(false, cx);
        self.ws.dba.notify.close();
        self.forget_fold(&key);
        self.ws.schema_wanted = false;
        let next = self
            .parked
            .values()
            .max_by_key(|ws| ws.last_used)
            .map(Workspace::key);
        if let Some(next) = next {
            self.show_workspace(next, window, cx);
        }
    }

    /// Closes parked connections unused for longer than the setting.
    pub(super) fn close_idle_connections(&mut self, now: Instant, cx: &mut Context<Self>) {
        // Those whose work ended since their profile changed.
        self.reconnect_stale(cx);
        let redone = self.close_parked(|ws| ws.stale && ws.idle());
        if !redone.is_empty() {
            self.log(format!(
                "Closed connections whose settings changed: {}. Choose a tab to open one again.",
                redone.join(", ")
            ));
            cx.notify();
        }
        let minutes = self.env.settings.idle_close_minutes;
        if minutes == 0 {
            return;
        }
        let limit = Duration::from_secs(u64::from(minutes) * 60);
        // One that is listening is at work, however long ago it was looked at.
        let closed = self.close_parked(|ws| {
            ws.idle()
                && !ws.dba.notify.subscribed()
                && now.saturating_duration_since(ws.last_used) >= limit
        });
        if !closed.is_empty() {
            self.log(format!(
                "Closed idle connections: {}. Choose a tab to open one again.",
                closed.join(", ")
            ));
            cx.notify();
        }
    }

    /// Cancels what every connection is running, for quitting. Waits briefly,
    /// since the process ends right after.
    pub(super) fn cancel_all_running(&mut self) {
        let ids: Vec<Uuid> = self
            .workspaces()
            .filter_map(|ws| ws.running.as_ref().map(|r| r.id))
            .collect();
        if ids.is_empty() {
            return;
        }
        let tasks: Vec<_> = ids
            .into_iter()
            .map(|id| {
                let registry = self.registry.clone();
                self.env.runtime.spawn(async move {
                    let _ = registry.cancel(id).await;
                })
            })
            .collect();
        self.env.runtime.block_on(async move {
            let all = async {
                for task in tasks {
                    let _ = task.await;
                }
            };
            let _ = tokio::time::timeout(Duration::from_secs(1), all).await;
        });
    }
}

/// Why a connection whose profile changed is still open.
pub(super) fn stale_notice(ws: &Workspace) -> String {
    let what = ws.unsaved().unwrap_or("work running");
    let way_out = if what == "an open transaction" && ws.access_mode == AccessMode::Read {
        " It is now read-only; ROLLBACK still works."
    } else {
        ""
    };
    format!(
        "{} has {what}, so it still uses the connection from before its profile changed. \
         It reconnects once that is finished.{way_out}",
        ws.key().label()
    )
}

fn set_value(
    input: &Entity<InputState>,
    value: String,
    window: &mut Window,
    cx: &mut Context<NexqlDesktopApp>,
) {
    input.update(cx, |input, cx| input.set_value(value, window, cx));
}
