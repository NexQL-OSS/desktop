//! The assistant drawer: thread, composer, pop-ups. State and behaviour are
//! in `ai_chat.rs`.

use crate::access::{Control as _, FollowsFocus as _, Role};
use crate::kit::{tpx, zpx};
use gpui_kit::Focusable as _;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, input::Textarea, v_flex};
use gpui_kit::{
    AnyElement, ExternalPaths, FontWeight, InteractiveElement as _, IntoElement, Keystroke,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use nexql_ai::AiProviderKind;
use nexql_ai::agent::{AgentMode, NexqlToolsBackend};
use nexql_tools::ToolProfile;

use super::ai_chat::{ChatItem, Menu, PopupEntry, ToolStatus, truncate_chars};
use super::ai_setup::{key_status, model_meta};
use super::ui::{Btn, RADIUS, TextScale as _};
use super::{Context, NexqlDesktopApp};
use crate::ext::AgentIntent;

const MODES: [(AgentMode, &str, LucideIcon, &str); 3] = [
    (
        AgentMode::Ask,
        "Ask",
        LucideIcon::MessageCircle,
        "Answers and reads; changes nothing",
    ),
    (
        AgentMode::Plan,
        "Plan",
        LucideIcon::ListChecks,
        "Looks into it and proposes a plan",
    ),
    (
        AgentMode::Agent,
        "Agent",
        LucideIcon::Bot,
        "Does the work; asks before it changes data",
    ),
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
        let header = h_flex()
            .h(zpx(48.))
            .flex_shrink_0()
            .pl_3p5()
            .pr_1p5()
            .gap_0p5()
            .items_center()
            .child(self.bot_avatar(26.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .pl_2()
                    .child(
                        div()
                            .text_ui()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(self.c(self.palette.fg0))
                            .child("NexQL Bot"),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(self.dot(
                                self.c(if self.bot_waits() {
                                    self.palette.warn
                                } else if self.ai.busy {
                                    self.palette.accent
                                } else if self.ai_ready() {
                                    self.palette.ok
                                } else {
                                    self.palette.warn
                                }),
                                6.,
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(self.muted(self.bot_status())),
                            ),
                    ),
            )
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
        let accent = self.c(self.palette.accent);
        v_flex()
            .size_full()
            .drag_over::<crate::drag_drop::ExplorerDrag>(move |s, _, _, _| {
                s.border_1().border_color(accent)
            })
            .on_drop(
                cx.listener(|this, drag: &crate::drag_drop::ExplorerDrag, window, cx| {
                    this.drop_into_chat(drag, window, cx);
                }),
            )
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("ai-thread-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.ai.scroll)
                            .follows_focus(&self.ai.scroll)
                            .on_scroll(cx.listener(
                                |this, event: &gpui_kit::ScrollEvent, window, cx| {
                                    let dy = event.delta.pixel_delta(window.line_height()).y;
                                    this.chat_scrolled(f32::from(dy), cx);
                                },
                            ))
                            .child(if empty {
                                self.render_ai_welcome(cx).into_any_element()
                            } else {
                                self.render_ai_thread(cx).into_any_element()
                            }),
                    )
                    .when(
                        !empty && !self.ai.follow_tail && self.chat_distance_to_end() > 40.,
                        |el| el.child(self.render_jump_to_latest(cx)),
                    ),
            )
            .child(self.render_ai_panels(cx))
            .child(self.render_ai_composer(cx))
    }

    /// Whether a step waits for the person's approval.
    fn bot_waits(&self) -> bool {
        self.ai.items.iter().any(|i| {
            matches!(
                i,
                ChatItem::Tool {
                    status: ToolStatus::Waiting,
                    ..
                }
            )
        })
    }

    /// One line under the name: what it is doing, or what it answers with.
    fn bot_status(&self) -> String {
        if self.bot_waits() {
            "Waiting for your answer".into()
        } else if self.ai.busy {
            "Working…".into()
        } else if !self.ai_ready() {
            if self.env.settings.ai.kind.needs_sign_in() {
                "Sign in to start".into()
            } else {
                "Needs an API key".into()
            }
        } else if self.env.settings.ai.kind == AiProviderKind::Offline {
            "Offline advisor".into()
        } else {
            format!(
                "Ready · {}",
                short_provider_label(self.env.settings.ai.kind)
            )
        }
    }

    fn render_jump_to_latest(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let hover = self.c(self.palette.bg2);
        div()
            .absolute()
            .bottom_2()
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                h_flex()
                    .id("ai-jump")
                    .control(Role::Button, "Jump to latest")
                    .h(zpx(28.))
                    .px_3()
                    .gap_1p5()
                    .items_center()
                    .rounded(zpx(14.))
                    .bg(self.c(self.palette.bg1))
                    .border_1()
                    .border_color(self.c(self.palette.border_strong))
                    .shadow_md()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .text_small()
                    .child(Icon::new(LucideIcon::ArrowDown).size(zpx(13.)))
                    .child("Jump to latest")
                    .on_click(cx.listener(|this, _, _, cx| this.jump_to_latest(cx))),
            )
    }

    /// Suggestions shown before the first message.
    fn render_ai_welcome(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_error = self.ws.pane.last_error.is_some();
        let has_plan = !self.ws.explain_text.trim().is_empty();
        let ready = self.ai_ready();
        let suggestion = |id: &'static str,
                          icon: LucideIcon,
                          title: &'static str,
                          hint: &'static str,
                          enabled: bool| {
            let hover = self.hover_bg();
            h_flex()
                .id(id)
                .control(Role::Button, title)
                .tab_stop(enabled)
                .w_full()
                .px_3()
                .py_2p5()
                .gap_3()
                .items_start()
                .rounded(zpx(12.))
                .bg(self.ca(self.palette.fg0, 0.035))
                .when(enabled, |el| {
                    el.cursor_pointer().hover(move |s| s.bg(hover))
                })
                .when(!enabled, |el| el.opacity(0.5))
                .child(
                    div().pt(zpx(1.)).child(
                        Icon::new(icon)
                            .size(zpx(15.))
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
            .px_3p5()
            .pb_3()
            .gap_1p5()
            .child(
                v_flex()
                    .pt_5()
                    .pb_3()
                    .gap_2()
                    .child(self.bot_avatar(40.))
                    .child(
                        div()
                            .pt_1()
                            .text_size(tpx(18.))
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
                        .rounded(zpx(RADIUS))
                        .border_1()
                        .border_color(self.ca(self.palette.warn, 0.5))
                        .bg(self.ca(self.palette.warn, 0.06))
                        .child(
                            div()
                                .text_ui()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Choose a model to get started"),
                        )
                        .child(self.muted(if self.env.settings.ai.kind.needs_sign_in() {
                            "NexQL AI starts free. Sign in with GitHub or your NexQL license in Settings; it takes a minute.".to_string()
                        } else {
                            format!(
                                "{} needs an API key. Pick a provider and paste its key in Settings; it takes a minute.",
                                self.env.settings.ai.kind.short_label()
                            )
                        }))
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
                        let plan = this.ws.explain_text.clone();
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
                        let error = this.ws.pane.last_error.clone().unwrap_or_default();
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

    // ----- Pop-ups over the composer --------------------------------------

    /// The `/` and `@` list, or the model, history or tools panel.
    fn render_ai_panels(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(menu) = self.ai.menu {
            return match menu {
                Menu::Mode => self.render_mode_panel(cx).into_any_element(),
                Menu::Model => self.render_model_panel(cx).into_any_element(),
                Menu::History => self.render_history_panel(cx).into_any_element(),
                Menu::Tools => self.render_tools_panel(cx).into_any_element(),
                Menu::Databases => self.render_databases_panel(cx).into_any_element(),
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
            .control(
                Role::ListBoxOption,
                format!("{}, {}", entry.label, entry.detail),
            )
            .aria_selected(selected)
            .mouse_only()
            .px_2()
            .py_1()
            .gap_2()
            .items_center()
            .rounded(zpx(RADIUS))
            .cursor_pointer()
            .when(selected, |el| el.bg(self.selected_bg()))
            .when(!selected, |el| el.hover(move |s| s.bg(hover)))
            .child(
                Icon::new(entry.icon)
                    .size(zpx(13.))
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
            .max_h(zpx(300.))
            .overflow_hidden()
            .rounded(zpx(8.))
            .border_1()
            .border_color(self.c(self.palette.border_strong))
            .bg(self.c(self.palette.bg0))
            .shadow_sm()
            .child(div().px_2().py_1().child(self.label(title)))
    }

    fn render_mode_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let hover = self.hover_bg();
        let mut panel = self.panel_shell("MODE", None, cx);
        for (idx, (mode, label, icon, about)) in MODES.into_iter().enumerate() {
            let on = mode == self.ai.mode;
            panel = panel.child(
                h_flex()
                    .id(("ai-mode-row", idx))
                    .control(Role::RadioButton, format!("{label}, {about}"))
                    .aria_toggled(on.into())
                    .px_2()
                    .py_1p5()
                    .gap_2p5()
                    .items_center()
                    .rounded(zpx(RADIUS))
                    .cursor_pointer()
                    .when(on, |el| el.bg(self.selected_bg()))
                    .when(!on, |el| el.hover(move |s| s.bg(hover)))
                    .child(
                        Icon::new(icon)
                            .size(zpx(15.))
                            .text_color(self.c(self.palette.accent)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_ui().child(label))
                            .child(self.muted(about)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ai.menu = None;
                        this.set_ai_mode(mode, cx);
                    })),
            );
        }
        panel
    }

    /// What the model picker lists: all ready providers, with the current
    /// provider pinned first (even if not yet ready). Searching filters across
    /// provider labels, model ids, and friendly titles/descriptions.
    fn model_matches(&self, cx: &gpui_kit::App) -> Vec<(AiProviderKind, Option<String>)> {
        let ai = &self.env.settings.ai;
        let setup = &self.ai_setup;
        let query = setup.model_search.read(cx).value().trim().to_lowercase();
        let mut providers: Vec<AiProviderKind> = Vec::with_capacity(AiProviderKind::ALL.len());
        providers.push(ai.kind);
        for k in AiProviderKind::ALL {
            if k != ai.kind && key_status(setup, ai, k).1 {
                providers.push(k);
            }
        }
        let mut out = Vec::new();
        for kind in providers {
            let models: Vec<String> = match setup.models.get(&kind) {
                Some(models) => models.clone(),
                None => kind
                    .suggested_models()
                    .iter()
                    .map(|m| m.to_string())
                    .collect(),
            };
            let label = kind.short_label().to_lowercase();
            let matches = |model: Option<&str>| {
                if query.is_empty() {
                    return true;
                }
                let meta = model_meta(kind, model);
                let text = format!(
                    "{label} {} {} {}",
                    model.unwrap_or("").to_lowercase(),
                    meta.title.to_lowercase(),
                    meta.subtitle.unwrap_or("").to_lowercase()
                );
                query.split_whitespace().all(|word| text.contains(word))
            };
            // A provider with no list is picked as a whole.
            if models.is_empty() {
                if matches(None) {
                    out.push((kind, None));
                }
                continue;
            }
            out.extend(
                models
                    .into_iter()
                    .filter(|m| matches(Some(m.as_str())))
                    .map(|m| (kind, Some(m))),
            );
        }
        // A model the list does not know can still be named.
        let typed = setup.model_search.read(cx).value().trim().to_string();
        if !typed.is_empty()
            && !typed.contains(' ')
            && ai.kind != AiProviderKind::Offline
            && !out
                .iter()
                .any(|(_, m)| m.as_deref() == Some(typed.as_str()))
        {
            out.push((ai.kind, Some(typed)));
        }
        out
    }

    fn use_model(
        &mut self,
        kind: AiProviderKind,
        model: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pick_ai_provider(kind, window, cx);
        if let Some(model) = model {
            self.choose_ai_model(model, window, cx);
        }
        self.ai.menu = None;
        cx.notify();
    }

    /// Enter in the picker's search box.
    pub(super) fn pick_first_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai.menu != Some(Menu::Model) {
            return;
        }
        if let Some((kind, model)) = self.model_matches(cx).into_iter().next() {
            self.use_model(kind, model, window, cx);
        }
    }

    fn render_model_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ai = &self.env.settings.ai;
        let kind = ai.kind;
        let setup = &self.ai_setup;
        let found = self.model_matches(cx);

        // Group matching entries by provider while preserving order.
        let mut groups: Vec<(AiProviderKind, Vec<Option<String>>)> = Vec::new();
        for (k, model) in found {
            if let Some(last) = groups.last_mut().filter(|(gk, _)| *gk == k) {
                last.1.push(model);
            } else {
                groups.push((k, vec![model]));
            }
        }

        let mut list = v_flex()
            .id("ai-model-list")
            .gap_0p5()
            .px_1()
            .scrolls("ai-model-list")
            .max_h(zpx(280.));

        if groups.is_empty() {
            list = list.child(
                div()
                    .px_2()
                    .py_3()
                    .flex()
                    .justify_center()
                    .child(self.muted("No matching models")),
            );
        } else {
            let mut flat_idx = 0usize;
            for (g_idx, (gk, models)) in groups.into_iter().enumerate() {
                let (status, ready) = key_status(setup, ai, gk);
                list = list.child(
                    h_flex()
                        .px_2()
                        .pt(if g_idx == 0 { zpx(4.) } else { zpx(10.) })
                        .pb_1()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_label()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(self.c(self.palette.fg_muted))
                                .child(gk.short_label().to_uppercase()),
                        )
                        .child(self.dot(
                            self.c(if ready {
                                self.palette.ok
                            } else {
                                self.palette.warn
                            }),
                            5.,
                        ))
                        .child(
                            div()
                                .text_label()
                                .text_color(self.c(self.palette.fg_muted))
                                .child(status),
                        ),
                );
                for model in models {
                    let active = gk == kind
                        && model.as_deref().is_none_or(|m| {
                            m == ai.model || (ai.model.is_empty() && m == gk.default_model())
                        });
                    let meta = model_meta(gk, model.as_deref());
                    let hover = self.hover_bg();
                    let row_idx = flat_idx;
                    flat_idx += 1;
                    list = list.child(
                        h_flex()
                            .id(("ai-mm", row_idx))
                            .control(Role::RadioButton, meta.title.clone())
                            .aria_toggled(active.into())
                            .px_2()
                            .py_1()
                            .gap_2()
                            .items_center()
                            .rounded(zpx(RADIUS))
                            .cursor_pointer()
                            .when(active, |el| el.bg(self.selected_bg()))
                            .when(!active, |el| el.hover(move |s| s.bg(hover)))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_small()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(self.c(self.palette.fg0))
                                            .child(meta.title),
                                    )
                                    .when_some(meta.subtitle, |el, sub| {
                                        el.child(
                                            div()
                                                .truncate()
                                                .text_label()
                                                .text_color(self.c(self.palette.fg_muted))
                                                .child(sub),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap_1p5()
                                    .items_center()
                                    .when_some(meta.badge, |el, badge| {
                                        el.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded(zpx(8.))
                                                .bg(self.ca(self.palette.fg_muted, 0.14))
                                                .text_label()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(self.c(self.palette.fg1))
                                                .child(badge),
                                        )
                                    })
                                    .child(div().w(zpx(13.)).flex().justify_center().when(
                                        active,
                                        |el| {
                                            el.child(
                                                Icon::new(LucideIcon::Check)
                                                    .size(zpx(13.))
                                                    .text_color(self.c(self.palette.accent)),
                                            )
                                        },
                                    )),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.use_model(gk, model.clone(), window, cx);
                            })),
                    );
                }
            }
        }

        v_flex()
            .mx_2()
            .mb_1()
            .max_h(zpx(420.))
            .overflow_hidden()
            .rounded(zpx(RADIUS + 2.))
            .border_1()
            .border_color(self.c(self.palette.border_strong))
            .bg(self.c(self.palette.bg0))
            .shadow_md()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(
                div().p_1p5().pb_1().child(
                    Input::new(&setup.model_search)
                        .aria_label("Search models")
                        .small()
                        .cleanable(true),
                ),
            )
            .child(div().h(zpx(1.)).bg(self.c(self.palette.border)))
            .child(list)
            .child(div().h(zpx(1.)).mt_1().bg(self.c(self.palette.border)))
            .child(
                h_flex()
                    .px_1p5()
                    .py_1()
                    .gap_1()
                    .items_center()
                    .when(kind != AiProviderKind::Offline, |el| {
                        el.child(
                            self.icon_label_button(
                                "ai-mp-refresh",
                                LucideIcon::RefreshCw,
                                if setup.fetching_models {
                                    "Loading…"
                                } else {
                                    "Refresh"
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
                    .child(div().flex_1())
                    .child(
                        self.icon_label_button(
                            "ai-mp-manage",
                            LucideIcon::Settings2,
                            "Manage providers…",
                            Btn::Ghost,
                        )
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
            .scrolls("ai-history-list")
            .max_h(zpx(240.));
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
                    .control(
                        Role::ListItem,
                        format!("Chat {}, {}", h.title, ago(h.updated_at)),
                    )
                    .aria_selected(current)
                    .px_2()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .rounded(zpx(RADIUS))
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
            .scrolls("ai-tools-list")
            .max_h(zpx(170.));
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
            .child(div().h(zpx(1.)).my_1().bg(self.c(self.palette.border)))
            .child(div().px_2().child(self.label("MCP SERVERS")))
            .child(mcp)
    }

    fn render_databases_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let attached = self.effective_chat_conns();
        let hover = self.hover_bg();
        let mut list = v_flex()
            .id("ai-db-list")
            .gap_0p5()
            .scrolls("ai-db-list")
            .max_h(zpx(240.));

        let open_ws = self.open_connections();
        let mut open_keys: std::collections::BTreeSet<super::conn_workspace::WorkspaceKey> =
            std::collections::BTreeSet::new();

        if !open_ws.is_empty() {
            list = list.child(div().px_2().pt_1().child(self.label("OPEN")));
            for (idx, ws) in open_ws.iter().enumerate() {
                let key = ws.key();
                open_keys.insert(key.clone());
                let is_in = attached.contains(&key);
                let is_connecting = matches!(ws.conn, super::connect::ConnState::Connecting);
                let is_live = matches!(ws.conn, super::connect::ConnState::Live(_));
                let title = self.target_name(&key);
                let env_prod = key
                    .profile
                    .as_deref()
                    .and_then(|p| self.conn_environment(p))
                    .as_deref()
                    == Some("production");
                let toggle_key = key.clone();
                let row = h_flex()
                    .id(("ai-db-open", idx))
                    .control(Role::CheckBox, title.clone())
                    .aria_toggled(is_in.into())
                    .px_2()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .rounded(zpx(RADIUS))
                    .cursor_pointer()
                    .when(is_in, |el| el.bg(self.selected_bg()))
                    .when(!is_in, |el| el.hover(move |s| s.bg(hover)))
                    .child(if is_connecting {
                        self.step_spinner()
                    } else {
                        self.dot(
                            self.c(if is_live {
                                self.palette.ok
                            } else {
                                self.palette.fg_muted
                            }),
                            6.,
                        )
                        .into_any_element()
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_small()
                            .text_color(self.c(self.palette.fg0))
                            .child(title),
                    )
                    .when(env_prod, |el| {
                        el.child(self.kit().chip("prod", self.palette.err))
                    })
                    .when(is_live, |el| {
                        el.child(self.muted(crate::profiles::mode_label(ws.access_mode)))
                    })
                    .when(is_in, |el| {
                        el.child(
                            Icon::new(LucideIcon::Check)
                                .size(zpx(13.))
                                .text_color(self.c(self.palette.accent)),
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.effective_chat_conns().contains(&toggle_key) {
                            this.detach_chat_connection(&toggle_key, cx);
                        } else {
                            this.attach_chat_connection(toggle_key.clone(), window, cx);
                        }
                    }));
                list = list.child(row);

                // Additional databases discovered on this server.
                if let Some(Ok(dbs)) = &ws.server_tree.databases
                    && dbs.len() > 1
                    && let Some(profile) = &key.profile
                {
                    let own = self.profile_database(profile);
                    for (db_idx, db) in dbs.iter().enumerate() {
                        if db.name == own {
                            continue;
                        }
                        let sub_key = super::conn_workspace::WorkspaceKey {
                            profile: Some(profile.clone()),
                            database: Some(db.name.clone()),
                        };
                        if open_keys.contains(&sub_key) {
                            continue;
                        }
                        let sub_in = attached.contains(&sub_key);
                        let sub_toggle = sub_key.clone();
                        list = list.child(
                            h_flex()
                                .id(("ai-db-sub", idx * 1000 + db_idx))
                                .control(Role::CheckBox, db.name.clone())
                                .aria_toggled(sub_in.into())
                                .pl_6()
                                .pr_2()
                                .py_0p5()
                                .gap_1p5()
                                .items_center()
                                .rounded(zpx(RADIUS))
                                .cursor_pointer()
                                .when(sub_in, |el| el.bg(self.selected_bg()))
                                .when(!sub_in, |el| el.hover(move |s| s.bg(hover)))
                                .child(
                                    Icon::new(LucideIcon::Database)
                                        .size(zpx(11.))
                                        .text_color(self.c(self.palette.fg_muted)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_small()
                                        .text_color(self.c(self.palette.fg1))
                                        .child(db.name.clone()),
                                )
                                .when(sub_in, |el| {
                                    el.child(
                                        Icon::new(LucideIcon::Check)
                                            .size(zpx(12.))
                                            .text_color(self.c(self.palette.accent)),
                                    )
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if this.effective_chat_conns().contains(&sub_toggle) {
                                        this.detach_chat_connection(&sub_toggle, cx);
                                    } else {
                                        this.attach_chat_connection(sub_toggle.clone(), window, cx);
                                    }
                                })),
                        );
                    }
                }
            }
        }

        let saved: Vec<String> = self
            .profile_names
            .iter()
            .filter(|name| {
                let key = super::conn_workspace::WorkspaceKey {
                    profile: Some((*name).clone()),
                    database: None,
                };
                !open_keys.contains(&key)
            })
            .cloned()
            .collect();
        if !saved.is_empty() {
            list = list.child(div().px_2().pt_1p5().child(self.label("SAVED")));
            for (idx, name) in saved.into_iter().enumerate() {
                let key = super::conn_workspace::WorkspaceKey {
                    profile: Some(name.clone()),
                    database: None,
                };
                let is_in = attached.contains(&key);
                let env_prod = self.conn_environment(&name).as_deref() == Some("production");
                let toggle_key = key.clone();
                let title = self.target_name(&key);
                list = list.child(
                    h_flex()
                        .id(("ai-db-saved", idx))
                        .control(Role::CheckBox, title.clone())
                        .aria_toggled(is_in.into())
                        .px_2()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .rounded(zpx(RADIUS))
                        .cursor_pointer()
                        .when(is_in, |el| el.bg(self.selected_bg()))
                        .when(!is_in, |el| el.hover(move |s| s.bg(hover)))
                        .child(
                            Icon::new(LucideIcon::Database)
                                .size(zpx(12.))
                                .text_color(self.c(self.palette.fg_muted)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_small()
                                .text_color(self.c(self.palette.fg0))
                                .child(title),
                        )
                        .when(env_prod, |el| {
                            el.child(self.kit().chip("prod", self.palette.err))
                        })
                        .when(is_in, |el| {
                            el.child(
                                Icon::new(LucideIcon::Check)
                                    .size(zpx(13.))
                                    .text_color(self.c(self.palette.accent)),
                            )
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.effective_chat_conns().contains(&toggle_key) {
                                this.detach_chat_connection(&toggle_key, cx);
                            } else {
                                this.attach_chat_connection(toggle_key.clone(), window, cx);
                            }
                        })),
                );
            }
        }

        if open_ws.is_empty() && self.profile_names.is_empty() {
            list = list.child(
                div()
                    .px_2()
                    .py_2()
                    .child(self.muted("No saved connections yet.")),
            );
        }

        self.panel_shell("DATABASES IN CHAT", None, cx)
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .child(self.muted("Attach one or more databases to query or compare in this chat. Disconnected profiles connect in the background.")),
            )
            .child(list)
    }

    // ----- Composer -------------------------------------------------------

    fn render_ai_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = self.palette.accent;
        let busy = self.ai.busy;
        let text_empty = self.ai.prompt_input.read(cx).value().trim().is_empty();
        let can_send =
            !busy && (!text_empty || !self.ai.files.is_empty() || !self.ai.images.is_empty());
        let send = div()
            .id("ai-send-btn")
            .control(Role::Button, if busy { "Stop" } else { "Send" })
            .size(zpx(28.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(zpx(14.))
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
                .size(zpx(14.)),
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
            .control(Role::Button, format!("Model {model_label}, change"))
            .aria_expanded(model_open)
            .min_w_0()
            .overflow_hidden()
            .gap_1()
            .items_center()
            .px_1p5()
            .h(zpx(24.))
            .rounded(zpx(12.))
            .cursor_pointer()
            .text_small()
            .text_color(self.c(self.palette.fg1))
            .when(model_open, |el| el.bg(self.selected_bg()))
            .when(!model_open, |el| el.hover(move |s| s.bg(hover)))
            .child(
                Icon::new(LucideIcon::Cpu)
                    .size(zpx(12.))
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
                    .size(zpx(11.))
                    .text_color(self.c(self.palette.fg_muted)),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.ai.menu = if this.ai.menu == Some(Menu::Model) {
                    None
                } else {
                    let search = this.ai_setup.model_search.clone();
                    search.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                        input.focus(window, cx);
                    });
                    Some(Menu::Model)
                };
                cx.notify();
            }));

        let mode = MODES
            .into_iter()
            .find(|(m, ..)| *m == self.ai.mode)
            .unwrap_or(MODES[0]);
        let mode_open = self.ai.menu == Some(Menu::Mode);
        let mode_chip = h_flex()
            .id("ai-mode-chip")
            .control(Role::Button, format!("Mode {}, change", mode.1))
            .aria_expanded(mode_open)
            .flex_shrink_0()
            .gap_1()
            .items_center()
            .px_2()
            .h(zpx(24.))
            .rounded(zpx(12.))
            .cursor_pointer()
            .text_small()
            .text_color(self.c(self.palette.accent))
            .bg(self.ca(self.palette.accent, if mode_open { 0.22 } else { 0.12 }))
            .child(Icon::new(mode.2).size(zpx(12.)))
            .child(mode.1)
            .child(Icon::new(LucideIcon::ChevronDown).size(zpx(11.)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.ai.menu = if this.ai.menu == Some(Menu::Mode) {
                    None
                } else {
                    Some(Menu::Mode)
                };
                cx.notify();
            }));
        let chips = self.render_composer_context(cx);

        let weak = cx.weak_entity();
        let textarea = Textarea::new(&self.ai.prompt_input)
            .aria_label("Message to NexQL Bot")
            .appearance(false)
            .on_paste(move |clip, _window, cx| {
                // Files copied in a file manager and clipboard images attach
                // instead of pasting a path.
                let mut paths = Vec::new();
                let mut images = Vec::new();
                for entry in clip.entries() {
                    match entry {
                        gpui_kit::ClipboardEntry::ExternalPaths(p) => {
                            paths.extend(p.paths().iter().cloned());
                        }
                        gpui_kit::ClipboardEntry::Image(img) => {
                            images.push(img.clone());
                        }
                        gpui_kit::ClipboardEntry::String(_) => {}
                    }
                }
                if paths.is_empty() && images.is_empty() {
                    return false;
                }
                let _ = weak.update(cx, |app, cx| {
                    for img in &images {
                        app.attach_clipboard_image(img, cx);
                    }
                    if !paths.is_empty() {
                        app.attach_paths(&paths, cx);
                    }
                });
                true
            });

        // Privacy, spend and size of the chat, or a message about the last try.
        let footer = self.ai.note.clone().unwrap_or_else(|| {
            let mut parts = vec![
                match self.env.settings.privacy {
                    nexql_state::PrivacyMode::HipaaStrict => "PHI-safe",
                    nexql_state::PrivacyMode::Standard => "Standard privacy",
                }
                .to_string(),
            ];
            let tokens = self.ai.usage.input_tokens + self.ai.usage.output_tokens;
            if tokens > 0 {
                parts.push(format!("{tokens} tokens"));
            }
            if !ai.kind.is_local() {
                parts.push(format!(
                    "${:.2} of ${:.0} this month",
                    self.ai.budget.spent_usd, ai.monthly_budget_usd
                ));
            }
            parts.join(" · ")
        });

        // Non-intrusive switch suggestion pill when the workbench moved to
        // another connection than the one(s) pinned to this chat.
        let active_key = self.ws.key();
        let show_switch_pill = self.ws.profile.is_some()
            && !self.ai.chat_conns.is_empty()
            && !self.ai.chat_conns.contains(&active_key)
            && self.ai.switch_pill_dismissed.as_ref() != Some(&active_key);
        let switch_pill = show_switch_pill.then(|| {
            let target = self.target_name(&active_key);
            let add_key = active_key.clone();
            let dismiss_key = active_key.clone();
            let hover = self.hover_bg();
            h_flex()
                .w_full()
                .px_1()
                .pb_0p5()
                .items_center()
                .justify_center()
                .child(
                    h_flex()
                        .id("ai-switch-pill")
                        .h(zpx(24.))
                        .px_2()
                        .gap_1p5()
                        .items_center()
                        .rounded(zpx(12.))
                        .border_1()
                        .border_color(self.ca(self.palette.accent, 0.35))
                        .bg(self.ca(self.palette.accent, 0.08))
                        .text_small()
                        .text_color(self.c(self.palette.fg1))
                        .child(
                            h_flex()
                                .id("ai-switch-pill-go")
                                .control(Role::Button, format!("Switch chat to {target}"))
                                .gap_1()
                                .items_center()
                                .cursor_pointer()
                                .hover(move |s| s.text_color(gpui_kit::white()))
                                .child(
                                    Icon::new(LucideIcon::ArrowLeftRight)
                                        .size(zpx(11.))
                                        .text_color(self.c(self.palette.accent)),
                                )
                                .child(format!("Switch chat to {target}"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.switch_chat_to_active(cx);
                                })),
                        )
                        .child(
                            div()
                                .id("ai-switch-pill-add")
                                .control(Role::Button, format!("Add {target} to chat"))
                                .px_1()
                                .rounded(zpx(8.))
                                .cursor_pointer()
                                .text_color(self.c(self.palette.accent))
                                .hover(move |s| s.bg(hover))
                                .child("+ Add")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.attach_chat_connection(add_key.clone(), window, cx);
                                })),
                        )
                        .child(
                            self.icon_button_sized(
                                "ai-switch-pill-x",
                                LucideIcon::X,
                                "Dismiss",
                                false,
                                16.,
                                10.,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.ai.switch_pill_dismissed = Some(dismiss_key.clone());
                                    cx.notify();
                                },
                            )),
                        ),
                )
        });

        v_flex()
            .flex_shrink_0()
            .px_2p5()
            .pt_1()
            .pb_2()
            .gap_1()
            .children(switch_pill)
            .child({
                let accent = self.c(self.palette.accent);
                v_flex()
                    .id("ai-composer")
                    .rounded(zpx(18.))
                    .border_1()
                    .border_color(self.c(self.palette.border_strong))
                    .bg(self.c(self.palette.bg1))
                    .shadow_sm()
                    .drag_over::<ExternalPaths>(|s, _, _, _| s.border_color(gpui_kit::blue()))
                    .drag_over::<crate::drag_drop::ExplorerDrag>(move |s, _, _, _| {
                        s.border_color(accent)
                    })
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                        this.attach_paths(paths.paths(), cx);
                    }))
                    .child(chips)
                    .child(div().px_1p5().child(textarea))
                    .child(
                        h_flex()
                            .px_2()
                            .pb_2()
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
                            .child(mode_chip)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .justify_end()
                                    .child(model_chip),
                            )
                            .child(send),
                    )
            })
            .child(
                div()
                    .w_full()
                    .px_2()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_center()
                    .child(self.muted(footer)),
            )
    }

    /// What the next message takes along: attached database(s), the editor's SQL,
    /// `@` references and files.
    fn render_composer_context(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let mut chips = h_flex().flex_wrap().gap_1().px_2p5().pt_2p5();
        let conns = self.effective_chat_conns();
        let pinned = !self.ai.chat_conns.is_empty();
        if conns.is_empty() {
            chips = chips.child(self.context_chip(
                "ai-ctx-connection",
                LucideIcon::Unplug,
                "No connection".into(),
            ));
        } else {
            for (idx, key) in conns.iter().enumerate() {
                let ws = self.workspace_for(key);
                let name = self.target_name(key);
                let env_prod = key
                    .profile
                    .as_deref()
                    .and_then(|p| self.conn_environment(p))
                    .as_deref()
                    == Some("production");
                let chip_id = ("ai-ctx-conn", idx);
                let rm_key = key.clone();
                let retry_key = key.clone();
                let chip = match ws.map(|w| &w.conn) {
                    Some(super::connect::ConnState::Connecting) => h_flex()
                        .id(chip_id)
                        .control(Role::Button, format!("{name}, connecting"))
                        .h(zpx(22.))
                        .max_w(zpx(260.))
                        .px_1p5()
                        .gap_1()
                        .items_center()
                        .rounded(zpx(7.))
                        .bg(self.ca(self.palette.accent, 0.1))
                        .text_small()
                        .text_color(self.c(self.palette.fg1))
                        .child(self.step_spinner())
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(format!("{name} · connecting…")),
                        ),
                    Some(super::connect::ConnState::Live(_)) => {
                        let access = ws.map_or(nexql_policy::AccessMode::Read, |w| w.access_mode);
                        let mode_color = match access {
                            nexql_policy::AccessMode::Read => self.palette.ok,
                            nexql_policy::AccessMode::Write => self.palette.warn,
                            nexql_policy::AccessMode::Admin => self.palette.err,
                        };
                        self.context_chip(chip_id, LucideIcon::Database, name)
                            .when(env_prod, |el| {
                                el.child(self.dot(self.c(self.palette.err), 6.))
                            })
                            .child(
                                div()
                                    .text_label()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(self.c(mode_color))
                                    .child(crate::profiles::mode_label(access)),
                            )
                    }
                    _ => self
                        .context_chip(chip_id, LucideIcon::Unplug, format!("{name} · offline"))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.attach_chat_connection(retry_key.clone(), window, cx);
                        })),
                };
                let show_remove = pinned && conns.len() > 1;
                chips = chips.child(chip.when(show_remove, |el| {
                    el.pr_0p5().child(
                        self.icon_button_sized(
                            ("ai-conn-x", idx),
                            LucideIcon::X,
                            "Remove database from chat",
                            false,
                            18.,
                            10.,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.detach_chat_connection(&rm_key, cx);
                        })),
                    )
                }));
            }
        }
        let db_open = self.ai.menu == Some(Menu::Databases);
        let hover = self.hover_bg();
        chips = chips.child(
            h_flex()
                .id("ai-add-db")
                .control(Role::Button, "Add database to chat")
                .aria_expanded(db_open)
                .h(zpx(22.))
                .px_1p5()
                .gap_0p5()
                .items_center()
                .rounded(zpx(7.))
                .border_1()
                .border_color(self.ca(self.palette.border_strong, 0.7))
                .cursor_pointer()
                .when(db_open, |el| el.bg(self.selected_bg()))
                .when(!db_open, |el| el.hover(move |s| s.bg(hover)))
                .text_small()
                .text_color(self.c(self.palette.fg_muted))
                .child(Icon::new(LucideIcon::Plus).size(zpx(11.)))
                .child("DB")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ai.menu = if this.ai.menu == Some(Menu::Databases) {
                        None
                    } else {
                        Some(Menu::Databases)
                    };
                    cx.notify();
                })),
        );
        let text = self.ai.prompt_input.read(cx).value().to_string();
        let labels: Vec<String> = self.ai.mentions.iter().map(|m| m.label.clone()).collect();
        let named: Vec<String> = nexql_ai::agent::referenced(&text, &labels)
            .into_iter()
            .cloned()
            .collect();
        if let Some(tab) = self.tabs.get(self.active_tab)
            && !self.ai.skip_editor
            && !named.iter().any(|label| label == "editor")
            && !self.editor.read(cx).value().trim().is_empty()
        {
            chips = chips.child(
                self.context_chip("ai-ctx-editor", LucideIcon::FileCode, tab.title.clone())
                    .pr_0p5()
                    .child(
                        self.icon_button_sized(
                            "ai-ctx-editor-x",
                            LucideIcon::X,
                            "Do not send the editor's SQL in this chat",
                            false,
                            18.,
                            10.,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ai.skip_editor = true;
                            cx.notify();
                        })),
                    ),
            );
        }
        for (i, label) in named.into_iter().enumerate() {
            chips = chips.child(self.context_chip(("ai-ctx-at", i), LucideIcon::AtSign, label));
        }
        for (i, f) in self.ai.files.iter().enumerate() {
            chips = chips.child(
                self.context_chip(("ai-ctx-file", i), LucideIcon::Paperclip, f.label.clone())
                    .pr_0p5()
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
        for (i, img) in self.ai.images.iter().enumerate() {
            chips = chips.child(
                self.context_chip(("ai-ctx-img", i), LucideIcon::Sparkles, img.label.clone())
                    .pr_0p5()
                    .child(
                        self.icon_button_sized(
                            ("ai-img-x", i),
                            LucideIcon::X,
                            "Remove image",
                            false,
                            18.,
                            10.,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_chat_image(i, cx))),
                    ),
            );
        }
        chips
    }
}

/// The provider's name without the qualifier, for the narrow header chip.
fn short_provider_label(kind: AiProviderKind) -> &'static str {
    let label = kind.short_label();
    label.split(" (").next().unwrap_or(label)
}
