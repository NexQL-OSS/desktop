//! Running SQL, explaining it, editing result rows and exporting.

use std::sync::Arc;
use std::time::Instant;

use gpui_kit::{Context, Focusable as _, Keystroke, Window};
use nexql_desktop_engine::{
    CommitMode, EngineError, PoolerMode, QueryEvent, ScriptOptions, build_edit_target, catalog,
    column_rules, editable_source_table, editable_table_oid, ensure_read_only,
    infer_column_origins, split_statements, statement_at,
};
use nexql_policy::AccessMode;
use nexql_state::{NewAuditEntry, NewHistoryEntry, StateStore};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::connect::ConnState;
use super::key_nav::{LinkRequest, read_links};
use super::params_prompt::ParamRunKind;
use super::result_pane::PaneKey;
use super::toast::BlockedRun;
use super::{NexqlDesktopApp, ResultTab, UiEvent};
use crate::grid::{RowRef, export_csv, export_json, export_xlsx};
use crate::notebook::CellRunStatus;
use crate::profiles::mode_label;
use crate::sent_sql::SentSql;
use crate::staging::preview_sql;

/// Who asked for the running statement, which decides where its output goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    Editor,
    Explain,
    /// A notebook cell, by id so moving cells during a run is safe.
    Notebook(Uuid),
    /// Maintenance commands started from the DBA panel.
    Maintenance,
}

/// Whether a run belongs to a watched query, and whether it repeats one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WatchRun {
    None,
    First,
    Repeat,
    /// "Load more" of a result that was cut: the same statement with this
    /// limit, or none. Not a watch, but it replaces the rows like a repeat.
    LoadMore(Option<usize>),
}

impl WatchRun {
    fn is_watch(self) -> bool {
        matches!(self, Self::First | Self::Repeat)
    }

    /// Whether the rows on screen stay until the new ones arrive.
    fn replaces_rows(self) -> bool {
        matches!(self, Self::Repeat | Self::LoadMore(_))
    }
}

pub(super) struct Running {
    pub id: Uuid,
    pub started: Instant,
    pub origin: Origin,
    pub watch: WatchRun,
    /// The pane its rows belong to, fixed when it starts.
    pub pane: PaneKey,
    /// The rows of the run before are still on screen: a repeat takes them
    /// away when its own first answer arrives.
    old_rows: bool,
    /// How the grid looked when a repeat took the old rows away.
    keep: Option<super::watch::WatchKeep>,
    sql: String,
    sent: Option<SentSql>,
    statement: usize,
    plan: String,
    pub(super) rows: usize,
}

/// A new run queued behind an automatic reconnect after a dropped connection.
/// Never used to re-run a statement that may already have reached the server.
pub(super) struct PendingRun {
    pub sql: String,
    pub mode: AccessMode,
    pub origin: Origin,
    pub sent: Option<SentSql>,
    /// The person was asked about changing a whole table and said yes.
    pub confirmed: bool,
    /// The locks were looked at: agreed to, or nothing to ask about.
    pub locks_seen: bool,
    pub watch: WatchRun,
}

#[derive(Debug, Clone)]
pub(super) struct QueryFailure {
    pub message: String,
    /// Short error line without DETAIL/HINT/position, for editor diagnostics.
    pub summary: String,
    /// 1-based character position in the failing statement, if reported.
    pub position: Option<u32>,
    /// READ mode is what stopped it; the same SQL can run in WRITE.
    pub read_only: bool,
    /// The server or network closed the connection.
    pub connection_lost: bool,
    /// A transaction was open when the connection dropped.
    pub transaction_lost: bool,
}

/// Whether READ mode refused the statement: before it was sent, or on the
/// server when a function in a plain `SELECT` tried to write (SQLSTATE 25006).
fn blocked_by_read_mode(error: &EngineError, mode: AccessMode) -> bool {
    mode == AccessMode::Read
        && match error {
            EngineError::ReadOnlyBlocked(_) => true,
            EngineError::Database(info) => info.code == "25006",
            _ => false,
        }
}

/// Builds the `EXPLAIN` statement for the editor text. Plain `EXPLAIN` never
/// runs the query. `ANALYZE` does run it, so it is only offered for SQL that
/// cannot change anything.
pub(super) fn explain_statement(sql: &str, analyze: bool) -> Result<String, String> {
    let statements = split_statements(sql).map_err(|e| e.to_string())?;
    let body = match statements.as_slice() {
        [] => return Err("There is nothing to explain.".into()),
        [only] => only.sql.trim().trim_end_matches(';').trim(),
        _ => {
            return Err("Explain works on one statement. Select only that statement.".into());
        }
    };
    let first_word = pg_query::scan(body).ok().and_then(|scan| {
        scan.tokens
            .iter()
            // Comments are tokens too.
            .map(|t| &body[t.start as usize..t.end as usize])
            .find(|t| !t.starts_with("--") && !t.starts_with("/*"))
            .map(str::to_ascii_lowercase)
    });
    if first_word.as_deref() == Some("explain") {
        return Err("This statement already starts with EXPLAIN. Press Run to execute it.".into());
    }
    if analyze {
        ensure_read_only(body).map_err(|_| {
            "Explain Analyze executes the statement, so it only accepts read-only SQL.".to_string()
        })?;
        Ok(format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {body}"))
    } else {
        Ok(format!("EXPLAIN (FORMAT JSON) {body}"))
    }
}

/// What a statement without a result set did, for the Results tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Outcome {
    pub statement_index: usize,
    pub sql: String,
    pub summary: String,
}

/// "3 rows updated", "Created" and the like.
fn outcome_summary(sql: &str, rows: u64) -> String {
    use pg_query::NodeEnum;
    let count = format!("{rows} {}", if rows == 1 { "row" } else { "rows" });
    let node = nexql_policy::parse_statement(sql)
        .ok()
        .and_then(|parsed| parsed.protobuf.stmts.into_iter().next()?.stmt?.node);
    match node {
        Some(NodeEnum::InsertStmt(_)) => format!("{count} inserted"),
        Some(NodeEnum::UpdateStmt(_)) => format!("{count} updated"),
        Some(NodeEnum::DeleteStmt(_)) => format!("{count} deleted"),
        Some(NodeEnum::MergeStmt(_)) => format!("{count} merged"),
        Some(NodeEnum::CopyStmt(_)) => format!("{count} copied"),
        Some(NodeEnum::CreateTableAsStmt(_)) => format!("Created with {count}"),
        _ => {
            let word = pg_query::scan(sql).ok().and_then(|scan| {
                scan.tokens
                    .iter()
                    .filter_map(|t| sql.get(t.start as usize..t.end as usize))
                    .find(|t| !t.starts_with("--") && !t.starts_with("/*"))
                    .map(str::to_ascii_uppercase)
            });
            match word.as_deref() {
                Some("CREATE") => "Created".into(),
                Some("ALTER") => "Altered".into(),
                Some("DROP") => "Dropped".into(),
                Some(word) => format!("{word} finished"),
                None => "Finished".into(),
            }
        }
    }
}

fn pretty_plan(raw: &str) -> String {
    serde_json::from_str::<serde_json::Value>(raw)
        .and_then(|v| serde_json::to_string_pretty(&v))
        .unwrap_or_else(|_| raw.to_string())
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// The time a running query has taken: "3 s", "1 m 05 s", "1 h 02 m".
/// Empty during the first second.
pub(super) fn elapsed_text(took: std::time::Duration) -> String {
    let secs = took.as_secs();
    match secs {
        0 => String::new(),
        1..60 => format!("{secs} s"),
        60..3600 => format!("{} m {:02} s", secs / 60, secs % 60),
        _ => format!("{} h {:02} m", secs / 3600, secs % 3600 / 60),
    }
}

pub(super) fn audit(
    store: &StateStore,
    profile: &str,
    database: &str,
    mode: AccessMode,
    action: &str,
    sql: &str,
) -> Result<(), String> {
    store
        .record_audit(&NewAuditEntry {
            actor: nexql_hub::paths::os_user().unwrap_or_else(|| "unknown".into()),
            profile_id: profile.to_string(),
            database_name: database.to_string(),
            access_mode: mode_label(mode).to_string(),
            action: action.to_string(),
            sql: sql.to_string(),
            approved_by: None,
            created_at: now(),
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

impl NexqlDesktopApp {
    pub(super) fn database_name(&self) -> String {
        self.live()
            .map(|l| crate::dba::database_name(l.session.params()))
            .unwrap_or_else(|| "postgres".into())
    }

    /// The selected SQL, or the statement the caret is on, along with its tab
    /// id and byte range in the tab text.
    pub(super) fn active_sql_span(
        &self,
        whole_tab: bool,
        cx: &Context<Self>,
    ) -> Option<(Uuid, String, std::ops::Range<usize>)> {
        let tab = self.tabs.get(self.active_tab)?.id;
        let editor = self.editor.read(cx);
        let text = editor.value().to_string();
        if whole_tab {
            if text.trim().is_empty() {
                return None;
            }
            let len = text.len();
            return Some((tab, text, 0..len));
        }
        let selected = editor.selected_range();
        if let Some(part) = text.get(selected.clone())
            && !part.trim().is_empty()
        {
            return Some((tab, text, selected));
        }
        match statement_at(&text, selected.end) {
            Ok(Some(statement)) => Some((tab, text, statement.start_byte..statement.end_byte)),
            _ => None,
        }
    }

    /// The pane a run of `origin` with `sent` writes to.
    fn run_pane(&self, origin: Origin, sent: Option<&SentSql>) -> PaneKey {
        match origin {
            Origin::Notebook(_) => PaneKey::Shared,
            _ => match sent {
                Some(sent) => PaneKey::Tab(sent.tab),
                None if self.background || self.pane_hidden => self.ws.pane_key,
                None => self.current_pane_key(),
            },
        }
    }

    /// Pre-checks connection/busy/staging before opening a parameter prompt.
    fn can_start_run(&mut self, origin: Origin, cx: &mut Context<Self>) -> bool {
        let can_connect = matches!(self.ws.conn, ConnState::Offline) && self.ws.profile.is_some();
        if self.live().is_none()
            && !matches!(self.ws.conn, ConnState::Disconnected(_))
            && !can_connect
        {
            self.warn("Not connected. Choose a connection in the sidebar.", cx);
            return false;
        }
        if self.ws.running.is_some() || self.ws.committing() {
            self.warn("A query is already running. Cancel it or wait for it.", cx);
            return false;
        }
        let pane = self.run_pane(origin, None);
        if self
            .ws
            .pane_by_key(pane)
            .is_some_and(|pane| !pane.staging.is_empty())
            && origin != Origin::Explain
        {
            self.warn(
                "You have staged edits. Commit or discard them before running something else.",
                cx,
            );
            return false;
        }
        true
    }

    /// The selected SQL, or the statement the caret is on.
    pub(super) fn sql_to_run(&self, cx: &Context<Self>) -> String {
        let editor = self.editor.read(cx);
        let text = editor.value().to_string();
        let selected = editor.selected_range();
        if let Some(part) = text.get(selected.clone())
            && !part.trim().is_empty()
        {
            return part.to_string();
        }
        match statement_at(&text, selected.end) {
            Ok(Some(statement)) => statement.sql,
            _ => String::new(),
        }
    }

    /// Runs the selection, or the statement the caret is on.
    pub(super) fn run_active_sql(&mut self, cx: &mut Context<Self>) {
        self.run_tab_span(false, cx);
    }

    /// Runs every statement of the active tab, wherever the caret is.
    pub(super) fn run_whole_tab(&mut self, cx: &mut Context<Self>) {
        self.run_tab_span(true, cx);
    }

    fn run_tab_span(&mut self, whole_tab: bool, cx: &mut Context<Self>) {
        if !self.tab_matches(cx) {
            return;
        }
        let Some((tab, text, range)) = self.active_sql_span(whole_tab, cx) else {
            self.execute_tab_sql(String::new(), None, cx);
            return;
        };
        let written = text.get(range.clone()).unwrap_or_default().to_string();
        if self.env.settings.ask_parameters {
            let found = crate::sql_params::scan(&written);
            if !found.is_empty() {
                if !self.can_start_run(Origin::Editor, cx) {
                    return;
                }
                self.open_params_prompt(ParamRunKind::Run, tab, text, range, found, cx);
                return;
            }
        }
        let sent = SentSql::copied(tab, text, range);
        self.execute_tab_sql(written, Some(sent), cx);
    }

    pub(super) fn execute_tab_sql(
        &mut self,
        sql: String,
        sent: Option<SentSql>,
        cx: &mut Context<Self>,
    ) {
        self.ws.notebook_queue.clear();
        if self.run_with_sent(sql, self.ws.access_mode, Origin::Editor, sent, cx) {
            self.show_result_tab(ResultTab::Results);
        }
    }

    /// Runs the shown result's query again with `clause` as an extra WHERE
    /// condition. See [`super::grid_filter_bar`].
    pub(super) fn apply_result_where(&mut self, clause: String, cx: &mut Context<Self>) {
        self.apply_where_condition(clause, cx);
    }

    pub(super) fn explain_active_sql(&mut self, analyze: bool, cx: &mut Context<Self>) {
        if !self.tab_matches(cx) {
            return;
        }
        let Some((tab, text, range)) = self.active_sql_span(false, cx) else {
            self.execute_explain_sql(String::new(), None, analyze, cx);
            return;
        };
        let written = text.get(range.clone()).unwrap_or_default().to_string();
        if self.env.settings.ask_parameters {
            let found = crate::sql_params::scan(&written);
            if !found.is_empty() {
                if !self.can_start_run(Origin::Explain, cx) {
                    return;
                }
                self.open_params_prompt(
                    ParamRunKind::Explain { analyze },
                    tab,
                    text,
                    range,
                    found,
                    cx,
                );
                return;
            }
        }
        let sent = SentSql::copied(tab, text, range);
        self.execute_explain_sql(written, Some(sent), analyze, cx);
    }

    pub(super) fn execute_explain_sql(
        &mut self,
        sql: String,
        sent: Option<SentSql>,
        analyze: bool,
        cx: &mut Context<Self>,
    ) {
        // Analyze really executes, so it always runs inside a read-only
        // transaction.
        let mode = if analyze {
            AccessMode::Read
        } else {
            self.ws.access_mode
        };
        match explain_statement(&sql, analyze) {
            Ok(explain) => {
                let sent = sent.map(|s| s.explained(&sql, &explain));
                if self.run_with_sent(explain, mode, Origin::Explain, sent, cx) {
                    self.ws.explain_text = "Explaining...".into();
                    self.show_result_tab(ResultTab::Explain);
                }
            }
            Err(why) => self.warn(why, cx),
        }
    }

    pub(super) fn reset_results(&mut self, cx: &mut Context<Self>) {
        self.ws.pane.staging.clear();
        self.ws.pane.staging_preview = None;
        self.ws.pane.edit_target = None;
        self.ws.pane.key_links = Default::default();
        self.ws.pane.edit_blocked = "Run a query on one table to edit its rows.".into();
        self.ws.pane.selected_cell = None;
        self.ws.pane.grid_stats = None;
        self.ws.pane.last_block = None;
        self.ws.pane.committing = false;
        self.ws.pane.outcomes.clear();
        self.ws.pane.results_gen = self.next_results_gen();
        self.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().clear();
            table.refresh(cx);
            cx.notify();
        });
    }

    /// Clears the results of every pane in the workspace, for a disconnect.
    pub(super) fn reset_all_results(&mut self, cx: &mut Context<Self>) {
        let keys: Vec<PaneKey> = self.ws.panes().map(|(key, _)| key).collect();
        for key in keys {
            self.in_pane(key, |app| {
                app.ws.pane.last_error = None;
                app.ws.pane.last_exec_ms = None;
                app.reset_results(cx);
            });
        }
    }

    /// Starts `sql` on the user's session. Returns false, with a message, when
    /// it cannot start.
    pub(super) fn run(
        &mut self,
        sql: String,
        mode: AccessMode,
        origin: Origin,
        cx: &mut Context<Self>,
    ) -> bool {
        self.run_with_sent(sql, mode, origin, None, cx)
    }

    /// Starts `sql` on the user's session, optionally tracking `sent` so
    /// errors jump back into the editor and history/audit never store parameter
    /// values.
    pub(super) fn run_with_sent(
        &mut self,
        sql: String,
        mode: AccessMode,
        origin: Origin,
        sent: Option<SentSql>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.start_run(
            PendingRun {
                sql,
                mode,
                origin,
                sent,
                confirmed: false,
                locks_seen: false,
                watch: WatchRun::None,
            },
            cx,
        )
    }

    /// Starts a run that belongs to a watched query.
    pub(super) fn run_watch_with_sent(
        &mut self,
        sql: String,
        mode: AccessMode,
        origin: Origin,
        sent: Option<SentSql>,
        watch: WatchRun,
        cx: &mut Context<Self>,
    ) -> bool {
        self.start_run(
            PendingRun {
                sql,
                mode,
                origin,
                sent,
                confirmed: false,
                locks_seen: false,
                watch,
            },
            cx,
        )
    }

    /// Starts `run`, or puts up the question it needs first, which starts it
    /// when the answer is yes. Returns false, with a message, when neither is
    /// possible.
    pub(super) fn start_run(&mut self, run: PendingRun, cx: &mut Context<Self>) -> bool {
        let PendingRun {
            sql,
            mode,
            origin,
            sent,
            confirmed,
            locks_seen,
            watch,
        } = run;
        if sql.trim().is_empty() {
            return false;
        }
        let pane = self.run_pane(origin, sent.as_ref());
        if self.watch.is_some() && !watch.is_watch() {
            self.stop_watch("another query was run", cx);
        }
        if watch.is_watch() {
            let dropped = matches!(
                self.ws.conn,
                ConnState::Offline | ConnState::Disconnected(_)
            ) || self.live().is_none()
                || self.live().is_some_and(|l| l.session.is_closed());
            if dropped {
                self.stop_watch("the connection dropped", cx);
                return false;
            }
            if self.ws.stale {
                self.stop_watch("the profile changed", cx);
                return false;
            }
        }
        // A saved connection chosen at launch is offline: connect it first and
        // run the statement once it is up, like the reconnect below.
        if matches!(self.ws.conn, ConnState::Offline) && self.ws.profile.is_some() {
            self.log("Connecting before running…");
            self.ws.reconnect_mode = Some(self.ws.reconnect_mode.unwrap_or(self.ws.access_mode));
            self.ws.pending_run = Some(PendingRun {
                sql,
                mode,
                origin,
                sent,
                confirmed,
                locks_seen,
                watch,
            });
            self.reconnect(cx);
            return true;
        }
        if matches!(self.ws.conn, ConnState::Disconnected(_))
            || self.live().is_some_and(|l| l.session.is_closed())
        {
            if self.live().is_some_and(|l| l.session.in_transaction()) {
                self.warn(
                    "The previous connection was closed and its open transaction was lost. Reconnecting…",
                    cx,
                );
            } else {
                self.log("Connection was closed. Reconnecting before running…");
            }
            self.ws.reconnect_mode = Some(self.ws.reconnect_mode.unwrap_or(self.ws.access_mode));
            self.ws.pending_run = Some(PendingRun {
                sql,
                mode,
                origin,
                sent,
                confirmed,
                locks_seen,
                watch,
            });
            self.reconnect(cx);
            return true;
        }
        let Some(session) = self.live().map(|l| Arc::clone(&l.session)) else {
            self.warn("Not connected. Choose a connection in the sidebar.", cx);
            return false;
        };
        if self.ws.running.is_some() || self.ws.committing() {
            self.warn("A query is already running. Cancel it or wait for it.", cx);
            return false;
        }
        // Not on the old connection when nothing holds it any more.
        if self.ws.stale && self.reconnect_stale(cx) {
            self.warn(
                "The profile changed, so it is reconnecting. Nothing was run; run it again.",
                cx,
            );
            return false;
        }
        // A transaction left on a connection that is now read-only can still
        // be undone, which READ mode would otherwise refuse.
        let rollback = sql
            .trim()
            .trim_end_matches(';')
            .trim_end()
            .eq_ignore_ascii_case("rollback");
        let mode = if rollback && session.in_transaction() {
            AccessMode::Write
        } else {
            mode
        };
        if self
            .ws
            .pane_by_key(pane)
            .is_some_and(|pane| !pane.staging.is_empty())
            && origin != Origin::Explain
        {
            self.warn(
                "You have staged edits. Commit or discard them before running something else.",
                cx,
            );
            return false;
        }
        // A shortcut or the assistant, while the last run is still looked up.
        if self
            .ws
            .lock_forecast
            .as_ref()
            .is_some_and(|p| !p.is_shown())
        {
            self.log("Not run: the locks of the last statement are still being read.");
            return false;
        }
        // A shortcut or the assistant, while a dialog waits for an answer.
        if self.ws.whole_table.is_some()
            || self.ws.dry_run.is_some()
            || self.ws.lock_forecast.is_some()
        {
            self.log("Not run: answer the open question first.");
            return false;
        }
        if !confirmed {
            let changes = self.changes_to_confirm(&sql, mode, origin);
            if !changes.is_empty() {
                let run = PendingRun {
                    sql,
                    mode,
                    origin,
                    sent,
                    confirmed,
                    locks_seen,
                    watch,
                };
                self.ask_whole_table(run, changes, cx);
                return true;
            }
        }
        if !locks_seen {
            let entries = self.locks_to_check(&sql, mode, origin, confirmed);
            if !entries.is_empty() {
                let run = PendingRun {
                    sql,
                    mode,
                    origin,
                    sent,
                    confirmed,
                    locks_seen,
                    watch,
                };
                self.check_locks(Some(run), entries, cx);
                return true;
            }
        }
        if watch.replaces_rows() {
            self.in_pane(pane, |app| app.prepare_repeat_start());
        } else if origin != Origin::Explain {
            self.in_pane(pane, |app| app.reset_results(cx));
        }
        if !matches!(origin, Origin::Notebook(_)) {
            self.ws.notebook_run = None;
        }

        if matches!(origin, Origin::Editor | Origin::Explain) {
            self.clear_query_error(cx);
        }
        let recorded_sql = sent
            .as_ref()
            .map(|s| s.recorded(&sql))
            .unwrap_or_else(|| sql.clone());

        // The columns hidden or moved in this tab before. A repeat has them, and
        // setting them would drop the selected block.
        if origin != Origin::Explain && !watch.replaces_rows() {
            let result_tab = match (&sent, origin) {
                (Some(sent), _) => Some(sent.tab),
                (None, Origin::Editor) => {
                    self.ws.pane_by_key(pane).and_then(|pane| pane.result_tab)
                }
                (None, _) => None,
            };
            let saved = result_tab
                .and_then(|id| self.tabs.iter().find(|t| t.id == id))
                .and_then(|t| t.columns.clone());
            self.in_pane(pane, |app| {
                app.ws.pane.result_tab = result_tab;
                app.ws.pane.table.update(cx, |table, _| {
                    table.delegate_mut().set_saved_columns(saved);
                });
            });
        }

        let id = Uuid::new_v4();
        let started = Instant::now();
        self.ws.running = Some(Running {
            id,
            started,
            origin,
            watch,
            pane,
            old_rows: watch.replaces_rows(),
            keep: None,
            sql: sql.clone(),
            sent,
            statement: 0,
            plan: String::new(),
            rows: 0,
        });
        if watch.is_watch()
            && let Some(watch) = self.watch.as_mut()
        {
            watch.run_id = Some(id);
        }
        self.start_run_ticker(cx);
        self.in_pane(pane, |app| app.ws.pane.last_error = None);
        self.clear_mode_offer();

        let workspace = self.ws.id;
        let events = self.events.clone();
        let store = Arc::clone(&self.env.state_store);
        let profile = self.ws.profile.clone().unwrap_or_default();
        let database = self.database_name();
        let statement_count = pg_query::split_with_scanner(&sql).map_or(1, |s| s.len().max(1));
        let (max_rows, stop_early) = self.row_limit_for(origin, mode, watch);
        let script_options = ScriptOptions {
            max_rows,
            stop_early,
            commit_mode: if matches!(origin, Origin::Explain | Origin::Maintenance) {
                CommitMode::Auto
            } else {
                self.ws.commit_mode
            },
            bypass_timeout: origin == Origin::Maintenance,
        };
        let had_transaction = session.in_transaction();

        self.env.runtime.spawn(async move {
            let (tx, mut rx) = mpsc::channel(32);
            let forward = {
                let events = events.clone();
                tokio::spawn(async move {
                    while let Some(event) = rx.recv().await {
                        let _ = events.send(UiEvent::Query {
                            workspace,
                            id,
                            event,
                        });
                    }
                })
            };
            let result = session
                .execute_script_with_options(id, &sql, mode, script_options, tx)
                .await;
            let _ = forward.await;

            let duration = started.elapsed();
            if origin != Origin::Explain && !watch.replaces_rows() {
                let _ = store.record_history(&NewHistoryEntry {
                    profile_id: profile.clone(),
                    database_name: database.clone(),
                    sql: recorded_sql.clone(),
                    statement_count: statement_count as i64,
                    duration_ms: duration.as_millis() as i64,
                    row_count: None,
                    succeeded: result.is_ok(),
                    // Only the error code: messages can quote row values.
                    error_code: result.as_ref().err().map(EngineError::history_code),
                    created_at: now(),
                });
            }
            if mode != AccessMode::Read && ensure_read_only(&sql).is_err() {
                let action = if result.is_ok() { "sql" } else { "sql_failed" };
                if let Err(why) = audit(&store, &profile, &database, mode, action, &recorded_sql) {
                    let _ = events.send(UiEvent::ToolLog {
                        workspace,
                        line: format!("Audit log failed: {why}"),
                    });
                }
            }
            if result.is_ok()
                && let Ok(fingerprint) = pg_query::fingerprint(&sql, 0, 0)
            {
                let _ =
                    store.update_baseline(&fingerprint.hex, duration.as_secs_f64() * 1000.0, now());
            }

            let _ = events.send(UiEvent::QueryDone {
                workspace,
                id,
                result: result.map_err(|e| {
                    let (position, summary) = match &e {
                        EngineError::Database(info) => (
                            info.position,
                            format!("{} {}: {}", info.severity, info.code, info.message),
                        ),
                        _ => (None, e.to_string()),
                    };
                    let connection_lost = e.is_connection_lost();
                    QueryFailure {
                        read_only: blocked_by_read_mode(&e, mode),
                        connection_lost,
                        transaction_lost: connection_lost && had_transaction,
                        message: e.to_string(),
                        summary,
                        position,
                    }
                }),
            });
        });
        cx.notify();
        true
    }

    /// Keeps the old grid on screen while a repeat runs, without editing it.
    pub(super) fn prepare_repeat_start(&mut self) {
        self.ws.pane.edit_target = None;
        self.ws.pane.key_links = Default::default();
        self.ws.pane.edit_blocked = "Results are being refreshed…".into();
    }

    /// Takes the old rows of a watched query away, and remembers how the grid
    /// looked for when the new ones are in.
    fn replace_watched_rows(&mut self, cx: &mut Context<Self>) {
        let keep = self.capture_watch_keep(cx);
        self.reset_results(cx);
        if let Some(running) = self.ws.running.as_mut() {
            running.keep = Some(keep);
        }
    }

    /// Redraws the elapsed time once a second while the workspace on screen runs.
    pub(super) fn start_run_ticker(&mut self, cx: &mut Context<Self>) {
        self.run_ticker_epoch += 1;
        let epoch = self.run_ticker_epoch;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
                let alive = this.update(cx, |app, cx| {
                    if app.run_ticker_epoch != epoch {
                        return false;
                    }
                    let Some(running) = app.ws.running.as_ref() else {
                        return false;
                    };
                    if !elapsed_text(running.started.elapsed()).is_empty() {
                        cx.notify();
                    }
                    true
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn on_query_event(&mut self, id: Uuid, event: QueryEvent, cx: &mut Context<Self>) {
        let Some(running) = self.ws.running.as_mut().filter(|r| r.id == id) else {
            return;
        };
        let explaining = running.origin == Origin::Explain;
        let watch = running.watch;
        // Not on `StatementStarted`: until there is an answer the old rows stay.
        let answers = matches!(
            event,
            QueryEvent::Columns { .. } | QueryEvent::CommandComplete { .. }
        );
        if answers && std::mem::take(&mut running.old_rows) {
            self.replace_watched_rows(cx);
        }
        let Some(running) = self.ws.running.as_mut() else {
            return;
        };
        match event {
            QueryEvent::StatementStarted { index, .. } => {
                running.statement = index;
            }
            QueryEvent::Finished => {}
            QueryEvent::Columns { index, schema } => {
                if explaining {
                    return;
                }
                // The result set remembers its statement so that it can be
                // edited and refreshed on its own.
                let sql = self.statement_sql(index).unwrap_or_default();
                let result = self.ws.pane.table.update(cx, |table, cx| {
                    let result = table.delegate_mut().begin_result(index, sql, schema);
                    table.refresh(cx);
                    cx.notify();
                    result
                });
                if let Err(err) = result {
                    self.log(format!("Could not store results: {err}"));
                }
            }
            QueryEvent::Page { index, page } => {
                running.rows += page.row_count;
                if explaining {
                    for row in 0..page.row_count {
                        if let Some(Some(line)) = page.text_at(row, 0) {
                            running.plan.push_str(&line);
                        }
                    }
                    return;
                }
                let result = self.ws.pane.table.update(cx, |table, cx| {
                    let result = table.delegate_mut().push_page(index, page);
                    cx.notify();
                    result
                });
                if let Err(err) = result {
                    self.log(format!("Could not store results: {err}"));
                }
            }
            QueryEvent::Truncated { index, limit } => {
                if explaining {
                    return;
                }
                self.ws.pane.table.update(cx, |table, cx| {
                    table.delegate_mut().mark_truncated(index, limit);
                    cx.notify();
                });
                self.ws.pane.result_snapshot.replace(None);
                if watch != WatchRun::Repeat {
                    self.log(format!(
                        "Statement {}: {}.",
                        index + 1,
                        crate::row_limit::truncated_label(limit)
                    ));
                }
            }
            QueryEvent::CommandComplete {
                index,
                rows_affected,
            } => {
                if explaining {
                    return;
                }
                let has_rows = self
                    .ws
                    .pane
                    .table
                    .read(cx)
                    .delegate()
                    .results()
                    .iter()
                    .any(|r| r.statement_index == index);
                if has_rows {
                    if watch != WatchRun::Repeat {
                        self.log(format!(
                            "Statement {} finished ({rows_affected} rows).",
                            index + 1
                        ));
                    }
                } else {
                    let sql = self.statement_sql(index).unwrap_or_default();
                    let summary = outcome_summary(&sql, rows_affected);
                    if watch != WatchRun::Repeat {
                        self.log(format!("Statement {}: {summary}.", index + 1));
                    }
                    self.ws.pane.outcomes.push(Outcome {
                        statement_index: index,
                        sql,
                        summary,
                    });
                }
            }
        }
    }

    pub(super) fn on_query_done(
        &mut self,
        id: Uuid,
        result: Result<(), QueryFailure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(running) = self.ws.running.take_if(|r| r.id == id) else {
            return;
        };
        let (origin, started, ok, watch) = (
            running.origin,
            running.started,
            result.is_ok(),
            running.watch,
        );
        let repeat = watch == WatchRun::Repeat;
        let elapsed = running.started.elapsed().as_millis();
        self.ws.pane.last_exec_ms = Some(elapsed);
        if !repeat {
            crate::telemetry::track(
                "query_executed",
                &[
                    ("success", result.is_ok().into()),
                    (
                        "durationBucket",
                        crate::telemetry::duration_bucket(elapsed).into(),
                    ),
                    (
                        "resultSizeBucket",
                        crate::telemetry::row_bucket(running.rows as u64).into(),
                    ),
                ],
            );
        }
        if running.origin != Origin::Explain {
            self.ws.pane.last_sql = running.sql.clone();
        }
        if !repeat {
            self.history_rows = self.env.state_store.list_history(50).unwrap_or_default();
            self.refresh_history_search(cx);
            self.publish(super::windows::Change::History);
        }

        match result {
            Ok(()) => match running.origin {
                Origin::Explain => {
                    self.ws.explain_text = pretty_plan(&running.plan);
                    self.refresh_parsed_explain();
                }
                Origin::Editor => {
                    self.resolve_edit_target(cx);
                    if self.ws.schema_read && crate::ddl_more::changes_schema(&running.sql) {
                        self.load_catalog();
                    }
                }
                Origin::Notebook(id) => {
                    // The notebook may have moved to another connection.
                    let mine = self.notebook_conn.as_ref() == Some(&self.ws.key());
                    let id = if mine { id } else { Uuid::nil() };
                    let output = self.cell_output(&running.sql, cx);
                    if let Some(cell) = self.notebook.cells.iter_mut().find(|c| c.id == id) {
                        cell.status = CellRunStatus::Ok {
                            rows: running.rows,
                            duration_ms: elapsed,
                        };
                        cell.output = output;
                    }
                    self.resolve_edit_target(cx);
                    if self.ws.edit_after.take() == Some(id) {
                        self.open_rows_for_edit(cx);
                    }
                    self.run_next_notebook_cell(cx);
                }
                Origin::Maintenance => {
                    self.ws.dba.log("Maintenance finished.".into());
                    // Sizes and statistics may have changed.
                    if self.ws.schema_read {
                        self.load_catalog();
                    } else {
                        self.reload_server_groups();
                    }
                }
            },
            Err(failure) => {
                self.ws.pane.last_error = Some(failure.message.clone());
                match running.origin {
                    Origin::Explain => self.ws.explain_text = failure.message.clone(),
                    Origin::Notebook(id) => {
                        let mine = self.notebook_conn.as_ref() == Some(&self.ws.key());
                        if mine
                            && let Some(cell) = self.notebook.cells.iter_mut().find(|c| c.id == id)
                        {
                            cell.status = CellRunStatus::Error(failure.message.clone());
                            cell.output = None;
                        }
                        self.ws.edit_after = None;
                        self.ws.notebook_queue.clear();
                    }
                    Origin::Maintenance => self.ws.dba.log(failure.message.clone()),
                    Origin::Editor => {}
                }
                let mark = running
                    .sent
                    .as_ref()
                    .zip(failure.position)
                    .and_then(|(sent, pos)| {
                        self.record_query_error(
                            sent,
                            &running.sql,
                            running.statement,
                            pos,
                            failure.summary.clone(),
                            cx,
                        )
                    });
                self.log_with_mark(format!("Query error: {}", failure.message), mark);
                if failure.connection_lost {
                    self.mark_disconnected(failure.message.clone(), failure.transaction_lost, cx);
                }
                if running.origin != Origin::Explain && !repeat {
                    self.show_result_tab(ResultTab::Messages);
                }
                if failure.read_only
                    && matches!(running.origin, Origin::Editor | Origin::Notebook(_))
                {
                    self.offer_mode(
                        AccessMode::Write,
                        "This statement can change data. Nothing was changed.",
                        Some(BlockedRun {
                            sql: running.sql,
                            origin: running.origin,
                            sent: running.sent,
                        }),
                        cx,
                    );
                }
            }
        }
        // After the match, which may have started the next cell of a Run all.
        if watch.replaces_rows() {
            if !ok {
                self.resolve_edit_target(cx);
            }
            if let Some(keep) = running.keep {
                self.restore_watch_keep(keep, window, cx);
            }
        }
        if !repeat {
            self.notify_run_ended(origin, started, ok, window, cx);
        }
        self.watch_run_ended(id, ok, cx);
        self.refresh_grid_stats(cx);
        self.on_grid_view_changed(cx);
    }

    /// The row limit for a run, from the profile's own Max rows or the
    /// default setting. Explain and maintenance run without one.
    pub(super) fn row_limit_for(
        &self,
        origin: Origin,
        mode: AccessMode,
        watch: WatchRun,
    ) -> (Option<usize>, bool) {
        if matches!(origin, Origin::Explain | Origin::Maintenance) {
            return (None, false);
        }
        if let WatchRun::LoadMore(limit) = watch {
            return (limit, mode == AccessMode::Read);
        }
        if let Some(limit) = self.ws.max_rows.filter(|&n| n > 0) {
            return (Some(limit), true);
        }
        let default = self.env.settings.default_row_limit as usize;
        if default == 0 {
            (None, false)
        } else {
            (Some(default), mode == AccessMode::Read)
        }
    }

    /// The first rows of the last result with columns, for a notebook
    /// cell's output.
    fn cell_output(&self, sql: &str, cx: &Context<Self>) -> Option<crate::notebook::CellOutput> {
        let table = self.ws.pane.table.read(cx);
        let results = table.delegate().results();
        let set = results.iter().rev().find(|r| !r.schema.is_empty())?;
        // The statement of that result, when the cell held several.
        let sql = split_statements(sql)
            .ok()
            .and_then(|s| s.get(set.statement_index).map(|s| s.sql.clone()))
            .unwrap_or_else(|| sql.to_string());
        Some(result_snapshot(set, sql))
    }

    /// The active result set, for the results panel's chart, transpose,
    /// stats and pivot views. Cached until the results change.
    pub(super) fn active_snapshot(
        &self,
        cx: &Context<Self>,
    ) -> Option<std::rc::Rc<crate::notebook::CellOutput>> {
        let delegate = self.ws.pane.table.read(cx).delegate();
        let set = delegate.active()?;
        if set.schema.is_empty() {
            return None;
        }
        let key = (
            self.ws.pane.results_gen,
            delegate.active_index(),
            delegate.results().len(),
            set.total_rows(),
        );
        if let Some((k, out)) = self.ws.pane.result_snapshot.borrow().as_ref()
            && *k == key
        {
            return Some(std::rc::Rc::clone(out));
        }
        let sql = self
            .ws
            .running_here()
            .map(|r| r.sql.clone())
            .unwrap_or_else(|| self.ws.pane.last_sql.clone());
        let sql = if delegate.shows_earlier() {
            set.sql.clone()
        } else {
            split_statements(&sql)
                .ok()
                .and_then(|s| s.get(set.statement_index).map(|s| s.sql.clone()))
                .unwrap_or(sql)
        };
        let out = std::rc::Rc::new(result_snapshot(set, sql));
        *self.ws.pane.result_snapshot.borrow_mut() = Some((key, std::rc::Rc::clone(&out)));
        Some(out)
    }

    /// The text of statement `index` in what was last sent.
    fn statement_sql(&self, index: usize) -> Option<String> {
        let sql = &self.ws.running.as_ref()?.sql;
        split_statements(sql)
            .ok()?
            .get(index)
            .map(|s| s.sql.clone())
    }

    pub(super) fn cancel_running(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.ws.running.as_ref().map(|r| r.id) else {
            return;
        };
        if self
            .watch
            .as_ref()
            .is_some_and(|w| w.connection == self.ws.key())
        {
            self.stop_watch("the run was cancelled", cx);
        }
        self.ws.notebook_queue.clear();
        let workspace = self.ws.id;
        let registry = self.registry.clone();
        let events = self.events.clone();
        self.env.runtime.spawn(async move {
            if let Err(err) = registry.cancel(id).await {
                let _ = events.send(UiEvent::ToolLog {
                    workspace,
                    line: format!("Cancel failed: {err}"),
                });
            }
        });
        self.log("Cancel requested.");
        cx.notify();
    }

    /// The statement to run again for more rows, and where it was cut. Only in
    /// READ, for SQL that changes nothing, and when it is the only result: the
    /// others of a script would go with it.
    pub(super) fn cut_result(&self, cx: &Context<Self>) -> Option<(String, usize)> {
        let delegate = self.ws.pane.table.read(cx).delegate();
        let [set] = delegate.results() else {
            return None;
        };
        if delegate.shows_earlier() {
            return None;
        }
        let limit = set.truncated_at?;
        (self.ws.access_mode == AccessMode::Read && ensure_read_only(&set.sql).is_ok())
            .then(|| (set.sql.clone(), limit))
    }

    /// Runs the statement of a cut result again with ten times the limit, or
    /// without one. The rows on screen stay until the new ones arrive.
    pub(super) fn load_more_result(&mut self, all: bool, cx: &mut Context<Self>) {
        let Some((sql, limit)) = self.cut_result(cx) else {
            return;
        };
        let limit = (!all).then(|| limit.saturating_mul(10));
        self.start_run(
            PendingRun {
                sql,
                mode: AccessMode::Read,
                origin: Origin::Editor,
                sent: None,
                confirmed: false,
                locks_seen: false,
                watch: WatchRun::LoadMore(limit),
            },
            cx,
        );
    }

    /// What an export or a copy of the result on screen says when it was cut.
    pub(super) fn cut_note(&self, cx: &Context<Self>) -> String {
        self.ws
            .pane
            .table
            .read(cx)
            .delegate()
            .active()
            .and_then(|r| r.truncated_at)
            .map(|limit| format!(" ({})", crate::row_limit::truncated_note(limit)))
            .unwrap_or_default()
    }

    /// Toggles Auto commit / Manual commit for the active connection.
    pub(super) fn toggle_commit_mode(&mut self, cx: &mut Context<Self>) {
        let next = match self.ws.commit_mode {
            CommitMode::Auto => CommitMode::Manual,
            CommitMode::Manual => CommitMode::Auto,
        };
        self.ws.commit_mode = next;
        match next {
            CommitMode::Manual => {
                if self
                    .live()
                    .is_some_and(|l| !l.session.capabilities().supports_session_set)
                {
                    self.warn(
                        "Manual commit enabled. On a transaction pooler, an open transaction holds a pooled server connection until you Commit or Rollback.",
                        cx,
                    );
                } else {
                    self.log("Commit mode is now Manual commit.");
                }
            }
            CommitMode::Auto => {
                if self.live().is_some_and(|l| l.session.in_transaction()) {
                    self.log(
                        "Switched to Auto commit. The open transaction stays open until you Commit or Rollback.",
                    );
                } else {
                    self.log("Commit mode is now Auto commit.");
                }
            }
        }
        cx.notify();
    }

    /// Commits the open transaction on the active connection.
    pub(super) fn commit_transaction(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.live() else {
            self.warn("Not connected.", cx);
            return;
        };
        if !live.session.in_transaction() {
            self.warn("No transaction is open on this connection.", cx);
            return;
        }
        if live.session.tx_aborted() {
            self.warn(
                "The open transaction failed and can only be rolled back.",
                cx,
            );
            return;
        }
        if self.ws.access_mode == AccessMode::Read {
            self.offer_mode(
                AccessMode::Write,
                "Switch to WRITE or ADMIN to commit the open transaction, or click Rollback.",
                None,
                cx,
            );
            return;
        }
        self.run("COMMIT".into(), self.ws.access_mode, Origin::Editor, cx);
    }

    /// Rolls back the open transaction on the active connection.
    pub(super) fn rollback_transaction(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.live() else {
            self.warn("Not connected.", cx);
            return;
        };
        if !live.session.in_transaction() {
            self.warn("No transaction is open on this connection.", cx);
            return;
        }
        let mode = if self.ws.access_mode == AccessMode::Read {
            AccessMode::Write
        } else {
            self.ws.access_mode
        };
        self.run("ROLLBACK".into(), mode, Origin::Editor, cx);
    }

    pub(super) fn show_result(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.ws.pane.staging.is_empty() {
            self.warn(
                "Commit or discard staged edits before switching result.",
                cx,
            );
            return;
        }
        self.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().set_active(index);
            table.refresh(cx);
            cx.notify();
        });
        self.ws.pane.selected_cell = None;
        self.resolve_edit_target(cx);
        cx.notify();
    }

    /// Keeps the result at `index` when this tab runs something else, or lets
    /// it go.
    pub(super) fn toggle_result_pin(&mut self, index: usize, cx: &mut Context<Self>) {
        let (before, done) = self.ws.pane.table.update(cx, |table, cx| {
            let before = table.delegate().active().map(|set| set.ran_at);
            let done = table.delegate_mut().toggle_result_pin(index);
            table.refresh(cx);
            cx.notify();
            (before, done)
        });
        if !done {
            self.warn(
                format!(
                    "A tab keeps up to {} pinned results. Unpin one first.",
                    crate::grid::MAX_PINS
                ),
                cx,
            );
            return;
        }
        self.ws.pane.result_snapshot.replace(None);
        let shown = self.ws.pane.table.read(cx).delegate().active();
        if shown.map(|set| set.ran_at) != before {
            self.ws.pane.selected_cell = None;
            self.resolve_edit_target(cx);
        }
        cx.notify();
    }

    /// Works out whether the visible result maps onto one table with a primary
    /// key, and which foreign keys can be followed from it.
    pub(super) fn resolve_edit_target(&mut self, cx: &Context<Self>) {
        self.ws.pane.edit_target = None;
        self.ws.pane.key_links = Default::default();
        // Its rows can be older than what the table holds now.
        if self.ws.pane.table.read(cx).delegate().shows_earlier() {
            self.ws.pane.edit_blocked = "Pinned result. Run the query again to edit.".into();
            return;
        }
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        let (events, workspace) = (self.events.clone(), self.ws.id);
        let delegate = self.ws.pane.table.read(cx).delegate();
        let result_index = delegate.active_index();
        let Some((sql, schema)) = delegate.active().map(|r| (r.sql.clone(), r.schema.clone()))
        else {
            return;
        };
        let request = LinkRequest {
            workspace,
            result_index,
            pane: self.ws.pane_key,
            run: self.ws.pane.results_gen,
        };
        // A transaction pooler does not report where columns come from, so
        // the table is read from FROM and the columns from the select list.
        let pooled = meta.capabilities().effective_mode == PoolerMode::Transaction
            && schema.iter().all(|c| c.table_oid.is_none());
        if pooled {
            match editable_source_table(&sql) {
                Err(why) => self.ws.pane.edit_blocked = format!("Read-only result: {why}."),
                Ok(source) => {
                    self.ws.pane.edit_blocked = "Checking the table's primary key...".into();
                    self.env.runtime.spawn(async move {
                        let resolved = async {
                            let oid = catalog::resolve_relation_oid(
                                &meta,
                                source.schema.as_deref(),
                                &source.name,
                            )
                            .await
                            .map_err(|e| e.to_string())?
                            .ok_or_else(|| format!("table {} was not found", source.name))?;
                            let info = catalog::table_info(&meta, oid)
                                .await
                                .map_err(|e| e.to_string())?;
                            let mapped = infer_column_origins(&sql, &schema, &info)?;
                            let rules =
                                column_rules(&meta, oid).await.map_err(|e| e.to_string())?;
                            Ok::<_, String>((build_edit_target(&info, &mapped, &rules), mapped))
                        }
                        .await;
                        let (target, mapped) = match resolved {
                            Ok((target, mapped)) => (target, Some(mapped)),
                            Err(why) => (Err(why), None),
                        };
                        let _ = events.send(UiEvent::EditTarget {
                            workspace,
                            pane: request.pane,
                            results_gen: request.run,
                            result_index,
                            sql,
                            target,
                        });
                        if let Some(mapped) = mapped {
                            read_links(meta, events, request, mapped).await;
                        }
                    });
                }
            }
            return;
        }
        match editable_table_oid(&sql, &schema) {
            Err(why) => {
                self.ws.pane.edit_blocked = format!("Read-only result: {why}.");
                // A join is read-only, but its keys can still be followed.
                self.env
                    .runtime
                    .spawn(read_links(meta, events, request, schema));
            }
            Ok(oid) => {
                self.ws.pane.edit_blocked = "Checking the table's primary key...".into();
                self.env.runtime.spawn(async move {
                    let target = async {
                        let info = catalog::table_info(&meta, oid).await?;
                        let rules = column_rules(&meta, oid).await?;
                        Ok::<_, EngineError>(build_edit_target(&info, &schema, &rules))
                    }
                    .await
                    .unwrap_or_else(|err| Err(err.to_string()));
                    let _ = events.send(UiEvent::EditTarget {
                        workspace,
                        pane: request.pane,
                        results_gen: request.run,
                        result_index,
                        sql,
                        target,
                    });
                    read_links(meta, events, request, schema).await;
                });
            }
        }
    }

    pub(super) fn on_edit_target(
        &mut self,
        results_gen: u64,
        result_index: usize,
        sql: &str,
        target: Result<nexql_desktop_engine::EditTarget, String>,
        cx: &mut Context<Self>,
    ) {
        if results_gen != self.ws.pane.results_gen {
            return;
        }
        // These rows are about to be replaced, so an edit would be lost.
        if self
            .ws
            .running_here()
            .is_some_and(|r| r.watch.replaces_rows())
        {
            return;
        }
        // The user may have moved to another result while we were asking.
        let still_showing = {
            let delegate = self.ws.pane.table.read(cx).delegate();
            delegate.active_index() == result_index
                && delegate.active().is_some_and(|r| r.sql == sql)
        };
        if !still_showing {
            return;
        }
        match target {
            Ok(target) => self.ws.pane.edit_target = Some(target),
            Err(why) => self.ws.pane.edit_blocked = format!("Read-only result: {why}."),
        }
    }

    pub(super) fn select_cell(
        &mut self,
        row: usize,
        col: usize,
        start_editing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ws.pane.selected_cell = Some((row, col));
        let place = self.ws.pane.table.read(cx).delegate().layout().place(col);
        self.ws.pane.table.update(cx, |table, cx| {
            table
                .delegate_mut()
                .set_selected_display(place.map(|place| (row, place)));
            cx.notify();
        });
        let value = self.ws.cell_value(row, col, cx).flatten();
        if start_editing {
            self.ws.pane.edit_mode = true;
            let allowed = self
                .value_edit_blocked_for_cell(row, col, value.as_deref(), cx)
                .is_none();
            self.open_value_panel_for_edit(allowed);
        } else {
            self.reset_value_panel();
        }
        if !self.background && !self.pane_hidden {
            self.cell_edit_input.update(cx, |input, cx| {
                input.set_value(value.unwrap_or_default(), window, cx);
            });
        }
        self.refresh_grid_stats(cx);
        cx.notify();
    }

    /// Recomputes the status bar summary from the block or selected cell.
    /// Runs when the selection changes, never on every frame.
    pub(super) fn refresh_grid_stats(&mut self, cx: &mut Context<Self>) {
        let stats = {
            let delegate = self.ws.pane.table.read(cx).delegate();
            if delegate.block().is_some() {
                delegate.block_stats()
            } else if let Some((_, col)) = self.ws.pane.selected_cell {
                delegate.column_stats(col)
            } else {
                None
            }
        };
        self.ws.pane.grid_stats = stats;
    }

    /// Keeps the status bar and screen reader in step with the table entity.
    pub(super) fn on_grid_table_changed(&mut self, cx: &mut Context<Self>) {
        let (block, size, version) = {
            let delegate = self.ws.pane.table.read(cx).delegate();
            (
                delegate.block(),
                delegate.block_size(),
                delegate.view_version(),
            )
        };
        if version != self.ws.pane.grid_version {
            self.ws.pane.grid_version = version;
            self.on_grid_view_changed(cx);
            self.refresh_grid_stats(cx);
        }
        if block != self.ws.pane.last_block {
            self.ws.pane.last_block = block;
            if block.is_some() {
                self.announce(format!("{} rows by {} columns selected", size.0, size.1));
            }
            self.refresh_grid_stats(cx);
            cx.notify();
        }
    }

    /// Keyboard keys the results grid handles before table bindings: Shift
    /// arrows extend the block, Ctrl/Cmd+A selects every shown cell and
    /// Ctrl/Cmd+C copies the selection. Returns whether the key was used.
    pub(super) fn grid_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.palette_open
            || self.active_rail != super::RailSection::Sql
            || self.active_result_tab != ResultTab::Results
            || self.ws.pane.table.read(cx).delegate().active().is_none()
            || !self.ws.pane.table.focus_handle(cx).is_focused(window)
        {
            return false;
        }
        let m = &keystroke.modifiers;
        let primary = crate::commands::primary_held(m, self.mac);
        let key = keystroke.key.as_str();
        if m.shift && !m.control && !m.alt && !m.platform {
            match key {
                "up" => {
                    self.extend_grid_block(-1, 0, cx);
                    return true;
                }
                "down" => {
                    self.extend_grid_block(1, 0, cx);
                    return true;
                }
                "left" => {
                    self.extend_grid_block(0, -1, cx);
                    return true;
                }
                "right" => {
                    self.extend_grid_block(0, 1, cx);
                    return true;
                }
                _ => {}
            }
        }
        if primary && !m.shift && !m.alt {
            match key {
                "a" => {
                    self.select_all_grid_cells(cx);
                    return true;
                }
                "c" => {
                    self.copy_grid_selection(cx);
                    return true;
                }
                _ => {}
            }
        }
        if key == "escape" && !m.modified() {
            let find_open = self
                .find
                .as_ref()
                .is_some_and(|b| b.open && b.target == super::find_bar::FindTarget::Results);
            if find_open {
                self.close_find(window, cx);
                return true;
            }
            let has_selection = {
                let table = self.ws.pane.table.read(cx);
                table.delegate().block().is_some() || table.selected_cell().is_some()
            };
            if !has_selection {
                return false;
            }
            self.ws.pane.table.update(cx, |table, cx| {
                table.delegate_mut().clear_block();
                table.clear_selection(cx);
                cx.notify();
            });
            self.ws.pane.selected_cell = None;
            self.ws.pane.grid_stats = None;
            self.cell_edit_input
                .update(cx, |input, cx| input.set_value("", window, cx));
            cx.notify();
            return true;
        }
        false
    }

    fn extend_grid_block(&mut self, dr: isize, dc: isize, cx: &mut Context<Self>) {
        self.ws.pane.table.update(cx, |table, cx| {
            let (rows, cols) = {
                let delegate = table.delegate();
                (
                    delegate.visible_rows_count(),
                    delegate.layout().shown().len(),
                )
            };
            if rows == 0 || cols == 0 {
                return;
            }
            let anchor = table
                .delegate()
                .block()
                .map(|b| (b.anchor_row, b.anchor_col))
                .or_else(|| table.selected_cell())
                .unwrap_or((0, 0));
            let lead = table
                .delegate()
                .block()
                .map(|b| (b.lead_row, b.lead_col))
                .unwrap_or(anchor);
            let lead = (
                lead.0.saturating_add_signed(dr).min(rows - 1),
                lead.1.saturating_add_signed(dc).min(cols - 1),
            );
            table.delegate_mut().set_block(anchor, lead);
            table.scroll_to_row(lead.0, cx);
            table.scroll_to_col(lead.1, cx);
            cx.notify();
        });
    }

    fn select_all_grid_cells(&mut self, cx: &mut Context<Self>) {
        self.ws.pane.table.update(cx, |table, cx| {
            let (rows, cols) = {
                let delegate = table.delegate();
                (
                    delegate.visible_rows_count(),
                    delegate.layout().shown().len(),
                )
            };
            if rows == 0 || cols == 0 {
                return;
            }
            // The selected cell and the scroll position stay where they are.
            table.delegate_mut().set_block((0, 0), (rows - 1, cols - 1));
            cx.notify();
        });
    }

    /// Copies the selected block, or the selected cell's value as the cell
    /// menu's "Copy value" does.
    pub(super) fn copy_grid_selection(&mut self, cx: &mut Context<Self>) {
        if self.ws.pane.table.read(cx).delegate().block().is_some() {
            self.copy_grid_block(false, cx);
            return;
        }
        let Some((row, col)) = self.ws.pane.selected_cell else {
            return;
        };
        let value = {
            let delegate = self.ws.pane.table.read(cx).delegate();
            match delegate.row_ref(row) {
                Some(RowRef::New(_)) => self.ws.cell_value(row, col, cx).flatten(),
                Some(RowRef::Result(source)) => delegate.value(source, col).flatten(),
                None => None,
            }
        }
        .unwrap_or_default();
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(value));
        self.log("Copied the value");
    }

    pub(super) fn copy_grid_block(&mut self, with_header: bool, cx: &mut Context<Self>) {
        let Some(block) = self.ws.pane.table.read(cx).delegate().block() else {
            return;
        };
        let count = block.cell_count();
        if count > crate::grid::MAX_COPY_CELLS {
            self.warn("Select at most 1,000,000 cells to copy.", cx);
            return;
        }
        let text = self
            .ws
            .pane
            .table
            .read(cx)
            .delegate()
            .block_text(with_header)
            .unwrap_or_default();
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
        self.log(format!("Copied {count} cells"));
    }

    pub(super) fn stage_selected_cell(&mut self, set_null: bool, cx: &mut Context<Self>) {
        let Some((row, col)) = self.ws.pane.selected_cell else {
            self.warn("Select a cell first.", cx);
            return;
        };
        if !self.can_stage(cx) {
            return;
        }
        let Some(target) = &self.ws.pane.edit_target else {
            return;
        };
        if !target.columns.contains_key(&col) {
            self.warn("That column is computed and cannot be edited.", cx);
            return;
        }
        if target.locked.contains(&col) {
            self.warn("The server fills in that column, so it cannot be set.", cx);
            return;
        }
        let rows_blocked = target.rows_blocked.clone();
        let new = (!set_null).then(|| self.cell_edit_input.read(cx).value().to_string());
        let row_ref = self.ws.pane.table.read(cx).delegate().row_ref(row);
        if let Some(RowRef::New(index)) = row_ref {
            self.stage_new_cell(index, col, Some(new), cx);
            return;
        }
        let Some(RowRef::Result(source)) = row_ref else {
            return;
        };
        if let Some(why) = rows_blocked {
            self.warn(format!("Only new rows can be added: {why}."), cx);
            return;
        }
        let Some(original) = self.ws.pane.table.read(cx).delegate().value(source, col) else {
            return;
        };
        self.ws.pane.staging.stage_cell(source, col, &original, new);
        let staged = self.ws.pane.staging.staged_value(source, col).cloned();
        self.ws.pane.table.update(cx, |table, cx| {
            table
                .delegate_mut()
                .set_staged_override(source, col, staged);
            cx.notify();
        });
        self.refresh_staging_preview(cx);
        cx.notify();
    }

    pub(super) fn toggle_delete_selected_row(&mut self, cx: &mut Context<Self>) {
        let Some((row, _)) = self.ws.pane.selected_cell else {
            self.warn("Select a cell on the row first.", cx);
            return;
        };
        if !self.can_stage(cx) {
            return;
        }
        let row_ref = self.ws.pane.table.read(cx).delegate().row_ref(row);
        if let Some(RowRef::New(index)) = row_ref {
            self.remove_new_row(index, cx);
            return;
        }
        let Some(RowRef::Result(source)) = row_ref else {
            return;
        };
        let rows_blocked = self
            .ws
            .pane
            .edit_target
            .as_ref()
            .and_then(|t| t.rows_blocked.clone());
        if let Some(why) = rows_blocked {
            self.warn(format!("Only new rows can be added: {why}."), cx);
            return;
        }
        let deleted = self.ws.pane.staging.toggle_delete_row(source);
        self.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().set_row_deleted(source, deleted);
            cx.notify();
        });
        self.refresh_staging_preview(cx);
        cx.notify();
    }

    pub(super) fn discard_staging(&mut self, cx: &mut Context<Self>) {
        let on_new_row = self
            .ws
            .pane
            .selected_cell
            .is_some_and(|(row, _)| self.ws.new_row_index(row, cx).is_some());
        if on_new_row {
            self.ws.pane.selected_cell = None;
            self.ws
                .pane
                .table
                .update(cx, |table, cx| table.clear_selection(cx));
        }
        self.reset_value_panel();
        self.ws.pane.staging.clear();
        self.ws.pane.staging_preview = None;
        self.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().clear_staging();
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn staged_statements(&self, cx: &Context<Self>) -> Result<Vec<String>, String> {
        let target = self
            .ws
            .pane
            .edit_target
            .as_ref()
            .ok_or_else(|| self.ws.pane.edit_blocked.clone())?;
        let delegate = self.ws.pane.table.read(cx).delegate();
        self.ws
            .pane
            .staging
            .statements(target, |row, col| delegate.value(row, col))
    }

    pub(super) fn refresh_staging_preview(&mut self, cx: &Context<Self>) {
        self.ws.pane.staging_preview =
            (!self.ws.pane.staging.is_empty()).then(|| match self.staged_statements(cx) {
                Ok(statements) => preview_sql(&statements),
                Err(why) => why,
            });
        if !self.pane_hidden {
            self.announce(match self.ws.pane.staging.change_count() {
                0 => "No changes left to commit".into(),
                1 => "1 change to commit".to_string(),
                n => format!("{n} changes to commit"),
            });
        }
    }

    /// Applies staged edits in one transaction. They stay staged until the
    /// server confirms.
    pub(super) fn commit_staging(&mut self, cx: &mut Context<Self>) {
        if self.ws.access_mode == AccessMode::Read {
            self.log("Switch from READ to WRITE before committing edits.");
            let why = "Committing edits needs WRITE mode. They stay staged.";
            self.offer_mode(AccessMode::Write, why, None, cx);
            return;
        }
        if self.ws.running.is_some() || self.ws.committing() {
            self.warn("Wait for the running query to finish.", cx);
            return;
        }
        let Some(session) = self.live().map(|l| Arc::clone(&l.session)) else {
            self.warn("Not connected.", cx);
            return;
        };
        let statements = match self.staged_statements(cx) {
            Ok(statements) => statements,
            Err(why) => {
                self.warn(why, cx);
                return;
            }
        };
        self.ws.pane.committing = true;
        let (events, workspace) = (self.events.clone(), self.ws.id);
        let pane = self.ws.pane_key;
        let results_gen = self.ws.pane.results_gen;
        self.env.runtime.spawn(async move {
            let result = session
                .apply_edits(&statements)
                .await
                .map_err(|e| e.to_string());
            let _ = events.send(UiEvent::EditsApplied {
                workspace,
                pane,
                results_gen,
                statements,
                result,
            });
        });
        cx.notify();
    }

    pub(super) fn on_edits_applied(
        &mut self,
        statements: Vec<String>,
        result: Result<u64, String>,
        cx: &mut Context<Self>,
    ) {
        self.ws.pane.committing = false;
        match result {
            Ok(rows) => {
                let profile = self.ws.profile.clone().unwrap_or_default();
                let database = self.database_name();
                for statement in &statements {
                    if let Err(why) = audit(
                        &self.env.state_store,
                        &profile,
                        &database,
                        self.ws.access_mode,
                        "grid_edit",
                        statement,
                    ) {
                        self.log(format!("Audit log failed: {why}"));
                    }
                }
                self.log(format!("Committed changes to {rows} row(s)."));
                // The rerun below shows what the server stored, defaults and
                // triggers included, but only for rows the query returns.
                if !self.ws.pane.staging.new_rows().is_empty() {
                    self.log("New rows show in the grid when they match the query.");
                }
                let reload = self
                    .ws
                    .pane
                    .table
                    .read(cx)
                    .delegate()
                    .active()
                    .map(|r| r.sql.clone());
                self.discard_staging(cx);
                if let Some(sql) = reload {
                    self.run(sql, AccessMode::Read, Origin::Editor, cx);
                }
            }
            Err(why) => {
                self.warn(
                    format!("Nothing was changed. Your edits are still staged: {why}"),
                    cx,
                );
            }
        }
    }

    pub(super) fn copy_results_as(
        &mut self,
        format: crate::result_analysis::CopyFormat,
        cx: &mut Context<Self>,
    ) {
        if self.active_snapshot(cx).is_none() {
            self.warn("There are no results to copy.", cx);
            return;
        }
        self.export_view_rows(None, format, super::result_view::Strip::Copy, cx);
    }

    pub(super) fn export_results(&mut self, json: bool, cx: &mut Context<Self>) {
        let dir = self.env.data_dir.join("exports");
        let stamp = chrono::Utc::now().format("%Y%m%d_%H%M%S%3f");
        let path = dir.join(format!(
            "nexql_export_{stamp}.{}",
            if json { "json" } else { "csv" }
        ));
        let outcome = std::fs::create_dir_all(&dir).and_then(|()| {
            let delegate = self.ws.pane.table.read(cx).delegate();
            let set = delegate
                .active()
                .ok_or_else(|| std::io::Error::other("there are no results to export"))?;
            let columns = self.columns_to_write(None, set.schema.len(), cx);
            if json {
                export_json(&path, set, &columns)
            } else {
                export_csv(&path, set, &columns)
            }
        });
        match outcome {
            Ok(rows) => {
                self.refresh_exports_state();
                let note = self.cut_note(cx);
                self.warn(
                    format!("Exported {rows} rows{note} to {}", path.display()),
                    cx,
                );
            }
            Err(err) => self.warn(format!("Export failed: {err}"), cx),
        }
    }

    /// Saves every row of the results panel as SQL INSERT, Markdown or HTML,
    /// with the options picked in the panel's copy and save strip.
    pub(super) fn export_results_as(
        &mut self,
        format: crate::row_export::RowFormat,
        cx: &mut Context<Self>,
    ) {
        use crate::row_export::{DEFAULT_TABLE, RowWriter, create_private};
        let dir = self.env.data_dir.join("exports");
        let stamp = chrono::Utc::now().format("%Y%m%d_%H%M%S%3f");
        let path = dir.join(format!("nexql_export_{stamp}.{}", format.extension()));
        let options = self.result_view_state(None).export;
        let mut sql_for_audit = String::new();
        let outcome = std::fs::create_dir_all(&dir).and_then(|()| {
            let delegate = self.ws.pane.table.read(cx).delegate();
            let set = delegate
                .active()
                .ok_or_else(|| std::io::Error::other("there are no results to export"))?;
            sql_for_audit = set.sql.clone();
            let table = crate::result_analysis::source_table(&set.sql)
                .unwrap_or_else(|| DEFAULT_TABLE.into());
            let columns = self.columns_to_write(None, set.schema.len(), cx);
            let schema = || columns.iter().map(|&c| &set.schema[c]);
            let names: Vec<String> = schema().map(|c| c.name.clone()).collect();
            let types: Vec<String> = schema().map(|c| c.pg_type.clone()).collect();
            let mut writer = RowWriter::new(create_private(&path)?, format, options, &table);
            writer.columns(&names, &types)?;
            set.for_each_row(|values| {
                let row: Vec<_> = columns.iter().map(|&c| values[c].clone()).collect();
                writer.row(&row)
            })?;
            writer.finish().map(|(_, rows)| rows)
        });
        match outcome {
            Ok(rows) => {
                self.refresh_exports_state();
                let note = self.cut_note(cx);
                let mut msg = format!("Exported {rows} rows{note} to {}", path.display());
                let profile = self.ws.profile.clone().unwrap_or_default();
                let database = self.database_name();
                if let Err(why) = audit(
                    &self.env.state_store,
                    &profile,
                    &database,
                    self.ws.access_mode,
                    format.audit_action(),
                    &sql_for_audit,
                ) {
                    msg.push_str(&format!(" (audit log failed: {why})"));
                }
                self.warn(msg, cx);
            }
            Err(err) => self.warn(format!("Export failed: {err}"), cx),
        }
    }

    pub(super) fn export_results_xlsx(&mut self, cx: &mut Context<Self>) {
        let dir = self.env.data_dir.join("exports");
        let stamp = chrono::Utc::now().format("%Y%m%d_%H%M%S%3f");
        let path = dir.join(format!("nexql_export_{stamp}.xlsx"));
        let mut sql_for_audit = String::new();
        let outcome = std::fs::create_dir_all(&dir)
            .map_err(|e| e.to_string())
            .and_then(|()| {
                let delegate = self.ws.pane.table.read(cx).delegate();
                let set = delegate
                    .active()
                    .ok_or_else(|| "there are no results to export".to_string())?;
                sql_for_audit = set.sql.clone();
                let columns = self.columns_to_write(None, set.schema.len(), cx);
                export_xlsx(&path, set, &columns)
            });
        match outcome {
            Ok(rows) => {
                self.refresh_exports_state();
                let note = self.cut_note(cx);
                let mut msg = format!("Exported {rows} rows{note} to {}", path.display());
                let profile = self.ws.profile.clone().unwrap_or_default();
                let database = self.database_name();
                if let Err(why) = audit(
                    &self.env.state_store,
                    &profile,
                    &database,
                    self.ws.access_mode,
                    "export_xlsx",
                    &sql_for_audit,
                ) {
                    msg.push_str(&format!(" (audit log failed: {why})"));
                }
                self.warn(msg, cx);
            }
            Err(err) => self.warn(format!("Export failed: {err}"), cx),
        }
    }
}

/// The first `OUTPUT_ROWS` rows of `set`, with its column names and types.
fn result_snapshot(set: &crate::grid::ResultSet, sql: String) -> crate::notebook::CellOutput {
    let total = set.total_rows();
    let shown = total.min(crate::notebook::OUTPUT_ROWS);
    let columns: Vec<String> = set.schema.iter().map(|c| c.name.clone()).collect();
    let types: Vec<String> = set.schema.iter().map(|c| c.pg_type.clone()).collect();
    let rows = (0..shown)
        .map(|r| {
            (0..columns.len())
                .map(|c| set.value(r, c).flatten())
                .collect()
        })
        .collect();
    let mut out = crate::notebook::CellOutput::new(columns, types, rows, total, sql);
    out.truncated_at = set.truncated_at;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outcome_says_what_the_statement_did() {
        for (sql, rows, expected) in [
            ("INSERT INTO t VALUES (1)", 1, "1 row inserted"),
            ("-- note\nupdate t set a = 1", 3, "3 rows updated"),
            ("WITH x AS (SELECT 1) DELETE FROM t", 0, "0 rows deleted"),
            ("CREATE TABLE t AS SELECT 1", 1, "Created with 1 row"),
            ("/* note */ create table t (id int)", 0, "Created"),
            ("DROP TABLE t", 0, "Dropped"),
            ("begin", 0, "BEGIN finished"),
        ] {
            assert_eq!(outcome_summary(sql, rows), expected, "{sql}");
        }
    }

    #[test]
    fn a_running_query_shows_whole_seconds() {
        use std::time::Duration;
        assert_eq!(elapsed_text(Duration::from_millis(400)), "");
        assert_eq!(elapsed_text(Duration::from_secs(3)), "3 s");
        assert_eq!(elapsed_text(Duration::from_secs(65)), "1 m 05 s");
        assert_eq!(elapsed_text(Duration::from_secs(3600 + 120)), "1 h 02 m");
    }

    #[test]
    fn explain_never_executes_and_analyze_refuses_writes() {
        assert_eq!(
            explain_statement("DELETE FROM orders;", false).unwrap(),
            "EXPLAIN (FORMAT JSON) DELETE FROM orders"
        );
        assert!(explain_statement("DELETE FROM orders", true).is_err());
        assert_eq!(
            explain_statement("SELECT * FROM orders;\n", true).unwrap(),
            "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT * FROM orders"
        );
        assert!(explain_statement("SELECT 1; DELETE FROM orders", false).is_err());
        assert!(explain_statement("-- hi\nEXPLAIN ANALYZE DELETE FROM orders", false).is_err());
        assert!(explain_statement("   ", false).is_err());
        ensure_read_only(&explain_statement("SELECT 1", true).unwrap())
            .expect("the wrapped statement is allowed in READ mode");
    }
}
