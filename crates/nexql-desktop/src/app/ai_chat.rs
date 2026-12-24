//! The assistant chat: state, the agent turn runner, slash commands, `@`
//! references, attachments and saved chats. `ai_view.rs` draws it.
//!
//! A turn runs on the Tokio runtime: the model streams text, calls tools
//! (NexQL's own tools on the window's connection plus any MCP servers), and
//! asks the person before anything that changes data. Everything it does
//! comes back to the window as [`ChatEvent`]s.

use crate::kit::zpx;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::{AppContext as _, Context, Entity, ScrollHandle, Window};
use nexql_ai::agent::{
    APP_SERVER, AgentConfig, AgentEvent, AgentMessage, AgentMode, AgentSession, ApprovalRequest,
    CancelToken, ChannelApprover, CliRequest, CommandAction, CommandKind, ContextItem, Decision,
    HttpCompleter, McpHub, McpLaunch, McpServerConfig, NexqlToolsBackend, PermissionPolicy,
    ReadOnlyLock, Rule, SlashCommand, StopReason, ToolBackend, ToolRouter, TriggerKind,
    TurnConnection, TurnContext, Usage, active_trigger, all_commands, apply_completion,
    build_invocation, expand_template, filter_commands, load_mcp_servers_merged, parse_slash,
    prepare_context_item, prepare_item, read_project_rules, referenced, render_prompt,
    render_turn_context, resolve_mcp, run_cli, system_prompt,
};
use nexql_ai::{
    AiClient, AiMessage, AiProviderKind, BudgetStatus, BudgetTracker, OutboundPayload,
    PrivacyBoundary,
};
use nexql_planner::{
    ApprovalCard, WhatIfResult, analyze_offline, evaluate_what_if, extract_candidate_index_ddl,
    to_concurrent_migration, validate_approval_gate,
};
use nexql_policy::AccessMode;
use nexql_state::{AiSessionRecord, AiSessionSummary};
use nexql_tools::ToolProfile;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use super::chat_links::{LinkIndex, LinkKey};
use super::conn_workspace::WorkspaceKey;
use super::control::{ControlBackend, ControlClient};
use super::query::{Origin, audit};
use super::{NexqlDesktopApp, ResultTab, UiEvent};

/// The key of the running thought among the running steps.
pub(super) const THOUGHT: &str = "thought";

/// Files bigger than this are not attached (about 50k tokens).
const MAX_ATTACH_BYTES: u64 = 200_000;
const MAX_ATTACHMENTS: usize = 8;
const MAX_CHATS_LISTED: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum ToolStatus {
    Running,
    /// Waiting for the person to approve it.
    Waiting,
    Done,
    Failed,
}

/// One row of the conversation as drawn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) enum ChatItem {
    User {
        text: String,
        /// `@` references and files that went with it.
        refs: Vec<String>,
        /// The connection it was asked on.
        #[serde(default)]
        conn: Option<WorkspaceKey>,
    },
    Assistant {
        text: String,
        streaming: bool,
        meta: Option<String>,
        /// A `CREATE INDEX` found in the answer, for the hypopg button.
        candidate_index: Option<String>,
        /// The connection it came from: its links open there and nowhere else.
        #[serde(default)]
        conn: Option<WorkspaceKey>,
        /// The names in it that are objects, with their links.
        #[serde(default)]
        links: Vec<(String, String)>,
    },
    Tool {
        call_id: String,
        name: String,
        /// A one-line gist of the arguments.
        summary: String,
        /// The arguments, pretty-printed.
        input: String,
        /// The SQL among the arguments, when there is one.
        sql: Option<String>,
        status: ToolStatus,
        output: String,
        /// How long it took.
        #[serde(default)]
        ms: Option<u64>,
    },
    /// What the model thought before it answered or called a tool.
    Reasoning {
        text: String,
        streaming: bool,
        ms: Option<u64>,
    },
    Notice(String),
    Error {
        text: String,
    },
}

/// Which pop-up panel is open over the composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Menu {
    Mode,
    Model,
    History,
    Tools,
}

#[derive(Clone)]
pub(super) struct ChatTools {
    key: String,
    router: ToolRouter,
}

/// A row in the `/` or `@` pop-up.
#[derive(Debug, Clone)]
pub(super) struct PopupEntry {
    pub label: String,
    pub detail: String,
    pub icon: gpui_kit::assets::IconName,
    pub action: PopupAction,
}

#[derive(Debug, Clone)]
pub(super) enum PopupAction {
    /// Insert `/name ` so arguments can follow.
    InsertCommand(String),
    /// Run the command now.
    RunCommand(CommandAction),
    /// Insert `@label` and attach this.
    Reference(ContextItem),
    AttachFile,
}

pub(super) struct AiDrawerState {
    pub items: Vec<ChatItem>,
    pub prompt_input: Entity<TextareaState>,
    pub busy: bool,
    /// The turn during which an index test made the idle assistant busy, so
    /// its end frees only what it took.
    test_holds: Option<u64>,
    /// An index or fix proposed outside the tool loop (offline advisor, hypopg).
    pub pending_approval: Option<ApprovalCard>,
    /// The connection that card was proposed for.
    pub(super) approval_target: Option<WorkspaceKey>,
    /// The connection the running turn's database tools work on.
    pub(super) turn_target: Option<WorkspaceKey>,
    /// Shared with the running answer's permission policy.
    permission_scope: Arc<std::sync::Mutex<String>>,
    pub what_if: Option<WhatIfResult>,
    pub budget: BudgetTracker,
    /// Changed through `set_ai_mode`.
    pub mode: AgentMode,
    /// Shared with the running answer: leaving Agent mode engages it.
    turn_lock: ReadOnlyLock,
    /// `None` while a turn holds it.
    pub session: Option<AgentSession>,
    pub turn: u64,
    cancel: Option<CancelToken>,
    /// Waiting tool approvals, by tool call id.
    /// With the connection each call would run on; `None` for calls on the
    /// window, which have their own check.
    /// The running group of steps, kept at its newest one.
    pub(super) steps_scroll: gpui_kit::ScrollHandle,
    pub(super) approvals: HashMap<String, (oneshot::Sender<Decision>, Option<WorkspaceKey>)>,
    pub(super) tools: Option<ChatTools>,
    mcp: Option<Arc<McpHub>>,
    /// Files the person attached.
    pub files: Vec<ContextItem>,
    /// Things referenced with `@`.
    pub mentions: Vec<ContextItem>,
    pub popup_index: usize,
    /// Escape closed the pop-up; it stays closed until the text changes.
    pub popup_off: bool,
    pub menu: Option<Menu>,
    commands: Vec<SlashCommand>,
    /// Tool rows the person opened.
    pub expanded: BTreeSet<String>,
    pub chat_id: String,
    /// Rows of recent tool results, so a chart can point at them by column
    /// name instead of repeating the numbers.
    pub tables: Vec<(String, nexql_viz::Table)>,
    chat_created: i64,
    pub history: Vec<AiSessionSummary>,
    /// Tokens and spend of this chat.
    pub usage: Usage,
    pub spent_usd: f64,
    pub scroll: ScrollHandle,
    pub rules: BTreeMap<String, Rule>,
    /// A short line above the composer: "attached 2 files", "too big", …
    pub note: Option<String>,
    /// Keep the newest line in view. Scrolling up turns it off.
    pub follow_tail: bool,
    /// Frames left to glide towards the newest line.
    pub glide: u8,
    /// When the turn, and each step still running, began.
    pub turn_started: Option<Instant>,
    step_started: HashMap<String, Instant>,
    /// The first rows of each tool result, by call id.
    pub previews: HashMap<String, ResultPreview>,
    /// The person removed the editor's SQL from what is sent along.
    pub skip_editor: bool,
    /// Names in the schema, to link them in answers.
    pub links: RefCell<HashMap<WorkspaceKey, (LinkKey, Rc<LinkIndex>)>>,
}

/// Enough of a result to show in the thread.
#[derive(Debug, Clone)]
pub(super) struct ResultPreview {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub total: usize,
}

impl ResultPreview {
    fn of(table: &nexql_viz::Table) -> Self {
        let cell = |v: &serde_json::Value| match v {
            serde_json::Value::Null => "NULL".to_string(),
            serde_json::Value::String(s) => truncate_chars(&s.replace('\n', " "), 60),
            other => truncate_chars(&other.to_string(), 60),
        };
        Self {
            columns: table.columns.clone(),
            rows: table
                .rows
                .iter()
                .take(8)
                .map(|row| row.iter().map(cell).collect())
                .collect(),
            total: table.rows.len(),
        }
    }
}

impl AiDrawerState {
    pub fn new(window: &mut Window, cx: &mut Context<NexqlDesktopApp>, budget_usd: f64) -> Self {
        let prompt_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 10)
                .submit_on_enter(true)
                .placeholder("Ask NexQL Bot. / for commands, @ for context")
        });
        Self {
            items: Vec::new(),
            prompt_input,
            busy: false,
            test_holds: None,
            pending_approval: None,
            approval_target: None,
            turn_target: None,
            permission_scope: Default::default(),
            what_if: None,
            budget: BudgetTracker::new(budget_usd),
            mode: AgentMode::Ask,
            turn_lock: ReadOnlyLock::default(),
            session: None,
            turn: 0,
            cancel: None,
            steps_scroll: Default::default(),
            approvals: HashMap::new(),
            tools: None,
            mcp: None,
            files: Vec::new(),
            mentions: Vec::new(),
            popup_index: 0,
            popup_off: false,
            menu: None,
            commands: Vec::new(),
            expanded: BTreeSet::new(),
            chat_id: Uuid::new_v4().to_string(),
            tables: Vec::new(),
            chat_created: now_secs(),
            history: Vec::new(),
            usage: Usage::default(),
            spent_usd: 0.0,
            scroll: ScrollHandle::new(),
            rules: BTreeMap::new(),
            note: None,
            follow_tail: true,
            glide: 0,
            turn_started: None,
            step_started: HashMap::new(),
            previews: HashMap::new(),
            skip_editor: false,
            links: Default::default(),
        }
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// What a finished turn hands back to the window.
pub(super) struct TurnDone {
    session: AgentSession,
    result: Result<StopReason, String>,
    tools: Option<ChatTools>,
    mcp: Option<Arc<McpHub>>,
    notes: Vec<String>,
    model: String,
}

pub(super) enum ChatEvent {
    Agent(AgentEvent),
    Approval(ApprovalRequest),
    Done(Box<TurnDone>),
    Compacted(Result<String, String>),
}

#[derive(Serialize, Deserialize)]
struct Transcript {
    items: Vec<ChatItem>,
    messages: Vec<AgentMessage>,
    mode: AgentMode,
}

/// Everything a turn needs that lives on the window.
struct TurnPlan {
    cfg: nexql_ai::AiProviderConfig,
    user_text: String,
    context: TurnContext,
    session: AgentSession,
    scope: Option<crate::ext::ToolScope>,
    access: AccessMode,
    tool_profile: ToolProfile,
    cache_key: String,
    cached: Option<ChatTools>,
    mcp: Option<Arc<McpHub>>,
    mcp_configs: Vec<McpServerConfig>,
    rules: Option<String>,
    cancel: CancelToken,
    turn: u64,
    here: (u64, WorkspaceKey),
}

impl NexqlDesktopApp {
    // ----- Small helpers ---------------------------------------------------

    fn ai_error(&mut self, text: impl Into<String>) {
        self.ai.items.push(ChatItem::Error { text: text.into() });
        self.ai.follow_tail = true;
    }

    pub(super) fn ai_notice(&mut self, text: impl Into<String>) {
        self.ai.items.push(ChatItem::Notice(text.into()));
        self.ai.follow_tail = true;
    }

    fn scroll_chat_to_end(&mut self) {
        if !self.ai.follow_tail {
            return;
        }
        if crate::kit::reduce_motion() {
            self.ai.scroll.scroll_to_bottom();
        } else {
            // The new height is known after the next layout, so a few frames
            // run even when there is nothing to do yet.
            self.ai.glide = 4;
        }
    }

    /// How far the thread is from its end.
    pub(super) fn chat_distance_to_end(&self) -> f32 {
        f32::from(self.ai.scroll.max_offset().y + self.ai.scroll.offset().y)
    }

    /// Moves the thread a step towards its newest line. Called on each draw.
    pub(super) fn glide_chat(&mut self, window: &mut Window) {
        if self.ai.glide == 0 || !self.ai.follow_tail || !self.ai_drawer_open {
            return;
        }
        let left = self.chat_distance_to_end();
        if left > 1. {
            let step = (left * 0.28).max(1.);
            let mut offset = self.ai.scroll.offset();
            offset.y -= gpui_kit::px(step);
            self.ai.scroll.set_offset(offset);
        } else {
            self.ai.glide -= 1;
        }
        window.request_animation_frame();
    }

    /// The person scrolled: up stops following, the end starts it again.
    pub(super) fn chat_scrolled(&mut self, dy: f32, cx: &mut Context<Self>) {
        if dy > 0. && self.ai.scroll.max_offset().y > zpx(1.) {
            self.ai.follow_tail = false;
            self.ai.glide = 0;
        } else if dy < 0. && self.chat_distance_to_end() + dy < 24. {
            self.ai.follow_tail = true;
        }
        cx.notify();
    }

    pub(super) fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        self.ai.follow_tail = true;
        self.scroll_chat_to_end();
        cx.notify();
    }

    /// Redraws twice a second while a turn runs, so its clock moves.
    fn tick_chat(&self, cx: &mut Context<Self>) {
        let turn = self.ai.turn;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let going = this.update(cx, |app, cx| {
                    cx.notify();
                    app.ai.busy && app.ai.turn == turn
                });
                if !matches!(going, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Ends the thought being streamed, if there is one.
    fn close_reasoning(&mut self) {
        let took = self
            .ai
            .step_started
            .get(THOUGHT)
            .map(|at| at.elapsed().as_millis() as u64);
        if let Some(ChatItem::Reasoning { streaming, ms, .. }) = self.ai.items.last_mut()
            && *streaming
        {
            *streaming = false;
            *ms = took;
            self.ai.step_started.remove(THOUGHT);
        }
    }

    /// How long the step `key` has been running.
    pub(super) fn step_elapsed(&self, key: &str) -> Option<u64> {
        self.ai
            .step_started
            .get(key)
            .map(|at| at.elapsed().as_millis() as u64)
    }

    /// Whether the chosen provider can be used right now.
    pub(super) fn ai_ready(&self) -> bool {
        let cfg = &self.env.settings.ai;
        super::ai_setup::key_status(&self.ai_setup, cfg, cfg.kind).1
    }

    fn workspace_dir(&self) -> PathBuf {
        std::env::current_dir().unwrap_or_else(|_| self.env.config_dir.clone())
    }

    /// Reads the built-in and the user's and project's slash commands.
    pub(super) fn load_slash_commands(&mut self) {
        let user = self.env.config_dir.join("commands");
        let project = self.workspace_dir().join(".nexql").join("commands");
        let mut all = all_commands(Some(&user), Some(&project));
        // Notebooks are not part of the desktop chat yet.
        all.retain(|c| !matches!(c.kind, CommandKind::Action(CommandAction::Notebook)));
        self.ai.commands = all;
    }

    pub(super) fn slash_commands(&mut self) -> &[SlashCommand] {
        if self.ai.commands.is_empty() {
            self.load_slash_commands();
        }
        &self.ai.commands
    }

    // ----- The `/` and `@` pop-up ------------------------------------------

    /// The pop-up for what is being typed, if any.
    pub(super) fn composer_popup(
        &self,
        cx: &gpui_kit::App,
    ) -> Option<(nexql_ai::agent::Trigger, Vec<PopupEntry>)> {
        let (text, cursor) = {
            let input = self.ai.prompt_input.read(cx);
            (input.value().to_string(), input.cursor())
        };
        if self.ai.popup_off {
            return None;
        }
        let trigger = active_trigger(&text, cursor)?;
        let entries = match trigger.kind {
            TriggerKind::Slash => filter_commands(&self.ai.commands, &trigger.query)
                .into_iter()
                .take(10)
                .map(|c| PopupEntry {
                    label: format!("/{}", c.name),
                    detail: c.description.clone(),
                    icon: command_icon(c),
                    action: match &c.kind {
                        CommandKind::Action(a) => PopupAction::RunCommand(*a),
                        CommandKind::Prompt => PopupAction::InsertCommand(c.name.clone()),
                    },
                })
                .collect::<Vec<_>>(),
            TriggerKind::At => self.reference_entries(&trigger.query, cx),
        };
        if entries.is_empty() {
            return None;
        }
        Some((trigger, entries))
    }

    fn reference_entries(&self, query: &str, cx: &gpui_kit::App) -> Vec<PopupEntry> {
        use gpui_kit::assets::IconName as I;
        let q = query.to_lowercase();
        let mut out: Vec<PopupEntry> = Vec::new();
        let mut push = |label: String, detail: String, icon: I, action: PopupAction| {
            if q.is_empty() || label.to_lowercase().contains(&q) {
                out.push(PopupEntry {
                    label,
                    detail,
                    icon,
                    action,
                });
            }
        };
        let editor = self.editor.read(cx).value().to_string();
        if !editor.trim().is_empty() {
            push(
                "editor".into(),
                "The SQL in the active editor".into(),
                I::FileCode,
                PopupAction::Reference(ContextItem {
                    kind: "editor".into(),
                    label: "editor".into(),
                    content: editor,
                }),
            );
        }
        if !self.ws.explain_text.trim().is_empty() {
            push(
                "plan".into(),
                "The latest EXPLAIN plan".into(),
                I::ChartColumn,
                PopupAction::Reference(ContextItem {
                    kind: "plan".into(),
                    label: "plan".into(),
                    content: self.ws.explain_text.clone(),
                }),
            );
        }
        if let Some(error) = &self.ws.last_error {
            push(
                "error".into(),
                "The last statement error".into(),
                I::CircleX,
                PopupAction::Reference(ContextItem {
                    kind: "error".into(),
                    label: "error".into(),
                    content: error.clone(),
                }),
            );
        }
        push(
            "file".into(),
            "Attach a text file…".into(),
            I::Paperclip,
            PopupAction::AttachFile,
        );
        {
            let idx = self.ws.schema_index.borrow();
            for obj in idx.objects.iter() {
                let label = format!("{}.{}", obj.schema, obj.name);
                if !(q.is_empty() || label.to_lowercase().contains(&q)) {
                    continue;
                }
                let columns: Vec<String> = idx
                    .columns
                    .iter()
                    .filter(|c| c.schema == obj.schema && c.table == obj.name)
                    .take(80)
                    .map(|c| format!("  {} {}", c.name, c.type_name))
                    .collect();
                let kind = obj.kind.label().to_string();
                out.push(PopupEntry {
                    label: label.clone(),
                    detail: kind.clone(),
                    icon: if kind.eq_ignore_ascii_case("view") {
                        I::Eye
                    } else {
                        I::Table
                    },
                    action: PopupAction::Reference(ContextItem {
                        kind: kind.to_lowercase(),
                        label,
                        content: format!("columns:\n{}", columns.join("\n")),
                    }),
                });
                if out.len() > 60 {
                    break;
                }
            }
        }
        for saved in &self.saved_queries {
            let label = format!("query:{}", saved.title.replace(' ', "_"));
            if q.is_empty() || label.to_lowercase().contains(&q) {
                out.push(PopupEntry {
                    label,
                    detail: "Saved query".into(),
                    icon: I::Bookmark,
                    action: PopupAction::Reference(ContextItem {
                        kind: "saved-query".into(),
                        label: format!("query:{}", saved.title.replace(' ', "_")),
                        content: saved.sql_text.clone(),
                    }),
                });
            }
        }
        // Names that start with the query first.
        out.sort_by_key(|e| !e.label.to_lowercase().starts_with(&q));
        out.truncate(8);
        out
    }

    /// Applies the highlighted (or clicked) pop-up row.
    pub(super) fn accept_popup(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((trigger, entries)) = self.composer_popup(cx) else {
            return false;
        };
        let Some(entry) = entries.get(index.min(entries.len() - 1)).cloned() else {
            return false;
        };
        let (text, cursor) = {
            let input = self.ai.prompt_input.read(cx);
            (input.value().to_string(), input.cursor())
        };
        let set = |this: &mut Self, value: String, window: &mut Window, cx: &mut Context<Self>| {
            this.ai
                .prompt_input
                .update(cx, |input, cx| input.set_value(value, window, cx));
        };
        match entry.action {
            PopupAction::InsertCommand(name) => {
                let value = apply_completion(&text, &trigger, cursor, &format!("/{name}"));
                set(self, value, window, cx);
            }
            PopupAction::RunCommand(action) => {
                set(self, String::new(), window, cx);
                self.run_command_action(action, String::new(), window, cx);
            }
            PopupAction::Reference(item) => {
                let value = apply_completion(&text, &trigger, cursor, &format!("@{}", item.label));
                if !self.ai.mentions.iter().any(|m| m.label == item.label) {
                    self.ai.mentions.push(item);
                }
                set(self, value, window, cx);
            }
            PopupAction::AttachFile => {
                let value = apply_completion(&text, &trigger, cursor, "");
                set(self, value.trim_end().to_string(), window, cx);
                self.pick_chat_files(window, cx);
            }
        }
        self.ai.popup_index = 0;
        cx.notify();
        true
    }

    // ----- Attachments -----------------------------------------------------

    pub(super) fn pick_chat_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await {
                let _ = this.update_in(cx, |app, _, cx| app.attach_paths(&paths, cx));
            }
        })
        .detach();
    }

    pub(super) fn attach_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let mut added = 0;
        let mut problems: Vec<String> = Vec::new();
        for path in paths {
            let name = path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into(),
            );
            if self.ai.files.len() >= MAX_ATTACHMENTS {
                problems.push(format!("At most {MAX_ATTACHMENTS} files per message."));
                break;
            }
            if self.ai.files.iter().any(|f| f.label == name) {
                continue;
            }
            match read_text_attachment(path) {
                Ok(content) => {
                    self.ai.files.push(ContextItem {
                        kind: "file".into(),
                        label: name,
                        content: prepare_item(&content),
                    });
                    added += 1;
                }
                Err(why) => problems.push(format!("{name}: {why}")),
            }
        }
        self.ai.note = match (added, problems.first()) {
            (_, Some(first)) => Some(first.clone()),
            (0, None) => None,
            (n, None) => Some(format!("Attached {n} file(s).")),
        };
        cx.notify();
    }

    pub(super) fn remove_chat_file(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.ai.files.len() {
            self.ai.files.remove(index);
        }
        cx.notify();
    }

    // ----- Sending ---------------------------------------------------------

    /// What the Enter key and the send button call.
    pub(super) fn submit_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai.busy {
            return;
        }
        let text = self.ai.prompt_input.read(cx).value().to_string();
        if text.trim().is_empty() && self.ai.files.is_empty() {
            return;
        }
        self.ai
            .prompt_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.send_ai_prompt_in(text, window, cx);
    }

    /// For callers outside the chat (the "Ask AI" buttons): sends `prompt`
    /// as typed.
    /// False when an answer is still coming and the prompt was not sent.
    pub(super) fn send_ai_prompt(&mut self, prompt: String, cx: &mut Context<Self>) -> bool {
        if self.ai.busy {
            return false;
        }
        self.send_chat(prompt, None, cx);
        true
    }

    fn send_ai_prompt_in(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let trimmed = text.trim().to_string();
        if let Some((name, args)) = parse_slash(&trimmed) {
            let found = self
                .slash_commands()
                .iter()
                .find(|c| c.name == name)
                .cloned();
            match found {
                Some(cmd) => match cmd.kind {
                    CommandKind::Action(action) => {
                        self.run_command_action(action, args, window, cx);
                        return;
                    }
                    CommandKind::Prompt => {
                        let expanded = expand_template(&cmd, &args);
                        self.send_chat(expanded, Some(trimmed), cx);
                        return;
                    }
                },
                None => {
                    self.ai.note = Some(format!("No command named /{name}. Type / to see them."));
                    cx.notify();
                    return;
                }
            }
        }
        self.send_chat(trimmed, None, cx);
    }

    /// What goes along with `text`: attached files, `@` references still in it,
    /// and the editor's SQL unless it was named already. Ready for the model.
    /// Also returns the labels `text` names.
    pub(super) fn chat_context(
        &self,
        text: &str,
        editor_sql: &str,
    ) -> (Vec<ContextItem>, Vec<String>) {
        let mut items: Vec<ContextItem> = self.ai.files.clone();
        let labels: Vec<String> = self.ai.mentions.iter().map(|m| m.label.clone()).collect();
        let kept: Vec<String> = referenced(text, &labels).into_iter().cloned().collect();
        for m in &self.ai.mentions {
            if kept.contains(&m.label) {
                items.push(m.clone());
            }
        }
        if !self.ai.skip_editor
            && !items.iter().any(|i| i.kind == "editor")
            && !editor_sql.trim().is_empty()
        {
            items.push(ContextItem {
                kind: "editor".into(),
                label: "active editor".into(),
                content: editor_sql.to_string(),
            });
        }
        let strict = self.strict_privacy();
        for item in &mut items {
            item.content = prepare_context_item(item, strict);
        }
        (items, kept)
    }

    /// `display` is what the transcript shows when it differs from `text`
    /// (a slash command shows what was typed, the model gets the template).
    fn send_chat(&mut self, text: String, display: Option<String>, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if (text.is_empty() && self.ai.files.is_empty()) || self.ai.busy {
            return;
        }
        self.want_schema();
        let cfg = self.env.settings.ai.clone();
        if !cfg.kind.is_local()
            && !cfg.kind.is_cli()
            && self.ai.budget.status() == BudgetStatus::Exceeded
        {
            self.ai_error(format!(
                "Monthly AI budget used up (${:.2} of ${:.2}). Raise it in Settings, NexQL Bot.",
                self.ai.budget.spent_usd, self.ai.budget.monthly_limit_usd
            ));
            cx.notify();
            return;
        }

        let editor_sql = self.editor.read(cx).value().to_string();
        let (items, kept) = self.chat_context(&text, &editor_sql);
        let ref_labels: Vec<String> = items
            .iter()
            .filter(|i| i.kind != "editor" || kept.contains(&i.label))
            .map(|i| i.label.clone())
            .collect();

        let shown = display.unwrap_or_else(|| text.clone());
        let shown = if shown.is_empty() {
            "(see the attached files)".to_string()
        } else {
            shown
        };
        self.ai.items.push(ChatItem::User {
            text: shown,
            refs: ref_labels,
            conn: Some(self.ws.key()),
        });
        self.ai.files.clear();
        self.ai.mentions.clear();
        self.ai.note = None;
        self.ai.follow_tail = true;

        if cfg.kind == AiProviderKind::Offline {
            self.offline_reply(&text, &editor_sql);
            self.save_chat();
            cx.notify();
            return;
        }

        // The privacy boundary stops cloud calls under HIPAA strict mode.
        let boundary = PrivacyBoundary::new(self.env.settings.privacy, cfg.allow_cloud_under_hipaa);
        if let Err(err) = boundary.prepare_outbound(
            cfg.kind,
            &OutboundPayload {
                user_prompt: text.clone(),
                sql: None,
                explain_json: None,
                schema_summary: None,
                contains_row_data: false,
            },
        ) {
            self.ai_error(err.to_string());
            cx.notify();
            return;
        }

        // An agent CLI calls the database tools itself, so results never pass
        // this app's row masking.
        if cfg.kind.is_cli() && self.env.settings.privacy == nexql_state::PrivacyMode::HipaaStrict {
            self.ai_error(format!(
                "{} is not available in HIPAA strict mode: its tool results cannot be masked.",
                cfg.kind.label()
            ));
            cx.notify();
            return;
        }

        self.agent_target.replace(Some(self.ws.key()));
        self.ai.turn_target = Some(self.ws.key());
        let connection = self.ws.profile.clone().and_then(|name| {
            self.live().map(|_| TurnConnection {
                environment: name
                    .to_lowercase()
                    .contains("prod")
                    .then(|| "production".to_string()),
                name,
                database: self.database_name(),
                read_only: self.ws.access_mode == AccessMode::Read,
            })
        });
        let context = TurnContext {
            mode: self.ai.mode,
            tools: true,
            connection,
            items,
        };

        let mut session = self
            .ai
            .session
            .take()
            .unwrap_or_else(|| self.new_agent_session());
        session.mode = self.ai.mode;
        self.ai.turn_lock = ReadOnlyLock::for_mode(self.ai.mode);
        session.policy.lock = self.ai.turn_lock.clone();
        session.policy.rules = self.ai.rules.clone();
        session.policy.scope = self.permission_scope();
        self.sync_permission_scope();
        session.policy.app_scope = Arc::clone(&self.ai.permission_scope);
        session.config.max_steps = cfg.agentic_max_steps.max(1);
        session.config.provider = cfg.kind;
        session.config.boundary = boundary;

        let scope = self
            .host_tool_scope()
            .map(|(profile, database, params, config)| {
                crate::ext::ToolScope::new(profile, database, params, config)
            });
        let tool_profile = match cfg.tool_profile.as_str() {
            "query" => ToolProfile::Query,
            "dba" => ToolProfile::Dba,
            _ => ToolProfile::Full,
        };
        // Ask and Plan get a read-only database session, whatever the window's.
        let access = if self.ai.mode == AgentMode::Agent {
            self.ws.access_mode
        } else {
            AccessMode::Read
        };
        // The connection attempt is part of it: a reconnect may have a new
        // tunnel port.
        let cache_key = format!(
            "{:?}|{}|{}|{:?}|{}",
            self.ws.id,
            self.ws.profile.clone().unwrap_or_default(),
            self.database_name(),
            access,
            cfg.tool_profile
        );
        let cached = self
            .ai
            .tools
            .clone()
            .filter(|t| t.key == cache_key && scope.is_some() == t.router_has_nexql());
        let workspace = self.workspace_dir();
        let mcp_paths = [
            self.env.config_path.clone(),
            workspace.join(".nexql").join("config.toml"),
        ];
        let mcp_configs = if self.ai.mcp.is_some() {
            Vec::new()
        } else {
            let refs: Vec<&Path> = mcp_paths.iter().map(PathBuf::as_path).collect();
            load_mcp_servers_merged(&refs)
                .unwrap_or_default()
                .into_iter()
                .filter(|c| c.enabled)
                .collect()
        };

        self.ai.turn += 1;
        let cancel = CancelToken::new();
        self.ai.cancel = Some(cancel.clone());
        self.ai.busy = true;
        self.ai.turn_started = Some(Instant::now());
        self.ai.step_started.clear();
        self.scroll_chat_to_end();
        self.tick_chat(cx);
        let plan = TurnPlan {
            cfg,
            user_text: text,
            context,
            session,
            scope,
            access,
            tool_profile,
            cache_key,
            cached,
            mcp: self.ai.mcp.clone(),
            mcp_configs,
            rules: read_project_rules(&workspace),
            cancel,
            turn: self.ai.turn,
            here: (self.seq, self.ws.key()),
        };
        let events = self.events.clone();
        self.env.runtime.spawn(run_turn(plan, events));
        cx.notify();
    }

    /// Names the connection on screen, and its settings, for the approvals
    /// that hold for a session.
    fn permission_scope(&self) -> String {
        format!("{:?}|{:?}", self.ws.key(), self.ws.settings)
    }

    /// The assistant's app commands now act on the connection on screen.
    pub(super) fn sync_permission_scope(&self) {
        let scope = self.permission_scope();
        *self
            .ai
            .permission_scope
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = scope;
    }

    fn new_agent_session(&self) -> AgentSession {
        let cfg = &self.env.settings.ai;
        AgentSession::new(
            AgentConfig {
                system_prompt: String::new(),
                max_steps: cfg.agentic_max_steps.max(1),
                boundary: PrivacyBoundary::new(
                    self.env.settings.privacy,
                    cfg.allow_cloud_under_hipaa,
                ),
                provider: cfg.kind,
                max_result_chars: nexql_ai::agent::DEFAULT_MAX_RESULT_CHARS,
                tool_timeout: nexql_ai::agent::DEFAULT_TOOL_TIMEOUT,
            },
            PermissionPolicy::new(self.ai.rules.clone()),
        )
    }

    /// The offline advisor: no model, no tools.
    fn offline_reply(&mut self, text: &str, sql: &str) {
        let advice = analyze_offline(
            text,
            (!sql.trim().is_empty()).then_some(sql),
            self.ws.explain_plan.as_ref(),
        );
        let candidate_index = advice
            .approval_card
            .as_ref()
            .and_then(|c| extract_candidate_index_ddl(&c.sql));
        self.ai.approval_target = Some(self.ws.key());
        self.ai.pending_approval = advice.approval_card;
        self.ai.items.push(ChatItem::Assistant {
            text: advice.summary,
            streaming: false,
            meta: Some("Offline rule engine".into()),
            candidate_index,
            conn: Some(self.ws.key()),
            links: Vec::new(),
        });
    }

    /// Picks the mode. Leaving Agent mode holds at once: an answer still
    /// running changes nothing more, and the changes it waits to be allowed
    /// are declined.
    pub(super) fn set_ai_mode(&mut self, mode: AgentMode, cx: &mut Context<Self>) {
        self.ai.mode = mode;
        if mode != AgentMode::Agent {
            self.ai.turn_lock.engage();
            let waiting: Vec<String> = self.ai.approvals.keys().cloned().collect();
            for call_id in waiting {
                self.answer_tool(&call_id, Decision::Deny, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn stop_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = &self.ai.cancel {
            cancel.cancel();
        }
        cx.notify();
    }

    // ----- Events from a running turn ---------------------------------------

    pub(super) fn on_chat_event(&mut self, turn: u64, event: ChatEvent, cx: &mut Context<Self>) {
        if turn != self.ai.turn {
            return; // From a chat that has since been cleared.
        }
        match event {
            ChatEvent::Agent(ev) => self.on_agent_event(ev),
            ChatEvent::Approval(req) => {
                let call_id = req.call.id.clone();
                for item in &mut self.ai.items {
                    if let ChatItem::Tool {
                        call_id: id,
                        status,
                        ..
                    } = item
                        && *id == call_id
                    {
                        *status = ToolStatus::Waiting;
                    }
                }
                let target = (req.def.server != APP_SERVER)
                    .then(|| self.ai.turn_target.clone())
                    .flatten();
                self.ai.approvals.insert(call_id, (req.reply, target));
            }
            ChatEvent::Done(done) => self.on_turn_done(*done),
            ChatEvent::Compacted(result) => {
                self.ai.busy = false;
                match result {
                    Ok(summary) => {
                        if let Some(session) = self.ai.session.as_mut() {
                            session.messages = vec![
                                AgentMessage::User(format!(
                                    "Summary of our conversation so far:\n\n{summary}"
                                )),
                                AgentMessage::Assistant {
                                    text: "Understood. I will continue from that summary.".into(),
                                    tool_calls: Vec::new(),
                                    reasoning_items: Vec::new(),
                                },
                            ];
                        }
                        self.ai_notice("Conversation compacted. Older messages are now a short summary for the model.");
                        self.save_chat();
                    }
                    Err(why) => self.ai_error(format!("Could not compact the conversation: {why}")),
                }
            }
        }
        self.scroll_chat_to_end();
        cx.notify();
    }

    fn on_agent_event(&mut self, event: AgentEvent) {
        if !matches!(event, AgentEvent::ReasoningDelta(_) | AgentEvent::Usage(_)) {
            self.close_reasoning();
        }
        match event {
            AgentEvent::ReasoningDelta(delta) => {
                if let Some(ChatItem::Reasoning {
                    text,
                    streaming: true,
                    ..
                }) = self.ai.items.last_mut()
                {
                    text.push_str(&delta);
                } else if !delta.trim().is_empty() {
                    self.ai.step_started.insert(THOUGHT.into(), Instant::now());
                    self.ai.items.push(ChatItem::Reasoning {
                        text: delta,
                        streaming: true,
                        ms: None,
                    });
                }
            }
            AgentEvent::TextDelta(delta) => {
                if let Some(ChatItem::Assistant {
                    text,
                    streaming: true,
                    ..
                }) = self.ai.items.last_mut()
                {
                    text.push_str(&delta);
                } else {
                    self.ai.items.push(ChatItem::Assistant {
                        text: delta,
                        streaming: true,
                        meta: None,
                        candidate_index: None,
                        conn: self.ai.turn_target.clone(),
                        links: Vec::new(),
                    });
                }
            }
            AgentEvent::Text(full) => {
                if let Some(ChatItem::Assistant {
                    text,
                    streaming,
                    candidate_index,
                    ..
                }) = self.ai.items.last_mut()
                    && *streaming
                {
                    *text = full;
                    *streaming = false;
                    *candidate_index = extract_candidate_index_ddl(text);
                } else {
                    let candidate_index = extract_candidate_index_ddl(&full);
                    self.ai.items.push(ChatItem::Assistant {
                        text: full,
                        streaming: false,
                        meta: None,
                        candidate_index,
                        conn: self.ai.turn_target.clone(),
                        links: Vec::new(),
                    });
                }
            }
            AgentEvent::ToolStarted(call) => {
                // A tool call ends any text that was streaming before it.
                if let Some(ChatItem::Assistant { streaming, .. }) = self.ai.items.last_mut() {
                    *streaming = false;
                }
                let (summary, sql) = tool_summary(&call.input);
                // Approvals and agent events come over separate channels, so
                // the question can get here first.
                let status = if self.ai.approvals.contains_key(&call.id) {
                    ToolStatus::Waiting
                } else {
                    ToolStatus::Running
                };
                self.ai.step_started.insert(call.id.clone(), Instant::now());
                self.ai.items.push(ChatItem::Tool {
                    call_id: call.id,
                    name: call.name,
                    summary,
                    input: serde_json::to_string_pretty(&call.input).unwrap_or_default(),
                    sql,
                    status,
                    output: String::new(),
                    ms: None,
                });
            }
            AgentEvent::ToolFinished {
                call_id,
                name,
                content,
                is_error,
                ..
            } => {
                if !is_error && let Some(table) = nexql_viz::Table::from_tool_output(&content) {
                    self.ai
                        .previews
                        .insert(call_id.clone(), ResultPreview::of(&table));
                    self.ai.tables.push((name, table));
                    if self.ai.tables.len() > 12 {
                        self.ai.tables.remove(0);
                    }
                }
                let took = self
                    .ai
                    .step_started
                    .remove(&call_id)
                    .map(|at| at.elapsed().as_millis() as u64);
                for item in &mut self.ai.items {
                    if let ChatItem::Tool {
                        call_id: id,
                        status,
                        output,
                        ms,
                        ..
                    } = item
                        && *id == call_id
                    {
                        *status = if is_error {
                            ToolStatus::Failed
                        } else {
                            ToolStatus::Done
                        };
                        *ms = took;
                        *output = content.chars().take(4000).collect();
                    }
                }
            }
            AgentEvent::Usage(usage) => {
                let kind = self.env.settings.ai.kind;
                let cost =
                    self.ai
                        .budget
                        .record_usage(usage.input_tokens, usage.output_tokens, kind);
                self.ai.spent_usd += cost;
                self.publish(super::windows::Change::AiSpent(cost));
                self.ai.usage.add(usage);
            }
        }
    }

    fn on_turn_done(&mut self, done: TurnDone) {
        self.close_reasoning();
        self.ai.busy = false;
        self.ai.turn_started = None;
        self.ai.step_started.clear();
        self.ai.cancel = None;
        self.ai.approvals.clear();
        self.ai.session = Some(done.session);
        if done.tools.is_some() {
            self.ai.tools = done.tools;
        }
        if done.mcp.is_some() {
            self.ai.mcp = done.mcp;
        }
        for note in done.notes {
            self.ai_notice(note);
        }
        // Whatever was waiting or running is over.
        for item in &mut self.ai.items {
            match item {
                ChatItem::Tool { status, .. }
                    if matches!(status, ToolStatus::Running | ToolStatus::Waiting) =>
                {
                    *status = ToolStatus::Failed;
                }
                ChatItem::Assistant { streaming, .. } | ChatItem::Reasoning { streaming, .. } => {
                    *streaming = false
                }
                _ => {}
            }
        }
        // Provider label and outcome only; never the prompt, model reply or key.
        crate::telemetry::track(
            "ai_request",
            &[
                ("provider", self.env.settings.ai.kind.label().into()),
                (
                    "success",
                    matches!(done.result, Ok(StopReason::Done | StopReason::MaxSteps)).into(),
                ),
            ],
        );
        let max_steps = self.env.settings.ai.agentic_max_steps;
        match done.result {
            Ok(StopReason::Done) => {}
            Ok(StopReason::MaxSteps) => self.ai_notice(format!(
                "Stopped after {max_steps} steps. Say \"continue\" to let it keep going, or raise the limit in Settings."
            )),
            Ok(StopReason::Cancelled) => self.ai_notice("Stopped."),
            Err(why) => self.ai_error(why),
        }
        let meta = format!(
            "{} · {} in / {} out tok · ${:.4}",
            done.model, self.ai.usage.input_tokens, self.ai.usage.output_tokens, self.ai.spent_usd
        );
        if let Some(ChatItem::Assistant { meta: m, .. }) = self
            .ai
            .items
            .iter_mut()
            .rev()
            .find(|i| matches!(i, ChatItem::Assistant { .. }))
        {
            *m = Some(meta);
        }
        // Offer the index test when the answer proposes one.
        if let Some(ChatItem::Assistant {
            candidate_index: Some(ddl),
            ..
        }) = self.ai.items.last()
            && self.ai.pending_approval.is_none()
        {
            self.ai.approval_target = self.agent_target.borrow().clone();
            self.ai.pending_approval = Some(ApprovalCard {
                id: Uuid::new_v4(),
                title: "Proposed index migration".into(),
                rationale: "Taken from the answer above. Test it with hypopg first, or approve it."
                    .into(),
                sql: to_concurrent_migration(ddl),
                plan_diff: None,
                requires_mode: AccessMode::Write,
            });
        }
        self.save_chat();
    }

    /// The person's answer to a waiting tool call.
    pub(super) fn answer_tool(
        &mut self,
        call_id: &str,
        decision: Decision,
        cx: &mut Context<Self>,
    ) {
        if decision != Decision::Deny
            && let Some((_, Some(target))) = self.ai.approvals.get(call_id)
            && *target != self.ws.key()
        {
            let why = format!(
                "This runs on {}. Switch to it to allow.",
                self.target_name(target)
            );
            self.warn(why, cx);
            return;
        }
        let Some((reply, _)) = self.ai.approvals.remove(call_id) else {
            return;
        };
        let mut logged: Option<(String, String)> = None;
        for item in &mut self.ai.items {
            if let ChatItem::Tool {
                call_id: id,
                status,
                name,
                input,
                ..
            } = item
                && id == call_id
            {
                // The clock shows work, not how long the question waited.
                self.ai
                    .step_started
                    .insert(call_id.to_string(), Instant::now());
                *status = if decision == Decision::Deny {
                    ToolStatus::Failed
                } else {
                    ToolStatus::Running
                };
                logged = Some((name.clone(), input.clone()));
            }
        }
        if let Some((name, input)) = logged {
            let profile = self.ws.profile.clone().unwrap_or_else(|| "default".into());
            let action = if decision == Decision::Deny {
                "ai_tool_denied"
            } else {
                "ai_tool_approved"
            };
            let record = format!("{name} {}", input.replace('\n', " "));
            if let Err(err) = audit(
                &self.env.state_store,
                &profile,
                &self.database_name(),
                self.ws.access_mode,
                action,
                &record,
            ) {
                self.log(format!("Audit log warning: {err}"));
            }
        }
        let _ = reply.send(decision);
        cx.notify();
    }

    // ----- Slash command actions --------------------------------------------

    pub(super) fn run_command_action(
        &mut self,
        action: CommandAction,
        args: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            CommandAction::Plan => {
                self.set_ai_mode(AgentMode::Plan, cx);
                if args.trim().is_empty() {
                    self.ai_notice("Plan mode: NexQL Bot investigates and proposes a plan, and changes nothing.");
                } else {
                    self.send_chat(args, None, cx);
                }
            }
            CommandAction::Clear => self.new_chat(cx),
            CommandAction::Model => self.ai.menu = Some(Menu::Model),
            CommandAction::Mcp | CommandAction::Permissions => {
                self.ai.menu = Some(Menu::Tools);
            }
            CommandAction::Rules => self.open_rules_file(window, cx),
            CommandAction::Rewind => self.rewind_chat(window, cx),
            CommandAction::Compact => self.compact_chat(cx),
            CommandAction::Notebook => {}
        }
        cx.notify();
    }

    fn open_rules_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.workspace_dir().join(".nexql");
        let path = dir.join("RULES.md");
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                self.active_rail = super::RailSection::Sql;
                self.open_tab(None, text, window, cx);
                self.ai_notice(format!(
                    "Opened {} in a new tab. Edit and save it there; NexQL Bot reads it on every turn.",
                    path.display()
                ));
            }
            Err(_) => self.ai_notice(format!(
                "No rules yet. Create {} with instructions for NexQL Bot (naming conventions, tables to avoid, how to format SQL). It is shared with the VS Code extension.",
                path.display()
            )),
        }
    }

    /// Drops the last question and its answer and puts the question back in
    /// the composer.
    pub(super) fn rewind_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai.busy {
            return;
        }
        let Some(pos) = self
            .ai
            .items
            .iter()
            .rposition(|i| matches!(i, ChatItem::User { .. }))
        else {
            self.ai_notice("Nothing to rewind.");
            return;
        };
        let ChatItem::User { text, .. } = self.ai.items[pos].clone() else {
            return;
        };
        self.ai.items.truncate(pos);
        if let Some(session) = self.ai.session.as_mut()
            && let Some(m) = session
                .messages
                .iter()
                .rposition(|m| matches!(m, AgentMessage::User(_)))
        {
            session.messages.truncate(m);
        }
        self.ai.pending_approval = None;
        self.ai
            .prompt_input
            .update(cx, |input, cx| input.set_value(text, window, cx));
        self.save_chat();
    }

    fn compact_chat(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.ai.session.as_ref().filter(|s| s.messages.len() > 2) else {
            self.ai_notice("Nothing to compact yet.");
            return;
        };
        if self.ai.busy {
            return;
        }
        let transcript = transcript_text(&session.messages);
        let cfg = self.env.settings.ai.clone();
        self.ai.busy = true;
        self.ai.turn += 1;
        let turn = self.ai.turn;
        let events = self.events.clone();
        self.env.runtime.spawn(async move {
            let key = super::ai_setup::key_for(&cfg, "").await;
            let result = AiClient
                .complete_with_key(
                    &cfg,
                    "You summarize conversations between a person and a PostgreSQL assistant. Keep every fact needed to continue: the goal, the connection and tables involved, decisions, SQL that worked, and open questions. Be brief.",
                    &[AiMessage {
                        role: "user".into(),
                        content: format!("Summarize this conversation:\n\n{transcript}"),
                    }],
                    key.as_deref(),
                )
                .await
                .map(|r| r.content)
                .map_err(|e| e.to_string());
            let _ = events.send(UiEvent::Chat {
                turn,
                event: ChatEvent::Compacted(result),
            });
        });
        cx.notify();
    }

    /// Configured MCP servers with their live status, for the tools panel.
    pub(super) fn mcp_overview(&self) -> Vec<(String, String)> {
        let workspace = self.workspace_dir();
        let paths = [
            self.env.config_path.clone(),
            workspace.join(".nexql").join("config.toml"),
        ];
        let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let configs = load_mcp_servers_merged(&refs).unwrap_or_default();
        configs
            .into_iter()
            .map(|c| {
                let status = if !c.enabled {
                    "Off".to_string()
                } else if let Some(hub) = &self.ai.mcp {
                    hub.status().iter().find(|(n, _)| *n == c.name).map_or(
                        "Not started".into(),
                        |(_, s)| match s {
                            nexql_ai::agent::ServerStatus::Connected { tools } => {
                                format!("Connected, {tools} tools")
                            }
                            nexql_ai::agent::ServerStatus::Failed(why) => format!("Failed: {why}"),
                        },
                    )
                } else {
                    "Starts with the next question".into()
                };
                (c.name, status)
            })
            .collect()
    }

    /// The tools the assistant could use now, for the tools panel.
    pub(super) fn current_tool_names(&self) -> Vec<(String, bool)> {
        self.ai
            .tools
            .as_ref()
            .map(|t| t.router.tools())
            .unwrap_or_default()
            .into_iter()
            .map(|t| (t.name, t.read_only))
            .collect()
    }

    pub(super) fn cycle_tool_rule(&mut self, tool: &str, cx: &mut Context<Self>) {
        let next = match self.ai.rules.get(tool) {
            None => Some(Rule::Allow),
            Some(Rule::Allow) => Some(Rule::Deny),
            Some(_) => None,
        };
        match next {
            Some(rule) => {
                self.ai.rules.insert(tool.to_string(), rule);
            }
            None => {
                self.ai.rules.remove(tool);
            }
        }
        if let Some(session) = self.ai.session.as_mut() {
            session.policy.rules = self.ai.rules.clone();
        }
        cx.notify();
    }

    // ----- Chats: new, saved, history ------------------------------------------

    pub(super) fn new_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.ai.cancel.take() {
            cancel.cancel();
        }
        self.ai.turn += 1; // Late events from the old chat are dropped.
        self.ai.items.clear();
        self.ai.tables.clear();
        self.ai.previews.clear();
        self.ai.step_started.clear();
        self.ai.turn_started = None;
        self.ai.skip_editor = false;
        self.ai.session = None;
        self.ai.busy = false;
        self.ai.approvals.clear();
        self.ai.pending_approval = None;
        self.ai.what_if = None;
        self.ai.files.clear();
        self.ai.mentions.clear();
        self.ai.expanded.clear();
        self.ai.usage = Usage::default();
        self.ai.spent_usd = 0.0;
        self.ai.note = None;
        self.ai.menu = None;
        self.ai.chat_id = Uuid::new_v4().to_string();
        self.ai.chat_created = now_secs();
        self.ai.follow_tail = true;
        cx.notify();
    }

    /// Writes the chat to the state database.
    pub(super) fn save_chat(&mut self) {
        let Some(first_user) = self.ai.items.iter().find_map(|i| match i {
            ChatItem::User { text, .. } => Some(text.clone()),
            _ => None,
        }) else {
            return;
        };
        self.note_chat_links();
        let transcript = Transcript {
            items: self.ai.items.clone(),
            messages: self
                .ai
                .session
                .as_ref()
                .map(|s| s.messages.clone())
                .unwrap_or_default(),
            mode: self.ai.mode,
        };
        let Ok(json) = serde_json::to_string(&transcript) else {
            return;
        };
        let rec = AiSessionRecord {
            id: self.ai.chat_id.clone(),
            title: chat_title(&first_user),
            profile_id: self.ws.profile.clone(),
            model: self.env.settings.ai.effective_model(),
            transcript_json: json,
            created_at: self.ai.chat_created,
            updated_at: now_secs(),
        };
        if let Err(err) = self.env.state_store.save_ai_session(&rec) {
            self.log(format!("Could not save the chat: {err}"));
        }
    }

    pub(super) fn open_history(&mut self, cx: &mut Context<Self>) {
        self.ai.history = self
            .env
            .state_store
            .list_ai_sessions(MAX_CHATS_LISTED)
            .unwrap_or_default();
        self.ai.menu = Some(Menu::History);
        cx.notify();
    }

    pub(super) fn load_chat(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.chat_open_elsewhere(id, cx) {
            return;
        }
        let rec = match self.env.state_store.load_ai_session(id) {
            Ok(Some(rec)) => rec,
            _ => {
                self.warn("That chat is gone.".to_string(), cx);
                return;
            }
        };
        let Ok(mut transcript) = serde_json::from_str::<Transcript>(&rec.transcript_json) else {
            self.warn("That chat could not be read.".to_string(), cx);
            return;
        };
        self.new_chat(cx);
        for item in &mut transcript.items {
            match item {
                ChatItem::Tool { status, .. }
                    if matches!(status, ToolStatus::Running | ToolStatus::Waiting) =>
                {
                    *status = ToolStatus::Failed;
                }
                ChatItem::Assistant { streaming, .. } | ChatItem::Reasoning { streaming, .. } => {
                    *streaming = false
                }
                _ => {}
            }
        }
        self.ai.chat_id = rec.id;
        self.ai.chat_created = rec.created_at;
        // Short results were saved whole; longer ones have no preview.
        for item in &transcript.items {
            if let ChatItem::Tool {
                call_id, output, ..
            } = item
                && let Some(table) = nexql_viz::Table::from_tool_output(output)
            {
                self.ai
                    .previews
                    .insert(call_id.clone(), ResultPreview::of(&table));
            }
        }
        self.ai.items = transcript.items;
        self.ai.mode = transcript.mode;
        let mut session = self.new_agent_session();
        session.messages = transcript.messages;
        self.ai.session = Some(session);
        self.ai.menu = None;
        self.ai.follow_tail = true;
        self.ai.scroll.scroll_to_bottom();
        cx.notify();
    }

    pub(super) fn delete_chat(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.chat_open_elsewhere(id, cx) {
            return;
        }
        if let Err(err) = self.env.state_store.delete_ai_session(id) {
            self.warn(format!("Could not delete the chat: {err}"), cx);
            return;
        }
        self.ai.history.retain(|h| h.id != id);
        if self.ai.chat_id == id {
            self.new_chat(cx);
            self.ai.menu = Some(Menu::History);
        }
        cx.notify();
    }

    // ----- hypopg and approval of a proposed change -----------------------------

    pub(super) fn run_hypopg_what_if(&mut self, index_ddl: String, cx: &mut Context<Self>) {
        // The index under test may have been proposed somewhere else.
        let elsewhere = self
            .ai
            .pending_approval
            .as_ref()
            .filter(|card| card.sql == index_ddl)
            .and(self.ai.approval_target.clone())
            .filter(|target| *target != self.ws.key());
        if let Some(target) = elsewhere {
            let why = format!(
                "This was proposed for {}. Switch to it to test.",
                self.target_name(&target)
            );
            self.warn(why, cx);
            return;
        }
        if !self.tab_matches(cx) {
            return;
        }
        let Some(live) = self.live() else {
            self.ai_error("Connect to PostgreSQL first to run hypopg what-if evaluation.");
            cx.notify();
            return;
        };
        let session = Arc::clone(&live.meta);
        let query_sql = self.editor.read(cx).value().to_string();
        if query_sql.trim().is_empty() {
            self.ai_error(
                "Put the target SELECT query in the active SQL editor before running hypopg what-if.",
            );
            cx.notify();
            return;
        }
        self.hold_for_index_test();
        let events = self.events.clone();
        let workspace = self.ws.id;
        self.env.runtime.spawn(async move {
            let result = evaluate_what_if(&session, &query_sql, &index_ddl)
                .await
                .map_err(|e| e.to_string());
            let _ = events.send(UiEvent::WhatIfDone {
                workspace,
                result: Box::new(result),
            });
        });
        cx.notify();
    }

    /// Shows the assistant as busy while an index is tested, unless it is
    /// busy already.
    pub(super) fn hold_for_index_test(&mut self) {
        if !self.ai.busy {
            self.ai.busy = true;
            self.ai.test_holds = Some(self.ai.turn);
        }
    }

    /// An answer or a compaction started before or since the test keeps the
    /// assistant busy until it ends itself.
    fn release_index_test(&mut self) {
        if self.ai.test_holds.take() == Some(self.ai.turn) {
            self.ai.busy = false;
        }
    }

    /// The connection under an index test was closed or replaced, so its
    /// result has nowhere to go.
    pub(super) fn on_what_if_dropped(&mut self) {
        self.release_index_test();
        self.push_beside_reply(ChatItem::Error {
            text: "The index test was dropped: its connection was closed or replaced.".into(),
        });
    }

    /// Adds something that did not come from the answer being written. It
    /// goes above it: the next piece of the answer is added to the last item.
    fn push_beside_reply(&mut self, item: ChatItem) {
        let at = match self.ai.items.last() {
            Some(
                ChatItem::Assistant {
                    streaming: true, ..
                }
                | ChatItem::Reasoning {
                    streaming: true, ..
                },
            ) => self.ai.items.len() - 1,
            _ => self.ai.items.len(),
        };
        self.ai.items.insert(at, item);
        self.ai.follow_tail = true;
    }

    pub(super) fn on_what_if_done(
        &mut self,
        result: Result<WhatIfResult, String>,
        cx: &mut Context<Self>,
    ) {
        self.release_index_test();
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
                // Runs in the workspace that was tested.
                self.ai.approval_target = Some(self.ws.key());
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
                    requires_mode: AccessMode::Write,
                });
                self.ai.what_if = Some(what_if);
                self.push_beside_reply(ChatItem::Assistant {
                    text: summary,
                    streaming: false,
                    meta: Some("hypopg sandbox reset".into()),
                    candidate_index: None,
                    conn: Some(self.ws.key()),
                    links: Vec::new(),
                });
            }
            Err(err) => self.push_beside_reply(ChatItem::Error {
                text: format!("hypopg: {err}"),
            }),
        }
        self.scroll_chat_to_end();
        cx.notify();
    }

    pub(super) fn approve_and_run_ai_card(&mut self, cx: &mut Context<Self>) {
        let Some(card) = self.ai.pending_approval.clone() else {
            return;
        };
        if let Some(target) = &self.ai.approval_target
            && *target != self.ws.key()
        {
            let why = format!(
                "This was proposed for {}. Switch to it to approve.",
                self.target_name(target)
            );
            self.warn(why, cx);
            return;
        }
        if let Err(err) = validate_approval_gate(&card, true, self.ws.access_mode) {
            self.warn(err.to_string(), cx);
            return;
        }
        let profile = self.ws.profile.clone().unwrap_or_else(|| "default".into());
        let db = self.database_name();
        if let Err(err) = audit(
            &self.env.state_store,
            &profile,
            &db,
            self.ws.access_mode,
            "ai_planner_approved",
            &card.sql,
        ) {
            self.log(format!("Audit log warning: {err}"));
        }
        self.ai.pending_approval = None;
        if self.run(card.sql, self.ws.access_mode, Origin::Maintenance, cx) {
            self.show_result_tab(ResultTab::Messages);
        }
    }
}

impl ChatTools {
    fn router_has_nexql(&self) -> bool {
        self.router.tools().iter().any(|t| t.server == "nexql")
    }
}

fn command_icon(cmd: &SlashCommand) -> gpui_kit::assets::IconName {
    use gpui_kit::assets::IconName as I;
    match &cmd.kind {
        CommandKind::Action(CommandAction::Clear) => I::Trash,
        CommandKind::Action(CommandAction::Model) => I::Cpu,
        CommandKind::Action(CommandAction::Mcp) => I::Plug,
        CommandKind::Action(CommandAction::Permissions) => I::ShieldCheck,
        CommandKind::Action(CommandAction::Rules) => I::BookOpen,
        CommandKind::Action(CommandAction::Rewind) => I::Undo2,
        CommandKind::Action(CommandAction::Compact) => I::ListCollapse,
        CommandKind::Action(_) => I::Sparkles,
        CommandKind::Prompt => I::Terminal,
    }
}

/// A one-line gist of tool arguments, and the SQL among them.
pub(super) fn tool_summary(input: &serde_json::Value) -> (String, Option<String>) {
    let sql = ["sql", "query", "statement"]
        .iter()
        .find_map(|k| input.get(*k).and_then(|v| v.as_str()))
        .map(str::to_string);
    let gist = match &sql {
        Some(sql) => sql.split_whitespace().collect::<Vec<_>>().join(" "),
        None => ["name", "object", "table", "pattern", "text", "target"]
            .iter()
            .find_map(|k| input.get(*k).and_then(|v| v.as_str()))
            .map(str::to_string)
            .unwrap_or_else(|| {
                let compact = input.to_string();
                if compact == "{}" || compact == "null" {
                    String::new()
                } else {
                    compact
                }
            }),
    };
    (truncate_chars(&gist, 110), sql)
}

pub(super) fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max).collect();
    cut.push('…');
    cut
}

/// The first line of the first question, as the chat's name.
pub(super) fn chat_title(first_message: &str) -> String {
    let line = first_message
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("New chat");
    truncate_chars(line.trim(), 60)
}

fn read_text_attachment(path: &Path) -> Result<String, String> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if ["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "pdf"].contains(&ext.as_str()) {
        return Err("images and PDFs cannot be attached yet; paste the text instead.".into());
    }
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a file.".into());
    }
    if meta.len() > MAX_ATTACH_BYTES {
        return Err(format!(
            "too large ({} KB, the limit is {} KB).",
            meta.len() / 1000,
            MAX_ATTACH_BYTES / 1000
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    String::from_utf8(bytes).map_err(|_| "not a text file.".into())
}

fn transcript_text(messages: &[AgentMessage]) -> String {
    let mut out = String::new();
    for m in messages {
        match m {
            AgentMessage::User(t) => {
                out.push_str(&format!("User: {}\n\n", truncate_chars(t, 3000)))
            }
            AgentMessage::Assistant {
                text, tool_calls, ..
            } => {
                if !text.is_empty() {
                    out.push_str(&format!("Assistant: {}\n\n", truncate_chars(text, 3000)));
                }
                for c in tool_calls {
                    out.push_str(&format!("(called tool {})\n", c.name));
                }
            }
            AgentMessage::ToolResult { name, content, .. } => {
                out.push_str(&format!(
                    "Tool {name} returned: {}\n\n",
                    truncate_chars(content, 800)
                ));
            }
        }
    }
    truncate_chars(&out, 60_000)
}

/// The turn itself. Runs on the Tokio runtime.
/// Sends an agent's events to the window, merging what has piled up so it
/// redraws less often. Ends when the returned sender is dropped.
fn forward_agent_events(
    forward_events: mpsc::UnboundedSender<UiEvent>,
    turn: u64,
) -> (
    mpsc::UnboundedSender<AgentEvent>,
    tokio::task::JoinHandle<()>,
) {
    let (agent_tx, mut agent_rx) = mpsc::unbounded_channel::<AgentEvent>();
    let forwarder = tokio::spawn(async move {
        while let Some(ev) = agent_rx.recv().await {
            let mut batch = vec![ev];
            while let Ok(next) = agent_rx.try_recv() {
                match (batch.last_mut(), next) {
                    (Some(AgentEvent::TextDelta(text)), AgentEvent::TextDelta(more))
                    | (Some(AgentEvent::ReasoningDelta(text)), AgentEvent::ReasoningDelta(more)) => {
                        text.push_str(&more)
                    }
                    (_, next) => batch.push(next),
                }
            }
            for ev in batch {
                let _ = forward_events.send(UiEvent::Chat {
                    turn,
                    event: ChatEvent::Agent(ev),
                });
            }
        }
    });
    (agent_tx, forwarder)
}

struct ExternalTurn<'a> {
    cfg: &'a nexql_ai::AiProviderConfig,
    user_text: &'a str,
    context: TurnContext,
    session: &'a mut AgentSession,
    scope: Option<crate::ext::ToolScope>,
    tool_profile: ToolProfile,
    /// The window and connection the question was asked in.
    here: (u64, WorkspaceKey),
    window: &'a mpsc::UnboundedSender<UiEvent>,
    rules: Option<&'a str>,
    events: &'a mpsc::UnboundedSender<AgentEvent>,
    cancel: &'a CancelToken,
    notes: &'a mut Vec<String>,
}

/// inspect_or_search and describe_object read a local index of the catalog. Builds
/// it the first time this database is used so the assistant does not start
/// with nothing.
async fn ensure_index(
    session: &nexql_tools::ToolSession,
    backend: &NexqlToolsBackend,
    notes: &mut Vec<String>,
) {
    let Some(store) = session.index_store.clone() else {
        return;
    };
    let (id, database) = session.active_context().await;
    let base = store.base_dir(&id, &database);
    if matches!(store.read_manifest(&base), Ok(Some(_))) {
        return;
    }
    let built = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        backend.call("refresh_index", serde_json::json!({ "full": true })),
    )
    .await;
    match built {
        Ok(r) if !r.is_error => notes.push(format!("Indexed the schema of {database}.")),
        Ok(r) if r.content.contains("No objects found") => {}
        Ok(r) => {
            let detail = r
                .content
                .strip_prefix("[context ")
                .and_then(|rest| rest.split_once("]\n"))
                .map(|(_, body)| body)
                .unwrap_or(&r.content)
                .trim();
            notes.push(format!(
                "Could not index the schema: {}",
                detail.chars().take(200).collect::<String>()
            ));
        }
        Err(_) => notes.push("Indexing the schema is taking long; it continues without it.".into()),
    }
}

/// Serves this answer's tools on a socket in `dir` and says how the CLI
/// reaches it: this program's own `attach` bridge.
async fn serve_turn(
    turn: &mut ExternalTurn<'_>,
    dir: &Path,
) -> Result<(nexql_hub::ChildServer, McpLaunch), String> {
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    if !program.is_file() {
        return Err("the program was replaced by an update".into());
    }
    let database = match turn.scope.clone() {
        Some(scope) => {
            let session = crate::ext::read_only_tool_session(scope).await?;
            let router = || {
                nexql_tools::ToolRouter::new(session.clone())
                    .with_profile(turn.tool_profile)
                    .with_access_ceiling(AccessMode::Read)
                    .with_managed_extension(true)
            };
            let indexer = NexqlToolsBackend::new(Arc::new(router()));
            ensure_index(&session, &indexer, turn.notes).await;
            let router = router();
            let (profile, database) = session.active_context().await;
            let context = nexql_hub::McpSessionContext::new("chat", Some(profile), Some(database));
            Some(Arc::new(nexql_hub::ScopedToolBackend::new(session, router, context)) as Arc<_>)
        }
        None => None,
    };
    let cancel = turn.cancel.clone();
    let window = turn.window.clone();
    let (seq, key) = turn.here.clone();
    let backend = ControlBackend::new(
        // Ask and Plan change nothing, through the window or the database.
        ControlClient::new(turn.cfg.kind.label(), move || !cancel.is_cancelled())
            .locked_by(turn.session.policy.lock.clone()),
        database,
        move |call| window.send(UiEvent::Control(call)).is_ok(),
    )
    .at(seq, key);
    let socket = nexql_hub::child_address(dir);
    let server =
        nexql_hub::ChildServer::bind(&socket, Arc::new(backend)).map_err(|e| e.to_string())?;
    Ok((
        server,
        McpLaunch {
            command: program.to_string_lossy().into_owned(),
            args: vec![
                "attach".into(),
                "--socket".into(),
                socket.to_string_lossy().into_owned(),
            ],
        },
    ))
}

/// One question answered by an agent CLI, with this app or `nexql-mcp` as its
/// tools.
async fn run_external(mut turn: ExternalTurn<'_>) -> Result<StopReason, String> {
    let cfg = turn.cfg;
    // Holds the MCP config and password file; removed when this returns.
    let mut builder = tempfile::Builder::new();
    builder.prefix("nexql-agent-");
    // For this user alone: it holds the window's socket.
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let dir = builder.tempdir().map_err(|e| e.to_string())?;
    let has_database = turn.scope.is_some();
    // The window's commands and the database tools, served by this app for as
    // long as the answer takes.
    let (_server, mut mcp) = match serve_turn(&mut turn, dir.path()).await {
        Ok((server, launch)) => (Some(server), Some(launch)),
        Err(why) => {
            tracing::info!("agent CLI uses nexql-mcp instead of this app: {why}");
            (None, None)
        }
    };
    let drives_app = mcp.is_some();
    let agent_mode = turn.session.mode == AgentMode::Agent;
    if mcp.is_none() && has_database && !agent_mode {
        // nexql-mcp offers its write tools too, and this app cannot hold
        // them back.
        turn.notes.push(
            "Answering without database tools: this app could not serve them read-only. Restarting NexQL usually fixes it."
                .into(),
        );
    } else if mcp.is_none()
        && let Some(scope) = &turn.scope
    {
        let path = scope
            .write_mcp_config(dir.path())
            .map_err(|e| format!("Could not prepare the database tools: {e}"))?;
        mcp = resolve_mcp(vec![
            "--config".into(),
            path.to_string_lossy().into_owned(),
            "--profile".into(),
            scope.profile.clone(),
            "--access-mode".into(),
            "read".into(),
            "--tools".into(),
            cfg.tool_profile.clone(),
            "--stdio".into(),
        ]);
        if mcp.is_none() {
            turn.notes.push(
                "Answering without database tools: install nexql-mcp or Node.js (npx).".into(),
            );
        }
    }

    let mut context = turn.context;
    let has_tools = has_database && mcp.is_some();
    context.tools = has_tools;
    let message = format!("{}\n\n{}", render_turn_context(&context), turn.user_text);
    let mut system = String::from(
        "You are NexQL Bot, the PostgreSQL assistant inside NexQL Desktop. Answer in Markdown \
         and put SQL in ```sql blocks.",
    );
    if drives_app {
        system.push_str(
            " The tools whose names start with `app_` drive the NexQL window the person is \
             looking at: open pages and objects, write SQL into the editor, run it. Use them when \
             the person asks for something to be done in the app, such as opening a connection, a \
             database, a table or a notebook: look the name up with app_list_connections, \
             app_list_databases or app_list_notebooks first.",
        );
        system.push_str(if agent_mode {
            " The ones that change something ask the person first, and app_run_sql is the way to \
             run a change."
        } else {
            " This chat is read-only: no tool here changes anything, so never say that a change \
             was made."
        });
    }
    if let Some(rules) = turn.rules {
        system.push_str("\n\n## Project rules\n\n");
        system.push_str(rules);
    }
    let prompt = render_prompt(&system, &turn.session.messages, &message, has_tools);
    let invocation = build_invocation(&CliRequest {
        kind: cfg.kind,
        program: cfg.program(),
        model: &cfg.effective_model(),
        prompt: &prompt,
        mcp: mcp.as_ref(),
        dir: dir.path(),
    })
    .map_err(|e| e.to_string())?;
    let outcome = run_cli(
        cfg.kind,
        invocation,
        turn.events,
        turn.cancel,
        cfg.agentic_max_steps.max(1),
    )
    .await
    .map_err(|e| e.to_string())?;
    turn.session.messages.push(AgentMessage::User(message));
    turn.session.messages.push(AgentMessage::Assistant {
        text: outcome.text,
        tool_calls: Vec::new(),
        reasoning_items: Vec::new(),
    });
    Ok(outcome.stop)
}

async fn run_turn(plan: TurnPlan, events: mpsc::UnboundedSender<UiEvent>) {
    let TurnPlan {
        cfg,
        user_text,
        mut context,
        mut session,
        scope,
        access,
        tool_profile,
        cache_key,
        cached,
        mcp,
        mcp_configs,
        rules,
        cancel,
        turn,
        here,
    } = plan;
    let mut notes: Vec<String> = Vec::new();

    if cfg.kind.is_cli() {
        let (agent_tx, forwarder) = forward_agent_events(events.clone(), turn);
        let result = run_external(ExternalTurn {
            cfg: &cfg,
            user_text: &user_text,
            context,
            session: &mut session,
            scope,
            tool_profile,
            here,
            window: &events,
            rules: rules.as_deref(),
            events: &agent_tx,
            cancel: &cancel,
            notes: &mut notes,
        })
        .await;
        drop(agent_tx);
        let _ = forwarder.await;
        let _ = events.send(UiEvent::Chat {
            turn,
            event: ChatEvent::Done(Box::new(TurnDone {
                session,
                result,
                tools: None,
                mcp: None,
                notes,
                model: cfg.effective_model(),
            })),
        });
        return;
    }

    let mcp = match mcp {
        Some(hub) => Some(hub),
        None if mcp_configs.is_empty() => None,
        None => Some(Arc::new(McpHub::start(&mcp_configs).await)),
    };
    if let Some(hub) = &mcp
        && !mcp_configs.is_empty()
    {
        for (name, status) in hub.status() {
            if let nexql_ai::agent::ServerStatus::Failed(why) = status {
                notes.push(format!("MCP server {name} did not start: {why}"));
            }
        }
    }

    let (tools, fresh) = match cached {
        Some(t) => (t, None),
        None => {
            let mut backends: Vec<Arc<dyn ToolBackend>> = Vec::new();
            if let Some(scope) = scope {
                match crate::ext::read_only_tool_session(scope).await {
                    Ok(tool_session) => {
                        let router = nexql_tools::ToolRouter::new(tool_session.clone())
                            .with_profile(tool_profile)
                            .with_access_ceiling(access)
                            .with_managed_extension(true);
                        let backend = Arc::new(NexqlToolsBackend::new(Arc::new(router)));
                        ensure_index(&tool_session, &backend, &mut notes).await;
                        backends.push(backend);
                    }
                    Err(why) => notes.push(format!(
                        "Could not open the database tools ({why}). Answering without them."
                    )),
                }
            }
            if let Some(hub) = &mcp {
                backends.push(hub.clone() as Arc<dyn ToolBackend>);
            }
            // The assistant can drive the window. Calls travel to the window's
            // own thread; the forwarder ends when this backend is dropped.
            let (app_tx, mut app_rx) = mpsc::unbounded_channel::<nexql_ai::agent::AppRequest>();
            let app_events = events.clone();
            tokio::spawn(async move {
                while let Some(request) = app_rx.recv().await {
                    if app_events.send(UiEvent::AppCommand(request)).is_err() {
                        break;
                    }
                }
            });
            backends.push(Arc::new(nexql_ai::agent::AppControlBackend::new(
                super::agent_ui::app_command_tools(),
                app_tx,
            )));
            let tools = ChatTools {
                key: cache_key,
                router: ToolRouter::new(backends),
            };
            (tools.clone(), Some(tools))
        }
    };

    let has_tools = !tools.router.tools().is_empty();
    context.tools = has_tools;
    session.config.system_prompt = system_prompt(has_tools, rules.as_deref());
    let message = format!("{}\n\n{}", render_turn_context(&context), user_text);

    let key = super::ai_setup::key_for(&cfg, "").await;
    let completer = HttpCompleter {
        idle_timeout: HttpCompleter::default_idle_timeout(cfg.kind),
        cfg: cfg.clone(),
        explicit_api_key: key,
    };

    let (agent_tx, forwarder) = forward_agent_events(events.clone(), turn);
    let (ask_tx, mut ask_rx) = mpsc::unbounded_channel::<ApprovalRequest>();
    let ask_events = events.clone();
    let asker = tokio::spawn(async move {
        while let Some(req) = ask_rx.recv().await {
            let _ = ask_events.send(UiEvent::Chat {
                turn,
                event: ChatEvent::Approval(req),
            });
        }
    });

    let approver = ChannelApprover { requests: ask_tx };
    let result = session
        .run_turn(
            &message,
            &completer,
            &tools.router,
            &approver,
            &agent_tx,
            &cancel,
        )
        .await
        .map_err(|e| e.to_string());
    drop(agent_tx);
    drop(approver);
    let _ = forwarder.await;
    let _ = asker.await;

    let _ = events.send(UiEvent::Chat {
        turn,
        event: ChatEvent::Done(Box::new(TurnDone {
            session,
            result,
            tools: fresh,
            mcp,
            notes,
            model: cfg.effective_model(),
        })),
    });
}

/// Keeps the `Change` hook out of the constructor's way: redraw so the
/// pop-up follows the text, and reset its highlight.
pub(super) fn composer_changed(
    app: &mut NexqlDesktopApp,
    event: &InputEvent,
    cx: &mut Context<NexqlDesktopApp>,
) {
    if matches!(event, InputEvent::Change) {
        app.ai.popup_index = 0;
        app.ai.popup_off = false;
        // `@` offers its objects, and the answer may name them.
        app.want_schema();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn summarizes_tool_arguments() {
        let (gist, sql) = tool_summary(&json!({"sql": "SELECT  *\nFROM orders"}));
        assert_eq!(gist, "SELECT * FROM orders");
        assert_eq!(sql.as_deref(), Some("SELECT  *\nFROM orders"));
        let (gist, sql) = tool_summary(&json!({"name": "orders"}));
        assert_eq!((gist.as_str(), sql), ("orders", None));
        assert_eq!(tool_summary(&json!({})).0, "");
    }

    #[test]
    fn titles_a_chat_from_its_first_line() {
        assert_eq!(
            chat_title("\n  why is this slow?\nmore"),
            "why is this slow?"
        );
        assert!(chat_title(&"x".repeat(200)).chars().count() <= 61);
    }

    #[test]
    fn rejects_binary_and_oversized_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("a.png");
        std::fs::write(&png, b"x").unwrap();
        assert!(read_text_attachment(&png).is_err());
        let bin = dir.path().join("b.dat");
        std::fs::write(&bin, [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(read_text_attachment(&bin).unwrap_err(), "not a text file.");
        let ok = dir.path().join("c.sql");
        std::fs::write(&ok, "select 1;").unwrap();
        assert_eq!(read_text_attachment(&ok).unwrap(), "select 1;");
    }

    #[test]
    fn transcript_round_trips() {
        let t = Transcript {
            items: vec![
                ChatItem::User {
                    text: "hi".into(),
                    refs: vec![],
                    conn: None,
                },
                ChatItem::Tool {
                    call_id: "1".into(),
                    name: "run_select".into(),
                    summary: "x".into(),
                    input: "{}".into(),
                    sql: None,
                    status: ToolStatus::Done,
                    output: "ok".into(),
                    ms: Some(12),
                },
            ],
            messages: vec![AgentMessage::User("hi".into())],
            mode: AgentMode::Agent,
        };
        let json = serde_json::to_string(&t).unwrap();
        let back: Transcript = serde_json::from_str(&json).unwrap();
        assert_eq!(back.items.len(), 2);
        assert_eq!(back.mode, AgentMode::Agent);
    }
}
