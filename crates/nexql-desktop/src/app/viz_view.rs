//! Draws the charts, stat tiles and tables the assistant writes in a `viz`
//! fence (see `nexql-viz` and `docs/viz-spec.md`).
//!
//! Everything but the line and pie shapes is plain positioned boxes: values
//! become fractions of the plot, so the chart follows the width of the chat.
//! Lines, areas and pies are painted on a canvas over the same plot.

use crate::access::{Control as _, Role};
use crate::kit::{tpx, zpx};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Div, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    PathBuilder, StatefulInteractiveElement as _, Styled as _, canvas, div, point,
    prelude::FluentBuilder as _, relative,
};
use nexql_viz::{
    Block, Cell, Chart, ChartKind, DataTable, Mark, Rule, Stat, Ticks, Tone, fmt_axis, fmt_num,
    parse,
};

use super::ui::{CARD_RADIUS, TextScale as _};
use super::{Context, NexqlDesktopApp};

/// Room above and below the plot so edge points are not clipped.
const PLOT_PAD_Y: f32 = 8.0;
/// Room left and right of a line so its end points are not clipped.
const LINE_PAD_X: f32 = 10.0;
const GUTTER_W: f32 = 40.0;

/// One polyline to paint, with points as fractions of the plot (y up).
struct Poly {
    points: Vec<Option<(f32, f32)>>,
    color: Hsla,
    fill_to: Option<f32>,
}

/// The numbers of a chart as a list, for a screen reader.
fn chart_in_words(chart: &Chart) -> String {
    /// More than anyone listens to; the answer usually has the query too.
    const POINTS: usize = 60;
    let unit = chart.unit.as_deref().unwrap_or_default();
    let mut lines: Vec<String> = chart
        .x
        .labels
        .iter()
        .take(POINTS)
        .enumerate()
        .map(|(i, label)| {
            let values: Vec<String> = chart
                .series
                .iter()
                .map(|s| match s.values.get(i).copied().flatten() {
                    Some(v) => {
                        format!("{} {}{unit}", s.name, crate::result_analysis::fmt_number(v))
                    }
                    None => format!("{} none", s.name),
                })
                .collect();
            format!("{label}: {}", values.join(", "))
        })
        .collect();
    if chart.x.len() > POINTS {
        lines.push(format!("{} more points", chart.x.len() - POINTS));
    }
    lines.join("; ")
}

impl NexqlDesktopApp {
    /// The body of one `viz` fence. While the answer is still streaming an
    /// unfinished spec shows a quiet placeholder instead of an error.
    pub(super) fn render_viz(
        &self,
        id: usize,
        body: &str,
        streaming: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match parse(body, &self.ai.tables) {
            Ok(doc) => {
                let mut out = v_flex().w_full().gap_2();
                for (i, block) in doc.blocks.iter().enumerate() {
                    out = out.child(match block {
                        Block::Chart(chart) => self.render_chart(chart, id * 100 + i, cx),
                        Block::Stats(stats) => self.render_stats(stats),
                        Block::Table(table) => self.render_data_table(table, cx),
                    });
                }
                out.into_any_element()
            }
            Err(_) if streaming => self
                .viz_card()
                .child(self.muted("Drawing…"))
                .into_any_element(),
            Err(err) => {
                let mono = cx.theme().mono_font_family.clone();
                let mut shown: String = body.chars().take(500).collect();
                if body.chars().count() > 500 {
                    shown.push('…');
                }
                self.viz_card()
                    .child(
                        div()
                            .text_ui()
                            .text_color(self.c(self.palette.warn))
                            .child("This chart could not be drawn"),
                    )
                    .child(self.muted(err.to_string()))
                    .child(
                        div()
                            .text_small()
                            .font_family(mono)
                            .text_color(self.c(self.palette.fg_muted))
                            .child(shown),
                    )
                    .into_any_element()
            }
        }
    }

    fn viz_card(&self) -> Div {
        v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded(zpx(CARD_RADIUS))
            .bg(self.ca(self.palette.fg0, 0.035))
            .border_1()
            .border_color(self.ca(self.palette.fg0, 0.09))
    }

    fn viz_tone_color(&self, tone: Tone) -> Hsla {
        match tone {
            Tone::Accent => self.c(self.palette.accent),
            Tone::Muted => self.c(self.palette.fg_muted),
            Tone::Good => self.c(self.palette.ok),
            Tone::Warn => self.c(self.palette.warn),
            Tone::Bad => self.c(self.palette.err),
            Tone::Blue => self.c(0x7C9CF5FF),
            Tone::Purple => self.c(0xA78BFAFF),
            Tone::Teal => self.c(0x2DD4BFFF),
        }
    }

    fn viz_title(&self, title: &str) -> Div {
        div()
            .text_ui()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.c(self.palette.fg0))
            .child(title.to_string())
    }

    // ----- stat tiles --------------------------------------------------------

    fn render_stats(&self, stats: &[Stat]) -> AnyElement {
        let mut row = h_flex().w_full().gap_2();
        for stat in stats {
            let color = stat
                .tone
                .map_or(self.c(self.palette.fg0), |t| self.viz_tone_color(t));
            row = row.child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .px_3()
                    .py_2()
                    .rounded(zpx(12.))
                    .bg(self.ca(self.palette.fg0, 0.035))
                    .border_1()
                    .border_color(self.ca(self.palette.fg0, 0.09))
                    .child(
                        div()
                            .text_size(tpx(19.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(stat.value.clone()),
                    )
                    .child(
                        div()
                            .text_small()
                            .text_color(self.c(self.palette.fg_muted))
                            .child(stat.label.clone()),
                    )
                    .when_some(stat.note.clone(), |el, note| el.child(self.muted(note))),
            );
        }
        row.into_any_element()
    }

    // ----- table -------------------------------------------------------------

    fn cell_color(&self, cell: &Cell) -> Hsla {
        cell.tone
            .map_or(self.c(self.palette.fg0), |t| self.viz_tone_color(t))
    }

    fn render_data_table(&self, table: &DataTable, cx: &mut Context<Self>) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let border = self.ca(self.palette.fg0, 0.09);
        let mut out = v_flex()
            .w_full()
            .rounded(zpx(12.))
            .border_1()
            .border_color(border)
            .overflow_hidden()
            .bg(self.ca(self.palette.fg0, 0.02));
        if let Some(title) = &table.title {
            out = out.child(div().px_3().pt_2().child(self.viz_title(title)));
        }
        let mut head = h_flex()
            .w_full()
            .px_3()
            .py_1p5()
            .gap_3()
            .bg(self.ca(self.palette.fg0, 0.04));
        for (i, name) in table.columns.iter().enumerate() {
            head = head.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_small()
                    .font_family(mono.clone())
                    .text_color(self.c(self.palette.fg_muted))
                    .when(table.numeric[i], |el| el.flex().justify_end())
                    .child(name.clone()),
            );
        }
        out = out.child(head);
        for row in &table.rows {
            let mut line = h_flex()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_3()
                .border_t_1()
                .border_color(border);
            for (i, cell) in row.iter().enumerate() {
                line = line.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_small()
                        .font_family(mono.clone())
                        .text_color(self.cell_color(cell))
                        .when(table.numeric[i], |el| el.flex().justify_end())
                        .child(cell.text.clone()),
                );
            }
            out = out.child(line);
        }
        if table.more > 0 {
            out = out.child(
                div()
                    .px_3()
                    .py_1p5()
                    .border_t_1()
                    .border_color(border)
                    .child(self.muted(format!("+{} more rows", table.more))),
            );
        }
        out.into_any_element()
    }

    // ----- charts ------------------------------------------------------------

    fn render_chart(&self, chart: &Chart, id: usize, cx: &mut Context<Self>) -> AnyElement {
        let mut card = self.viz_card();
        if let Some(title) = &chart.title {
            card = card.child(self.viz_title(title));
        }
        if chart.legend && chart.kind != ChartKind::Pie {
            card = card.child(self.legend(chart));
        }
        card.id(("viz-chart", id))
            .described(
                Role::Image,
                chart
                    .title
                    .as_ref()
                    .map_or_else(|| "Chart".to_string(), |title| format!("Chart: {title}")),
            )
            .aria_description(chart_in_words(chart))
            .child(match chart.kind {
                ChartKind::Pie => self.pie(chart, cx),
                ChartKind::HBar => self.hbar(chart, cx),
                _ => self.plot(chart, id, cx),
            })
            .into_any_element()
    }

    fn legend(&self, chart: &Chart) -> Div {
        let mut row = h_flex().flex_wrap().gap_x_4().gap_y_1();
        for s in &chart.series {
            let name = if s.axis2 && chart.uses_axis2() {
                format!("{} (right scale)", s.name)
            } else {
                s.name.clone()
            };
            row = row.child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .w(zpx(14.))
                            .h(zpx(3.))
                            .rounded_full()
                            .bg(self.viz_tone_color(s.tone)),
                    )
                    .child(self.muted(name)),
            );
        }
        row
    }

    /// The mark, if any, that covers axis position `pos`.
    fn mark_at(chart: &Chart, pos: f64) -> Option<&Mark> {
        chart
            .marks
            .iter()
            .find(|m| pos >= m.from - 1e-9 && pos <= m.to + 1e-9)
    }

    /// Fraction across the plot for an axis position.
    fn fx(chart: &Chart, pos: f64) -> f32 {
        let n = chart.x.len();
        match chart.kind {
            ChartKind::Bar => ((pos + 0.5) / n.max(1) as f64) as f32,
            _ => {
                let (lo, hi) = chart.x.range();
                if (hi - lo).abs() < f64::EPSILON {
                    0.5
                } else {
                    ((pos - lo) / (hi - lo)) as f32
                }
            }
        }
    }

    fn fy(ticks: &Ticks, v: f64) -> f32 {
        let span = (ticks.hi - ticks.lo).max(f64::EPSILON);
        (((v - ticks.lo) / span) as f32).clamp(0.0, 1.0)
    }

    fn unit_text(chart: &Chart, v: f64) -> String {
        format!("{}{}", fmt_num(v), chart.unit.as_deref().unwrap_or(""))
    }

    /// Line, area and vertical bar charts.
    fn plot(&self, chart: &Chart, id: usize, _cx: &mut Context<Self>) -> AnyElement {
        let t1 = chart.ticks(false);
        let t2 = chart.uses_axis2().then(|| chart.ticks(true));
        let bars = chart.kind == ChartKind::Bar;
        let pad_x = if bars { 0.0 } else { LINE_PAD_X };
        let n = chart.x.len();
        let grid = self.ca(self.palette.fg0, 0.08);
        let muted = self.c(self.palette.fg_muted);

        // ----- grid and bands (full width)
        let mut grid_layer = div()
            .absolute()
            .top(zpx(PLOT_PAD_Y))
            .bottom(zpx(PLOT_PAD_Y))
            .left_0()
            .right_0();
        for t in &t1.values {
            let f = Self::fy(&t1, *t);
            grid_layer = grid_layer.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(relative(1.0 - f))
                    .h(zpx(1.))
                    .bg(grid),
            );
        }

        // ----- data layer (inset for lines)
        let mut data = div()
            .absolute()
            .top(zpx(PLOT_PAD_Y))
            .bottom(zpx(PLOT_PAD_Y))
            .left(zpx(pad_x))
            .right(zpx(pad_x));

        for mark in &chart.marks {
            let (a, b) = if bars {
                (
                    mark.from as f32 / n.max(1) as f32,
                    (mark.to as f32 + 1.0) / n.max(1) as f32,
                )
            } else {
                (Self::fx(chart, mark.from), Self::fx(chart, mark.to))
            };
            let color = self.viz_tone_color(mark.tone);
            data = data.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(relative(a))
                    .w(relative((b - a).max(0.0)))
                    .min_w(zpx(2.))
                    .bg(color.opacity(0.13)),
            );
            if let Some(label) = &mark.label {
                data = data.child(
                    div()
                        .absolute()
                        .top(zpx(2.))
                        .left(relative(a))
                        .w(relative((b - a).max(0.0)))
                        .min_w(zpx(2.))
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .text_small()
                                .whitespace_nowrap()
                                .text_color(color)
                                .child(label.clone()),
                        ),
                );
            }
        }
        for rule in &chart.rules {
            data = data.child(self.rule_element(chart, rule, &t1));
        }

        // ----- series
        if bars {
            data = self.bars(chart, &t1, t2.as_ref(), data);
        } else {
            let mut polys = Vec::new();
            let mut dots: Vec<(f32, f32, Hsla)> = Vec::new();
            for s in &chart.series {
                let ticks = if s.axis2 {
                    t2.as_ref().unwrap_or(&t1)
                } else {
                    &t1
                };
                let base = self.viz_tone_color(s.tone);
                let points: Vec<Option<(f32, f32)>> = s
                    .values
                    .iter()
                    .enumerate()
                    .map(|(i, v)| v.map(|v| (Self::fx(chart, chart.x.pos(i)), Self::fy(ticks, v))))
                    .collect();
                if n <= 30 {
                    for (i, p) in points.iter().enumerate() {
                        if let Some((x, y)) = p {
                            let color = Self::mark_at(chart, chart.x.pos(i))
                                .map_or(base, |m| self.viz_tone_color(m.tone));
                            dots.push((*x, *y, color));
                        }
                    }
                }
                polys.push(Poly {
                    points,
                    color: base,
                    fill_to: (chart.kind == ChartKind::Area)
                        .then(|| Self::fy(ticks, 0.0_f64.max(ticks.lo))),
                });
            }
            data = data.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let at = |x: f32, y: f32| {
                            point(
                                bounds.origin.x + bounds.size.width * x,
                                bounds.origin.y + bounds.size.height * (1.0 - y),
                            )
                        };
                        for poly in &polys {
                            if let Some(base) = poly.fill_to {
                                for run in runs(&poly.points) {
                                    let mut b = PathBuilder::fill();
                                    let first = run[0];
                                    b.move_to(at(first.0, base));
                                    for (x, y) in &run {
                                        b.line_to(at(*x, *y));
                                    }
                                    let last = run[run.len() - 1];
                                    b.line_to(at(last.0, base));
                                    b.close();
                                    if let Ok(path) = b.build() {
                                        window.paint_path(path, poly.color.opacity(0.14));
                                    }
                                }
                            }
                            for run in runs(&poly.points) {
                                if run.len() < 2 {
                                    continue;
                                }
                                let mut b = PathBuilder::stroke(zpx(2.));
                                b.move_to(at(run[0].0, run[0].1));
                                for (x, y) in &run[1..] {
                                    b.line_to(at(*x, *y));
                                }
                                if let Ok(path) = b.build() {
                                    window.paint_path(path, poly.color);
                                }
                            }
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );
            for (x, y, color) in dots {
                data = data.child(
                    div()
                        .absolute()
                        .left(relative(x))
                        .top(relative(1.0 - y))
                        .w(zpx(0.))
                        .h(zpx(0.))
                        .child(
                            div()
                                .absolute()
                                .left(zpx(-3.5))
                                .top(zpx(-3.5))
                                .size(zpx(7.))
                                .rounded_full()
                                .bg(color),
                        ),
                );
            }
        }

        // ----- y gutters
        let gutter = |ticks: &Ticks, right: bool| {
            let mut g = div()
                .relative()
                .flex_shrink_0()
                .w(zpx(GUTTER_W))
                .h_full()
                .child({
                    let mut inner = div()
                        .absolute()
                        .top(zpx(PLOT_PAD_Y))
                        .bottom(zpx(PLOT_PAD_Y))
                        .left_0()
                        .right_0();
                    for t in &ticks.values {
                        let f = Self::fy(ticks, *t);
                        inner = inner.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .top(relative(1.0 - f))
                                .h(zpx(0.))
                                .flex()
                                .items_center()
                                .when(right, |el| el.justify_start().pl_2())
                                .when(!right, |el| el.justify_end().pr_2())
                                .child(
                                    div()
                                        .text_small()
                                        .whitespace_nowrap()
                                        .text_color(muted)
                                        .child(fmt_axis(*t)),
                                ),
                        );
                    }
                    inner
                });
            g = g.flex_shrink_0();
            g
        };

        let plot_row = h_flex()
            .w_full()
            .h(zpx(chart.height))
            .child(gutter(&t1, false))
            .child(
                div()
                    .id(("viz-plot", id))
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(grid_layer)
                    .child(data),
            )
            .when_some(t2.as_ref(), |el, t| el.child(gutter(t, true)));

        // ----- x labels
        let max_labels = {
            let avg = chart
                .x
                .labels
                .iter()
                .map(|l| l.chars().count())
                .sum::<usize>() as f32
                / n.max(1) as f32;
            if avg <= 3.0 {
                12
            } else if avg <= 6.0 {
                8
            } else {
                6
            }
        };
        let step = n.div_ceil(max_labels).max(1);
        let mut labels = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(zpx(pad_x))
            .right(zpx(pad_x));
        for (i, label) in chart.x.labels.iter().enumerate() {
            if i % step != 0 && i != n - 1 {
                continue;
            }
            // The last label is skipped when it would crowd the one before it.
            if i == n - 1 && i % step != 0 && n - 1 - (n - 1) / step * step < step / 2 + 1 {
                continue;
            }
            labels = labels.child(
                div()
                    .absolute()
                    .top_0()
                    .left(relative(Self::fx(chart, chart.x.pos(i))))
                    .w(zpx(0.))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .text_small()
                            .whitespace_nowrap()
                            .text_color(muted)
                            .child(label.clone()),
                    ),
            );
        }
        let x_row = h_flex()
            .w_full()
            .h(zpx(18.))
            .child(div().w(zpx(GUTTER_W)).flex_shrink_0())
            .child(div().relative().flex_1().min_w_0().h_full().child(labels))
            .when(t2.is_some(), |el| {
                el.child(div().w(zpx(GUTTER_W)).flex_shrink_0())
            });

        v_flex()
            .w_full()
            .child(plot_row)
            .child(x_row)
            .into_any_element()
    }

    fn rule_element(&self, chart: &Chart, rule: &Rule, ticks: &Ticks) -> Div {
        let color = self.viz_tone_color(rule.tone);
        if rule.horizontal {
            let f = Self::fy(ticks, rule.at);
            return div()
                .absolute()
                .left_0()
                .right_0()
                .top(relative(1.0 - f))
                .h(zpx(0.))
                .border_t_1()
                .border_dashed()
                .border_color(color)
                .when_some(rule.label.clone(), |el, label| {
                    el.child(
                        div()
                            .absolute()
                            .right_0()
                            .bottom(zpx(2.))
                            .text_small()
                            .whitespace_nowrap()
                            .text_color(color)
                            .child(label),
                    )
                });
        }
        let f = Self::fx(chart, rule.at);
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(relative(f))
            .w(zpx(0.))
            .border_l_1()
            .border_dashed()
            .border_color(color)
            .when_some(rule.label.clone(), |el, label| {
                el.child(
                    div()
                        .absolute()
                        .top(zpx(-PLOT_PAD_Y - 2.0))
                        .left(zpx(4.))
                        .text_small()
                        .whitespace_nowrap()
                        .text_color(color)
                        .child(label),
                )
            })
    }

    /// Vertical bars: grouped, or stacked.
    fn bars(&self, chart: &Chart, t1: &Ticks, t2: Option<&Ticks>, mut data: Div) -> Div {
        let n = chart.x.len().max(1);
        let groups = if chart.stack {
            1
        } else {
            chart.series.len().max(1)
        };
        let slot = 1.0 / n as f32;
        let bar_w = slot * 0.72 / groups as f32;
        let muted = self.c(self.palette.fg_muted);
        let label_bars = chart.labels && (chart.series.len() == 1 || chart.stack);
        for i in 0..n {
            let mut stacked_up = 0.0_f64;
            for (si, s) in chart.series.iter().enumerate() {
                let Some(v) = s.values.get(i).copied().flatten() else {
                    continue;
                };
                let ticks = if s.axis2 { t2.unwrap_or(t1) } else { t1 };
                let (from, to) = if chart.stack && v > 0.0 {
                    let from = stacked_up;
                    stacked_up += v;
                    (from, stacked_up)
                } else {
                    (0.0, v)
                };
                let (lo, hi) = (from.min(to), from.max(to));
                let f_lo = Self::fy(ticks, lo);
                let f_hi = Self::fy(ticks, hi);
                let left = i as f32 * slot
                    + slot * 0.14
                    + if chart.stack { 0.0 } else { bar_w * si as f32 };
                let color = Self::mark_at(chart, i as f64)
                    .map_or(self.viz_tone_color(s.tone), |m| self.viz_tone_color(m.tone));
                data = data.child(
                    div()
                        .absolute()
                        .left(relative(left))
                        .w(relative(if chart.stack { slot * 0.72 } else { bar_w }))
                        .bottom(relative(f_lo))
                        .h(relative((f_hi - f_lo).max(0.0)))
                        .min_h(zpx(2.))
                        .rounded_t(zpx(4.))
                        .bg(color),
                );
                if label_bars && (!chart.stack || si + 1 == chart.series.len()) {
                    let text = chart
                        .text
                        .as_ref()
                        .and_then(|t| t.get(i).cloned())
                        .unwrap_or_else(|| {
                            Self::unit_text(chart, if chart.stack { stacked_up } else { v })
                        });
                    data = data.child(
                        div()
                            .absolute()
                            .left(relative(i as f32 * slot))
                            .w(relative(slot))
                            .bottom(relative(f_hi))
                            .mb(zpx(3.))
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .text_small()
                                    .whitespace_nowrap()
                                    .text_color(muted)
                                    .child(text),
                            ),
                    );
                }
            }
        }
        data
    }

    /// Horizontal bars: one row per label, value at the end.
    fn hbar(&self, chart: &Chart, cx: &mut Context<Self>) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let Some(series) = chart.series.first() else {
            return div().into_any_element();
        };
        let max = series
            .values
            .iter()
            .flatten()
            .copied()
            .fold(0.0_f64, f64::max)
            .max(f64::EPSILON);
        let mut rows = v_flex().w_full().gap_2();
        for (i, label) in chart.x.labels.iter().enumerate() {
            let v = series.values.get(i).copied().flatten().unwrap_or(0.0);
            let color = Self::mark_at(chart, i as f64)
                .map_or(self.viz_tone_color(series.tone), |m| {
                    self.viz_tone_color(m.tone)
                });
            let text = chart
                .text
                .as_ref()
                .and_then(|t| t.get(i).cloned())
                .unwrap_or_else(|| Self::unit_text(chart, v));
            rows = rows.child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .w(relative(0.36))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_small()
                            .font_family(mono.clone())
                            .text_color(self.c(self.palette.fg0))
                            .child(label.clone()),
                    )
                    .child(
                        div().flex_1().min_w_0().h(zpx(14.)).child(
                            div()
                                .h_full()
                                .w(relative((v / max).clamp(0.0, 1.0) as f32))
                                .min_w(zpx(4.))
                                .rounded(zpx(7.))
                                .bg(color),
                        ),
                    )
                    .child(
                        div()
                            .w(zpx(64.))
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .text_small()
                            .font_family(mono.clone())
                            .text_color(self.c(self.palette.fg0))
                            .child(text),
                    ),
            );
        }
        rows.into_any_element()
    }

    /// Pie and donut: wedges on a canvas, the legend beside it.
    fn pie(&self, chart: &Chart, _cx: &mut Context<Self>) -> AnyElement {
        let Some(series) = chart.series.first() else {
            return div().into_any_element();
        };
        let values: Vec<f64> = series
            .values
            .iter()
            .map(|v| v.unwrap_or(0.0).max(0.0))
            .collect();
        let total: f64 = values.iter().sum::<f64>().max(f64::EPSILON);
        let colors: Vec<Hsla> = (0..values.len())
            .map(|i| self.viz_tone_color(Tone::CYCLE[i % Tone::CYCLE.len()]))
            .collect();
        let slices: Vec<(f32, f32, Hsla)> = {
            let mut start = 0.0_f32;
            values
                .iter()
                .zip(&colors)
                .map(|(v, c)| {
                    let sweep = (*v / total) as f32 * std::f32::consts::TAU;
                    let s = (start, start + sweep, *c);
                    start += sweep;
                    s
                })
                .collect()
        };
        let donut = chart.donut;
        let size = chart.height.min(180.0);
        let wheel = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let cx0 = bounds.origin.x + bounds.size.width * 0.5;
                let cy0 = bounds.origin.y + bounds.size.height * 0.5;
                let r = bounds.size.width.min(bounds.size.height) * 0.5;
                let inner = if donut { r * 0.58 } else { zpx(0.) };
                for (a0, a1, color) in &slices {
                    if a1 - a0 < 1e-4 {
                        continue;
                    }
                    let steps = (((a1 - a0) / 0.06).ceil() as usize).max(2);
                    let pt = |rad: gpui_kit::Pixels, a: f32| {
                        let a = a - std::f32::consts::FRAC_PI_2;
                        point(cx0 + rad * a.cos(), cy0 + rad * a.sin())
                    };
                    let mut b = PathBuilder::fill();
                    b.move_to(pt(r, *a0));
                    for k in 1..=steps {
                        b.line_to(pt(r, a0 + (a1 - a0) * k as f32 / steps as f32));
                    }
                    if donut {
                        for k in (0..=steps).rev() {
                            b.line_to(pt(inner, a0 + (a1 - a0) * k as f32 / steps as f32));
                        }
                    } else {
                        b.line_to(point(cx0, cy0));
                    }
                    b.close();
                    if let Ok(path) = b.build() {
                        window.paint_path(path, *color);
                    }
                }
            },
        )
        .size(zpx(size));
        let mut legend = v_flex().flex_1().min_w_0().gap_1p5();
        for (i, label) in chart.x.labels.iter().enumerate() {
            let pct = values.get(i).copied().unwrap_or(0.0) / total * 100.0;
            legend = legend.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().size(zpx(9.)).rounded_full().bg(colors[i]))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_small()
                            .text_color(self.c(self.palette.fg0))
                            .child(label.clone()),
                    )
                    .child(self.muted(format!(
                        "{} · {}%",
                        Self::unit_text(chart, values.get(i).copied().unwrap_or(0.0)),
                        fmt_num(pct)
                    ))),
            );
        }
        h_flex()
            .w_full()
            .gap_4()
            .items_center()
            .child(div().flex_shrink_0().child(wheel))
            .child(legend)
            .into_any_element()
    }
}

/// Consecutive present points, so a gap breaks the line.
fn runs(points: &[Option<(f32, f32)>]) -> Vec<Vec<(f32, f32)>> {
    let mut out: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut current: Vec<(f32, f32)> = Vec::new();
    for p in points {
        match p {
            Some(p) => current.push(*p),
            None => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chart_can_be_read_as_a_list() {
        let body = r#"{"type":"bar","title":"Orders","x":["Mon","Tue"],"y":{"paid":[1200,null]}}"#;
        let doc = parse(body, &nexql_viz::NoTables).unwrap();
        let Block::Chart(chart) = &doc.blocks[0] else {
            panic!("a chart");
        };
        assert_eq!(chart_in_words(chart), "Mon: paid 1,200; Tue: paid none");
    }

    #[test]
    fn gaps_break_a_line() {
        let runs = runs(&[Some((0.0, 0.0)), Some((0.5, 1.0)), None, Some((1.0, 0.5))]);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].len(), 2);
        assert_eq!(runs[1].len(), 1);
    }
}
