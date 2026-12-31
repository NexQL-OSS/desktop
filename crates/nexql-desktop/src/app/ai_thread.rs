//! The conversation with NexQL Bot: messages, the steps it took, and cards
//! for results, plans and approvals. `ai_view.rs` has the frame around it.

use crate::access::{Control as _, FollowsFocus as _, Role};
use crate::kit::zpx;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, ClipboardItem, Div, ElementId, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, Window, div, linear_color_stop, linear_gradient, prelude::FluentBuilder as _,
    relative,
};
use nexql_ai::agent::{AgentMode, Decision, SuggestedAction, strip_actions_for_display};
use nexql_planner::ApprovalCard;

use super::ai_chat::{ChatItem, ResultPreview, THOUGHT, ToolStatus, truncate_chars};
use super::chat_links::{self, LinkIndex, OBJECT_LINK, ObjectRef, link_key};
use super::chat_sql::{excerpt, is_sql, sql_text};
use super::conn_workspace::WorkspaceKey;
use super::ui::{Btn, RADIUS, TextScale as _};
use super::{Context, NexqlDesktopApp, RailSection, ResultTab};
use crate::kit::{RIBBON, TextBlock, reduce_motion, split_fenced_blocks};

/// A row of the thread: one message, or the steps between two messages.
#[derive(Debug, PartialEq, Eq)]
enum Block {
    Item(usize),
    Steps(Range<usize>),
}

/// Steps in a row fold together. One that waits for an answer stands alone,
/// so it cannot be folded away.
fn blocks(items: &[ChatItem]) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let step = match item {
            ChatItem::Tool { status, .. } => *status != ToolStatus::Waiting,
            ChatItem::Reasoning { .. } => true,
            _ => false,
        };
        match out.last_mut() {
            Some(Block::Steps(range)) if step => range.end = i + 1,
            _ if step => out.push(Block::Steps(i..i + 1)),
            _ => out.push(Block::Item(i)),
        }
    }
    out
}

/// "0.4s", "12s", "2m 05s".
fn took(ms: u64) -> String {
    match ms {
        0..=9_949 => format!("{:.1}s", ms as f64 / 1000.),
        9_950..=59_999 => format!("{}s", ms / 1000),
        _ => format!("{}m {:02}s", ms / 60_000, ms / 1000 % 60),
    }
}

/// What a tool does, in words: while it runs and once it has.
fn tool_words(name: &str, running: bool) -> String {
    let bare = name.rsplit("__").next().unwrap_or(name);
    // Agent CLIs see the window's commands under this prefix.
    let bare = match bare.strip_prefix("app_") {
        Some("state" | "list_actions" | "navigate" | "action") | None => bare,
        Some(command) => command,
    };
    let (now, done) = match bare {
        "run_select" | "run_readonly_sql" | "run_sql" | "execute_sql" => {
            ("Running a query", "Ran a query")
        }
        "explain_query" => ("Reading the plan", "Read the plan"),
        "search_all_databases" | "inspect_or_search" => {
            ("Searching the schema", "Searched the schema")
        }
        "describe_object" | "get_ddl" => ("Reading a definition", "Read a definition"),
        "get_join_path" => ("Finding a join", "Found a join"),
        "orient" => ("Looking around", "Looked around"),
        "sample_values" => ("Sampling values", "Sampled values"),
        "refresh_index" => ("Indexing the schema", "Indexed the schema"),
        "open_connection_form" => ("Opening the connection form", "Opened the connection form"),
        "edit_connection_form" => ("Opening a connection", "Opened a connection"),
        "open_ddl_dialog" => ("Opening a dialog", "Opened a dialog"),
        "open_settings_page" => ("Opening Settings", "Opened Settings"),
        "editor_set_sql" => ("Writing SQL", "Wrote SQL"),
        "editor_get_sql" => ("Reading the editor", "Read the editor"),
        "app_state" | "app_list_actions" => ("Checking the window", "Checked the window"),
        other => {
            let mut words = other.replace('_', " ");
            if let Some(first) = words.get(..1).map(str::to_uppercase) {
                words.replace_range(..1, &first);
            }
            return words;
        }
    };
    if running { now } else { done }.to_string()
}

/// Whether SQL can destroy data. Only used to colour the card: whether it may
/// run is decided elsewhere.
fn looks_destructive(sql: &str) -> bool {
    sql.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|word| {
            ["DROP", "TRUNCATE", "DELETE"]
                .iter()
                .any(|bad| word.eq_ignore_ascii_case(bad))
        })
}

fn is_plan(preview: &ResultPreview) -> bool {
    matches!(preview.columns.as_slice(), [one] if one.eq_ignore_ascii_case("query plan"))
}

impl NexqlDesktopApp {
    /// The bot's face: its icon on the NexQL colours.
    pub(super) fn bot_avatar(&self, size: f32) -> Div {
        let high_contrast = self.palette.kind.is_high_contrast();
        div()
            .size(zpx(size))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(zpx(size * 0.36))
            .when(high_contrast, |el| el.bg(self.c(self.palette.accent)))
            .when(!high_contrast, |el| {
                el.bg(linear_gradient(
                    135.,
                    linear_color_stop(self.c(RIBBON[0]), 0.),
                    linear_color_stop(self.c(RIBBON[2]), 1.),
                ))
            })
            .child(
                Icon::new(LucideIcon::Bot)
                    .size(zpx(size * 0.6))
                    .text_color(if high_contrast {
                        self.c(self.palette.accent_fg)
                    } else {
                        gpui_kit::white()
                    }),
            )
    }

    pub(super) fn step_spinner(&self) -> AnyElement {
        if reduce_motion() {
            return Icon::new(LucideIcon::LoaderCircle)
                .size(zpx(13.))
                .text_color(self.c(self.palette.accent))
                .into_any_element();
        }
        Spinner::new()
            .with_size(zpx(13.))
            .color(self.c(self.palette.accent))
            .into_any_element()
    }

    /// Names in the schema of `conn`, indexed once per schema. It is kept
    /// after the connection closes, so its answers stay linked.
    pub(super) fn link_index(&self, conn: &WorkspaceKey) -> Option<Rc<LinkIndex>> {
        let mut cached = self.ai.links.borrow_mut();
        let open = self.workspaces().find(|ws| ws.key() == *conn);
        if let Some(ws) = open {
            let schema = ws.schema_index.borrow();
            if !schema.objects.is_empty() {
                let key = link_key(&schema.objects, &schema.columns, &ws.parts, &ws.names);
                if cached.get(conn).is_none_or(|(have, _)| *have != key) {
                    let index = Rc::new(LinkIndex::new(
                        &schema.objects,
                        &schema.columns,
                        &ws.parts,
                        &ws.names,
                    ));
                    cached.insert(conn.clone(), (key, index));
                }
            }
        }
        cached.get(conn).map(|(_, index)| Rc::clone(index))
    }

    /// Writes down what each answer names, so a chat read back later is
    /// linked before its connection is open.
    pub(super) fn note_chat_links(&mut self) {
        for idx in 0..self.ai.items.len() {
            let ChatItem::Assistant {
                text,
                conn: Some(conn),
                links,
                streaming: false,
                ..
            } = &self.ai.items[idx]
            else {
                continue;
            };
            if !links.is_empty() {
                continue;
            }
            let Some(index) = self.link_index(conn) else {
                continue;
            };
            let found: Vec<_> = split_fenced_blocks(text)
                .iter()
                .filter_map(|block| match block {
                    TextBlock::Prose(prose) => Some(index.targets(prose)),
                    TextBlock::Code { .. } => None,
                })
                .flatten()
                .collect();
            if let ChatItem::Assistant { links, .. } = &mut self.ai.items[idx] {
                *links = found;
            }
        }
    }

    /// A link in an answer: an object is revealed on the connection the
    /// answer came from, a web page opens in the browser. Nothing else is
    /// followed, since the model writes these.
    pub(super) fn open_chat_link(
        &mut self,
        conn: Option<&WorkspaceKey>,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if url.starts_with(OBJECT_LINK) {
            if let Some(target) = ObjectRef::parse(url) {
                self.reveal_from_chat(conn, target, true, window, cx);
            }
        } else if url.starts_with("https://") || url.starts_with("http://") {
            cx.open_url(url);
        }
    }

    /// The object a reference like `public.orders` names on `conn`.
    fn referenced_object(&self, conn: Option<&WorkspaceKey>, label: &str) -> Option<ObjectRef> {
        if !label.contains('.') || label.starts_with("query:") {
            return None;
        }
        ObjectRef::parse(&self.link_index(conn?)?.target(label)?)
    }

    /// A chip for something that went along with a message. It opens what it
    /// names, when the window can show that.
    fn reference_chip(
        &self,
        id: ElementId,
        label: &str,
        conn: Option<&WorkspaceKey>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let object = self.referenced_object(conn, label);
        let conn = conn.cloned();
        let saved = label.strip_prefix("query:").and_then(|title| {
            self.saved_queries
                .iter()
                .find(|q| q.title.replace(' ', "_") == title)
                .map(|q| q.id.clone())
        });
        let (icon, opens) = match label {
            _ if object.is_some() => (LucideIcon::Table, true),
            _ if saved.is_some() => (LucideIcon::Bookmark, true),
            "editor" => (LucideIcon::FileCode, true),
            "plan" => (LucideIcon::ChartColumn, true),
            "error" => (LucideIcon::CircleX, true),
            _ => (LucideIcon::Paperclip, false),
        };
        let hover = self.ca(self.palette.accent, 0.2);
        let name = label.to_string();
        self.context_chip(id, icon, label.to_string())
            .when(opens, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(object) = object.clone() {
                            this.reveal_from_chat(conn.as_ref(), object, true, window, cx);
                            return;
                        }
                        this.active_rail = RailSection::Sql;
                        if let Some(id) = &saved {
                            this.open_saved_query(id, window, cx);
                        }
                        match name.as_str() {
                            "plan" => this.show_result_tab(ResultTab::Explain),
                            "error" => this.show_result_tab(ResultTab::Messages),
                            _ => {}
                        }
                        cx.notify();
                    }))
            })
            .into_any_element()
    }

    /// The pill used for references in messages and context in the composer.
    pub(super) fn context_chip(
        &self,
        id: impl Into<ElementId>,
        icon: LucideIcon,
        label: String,
    ) -> gpui_kit::Stateful<Div> {
        h_flex()
            .id(id.into())
            .control(Role::Button, label.clone())
            .h(zpx(22.))
            .max_w(zpx(220.))
            .px_1p5()
            .gap_1()
            .items_center()
            .rounded(zpx(7.))
            .bg(self.ca(self.palette.accent, 0.1))
            .text_small()
            .text_color(self.c(self.palette.fg1))
            .child(
                Icon::new(icon)
                    .size(zpx(12.))
                    .text_color(self.c(self.palette.accent)),
            )
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label),
            )
    }

    pub(super) fn render_ai_thread(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut thread = v_flex().px_3p5().pt_3().pb_5().gap_4();
        for block in blocks(&self.ai.items) {
            let (idx, row) = match block {
                Block::Steps(range) => (range.start, self.render_steps(range, cx)),
                Block::Item(idx) => (idx, self.render_item(idx, cx)),
            };
            thread = thread.child(crate::kit::enter(
                div().w_full().child(row),
                ("ai-row", idx),
                0,
            ));
        }
        if self.ai.busy && self.waiting_for_model() {
            thread = thread.child(self.render_thinking());
        }
        if let Some(card) = &self.ai.pending_approval {
            thread = thread.child(self.render_ai_approval(card, cx));
        }
        thread
    }

    /// Nothing on screen moves yet, though the turn is running.
    fn waiting_for_model(&self) -> bool {
        !self.ai.items.iter().any(|item| {
            matches!(
                item,
                ChatItem::Tool {
                    status: ToolStatus::Running | ToolStatus::Waiting,
                    ..
                } | ChatItem::Reasoning {
                    streaming: true,
                    ..
                } | ChatItem::Assistant {
                    streaming: true,
                    ..
                }
            )
        })
    }

    fn render_item(&self, idx: usize, cx: &mut Context<Self>) -> AnyElement {
        match &self.ai.items[idx] {
            ChatItem::User { text, refs, conn } => {
                self.render_user(idx, text, refs, conn.as_ref(), cx)
            }
            ChatItem::Assistant {
                text,
                streaming,
                meta,
                candidate_index,
                conn,
                links,
                actions,
            } => self.render_answer(
                idx,
                text,
                *streaming,
                meta.as_deref(),
                candidate_index.clone(),
                (conn.as_ref(), links, actions),
                cx,
            ),
            // Only a step that waits for an answer gets here.
            ChatItem::Tool { .. } => self.render_tool_approval(idx, cx),
            ChatItem::Reasoning { .. } => div().into_any_element(),
            ChatItem::Notice(text) => h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .child(self.hairline())
                .child(
                    div()
                        .max_w(relative(0.8))
                        .text_center()
                        .child(self.muted(text.clone())),
                )
                .child(self.hairline())
                .into_any_element(),
            ChatItem::Error { text } => self.render_error(idx, text, cx),
        }
    }

    fn hairline(&self) -> Div {
        div()
            .flex_1()
            .min_w(zpx(12.))
            .h(zpx(1.))
            .bg(self.ca(self.palette.fg0, 0.08))
    }

    /// Three dots that take turns, and how long it has been.
    fn render_thinking(&self) -> impl IntoElement {
        let dot = |i: usize| {
            let el = div()
                .size(zpx(6.))
                .rounded(zpx(3.))
                .bg(self.c(self.palette.accent));
            if reduce_motion() {
                return el.opacity(0.6).into_any_element();
            }
            el.with_animation(
                ("ai-dot", i),
                Animation::new(Duration::from_millis(1200))
                    .repeat()
                    .with_max_fps(30.),
                move |el, t| {
                    let wave = (t - i as f32 * 0.16).rem_euclid(1.);
                    let up = (1. - wave / 0.5).max(0.) * (wave / 0.5).min(1.) * 4.;
                    el.opacity(0.35 + 0.65 * up.min(1.))
                },
            )
            .into_any_element()
        };
        let elapsed = self
            .ai
            .turn_started
            .map(|at| at.elapsed().as_millis() as u64)
            .filter(|ms| *ms >= 2000);
        h_flex()
            .gap_2()
            .items_center()
            .child(self.bot_avatar(20.))
            .child(h_flex().gap_1().children((0..3).map(dot)))
            .children(elapsed.map(|ms| self.muted(took(ms))))
    }

    fn render_user(
        &self,
        idx: usize,
        text: &str,
        refs: &[String],
        conn: Option<&WorkspaceKey>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group = gpui_kit::SharedString::from(format!("ai-user-{idx}"));
        let copy = text.to_string();
        let last = self
            .ai
            .items
            .iter()
            .rposition(|i| matches!(i, ChatItem::User { .. }))
            == Some(idx);
        v_flex()
            .group(group.clone())
            .w_full()
            .items_end()
            .gap_1()
            .child(
                div()
                    .max_w(relative(0.88))
                    .px_3()
                    .py_2()
                    .rounded(zpx(16.))
                    .bg(self.ca(self.palette.accent, 0.14))
                    .text_ui()
                    .text_color(self.c(self.palette.fg0))
                    .child(text.to_string()),
            )
            .when(!refs.is_empty(), |el| {
                el.child(
                    h_flex()
                        .max_w(relative(0.88))
                        .flex_wrap()
                        .justify_end()
                        .gap_1()
                        .children(refs.iter().enumerate().map(|(i, label)| {
                            self.reference_chip(("ai-ref", idx * 100 + i).into(), label, conn, cx)
                        })),
                )
            })
            .child(
                h_flex()
                    .h(zpx(22.))
                    // Uses the space between messages.
                    .mb(zpx(-18.))
                    .opacity(0.)
                    .group_hover(group, |s| s.opacity(1.))
                    .child(
                        self.small_button(("ai-user-copy", idx), LucideIcon::Copy, "Copy")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            })),
                    )
                    .when(last && !self.ai.busy, |el| {
                        el.child(
                            self.small_button(
                                ("ai-user-edit", idx),
                                LucideIcon::Pencil,
                                "Edit and ask again",
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.rewind_chat(window, cx);
                                    this.ai
                                        .prompt_input
                                        .update(cx, |input, cx| input.focus(window, cx));
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            )
            .into_any_element()
    }

    fn small_button(
        &self,
        id: impl Into<ElementId>,
        icon: LucideIcon,
        tip: &'static str,
    ) -> gpui_kit::Stateful<Div> {
        self.icon_button_sized(id, icon, tip, false, 22., 13.)
    }

    fn render_error(&self, idx: usize, text: &str, cx: &mut Context<Self>) -> AnyElement {
        let lower = text.to_lowercase();
        let setup_hint =
            lower.contains("key") || lower.contains("configured") || lower.contains("401");
        let hypopg_missing = lower.contains("hypopg")
            && (lower.contains("not installed") || lower.contains("create extension hypopg"));
        h_flex()
            .px_3()
            .py_2p5()
            .gap_2()
            .items_start()
            .rounded(zpx(12.))
            .bg(self.ca(self.palette.err, 0.08))
            .child(
                div().pt(zpx(1.)).child(
                    Icon::new(LucideIcon::CircleX)
                        .size(zpx(14.))
                        .text_color(self.c(self.palette.err)),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .child(div().text_small().child(text.to_string()))
                    .when(setup_hint || hypopg_missing, |el| {
                        el.child(
                            h_flex()
                                .gap_1p5()
                                .flex_wrap()
                                .when(hypopg_missing, |row| {
                                    row.child(
                                        self.icon_label_button(
                                            ("ai-err-hypopg", idx),
                                            LucideIcon::Wrench,
                                            "Install hypopg with Agent",
                                            if self.ai.busy {
                                                Btn::Disabled
                                            } else {
                                                Btn::Normal
                                            },
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if !this.ai.busy {
                                                this.set_ai_mode(AgentMode::Agent, cx);
                                                this.send_ai_prompt(
                                                    "Install the `hypopg` extension on the active database (`CREATE EXTENSION IF NOT EXISTS hypopg;`) and confirm it is ready for hypothetical index testing.".into(),
                                                    cx,
                                                );
                                            }
                                        })),
                                    )
                                })
                                .when(setup_hint, |row| {
                                    row.child(
                                        self.button(
                                            ("ai-err-setup", idx),
                                            "Open bot settings",
                                            Btn::Normal,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.host_open_ai_settings(cx)
                                        })),
                                    )
                                }),
                        )
                    }),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_answer(
        &self,
        idx: usize,
        text: &str,
        streaming: bool,
        meta: Option<&str>,
        candidate_index: Option<String>,
        (conn, links, actions): (
            Option<&WorkspaceKey>,
            &[(String, String)],
            &[SuggestedAction],
        ),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Without a connection there is nothing a name could safely open.
        let index = conn
            .filter(|_| links.is_empty())
            .and_then(|c| self.link_index(c));
        let display_text = if streaming {
            strip_actions_for_display(text)
        } else {
            text
        };
        let parts = split_fenced_blocks(display_text);
        let is_last_assistant = self
            .ai
            .items
            .iter()
            .rposition(|i| matches!(i, ChatItem::Assistant { .. }))
            == Some(idx);
        let last = parts.len().saturating_sub(1);
        let mut body = v_flex().gap_2p5();
        for (part, block) in parts.into_iter().enumerate() {
            let id = idx * 1000 + part;
            let cursor = streaming && part == last;
            body = body.child(match block {
                TextBlock::Prose(prose) if prose.trim().is_empty() => div().into_any_element(),
                TextBlock::Prose(prose) => {
                    let prose = prose.trim();
                    let mut prose = match &index {
                        Some(index) => chat_links::link(prose, &index.targets(prose)),
                        None => chat_links::link(prose, links),
                    };
                    if cursor {
                        prose.push_str(" ▍");
                    }
                    let weak = cx.weak_entity();
                    let conn = conn.cloned();
                    div()
                        .text_ui()
                        .line_height(relative(1.55))
                        .text_color(self.c(self.palette.fg0))
                        .child(
                            TextView::markdown(("ai-md", id), prose)
                                .selectable(true)
                                .on_link_click(move |url, _, window, cx| {
                                    let url = url.to_string();
                                    let _ = weak.update(cx, |app, cx| {
                                        app.open_chat_link(conn.as_ref(), &url, window, cx);
                                    });
                                }),
                        )
                        .into_any_element()
                }
                TextBlock::Code { lang, body } if lang == "viz" => {
                    self.render_viz(id, &body, streaming, cx)
                }
                TextBlock::Code { lang, body } => {
                    self.render_ai_code_block(id, lang, body, cursor, cx)
                }
            });
        }
        let group = gpui_kit::SharedString::from(format!("ai-answer-{idx}"));
        let copy = text.to_string();
        h_flex()
            .group(group.clone())
            .w_full()
            .gap_2()
            .items_start()
            .child(self.bot_avatar(20.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(body)
                    .when_some(candidate_index, |el, ddl| {
                        el.child(
                            h_flex().child(
                                self.icon_label_button(
                                    ("ai-hypo", idx),
                                    LucideIcon::FlaskConical,
                                    "Test with hypopg",
                                    Btn::Normal,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.run_hypopg_what_if(ddl.clone(), cx);
                                    },
                                )),
                            ),
                        )
                    })
                    .when(
                        !streaming && !self.ai.busy && is_last_assistant && !actions.is_empty(),
                        |el| {
                            let hover = self.ca(self.palette.accent, 0.16);
                            el.child(h_flex().flex_wrap().gap_1p5().pt_0p5().children(
                                actions.iter().enumerate().map(|(a_idx, action)| {
                                    let prompt = action.prompt.clone();
                                    h_flex()
                                        .id(("ai-followup", idx * 100 + a_idx))
                                        .control(Role::Button, action.label.clone())
                                        .h(zpx(24.))
                                        .px_2()
                                        .gap_1()
                                        .items_center()
                                        .rounded(zpx(12.))
                                        .border_1()
                                        .border_color(self.ca(self.palette.accent, 0.3))
                                        .bg(self.ca(self.palette.accent, 0.06))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover))
                                        .text_small()
                                        .text_color(self.c(self.palette.fg1))
                                        .child(
                                            Icon::new(LucideIcon::CornerDownRight)
                                                .size(zpx(11.))
                                                .text_color(self.c(self.palette.accent)),
                                        )
                                        .child(action.label.clone())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.send_ai_prompt(prompt.clone(), cx);
                                        }))
                                }),
                            ))
                        },
                    )
                    .when(!streaming, |el| {
                        el.child(
                            h_flex()
                                .h(zpx(22.))
                                .gap_1()
                                .items_center()
                                .opacity(0.)
                                .group_hover(group, |s| s.opacity(1.))
                                .child(
                                    self.small_button(
                                        ("ai-answer-copy", idx),
                                        LucideIcon::Copy,
                                        "Copy answer",
                                    )
                                    .on_click(cx.listener(
                                        move |_, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy.clone(),
                                            ));
                                        },
                                    )),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(self.muted(meta.unwrap_or_default().to_string())),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }

    // ----- Steps --------------------------------------------------------------

    /// What the bot did between two messages: one line that opens to show
    /// each step. It is open while a step runs, and folds when all are done.
    fn render_steps(&self, range: Range<usize>, cx: &mut Context<Self>) -> AnyElement {
        let start = range.start;
        let items = &self.ai.items[range.clone()];
        let (mut tools, mut failed, mut total, mut running) = (0, 0, 0, false);
        let mut current = String::new();
        for item in items {
            match item {
                ChatItem::Tool {
                    call_id,
                    name,
                    status,
                    ms,
                    ..
                } => {
                    tools += 1;
                    total += ms.or_else(|| self.step_elapsed(call_id)).unwrap_or(0);
                    failed += usize::from(*status == ToolStatus::Failed);
                    let busy = *status == ToolStatus::Running;
                    if busy || !running {
                        current = tool_words(name, busy);
                    }
                    running |= busy;
                }
                ChatItem::Reasoning { streaming, ms, .. } => {
                    total += ms.or_else(|| self.step_elapsed(THOUGHT)).unwrap_or(0);
                    running |= *streaming;
                    if *streaming {
                        current = "Thinking".into();
                    }
                }
                _ => {}
            }
        }
        let title = match tools {
            _ if running => format!("{current}…"),
            0 => "Thought about it".into(),
            1 => current,
            n => format!("Took {n} steps"),
        };
        // Each side of the default is remembered by itself, so a group that
        // was folded by hand stays folded when its steps finish.
        let (open_key, shut_key) = (format!("open:{start}"), format!("shut:{start}"));
        let open = if self.ai.expanded.contains(&open_key) {
            true
        } else {
            running && !self.ai.expanded.contains(&shut_key)
        };
        let hover = self.hover_bg();
        let header = h_flex()
            .id(("ai-steps", start))
            .control(Role::Button, title.clone())
            .aria_expanded(open)
            .w_full()
            .h(zpx(28.))
            .gap_2()
            .items_center()
            .cursor_pointer()
            .child(
                div()
                    .w(zpx(20.))
                    .flex()
                    .flex_shrink_0()
                    .justify_center()
                    .child(if running {
                        self.step_spinner()
                    } else {
                        Icon::new(if tools == 0 {
                            LucideIcon::Brain
                        } else {
                            LucideIcon::ListChecks
                        })
                        .size(zpx(14.))
                        .text_color(self.c(self.palette.fg_muted))
                        .into_any_element()
                    }),
            )
            .child(
                h_flex()
                    .min_w_0()
                    .px_1p5()
                    .h(zpx(24.))
                    .gap_1p5()
                    .items_center()
                    .rounded(zpx(RADIUS))
                    .hover(move |s| s.bg(hover))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_ui()
                            .text_color(self.c(self.palette.fg1))
                            .child(title),
                    )
                    .when(total > 0, |el| el.child(self.muted(took(total))))
                    .when(failed > 0, |el| {
                        el.child(
                            self.kit()
                                .chip(format!("{failed} failed"), self.palette.err),
                        )
                    })
                    .child(
                        Icon::new(if open {
                            LucideIcon::ChevronDown
                        } else {
                            LucideIcon::ChevronRight
                        })
                        .size(zpx(12.))
                        .text_color(self.c(self.palette.fg_muted)),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let (add, drop) = if open {
                    (&shut_key, &open_key)
                } else {
                    (&open_key, &shut_key)
                };
                this.ai.expanded.remove(drop);
                this.ai.expanded.insert(add.clone());
                cx.notify();
            }));

        // A fixed height under the title, so the title stays at hand to fold
        // the steps away. A running group follows its newest step until the
        // reader scrolls up.
        let follow = running.then(|| self.ai.steps_scroll.clone());
        if let Some(scroll) = &follow
            && scroll.max_offset().y + scroll.offset().y < zpx(24.)
        {
            scroll.scroll_to_bottom();
        }
        let steps = open.then(|| {
            v_flex()
                .id(("ai-steps-body", start))
                .max_h(zpx(320.))
                .overflow_y_scroll()
                .when_some(follow.as_ref(), |el, scroll| {
                    el.track_scroll(scroll).follows_focus(scroll)
                })
                .ml(zpx(9.5))
                .pl_3()
                .border_l_1()
                .border_color(self.ca(self.palette.fg0, 0.12))
                .gap_0p5()
                .children(range.clone().map(|i| self.render_step(i, cx)))
        });
        // The last result and the last plan stay in view when folded.
        let (mut result, mut plan) = (None, None);
        if !running {
            for item in items {
                if let ChatItem::Tool {
                    call_id,
                    sql: Some(sql),
                    status: ToolStatus::Done,
                    ..
                } = item
                    && let Some(preview) = self.ai.previews.get(call_id)
                {
                    let slot = if is_plan(preview) {
                        &mut plan
                    } else {
                        &mut result
                    };
                    *slot = Some((preview, sql.as_str()));
                }
            }
        }
        v_flex()
            .w_full()
            .gap_1()
            .child(header)
            .children(steps)
            .children(plan.map(|(p, sql)| self.render_plan_card(start, p, sql, cx)))
            .children(result.map(|(p, sql)| self.render_result_card(start, p, sql, cx)))
            .into_any_element()
    }

    /// One step: a line that opens for its arguments and output.
    fn render_step(&self, idx: usize, cx: &mut Context<Self>) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let key = format!("step:{idx}");
        let open = self.ai.expanded.contains(&key);
        let (icon, color, title, gist, ms, running, target) = match &self.ai.items[idx] {
            ChatItem::Tool {
                call_id,
                name,
                summary,
                status,
                ms,
                target,
                ..
            } => {
                let running = *status == ToolStatus::Running;
                let (icon, color) = match status {
                    ToolStatus::Failed => (LucideIcon::CircleX, self.palette.err),
                    _ => (LucideIcon::Check, self.palette.ok),
                };
                (
                    icon,
                    color,
                    tool_words(name, running),
                    summary.clone(),
                    ms.or_else(|| self.step_elapsed(call_id)),
                    running,
                    target.clone(),
                )
            }
            ChatItem::Reasoning {
                text,
                streaming,
                ms,
            } => (
                LucideIcon::Brain,
                self.palette.fg_muted,
                if *streaming { "Thinking" } else { "Thought" }.to_string(),
                // The newest words while it thinks, the first ones after.
                if *streaming {
                    let words = text.split_whitespace().collect::<Vec<_>>();
                    words[words.len().saturating_sub(14)..].join(" ")
                } else {
                    truncate_chars(&text.split_whitespace().collect::<Vec<_>>().join(" "), 110)
                },
                ms.or_else(|| self.step_elapsed(THOUGHT)),
                *streaming,
                None,
            ),
            _ => return div().into_any_element(),
        };
        let multi_chat = self.effective_chat_conns().len() > 1;
        let hover = self.hover_bg();
        let row = h_flex()
            .id(("ai-step", idx))
            .control(Role::Button, format!("{title}, {gist}"))
            .w_full()
            .h(zpx(26.))
            .px_1p5()
            .gap_1p5()
            .items_center()
            .rounded(zpx(RADIUS))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(if running {
                self.step_spinner()
            } else {
                Icon::new(icon)
                    .size(zpx(13.))
                    .text_color(self.c(color))
                    .into_any_element()
            })
            .child(
                div()
                    .flex_shrink_0()
                    .text_small()
                    .text_color(self.c(self.palette.fg1))
                    .child(title),
            )
            .when(multi_chat, |el| {
                el.when_some(target, |el, t| {
                    let is_prod = t.to_lowercase().contains("prod");
                    el.child(self.kit().chip(
                        t,
                        if is_prod {
                            self.palette.err
                        } else {
                            self.palette.accent
                        },
                    ))
                })
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(self.muted(gist)),
            )
            .children(ms.map(|ms| self.muted(took(ms)).flex_shrink_0()))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.ai.expanded.remove(&key) {
                    this.ai.expanded.insert(key.clone());
                }
                cx.notify();
            }));
        let block = |text: AnyElement| {
            div()
                .px_2()
                .py_1p5()
                .rounded(zpx(RADIUS))
                .bg(self.ca(self.palette.fg0, 0.04))
                .text_small()
                .font_family(mono.clone())
                .child(text)
        };
        let detail = open.then(|| match &self.ai.items[idx] {
            ChatItem::Tool {
                name,
                input,
                sql,
                output,
                ..
            } => v_flex()
                .px_1p5()
                .pb_2()
                .gap_1()
                .child(self.muted(name.clone()))
                .child(block(match sql {
                    Some(sql) => sql_text(&truncate_chars(sql, 1500), "", cx).into_any_element(),
                    None => truncate_chars(input, 1500).into_any_element(),
                }))
                .when(!output.is_empty(), |el| {
                    el.child(self.muted("Result"))
                        .child(block(truncate_chars(output, 1500).into_any_element()))
                }),
            ChatItem::Reasoning { text, .. } => v_flex().px_1p5().pb_2().child(
                div()
                    .text_small()
                    .line_height(relative(1.5))
                    .text_color(self.c(self.palette.fg_muted))
                    .child(text.trim().to_string()),
            ),
            _ => v_flex(),
        });
        v_flex()
            .w_full()
            .child(row)
            .children(detail)
            .into_any_element()
    }

    // ----- Cards --------------------------------------------------------------

    fn chat_card(&self, icon: LucideIcon, color: u32, title: String, side: Option<String>) -> Div {
        v_flex()
            .w_full()
            .rounded(zpx(12.))
            .border_1()
            .border_color(self.ca(self.palette.fg0, 0.1))
            .bg(self.ca(self.palette.fg0, 0.025))
            .overflow_hidden()
            .child(
                h_flex()
                    .px_3()
                    .h(zpx(34.))
                    .gap_2()
                    .items_center()
                    .child(Icon::new(icon).size(zpx(14.)).text_color(self.c(color)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_ui()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .children(side.map(|side| self.muted(side))),
            )
    }

    /// The start of the SQL behind a result or a plan.
    fn card_sql(&self, sql: &str, cx: &Context<Self>) -> Div {
        div()
            .px_3()
            .py_1p5()
            .border_t_1()
            .border_color(self.ca(self.palette.fg0, 0.07))
            .text_small()
            .line_height(relative(1.5))
            .font_family(cx.theme().mono_font_family.clone())
            .child(sql_text(&excerpt(sql, 6, 400), "", cx))
    }

    /// Copy and Open in editor, for the SQL behind a card.
    fn sql_buttons(&self, id: usize, sql: &str, cx: &mut Context<Self>) -> Div {
        let (copy, open) = (sql.to_string(), sql.to_string());
        h_flex()
            .px_2()
            .py_1p5()
            .gap_1()
            .child(
                self.icon_label_button(
                    ("ai-card-open", id),
                    LucideIcon::SquareArrowOutUpRight,
                    "Open in editor",
                    Btn::Ghost,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.active_rail = RailSection::Sql;
                    this.open_tab(None, open.clone(), window, cx);
                })),
            )
            .child(
                self.icon_label_button(
                    ("ai-card-copy", id),
                    LucideIcon::Copy,
                    "Copy SQL",
                    Btn::Ghost,
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                })),
            )
    }

    fn render_result_card(
        &self,
        id: usize,
        preview: &ResultPreview,
        sql: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const COLUMNS: usize = 4;
        const ROWS: usize = 4;
        let mono = cx.theme().mono_font_family.clone();
        let plural = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
        let line = |cells: Vec<String>, head: bool| {
            h_flex()
                .px_3()
                .h(zpx(24.))
                .gap_3()
                .items_center()
                .border_t_1()
                .border_color(self.ca(self.palette.fg0, 0.07))
                .text_small()
                .when(head, |el| el.text_color(self.c(self.palette.fg_muted)))
                .when(!head, |el| el.font_family(mono.clone()))
                .children(cells.into_iter().take(COLUMNS).map(|cell| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(cell)
                }))
        };
        let rows = preview.rows.iter().take(ROWS).cloned();
        let more = preview.total.saturating_sub(preview.rows.len().min(ROWS));
        let hidden = preview.columns.len().saturating_sub(COLUMNS);
        let mut left_out = Vec::new();
        if more > 0 {
            left_out.push(plural(more, "more row"));
        }
        if hidden > 0 {
            left_out.push(plural(hidden, "more column"));
        }
        self.chat_card(
            LucideIcon::Table,
            self.palette.accent,
            "Result".into(),
            Some(plural(preview.total, "row")),
        )
        .child(self.card_sql(sql, cx))
        .child(line(preview.columns.clone(), true))
        .children(rows.map(|row| line(row, false)))
        .when(!left_out.is_empty(), |el| {
            el.child(
                div()
                    .px_3()
                    .pt_1()
                    .child(self.muted(format!("and {}", left_out.join(", ")))),
            )
        })
        .child(self.sql_buttons(id * 2, sql, cx))
        .into_any_element()
    }

    fn render_plan_card(
        &self,
        id: usize,
        preview: &ResultPreview,
        sql: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let more = preview.total.saturating_sub(preview.rows.len());
        self.chat_card(
            LucideIcon::ChartColumn,
            self.palette.accent,
            "Query plan".into(),
            (more > 0).then(|| format!("first {} lines", preview.rows.len())),
        )
        .child(self.card_sql(sql, cx))
        .child(
            v_flex()
                .id(("ai-plan", id))
                .px_3()
                .py_1p5()
                .border_t_1()
                .border_color(self.ca(self.palette.fg0, 0.07))
                .overflow_x_scroll()
                .text_small()
                .font_family(mono)
                .children(preview.rows.iter().map(|row| {
                    div()
                        .whitespace_nowrap()
                        .child(row.first().cloned().unwrap_or_default())
                })),
        )
        .child(self.sql_buttons(id * 2 + 1, sql, cx))
        .into_any_element()
    }

    /// A fenced block from a reply, with Copy and Open in editor.
    fn render_ai_code_block(
        &self,
        id: usize,
        lang: String,
        text: String,
        streaming: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let tail = if streaming { "▍" } else { "" };
        let code = if is_sql(&lang) {
            sql_text(&text, tail, cx).into_any_element()
        } else {
            format!("{text}{tail}").into_any_element()
        };
        let copy = text.clone();
        v_flex()
            .rounded(zpx(12.))
            .border_1()
            .border_color(self.ca(self.palette.fg0, 0.1))
            .bg(self.ca(self.palette.fg0, 0.035))
            .overflow_hidden()
            .child(
                h_flex()
                    .h(zpx(30.))
                    .pl_3()
                    .pr_1()
                    .items_center()
                    .child(div().flex_1().child(self.muted(if lang.is_empty() {
                        "code".into()
                    } else {
                        lang
                    })))
                    .child(
                        self.small_button(("ai-copy", id), LucideIcon::Copy, "Copy")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            })),
                    )
                    .child(
                        self.small_button(
                            ("ai-open", id),
                            LucideIcon::SquareArrowOutUpRight,
                            "Open in a new editor tab",
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.active_rail = RailSection::Sql;
                                this.open_tab(None, text.clone(), window, cx);
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .pb_2p5()
                    .text_small()
                    .line_height(relative(1.5))
                    .font_family(mono)
                    .child(code),
            )
            .into_any_element()
    }

    /// The frame of a card that asks: a title, why, and the SQL, or the
    /// arguments of a step that has none (`is_sql` off).
    pub(super) fn ask_card(
        &self,
        title: String,
        why: String,
        sql: String,
        is_sql: bool,
        cx: &Context<Self>,
    ) -> Div {
        let whole_table = if is_sql {
            nexql_desktop_engine::whole_table_changes(&sql)
        } else {
            Vec::new()
        };
        let color = if !whole_table.is_empty() || looks_destructive(&sql) {
            self.palette.err
        } else {
            self.palette.warn
        };
        v_flex()
            .w_full()
            .p_3()
            .gap_2()
            .rounded(zpx(14.))
            .border_1()
            .border_color(self.ca(color, 0.5))
            .bg(self.ca(color, 0.06))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Icon::new(LucideIcon::ShieldAlert)
                            .size(zpx(15.))
                            .text_color(self.c(color)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_ui()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    ),
            )
            .child(self.muted(why))
            .children(whole_table.iter().map(|change| {
                div()
                    .text_small()
                    .text_color(self.c(color))
                    .child(super::run_guard::describe(change, None))
            }))
            .child(
                div()
                    .px_2p5()
                    .py_2()
                    .rounded(zpx(RADIUS))
                    .bg(self.c(self.palette.bg0))
                    .text_small()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(if is_sql {
                        sql_text(&sql, "", cx).into_any_element()
                    } else {
                        sql.into_any_element()
                    }),
            )
    }

    /// A step that waits for the person: run it or not.
    fn render_tool_approval(&self, idx: usize, cx: &mut Context<Self>) -> AnyElement {
        let ChatItem::Tool {
            call_id,
            name,
            input,
            sql,
            target,
            ..
        } = &self.ai.items[idx]
        else {
            return div().into_any_element();
        };
        let answer = |decision: Decision| {
            let id = call_id.clone();
            move |this: &mut Self,
                  _: &gpui_kit::ClickEvent,
                  _: &mut Window,
                  cx: &mut Context<Self>| this.answer_tool(&id, decision, cx)
        };
        let what = if sql.is_some() {
            "Run this statement?".to_string()
        } else {
            format!("Allow “{}”?", tool_words(name, true))
        };
        let subtitle = match target {
            Some(t) => format!("Target: {t} — NexQL Bot waits for your answer."),
            None => "NexQL Bot waits for your answer.".into(),
        };
        let is_prod = target
            .as_deref()
            .is_some_and(|t| t.to_lowercase().contains("prod"));
        self.ask_card(
            what,
            subtitle,
            sql.clone().unwrap_or_else(|| input.clone()),
            sql.is_some(),
            cx,
        )
        .when_some(target.clone(), |el, t| {
            el.child(h_flex().gap_1().items_center().child(self.kit().chip(
                if is_prod {
                    format!("PRODUCTION · {t}")
                } else {
                    t
                },
                if is_prod {
                    self.palette.err
                } else {
                    self.palette.warn
                },
            )))
        })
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
                    .on_click(cx.listener(answer(Decision::Allow))),
                )
                .child(
                    self.button(
                        ("ai-tool-session", idx),
                        "Always for this chat",
                        Btn::Normal,
                    )
                    .on_click(cx.listener(answer(Decision::AllowSession))),
                )
                .child(
                    self.button(("ai-tool-no", idx), "Decline", Btn::Ghost)
                        .on_click(cx.listener(answer(Decision::Deny))),
                ),
        )
        .into_any_element()
    }

    fn render_ai_approval(&self, card: &ApprovalCard, cx: &mut Context<Self>) -> AnyElement {
        let read_mode = self.ws.access_mode == nexql_policy::AccessMode::Read;
        self.ask_card(
            card.title.clone(),
            card.rationale.clone(),
            card.sql.clone(),
            true,
            cx,
        )
        .child(
            h_flex()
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
            el.child(self.muted("You are in READ mode. Switch to WRITE to run it."))
        })
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(status: ToolStatus) -> ChatItem {
        ChatItem::Tool {
            call_id: "1".into(),
            name: "run_select".into(),
            summary: String::new(),
            input: String::new(),
            sql: None,
            status,
            output: String::new(),
            ms: None,
            target: None,
        }
    }

    #[test]
    fn steps_fold_together_but_a_question_stands_alone() {
        let thought = ChatItem::Reasoning {
            text: "hm".into(),
            streaming: false,
            ms: None,
        };
        let items = [
            ChatItem::Notice("a".into()),
            thought,
            tool(ToolStatus::Done),
            tool(ToolStatus::Failed),
            tool(ToolStatus::Waiting),
            tool(ToolStatus::Running),
        ];
        assert_eq!(
            blocks(&items),
            [
                Block::Item(0),
                Block::Steps(1..4),
                Block::Item(4),
                Block::Steps(5..6)
            ]
        );
        assert!(blocks(&[]).is_empty());
    }

    #[test]
    fn times_and_tools_read_well() {
        assert_eq!(took(430), "0.4s");
        assert_eq!(took(9_960), "9s");
        assert_eq!(took(125_000), "2m 05s");
        assert_eq!(tool_words("run_select", true), "Running a query");
        assert_eq!(tool_words("mcp__github__list_issues", false), "List issues");
        assert_eq!(tool_words("", false), "");
        assert_eq!(tool_words("état", false), "état");
    }

    #[test]
    fn destructive_words_are_whole_words() {
        assert!(looks_destructive("with x as (delete from t) select 1"));
        assert!(looks_destructive("DROP TABLE a;"));
        assert!(!looks_destructive("update t set deleted_at = now()"));
    }
}
