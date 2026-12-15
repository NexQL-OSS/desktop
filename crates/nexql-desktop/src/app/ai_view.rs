//! The assistant drawer: thread, composer, pop-ups. State and behaviour are
//! in `ai_chat.rs`.

use gpui_kit::Focusable as _;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, input::Textarea, v_flex};
use gpui_kit::{
    AnyElement, ExternalPaths, FontWeight, InteractiveElement as _, IntoElement, Keystroke,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use nexql_ai::AiProviderKind;
use nexql_ai::agent::{AgentMode, Decision, NexqlToolsBackend};
use nexql_planner::ApprovalCard;
use nexql_tools::ToolProfile;

use super::ai_chat::{ChatItem, Menu, PopupEntry, ToolStatus, truncate_chars};
use super::ai_setup::key_status;
use super::ui::{Btn, RADIUS, TextScale as _};
use super::{Context, NexqlDesktopApp, RailSection};
use crate::ext::AgentIntent;
use crate::kit::{TextBlock, split_fenced_blocks};

const MODES: [(AgentMode, &str); 3] = [
    (AgentMode::Ask, "Ask"),
    (AgentMode::Plan, "Plan"),
    (AgentMode::Agent, "Agent"),
];

fn ago(then: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let secs = (now - then).max(0);
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86_399 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

impl NexqlDesktopApp {
    /// Keys the composer takes while its pop-up is open: the arrows move,
    /// Tab picks, Escape closes. Returns whether the key was used.
    pub(super) fn composer_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.ai_drawer_open || self.env.extensions.agent.is_some() {
            return false;
        }
        let focused = self
            .ai
            .prompt_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let m = &keystroke.modifiers;
        if m.control || m.alt || m.platform {
            return false;
        }
        let key = keystroke.key.as_str();
        if key == "escape" && self.ai.menu.is_some() {
            self.ai.menu = None;
            cx.notify();
            return true;
        }
        if !focused {
            return false;
        }
        let Some((_, entries)) = self.composer_popup(cx) else {
            return false;
        };
        let last = entries.len() - 1;
        match key {
            "down" => {
                self.ai.popup_index = if self.ai.popup_index >= last {
                    0
                } else {
                    self.ai.popup_index + 1
                }
            }
            "up" => {
                self.ai.popup_index = if self.ai.popup_index == 0 {
                    last
                } else {
                    self.ai.popup_index - 1
                }
            }
            "tab" if !m.shift => {
                let index = self.ai.popup_index;
                self.accept_popup(index, window, cx);
            }
            "escape" => self.ai.popup_off = true,
            _ => return false,
        }
        cx.notify();
        true
    }

    pub(super) fn render_ai_drawer_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let kit = self.kit();
        let cfg = &self.env.settings.ai;

        let header = kit
            .panel_header(LucideIcon::Sparkles, "Assistant")
            .overflow_hidden()
            .child(div().flex_1())
            .child(kit.chip(short_provider_label(cfg.kind), self.palette.fg_muted))
            .child(
                self.icon_button(
                    "ai-history",
                    LucideIcon::Clock,
                    "Earlier chats",
                    self.ai.menu == Some(Menu::History),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.ai.menu == Some(Menu::History) {
                        this.ai.menu = None;
                        cx.notify();
                    } else {
                        this.open_history(cx);
                    }
                })),
            )
            .child(
                self.icon_button(
                    "ai-tools-btn",
                    LucideIcon::Wrench,
                    "Tools and MCP servers",
                    self.ai.menu == Some(Menu::Tools),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ai.menu = if this.ai.menu == Some(Menu::Tools) {
                        None
                    } else {
                        Some(Menu::Tools)
                    };
                    cx.notify();
                })),
            )
            .child(
                self.icon_button("ai-new-chat", LucideIcon::SquarePen, "New chat", false)
                    .on_click(cx.listener(|this, _, _, cx| this.new_chat(cx))),
            )
            .child(
                self.icon_button("ai-close", LucideIcon::X, "Close", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ai_drawer_open = false;
                        cx.notify();
                    })),
            );

        let empty = self.ai.items.is_empty() && self.ai.pending_approval.is_none();
        v_flex()
            .size_full()
            .child(header)
            .child(self.render_ai_context_bar())
            .child(
                div()
                    .id("ai-thread-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.ai.scroll)
                    .child(if empty {
                        self.render_ai_welcome(cx).into_any_element()
                    } else {
                        self.render_ai_thread(cx).into_any_element()
                    }),
            )
            .child(self.render_ai_panels(cx))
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
        let ready = self.ai_ready();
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
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("What can I help with?"),
                    )
                    .child(self.muted(
                        "I can look at your schema, run read-only queries, explain plans and errors, and propose changes. Anything that changes data waits for your approval.",
                    )),
            )
            .when(!ready, |el| {
                el.child(
                    v_flex()
                        .gap_2()
                        .p_3()
                        .rounded(px(RADIUS))
                        .border_1()
                        .border_color(self.ca(self.palette.warn, 0.5))
                        .bg(self.ca(self.palette.warn, 0.06))
                        .child(
                            div()
                                .text_ui()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Choose a model to get started"),
                        )
                        .child(self.muted(format!(
                            "{} needs an API key. Pick a provider and paste its key in Settings; it takes a minute.",
                            self.env.settings.ai.kind.short_label()
                        )))
                        .child(
                            h_flex().child(
                                self.icon_label_button(
                                    "ai-setup-provider",
                                    LucideIcon::Settings2,
                                    "Set up a provider",
                                    Btn::Primary,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.host_open_ai_settings(cx))),
                            ),
                        ),
                )
            })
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
            .child(
                suggestion(
                    "ai-sg-health",
                    LucideIcon::Activity,
                    "Check database health",
                    "Slow queries, bloat, unused indexes, locks",
                    self.live().is_some(),
                )
                .when(self.live().is_some(), |el| {
                    el.on_click(cx.listener(|this, _, _, cx| {
                        this.send_ai_prompt(
                            "Run a health check on this database: slow queries, table bloat, unused or missing indexes, and anything locking. Summarize what needs attention first.".into(),
                            cx,
                        );
                    }))
                }),
            )
            .child(
                h_flex()
                    .pt_1()
                    .gap_3()
                    .child(self.muted("Type / for commands"))
                    .child(self.muted("@ to add tables, files, queries")),
            )
    }

    fn render_ai_thread(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut thread = v_flex().px_3().py_3().gap_3();
        for (idx, item) in self.ai.items.iter().enumerate() {
            thread = thread.child(match item {
                ChatItem::User { text, refs } => self.render_user(text, refs).into_any_element(),
                ChatItem::Assistant {
                    text,
                    streaming,
                    meta,
                    candidate_index,
                } => self
                    .render_assistant(
                        idx,
                        text,
                        *streaming,
                        meta.as_deref(),
                        candidate_index.clone(),
                        cx,
                    )
                    .into_any_element(),
                ChatItem::Tool { .. } => self.render_tool(idx, item, cx).into_any_element(),
                ChatItem::Notice(text) => div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .child(self.muted(text.clone()))
                    .into_any_element(),
                ChatItem::Error { text } => self.render_error(idx, text, cx).into_any_element(),
            });
        }
        let streaming = matches!(
            self.ai.items.last(),
            Some(ChatItem::Assistant {
                streaming: true,
                ..
            })
        );
        let working_tool = self.ai.items.iter().any(|i| {
            matches!(
                i,
                ChatItem::Tool {
                    status: ToolStatus::Running | ToolStatus::Waiting,
                    ..
                }
            )
        });
        if self.ai.busy && !streaming && !working_tool {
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

    fn render_user(&self, text: &str, refs: &[String]) -> impl IntoElement {
        v_flex()
            .w_full()
            .items_end()
            .gap_1()
            .child(
                div()
                    .max_w(gpui_kit::relative(0.92))
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(10.))
                    .bg(self.ca(self.palette.accent, 0.13))
                    .text_ui()
                    .text_color(self.c(self.palette.fg0))
                    .child(text.to_string()),
            )
            .when(!refs.is_empty(), |el| {
                el.child(
                    h_flex()
                        .max_w(gpui_kit::relative(0.92))
                        .flex_wrap()
                        .justify_end()
                        .gap_1()
                        .children(
                            refs.iter()
                                .map(|r| self.kit().chip(format!("@{r}"), self.palette.fg_muted)),
                        ),
                )
            })
    }

    fn render_error(&self, idx: usize, text: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let lower = text.to_lowercase();
        let setup_hint =
            lower.contains("key") || lower.contains("configured") || lower.contains("401");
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
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .child(div().text_small().child(text.to_string()))
                    .when(setup_hint, |el| {
                        el.child(
                            h_flex().child(
                                self.button(("ai-err-setup", idx), "Open AI settings", Btn::Normal)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.host_open_ai_settings(cx)
                                        }),
                                    ),
                            ),
                        )
                    }),
            )
    }

    fn render_assistant(
        &self,
        idx: usize,
        text: &str,
        streaming: bool,
        meta: Option<&str>,
        candidate_index: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut body = v_flex().gap_2();
        for (block_idx, block) in split_fenced_blocks(text).into_iter().enumerate() {
            body = body.child(match block {
                TextBlock::Prose(prose) => {
                    if prose.trim().is_empty() {
                        div().into_any_element()
                    } else {
                        div()
                            .text_ui()
                            .text_color(self.c(self.palette.fg0))
                            .child(TextView::markdown(
                                ("ai-md", idx * 1000 + block_idx),
                                prose.trim().to_string(),
                            ))
                            .into_any_element()
                    }
                }
                TextBlock::Code { lang, body } if lang == "viz" => {
                    self.render_viz(idx * 1000 + block_idx, &body, streaming, cx)
                }
                TextBlock::Code { lang, body } => self
                    .render_ai_code_block(idx * 1000 + block_idx, lang, body, cx)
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
                    .when(streaming, |el| el.child(self.muted("writing…"))),
            )
            .child(body)
            .when_some(meta.map(str::to_string), |el, meta| {
                el.child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(self.muted(meta)),
                )
            })
            .when_some(candidate_index, |el, ddl| {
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

    /// One tool call: a quiet row, opened for its arguments and output, with
    /// Approve / Deny when it waits for the person.
    fn render_tool(&self, idx: usize, item: &ChatItem, cx: &mut Context<Self>) -> impl IntoElement {
        let ChatItem::Tool {
            call_id,
            name,
            summary,
            input,
            sql,
            status,
            output,
        } = item
        else {
            return div().into_any_element();
        };
        let mono = cx.theme().mono_font_family.clone();
        let open = self.ai.expanded.contains(call_id);
        let (icon, color) = match status {
            ToolStatus::Running => (LucideIcon::LoaderCircle, self.palette.fg_muted),
            ToolStatus::Waiting => (LucideIcon::ShieldAlert, self.palette.warn),
            ToolStatus::Done => (LucideIcon::Check, self.palette.ok),
            ToolStatus::Failed => (LucideIcon::CircleX, self.palette.err),
        };
        let toggle_id = call_id.clone();
        let hover = self.hover_bg();
        let row = h_flex()
            .id(("ai-tool", idx))
            .w_full()
            .gap_1p5()
            .px_2()
            .py_1()
            .items_center()
            .rounded(px(RADIUS))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(Icon::new(icon).size(px(13.)).text_color(self.c(color)))
            .child(
                div()
                    .text_small()
                    .font_family(mono.clone())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(self.c(self.palette.fg1))
                    .child(name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(self.muted(summary.clone())),
            )
            .child(
                Icon::new(if open {
                    LucideIcon::ChevronDown
                } else {
                    LucideIcon::ChevronRight
                })
                .size(px(12.))
                .text_color(self.c(self.palette.fg_muted)),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.ai.expanded.remove(&toggle_id) {
                    this.ai.expanded.insert(toggle_id.clone());
                }
                cx.notify();
            }));

        let waiting = *status == ToolStatus::Waiting;
        v_flex()
            .w_full()
            .rounded(px(RADIUS))
            .border_1()
            .border_color(if waiting {
                self.ca(self.palette.warn, 0.55)
            } else {
                self.c(self.palette.border)
            })
            .when(waiting, |el| el.bg(self.ca(self.palette.warn, 0.06)))
            .child(row)
            .when(waiting, |el| {
                let allow_id = call_id.clone();
                let session_id = call_id.clone();
                let deny_id = call_id.clone();
                el.child(
                    v_flex()
                        .px_2()
                        .pb_2()
                        .gap_1p5()
                        .child(self.muted("This changes data. Review it, then approve or decline."))
                        .child(
                            div()
                                .px_2()
                                .py_1p5()
                                .rounded(px(RADIUS))
                                .bg(self.c(self.palette.bg0))
                                .border_1()
                                .border_color(self.c(self.palette.border))
                                .text_small()
                                .font_family(mono.clone())
                                .child(sql.clone().unwrap_or_else(|| input.clone())),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .flex_wrap()
                                .child(
                                    self.icon_label_button(
                                        ("ai-tool-ok", idx),
                                        LucideIcon::Play,
                                        "Approve",
                                        Btn::Primary,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.answer_tool(&allow_id, Decision::Allow, cx)
                                        },
                                    )),
                                )
                                .child(
                                    self.button(
                                        ("ai-tool-session", idx),
                                        "Always for this chat",
                                        Btn::Normal,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.answer_tool(
                                                &session_id,
                                                Decision::AllowSession,
                                                cx,
                                            )
                                        },
                                    )),
                                )
                                .child(
                                    self.button(("ai-tool-no", idx), "Decline", Btn::Ghost)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.answer_tool(&deny_id, Decision::Deny, cx)
                                        })),
                                ),
                        ),
                )
            })
            .when(open, |el| {
                el.child(
                    v_flex()
                        .px_2()
                        .pb_2()
                        .gap_1()
                        .child(self.label("ARGUMENTS"))
                        .child(
                            div()
                                .text_small()
                                .font_family(mono.clone())
                                .child(truncate_chars(input, 1500)),
                        )
                        .when(!output.is_empty(), |el| {
                            el.child(self.label("RESULT")).child(
                                div()
                                    .text_small()
                                    .font_family(mono.clone())
                                    .child(truncate_chars(output, 1500)),
                            )
                        }),
                )
            })
            .into_any_element()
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
                                this.active_rail = RailSection::Sql;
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

    // ----- Pop-ups over the composer --------------------------------------

    /// The `/` and `@` list, or the model, history or tools panel.
    fn render_ai_panels(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(menu) = self.ai.menu {
            return match menu {
                Menu::Model => self.render_model_panel(cx).into_any_element(),
                Menu::History => self.render_history_panel(cx).into_any_element(),
                Menu::Tools => self.render_tools_panel(cx).into_any_element(),
            };
        }
        let Some((trigger, entries)) = self.composer_popup(cx) else {
            return div().into_any_element();
        };
        let selected = self.ai.popup_index.min(entries.len().saturating_sub(1));
        let title = match trigger.kind {
            nexql_ai::agent::TriggerKind::Slash => "COMMANDS",
            nexql_ai::agent::TriggerKind::At => "ADD CONTEXT",
        };
        let mono = cx.theme().mono_font_family.clone();
        let mut panel = self.panel_shell(title, None, cx);
        for (i, entry) in entries.into_iter().enumerate() {
            panel = panel.child(self.popup_row(i, i == selected, entry, mono.clone(), cx));
        }
        panel.into_any_element()
    }

    fn popup_row(
        &self,
        i: usize,
        selected: bool,
        entry: PopupEntry,
        mono: gpui_kit::SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover = self.hover_bg();
        h_flex()
            .id(("ai-popup", i))
            .px_2()
            .py_1()
            .gap_2()
            .items_center()
            .rounded(px(RADIUS))
            .cursor_pointer()
            .when(selected, |el| el.bg(self.selected_bg()))
            .when(!selected, |el| el.hover(move |s| s.bg(hover)))
            .child(
                Icon::new(entry.icon)
                    .size(px(13.))
                    .text_color(self.c(self.palette.accent)),
            )
            .child(
                div()
                    .text_small()
                    .font_family(mono)
                    .text_color(self.c(self.palette.fg0))
                    .child(entry.label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(self.muted(entry.detail)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.accept_popup(i, window, cx);
                this.ai
                    .prompt_input
                    .update(cx, |input, cx| input.focus(window, cx));
            }))
    }

    /// The frame all pop-up panels share: a title, an optional close, and a
    /// scrolling body the caller fills.
    fn panel_shell(
        &self,
        title: &'static str,
        close: Option<()>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let _ = (close, &cx);
        v_flex()
            .mx_2()
            .mb_1()
            .p_1()
            .max_h(px(300.))
            .overflow_hidden()
            .rounded(px(8.))
            .border_1()
            .border_color(self.c(self.palette.border_strong))
            .bg(self.c(self.palette.bg0))
            .shadow_sm()
            .child(div().px_2().py_1().child(self.label(title)))
    }

    fn render_model_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ai = &self.env.settings.ai;
        let kind = ai.kind;
        let setup = &self.ai_setup;
        let fetched = setup.models.get(&kind);
        let models: Vec<String> = match fetched {
            Some(m) => m.clone(),
            None => kind
                .suggested_models()
                .iter()
                .map(|m| m.to_string())
                .collect(),
        };
        let (status, ready) = key_status(setup, ai, kind);
        let mut providers = h_flex().flex_wrap().gap_1().px_1();
        for (idx, k) in AiProviderKind::ALL.into_iter().enumerate() {
            let on = k == kind;
            let (_, k_ready) = key_status(setup, ai, k);
            let hover = self.hover_bg();
            providers = providers.child(
                h_flex()
                    .id(("ai-mp", idx))
                    .gap_1()
                    .items_center()
                    .px_1p5()
                    .py_0p5()
                    .rounded(px(10.))
                    .border_1()
                    .text_small()
                    .cursor_pointer()
                    .when(on, |el| {
                        el.border_color(self.ca(self.palette.accent, 0.6))
                            .bg(self.ca(self.palette.accent, 0.14))
                            .text_color(self.c(self.palette.accent))
                    })
                    .when(!on, |el| {
                        el.border_color(self.c(self.palette.border))
                            .text_color(self.c(self.palette.fg1))
                            .hover(move |s| s.bg(hover))
                    })
                    .child(self.dot(
                        self.c(if k_ready {
                            self.palette.ok
                        } else {
                            self.palette.fg_muted
                        }),
                        5.,
                    ))
                    .child(k.short_label())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pick_ai_provider(k, window, cx);
                    })),
            );
        }
        let mut list = v_flex()
            .id("ai-model-list")
            .gap_0p5()
            .overflow_y_scroll()
            .max_h(px(150.));
        if kind == AiProviderKind::Offline {
            list = list.child(
                div()
                    .px_2()
                    .py_1()
                    .child(self.muted("The offline advisor needs no model.")),
            );
        }
        for (idx, model) in models.into_iter().enumerate() {
            if kind == AiProviderKind::Offline {
                break;
            }
            let active =
                model == ai.model || (ai.model.is_empty() && model == kind.default_model());
            let pick = model.clone();
            let hover = self.hover_bg();
            list = list.child(
                h_flex()
                    .id(("ai-mm", idx))
                    .px_2()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .rounded(px(RADIUS))
                    .cursor_pointer()
                    .when(active, |el| el.bg(self.selected_bg()))
                    .when(!active, |el| el.hover(move |s| s.bg(hover)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_small()
                            .text_color(self.c(self.palette.fg0))
                            .child(model),
                    )
                    .when(active, |el| {
                        el.child(
                            Icon::new(LucideIcon::Check)
                                .size(px(13.))
                                .text_color(self.c(self.palette.accent)),
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_ai_model(pick.clone(), window, cx);
                        this.ai.menu = None;
                    })),
            );
        }
        self.panel_shell("MODEL", None, cx)
            .child(providers)
            .child(div().h(px(1.)).my_1().bg(self.c(self.palette.border)))
            .child(list)
            .child(
                h_flex()
                    .px_2()
                    .pt_1()
                    .gap_1p5()
                    .items_center()
                    .child(self.dot(
                        self.c(if ready {
                            self.palette.ok
                        } else {
                            self.palette.warn
                        }),
                        6.,
                    ))
                    .child(div().flex_1().child(self.muted(status)))
                    .when(kind != AiProviderKind::Offline, |el| {
                        el.child(
                            self.button(
                                "ai-mp-refresh",
                                if setup.fetching_models {
                                    "Loading…"
                                } else {
                                    "Refresh models"
                                },
                                Btn::Ghost,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.sync_ai_form(window, cx);
                                    this.fetch_ai_models(cx);
                                },
                            )),
                        )
                    })
                    .child(
                        self.button("ai-mp-manage", "Manage providers…", Btn::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ai.menu = None;
                                this.host_open_ai_settings(cx);
                            })),
                    ),
            )
    }

    fn render_history_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = v_flex()
            .id("ai-history-list")
            .gap_0p5()
            .overflow_y_scroll()
            .max_h(px(240.));
        if self.ai.history.is_empty() {
            body = body.child(div().px_2().py_2().child(self.muted("No saved chats yet.")));
        }
        for (idx, h) in self.ai.history.iter().enumerate() {
            let open_id = h.id.clone();
            let del_id = h.id.clone();
            let current = h.id == self.ai.chat_id;
            let hover = self.hover_bg();
            body = body.child(
                h_flex()
                    .id(("ai-hist", idx))
                    .px_2()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .rounded(px(RADIUS))
                    .cursor_pointer()
                    .when(current, |el| el.bg(self.selected_bg()))
                    .when(!current, |el| el.hover(move |s| s.bg(hover)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_small()
                                    .text_color(self.c(self.palette.fg0))
                                    .child(h.title.clone()),
                            )
                            .child(self.muted(format!("{} · {}", ago(h.updated_at), h.model))),
                    )
                    .child(
                        self.icon_button_sized(
                            ("ai-hist-del", idx),
                            LucideIcon::Trash,
                            "Delete this chat",
                            false,
                            22.,
                            13.,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.delete_chat(&del_id, cx);
                        })),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.load_chat(&open_id, cx);
                    })),
            );
        }
        self.panel_shell("EARLIER CHATS", None, cx).child(body)
    }

    fn render_tools_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let profile = match self.env.settings.ai.tool_profile.as_str() {
            "query" => ToolProfile::Query,
            "dba" => ToolProfile::Dba,
            _ => ToolProfile::Full,
        };
        let tokens = NexqlToolsBackend::profile_token_estimate(profile);
        let tools = self.current_tool_names();
        let mut list = v_flex()
            .id("ai-tools-list")
            .gap_0p5()
            .overflow_y_scroll()
            .max_h(px(170.));
        if tools.is_empty() {
            list = list.child(div().px_2().py_1().child(
                self.muted("The tool list loads with your first question in a connected window."),
            ));
        }
        for (idx, (name, read_only)) in tools.into_iter().enumerate() {
            let rule = self.ai.rules.get(&name).copied();
            let label = match rule {
                None => "Default",
                Some(nexql_ai::agent::Rule::Allow) => "Always allow",
                Some(nexql_ai::agent::Rule::Deny) => "Never",
                Some(nexql_ai::agent::Rule::Ask) => "Ask",
            };
            let toggle = name.clone();
            list = list.child(
                h_flex()
                    .px_2()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_small()
                            .font_family(mono.clone())
                            .text_color(self.c(self.palette.fg0))
                            .child(name),
                    )
                    .child(self.kit().chip(
                        if read_only { "reads" } else { "writes" },
                        if read_only {
                            self.palette.ok
                        } else {
                            self.palette.warn
                        },
                    ))
                    .child(self.button(("ai-rule", idx), label, Btn::Ghost).on_click(
                        cx.listener(move |this, _, _, cx| this.cycle_tool_rule(&toggle, cx)),
                    )),
            );
        }
        let servers = self.mcp_overview();
        let mut mcp = v_flex().gap_0p5();
        if servers.is_empty() {
            mcp = mcp.child(div().px_2().child(self.muted(
                "No MCP servers. Add [mcp_servers.<name>] with command and args to ~/.config/nexql/config.toml or .nexql/config.toml.",
            )));
        }
        for (name, status) in servers {
            mcp = mcp.child(
                h_flex()
                    .px_2()
                    .gap_2()
                    .child(
                        div()
                            .text_small()
                            .font_family(mono.clone())
                            .text_color(self.c(self.palette.fg0))
                            .child(name),
                    )
                    .child(div().flex_1().min_w_0().child(self.muted(status))),
            );
        }
        self.panel_shell("TOOLS AND MCP", None, cx)
            .child(div().px_2().pb_1().child(self.muted(format!(
                "About {tokens} tokens of tool schemas per request ({} profile). Click a rule to cycle Default, Always allow, Never. Writes still ask in Agent mode unless set to Always allow.",
                self.env.settings.ai.tool_profile
            ))))
            .child(list)
            .child(div().h(px(1.)).my_1().bg(self.c(self.palette.border)))
            .child(div().px_2().child(self.label("MCP SERVERS")))
            .child(mcp)
    }

    // ----- Composer -------------------------------------------------------

    fn render_ai_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = self.palette.accent;
        let busy = self.ai.busy;
        let text_empty = self.ai.prompt_input.read(cx).value().trim().is_empty();
        let can_send = !busy && (!text_empty || !self.ai.files.is_empty());
        let send = div()
            .id("ai-send-btn")
            .size(px(28.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(px(14.))
            .bg(if busy || can_send {
                self.c(accent)
            } else {
                self.ca(self.palette.fg_muted, 0.25)
            })
            .text_color(self.c(self.palette.accent_fg))
            .when(busy || can_send, |el| el.cursor_pointer())
            .child(
                Icon::new(if busy {
                    LucideIcon::Square
                } else {
                    LucideIcon::ArrowUp
                })
                .size(px(14.)),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                if this.ai.busy {
                    this.stop_chat(cx);
                } else {
                    this.submit_chat(window, cx);
                }
            }));

        let ai = &self.env.settings.ai;
        let model_label = if ai.kind == AiProviderKind::Offline {
            "Offline advisor".to_string()
        } else {
            format!(
                "{} · {}",
                short_provider_label(ai.kind),
                truncate_chars(&ai.effective_model(), 26)
            )
        };
        let model_open = self.ai.menu == Some(Menu::Model);
        let hover = self.hover_bg();
        let model_chip = h_flex()
            .id("ai-model-chip")
            .min_w_0()
            .overflow_hidden()
            .gap_1()
            .items_center()
            .px_1p5()
            .h(px(24.))
            .rounded(px(12.))
            .cursor_pointer()
            .text_small()
            .text_color(self.c(self.palette.fg1))
            .when(model_open, |el| el.bg(self.selected_bg()))
            .when(!model_open, |el| el.hover(move |s| s.bg(hover)))
            .child(
                Icon::new(LucideIcon::Cpu)
                    .size(px(12.))
                    .text_color(self.c(self.palette.fg_muted)),
            )
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(model_label),
            )
            .child(
                Icon::new(LucideIcon::ChevronDown)
                    .size(px(11.))
                    .text_color(self.c(self.palette.fg_muted)),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.ai.menu = if this.ai.menu == Some(Menu::Model) {
                    None
                } else {
                    Some(Menu::Model)
                };
                cx.notify();
            }));

        let mut chips = h_flex().flex_wrap().gap_1().px_2().pt_1p5();
        for (i, f) in self.ai.files.iter().enumerate() {
            chips = chips.child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .pl_1p5()
                    .pr_0p5()
                    .h(px(22.))
                    .rounded(px(11.))
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .bg(self.ca(self.palette.fg0, 0.04))
                    .child(
                        Icon::new(LucideIcon::Paperclip)
                            .size(px(11.))
                            .text_color(self.c(self.palette.fg_muted)),
                    )
                    .child(div().text_small().child(f.label.clone()))
                    .child(
                        self.icon_button_sized(
                            ("ai-file-x", i),
                            LucideIcon::X,
                            "Remove",
                            false,
                            18.,
                            10.,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_chat_file(i, cx))),
                    ),
            );
        }
        let has_chips = !self.ai.files.is_empty();

        let weak = cx.weak_entity();
        let textarea = Textarea::new(&self.ai.prompt_input)
            .appearance(false)
            .on_paste(move |clip, _window, cx| {
                // Files copied in a file manager attach instead of pasting a path.
                let mut paths = Vec::new();
                for entry in clip.entries() {
                    if let gpui_kit::ClipboardEntry::ExternalPaths(p) = entry {
                        paths.extend(p.paths().iter().cloned());
                    }
                }
                if paths.is_empty() {
                    return false;
                }
                let _ = weak.update(cx, |app, cx| app.attach_paths(&paths, cx));
                true
            });

        let mode = self.ai.mode;
        let footer = if self.ai.usage.input_tokens + self.ai.usage.output_tokens > 0 {
            format!(
                "{} tok · ${:.4}",
                self.ai.usage.input_tokens + self.ai.usage.output_tokens,
                self.ai.spent_usd
            )
        } else {
            "Enter to send".to_string()
        };

        v_flex()
            .flex_shrink_0()
            .p_2()
            .gap_1()
            .child(
                v_flex()
                    .id("ai-composer")
                    .rounded(px(12.))
                    .border_1()
                    .border_color(self.c(self.palette.border_strong))
                    .bg(self.c(self.palette.bg0))
                    .drag_over::<ExternalPaths>(|s, _, _, _| s.border_color(gpui_kit::blue()))
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                        this.attach_paths(paths.paths(), cx);
                    }))
                    .when(has_chips, |el| el.child(chips))
                    .child(div().px_1().pt_1().child(textarea))
                    .child(
                        h_flex()
                            .px_1p5()
                            .pb_1p5()
                            .gap_1()
                            .items_center()
                            .child(
                                self.icon_button(
                                    "ai-attach",
                                    LucideIcon::Paperclip,
                                    "Attach a text file",
                                    false,
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.pick_chat_files(window, cx),
                                )),
                            )
                            .child(
                                self.icon_button("ai-at", LucideIcon::AtSign, "Add context", false)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.ai.prompt_input.update(cx, |input, cx| {
                                            input.insert("@", window, cx);
                                            input.focus(window, cx);
                                        });
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .justify_end()
                                    .child(model_chip),
                            )
                            .child(send),
                    ),
            )
            .child(
                h_flex()
                    .px_1()
                    .gap_2()
                    .items_center()
                    .child(self.choice("ai-mode", &MODES, mode, cx, |this, m, _, _| {
                        this.ai.mode = m
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .flex()
                            .justify_end()
                            .child(self.muted(self.ai.note.clone().unwrap_or(footer))),
                    ),
            )
    }
}

/// The provider's name without the qualifier, for the narrow header chip.
fn short_provider_label(kind: AiProviderKind) -> &'static str {
    let label = kind.short_label();
    label.split(" (").next().unwrap_or(label)
}
