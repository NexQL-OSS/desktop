//! The centre of the window: query tabs, editor, toolbar and the result panel.

use gpui_kit::base::input::{Diagnostic, DiagnosticSeverity};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, h_flex,
    input::{Editor, EditorState, Input, RopeExt as _},
    resizable::{resizable_panel, v_resizable},
    table::DataTable,
    v_flex,
};
use gpui_kit::{
    Context, Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
    relative,
};
use nexql_policy::AccessMode;
use uuid::Uuid;

use super::ui::Btn;
use super::{NexqlDesktopApp, QueryTab, RailSection, ResultTab};
use crate::completion::SyntaxProblem;

/// Underlines the syntax error, if any, in the editor.
pub(super) fn show_problem(
    editor: &mut EditorState,
    problem: Option<SyntaxProblem>,
    cx: &mut Context<EditorState>,
) {
    let text = editor.text().clone();
    if let Some(diagnostics) = editor.diagnostics_mut() {
        diagnostics.reset(&text);
        if let Some(problem) = problem {
            let start = text.offset_to_position(problem.range.start.min(text.len()));
            let end = text.offset_to_position(problem.range.end.min(text.len()));
            diagnostics.push(
                Diagnostic::new(start..end, problem.message)
                    .with_severity(DiagnosticSeverity::Error),
            );
        }
        cx.notify();
    }
}

impl NexqlDesktopApp {
    pub(super) fn open_tab(
        &mut self,
        title: Option<String>,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = title.unwrap_or_else(|| {
            (1..)
                .map(|n| format!("query_{n}.sql"))
                .find(|name| self.tabs.iter().all(|t| &t.title != name))
                .expect("an unused tab name exists")
        });
        self.tabs.push(QueryTab {
            id: Uuid::new_v4(),
            title,
            sql,
        });
        self.select_tab(self.tabs.len() - 1, window, cx);
    }

    pub(super) fn select_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sql) = self.tabs.get(index).map(|t| t.sql.clone()) else {
            return;
        };
        self.active_tab = index;
        self.workspace_dirty = true;
        self.editor.update(cx, |editor, cx| {
            editor.set_value(sql.clone(), window, cx);
            editor.focus_handle(cx).focus(window, cx);
        });
        self.check_syntax(&sql, cx);
        cx.notify();
    }

    pub(super) fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.open_tab(None, String::new(), window, cx);
            return;
        }
        let next = if self.active_tab > index {
            self.active_tab - 1
        } else {
            self.active_tab.min(self.tabs.len() - 1)
        };
        self.select_tab(next, window, cx);
    }

    pub(super) fn render_center(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg0 = self.c(self.palette.bg0);
        let bg1 = self.c(self.palette.bg1);
        let border_strong = self.c(self.palette.border_strong);

        let top_pane = match self.active_rail {
            RailSection::Notebooks => self.render_notebook_panel(cx).into_any_element(),
            RailSection::Dashboard => self.render_dba_panel(cx).into_any_element(),
            RailSection::Sql | RailSection::Settings => v_flex()
                .size_full()
                .bg(bg0)
                .child(self.render_tab_bar(cx))
                .child(self.render_toolbar(cx))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(Editor::new(&self.editor).h(relative(1.0)).bordered(false)),
                )
                .into_any_element(),
        };

        let results = v_flex()
            .size_full()
            .bg(bg1)
            .border_t_1()
            .border_color(border_strong)
            .child(self.render_result_strip(cx))
            .child(div().flex_1().min_h_0().child(self.render_result_body(cx)))
            .child(self.render_result_footer(cx));

        div().size_full().bg(bg0).child(
            v_resizable("workspace-split")
                .child(resizable_panel().size(px(340.)).child(top_pane))
                .child(resizable_panel().child(results)),
        )
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg0 = self.c(self.palette.bg0);
        let bg1 = self.c(self.palette.bg1);
        let border = self.c(self.palette.border);
        let accent = self.c(self.palette.accent);
        let fg_muted = self.c(self.palette.fg_muted);

        let mut bar = h_flex()
            .h(px(30.))
            .flex_shrink_0()
            .bg(bg1)
            .border_b_1()
            .border_color(border)
            .overflow_hidden();
        for (idx, tab) in self.tabs.iter().enumerate() {
            let active = idx == self.active_tab;
            bar = bar.child(
                h_flex()
                    .id(("tab-item", idx))
                    .h_full()
                    .px_2p5()
                    .gap_2()
                    .items_center()
                    .cursor_pointer()
                    .border_r_1()
                    .border_color(border)
                    .when(active, |el| el.bg(bg0).border_t_2().border_color(accent))
                    .when(!active, |el| el.text_color(fg_muted))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_tab(idx, window, cx);
                    }))
                    .child(div().text_xs().child(tab.title.clone()))
                    .child(
                        div()
                            .id(("tab-close", idx))
                            .text_xs()
                            .text_color(fg_muted)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab(idx, window, cx);
                            }))
                            .child("×"),
                    ),
            );
        }
        bar.child(
            div()
                .id("new-tab-btn")
                .h_full()
                .px_2p5()
                .flex()
                .items_center()
                .cursor_pointer()
                .text_xs()
                .text_color(fg_muted)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_tab(None, String::new(), window, cx);
                }))
                .child("+"),
        )
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.running.is_some();
        h_flex()
            .h(px(34.))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(self.c(self.palette.border))
            .child(
                self.button(
                    "run-sql-btn",
                    if running { "Running..." } else { "Run" },
                    Btn::Primary,
                )
                .on_click(cx.listener(|this, _, _, cx| this.run_active_sql(cx))),
            )
            .when(running, |el| {
                el.child(
                    self.button("cancel-sql-btn", "Cancel", Btn::Danger)
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_running(cx))),
                )
            })
            .child(
                self.button("explain-sql-btn", "Explain", Btn::Normal)
                    .on_click(cx.listener(|this, _, _, cx| this.explain_active_sql(false, cx))),
            )
            .child(
                self.button("analyze-sql-btn", "Explain Analyze", Btn::Normal)
                    .on_click(cx.listener(|this, _, _, cx| this.explain_active_sql(true, cx))),
            )
            .child(
                self.button("save-query-btn", "Save", Btn::Normal)
                    .on_click(cx.listener(|this, _, _, cx| this.save_active_query(cx))),
            )
            .child(div().flex_1())
            .when_some(self.syntax.as_ref(), |el, problem| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(self.c(self.palette.err))
                        .child(problem.message.clone()),
                )
            })
    }

    fn result_tab_button(
        &self,
        label: &'static str,
        tab: ResultTab,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.active_result_tab == tab;
        div()
            .id(("res-tab-btn", tab as usize))
            .h_full()
            .flex()
            .items_center()
            .cursor_pointer()
            .text_xs()
            .when(!active, |el| el.text_color(self.c(self.palette.fg_muted)))
            .when(active, |el| {
                el.border_b_2().border_color(self.c(self.palette.accent))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.active_result_tab = tab;
                cx.notify();
            }))
            .child(label)
    }

    fn render_result_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.table.read(cx).delegate().total_rows();
        let summary = match self.last_exec_ms {
            Some(ms) => format!("{rows} rows · {ms} ms"),
            None => format!("{rows} rows"),
        };
        h_flex()
            .h(px(30.))
            .flex_shrink_0()
            .px_3()
            .border_b_1()
            .border_color(self.c(self.palette.border))
            .justify_between()
            .items_center()
            .child(
                h_flex()
                    .h_full()
                    .gap_4()
                    .child(self.result_tab_button("RESULTS", ResultTab::Results, cx))
                    .child(self.result_tab_button("EXPLAIN", ResultTab::Explain, cx))
                    .child(self.result_tab_button("OBJECT", ResultTab::Object, cx))
                    .child(self.result_tab_button("HISTORY", ResultTab::History, cx))
                    .child(self.result_tab_button("MESSAGES", ResultTab::Messages, cx))
                    .child(self.result_tab_button("PSQL", ResultTab::Psql, cx)),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        self.button(
                            "edit-mode-toggle-btn",
                            if self.edit_mode {
                                format!("Editing ({})", self.staging.change_count())
                            } else {
                                "Edit rows".into()
                            },
                            if self.edit_mode {
                                Btn::Active
                            } else {
                                Btn::Normal
                            },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.edit_mode = !this.edit_mode;
                            cx.notify();
                        })),
                    )
                    .child(self.muted(summary)),
            )
    }

    fn render_result_body(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let scroll = |id: &'static str| div().id(id).size_full().overflow_y_scroll();
        match self.active_result_tab {
            ResultTab::Results => v_flex()
                .size_full()
                .bg(self.c(self.palette.bg0))
                .when(self.table.read(cx).delegate().results().len() > 1, |el| {
                    el.child(self.render_result_picker(cx))
                })
                .when(self.edit_mode || !self.staging.is_empty(), |el| {
                    el.child(self.render_staging_bar(cx))
                })
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(DataTable::new(&self.table).stripe(true)),
                )
                .into_any_element(),
            ResultTab::Explain => {
                let mut plan = v_flex()
                    .p_3()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone());
                for line in self.explain_text.lines() {
                    plan = plan.child(div().whitespace_nowrap().child(line.to_string()));
                }
                scroll("explain-scroll").child(plan).into_any_element()
            }
            ResultTab::Object => scroll("object-scroll")
                .child(self.render_object_panel(cx))
                .into_any_element(),
            ResultTab::History => scroll("history-scroll")
                .child(self.render_history(cx))
                .into_any_element(),
            ResultTab::Messages => {
                let mut list = v_flex().p_2().gap_1();
                // Newest first, so the latest message is always in view.
                for message in self.messages.iter().rev() {
                    list = list.child(div().text_xs().child(message.clone()));
                }
                scroll("messages-scroll").child(list).into_any_element()
            }
            ResultTab::Psql => self.render_psql_panel(cx).into_any_element(),
        }
    }

    fn render_result_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let delegate = self.table.read(cx).delegate();
        let active = delegate.active_index();
        let labels: Vec<String> = delegate
            .results()
            .iter()
            .map(|r| {
                format!(
                    "Statement {} · {} rows",
                    r.statement_index + 1,
                    r.total_rows()
                )
            })
            .collect();
        let mut row = h_flex().px_3().py_1().gap_1();
        for (idx, label) in labels.into_iter().enumerate() {
            let kind = if idx == active {
                Btn::Active
            } else {
                Btn::Normal
            };
            row = row.child(
                self.button(("result-set", idx), label, kind)
                    .on_click(cx.listener(move |this, _, _, cx| this.show_result(idx, cx))),
            );
        }
        row
    }

    fn render_staging_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let warn = self.c(self.palette.warn);
        let target = match &self.edit_target {
            Some(t) => {
                let keys: Vec<&str> = t.key_columns.iter().map(|(_, n)| n.as_str()).collect();
                format!("{} · key: {}", t.display, keys.join(", "))
            }
            None => self.edit_blocked.clone(),
        };
        let cell = match self.selected_cell {
            Some((row, col)) => {
                let name = self
                    .table
                    .read(cx)
                    .delegate()
                    .schema()
                    .get(col)
                    .map(|c| c.name.clone())
                    .unwrap_or_default();
                format!("row {} · {name}", row + 1)
            }
            None => "Click a cell".into(),
        };

        let mut bar = v_flex()
            .bg(self.c(self.palette.bg1))
            .border_b_1()
            .border_color(self.c(self.palette.border_strong))
            .child(div().px_3().pt_1().text_xs().text_color(warn).child(target));
        if self.edit_target.is_some() {
            bar = bar.child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .child(self.muted(cell))
                    .child(
                        div()
                            .w(px(220.))
                            .child(Input::new(&self.cell_edit_input).xsmall()),
                    )
                    .child(self.button("stage-val-btn", "Stage", Btn::Normal).on_click(
                        cx.listener(|this, _, _, cx| this.stage_selected_cell(false, cx)),
                    ))
                    .child(
                        self.button("stage-null-btn", "Set NULL", Btn::Normal)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.stage_selected_cell(true, cx)),
                            ),
                    )
                    .child(
                        self.button("stage-del-btn", "Delete row", Btn::Danger)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.toggle_delete_selected_row(cx)),
                            ),
                    )
                    .child(div().flex_1())
                    .child(
                        self.button(
                            "stage-commit-btn",
                            if self.committing {
                                "Committing...".to_string()
                            } else {
                                format!("Commit ({})", self.staging.change_count())
                            },
                            if self.access_mode == AccessMode::Read {
                                Btn::Normal
                            } else {
                                Btn::Primary
                            },
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.commit_staging(cx))),
                    )
                    .child(
                        self.button("stage-discard-btn", "Discard", Btn::Normal)
                            .on_click(cx.listener(|this, _, _, cx| this.discard_staging(cx))),
                    ),
            );
        }
        bar.when_some(self.staging_preview.as_ref(), |el, preview| {
            let mut block = v_flex()
                .px_3()
                .py_1()
                .bg(self.c(self.palette.bg0))
                .text_xs();
            for line in preview.lines().take(8) {
                block = block.child(div().child(line.to_string()));
            }
            let hidden = preview.lines().count().saturating_sub(8);
            el.child(block.when(hidden > 0, |b| {
                b.child(self.muted(format!("... {hidden} more lines")))
            }))
        })
    }

    fn render_history(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = v_flex().p_2().gap_1();
        if self.history_rows.is_empty() {
            list = list.child(self.muted("Queries you run appear here."));
        }
        for (idx, entry) in self.history_rows.iter().enumerate() {
            let sql = entry.sql_text.clone();
            let status = if entry.succeeded {
                format!("{} ms", entry.duration_ms)
            } else {
                format!(
                    "failed ({})",
                    entry.error_code.as_deref().unwrap_or("error")
                )
            };
            let first_line: String = entry
                .sql_text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(160)
                .collect();
            list = list.child(
                h_flex()
                    .id(("history-row", idx))
                    .px_2()
                    .py_1()
                    .cursor_pointer()
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .justify_between()
                    .gap_2()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_tab(None, sql.clone(), window, cx);
                        this.active_rail = RailSection::Sql;
                    }))
                    .child(div().text_xs().child(first_line))
                    .child(self.muted(format!("{} · {status}", entry.profile_id))),
            );
        }
        list
    }

    fn render_result_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let delegate = self.table.read(cx).delegate();
        let spilled = delegate.active().map_or(0, |r| r.spilled_pages());
        let mut note = format!("Privacy: {:?}", self.env.state_store.privacy());
        if spilled > 0 {
            note.push_str(&format!(" · {spilled} result pages on disk (encrypted)"));
        }
        h_flex()
            .h(px(28.))
            .flex_shrink_0()
            .px_3()
            .border_t_1()
            .border_color(self.c(self.palette.border))
            .justify_between()
            .items_center()
            .child(self.muted(note))
            .child(
                h_flex()
                    .gap_1p5()
                    .child(
                        self.button("export-csv-btn", "Export CSV", Btn::Normal)
                            .on_click(cx.listener(|this, _, _, cx| this.export_results(false, cx))),
                    )
                    .child(
                        self.button("export-json-btn", "Export JSON", Btn::Normal)
                            .on_click(cx.listener(|this, _, _, cx| this.export_results(true, cx))),
                    ),
            )
    }
}
