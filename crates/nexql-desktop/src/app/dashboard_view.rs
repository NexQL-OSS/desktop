//! The Dashboard tab of the DBA panel: live activity graphs that refresh on
//! their own while the tab is open, headline tiles coloured by health, and
//! detail panels. The data and SQL live in `crate::dashboard`.

use crate::access::{Control as _, Role, spoken};
use crate::kit::zpx;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::chart::AreaChart;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};

use super::dba_view::{DbaReply, DbaTab};
use super::ui::Btn;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, UiEvent};
use crate::dashboard::{
    Align, DEFAULT_REFRESH_SECS, GRAPHS, HISTORY_POINTS, History, Kpis, Level,
    PANEL_MIN_INTERVAL_SECS, PANELS, REFRESH_CHOICES, Sample, Scope, Tone, exists_sql, fmt_axis,
    panel_hint, tiles,
};

type Rows = Vec<Vec<Option<String>>>;

/// What a panel shows.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum PanelData {
    Rows(Rows),
    /// The relation it reads does not exist; the text says what to install.
    Unavailable(&'static str),
    Error(String),
}

/// One panel's answer.
#[derive(Debug, Clone)]
pub(super) struct PanelReply {
    pub key: &'static str,
    pub data: PanelData,
}

pub(super) struct DashState {
    pub scope: Scope,
    /// Seconds between automatic refreshes; 0 is off.
    pub refresh_secs: u64,
    pub history: History,
    pub kpis: Option<Kpis>,
    pub panels: HashMap<&'static str, PanelData>,
    pulse_in_flight: bool,
    panels_in_flight: bool,
    last_pulse: Option<Instant>,
    last_panels: Option<Instant>,
    /// When the graphs and tiles last updated, for the header.
    pub updated: Option<String>,
    /// Why the last refresh failed; cleared by the next success.
    pub error: Option<String>,
}

impl Default for DashState {
    fn default() -> Self {
        Self {
            scope: Scope::default(),
            refresh_secs: DEFAULT_REFRESH_SECS,
            history: History::default(),
            kpis: None,
            panels: HashMap::new(),
            pulse_in_flight: false,
            panels_in_flight: false,
            last_pulse: None,
            last_panels: None,
            updated: None,
            error: None,
        }
    }
}

impl DashState {
    /// Forgets everything read from the previous server, keeping the
    /// person's choices (scope, refresh rate).
    pub fn forget_server(&mut self) {
        *self = Self {
            scope: self.scope,
            refresh_secs: self.refresh_secs,
            ..Self::default()
        };
    }

    pub fn has_data(&self) -> bool {
        self.kpis.is_some()
    }
}

impl NexqlDesktopApp {
    fn dashboard_visible(&self) -> bool {
        self.active_rail == RailSection::Dashboard
            && self.ws.dba.tab == DbaTab::Dashboard
            && self.live().is_some()
    }

    /// Starts the once-a-second check that refreshes the dashboard while it
    /// is on screen. Off screen, or with auto-refresh off, it reads nothing.
    pub(super) fn start_dashboard_ticker(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |app, _| app.dashboard_tick()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn dashboard_tick(&mut self) {
        let every = self.ws.dba.dash.refresh_secs;
        // Activity and Locks refresh at the same rate.
        self.sessions_tick(every);
        self.maintenance_tick(every);
        self.server_log_tick();
        self.health_tick();
        if every == 0 || !self.dashboard_visible() {
            return;
        }
        let due = |last: Option<Instant>, secs: u64| {
            // A little early is fine: the timer and the query take time too.
            last.is_none_or(|t| {
                t.elapsed() + Duration::from_millis(300) >= Duration::from_secs(secs)
            })
        };
        if due(self.ws.dba.dash.last_pulse, every) {
            self.fetch_dashboard_pulse();
        }
        if due(
            self.ws.dba.dash.last_panels,
            every.max(PANEL_MIN_INTERVAL_SECS),
        ) {
            self.fetch_dashboard_panels();
        }
    }

    /// Reads the graphs and tiles now, and the panels too.
    pub(super) fn refresh_dashboard(&mut self) {
        self.fetch_dashboard_pulse();
        self.fetch_dashboard_panels();
    }

    fn fetch_dashboard_pulse(&mut self) {
        if self.ws.dba.dash.pulse_in_flight {
            return;
        }
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        self.ws.dba.dash.pulse_in_flight = true;
        self.ws.dba.dash.last_pulse = Some(Instant::now());
        let scope = self.ws.dba.dash.scope;
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let sample = meta
                .query_rows(scope.sample_sql())
                .await
                .map_err(|e| e.to_string())
                .and_then(|rows| Sample::parse(&rows));
            let kpis = meta
                .query_rows(crate::dashboard::KPI_SQL)
                .await
                .map_err(|e| e.to_string())
                .and_then(|rows| Kpis::parse(&rows));
            let _ = events.send(UiEvent::Dba {
                workspace,
                reply: DbaReply::Pulse {
                    scope,
                    sample,
                    kpis: Box::new(kpis),
                },
            });
        });
    }

    fn fetch_dashboard_panels(&mut self) {
        if self.ws.dba.dash.panels_in_flight {
            return;
        }
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        self.ws.dba.dash.panels_in_flight = true;
        self.ws.dba.dash.last_panels = Some(Instant::now());
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let mut out = Vec::with_capacity(PANELS.len());
            for panel in PANELS {
                if let Some((relation, why)) = panel.requires {
                    let present = meta
                        .query_rows(&exists_sql(relation))
                        .await
                        .ok()
                        .and_then(|rows| rows.first()?.first()?.clone())
                        .is_some_and(|v| v == "t" || v == "true");
                    if !present {
                        out.push(PanelReply {
                            key: panel.key,
                            data: PanelData::Unavailable(why),
                        });
                        continue;
                    }
                }
                let data = match meta.query_rows(panel.sql).await {
                    Ok(rows) => PanelData::Rows(rows),
                    Err(e) => {
                        let e = e.to_string();
                        match panel_hint(&e) {
                            Some(hint) => PanelData::Unavailable(hint),
                            None => PanelData::Error(e),
                        }
                    }
                };
                out.push(PanelReply {
                    key: panel.key,
                    data,
                });
            }
            let _ = events.send(UiEvent::Dba {
                workspace,
                reply: DbaReply::Panels(out),
            });
        });
    }

    pub(super) fn on_dashboard_pulse(
        &mut self,
        scope: Scope,
        sample: Result<Sample, String>,
        kpis: Box<Result<Kpis, String>>,
    ) {
        let dash = &mut self.ws.dba.dash;
        dash.pulse_in_flight = false;
        let mut errors = Vec::new();
        match sample {
            // A sample from before a scope change would mix two scopes.
            Ok(s) if scope == dash.scope => {
                dash.history.push(s);
            }
            Ok(_) => {}
            Err(e) => errors.push(e),
        }
        match *kpis {
            Ok(k) => dash.kpis = Some(k),
            Err(e) => errors.push(e),
        }
        if errors.is_empty() {
            dash.error = None;
            dash.updated = Some(chrono::Local::now().format("%H:%M:%S").to_string());
        } else {
            dash.error = Some(errors.join("; "));
        }
    }

    pub(super) fn on_dashboard_panels(&mut self, replies: Vec<PanelReply>) {
        let dash = &mut self.ws.dba.dash;
        dash.panels_in_flight = false;
        for r in replies {
            dash.panels.insert(r.key, r.data);
        }
    }

    fn set_dashboard_scope(&mut self, scope: Scope) {
        if self.ws.dba.dash.scope == scope {
            return;
        }
        self.ws.dba.dash.scope = scope;
        self.ws.dba.dash.history.clear();
        self.fetch_dashboard_pulse();
    }

    fn set_dashboard_refresh(&mut self, secs: u64) {
        self.ws.dba.dash.refresh_secs = secs;
        self.dashboard_tick();
    }

    // ------------------------------------------------------------ drawing

    fn tone_color(&self, tone: Tone) -> Hsla {
        let p = &self.palette;
        self.c(match tone {
            Tone::Accent => p.accent,
            Tone::Good => p.ok,
            Tone::Caution => p.warn,
            Tone::Bad => p.err,
            Tone::Muted => p.fg_muted,
        })
    }

    fn level_color(&self, level: Level) -> Hsla {
        let p = &self.palette;
        self.c(match level {
            Level::Info => p.fg0,
            Level::Ok => p.ok,
            Level::Warn => p.warn,
            Level::Bad => p.err,
        })
    }

    pub(super) fn render_dashboard(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let dash = &self.ws.dba.dash;
        let mut body = v_flex()
            .p_3()
            .gap_3()
            .child(self.render_dashboard_toolbar(cx));
        if self.live().is_none() {
            return body.child(self.muted("Connect to a database to see its dashboard."));
        }
        if let Some(err) = &dash.error {
            body = body.child(
                div()
                    .p_2()
                    .rounded(zpx(6.))
                    .text_ui()
                    .bg(self.ca(self.palette.err, 0.10))
                    .border_1()
                    .border_color(self.ca(self.palette.err, 0.4))
                    .child(format!("Could not refresh: {err}")),
            );
        }
        if !dash.has_data() && dash.error.is_none() {
            body = body.child(self.muted("Loading…"));
        }
        if let Some(k) = &dash.kpis {
            body = body.child(self.render_tiles(k));
        }
        body.child(self.render_graphs()).child(self.render_panels())
    }

    fn render_dashboard_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let dash = &self.ws.dba.dash;
        let mut scope = h_flex().gap_1().items_center().child(self.hint_icon(
            "graphs-scope-icon",
            LucideIcon::ChartLine,
            "What the graphs count: this database, or the whole server",
            self.c(self.palette.fg_muted),
        ));
        for (i, s) in [Scope::Database, Scope::Server].into_iter().enumerate() {
            let kind = if dash.scope == s {
                Btn::Active
            } else {
                Btn::Ghost
            };
            scope = scope.child(self.button(("dash-scope", i), s.label(), kind).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.set_dashboard_scope(s);
                    cx.notify();
                }),
            ));
        }
        let status = match (&dash.updated, dash.refresh_secs) {
            (Some(t), 0) => format!("Updated {t} · paused"),
            (Some(t), _) => format!("Updated {t}"),
            (None, _) => String::new(),
        };
        h_flex()
            .gap_4()
            .flex_wrap()
            .items_center()
            .child(
                self.icon_button(
                    "dba-refresh-btn",
                    LucideIcon::RefreshCw,
                    "Refresh now",
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.refresh_dashboard();
                    cx.notify();
                })),
            )
            .child(scope)
            .child(self.render_refresh_rate(cx))
            .child(self.muted(status))
    }

    /// The auto-refresh choices, shared by the Dashboard, Activity and
    /// Locks tabs.
    pub(super) fn render_refresh_rate(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let dash = &self.ws.dba.dash;
        let mut refresh = h_flex().gap_1().items_center().child(self.hint_icon(
            "auto-refresh-icon",
            LucideIcon::Timer,
            "Auto-refresh while this tab is open",
            self.c(self.palette.fg_muted),
        ));
        for (i, (secs, label)) in REFRESH_CHOICES.iter().enumerate() {
            let secs = *secs;
            let kind = if dash.refresh_secs == secs {
                Btn::Active
            } else {
                Btn::Ghost
            };
            refresh = refresh.child(
                self.button(("dash-refresh-rate", i), *label, kind)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_dashboard_refresh(secs);
                        cx.notify();
                    })),
            );
        }
        refresh
    }

    fn render_tiles(&self, k: &Kpis) -> impl IntoElement {
        let mut grid = h_flex().flex_wrap().gap_2();
        for t in tiles(k) {
            let color = self.level_color(t.level);
            // Only what needs attention gets a coloured edge.
            let edge = match t.level {
                Level::Info | Level::Ok => self.c(self.palette.border),
                Level::Warn | Level::Bad => color,
            };
            grid = grid.child(
                v_flex()
                    .w(zpx(200.))
                    .gap_0p5()
                    .px_3()
                    .py_2()
                    .rounded(zpx(6.))
                    .bg(self.c(self.palette.bg1))
                    .border_1()
                    .border_l_4()
                    .border_color(edge)
                    .child(self.muted(t.label))
                    .child(
                        div()
                            .text_ui()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .truncate()
                            .text_color(color)
                            .child(t.value),
                    )
                    .when(!t.detail.is_empty(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .truncate()
                                .text_color(self.c(self.palette.fg_muted))
                                .child(t.detail),
                        )
                    }),
            );
        }
        grid
    }

    fn render_graphs(&self) -> impl IntoElement {
        let history = &self.ws.dba.dash.history;
        let mut grid = h_flex().flex_wrap().gap_2();
        for graph in GRAPHS {
            let latest = history.latest();
            let mut legend = h_flex().gap_3().flex_wrap();
            let mut spoken_now = Vec::new();
            for s in graph.series {
                let color = self.tone_color(s.tone);
                let value = latest
                    .map(|p| format!("{}{}", fmt_axis((s.value)(p)), graph.unit))
                    .unwrap_or_default();
                spoken_now.push(format!("{} {value}", s.name));
                legend = legend.child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(div().size(zpx(8.)).rounded(zpx(4.)).bg(color))
                        .child(
                            div()
                                .text_xs()
                                .text_color(self.c(self.palette.fg_muted))
                                .child(spoken(format!("{} {value}", s.name))),
                        ),
                );
            }
            let plot = if history.len() < 2 {
                div()
                    .h(zpx(140.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(self.muted(if self.ws.dba.dash.refresh_secs == 0 {
                        "Auto-refresh is off. Turn it on to draw this graph."
                    } else {
                        "Collecting samples…"
                    }))
                    .into_any_element()
            } else {
                let mut chart = AreaChart::new(history.points().cloned())
                    .id(graph.id)
                    .x(|p| p.seq.to_string())
                    .x_axis(false)
                    .linear()
                    .point_count(HISTORY_POINTS)
                    .y_tick_count(3)
                    .y_tick_format(fmt_axis)
                    .tooltip_title(|p| p.label.clone().into())
                    .appear(false);
                for s in graph.series {
                    let color = self.tone_color(s.tone);
                    let value = s.value;
                    chart = chart
                        .y(value)
                        .stroke(color)
                        .fill(color.opacity(0.10))
                        .name(s.name);
                }
                div()
                    .id((graph.id, 0_usize))
                    .described(Role::Image, format!("Graph: {}", graph.title))
                    .aria_description(spoken_now.join(", "))
                    .h(zpx(140.))
                    .child(chart)
                    .into_any_element()
            };
            grid = grid.child(
                v_flex()
                    .flex_1()
                    .min_w(zpx(360.))
                    .gap_1()
                    .p_3()
                    .rounded(zpx(6.))
                    .bg(self.c(self.palette.bg1))
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .child(
                        div()
                            .text_ui()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(spoken(graph.title)),
                    )
                    .child(legend)
                    .child(plot),
            );
        }
        grid
    }

    fn render_panels(&self) -> impl IntoElement {
        let mut grid = h_flex().flex_wrap().gap_2().items_start();
        for (idx, panel) in PANELS.iter().enumerate() {
            let body = match self.ws.dba.dash.panels.get(panel.key) {
                None => self.muted("Loading…").into_any_element(),
                Some(PanelData::Unavailable(why)) => self.muted(*why).into_any_element(),
                Some(PanelData::Error(e)) => div()
                    .text_ui()
                    .text_color(self.c(self.palette.err))
                    .child(e.clone())
                    .into_any_element(),
                Some(PanelData::Rows(rows)) if rows.is_empty() => {
                    self.muted(panel.empty).into_any_element()
                }
                Some(PanelData::Rows(rows)) => self
                    .render_panel_table(idx, panel.columns, rows)
                    .into_any_element(),
            };
            grid = grid.child(
                v_flex()
                    .flex_1()
                    .min_w(zpx(420.))
                    .gap_1p5()
                    .p_3()
                    .rounded(zpx(6.))
                    .bg(self.c(self.palette.bg1))
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .child(
                        div()
                            .text_ui()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(panel.title),
                    )
                    .child(body),
            );
        }
        grid
    }

    fn render_panel_table(
        &self,
        idx: usize,
        columns: &'static [(&'static str, Align)],
        rows: &Rows,
    ) -> impl IntoElement {
        // The first column holds names and SQL, so it gets the room.
        let cell = |i: usize, align: Align| {
            let el = div().min_w_0().truncate().px_1();
            let el = if i == 0 {
                el.flex_1()
            } else {
                el.w(zpx(96.)).flex_shrink_0()
            };
            match align {
                Align::Right => el.text_right(),
                Align::Left => el,
            }
        };
        let mut header = h_flex()
            .pb_1()
            .border_b_1()
            .border_color(self.c(self.palette.border));
        for (i, (name, align)) in columns.iter().enumerate() {
            header = header.child(
                cell(i, *align)
                    .text_xs()
                    .text_color(self.c(self.palette.fg_muted))
                    .child(*name),
            );
        }
        let mut table = v_flex().id(("dash-panel", idx)).child(header);
        for (r, row) in rows.iter().enumerate() {
            let mut line = h_flex().py_0p5().text_ui();
            if r % 2 == 1 {
                line = line.bg(self.ca(self.palette.bg2, 0.5));
            }
            for (i, (_, align)) in columns.iter().enumerate() {
                let value = row.get(i).cloned().flatten().unwrap_or_default();
                line = line.child(cell(i, *align).child(value));
            }
            table = table.child(line);
        }
        table
    }
}
