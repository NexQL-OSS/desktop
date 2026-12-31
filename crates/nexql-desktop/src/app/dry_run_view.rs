//! Dry run: runs the statement at the cursor, shows what it changed and rolls
//! it back.

use std::sync::Arc;

use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, hsla, prelude::FluentBuilder as _,
};
use nexql_desktop_engine::{DRY_RUN_ROWS, DryRun};
use nexql_policy::AccessMode;
use uuid::Uuid;

use super::params_prompt::ParamRunKind;
use super::query::{Origin, PendingRun, audit};
use super::ui::{Btn, CARD_RADIUS, TextScale as _};
use super::{NexqlDesktopApp, ResultTab, UiEvent};
use crate::kit::zpx;
use crate::result_analysis::fmt_number;
use crate::sent_sql::SentSql;

/// What a rollback does not take back, said before anything runs.
const CAVEATS: [&str; 4] = [
    "Sequences still advance, so ids are skipped.",
    "Triggers run.",
    "Locks on the rows and tables are held until it ends.",
    "Functions that reach outside the database (mail, files, other servers) are not undone.",
];
/// Longest value drawn in the table of changed rows.
const VALUE_CHARS: usize = 80;

enum Stage {
    Ask,
    Running,
    Done(DryRun),
    Failed(String),
}

pub(super) struct DryRunView {
    id: Uuid,
    sql: String,
    sent: Option<SentSql>,
    stage: Stage,
}

impl DryRunView {
    pub(super) fn is_running(&self) -> bool {
        matches!(self.stage, Stage::Running)
    }
}

fn shown(value: Option<&str>) -> String {
    let Some(value) = value else {
        return "NULL".into();
    };
    let mut text: String = value
        .chars()
        .take(VALUE_CHARS)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if value.chars().nth(VALUE_CHARS).is_some() {
        text.push('…');
    }
    text
}

fn summary(done: &DryRun) -> String {
    let rows = |n: u64| {
        let unit = if n == 1 { "row" } else { "rows" };
        format!("{} {unit}", fmt_number(n as f64))
    };
    let mut text = format!(
        "{} affected. Everything was rolled back.",
        rows(done.affected)
    );
    if done.more_rows {
        text.push_str(&format!(" The first {DRY_RUN_ROWS} are shown."));
    }
    text
}

impl NexqlDesktopApp {
    /// The Dry run command, on the selection or the statement at the cursor.
    pub(super) fn dry_run_active_sql(&mut self, cx: &mut Context<Self>) {
        if !self.tab_matches(cx) {
            return;
        }
        let Some((tab, text, range)) = self.active_sql_span(false, cx) else {
            self.warn("There is no statement to try.", cx);
            return;
        };
        let written = text.get(range.clone()).unwrap_or_default().to_string();
        if self.env.settings.ask_parameters {
            let found = crate::sql_params::scan(&written);
            if !found.is_empty() {
                self.open_params_prompt(ParamRunKind::DryRun, tab, text, range, found, cx);
                return;
            }
        }
        let sent = SentSql::copied(tab, text, range);
        self.open_dry_run(written, Some(sent), cx);
    }

    /// Says what a dry run cannot undo and waits for a yes.
    pub(super) fn open_dry_run(
        &mut self,
        sql: String,
        sent: Option<SentSql>,
        cx: &mut Context<Self>,
    ) {
        if self.live().is_none() {
            self.warn("Not connected. Connect before a dry run.", cx);
            return;
        }
        if self.ws.access_mode == AccessMode::Read {
            self.offer_mode(
                AccessMode::Write,
                "A dry run really runs the statement before it is undone. Switch to WRITE, then start it again.",
                None,
                cx,
            );
            return;
        }
        if self.ws.running.is_some() || self.ws.committing() {
            self.warn("A query is already running. Cancel it or wait for it.", cx);
            return;
        }
        self.ws.dry_run = Some(DryRunView {
            id: Uuid::new_v4(),
            sql,
            sent,
            stage: Stage::Ask,
        });
        cx.notify();
    }

    pub(super) fn start_dry_run(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.live().map(|l| Arc::clone(&l.session)) else {
            return;
        };
        let profile = self.ws.profile.clone().unwrap_or_default();
        let database = self.database_name();
        let Some(view) = self.ws.dry_run.as_mut() else {
            return;
        };
        if view.is_running() {
            return;
        }
        view.stage = Stage::Running;
        let (id, sql) = (view.id, view.sql.clone());
        // What is written down never has parameter values in it.
        let recorded = view
            .sent
            .as_ref()
            .map_or_else(|| sql.clone(), |sent| sent.recorded(&sql));
        let mode = self.ws.access_mode;
        let workspace = self.ws.id;
        let events = self.events.clone();
        let store = Arc::clone(&self.env.state_store);
        self.env.runtime.spawn(async move {
            let result = session.dry_run(id, &sql, mode).await;
            let action = if result.is_ok() {
                "dry_run"
            } else {
                "dry_run_failed"
            };
            if let Err(why) = audit(&store, &profile, &database, mode, action, &recorded) {
                let _ = events.send(UiEvent::ToolLog {
                    workspace,
                    line: format!("Audit log failed: {why}"),
                });
            }
            let _ = events.send(UiEvent::DryRunDone {
                workspace,
                id,
                result: result.map_err(|e| e.to_string()),
            });
        });
        cx.notify();
    }

    pub(super) fn on_dry_run_done(&mut self, id: Uuid, result: Result<DryRun, String>) {
        match &result {
            Ok(done) => self.log(format!("Dry run: {}", summary(done))),
            Err(why) => self.log(format!("Dry run failed, nothing was changed: {why}")),
        }
        if let Some(view) = self.ws.dry_run.as_mut().filter(|v| v.id == id) {
            view.stage = match result {
                Ok(done) => Stage::Done(done),
                Err(why) => Stage::Failed(why),
            };
        }
    }

    /// Closes the dialog. A run in progress is cancelled, and rolls back.
    pub(super) fn close_dry_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.ws.dry_run.take() else {
            return;
        };
        if view.is_running() {
            let registry = self.registry.clone();
            self.env.runtime.spawn(async move {
                let _ = registry.cancel(view.id).await;
            });
        }
        self.editor
            .update(cx, |editor, cx| editor.focus(window, cx));
        cx.notify();
    }

    /// Runs the statement for good. Its effect was just shown, so a missing
    /// condition is not asked about again.
    fn run_after_dry_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.ws.dry_run.take() else {
            return;
        };
        self.editor
            .update(cx, |editor, cx| editor.focus(window, cx));
        let run = PendingRun {
            sql: view.sql,
            mode: self.ws.access_mode,
            origin: Origin::Editor,
            sent: view.sent,
            confirmed: true,
            locks_seen: false,
            watch: super::query::WatchRun::None,
        };
        if self.start_run(run, cx) {
            self.show_result_tab(ResultTab::Results);
        }
        cx.notify();
    }

    fn dry_run_rows(&self, done: &DryRun, cx: &Context<Self>) -> AnyElement {
        let line = self.ca(self.palette.border, 0.6);
        let cell = |text: String| {
            div()
                .w(zpx(150.))
                .flex_shrink_0()
                .px_2()
                .py_1()
                .truncate()
                .child(text)
        };
        let row = || h_flex().border_b_1().border_color(line);
        div()
            .id("dry-run-rows")
            .w_full()
            .max_h(zpx(320.))
            .overflow_scroll()
            .border_1()
            .border_color(line)
            .rounded(zpx(6.))
            .text_small()
            .font_family(cx.theme().mono_font_family.clone())
            .child(
                v_flex()
                    .child(
                        row()
                            .text_color(self.c(self.palette.fg_muted))
                            .children(done.columns.iter().map(|name| cell(name.clone()))),
                    )
                    .children(done.rows.iter().map(|values| {
                        row().children(values.iter().map(|value| {
                            cell(shown(value.as_deref())).when(value.is_none(), |el| {
                                el.italic().text_color(self.c(self.palette.fg_muted))
                            })
                        }))
                    })),
            )
            .into_any_element()
    }

    /// The dialog in words, for screen readers.
    pub(super) fn dry_run_text(&self) -> (String, String) {
        let (title, text) = match self.ws.dry_run.as_ref().map(|v| &v.stage) {
            None => ("", String::new()),
            Some(Stage::Ask) => (
                "Dry run",
                format!(
                    "Runs the statement, shows what it changed and rolls it back. {}",
                    CAVEATS.join(" ")
                ),
            ),
            Some(Stage::Running) => ("Dry run is running", String::new()),
            Some(Stage::Done(done)) => ("Dry run finished", summary(done)),
            Some(Stage::Failed(why)) => ("Dry run failed", why.clone()),
        };
        (title.to_string(), text)
    }

    pub(super) fn render_dry_run(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(view) = self.ws.dry_run.as_ref() else {
            return div().into_any_element();
        };
        let close = |label: &'static str| {
            self.button("dry-run-close", label, Btn::Normal)
                .debug_selector(|| "dry-run-close".into())
                .on_click(cx.listener(|this, _, window, cx| this.close_dry_run(window, cx)))
        };
        let (title, body, buttons): (_, AnyElement, _) = match &view.stage {
            Stage::Ask => (
                "Dry run",
                v_flex()
                    .gap_1()
                    .child("Runs the statement, shows what it changed and rolls it back.")
                    .children(CAVEATS.map(|line| self.muted(format!("• {line}"))))
                    .into_any_element(),
                h_flex().gap_2().child(close("Cancel")).child(
                    self.button("dry-run-start", "Start dry run", Btn::Primary)
                        .debug_selector(|| "dry-run-start".into())
                        .on_click(cx.listener(|this, _, _, cx| this.start_dry_run(cx))),
                ),
            ),
            Stage::Running => (
                "Dry run is running…",
                self.muted("It is rolled back when it ends.")
                    .into_any_element(),
                h_flex().child(close("Cancel")),
            ),
            Stage::Done(done) => (
                "Dry run finished",
                v_flex()
                    .gap_2()
                    .child(summary(done))
                    .when(!done.rows.is_empty(), |el| {
                        el.child(self.dry_run_rows(done, cx))
                    })
                    .into_any_element(),
                h_flex()
                    .gap_2()
                    .child(
                        self.button("dry-run-for-real", "Run for real", Btn::Danger)
                            .debug_selector(|| "dry-run-for-real".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_after_dry_run(window, cx);
                            })),
                    )
                    .child(close("Close")),
            ),
            Stage::Failed(why) => (
                "Dry run failed",
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_color(self.c(self.palette.err))
                            .child(why.clone()),
                    )
                    .child(self.muted("Nothing was changed."))
                    .into_any_element(),
                h_flex().child(close("Close")),
            ),
        };
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.5))
            .child(
                v_flex()
                    .w(zpx(720.))
                    .max_w_full()
                    .gap_2()
                    .p_4()
                    .rounded(zpx(CARD_RADIUS))
                    .bg(self.c(self.palette.bg0))
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .shadow_lg()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(body)
                    .child(h_flex().justify_end().pt_2().child(buttons)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_counts_rows_and_says_what_is_left_out() {
        let mut done = DryRun {
            affected: 1,
            ..DryRun::default()
        };
        assert_eq!(
            summary(&done),
            "1 row affected. Everything was rolled back."
        );
        done.affected = 20_000;
        done.more_rows = true;
        assert_eq!(
            summary(&done),
            "20,000 rows affected. Everything was rolled back. The first 100 are shown."
        );
        assert_eq!(shown(None), "NULL");
        assert_eq!(shown(Some("a\nb")), "a b");
        assert_eq!(shown(Some(&"x".repeat(81))).chars().count(), 81);
    }
}
