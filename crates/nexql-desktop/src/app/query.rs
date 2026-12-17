//! Running SQL, explaining it, editing result rows and exporting.

use std::sync::Arc;
use std::time::Instant;

use gpui_kit::{Context, Window};
use nexql_desktop_engine::{
    EngineError, PoolerMode, QueryEvent, build_edit_target, catalog, editable_source_table,
    editable_table_oid, ensure_read_only, infer_column_origins, split_statements, statement_at,
};
use nexql_policy::AccessMode;
use nexql_state::{NewAuditEntry, NewHistoryEntry, StateStore};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::toast::BlockedRun;
use super::{NexqlDesktopApp, ResultTab, UiEvent};
use crate::grid::{export_csv, export_json};
use crate::notebook::CellRunStatus;
use crate::profiles::mode_label;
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

pub(super) struct Running {
    pub id: Uuid,
    pub started: Instant,
    pub origin: Origin,
    sql: String,
    plan: String,
    rows: usize,
}

#[derive(Debug, Clone)]
pub(super) struct QueryFailure {
    pub message: String,
    /// READ mode is what stopped it; the same SQL can run in WRITE.
    pub read_only: bool,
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
    let node = pg_query::parse(sql)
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
        let sql = self.sql_to_run(cx);
        self.run_from_tab(sql, cx);
    }

    /// Runs every statement of the active tab, wherever the caret is.
    pub(super) fn run_whole_tab(&mut self, cx: &mut Context<Self>) {
        let sql = self.editor.read(cx).value().to_string();
        self.run_from_tab(sql, cx);
    }

    fn run_from_tab(&mut self, sql: String, cx: &mut Context<Self>) {
        if !self.tab_matches(cx) {
            return;
        }
        self.ws.notebook_queue.clear();
        if self.run(sql, self.ws.access_mode, Origin::Editor, cx) {
            self.show_result_tab(ResultTab::Results);
        }
    }

    pub(super) fn explain_active_sql(&mut self, analyze: bool, cx: &mut Context<Self>) {
        if !self.tab_matches(cx) {
            return;
        }
        let sql = self.sql_to_run(cx);
        // Analyze really executes, so it always runs inside a read-only
        // transaction.
        let mode = if analyze {
            AccessMode::Read
        } else {
            self.ws.access_mode
        };
        match explain_statement(&sql, analyze) {
            Ok(explain) => {
                if self.run(explain, mode, Origin::Explain, cx) {
                    self.ws.explain_text = "Explaining...".into();
                    self.show_result_tab(ResultTab::Explain);
                }
            }
            Err(why) => self.warn(why, cx),
        }
    }

    pub(super) fn reset_results(&mut self, cx: &mut Context<Self>) {
        self.ws.staging.clear();
        self.ws.staging_preview = None;
        self.ws.edit_target = None;
        self.ws.edit_blocked = "Run a query on one table to edit its rows.".into();
        self.ws.selected_cell = None;
        self.ws.committing = false;
        self.ws.outcomes.clear();
        self.ws.results_gen += 1;
        self.ws.table.update(cx, |table, cx| {
            table.delegate_mut().clear();
            table.refresh(cx);
            cx.notify();
        });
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
        let Some(session) = self.live().map(|l| Arc::clone(&l.session)) else {
            self.warn("Not connected. Choose a connection in the sidebar.", cx);
            return false;
        };
        if self.ws.running.is_some() || self.ws.committing {
            self.warn("A query is already running. Cancel it or wait for it.", cx);
            return false;
        }
        if sql.trim().is_empty() {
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
        let mode = if self.ws.stale && rollback && session.in_transaction() {
            AccessMode::Write
        } else {
            mode
        };
        if !self.ws.staging.is_empty() && origin != Origin::Explain {
            self.warn(
                "You have staged edits. Commit or discard them before running something else.",
                cx,
            );
            return false;
        }
        if origin != Origin::Explain {
            self.reset_results(cx);
        }
        if !matches!(origin, Origin::Notebook(_)) {
            self.ws.notebook_run = None;
        }

        let id = Uuid::new_v4();
        let started = Instant::now();
        self.ws.running = Some(Running {
            id,
            started,
            origin,
            sql: sql.clone(),
            plan: String::new(),
            rows: 0,
        });
        self.ws.last_error = None;
        self.clear_mode_offer();

        let workspace = self.ws.id;
        let events = self.events.clone();
        let store = Arc::clone(&self.env.state_store);
        let profile = self.ws.profile.clone().unwrap_or_default();
        let database = self.database_name();
        let statement_count = pg_query::split_with_scanner(&sql).map_or(1, |s| s.len().max(1));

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
            let result = session.execute_script(id, &sql, mode, tx).await;
            let _ = forward.await;

            let duration = started.elapsed();
            if origin != Origin::Explain {
                let _ = store.record_history(&NewHistoryEntry {
                    profile_id: profile.clone(),
                    database_name: database.clone(),
                    sql: sql.clone(),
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
                if let Err(why) = audit(&store, &profile, &database, mode, action, &sql) {
                    let _ = events.send(UiEvent::ToolLog {
                        workspace,
                        line: format!("Audit log failed: {why}"),
                    });
                }
            }
            if result.is_ok()
                && let Ok(fingerprint) = pg_query::fingerprint(&sql)
            {
                let _ =
                    store.update_baseline(&fingerprint.hex, duration.as_secs_f64() * 1000.0, now());
            }

            let _ = events.send(UiEvent::QueryDone {
                workspace,
                id,
                result: result.map_err(|e| QueryFailure {
                    read_only: blocked_by_read_mode(&e, mode),
                    message: e.to_string(),
                }),
            });
        });
        cx.notify();
        true
    }

    pub(super) fn on_query_event(&mut self, id: Uuid, event: QueryEvent, cx: &mut Context<Self>) {
        let Some(running) = self.ws.running.as_mut().filter(|r| r.id == id) else {
            return;
        };
        let explaining = running.origin == Origin::Explain;
        match event {
            QueryEvent::StatementStarted { .. } | QueryEvent::Finished => {}
            QueryEvent::Columns { index, schema } => {
                if explaining {
                    return;
                }
                // The result set remembers its statement so that it can be
                // edited and refreshed on its own.
                let sql = self.statement_sql(index).unwrap_or_default();
                let result = self.ws.table.update(cx, |table, cx| {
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
                let result = self.ws.table.update(cx, |table, cx| {
                    let result = table.delegate_mut().push_page(index, page);
                    cx.notify();
                    result
                });
                if let Err(err) = result {
                    self.log(format!("Could not store results: {err}"));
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
                    .table
                    .read(cx)
                    .delegate()
                    .results()
                    .iter()
                    .any(|r| r.statement_index == index);
                if has_rows {
                    self.log(format!(
                        "Statement {} finished ({rows_affected} rows).",
                        index + 1
                    ));
                } else {
                    let sql = self.statement_sql(index).unwrap_or_default();
                    let summary = outcome_summary(&sql, rows_affected);
                    self.log(format!("Statement {}: {summary}.", index + 1));
                    self.ws.outcomes.push(Outcome {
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
        let (origin, started, ok) = (running.origin, running.started, result.is_ok());
        let elapsed = running.started.elapsed().as_millis();
        self.ws.last_exec_ms = Some(elapsed);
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
        if running.origin != Origin::Explain {
            self.ws.last_sql = running.sql.clone();
        }
        self.history_rows = self.env.state_store.list_history(50).unwrap_or_default();
        self.publish(super::windows::Change::History);

        match result {
            Ok(()) => match running.origin {
                Origin::Explain => {
                    self.ws.explain_text = pretty_plan(&running.plan);
                    self.refresh_parsed_explain();
                }
                Origin::Editor => self.resolve_edit_target(cx),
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
                self.ws.last_error = Some(failure.message.clone());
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
                self.log(format!("Query error: {}", failure.message));
                if running.origin != Origin::Explain {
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
                        }),
                        cx,
                    );
                }
            }
        }
        // After the match, which may have started the next cell of a Run all.
        self.notify_run_ended(origin, started, ok, window, cx);
    }

    /// The first rows of the last result with columns, for a notebook
    /// cell's output.
    fn cell_output(&self, sql: &str, cx: &Context<Self>) -> Option<crate::notebook::CellOutput> {
        let table = self.ws.table.read(cx);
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
        let delegate = self.ws.table.read(cx).delegate();
        let set = delegate.active()?;
        if set.schema.is_empty() {
            return None;
        }
        let key = (
            self.ws.results_gen,
            delegate.active_index(),
            delegate.results().len(),
            set.total_rows(),
        );
        if let Some((k, out)) = self.ws.result_snapshot.borrow().as_ref()
            && *k == key
        {
            return Some(std::rc::Rc::clone(out));
        }
        let sql = self
            .ws
            .running
            .as_ref()
            .map(|r| r.sql.clone())
            .unwrap_or_else(|| self.ws.last_sql.clone());
        let sql = split_statements(&sql)
            .ok()
            .and_then(|s| s.get(set.statement_index).map(|s| s.sql.clone()))
            .unwrap_or(sql);
        let out = std::rc::Rc::new(result_snapshot(set, sql));
        *self.ws.result_snapshot.borrow_mut() = Some((key, std::rc::Rc::clone(&out)));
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

    pub(super) fn show_result(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.ws.staging.is_empty() {
            self.warn(
                "Commit or discard staged edits before switching result.",
                cx,
            );
            return;
        }
        self.ws.table.update(cx, |table, cx| {
            table.delegate_mut().set_active(index);
            table.refresh(cx);
            cx.notify();
        });
        self.ws.selected_cell = None;
        self.resolve_edit_target(cx);
        cx.notify();
    }

    /// Works out whether the visible result maps onto one table with a primary
    /// key.
    fn resolve_edit_target(&mut self, cx: &Context<Self>) {
        self.ws.edit_target = None;
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        let (events, workspace) = (self.events.clone(), self.ws.id);
        let delegate = self.ws.table.read(cx).delegate();
        let result_index = delegate.active_index();
        let Some((sql, schema)) = delegate.active().map(|r| (r.sql.clone(), r.schema.clone()))
        else {
            return;
        };
        // A transaction pooler does not report where columns come from, so
        // the table is read from FROM and the columns from the select list.
        let pooled = meta.capabilities().effective_mode == PoolerMode::Transaction
            && schema.iter().all(|c| c.table_oid.is_none());
        if pooled {
            match editable_source_table(&sql) {
                Err(why) => self.ws.edit_blocked = format!("Read-only result: {why}."),
                Ok(source) => {
                    self.ws.edit_blocked = "Checking the table's primary key...".into();
                    self.env.runtime.spawn(async move {
                        let target = async {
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
                            build_edit_target(&info, &mapped)
                        }
                        .await;
                        let _ = events.send(UiEvent::EditTarget {
                            workspace,
                            result_index,
                            sql,
                            target,
                        });
                    });
                }
            }
            return;
        }
        match editable_table_oid(&sql, &schema) {
            Err(why) => self.ws.edit_blocked = format!("Read-only result: {why}."),
            Ok(oid) => {
                self.ws.edit_blocked = "Checking the table's primary key...".into();
                self.env.runtime.spawn(async move {
                    let target = match catalog::table_info(&meta, oid).await {
                        Ok(info) => build_edit_target(&info, &schema),
                        Err(err) => Err(err.to_string()),
                    };
                    let _ = events.send(UiEvent::EditTarget {
                        workspace,
                        result_index,
                        sql,
                        target,
                    });
                });
            }
        }
    }

    pub(super) fn on_edit_target(
        &mut self,
        result_index: usize,
        sql: &str,
        target: Result<nexql_desktop_engine::EditTarget, String>,
        cx: &mut Context<Self>,
    ) {
        // The user may have moved to another result while we were asking.
        let still_showing = {
            let delegate = self.ws.table.read(cx).delegate();
            delegate.active_index() == result_index
                && delegate.active().is_some_and(|r| r.sql == sql)
        };
        if !still_showing {
            return;
        }
        match target {
            Ok(target) => self.ws.edit_target = Some(target),
            Err(why) => self.ws.edit_blocked = format!("Read-only result: {why}."),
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
        self.ws.selected_cell = Some((row, col));
        if start_editing {
            self.ws.edit_mode = true;
        }
        let value = match self.ws.staging.staged_value(row, col) {
            Some(staged) => staged.clone(),
            None => self.ws.table.read(cx).delegate().value(row, col).flatten(),
        };
        self.cell_edit_input.update(cx, |input, cx| {
            input.set_value(value.unwrap_or_default(), window, cx);
            if start_editing {
                input.focus(window, cx);
            }
        });
        cx.notify();
    }

    pub(super) fn stage_selected_cell(&mut self, set_null: bool, cx: &mut Context<Self>) {
        let Some((row, col)) = self.ws.selected_cell else {
            self.warn("Select a cell first.", cx);
            return;
        };
        let Some(target) = &self.ws.edit_target else {
            let why = self.ws.edit_blocked.clone();
            self.warn(why, cx);
            return;
        };
        if !target.columns.contains_key(&col) {
            self.warn("That column is computed and cannot be edited.", cx);
            return;
        }
        let new = (!set_null).then(|| self.cell_edit_input.read(cx).value().to_string());
        let Some(original) = self.ws.table.read(cx).delegate().value(row, col) else {
            return;
        };
        self.ws.staging.stage_cell(row, col, &original, new);
        let staged = self.ws.staging.staged_value(row, col).cloned();
        self.ws.table.update(cx, |table, cx| {
            table.delegate_mut().set_staged_override(row, col, staged);
            cx.notify();
        });
        self.refresh_staging_preview(cx);
        cx.notify();
    }

    pub(super) fn toggle_delete_selected_row(&mut self, cx: &mut Context<Self>) {
        let Some((row, _)) = self.ws.selected_cell else {
            self.warn("Select a cell on the row first.", cx);
            return;
        };
        if self.ws.edit_target.is_none() {
            let why = self.ws.edit_blocked.clone();
            self.warn(why, cx);
            return;
        }
        let deleted = self.ws.staging.toggle_delete_row(row);
        self.ws.table.update(cx, |table, cx| {
            table.delegate_mut().set_row_deleted(row, deleted);
            cx.notify();
        });
        self.refresh_staging_preview(cx);
        cx.notify();
    }

    pub(super) fn discard_staging(&mut self, cx: &mut Context<Self>) {
        self.ws.staging.clear();
        self.ws.staging_preview = None;
        self.ws.table.update(cx, |table, cx| {
            table.delegate_mut().clear_staging();
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn staged_statements(&self, cx: &Context<Self>) -> Result<Vec<String>, String> {
        let target = self
            .ws
            .edit_target
            .as_ref()
            .ok_or_else(|| self.ws.edit_blocked.clone())?;
        let delegate = self.ws.table.read(cx).delegate();
        self.ws
            .staging
            .statements(target, |row, col| delegate.value(row, col))
    }

    fn refresh_staging_preview(&mut self, cx: &Context<Self>) {
        self.ws.staging_preview =
            (!self.ws.staging.is_empty()).then(|| match self.staged_statements(cx) {
                Ok(statements) => preview_sql(&statements),
                Err(why) => why,
            });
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
        if self.ws.running.is_some() || self.ws.committing {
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
        self.ws.committing = true;
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let result = session
                .apply_edits(&statements)
                .await
                .map_err(|e| e.to_string());
            let _ = events.send(UiEvent::EditsApplied {
                workspace,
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
        self.ws.committing = false;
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
                let reload = self
                    .ws
                    .table
                    .read(cx)
                    .delegate()
                    .active()
                    .map(|r| r.sql.clone());
                self.ws.staging.clear();
                self.ws.staging_preview = None;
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

    pub(super) fn export_results(&mut self, json: bool, cx: &mut Context<Self>) {
        let dir = self.env.data_dir.join("exports");
        let stamp = chrono::Utc::now().format("%Y%m%d_%H%M%S%3f");
        let path = dir.join(format!(
            "nexql_export_{stamp}.{}",
            if json { "json" } else { "csv" }
        ));
        let outcome = std::fs::create_dir_all(&dir).and_then(|()| {
            let delegate = self.ws.table.read(cx).delegate();
            let set = delegate
                .active()
                .ok_or_else(|| std::io::Error::other("there are no results to export"))?;
            if json {
                export_json(&path, set)
            } else {
                export_csv(&path, set)
            }
        });
        match outcome {
            Ok(rows) => self.warn(format!("Exported {rows} rows to {}", path.display()), cx),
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
    crate::notebook::CellOutput::new(columns, types, rows, total, sql)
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
