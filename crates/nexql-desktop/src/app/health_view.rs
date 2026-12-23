//! The Health tab of the DBA panel. The queries and their judgement live in
//! `crate::health`; a proposed statement only ever opens in an editor tab.

use crate::access::spoken;
use crate::kit::zpx;
use std::collections::BTreeMap;
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};

use super::dba_view::{DbaReply, DbaTab};
use super::ui::Btn;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, UiEvent};
use crate::health::{CONTEXT_SQL, Check, Finding, Report, Severity, assess};

#[derive(Default)]
pub(super) struct HealthState {
    pub report: Option<Report>,
    pub in_flight: bool,
    pub updated: Option<String>,
}

impl NexqlDesktopApp {
    pub(super) fn refresh_health(&mut self) {
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        if self.ws.dba.health.in_flight {
            return;
        }
        self.ws.dba.health.in_flight = true;
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let context = meta
                .query_rows(CONTEXT_SQL)
                .await
                .map_err(|e| e.to_string());
            let mut results = BTreeMap::new();
            // Each on its own, so one that fails hides nothing else.
            for check in Check::ALL {
                let rows = meta
                    .query_rows(&check.sql())
                    .await
                    .map_err(|e| e.to_string());
                results.insert(check, rows);
            }
            let _ = events.send(UiEvent::Dba {
                workspace,
                reply: DbaReply::Health(Box::new(assess(context, &results))),
            });
        });
    }

    /// Reads the page when it comes on screen with nothing to show, as after
    /// connecting while it was open.
    pub(super) fn health_tick(&mut self) {
        if self.active_rail == RailSection::Dashboard
            && self.ws.dba.tab == DbaTab::Health
            && self.ws.dba.health.report.is_none()
        {
            self.refresh_health();
        }
    }

    pub(super) fn on_health(&mut self, report: Report) {
        let health = &mut self.ws.dba.health;
        health.in_flight = false;
        health.report = Some(report);
        health.updated = Some(chrono::Local::now().format("%H:%M:%S").to_string());
    }

    /// Puts the statement of finding `index` in a new editor tab.
    pub(super) fn open_health_statement(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(finding) = self
            .ws
            .dba
            .health
            .report
            .as_ref()
            .and_then(|r| r.findings.get(index))
        else {
            return;
        };
        let title = format!(
            "health_{}.sql",
            finding.check.title().to_ascii_lowercase().replace(' ', "_")
        );
        let sql = finding.sql.clone();
        self.open_script_tab(title, sql, window, cx);
    }

    fn severity_color(&self, severity: Severity) -> u32 {
        match severity {
            Severity::Note => self.palette.accent,
            Severity::Warning => self.palette.warn,
            Severity::Critical => self.palette.err,
        }
    }

    pub(super) fn render_health(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let health = &self.ws.dba.health;
        let mut body = v_flex().p_3().gap_3();
        if self.live().is_none() {
            return body.child(self.muted("Connect to a database to check its health."));
        }
        let (label, kind) = if health.in_flight {
            ("Checking…", Btn::Disabled)
        } else {
            ("Refresh", Btn::Normal)
        };
        let status = health
            .updated
            .as_ref()
            .map(|at| format!("Checked {at}. Nothing on this page is run for you."))
            .unwrap_or_default();
        body = body.child(
            h_flex()
                .gap_3()
                .items_center()
                .child(
                    self.kit()
                        .icon_label_button("health-refresh", LucideIcon::RefreshCw, label, kind)
                        .debug_selector(|| "health-refresh".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.refresh_health();
                            cx.notify();
                        })),
                )
                .child(self.muted(status)),
        );
        let Some(report) = &health.report else {
            return body.child(self.muted("Loading…"));
        };
        if report.in_recovery {
            body = body.child(self.muted(
                "This server is a standby. Statements that change something must run on the primary.",
            ));
        }
        if report.nothing_to_do() {
            body = body.child(
                div()
                    .text_ui()
                    .debug_selector(|| "health-nothing".into())
                    .child(spoken("Nothing needs attention")),
            );
        }
        for check in Check::ALL {
            body = body.child(self.render_health_check(report, check, cx));
        }
        body
    }

    fn render_health_check(
        &self,
        report: &Report,
        check: Check,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut card = v_flex()
            .p_3()
            .gap_1p5()
            .rounded(zpx(6.))
            .bg(self.c(self.palette.bg1))
            .border_1()
            .border_color(self.c(self.palette.border))
            .child(
                div()
                    .text_ui()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(spoken(check.title())),
            );
        for (_, note) in report.notes.iter().filter(|(c, _)| *c == check) {
            card = card.child(self.muted(note.clone()));
        }
        let mut quiet = true;
        for gap in report.gaps.iter().filter(|g| g.check == Some(check)) {
            quiet = false;
            card = card.child(self.render_health_gap(gap.text()));
        }
        // What the server said of itself has no card of its own.
        if check == Check::ALL[0] {
            for gap in report.gaps.iter().filter(|g| g.check.is_none()) {
                card = card.child(self.render_health_gap(gap.text()));
            }
        }
        for (index, finding) in report.findings.iter().enumerate() {
            if finding.check == check {
                quiet = false;
                card = card.child(self.render_finding(index, finding, cx));
            }
        }
        card.when(quiet, |card| {
            card.child(self.muted("Nothing needs attention."))
        })
    }

    fn render_health_gap(&self, text: String) -> impl IntoElement {
        h_flex()
            .gap_2()
            .items_start()
            .child(self.kit().chip("Not read", self.palette.warn))
            .child(div().flex_1().min_w_0().text_ui().child(spoken(text)))
    }

    fn render_finding(
        &self,
        index: usize,
        finding: &Finding,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .gap_2()
            .items_start()
            .child(self.kit().chip(
                finding.severity.label(),
                self.severity_color(finding.severity),
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_ui().child(spoken(finding.subject.clone())))
                    .child(self.muted(finding.detail.clone())),
            )
            .child(
                self.button(("health-open", index), "Open statement", Btn::Normal)
                    .aria_label(format!("Open statement for {}", finding.subject))
                    .debug_selector(move || format!("health-open-{index}"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_health_statement(index, window, cx);
                    })),
            )
    }
}
