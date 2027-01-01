//! The filter bar above the results grid: the server-side WHERE box, how many
//! rows the column filters leave, which columns are filtered or sorted, and
//! the toggle of the cell value panel.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::input::Input;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};

use super::query::Origin;
use super::ui::{Btn, TextScale as _};
use super::{NexqlDesktopApp, ResultTab};
use crate::access::{Control as _, Role};
use crate::grid::refilter;
use crate::kit::zpx;
use crate::result_where::filtered_sql;

impl NexqlDesktopApp {
    /// Runs the shown result's query again on the server with `clause` as an
    /// extra condition. The SQL goes through the editor's run path, so the
    /// connection's access mode (READ refuses writes) applies as for typed SQL.
    pub(super) fn apply_where_condition(&mut self, clause: String, cx: &mut Context<Self>) {
        let shown = self
            .ws
            .pane
            .table
            .read(cx)
            .delegate()
            .active()
            .map(|r| r.sql.clone());
        let Some(base) = self.ws.pane.where_state.base_for(shown.as_deref()) else {
            self.ws.pane.where_state.error =
                Some("Run a query first, then filter its rows.".into());
            cx.notify();
            return;
        };
        let sql = match filtered_sql(&base, &clause) {
            Ok(sql) => sql,
            Err(why) => {
                self.ws.pane.where_state.error = Some(why);
                cx.notify();
                return;
            }
        };
        self.ws.pane.where_state.error = None;
        self.ws.notebook_queue.clear();
        let mode = self.ws.access_mode;
        if self.run_with_sent(sql.clone(), mode, Origin::Editor, None, cx) {
            self.show_result_tab(ResultTab::Results);
            self.ws.pane.where_state.base = Some(base);
            self.ws.pane.where_state.sent = Some(sql);
            self.ws.pane.result_where = Some(clause.trim().to_string());
        }
        cx.notify();
    }

    /// Drops the WHERE condition and shows the unfiltered query again.
    pub(super) fn clear_where_condition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = std::mem::take(&mut self.ws.pane.where_state);
        self.ws.pane.result_where = None;
        self.where_clause_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        let shown = self
            .ws
            .pane
            .table
            .read(cx)
            .delegate()
            .active()
            .map(|r| r.sql.clone());
        // Only when the grid shows (or failed to show) the filtered rows.
        let filtered_on_screen = match &shown {
            Some(sql) => state.sent_matches(sql),
            None => state.sent_matches(&self.ws.pane.last_sql),
        };
        if filtered_on_screen && let Some(base) = state.base {
            let mode = self.ws.access_mode;
            if self.run_with_sent(base, mode, Origin::Editor, None, cx) {
                self.show_result_tab(ResultTab::Results);
            }
        }
        cx.notify();
    }

    /// The WHERE condition's error: a refused condition, or the server's
    /// error for the filtered query.
    fn where_error(&self) -> Option<String> {
        if let Some(why) = &self.ws.pane.where_state.error {
            return Some(why.clone());
        }
        let ran = self.ws.running.is_none()
            && self
                .ws
                .pane
                .where_state
                .sent_matches(&self.ws.pane.last_sql);
        ran.then(|| self.ws.pane.last_error.clone()).flatten()
    }

    pub(super) fn render_grid_filter_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let hidden_chip = self.hidden_columns_chip(cx);
        let p = &self.palette;
        let delegate = self.ws.pane.table.read(cx).delegate();
        let total = delegate.total_rows();
        let shown = delegate.visible_old_count();
        let filters = delegate.filter_summary();
        let sort = delegate.sort().and_then(|(col, desc)| {
            let name = delegate.schema().get(col)?.name.clone();
            Some((name, desc))
        });
        let has_where =
            self.ws.pane.result_where.is_some() || self.ws.pane.where_state.base.is_some();
        let error = self.where_error();
        let err = self.c(p.err);
        let accent = self.c(p.accent);
        let muted = self.c(p.fg_muted);

        let where_box = h_flex()
            .gap_1()
            .items_center()
            .flex_shrink_0()
            .child(
                Icon::new(LucideIcon::Funnel)
                    .size(zpx(13.))
                    .text_color(if has_where { accent } else { muted }),
            )
            .child(div().text_small().text_color(muted).child("WHERE"))
            .child(
                div().w(zpx(280.)).child(
                    Input::new(&self.where_clause_input)
                        .aria_label("WHERE condition")
                        .small()
                        .cleanable(true),
                ),
            )
            .child(
                self.icon_button(
                    "apply-where-btn",
                    LucideIcon::Check,
                    "Run the query again with this condition (Enter)",
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    let text = this.where_clause_input.read(cx).value().to_string();
                    this.apply_where_condition(text, cx);
                })),
            )
            .when(has_where, |el| {
                el.child(
                    self.icon_button(
                        "clear-where-btn",
                        LucideIcon::X,
                        "Drop the condition and run the query without it",
                        false,
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.clear_where_condition(window, cx)),
                    ),
                )
            });

        let error_el = error.map(|why| {
            let tip: SharedString = why.clone().into();
            h_flex()
                .id("where-error")
                .gap_1()
                .items_center()
                .min_w_0()
                .text_color(err)
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(Icon::new(LucideIcon::TriangleAlert).size(zpx(13.)))
                .child(div().text_small().truncate().child(why))
        });

        let mut chips = h_flex()
            .gap_1()
            .items_center()
            .flex_shrink_0()
            .children(hidden_chip);
        if !filters.is_empty() {
            chips = chips.child(
                div()
                    .text_small()
                    .text_color(accent)
                    .child(format!("{shown} of {total} rows")),
            );
        }
        for (col, name, text) in filters {
            chips = chips.child(
                h_flex()
                    .id(("col-filter-chip", col))
                    .control(
                        Role::Button,
                        format!("Remove the filter {name} contains {text}"),
                    )
                    .gap_1()
                    .items_center()
                    .px_1p5()
                    .rounded(zpx(10.))
                    .border_1()
                    .border_color(self.c(p.border))
                    .bg(self.c(p.bg1))
                    .cursor_pointer()
                    .tooltip(|window, cx| {
                        Tooltip::new("Remove this column filter").build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ws.pane.table.update(cx, |table, cx| {
                            refilter(table, |d| d.clear_column_filter(col), cx)
                        });
                        cx.notify();
                    }))
                    .child(div().text_small().child(format!("{name} ~ {text}")))
                    .child(Icon::new(LucideIcon::X).size(zpx(11.)).text_color(muted)),
            );
        }
        if let Some((name, desc)) = sort {
            chips = chips.child(
                h_flex()
                    .id("col-sort-chip")
                    .control(Role::Button, format!("Remove the sorting by {name}"))
                    .gap_1()
                    .items_center()
                    .px_1p5()
                    .rounded(zpx(10.))
                    .border_1()
                    .border_color(self.c(p.border))
                    .bg(self.c(p.bg1))
                    .cursor_pointer()
                    .tooltip(|window, cx| {
                        Tooltip::new(
                            "Sorted here, not on the server. Click for the server's order.",
                        )
                        .build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ws
                            .pane
                            .table
                            .update(cx, |table, cx| refilter(table, |d| d.set_sort(None), cx));
                        cx.notify();
                    }))
                    .child(Icon::new(LucideIcon::ArrowUpDown).size(zpx(11.)))
                    .child(
                        div()
                            .text_small()
                            .child(format!("{name} {}", if desc { "desc" } else { "asc" })),
                    )
                    .child(Icon::new(LucideIcon::X).size(zpx(11.)).text_color(muted)),
            );
        }
        let reordered = delegate.has_column_filters() || delegate.sort().is_some();
        if reordered {
            chips = chips.child(
                self.icon_label_button(
                    "clear-column-filters-btn",
                    LucideIcon::FunnelX,
                    "Clear all",
                    Btn::Normal,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ws.pane.table.update(cx, |table, cx| {
                        refilter(
                            table,
                            |d| {
                                d.clear_column_filters();
                                d.set_sort(None);
                            },
                            cx,
                        )
                    });
                    cx.notify();
                })),
            );
        }

        h_flex()
            .w_full()
            .flex_shrink_0()
            .gap_2()
            .px_1()
            .py_0p5()
            .items_center()
            .border_b_1()
            .border_color(self.c(p.border))
            .bg(self.c(p.bg1))
            .child(where_box)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when_some(error_el, |el, e| el.child(e)),
            )
            .child(chips)
            .child(
                self.icon_button(
                    "toggle-value-panel-btn",
                    LucideIcon::PanelRight,
                    self.tip("Cell value panel", "toggle_value_panel"),
                    self.ws.pane.value_panel.open,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_value_panel(cx))),
            )
            .into_any_element()
    }
}
