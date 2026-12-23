//! Asks before a statement that changes every row of a table: `UPDATE` or
//! `DELETE` without a condition, and `TRUNCATE`.

use gpui_kit::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, hsla, prelude::FluentBuilder as _,
};
use nexql_desktop_engine::{WholeTableChange, WholeTableKind, quote_literal, whole_table_changes};
use nexql_policy::AccessMode;
use uuid::Uuid;

use super::query::{Origin, PendingRun};
use super::ui::{Btn, CARD_RADIUS};
use super::{NexqlDesktopApp, UiEvent};
use crate::connection_marks::{self, Mark};
use crate::kit::zpx;
use crate::notebook::CellRunStatus;
use crate::result_analysis::fmt_number;

/// More tables than this are summed up in the question.
const TABLES_LISTED: usize = 6;

/// A run that waits for the person's answer.
pub(super) struct WholeTablePrompt {
    id: Uuid,
    run: PendingRun,
    changes: Vec<WholeTableChange>,
    /// The planner's row estimate of each table, once read.
    pub estimates: Vec<Option<i64>>,
    /// The question took the keyboard away from the editor.
    focused: bool,
}

impl WholeTablePrompt {
    fn title(&self) -> &'static str {
        let truncates = |c: &WholeTableChange| c.kind == WholeTableKind::Truncate;
        if self.changes.iter().all(truncates) {
            "Empty the whole table?"
        } else {
            "Run without a condition?"
        }
    }
}

/// What one table loses, for the question and for approval cards.
pub(super) fn describe(change: &WholeTableChange, rows: Option<i64>) -> String {
    let name = change.name();
    let what = match change.kind {
        WholeTableKind::Update => format!("This changes every row in {name}"),
        WholeTableKind::Delete => format!("This deletes every row in {name}"),
        WholeTableKind::Truncate => format!("This empties {name}"),
    };
    match rows {
        Some(1) => format!("{what} (about 1 row)."),
        Some(rows) => format!("{what} (about {} rows).", fmt_number(rows as f64)),
        None => format!("{what}."),
    }
}

/// Reads the planner's estimate for `changes`, in order. A partitioned table
/// is the sum of its partitions. `NULL` when the table was never analyzed, is
/// not a table or does not exist.
fn estimate_sql(changes: &[WholeTableChange]) -> String {
    let rows: Vec<String> = changes
        .iter()
        .enumerate()
        .map(|(ix, change)| {
            let schema = match &change.schema {
                Some(schema) => quote_literal(schema),
                None => "NULL".into(),
            };
            format!("({ix}, {schema}, {})", quote_literal(&change.table))
        })
        .collect();
    format!(
        "SELECT w.ix, (\
           SELECT CASE WHEN min(leaf.reltuples) < 0 THEN NULL \
                       ELSE sum(leaf.reltuples)::pg_catalog.int8 END \
           FROM pg_catalog.pg_class t \
           JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace \
           CROSS JOIN LATERAL (\
             SELECT t.oid AS relid WHERE t.relkind <> 'p' \
             UNION ALL \
             SELECT p.relid FROM pg_catalog.pg_partition_tree(t.oid) p \
             WHERE t.relkind = 'p' AND p.isleaf) part \
           JOIN pg_catalog.pg_class leaf ON leaf.oid = part.relid \
           WHERE t.relname = w.name AND t.relkind IN ('r', 'p') \
             AND (n.nspname = w.schema \
                  OR (w.schema IS NULL AND pg_catalog.pg_table_is_visible(t.oid)))) \
         FROM (VALUES {}) AS w(ix, schema, name) ORDER BY w.ix",
        rows.join(", ")
    )
}

impl NexqlDesktopApp {
    fn on_production(&self) -> bool {
        self.ws
            .profile
            .as_ref()
            .and_then(|name| self.profile_envs.get(name))
            .is_some_and(|env| env.trim().eq_ignore_ascii_case("production"))
    }

    /// Whole-table changes in `sql` that need a question first. None when the
    /// person said not to ask on this connection; production always asks.
    pub(super) fn changes_to_confirm(
        &self,
        sql: &str,
        mode: AccessMode,
        origin: Origin,
    ) -> Vec<WholeTableChange> {
        // READ mode refuses these statements itself, and EXPLAIN runs nothing
        // that could change a row.
        if mode == AccessMode::Read || origin == Origin::Explain {
            return Vec::new();
        }
        let quiet = !self.on_production()
            && self.ws.profile.as_ref().is_some_and(|name| {
                connection_marks::has(&self.env.state_store, Mark::WholeTableQuiet, name)
            });
        if quiet {
            return Vec::new();
        }
        whole_table_changes(sql)
    }

    /// Puts the question up and looks up how many rows are at stake.
    pub(super) fn ask_whole_table(
        &mut self,
        run: PendingRun,
        changes: Vec<WholeTableChange>,
        cx: &mut Context<Self>,
    ) {
        let id = Uuid::new_v4();
        // On the second connection: the person's own may be in a transaction.
        if let Some(meta) = self.live().map(|l| std::sync::Arc::clone(&l.meta)) {
            let events = self.events.clone();
            let workspace = self.ws.id;
            let sql = estimate_sql(&changes);
            self.env.runtime.spawn(async move {
                let Ok(rows) = meta.query_rows(&sql).await else {
                    return;
                };
                let estimates = rows
                    .iter()
                    .map(|row| row.get(1)?.as_deref()?.parse().ok())
                    .collect();
                let _ = events.send(UiEvent::RowEstimates {
                    workspace,
                    id,
                    estimates,
                });
            });
        }
        self.ws.whole_table = Some(WholeTablePrompt {
            id,
            estimates: vec![None; changes.len()],
            run,
            changes,
            focused: false,
        });
        cx.notify();
    }

    pub(super) fn on_row_estimates(&mut self, id: Uuid, estimates: Vec<Option<i64>>) {
        if let Some(prompt) = self.ws.whole_table.as_mut().filter(|p| p.id == id)
            && estimates.len() == prompt.changes.len()
        {
            prompt.estimates = estimates;
        }
    }

    /// Typing goes nowhere while the question is up, not into the editor.
    pub(super) fn prepare_whole_table_prompt(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prompt) = self.ws.whole_table.as_mut().filter(|p| !p.focused) {
            prompt.focused = true;
            self.workspace_focus.focus(window, cx);
        }
    }

    pub(super) fn cancel_whole_table(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.ws.whole_table.take() else {
            return;
        };
        if let Origin::Notebook(id) = prompt.run.origin {
            self.ws.notebook_queue.clear();
            self.ws.notebook_run = None;
            self.ws.edit_after = None;
            if self.notebook_conn.as_ref() == Some(&self.ws.key())
                && let Some(cell) = self.notebook.cells.iter_mut().find(|c| c.id == id)
            {
                cell.status = CellRunStatus::Idle;
            }
        }
        self.warn("Not run: the statement would change a whole table.", cx);
    }

    pub(super) fn confirm_whole_table(&mut self, quiet: bool, cx: &mut Context<Self>) {
        let Some(prompt) = self.ws.whole_table.take() else {
            return;
        };
        if quiet
            && !self.on_production()
            && let Some(name) = self.ws.profile.clone()
            && let Err(why) =
                connection_marks::set(&self.env.state_store, Mark::WholeTableQuiet, &name)
        {
            self.log(format!("Could not save \"don't ask again\": {why}"));
        }
        let PendingRun {
            sql,
            mode,
            origin,
            sent,
            ..
        } = prompt.run;
        let notebook = matches!(origin, Origin::Notebook(_));
        if !self.start_run(
            PendingRun {
                sql,
                mode,
                origin,
                sent,
                confirmed: true,
            },
            cx,
        ) && notebook
        {
            self.ws.notebook_queue.clear();
        }
        cx.notify();
    }

    /// The dialog in words, for screen readers.
    pub(super) fn whole_table_text(&self) -> (String, String) {
        let Some(prompt) = self.ws.whole_table.as_ref() else {
            return Default::default();
        };
        let mut text: Vec<String> = prompt
            .changes
            .iter()
            .zip(&prompt.estimates)
            .map(|(change, rows)| describe(change, *rows))
            .collect();
        text.push(format!("Connection: {}.", self.target_name(&self.ws.key())));
        if self.on_production() {
            text.push("This is production.".into());
        }
        (prompt.title().to_string(), text.join(" "))
    }

    pub(super) fn render_whole_table_prompt(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(prompt) = self.ws.whole_table.as_ref() else {
            return div().into_any_element();
        };
        let title = prompt.title();
        let more = prompt.changes.len().saturating_sub(TABLES_LISTED);
        let production = self.on_production();
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.5))
            .child(
                div()
                    .w(zpx(480.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded(zpx(CARD_RADIUS))
                    .bg(self.c(self.palette.bg0))
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .shadow_lg()
                    .debug_selector(|| "whole-table-prompt".into())
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .children(
                        prompt
                            .changes
                            .iter()
                            .zip(&prompt.estimates)
                            .take(TABLES_LISTED)
                            .map(|(change, rows)| {
                                div()
                                    .text_color(self.c(self.palette.warn))
                                    .child(describe(change, *rows))
                            }),
                    )
                    .when(more > 0, |el| {
                        el.child(self.muted(format!("And {more} more like it.")))
                    })
                    .child(self.muted(format!(
                        "Connection: {}{}",
                        self.target_name(&self.ws.key()),
                        if production { " (production)" } else { "" }
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_end()
                            .gap_2()
                            .pt_2()
                            .when(!production && self.ws.profile.is_some(), |el| {
                                el.child(
                                    self.button(
                                        "whole-table-quiet",
                                        "Run, don't ask again here",
                                        Btn::Ghost,
                                    )
                                    .debug_selector(|| "whole-table-quiet".into())
                                    .on_click(cx.listener(
                                        |this, _, _, cx| this.confirm_whole_table(true, cx),
                                    )),
                                )
                            })
                            .child(
                                self.button("whole-table-run", "Run anyway", Btn::Normal)
                                    .debug_selector(|| "whole-table-run".into())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.confirm_whole_table(false, cx);
                                    })),
                            )
                            .child(
                                self.button("whole-table-cancel", "Cancel", Btn::Primary)
                                    .debug_selector(|| "whole-table-cancel".into())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_whole_table(cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(schema: Option<&str>, table: &str, kind: WholeTableKind) -> WholeTableChange {
        WholeTableChange {
            kind,
            schema: schema.map(str::to_string),
            table: table.into(),
        }
    }

    #[test]
    fn the_question_names_the_table_and_its_rows() {
        let update = change(None, "orders", WholeTableKind::Update);
        assert_eq!(
            describe(&update, Some(20_000)),
            "This changes every row in orders (about 20,000 rows)."
        );
        assert_eq!(describe(&update, None), "This changes every row in orders.");
        assert_eq!(
            describe(&change(Some("a"), "b", WholeTableKind::Delete), Some(1)),
            "This deletes every row in a.b (about 1 row)."
        );
        assert_eq!(
            describe(&change(None, "t", WholeTableKind::Truncate), None),
            "This empties t."
        );
    }

    #[test]
    fn names_are_quoted_in_the_estimate() {
        let sql = estimate_sql(&[
            change(None, "it's", WholeTableKind::Delete),
            change(Some("S"), "t", WholeTableKind::Delete),
        ]);
        assert!(sql.contains("(0, NULL, 'it''s'), (1, 'S', 't')"), "{sql}");
        nexql_desktop_engine::ensure_read_only(&sql).unwrap();
    }
}
