//! Visual EXPLAIN tree, PlanDiff comparison, and one-click hypopg / SQL fixes.

use crate::access::FollowsFocus as _;
use crate::kit::zpx;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, relative,
};
use nexql_planner::{DiagnosticSeverity, ExplainPlan, PlanDiff};

use super::ui::{Btn, RADIUS, TextScale as _};
use super::{NexqlDesktopApp, RailSection, ResultTab};

impl NexqlDesktopApp {
    pub(super) fn refresh_parsed_explain(&mut self) {
        self.ws.explain_plan = ExplainPlan::from_json_str(&self.ws.explain_text).ok();
    }

    pub(super) fn render_explain_panel(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let Some(ref plan) = self.ws.explain_plan else {
            let mut lines = v_flex()
                .p_3()
                .text_small()
                .line_height(zpx(19.))
                .font_family(cx.theme().mono_font_family.clone());
            for line in self.ws.explain_text.lines() {
                lines = lines.child(div().whitespace_nowrap().child(line.to_string()));
            }
            return div()
                .id("explain-scroll")
                .size_full()
                .scrolls("explain-scroll")
                .child(lines)
                .into_any_element();
        };

        let border = self.c(self.palette.border);
        let bg1 = self.c(self.palette.bg1);
        let accent = self.c(self.palette.accent);
        let err = self.c(self.palette.err);
        let mono = cx.theme().mono_font_family.clone();

        let header = h_flex()
            .px_3()
            .py_1p5()
            .gap_2()
            .bg(bg1)
            .border_b_1()
            .border_color(border)
            .items_center()
            .justify_between()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        self.icon_button(
                            "explain-view-toggle",
                            if self.explain_raw_mode {
                                LucideIcon::Network
                            } else {
                                LucideIcon::Braces
                            },
                            if self.explain_raw_mode {
                                "Show the plan as a tree"
                            } else {
                                "Show the raw JSON plan"
                            },
                            false,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.explain_raw_mode = !this.explain_raw_mode;
                            cx.notify();
                        })),
                    )
                    .child(
                        self.icon_button(
                            "explain-pin-baseline",
                            LucideIcon::Pin,
                            if self.ws.baseline_plan.is_some() {
                                "Pin this plan as the new baseline"
                            } else {
                                "Pin this plan as a baseline to compare later plans with"
                            },
                            self.ws.baseline_plan.is_some(),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ws.baseline_plan = this.ws.explain_plan.clone();
                            cx.notify();
                        })),
                    )
                    .when(self.ws.baseline_plan.is_some(), |el| {
                        el.child(
                            self.icon_button(
                                "explain-clear-baseline",
                                LucideIcon::PinOff,
                                "Stop comparing with the baseline",
                                false,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ws.baseline_plan = None;
                                cx.notify();
                            })),
                        )
                    })
                    .child(
                        self.icon_label_button(
                            "explain-ask-ai",
                            LucideIcon::Sparkles,
                            "Ask AI",
                            Btn::Primary,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            let sql = this.editor.read(cx).value().to_string();
                            let plan = this.ws.explain_text.clone();
                            this.open_assistant(
                                crate::ext::AgentIntent::AnalyzePlan { sql, plan },
                                window,
                                cx,
                            );
                        })),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(self.icon_chip(
                        "explain-cost",
                        LucideIcon::Coins,
                        format!("{:.1}", plan.root.total_cost),
                        "Estimated total cost",
                        self.c(self.palette.fg_muted),
                    ))
                    .when_some(plan.planning_time_ms, |el, ms| {
                        el.child(self.icon_chip(
                            "explain-plan-ms",
                            LucideIcon::Timer,
                            format!("{ms:.2} ms"),
                            "Planning time",
                            self.c(self.palette.fg_muted),
                        ))
                    })
                    .when_some(plan.execution_time_ms, |el, ms| {
                        el.child(self.icon_chip(
                            "explain-exec-ms",
                            LucideIcon::Gauge,
                            format!("{ms:.2} ms"),
                            "Execution time",
                            self.c(self.palette.accent),
                        ))
                    })
                    .child(self.icon_chip(
                        "explain-buffers",
                        LucideIcon::HardDrive,
                        format!(
                            "{} / {}",
                            plan.total_shared_hit_blocks(),
                            plan.total_shared_read_blocks()
                        ),
                        "Shared buffers: hit in cache / read from disk",
                        self.c(self.palette.fg_muted),
                    )),
            );

        let mut body = v_flex().size_full().child(header);

        if let Some(ref baseline) = self.ws.baseline_plan {
            let diff = PlanDiff::compare(baseline, plan);
            let badge_rgba = if diff.improved {
                self.palette.ok
            } else {
                self.palette.warn
            };
            let badge_color = self.c(badge_rgba);
            body = body.child(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_3()
                    .bg(self.ca(badge_rgba, 0.08))
                    .border_b_1()
                    .border_color(border)
                    .items_center()
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded(zpx(RADIUS))
                            .bg(badge_color)
                            .text_color(self.c(self.palette.bg0))
                            .text_label()
                            .font_weight(FontWeight::BOLD)
                            .child(if diff.improved {
                                "IMPROVED"
                            } else {
                                "PLAN DIFF"
                            }),
                    )
                    .child(self.muted(format!(
                        "Cost: {:.1} → {:.1} ({:+.1}%)",
                        diff.cost_before, diff.cost_after, diff.cost_delta_pct
                    )))
                    .when_some(
                        diff.time_before_ms.zip(diff.time_after_ms),
                        |el, (tb, ta)| {
                            let pct = diff.time_delta_pct.unwrap_or(0.0);
                            el.child(self.muted(format!("Time: {tb:.2} → {ta:.2} ms ({pct:+.1}%)")))
                        },
                    )
                    .child(self.muted(format!(
                        "Reads: {} → {}",
                        diff.buffers_read_before, diff.buffers_read_after
                    )))
                    .when(!diff.node_changes.is_empty(), |el| {
                        el.child(self.muted(format!("{} node change(s)", diff.node_changes.len())))
                    }),
            );
        }

        if self.explain_raw_mode {
            let mut raw = v_flex()
                .p_3()
                .text_small()
                .line_height(zpx(19.))
                .font_family(mono);
            for line in self.ws.explain_text.lines() {
                raw = raw.child(div().whitespace_nowrap().child(line.to_string()));
            }
            return body
                .child(
                    div()
                        .id("explain-raw-scroll")
                        .flex_1()
                        .scrolls("explain-raw-scroll")
                        .child(raw),
                )
                .into_any_element();
        }

        let mut tree = v_flex().p_2().gap_1();
        for (idx, row) in plan.flatten_outline().into_iter().enumerate() {
            let indent = zpx((row.depth as f32) * 18.0);
            let bar_frac = (row.cost_share_pct as f32 / 100.0).clamp(0.03, 1.0);
            let row_metrics = match row.actual_rows {
                Some(act) => format!(
                    "est {} · act {} · {:.2} ms · hit {} / read {}",
                    row.plan_rows,
                    act,
                    row.actual_time_ms.unwrap_or(0.0),
                    row.shared_hit,
                    row.shared_read
                ),
                None => format!("est {} · cost {:.1}", row.plan_rows, row.total_cost),
            };
            tree = tree.child(
                v_flex()
                    .id(("plan-node", idx))
                    .px_2p5()
                    .py_1p5()
                    .bg(bg1)
                    .border_1()
                    .border_color(border)
                    .rounded(zpx(RADIUS))
                    .gap_1()
                    .child(
                        h_flex()
                            .pl(indent)
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_ui()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(row.node_type),
                                    )
                                    .when(!row.target.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .text_small()
                                                .font_family(mono.clone())
                                                .text_color(accent)
                                                .child(row.target),
                                        )
                                    })
                                    .when_some(row.warning_badge, |el, badge| {
                                        el.child(
                                            div()
                                                .px_1()
                                                .rounded(zpx(3.))
                                                .bg(self.ca(self.palette.err, 0.16))
                                                .text_color(err)
                                                .text_label()
                                                .child(badge),
                                        )
                                    }),
                            )
                            .child(self.muted(row_metrics)),
                    )
                    .child(
                        h_flex()
                            .pl(indent)
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .w(zpx(140.))
                                    .h(zpx(4.))
                                    .bg(self.ca(self.palette.fg0, 0.08))
                                    .child(div().h_full().w(relative(bar_frac)).bg(accent)),
                            )
                            .child(self.muted(format!("{:.0}%", row.cost_share_pct)))
                            .when(!row.detail.is_empty(), |el| {
                                el.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_small()
                                        .text_color(self.c(self.palette.fg_muted))
                                        .child(row.detail),
                                )
                            }),
                    ),
            );
        }

        let diags = plan.diagnose();
        if !diags.is_empty() {
            tree = tree.child(
                div()
                    .pt_2()
                    .child(self.label("DIAGNOSTICS & RECOMMENDATIONS")),
            );
            for (idx, diag) in diags.into_iter().enumerate() {
                let badge_rgba = match diag.severity {
                    DiagnosticSeverity::Critical => self.palette.err,
                    DiagnosticSeverity::Warn => self.palette.warn,
                };
                let badge_c = self.c(badge_rgba);
                let proposed = diag.proposed_sql.clone();
                let is_create_index = proposed
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().starts_with("create "));
                tree = tree.child(
                    h_flex()
                        .px_2p5()
                        .py_2()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .bg(self.ca(badge_rgba, 0.08))
                        .border_1()
                        .border_color(self.ca(badge_rgba, 0.4))
                        .rounded(zpx(RADIUS))
                        .child(
                            v_flex()
                                .flex_1()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            Icon::new(LucideIcon::TriangleAlert)
                                                .size(zpx(13.))
                                                .text_color(badge_c),
                                        )
                                        .child(
                                            div()
                                                .text_ui()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(diag.title),
                                        ),
                                )
                                .child(self.muted(diag.detail)),
                        )
                        .when_some(proposed, |el, sql| {
                            let sql_copy = sql.clone();
                            let sql_hypo = sql.clone();
                            el.child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .p_1p5()
                                            .rounded(zpx(4.))
                                            .bg(self.c(self.palette.bg0))
                                            .child(self.sql_line(&sql, mono.clone())),
                                    )
                                    .child(
                                        self.icon_button(
                                            ("diag-open", idx),
                                            LucideIcon::SquarePen,
                                            "Open this SQL in the editor",
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.open_tab(
                                                    Some("fix.sql".into()),
                                                    sql_copy.clone(),
                                                    window,
                                                    cx,
                                                );
                                                this.active_rail = RailSection::Sql;
                                                this.show_result_tab(ResultTab::Results);
                                            }),
                                        ),
                                    )
                                    .when(is_create_index, |el| {
                                        el.child(
                                            self.icon_button(
                                                ("diag-hypo", idx),
                                                LucideIcon::FlaskConical,
                                                "Test this index with hypopg, without building it",
                                                false,
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.open_assistant(
                                                        crate::ext::AgentIntent::TestIndex {
                                                            ddl: sql_hypo.clone(),
                                                        },
                                                        window,
                                                        cx,
                                                    );
                                                }),
                                            ),
                                        )
                                    }),
                            )
                        }),
                );
            }
        }

        body.child(
            div()
                .id("explain-tree-scroll")
                .flex_1()
                .min_h_0()
                .scrolls("explain-tree-scroll")
                .child(tree),
        )
        .into_any_element()
    }
}
