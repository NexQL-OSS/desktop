//! Right-hand AI Query Planner drawer: PrivacyBoundary enforcement, cost
//! controls, hypopg what-if validation, and human-approved SQL execution.

use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    ActiveTheme as _, Icon, h_flex, input::Textarea, input::TextareaState, v_flex,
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
use super::ui::{Btn, RADIUS, TextScale as _};
use super::{NexqlDesktopApp, ResultTab, UiEvent};
use crate::ext::AgentIntent;
use crate::kit::{TextBlock, split_fenced_blocks};

#[derive(Debug, Clone)]
pub(super) struct AiChatEntry {
    pub role: &'static str,
    pub body: String,
    pub candidate_index: Option<String>,
    pub meta: Option<String>,
}

pub(super) struct AiDrawerState {
    pub messages: Vec<AiChatEntry>,
    pub prompt_input: Entity<TextareaState>,
    pub busy: bool,
    /// Id of the request in flight. A reply for any other id (one sent
    /// before the chat was cleared) is dropped.
    pub request: u64,
    pub pending_approval: Option<ApprovalCard>,
    pub what_if: Option<WhatIfResult>,
    pub budget: BudgetTracker,
}

impl AiDrawerState {
    pub fn new(window: &mut Window, cx: &mut Context<NexqlDesktopApp>, budget_usd: f64) -> Self {
        let prompt_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .submit_on_enter(true)
                .placeholder("Ask about the query, a plan or an error")
        });
        Self {
            messages: Vec::new(),
            prompt_input,
            busy: false,
            request: 0,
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

    /// Sends `prompt`. Returns false when it was not taken (empty, or an
    /// answer is still coming), so the caller can leave it in the composer.
    pub(super) fn send_ai_prompt(&mut self, prompt: String, cx: &mut Context<Self>) -> bool {
        let trimmed = prompt.trim().to_string();
        if trimmed.is_empty() || self.ai.busy {
            return false;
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
            return true;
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
                return true;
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
            return true;
        }

        self.ai.busy = true;
        self.ai.request += 1;
        let request = self.ai.request;
        let events = self.events.clone();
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
            // Not tied to the connection: a reconnect while waiting must
            // not strand the chat.
            let _ = events.send(UiEvent::AiReply { request, result });
        });
        cx.notify();
        true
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
        self.ai.request += 1;
        let request = self.ai.request;
        let events = self.events.clone();
        let generation = self.generation;
        self.env.runtime.spawn(async move {
            let result = evaluate_what_if(&session, &query_sql, &index_ddl)
                .await
                .map_err(|e| e.to_string());
            let _ = events.send(UiEvent::WhatIfDone {
                request,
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

    pub(super) fn clear_ai_chat(&mut self, cx: &mut Context<Self>) {
        // A reply still on its way belongs to the old chat.
        self.ai.request += 1;
        self.ai.busy = false;
        self.ai.messages.clear();
        self.ai.pending_approval = None;
        self.ai.what_if = None;
        cx.notify();
    }

    pub(super) fn render_ai_drawer_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let kit = self.kit();
        let border = self.c(self.palette.border);
        let cfg = &self.env.settings.ai;

        let header = kit
            .panel_header(LucideIcon::Sparkles, "ASSISTANT")
            .overflow_hidden()
            .child(div().flex_1())
            .child(kit.chip(short_provider_label(cfg.kind), self.palette.fg_muted))
            .child(
                self.icon_button("ai-new-chat", LucideIcon::SquarePen, "New chat", false)
                    .on_click(cx.listener(|this, _, _, cx| this.clear_ai_chat(cx))),
            )
            .child(
                self.icon_button("ai-close", LucideIcon::X, "Close", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ai_drawer_open = false;
                        cx.notify();
                    })),
            );

        v_flex()
            .size_full()
            .bg(self.c(self.palette.bg1))
            .border_l_1()
            .border_color(border)
            .child(header)
            .child(self.render_ai_context_bar())
            .child(
                div()
                    .id("ai-thread-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        if self.ai.messages.is_empty() && self.ai.pending_approval.is_none() {
                            self.render_ai_welcome(cx).into_any_element()
                        } else {
                            self.render_ai_thread(cx).into_any_element()
                        },
                    ),
            )
            .child(self.render_ai_composer(cx))
    }

    /// Connection, mode, privacy and spend, in one quiet row.
    fn render_ai_context_bar(&self) -> impl IntoElement {
        let kit = self.kit();
        let cfg = &self.env.settings.ai;
        let connected = self.live().is_some();
        let target = match (&self.active_profile, connected) {
            (Some(p), true) => format!("{p} · {}", self.database_name()),
            (Some(p), false) => format!("{p} · not connected"),
            (None, _) => "No connection".into(),
        };
        let (mode_label, mode_color) = match self.access_mode {
            nexql_policy::AccessMode::Read => ("READ", self.palette.ok),
            nexql_policy::AccessMode::Write => ("WRITE", self.palette.warn),
            nexql_policy::AccessMode::Admin => ("ADMIN", self.palette.err),
        };
        let privacy = match self.env.settings.privacy {
            nexql_state::PrivacyMode::HipaaStrict => "PHI-safe",
            nexql_state::PrivacyMode::Standard => "Standard",
        };
        h_flex()
            .h(px(30.))
            .flex_shrink_0()
            .px_3()
            .gap_1p5()
            .items_center()
            .border_b_1()
            .border_color(self.c(self.palette.border))
            .child(kit.dot(
                if connected {
                    self.c(self.palette.ok)
                } else {
                    self.ca(self.palette.fg_muted, 0.6)
                },
                7.,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_small()
                    .text_color(self.c(self.palette.fg1))
                    .child(target),
            )
            .child(kit.chip(mode_label, mode_color))
            .child(kit.chip(privacy, self.palette.fg_muted))
            .when(!cfg.kind.is_local(), |el| {
                el.child(self.muted(format!(
                    "${:.2}/${:.0}",
                    self.ai.budget.spent_usd, cfg.monthly_budget_usd
                )))
            })
    }

    /// Suggestions shown before the first message.
    fn render_ai_welcome(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_error = self.last_error.is_some();
        let has_plan = !self.explain_text.trim().is_empty();
        let suggestion = |id: &'static str,
                          icon: LucideIcon,
                          title: &'static str,
                          hint: &'static str,
                          enabled: bool| {
            let hover = self.hover_bg();
            h_flex()
                .id(id)
                .w_full()
                .px_2p5()
                .py_2()
                .gap_2p5()
                .items_start()
                .rounded(px(RADIUS))
                .border_1()
                .border_color(self.c(self.palette.border))
                .when(enabled, |el| {
                    el.cursor_pointer().hover(move |s| s.bg(hover))
                })
                .when(!enabled, |el| el.opacity(0.5))
                .child(
                    div().pt(px(1.)).child(
                        Icon::new(icon)
                            .size(px(15.))
                            .text_color(self.c(self.palette.accent)),
                    ),
                )
                .child(
                    v_flex()
                        .gap_0p5()
                        .min_w_0()
                        .child(
                            div()
                                .text_ui()
                                .text_color(self.c(self.palette.fg0))
                                .child(title),
                        )
                        .child(self.muted(hint)),
                )
        };
        v_flex()
            .p_3()
            .gap_2()
            .child(
                v_flex()
                    .py_3()
                    .gap_1()
                    .child(
                        div()
                            .text_ui()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("How can I help with this query?"),
                    )
                    .child(self.muted(
                        "Prompts leave this machine only through the privacy boundary. Proposed changes always wait for your approval.",
                    )),
            )
            .child(
                suggestion(
                    "ai-sg-optimize",
                    LucideIcon::Zap,
                    "Optimize the query",
                    "Faster SQL and missing indexes for the editor's query",
                    true,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    let sql = this.editor.read(cx).value().to_string();
                    this.open_assistant(AgentIntent::Optimize { sql }, window, cx);
                })),
            )
            .child(
                suggestion(
                    "ai-sg-plan",
                    LucideIcon::ChartColumn,
                    "Explain the plan",
                    if has_plan {
                        "Find the slow operators in the latest EXPLAIN"
                    } else {
                        "Run EXPLAIN first (the pulse button above the editor)"
                    },
                    has_plan,
                )
                .when(has_plan, |el| {
                    el.on_click(cx.listener(|this, _, window, cx| {
                        let sql = this.editor.read(cx).value().to_string();
                        let plan = this.explain_text.clone();
                        this.open_assistant(AgentIntent::AnalyzePlan { sql, plan }, window, cx);
                    }))
                }),
            )
            .child(
                suggestion(
                    "ai-sg-error",
                    LucideIcon::CircleX,
                    "Explain the last error",
                    if has_error {
                        "Why the last statement failed, and a fix"
                    } else {
                        "Nothing has failed this session"
                    },
                    has_error,
                )
                .when(has_error, |el| {
                    el.on_click(cx.listener(|this, _, window, cx| {
                        let sql = this.editor.read(cx).value().to_string();
                        let error = this.last_error.clone().unwrap_or_default();
                        this.open_assistant(AgentIntent::ExplainError { sql, error }, window, cx);
                    }))
                }),
            )
            .when(self.env.settings.ai.kind == AiProviderKind::Offline, |el| {
                el.child(
                    h_flex()
                        .pt_2()
                        .gap_1p5()
                        .items_center()
                        .child(self.muted("Using the offline rule engine."))
                        .child(
                            div()
                                .id("ai-open-settings")
                                .text_small()
                                .text_color(self.c(self.palette.accent))
                                .cursor_pointer()
                                .child("Choose a model")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.active_rail = super::RailSection::Settings;
                                    this.settings_page = super::settings_view::SettingsPage::Ai;
                                    cx.notify();
                                })),
                        ),
                )
            })
    }

    fn render_ai_thread(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut thread = v_flex().px_3().py_3().gap_3();
        for (idx, msg) in self.ai.messages.iter().enumerate() {
            thread = thread.child(match msg.role {
                "user" => self.render_ai_user_message(msg).into_any_element(),
                "error" => self.render_ai_error(msg).into_any_element(),
                _ => self
                    .render_ai_assistant_message(idx, msg, cx)
                    .into_any_element(),
            });
        }
        if self.ai.busy {
            thread = thread.child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        Icon::new(LucideIcon::LoaderCircle)
                            .size(px(13.))
                            .text_color(self.c(self.palette.fg_muted)),
                    )
                    .child(self.muted("Thinking…")),
            );
        }
        if let Some(card) = &self.ai.pending_approval {
            thread = thread.child(self.render_ai_approval(card, cx));
        }
        thread
    }

    fn render_ai_user_message(&self, msg: &AiChatEntry) -> impl IntoElement {
        v_flex()
            .w_full()
            .items_end()
            .gap_0p5()
            .child(
                div()
                    .max_w(gpui_kit::relative(0.9))
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(8.))
                    .bg(self.ca(self.palette.accent, 0.12))
                    .text_ui()
                    .child(msg.body.clone()),
            )
            .when_some(msg.meta.clone(), |el, meta| el.child(self.muted(meta)))
    }

    fn render_ai_error(&self, msg: &AiChatEntry) -> impl IntoElement {
        h_flex()
            .px_2p5()
            .py_2()
            .gap_2()
            .items_start()
            .rounded(px(RADIUS))
            .bg(self.ca(self.palette.err, 0.07))
            .border_1()
            .border_color(self.ca(self.palette.err, 0.35))
            .child(
                div().pt(px(1.)).child(
                    Icon::new(LucideIcon::CircleX)
                        .size(px(14.))
                        .text_color(self.c(self.palette.err)),
                ),
            )
            .child(
                v_flex()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().text_small().child(msg.body.clone()))
                    .when_some(msg.meta.clone(), |el, meta| el.child(self.muted(meta))),
            )
    }

    fn render_ai_assistant_message(
        &self,
        idx: usize,
        msg: &AiChatEntry,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut body = v_flex().gap_2();
        for (block_idx, block) in split_fenced_blocks(&msg.body).into_iter().enumerate() {
            body = body.child(match block {
                TextBlock::Prose(text) => div()
                    .text_ui()
                    .text_color(self.c(self.palette.fg0))
                    .child(text)
                    .into_any_element(),
                TextBlock::Code { lang, body } => self
                    .render_ai_code_block(idx * 100 + block_idx, lang, body, cx)
                    .into_any_element(),
            });
        }
        v_flex()
            .gap_1p5()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        Icon::new(LucideIcon::Sparkles)
                            .size(px(12.))
                            .text_color(self.c(self.palette.accent)),
                    )
                    .child(
                        div()
                            .text_small()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(self.c(self.palette.fg1))
                            .child("Assistant"),
                    )
                    .when_some(msg.meta.clone(), |el, meta| {
                        el.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .child(self.muted(meta)),
                        )
                    }),
            )
            .child(body)
            .when_some(msg.candidate_index.clone(), |el, ddl| {
                el.child(
                    h_flex().child(
                        self.icon_label_button(
                            ("ai-hypo", idx),
                            LucideIcon::FlaskConical,
                            "Test with hypopg",
                            Btn::Normal,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.run_hypopg_what_if(ddl.clone(), cx);
                        })),
                    ),
                )
            })
    }

    /// A fenced block from a reply, with Copy and Open in editor.
    fn render_ai_code_block(
        &self,
        id: usize,
        lang: String,
        body: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let copy_text = body.clone();
        let open_text = body.clone();
        v_flex()
            .rounded(px(RADIUS))
            .border_1()
            .border_color(self.c(self.palette.border))
            .bg(self.c(self.palette.bg0))
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(26.))
                    .pl_2p5()
                    .pr_0p5()
                    .items_center()
                    .border_b_1()
                    .border_color(self.c(self.palette.border))
                    .child(div().flex_1().child(self.label(if lang.is_empty() {
                        "CODE".into()
                    } else {
                        lang.to_ascii_uppercase()
                    })))
                    .child(
                        self.icon_button_sized(
                            ("ai-copy", id),
                            LucideIcon::Copy,
                            "Copy",
                            false,
                            22.,
                            13.,
                        )
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                copy_text.clone(),
                            ));
                        })),
                    )
                    .child(
                        self.icon_button_sized(
                            ("ai-open", id),
                            LucideIcon::SquareArrowOutUpRight,
                            "Open in a new editor tab",
                            false,
                            22.,
                            13.,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.active_rail = super::RailSection::Sql;
                                this.open_tab(None, open_text.clone(), window, cx);
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .px_2p5()
                    .py_2()
                    .text_small()
                    .font_family(mono)
                    .child(body),
            )
    }

    fn render_ai_approval(&self, card: &ApprovalCard, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let read_mode = self.access_mode == nexql_policy::AccessMode::Read;
        v_flex()
            .rounded(px(RADIUS))
            .border_1()
            .border_color(self.ca(self.palette.warn, 0.55))
            .bg(self.ca(self.palette.warn, 0.06))
            .overflow_hidden()
            .child(
                h_flex()
                    .px_2p5()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .child(
                        Icon::new(LucideIcon::ShieldAlert)
                            .size(px(14.))
                            .text_color(self.c(self.palette.warn)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_ui()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(card.title.clone()),
                    ),
            )
            .child(
                div()
                    .px_2p5()
                    .pb_2()
                    .child(self.muted(card.rationale.clone())),
            )
            .child(
                div()
                    .mx_2p5()
                    .px_2p5()
                    .py_2()
                    .rounded(px(RADIUS))
                    .bg(self.c(self.palette.bg0))
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .text_small()
                    .font_family(mono)
                    .child(card.sql.clone()),
            )
            .child(
                h_flex()
                    .p_2p5()
                    .gap_1p5()
                    .items_center()
                    .child(
                        self.icon_label_button(
                            "ai-approve-btn",
                            LucideIcon::Play,
                            "Approve and run",
                            if read_mode { Btn::Normal } else { Btn::Primary },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.approve_and_run_ai_card(cx);
                        })),
                    )
                    .child(
                        self.button("ai-dismiss-btn", "Dismiss", Btn::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ai.pending_approval = None;
                                cx.notify();
                            })),
                    ),
            )
            .when(read_mode, |el| {
                el.child(
                    div()
                        .px_2p5()
                        .pb_2p5()
                        .child(self.muted("You are in READ mode. Switch to WRITE to run it.")),
                )
            })
    }

    fn render_ai_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = self.palette.accent;
        let send = div()
            .id("ai-send-btn")
            .size(px(26.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(px(RADIUS))
            .bg(if self.ai.busy {
                self.ca(self.palette.fg_muted, 0.25)
            } else {
                self.c(accent)
            })
            .text_color(self.c(self.palette.accent_fg))
            .when(!self.ai.busy, |el| el.cursor_pointer())
            .child(Icon::new(LucideIcon::ArrowUp).size(px(15.)))
            .on_click(cx.listener(|this, _, window, cx| {
                let prompt = this.ai.prompt_input.read(cx).value().to_string();
                if this.send_ai_prompt(prompt, cx) {
                    this.ai
                        .prompt_input
                        .update(cx, |i, cx| i.set_value("", window, cx));
                }
            }));
        div().p_2().flex_shrink_0().child(
            v_flex()
                .rounded(px(8.))
                .border_1()
                .border_color(self.c(self.palette.border_strong))
                .bg(self.c(self.palette.bg0))
                .child(
                    div()
                        .px_1()
                        .pt_1()
                        .child(Textarea::new(&self.ai.prompt_input).appearance(false)),
                )
                .child(
                    h_flex()
                        .px_2()
                        .pb_1p5()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(self.muted(format!(
                                    "{} · Enter to send",
                                    self.env.settings.ai.model
                                ))),
                        )
                        .child(send),
                ),
        )
    }
}

/// The provider's name without the qualifier, for the narrow header chip.
fn short_provider_label(kind: AiProviderKind) -> &'static str {
    let label = kind.label();
    label.split(" (").next().unwrap_or(label)
}
