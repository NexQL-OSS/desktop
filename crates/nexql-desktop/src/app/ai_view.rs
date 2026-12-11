//! Right-hand AI Query Planner drawer: PrivacyBoundary enforcement, cost
//! controls, hypopg what-if validation, and human-approved SQL execution.

use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, h_flex, input::Input, input::InputState, v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use nexql_ai::{
    AiClient, AiMessage, AiProviderKind, AiResponse, BudgetStatus, BudgetTracker, OutboundPayload,
    PrivacyBoundary,
};
use nexql_planner::{
    ApprovalCard, WhatIfResult, analyze_offline, evaluate_what_if, extract_candidate_index_ddl,
    to_concurrent_migration, validate_approval_gate,
};
use uuid::Uuid;

use super::query::{Origin, audit};
use super::ui::{Btn, PANEL_HEADER_H, RADIUS, TextScale as _};
use super::{NexqlDesktopApp, ResultTab, UiEvent};

#[derive(Debug, Clone)]
pub(super) struct AiChatEntry {
    pub role: &'static str,
    pub body: String,
    pub candidate_index: Option<String>,
    pub meta: Option<String>,
}

pub(super) struct AiDrawerState {
    pub messages: Vec<AiChatEntry>,
    pub prompt_input: Entity<InputState>,
    pub busy: bool,
    pub pending_approval: Option<ApprovalCard>,
    pub what_if: Option<WhatIfResult>,
    pub budget: BudgetTracker,
}

impl AiDrawerState {
    pub fn new(window: &mut Window, cx: &mut Context<NexqlDesktopApp>, budget_usd: f64) -> Self {
        let prompt_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Ask NexQL Planner (optimize, index, explain)...")
        });
        Self {
            messages: vec![AiChatEntry {
                role: "assistant",
                body: "Ready. Outbound prompts scrub SQL literals and PHI under HipaaStrict; proposed DDL requires your explicit approval.".into(),
                candidate_index: None,
                meta: Some("Plan-first advisor".into()),
            }],
            prompt_input,
            busy: false,
            pending_approval: None,
            what_if: None,
            budget: BudgetTracker::new(budget_usd),
        }
    }
}

impl NexqlDesktopApp {
    fn build_schema_summary(&self) -> String {
        let idx = self.schema_index.borrow();
        if idx.objects.is_empty() {
            return String::new();
        }
        let mut lines = Vec::new();
        for obj in idx.objects.iter().take(40) {
            let cols: Vec<String> = idx
                .columns
                .iter()
                .filter(|c| c.schema == obj.schema && c.table == obj.name)
                .take(12)
                .map(|c| format!("{} {}", c.name, c.type_name))
                .collect();
            if cols.is_empty() {
                lines.push(format!(
                    "{}.{} ({})",
                    obj.schema,
                    obj.name,
                    obj.kind.label()
                ));
            } else {
                lines.push(format!("{}.{}({})", obj.schema, obj.name, cols.join(", ")));
            }
        }
        lines.join("\n")
    }

    pub(super) fn send_ai_prompt(&mut self, prompt: String, cx: &mut Context<Self>) {
        let trimmed = prompt.trim().to_string();
        if trimmed.is_empty() || self.ai.busy {
            return;
        }
        let cfg = self.env.settings.ai.clone();
        if !cfg.kind.is_local() && self.ai.budget.status() == BudgetStatus::Exceeded {
            self.ai.messages.push(AiChatEntry {
                role: "error",
                body: format!(
                    "Monthly AI budget exceeded (${:.2} / ${:.2}).",
                    self.ai.budget.spent_usd, self.ai.budget.monthly_limit_usd
                ),
                candidate_index: None,
                meta: None,
            });
            cx.notify();
            return;
        }

        let sql = self.editor.read(cx).value().to_string();
        let schema_summary = self.build_schema_summary();
        let boundary = PrivacyBoundary::new(self.env.settings.privacy, cfg.allow_cloud_under_hipaa);
        let sanitized = match boundary.prepare_outbound(
            cfg.kind,
            &OutboundPayload {
                user_prompt: trimmed.clone(),
                sql: (!sql.trim().is_empty()).then_some(sql.clone()),
                explain_json: self
                    .explain_plan
                    .as_ref()
                    .map(|_| self.explain_text.clone()),
                schema_summary: (!schema_summary.is_empty()).then_some(schema_summary),
                contains_row_data: false,
            },
        ) {
            Ok(s) => s,
            Err(err) => {
                self.ai.messages.push(AiChatEntry {
                    role: "error",
                    body: err.to_string(),
                    candidate_index: None,
                    meta: Some("PrivacyBoundary".into()),
                });
                cx.notify();
                return;
            }
        };

        self.ai.messages.push(AiChatEntry {
            role: "user",
            body: trimmed.clone(),
            candidate_index: None,
            meta: Some(format!(
                "~{} tok · {} redacted",
                sanitized.estimated_tokens, sanitized.redacted_items
            )),
        });

        if cfg.kind == AiProviderKind::Offline {
            let advice = analyze_offline(
                &trimmed,
                (!sql.trim().is_empty()).then_some(sql.as_str()),
                self.explain_plan.as_ref(),
            );
            let candidate_index = advice
                .approval_card
                .as_ref()
                .and_then(|c| extract_candidate_index_ddl(&c.sql));
            self.ai.pending_approval = advice.approval_card;
            self.ai.messages.push(AiChatEntry {
                role: "assistant",
                body: advice.summary,
                candidate_index,
                meta: Some("Offline rule engine".into()),
            });
            cx.notify();
            return;
        }

        self.ai.busy = true;
        let events = self.events.clone();
        let generation = self.generation;
        let system_prompt = sanitized.system_prompt;
        let user_msg = sanitized.user_message;

        self.env.runtime.spawn(async move {
            let client = AiClient;
            let result = client
                .complete(
                    &cfg,
                    &system_prompt,
                    &[AiMessage {
                        role: "user".into(),
                        content: user_msg,
                    }],
                )
                .await
                .map_err(|e| e.to_string());
            let _ = events.send(UiEvent::AiReply { generation, result });
        });
        cx.notify();
    }

    pub(super) fn on_ai_reply(
        &mut self,
        result: Result<AiResponse, String>,
        cx: &mut Context<Self>,
    ) {
        self.ai.busy = false;
        match result {
            Ok(resp) => {
                let kind = self.env.settings.ai.kind;
                let spent =
                    self.ai
                        .budget
                        .record_usage(resp.input_tokens, resp.output_tokens, kind);
                let mut meta = format!(
                    "{} · {}+{} tok (${spent:.4})",
                    resp.model, resp.input_tokens, resp.output_tokens
                );
                if self.ai.budget.status() == BudgetStatus::Warning80Pct {
                    meta.push_str(" · 80% budget");
                }
                let candidate_index = extract_candidate_index_ddl(&resp.content);
                if let Some(ref ddl) = candidate_index {
                    self.ai.pending_approval = Some(ApprovalCard {
                        id: Uuid::new_v4(),
                        title: "Proposed index migration".into(),
                        rationale: "Extracted from AI planner response; test in hypopg or approve."
                            .into(),
                        sql: to_concurrent_migration(ddl),
                        plan_diff: None,
                        requires_mode: nexql_policy::AccessMode::Write,
                    });
                }
                self.ai.messages.push(AiChatEntry {
                    role: "assistant",
                    body: resp.content,
                    candidate_index,
                    meta: Some(meta),
                });
            }
            Err(err) => {
                self.ai.messages.push(AiChatEntry {
                    role: "error",
                    body: err,
                    candidate_index: None,
                    meta: None,
                });
            }
        }
        cx.notify();
    }

    pub(super) fn run_hypopg_what_if(&mut self, index_ddl: String, cx: &mut Context<Self>) {
        let Some(live) = self.live() else {
            self.ai.messages.push(AiChatEntry {
                role: "error",
                body: "Connect to PostgreSQL first to run hypopg what-if evaluation.".into(),
                candidate_index: None,
                meta: None,
            });
            cx.notify();
            return;
        };
        let session = Arc::clone(&live.meta);
        let query_sql = self.editor.read(cx).value().to_string();
        if query_sql.trim().is_empty() {
            self.ai.messages.push(AiChatEntry {
                role: "error",
                body: "Put the target SELECT query in the active SQL editor before running hypopg what-if.".into(),
                candidate_index: None,
                meta: None,
            });
            cx.notify();
            return;
        }
        self.ai.busy = true;
        let events = self.events.clone();
        let generation = self.generation;
        self.env.runtime.spawn(async move {
            let result = evaluate_what_if(&session, &query_sql, &index_ddl)
                .await
                .map_err(|e| e.to_string());
            let _ = events.send(UiEvent::WhatIfDone {
                generation,
                result: Box::new(result),
            });
        });
        cx.notify();
    }

    pub(super) fn on_what_if_done(
        &mut self,
        result: Result<WhatIfResult, String>,
        cx: &mut Context<Self>,
    ) {
        self.ai.busy = false;
        match result {
            Ok(what_if) => {
                let summary = format!(
                    "hypopg simulated `{}`: cost {:.1} → {:.1} ({:+.1}%), reads {} → {}",
                    what_if.index_ddl,
                    what_if.diff.cost_before,
                    what_if.diff.cost_after,
                    what_if.diff.cost_delta_pct,
                    what_if.diff.buffers_read_before,
                    what_if.diff.buffers_read_after
                );
                self.ai.pending_approval = Some(ApprovalCard {
                    id: Uuid::new_v4(),
                    title: if what_if.diff.improved {
                        "Verified hypopg index improvement".into()
                    } else {
                        "hypopg did not lower cost".into()
                    },
                    rationale: summary.clone(),
                    sql: what_if.safe_migration_sql.clone(),
                    plan_diff: Some(what_if.diff.clone()),
                    requires_mode: nexql_policy::AccessMode::Write,
                });
                self.ai.what_if = Some(what_if);
                self.ai.messages.push(AiChatEntry {
                    role: "assistant",
                    body: summary,
                    candidate_index: None,
                    meta: Some("hypopg sandbox reset".into()),
                });
            }
            Err(err) => {
                self.ai.messages.push(AiChatEntry {
                    role: "error",
                    body: err,
                    candidate_index: None,
                    meta: Some("hypopg".into()),
                });
            }
        }
        cx.notify();
    }

    pub(super) fn approve_and_run_ai_card(&mut self, cx: &mut Context<Self>) {
        let Some(card) = self.ai.pending_approval.clone() else {
            return;
        };
        if let Err(err) = validate_approval_gate(&card, true, self.access_mode) {
            self.warn(err.to_string(), cx);
            return;
        }
        let profile = self
            .active_profile
            .clone()
            .unwrap_or_else(|| "default".into());
        let db = self.database_name();
        if let Err(err) = audit(
            &self.env.state_store,
            &profile,
            &db,
            self.access_mode,
            "ai_planner_approved",
            &card.sql,
        ) {
            self.log(format!("Audit log warning: {err}"));
        }
        self.ai.pending_approval = None;
        if self.run(card.sql, self.access_mode, Origin::Maintenance, cx) {
            self.show_result_tab(ResultTab::Messages);
        }
    }

    pub(super) fn render_ai_drawer_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg0 = self.c(self.palette.bg0);
        let bg1 = self.c(self.palette.bg1);
        let border = self.c(self.palette.border);
        let accent = self.c(self.palette.accent);
        let ok = self.c(self.palette.ok);
        let warn = self.c(self.palette.warn);
        let err = self.c(self.palette.err);
        let mono = cx.theme().mono_font_family.clone();

        let header = h_flex()
            .h(px(PANEL_HEADER_H))
            .flex_shrink_0()
            .pl_3()
            .pr_1()
            .justify_between()
            .items_center()
            .border_b_1()
            .border_color(border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Icon::new(LucideIcon::Sparkles)
                            .size(px(14.))
                            .text_color(accent),
                    )
                    .child(self.label("AI PLANNER")),
            )
            .child(
                self.icon_button("close-ai-btn", LucideIcon::X, "Close", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ai_drawer_open = false;
                        cx.notify();
                    })),
            );

        let cfg = &self.env.settings.ai;
        let privacy_strip = h_flex()
            .px_2p5()
            .py_1()
            .bg(bg0)
            .border_b_1()
            .border_color(border)
            .justify_between()
            .items_center()
            .child(self.muted(format!(
                "{} · {:?}",
                cfg.kind.label(),
                self.env.settings.privacy
            )))
            .child(self.muted(format!(
                "${:.3}/${:.0}",
                self.ai.budget.spent_usd, cfg.monthly_budget_usd
            )));

        let quick = h_flex()
            .px_2()
            .py_1p5()
            .gap_1()
            .flex_wrap()
            .border_b_1()
            .border_color(border)
            .child(
                self.button("ai-q-opt", "Optimize SQL", Btn::Normal)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.send_ai_prompt(
                            "Optimize the active SQL query and check for missing indexes.".into(),
                            cx,
                        );
                    })),
            )
            .child(
                self.button("ai-q-exp", "Analyze Plan", Btn::Normal)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.send_ai_prompt(
                            "Explain the slowest operators in the latest EXPLAIN plan.".into(),
                            cx,
                        );
                    })),
            );

        let mut thread = v_flex().p_2().gap_2();
        for (idx, msg) in self.ai.messages.iter().enumerate() {
            let role_c = match msg.role {
                "user" => accent,
                "error" => err,
                _ => ok,
            };
            let cand = msg.candidate_index.clone();
            thread = thread.child(
                v_flex()
                    .p_2()
                    .gap_1()
                    .bg(bg0)
                    .border_1()
                    .border_color(if msg.role == "error" { err } else { border })
                    .rounded(px(RADIUS))
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_label()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(role_c)
                                    .child(msg.role.to_ascii_uppercase()),
                            )
                            .when_some(msg.meta.clone(), |el, m| el.child(self.muted(m))),
                    )
                    .child(div().text_small().child(msg.body.clone()))
                    .when_some(cand, |el, ddl| {
                        el.child(
                            self.button(("ai-hypo", idx), "Test in hypopg", Btn::Primary)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.run_hypopg_what_if(ddl.clone(), cx);
                                })),
                        )
                    }),
            );
        }

        if let Some(ref card) = self.ai.pending_approval {
            thread = thread.child(
                v_flex()
                    .p_2()
                    .gap_1p5()
                    .bg(self.ca(self.palette.warn, 0.08))
                    .border_1()
                    .border_color(self.ca(self.palette.warn, 0.6))
                    .rounded(px(RADIUS))
                    .child(
                        div()
                            .text_ui()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(warn)
                            .child(format!("APPROVAL: {}", card.title)),
                    )
                    .child(self.muted(card.rationale.clone()))
                    .child(
                        div()
                            .p_1p5()
                            .bg(bg0)
                            .text_small()
                            .font_family(mono)
                            .child(card.sql.clone()),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                self.button(
                                    "ai-approve-btn",
                                    "Approve & Run",
                                    if self.access_mode == nexql_policy::AccessMode::Read {
                                        Btn::Normal
                                    } else {
                                        Btn::Primary
                                    },
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.approve_and_run_ai_card(cx);
                                    },
                                )),
                            )
                            .child(
                                self.button("ai-dismiss-btn", "Dismiss", Btn::Normal)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ai.pending_approval = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }

        let composer = h_flex()
            .p_2()
            .gap_1p5()
            .border_t_1()
            .border_color(border)
            .items_center()
            .child(
                div()
                    .flex_1()
                    .child(Input::new(&self.ai.prompt_input).xsmall()),
            )
            .child(
                self.button(
                    "ai-send-btn",
                    if self.ai.busy { "..." } else { "Send" },
                    Btn::Primary,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    let prompt = this.ai.prompt_input.read(cx).value().to_string();
                    this.ai
                        .prompt_input
                        .update(cx, |i, cx| i.set_value("", window, cx));
                    this.send_ai_prompt(prompt, cx);
                })),
            );

        v_flex()
            .size_full()
            .bg(bg1)
            .border_l_1()
            .border_color(border)
            .child(header)
            .child(privacy_strip)
            .child(quick)
            .child(
                div()
                    .id("ai-thread-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(thread),
            )
            .child(composer)
    }
}
