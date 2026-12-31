//! Ways to look at a result: the rows as a table, transposed, charted,
//! summed per column, or pivoted. Notebook cell outputs and the results
//! panel draw the same views from a [`CellOutput`].

use crate::access::{Control as _, FollowsFocus as _, Role};
use crate::kit::zpx;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::chart::{AreaChart, BarChart, PieChart};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, h_flex, input::Input, tooltip::Tooltip, v_flex,
};
use gpui_kit::{
    AnyElement, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _, Styled as _, div,
    prelude::FluentBuilder as _, relative,
};
use uuid::Uuid;

use super::NexqlDesktopApp;
use super::ui::Btn;
use super::ui::TextScale as _;
use crate::notebook::CellOutput;
use crate::result_analysis::{
    Agg, ChartKind, ChartSpec, ColumnKind, CopyFormat, Row, chart_data, column_numbers,
    column_stats, default_chart, fmt_number, format_rows_with, histogram, pivot, source_table,
    visible_rows,
};
use crate::row_export::{BATCH_SIZES, DEFAULT_TABLE, RowExportOptions};

/// Rows a table shows at first, and how many more each click adds.
pub(super) const PAGE_ROWS: usize = 10;
const MORE_ROWS: usize = 50;
/// Records a transposed table shows side by side.
const TRANSPOSE_RECORDS: usize = 20;
/// The widest a value in a table is drawn.
const VALUE_CHARS: usize = 60;
const COLUMN_W: f32 = 160.;
const CHART_H: f32 = 240.;

/// Which result a view belongs to: a notebook cell's, or the panel's (`None`).
pub(super) type ViewTarget = Option<Uuid>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum ResultMode {
    #[default]
    Table,
    Transpose,
    Chart,
    Stats,
    Pivot,
}

impl ResultMode {
    pub const ALL: [ResultMode; 5] = [
        ResultMode::Table,
        ResultMode::Transpose,
        ResultMode::Chart,
        ResultMode::Stats,
        ResultMode::Pivot,
    ];

    fn icon(self) -> LucideIcon {
        match self {
            Self::Table => LucideIcon::Table2,
            Self::Transpose => LucideIcon::ArrowLeftRight,
            Self::Chart => LucideIcon::ChartColumn,
            Self::Stats => LucideIcon::Sigma,
            Self::Pivot => LucideIcon::Grid3x3,
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Self::Table => "Table",
            Self::Transpose => "Transpose: columns as rows",
            Self::Chart => "Chart",
            Self::Stats => "Column statistics",
            Self::Pivot => "Pivot table",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Table => "rv-mode-table",
            Self::Transpose => "rv-mode-transpose",
            Self::Chart => "rv-mode-chart",
            Self::Stats => "rv-mode-stats",
            Self::Pivot => "rv-mode-pivot",
        }
    }
}

/// The open row of format buttons under the toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Strip {
    Copy,
    Save,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct PivotSpec {
    pub row: usize,
    pub column: usize,
    /// `None` counts rows.
    pub value: Option<usize>,
    pub agg: Agg,
}

#[derive(Debug, Clone)]
pub(super) struct ResultViewState {
    pub mode: ResultMode,
    pub filter: String,
    /// Column and ascending.
    pub sort: Option<(usize, bool)>,
    /// Rows the table shows.
    pub shown: usize,
    pub chart: Option<ChartSpec>,
    pub pivot: Option<PivotSpec>,
    pub strip: Option<Strip>,
    /// How SQL INSERT, Markdown and HTML copies and saves are written.
    pub export: RowExportOptions,
    /// Copies and exports write hidden columns too.
    pub all_columns: bool,
}

impl Default for ResultViewState {
    fn default() -> Self {
        Self {
            mode: ResultMode::Table,
            filter: String::new(),
            sort: None,
            shown: PAGE_ROWS,
            chart: None,
            pivot: None,
            strip: None,
            export: RowExportOptions::default(),
            all_columns: false,
        }
    }
}

impl ResultViewState {
    /// The chart to draw, starting from a guess at the result's shape.
    fn chart_spec(&self, kinds: &[ColumnKind]) -> Option<ChartSpec> {
        self.chart
            .clone()
            .filter(|s| s.x < kinds.len() && s.ys.iter().all(|y| *y < kinds.len()))
            .or_else(|| default_chart(kinds))
    }

    fn pivot_spec(&self, kinds: &[ColumnKind]) -> Option<PivotSpec> {
        if let Some(p) = self.pivot.clone().filter(|p| {
            p.row < kinds.len() && p.column < kinds.len() && p.value.is_none_or(|v| v < kinds.len())
        }) {
            return Some(p);
        }
        default_pivot(kinds)
    }
}

/// Labels down, a second label across, and the first number summed.
pub(super) fn default_pivot(kinds: &[ColumnKind]) -> Option<PivotSpec> {
    if kinds.len() < 2 {
        return None;
    }
    let labels: Vec<usize> = (0..kinds.len())
        .filter(|&i| kinds[i] != ColumnKind::Numeric)
        .collect();
    let row = labels.first().copied().unwrap_or(0);
    let column = labels
        .get(1)
        .copied()
        .unwrap_or(if row == 0 { 1 } else { 0 });
    let value =
        (0..kinds.len()).find(|&i| i != row && i != column && kinds[i] == ColumnKind::Numeric);
    Some(PivotSpec {
        row,
        column,
        value,
        agg: if value.is_some() {
            Agg::Sum
        } else {
            Agg::Count
        },
    })
}

/// The next of `items` after `current`, wrapping.
fn cycle<T: PartialEq + Copy>(items: &[T], current: T) -> T {
    let at = items.iter().position(|i| *i == current).unwrap_or(0);
    items[(at + 1) % items.len()]
}

/// Sort a column ascending, then descending, then not at all.
pub(super) fn next_sort(sort: Option<(usize, bool)>, column: usize) -> Option<(usize, bool)> {
    match sort {
        Some((c, true)) if c == column => Some((column, false)),
        Some((c, false)) if c == column => None,
        _ => Some((column, true)),
    }
}

fn short(value: &str) -> String {
    let flat: String = value
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .collect();
    if flat.chars().count() > VALUE_CHARS {
        let mut s: String = flat.chars().take(VALUE_CHARS - 1).collect();
        s.push('…');
        s
    } else {
        flat
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        fmt_number(n as f64),
        if n == 1 { one } else { many }
    )
}

impl NexqlDesktopApp {
    pub(super) fn result_view_state(&self, target: ViewTarget) -> ResultViewState {
        match target {
            None => self.ws.pane.result_view.clone(),
            Some(_) => self
                .ws
                .result_views
                .get(&target)
                .cloned()
                .unwrap_or_default(),
        }
    }

    fn update_view(
        &mut self,
        target: ViewTarget,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut ResultViewState),
    ) {
        match target {
            None => f(&mut self.ws.pane.result_view),
            Some(_) => f(self.ws.result_views.entry(target).or_default()),
        }
        cx.notify();
    }

    fn series_color(&self, i: usize) -> Hsla {
        let p = &self.palette;
        let colors = [p.accent, p.ok, p.warn, p.err, p.fg_muted];
        let base = self.c(colors[i % colors.len()]);
        if i < colors.len() {
            base
        } else {
            base.opacity(0.6)
        }
    }

    /// A result, with a toolbar to switch views, filter, copy and save.
    /// `extra` goes at the right of the toolbar. `max_h` bounds the body in
    /// a notebook; the results panel lets it fill.
    pub(super) fn result_view(
        &self,
        target: ViewTarget,
        slot: usize,
        out: &CellOutput,
        max_h: Option<Pixels>,
        extra: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.result_view_state(target);
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let line = self.ca(p.border, 0.5);

        let order = visible_rows(&out.rows, &out.kinds, &state.filter, state.sort);
        let filtered: Option<Vec<Row>> = (!state.filter.trim().is_empty())
            .then(|| order.iter().map(|&i| out.rows[i].clone()).collect());
        let rows: &[Row] = filtered.as_deref().unwrap_or(&out.rows);

        let body = match state.mode {
            ResultMode::Table => self.rows_table(target, slot, out, &order, &state, cx),
            ResultMode::Transpose => self.transposed_table(slot, out, &order, &state),
            ResultMode::Chart => self.chart_view(target, slot, out, rows, &state, cx),
            ResultMode::Stats => self.stats_view(out, rows),
            ResultMode::Pivot => self.pivot_view(target, slot, out, rows, &state, cx),
        };

        let mut summary = match out.truncated_at {
            Some(limit) if state.filter.trim().is_empty() => {
                crate::row_limit::truncated_label(limit)
            }
            Some(limit) => format!(
                "{} · {} of {} match",
                crate::row_limit::truncated_label(limit),
                fmt_number(order.len() as f64),
                plural(out.rows.len(), "row", "rows")
            ),
            None if state.filter.trim().is_empty() => plural(out.total, "row", "rows"),
            None => format!(
                "{} of {} match",
                fmt_number(order.len() as f64),
                plural(out.rows.len(), "row", "rows")
            ),
        };
        let paged = matches!(state.mode, ResultMode::Table | ResultMode::Transpose);
        let page = if state.mode == ResultMode::Transpose {
            state.shown.min(TRANSPOSE_RECORDS)
        } else {
            state.shown
        };
        if paged && order.len() > page {
            summary = format!("First {} · {summary}", fmt_number(page as f64));
        }
        if out.partial() {
            summary.push_str(&format!(
                " · views use the first {}",
                fmt_number(out.rows.len() as f64)
            ));
        }
        let more = (state.mode == ResultMode::Table && order.len() > state.shown).then(|| {
            self.icon_label_button(
                ("rv-more", slot),
                LucideIcon::ChevronsUpDown,
                format!("{} more", MORE_ROWS.min(order.len() - state.shown)),
                Btn::Ghost,
            )
            .h(zpx(22.))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.update_view(target, cx, |v| v.shown += MORE_ROWS);
            }))
        });

        let body = div()
            .id(("rv-body", slot))
            .w_full()
            .when_some(max_h, |el, h| el.max_h(h))
            .when(max_h.is_none(), |el| el.flex_1().min_h_0())
            .scrolls(format!("rv-body-{slot}"))
            .child(body);

        // Ids below are scoped by this one, so they only need to differ
        // within one view.
        v_flex()
            .id(("result-view", slot))
            .w_full()
            .when(max_h.is_none(), |el| el.size_full())
            .border_t_1()
            .border_color(line)
            .child(self.result_toolbar(target, slot, &state, extra, cx))
            .children(
                state
                    .strip
                    .map(|strip| self.format_strip(target, strip, &order, cx)),
            )
            .child(body)
            .child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_1()
                    .items_center()
                    .border_t_1()
                    .border_color(line)
                    .text_small()
                    .text_color(muted)
                    .child(div().flex_1().child(summary))
                    .children(more),
            )
            .into_any_element()
    }

    fn result_toolbar(
        &self,
        target: ViewTarget,
        slot: usize,
        state: &ResultViewState,
        extra: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = &self.palette;
        let mut modes = h_flex().gap_0p5().items_center();
        // The results panel shows these in its own header.
        for mode in ResultMode::ALL.into_iter().filter(|_| target.is_some()) {
            modes = modes.child(
                self.icon_button_sized(
                    (mode.id(), slot),
                    mode.icon(),
                    mode.tip(),
                    state.mode == mode,
                    24.,
                    14.,
                )
                .debug_selector(move || format!("{}-{slot}", mode.id()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_view(target, cx, |v| v.mode = mode);
                })),
            );
        }
        let filtering = self.ws.result_filter_target == Some(target);
        let filter: AnyElement = if filtering {
            div()
                .w(zpx(200.))
                .child(
                    Input::new(&self.result_filter_input)
                        .aria_label("Filter rows")
                        .small()
                        .cleanable(true)
                        .prefix(
                            Icon::new(LucideIcon::ListFilter)
                                .size(zpx(12.))
                                .text_color(self.c(p.fg_muted)),
                        ),
                )
                .into_any_element()
        } else {
            let text = state.filter.clone();
            let has = !text.trim().is_empty();
            h_flex()
                .gap_1()
                .items_center()
                .when(has, |el| {
                    el.child(
                        div()
                            .px_1p5()
                            .rounded(zpx(4.))
                            .bg(self.ca(p.accent, 0.12))
                            .text_small()
                            .child(short(&text)),
                    )
                })
                .child(
                    self.icon_button_sized(
                        ("rv-filter", slot),
                        LucideIcon::ListFilter,
                        "Filter rows",
                        has,
                        24.,
                        13.,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let text = this.result_view_state(target).filter;
                        this.ws.result_filter_target = Some(target);
                        this.result_filter_input.update(cx, |input, cx| {
                            input.set_value(text, window, cx);
                            input.focus(window, cx);
                        });
                        cx.notify();
                    })),
                )
                .into_any_element()
        };
        let strip_button = |id: &'static str, icon, tip: &'static str, strip: Strip| {
            self.icon_button_sized((id, slot), icon, tip, state.strip == Some(strip), 24., 13.)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_view(target, cx, |v| {
                        v.strip = if v.strip == Some(strip) {
                            None
                        } else {
                            Some(strip)
                        };
                    });
                }))
        };
        let copy = strip_button(
            "rv-copy",
            LucideIcon::ClipboardCopy,
            "Copy rows as…",
            Strip::Copy,
        );
        let save = strip_button(
            "rv-save",
            LucideIcon::Download,
            "Save rows as…",
            Strip::Save,
        );
        h_flex()
            .px_2()
            .py_0p5()
            .gap_1()
            .items_center()
            .child(modes)
            .child(div().flex_1())
            .child(filter)
            .child(copy)
            .child(save)
            .children(extra)
            .into_any_element()
    }

    fn format_strip(
        &self,
        target: ViewTarget,
        strip: Strip,
        order: &[usize],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let verb = match strip {
            Strip::Copy => "Copy",
            Strip::Save => "Save",
        };
        let mut row = h_flex()
            .px_3()
            .py_1()
            .gap_1()
            .items_center()
            .flex_wrap()
            .bg(self.ca(self.palette.fg0, 0.03))
            .child(self.muted(format!("{verb} {}:", plural(order.len(), "row", "rows"))));
        for (i, format) in CopyFormat::ALL.into_iter().enumerate() {
            let label = match format {
                CopyFormat::Tsv => "TSV",
                other => other.label(),
            };
            let tip = format.label();
            row = row.child(
                self.button(("rv-format", i), label, Btn::Normal)
                    .h(zpx(22.))
                    .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.export_view_rows(target, format, strip, cx);
                    })),
            );
        }
        if strip == Strip::Save {
            row = row.child(
                self.button("rv-format-xlsx", "Excel (.xlsx)", Btn::Normal)
                    .h(zpx(22.))
                    .tooltip(|window, cx| Tooltip::new("Save as Excel workbook").build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.export_view_rows_xlsx(target, cx);
                    })),
            );
        }
        let options = self.result_view_state(target).export;
        v_flex()
            .child(row)
            .child(self.export_options_row(target, &options, cx))
            .into_any_element()
    }

    /// The SQL INSERT, Markdown and HTML options under the format buttons.
    fn export_options_row(
        &self,
        target: ViewTarget,
        options: &RowExportOptions,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chip = |this: &Self, id: (&'static str, usize), label: String, on: bool| {
            this.button(id, label, if on { Btn::Active } else { Btn::Normal })
                .h(zpx(20.))
        };
        let mut row = h_flex()
            .px_3()
            .pb_1()
            .gap_1()
            .items_center()
            .flex_wrap()
            .bg(self.ca(self.palette.fg0, 0.03))
            .child(self.muted("INSERT:"));
        for (i, per_row) in [false, true].into_iter().enumerate() {
            let label = if per_row { "One per row" } else { "Multi-row" };
            row = row.child(
                chip(
                    self,
                    ("rv-insert-mode", i),
                    label.into(),
                    options.insert_per_row == per_row,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_view(target, cx, |v| v.export.insert_per_row = per_row);
                })),
            );
        }
        if !options.insert_per_row {
            row = row.child(self.muted("batch"));
            for (i, size) in BATCH_SIZES.into_iter().enumerate() {
                let label = if size == 0 {
                    "all".to_string()
                } else {
                    size.to_string()
                };
                row = row.child(
                    chip(
                        self,
                        ("rv-insert-batch", i),
                        label,
                        options.batch_size == size,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.update_view(target, cx, |v| v.export.batch_size = size);
                    })),
                );
            }
        }
        row = row.child(self.muted("NULL in Markdown/HTML:"));
        for (i, (label, text)) in [("NULL", "NULL"), ("blank", "")].into_iter().enumerate() {
            row = row.child(
                chip(
                    self,
                    ("rv-null-text", i),
                    label.into(),
                    options.null_text == text,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_view(target, cx, |v| v.export.null_text = text.into());
                })),
            );
        }
        let hidden = if target.is_none() {
            self.hidden_columns(cx)
        } else {
            0
        };
        if hidden > 0 {
            let all = self.result_view_state(target).all_columns;
            row = row.child(
                chip(
                    self,
                    ("rv-all-columns", 0),
                    format!("All columns ({hidden} hidden)"),
                    all,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_view(target, cx, |v| v.all_columns ^= true);
                })),
            );
        }
        row = row.child(
            chip(
                self,
                ("rv-html-doc", 0),
                "HTML as full document".into(),
                options.html_document,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.update_view(target, cx, |v| v.export.html_document ^= true);
            })),
        );
        row.into_any_element()
    }

    /// The output of `target`: a notebook cell's, or the panel's.
    pub(super) fn view_output(
        &self,
        target: ViewTarget,
        cx: &Context<Self>,
    ) -> Option<std::rc::Rc<CellOutput>> {
        match target {
            Some(id) => self
                .notebook
                .cells
                .iter()
                .find(|c| c.id == id)
                .and_then(|c| c.output.clone())
                .map(std::rc::Rc::new),
            None => self.active_snapshot(cx),
        }
    }

    /// Copies or saves the rows `target` shows (filtered and sorted).
    pub(super) fn export_view_rows(
        &mut self,
        target: ViewTarget,
        format: CopyFormat,
        strip: Strip,
        cx: &mut Context<Self>,
    ) {
        let Some(out) = self.view_output(target, cx) else {
            return;
        };
        let state = self.result_view_state(target);
        let order = visible_rows(&out.rows, &out.kinds, &state.filter, state.sort);
        let wanted = self.columns_to_write(target, out.columns.len(), cx);
        let out = out.with_columns(&wanted);
        let rows: Vec<&Row> = order.iter().map(|&i| &out.rows[i]).collect();
        let table = source_table(&out.sql).unwrap_or_else(|| DEFAULT_TABLE.into());
        let text = format_rows_with(
            format,
            &out.columns,
            &out.types,
            &out.kinds,
            &rows,
            &table,
            &state.export,
        );
        let partial = if let Some(limit) = out.truncated_at {
            format!(" ({})", crate::row_limit::truncated_note(limit))
        } else if out.partial() {
            format!(
                " (the first {} of {})",
                fmt_number(out.rows.len() as f64),
                fmt_number(out.total as f64)
            )
        } else {
            String::new()
        };
        let what = format!("{}{partial}", plural(rows.len(), "row", "rows"));
        match strip {
            Strip::Copy => {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
                self.warn(format!("Copied {what} as {}.", format.label()), cx);
            }
            Strip::Save => {
                let dir = self.env.data_dir.join("exports");
                let stamp = chrono::Utc::now().format("%Y%m%d_%H%M%S%3f");
                let path = dir.join(format!("nexql_rows_{stamp}.{}", format.extension()));
                match std::fs::create_dir_all(&dir).and_then(|()| write_private(&path, &text)) {
                    Ok(()) => self.warn(format!("Saved {what} to {}", path.display()), cx),
                    Err(err) => self.warn(format!("Save failed: {err}"), cx),
                }
            }
        }
        self.update_view(target, cx, |v| v.strip = None);
    }

    /// Saves the rows `target` shows (filtered and sorted) as an `.xlsx` file.
    pub(super) fn export_view_rows_xlsx(&mut self, target: ViewTarget, cx: &mut Context<Self>) {
        let Some(out) = self.view_output(target, cx) else {
            return;
        };
        let state = self.result_view_state(target);
        let order = visible_rows(&out.rows, &out.kinds, &state.filter, state.sort);
        let wanted = self.columns_to_write(target, out.columns.len(), cx);
        let out = out.with_columns(&wanted);
        let schema: Vec<nexql_desktop_engine::ColumnSchema> = out
            .columns
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let ty = out.types.get(i).cloned().unwrap_or_else(|| "text".into());
                nexql_desktop_engine::ColumnSchema::new(name.clone(), ty)
            })
            .collect();
        let rows: Vec<Vec<Option<String>>> = order.iter().map(|&i| out.rows[i].clone()).collect();
        let dir = self.env.data_dir.join("exports");
        let stamp = chrono::Utc::now().format("%Y%m%d_%H%M%S%3f");
        let path = dir.join(format!("nexql_rows_{stamp}.xlsx"));
        let mut items = vec![
            crate::xlsx_export::SheetItem::Columns(schema),
            crate::xlsx_export::SheetItem::Rows(rows),
            crate::xlsx_export::SheetItem::End,
        ]
        .into_iter();
        let res = std::fs::create_dir_all(&dir)
            .map_err(|e| e.to_string())
            .and_then(|()| crate::xlsx_export::write_file(&path, "Results", || items.next()));
        match res {
            Ok(n) => {
                let note = out
                    .truncated_at
                    .map(|limit| format!(" ({})", crate::row_limit::truncated_note(limit)))
                    .unwrap_or_default();
                let mut msg = format!(
                    "Saved {}{note} to {}",
                    plural(n as usize, "row", "rows"),
                    path.display()
                );
                let profile = self.ws.profile.clone().unwrap_or_default();
                let database = self.database_name();
                if let Err(why) = super::query::audit(
                    &self.env.state_store,
                    &profile,
                    &database,
                    self.ws.access_mode,
                    "export_xlsx",
                    &out.sql,
                ) {
                    msg.push_str(&format!(" (audit log failed: {why})"));
                }
                self.warn(msg, cx);
            }
            Err(err) => self.warn(format!("Save failed: {err}"), cx),
        }
        self.update_view(target, cx, |v| v.strip = None);
    }

    fn header_cell(&self, name: &str, ty: &str, numeric: bool) -> gpui_kit::Div {
        div()
            .w(zpx(COLUMN_W))
            .flex_shrink_0()
            .px_2()
            .py_1()
            .overflow_hidden()
            .whitespace_nowrap()
            .child(
                h_flex()
                    .gap_1()
                    .items_baseline()
                    .when(numeric, |el| el.justify_end())
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(short(name)))
                    .when(!ty.is_empty(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(self.c(self.palette.fg_muted))
                                .child(ty.to_string()),
                        )
                    }),
            )
    }

    fn value_cell(&self, value: Option<&str>, numeric: bool) -> gpui_kit::Div {
        let cell = div()
            .w(zpx(COLUMN_W))
            .flex_shrink_0()
            .px_2()
            .py_0p5()
            .overflow_hidden()
            .whitespace_nowrap()
            .when(numeric, |el| el.text_right());
        match value {
            Some(v) => cell.child(short(v)),
            None => cell
                .text_color(self.c(self.palette.fg_muted))
                .italic()
                .child("NULL"),
        }
    }

    fn rows_table(
        &self,
        target: ViewTarget,
        slot: usize,
        out: &CellOutput,
        order: &[usize],
        state: &ResultViewState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = &self.palette;
        let line = self.ca(p.border, 0.5);
        let mono = cx.theme().mono_font_family.clone();
        let mut header = h_flex().border_b_1().border_color(line).bg(self.c(p.bg1));
        for (c, name) in out.columns.iter().enumerate() {
            let numeric = out.kinds.get(c) == Some(&ColumnKind::Numeric);
            let ty = out.types.get(c).map(String::as_str).unwrap_or("");
            let icon = match state.sort {
                Some((s, true)) if s == c => Some(LucideIcon::ArrowDownAZ),
                Some((s, false)) if s == c => Some(LucideIcon::ArrowUpZA),
                _ => None,
            };
            header =
                header.child(
                    div()
                        .id(("rv-sort", c))
                        .control(Role::ColumnHeader, format!("{name}, sort"))
                        .relative()
                        .cursor_pointer()
                        .hover(|el| el.bg(self.hover_bg()))
                        .child(self.header_cell(name, ty, numeric))
                        .when_some(icon, |el, icon| {
                            el.child(
                                div().absolute().right(zpx(4.)).top(zpx(5.)).child(
                                    Icon::new(icon).size(zpx(12.)).text_color(self.c(p.accent)),
                                ),
                            )
                        })
                        .tooltip(move |window, cx| {
                            Tooltip::new("Sort by this column").build(window, cx)
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update_view(target, cx, |v| v.sort = next_sort(v.sort, c));
                        })),
                );
        }
        let mut table = v_flex().child(header);
        for &r in order.iter().take(state.shown) {
            let mut row = h_flex().border_b_1().border_color(line);
            for (c, value) in out.rows[r].iter().enumerate() {
                let numeric = out.kinds.get(c) == Some(&ColumnKind::Numeric);
                row = row.child(self.value_cell(value.as_deref(), numeric));
            }
            table = table.child(row);
        }
        if order.is_empty() {
            table = table.child(
                div()
                    .px_3()
                    .py_2()
                    .child(self.muted("No rows match the filter.")),
            );
        }
        div()
            .id(("rv-table", slot))
            .overflow_x_scroll()
            .font_family(mono)
            .text_small()
            .child(table)
            .into_any_element()
    }

    fn transposed_table(
        &self,
        slot: usize,
        out: &CellOutput,
        order: &[usize],
        state: &ResultViewState,
    ) -> AnyElement {
        let p = &self.palette;
        let line = self.ca(p.border, 0.5);
        let records: Vec<usize> = order
            .iter()
            .copied()
            .take(state.shown.min(TRANSPOSE_RECORDS))
            .collect();
        let mut header = h_flex()
            .border_b_1()
            .border_color(line)
            .bg(self.c(p.bg1))
            .child(self.header_cell("column", "", false));
        for (n, _) in records.iter().enumerate() {
            header = header.child(self.header_cell(&format!("#{}", n + 1), "", false));
        }
        let mut table = v_flex().child(header);
        for (c, name) in out.columns.iter().enumerate() {
            let numeric = out.kinds.get(c) == Some(&ColumnKind::Numeric);
            let ty = out.types.get(c).map(String::as_str).unwrap_or("");
            let mut row = h_flex()
                .border_b_1()
                .border_color(line)
                .child(self.header_cell(name, ty, false).bg(self.ca(p.fg0, 0.03)));
            for &r in &records {
                row = row
                    .child(self.value_cell(out.rows[r].get(c).and_then(|v| v.as_deref()), numeric));
            }
            table = table.child(row);
        }
        div()
            .id(("rv-transpose", slot))
            .overflow_x_scroll()
            .text_small()
            .child(table)
            .into_any_element()
    }

    fn chip(
        &self,
        id: (&'static str, usize),
        label: impl Into<SharedString>,
        on: bool,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        self.button(id, label, if on { Btn::Active } else { Btn::Normal })
            .h(zpx(22.))
    }

    fn chart_view(
        &self,
        target: ViewTarget,
        slot: usize,
        out: &CellOutput,
        rows: &[Row],
        state: &ResultViewState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(spec) = state.chart_spec(&out.kinds) else {
            return div()
                .p_3()
                .child(self.muted("Nothing to chart."))
                .into_any_element();
        };
        let p = &self.palette;
        let muted = self.c(p.fg_muted);

        // Controls: chart kind, the column across, the series up, and how
        // rows that share a label are combined.
        let mut controls = h_flex().px_2().py_1().gap_1().items_center().flex_wrap();
        for (i, kind) in ChartKind::ALL.into_iter().enumerate() {
            let (icon, tip) = match kind {
                ChartKind::Bar => (LucideIcon::ChartBar, "Bar chart"),
                ChartKind::Line => (LucideIcon::ChartLine, "Line chart"),
                ChartKind::Area => (LucideIcon::ChartArea, "Area chart"),
                ChartKind::Pie => (LucideIcon::ChartPie, "Pie chart"),
            };
            let base = spec.clone();
            controls = controls.child(
                self.icon_button_sized(
                    ("rv-chart-kind", i),
                    icon,
                    tip,
                    spec.kind == kind,
                    24.,
                    14.,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mut next = base.clone();
                    next.kind = kind;
                    this.update_view(target, cx, |v| v.chart = Some(next));
                })),
            );
        }
        let columns = out.columns.len();
        let base = spec.clone();
        controls = controls.child(div().w(zpx(6.))).child(
            self.chip(
                ("rv-chart-x", slot),
                format!("X: {}", short(&out.columns[spec.x])),
                false,
            )
            .tooltip(move |window, cx| {
                Tooltip::new("The column across; click for the next one").build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                let mut next = base.clone();
                next.x = (next.x + 1) % columns;
                next.ys.retain(|y| *y != next.x);
                this.update_view(target, cx, |v| v.chart = Some(next));
            })),
        );
        let numeric: Vec<usize> = (0..columns)
            .filter(|&c| c != spec.x && out.kinds[c] == ColumnKind::Numeric)
            .collect();
        for &c in &numeric {
            let on = spec.ys.contains(&c);
            let base = spec.clone();
            let series = spec.ys.iter().position(|y| *y == c);
            controls = controls.child(
                self.chip(("rv-chart-y", c), short(&out.columns[c]), on)
                    .when_some(series, |el, s| {
                        el.child(
                            div()
                                .ml_1()
                                .size(zpx(8.))
                                .rounded_full()
                                .bg(self.series_color(s)),
                        )
                    })
                    .tooltip(move |window, cx| Tooltip::new("Plot this column").build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let mut next = base.clone();
                        if let Some(at) = next.ys.iter().position(|y| *y == c) {
                            next.ys.remove(at);
                        } else {
                            next.ys.push(c);
                        }
                        if next.ys.is_empty() {
                            next.agg = Agg::Count;
                        } else if next.agg == Agg::Count {
                            next.agg = Agg::Sum;
                        }
                        this.update_view(target, cx, |v| v.chart = Some(next));
                    })),
            );
        }
        let agg_label = if spec.ys.is_empty() {
            "Count of rows".to_string()
        } else {
            spec.agg.label().to_string()
        };
        let base = spec.clone();
        controls = controls.child(
            self.chip(("rv-chart-agg", slot), agg_label, false)
                .tooltip(move |window, cx| {
                    Tooltip::new("How rows with the same label combine; click to change")
                        .build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mut next = base.clone();
                    if !next.ys.is_empty() {
                        next.agg = cycle(&Agg::ALL, next.agg);
                    }
                    this.update_view(target, cx, |v| v.chart = Some(next));
                })),
        );

        let data = chart_data(rows, &out.kinds, &spec);
        let names: Vec<String> = if spec.ys.is_empty() {
            vec!["rows".into()]
        } else {
            spec.ys.iter().map(|y| out.columns[*y].clone()).collect()
        };
        let plot: AnyElement = if data.points.is_empty() {
            div()
                .p_3()
                .child(self.muted("No rows to chart."))
                .into_any_element()
        } else {
            // A line needs two points; one label is drawn as a bar.
            let kind = match spec.kind {
                ChartKind::Line | ChartKind::Area if data.points.len() < 2 => ChartKind::Bar,
                k => k,
            };
            match kind {
                ChartKind::Bar => {
                    let color = self.series_color(0);
                    div()
                        .h(zpx(CHART_H))
                        .child(
                            BarChart::new(data.points.clone())
                                .id(("rv-bar", slot))
                                .band(|pt| pt.label.clone())
                                .value(|pt| pt.values.first().copied().unwrap_or(0.))
                                .fill(move |_, _, _, _| color)
                                .value_axis(true)
                                .value_tick_format(fmt_number)
                                .tooltip_title(|pt| pt.label.clone().into())
                                .appear(false),
                        )
                        .into_any_element()
                }
                ChartKind::Pie => {
                    let colors: Vec<Hsla> = (0..data.points.len())
                        .map(|i| self.series_color(i))
                        .collect();
                    let points: Vec<(usize, crate::result_analysis::ChartPoint)> =
                        data.points.iter().cloned().enumerate().collect();
                    div()
                        .h(zpx(CHART_H))
                        .child(
                            PieChart::new(points)
                                .id(("rv-pie", slot))
                                .value(|(_, pt)| {
                                    pt.values.first().copied().unwrap_or(0.).max(0.) as f32
                                })
                                .color(move |(i, _)| colors[*i])
                                .label(|(_, pt)| short(&pt.label).into())
                                .outer_radius(CHART_H / 2. - 30.)
                                .inner_radius(CHART_H / 5.)
                                .tooltip_name(|(_, pt)| pt.label.clone().into())
                                .appear(false),
                        )
                        .into_any_element()
                }
                ChartKind::Line | ChartKind::Area => {
                    let fill = if spec.kind == ChartKind::Area {
                        0.15
                    } else {
                        0.
                    };
                    let mut chart = AreaChart::new(data.points.clone())
                        .id(("rv-area", slot))
                        .x(|pt| pt.label.clone())
                        .linear()
                        .y_tick_count(4)
                        .y_tick_format(fmt_number)
                        .tooltip_title(|pt| pt.label.clone().into())
                        .appear(false);
                    for (s, name) in names.iter().enumerate() {
                        let color = self.series_color(s);
                        chart = chart
                            .y(move |pt| pt.values.get(s).copied().unwrap_or(0.))
                            .stroke(color)
                            .fill(color.opacity(fill))
                            .name(name.clone());
                    }
                    div().h(zpx(CHART_H)).child(chart).into_any_element()
                }
            }
        };
        let mut notes = Vec::new();
        if matches!(spec.kind, ChartKind::Bar | ChartKind::Pie) && names.len() > 1 {
            notes.push(format!(
                "{} shows {}; Line and Area show every series.",
                if spec.kind == ChartKind::Bar {
                    "Bar"
                } else {
                    "Pie"
                },
                names[0]
            ));
        }
        if data.hidden > 0 {
            notes.push(format!(
                "{} more labels not drawn.",
                fmt_number(data.hidden as f64)
            ));
        }
        if let Some(limit) = out.truncated_at {
            notes.push(format!(
                "This chart uses only the first {} rows.",
                fmt_number(limit as f64)
            ));
        }
        v_flex()
            .child(controls)
            .child(
                div()
                    .id("result-chart")
                    .described(Role::Image, format!("Chart of {}", names.join(", ")))
                    .aria_description("The Table view has the same numbers.")
                    .px_3()
                    .py_1()
                    .child(plot),
            )
            .when(!notes.is_empty(), |el| {
                el.child(
                    div()
                        .px_3()
                        .pb_1()
                        .text_small()
                        .text_color(muted)
                        .child(notes.join(" ")),
                )
            })
            .into_any_element()
    }

    fn stats_view(&self, out: &CellOutput, rows: &[Row]) -> AnyElement {
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let stats = column_stats(&out.columns, &out.kinds, rows);
        let mut grid = h_flex().p_2().gap_2().flex_wrap().items_start();
        for (c, s) in stats.iter().enumerate() {
            let pair = |k: &str, v: String| {
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(div().text_color(muted).child(k.to_string()))
                    .child(div().child(v))
            };
            let share = s.null_share();
            let mut card = v_flex()
                .w(zpx(250.))
                .gap_0p5()
                .p_2()
                .rounded(zpx(6.))
                .border_1()
                .border_color(self.ca(p.border, 0.7))
                .bg(self.c(p.bg1))
                .text_small()
                .child(
                    h_flex()
                        .gap_1()
                        .items_baseline()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(short(&s.name)),
                        )
                        .child(div().text_xs().text_color(muted).child(s.kind.label())),
                )
                .child(pair(
                    "nulls",
                    format!("{} ({:.0}%)", fmt_number(s.nulls as f64), share * 100.),
                ))
                .child(
                    div()
                        .h(zpx(3.))
                        .w_full()
                        .rounded_full()
                        .bg(self.ca(p.ok, 0.35))
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .w(relative(share as f32))
                                .bg(self.c(p.warn)),
                        ),
                )
                .child(pair(
                    "distinct",
                    format!(
                        "{}{}",
                        fmt_number(s.distinct as f64),
                        if s.distinct_capped { "+" } else { "" }
                    ),
                ));
            if let Some(n) = &s.numbers {
                card = card
                    .child(pair("min", fmt_number(n.min)))
                    .child(pair("max", fmt_number(n.max)))
                    .child(pair("avg", fmt_number(n.avg)))
                    .child(pair("median", fmt_number(n.median)))
                    .child(pair("sum", fmt_number(n.sum)));
                let bins = histogram(&column_numbers(rows, c), 12);
                if bins.len() > 1 {
                    let color = self.ca(p.accent, 0.7);
                    card = card.child(
                        div().h(zpx(60.)).mt_1().child(
                            BarChart::new(bins)
                                .id(("rv-hist", c))
                                .band(|b| format!("{}–{}", fmt_number(b.low), fmt_number(b.high)))
                                .value(|b| b.count as f64)
                                .fill(move |_, _, _, _| color)
                                .label_axis(false)
                                .grid(false)
                                .padding_inner(0.15)
                                .appear(false),
                        ),
                    );
                }
            } else if s.kind == ColumnKind::Text {
                card = card.child(pair("length", format!("{}–{}", s.min_len, s.max_len)));
            }
            if !s.top.is_empty() && s.distinct < s.rows - s.nulls {
                card = card.child(div().pt_1().text_color(muted).child("most common"));
                for (value, count) in s.top.iter().take(3) {
                    card = card.child(pair(&short(value), fmt_number(*count as f64)));
                }
            }
            grid = grid.child(card);
        }
        grid.into_any_element()
    }

    fn pivot_view(
        &self,
        target: ViewTarget,
        slot: usize,
        out: &CellOutput,
        rows: &[Row],
        state: &ResultViewState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(spec) = state.pivot_spec(&out.kinds) else {
            return div()
                .p_3()
                .child(self.muted("A pivot needs at least two columns."))
                .into_any_element();
        };
        let p = &self.palette;
        let line = self.ca(p.border, 0.5);
        let columns = out.columns.len();
        let set = move |this: &mut Self, cx: &mut Context<Self>, next: PivotSpec| {
            this.update_view(target, cx, |v| v.pivot = Some(next));
        };

        let base = spec.clone();
        let rows_chip = self
            .chip(
                ("rv-pivot-row", slot),
                format!("Rows: {}", short(&out.columns[spec.row])),
                false,
            )
            .tooltip(move |window, cx| {
                Tooltip::new("The column down the side; click for the next one").build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                let mut next = base.clone();
                next.row = (next.row + 1) % columns;
                if next.row == next.column {
                    next.row = (next.row + 1) % columns;
                }
                set(this, cx, next);
            }));
        let base = spec.clone();
        let columns_chip = self
            .chip(
                ("rv-pivot-col", slot),
                format!("Columns: {}", short(&out.columns[spec.column])),
                false,
            )
            .tooltip(move |window, cx| {
                Tooltip::new("The column across the top; click for the next one").build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                let mut next = base.clone();
                next.column = (next.column + 1) % columns;
                if next.column == next.row {
                    next.column = (next.column + 1) % columns;
                }
                set(this, cx, next);
            }));
        let values: Vec<Option<usize>> = std::iter::once(None)
            .chain(
                (0..columns)
                    .filter(|&c| out.kinds[c] == ColumnKind::Numeric)
                    .map(Some),
            )
            .collect();
        let base = spec.clone();
        let value_label = match spec.value {
            Some(v) => format!("Value: {}", short(&out.columns[v])),
            None => "Value: count of rows".into(),
        };
        let value_chip = self
            .chip(("rv-pivot-value", slot), value_label, false)
            .tooltip(move |window, cx| {
                Tooltip::new("What each cell holds; click for the next number column")
                    .build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                let mut next = base.clone();
                next.value = cycle(&values, next.value);
                next.agg = if next.value.is_some() {
                    if next.agg == Agg::Count {
                        Agg::Sum
                    } else {
                        next.agg
                    }
                } else {
                    Agg::Count
                };
                set(this, cx, next);
            }));
        let base = spec.clone();
        let agg_chip = spec.value.is_some().then(|| {
            self.chip(("rv-pivot-agg", slot), spec.agg.label(), false)
                .tooltip(move |window, cx| {
                    Tooltip::new("How the values combine; click to change").build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mut next = base.clone();
                    next.agg = cycle(&Agg::ALL, next.agg);
                    set(this, cx, next);
                }))
        });
        let controls = h_flex()
            .px_2()
            .py_1()
            .gap_1()
            .items_center()
            .flex_wrap()
            .child(
                Icon::new(LucideIcon::Grid3x3)
                    .size(zpx(13.))
                    .text_color(self.c(p.fg_muted)),
            )
            .child(rows_chip)
            .child(columns_chip)
            .child(value_chip)
            .children(agg_chip);

        let table = pivot(rows, spec.row, spec.column, spec.value, spec.agg);
        let mut header = h_flex()
            .border_b_1()
            .border_color(line)
            .bg(self.c(p.bg1))
            .child(self.header_cell(
                &format!("{} \\ {}", out.columns[spec.row], out.columns[spec.column]),
                "",
                false,
            ));
        for key in &table.column_keys {
            header = header.child(self.header_cell(key, "", true));
        }
        let mut body = v_flex().child(header);
        let max = table
            .cells
            .iter()
            .flatten()
            .flatten()
            .fold(0f64, |m, v| m.max(v.abs()));
        for (r, key) in table.row_keys.iter().enumerate() {
            let mut row = h_flex()
                .border_b_1()
                .border_color(line)
                .child(self.header_cell(key, "", false).bg(self.ca(p.fg0, 0.03)));
            for value in &table.cells[r] {
                let cell = self.value_cell(value.map(fmt_number).as_deref(), true);
                // Shade by size, like a heat map.
                let shade = value
                    .filter(|_| max > 0.)
                    .map(|v| (v.abs() / max) as f32 * 0.35);
                row = row.child(match (value, shade) {
                    (Some(_), Some(a)) => cell.bg(self.ca(p.accent, a)),
                    (None, _) => div()
                        .w(zpx(COLUMN_W))
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .text_right()
                        .text_color(self.c(p.fg_muted))
                        .child("·"),
                    _ => cell,
                });
            }
            body = body.child(row);
        }
        v_flex()
            .child(controls)
            .child(
                div()
                    .id(("rv-pivot", slot))
                    .overflow_x_scroll()
                    .text_small()
                    .child(body),
            )
            .into_any_element()
    }
}

/// Writes `text` to a new file only the user can read: rows can hold
/// sensitive data.
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)?.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorting_cycles_through_ascending_descending_and_off() {
        assert_eq!(next_sort(None, 2), Some((2, true)));
        assert_eq!(next_sort(Some((2, true)), 2), Some((2, false)));
        assert_eq!(next_sort(Some((2, false)), 2), None);
        assert_eq!(next_sort(Some((1, false)), 2), Some((2, true)));
    }

    #[test]
    fn a_pivot_starts_from_two_labels_and_a_number() {
        use ColumnKind::*;
        let spec = default_pivot(&[Text, Numeric, Text, Numeric]).unwrap();
        assert_eq!(
            (spec.row, spec.column, spec.value, spec.agg),
            (0, 2, Some(1), Agg::Sum)
        );
        let spec = default_pivot(&[Text, Text]).unwrap();
        assert_eq!((spec.value, spec.agg), (None, Agg::Count));
        assert!(default_pivot(&[Text]).is_none());
    }

    #[test]
    fn long_values_are_cut_and_flattened() {
        assert_eq!(short("a\nb"), "a b");
        assert_eq!(short(&"x".repeat(100)).chars().count(), VALUE_CHARS);
    }
}
