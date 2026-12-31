//! Lets an agent outside the app drive the window over MCP (ADR-012).
//!
//! The commands are the built-in assistant's own ([`app_command_tools`]),
//! offered by [`ControlBackend`] under an `app_` prefix. A call travels to
//! the window, which refuses it, performs it, or shows a card and performs it
//! when the person allows it. The decision and the action happen in one step
//! on the window's thread, so nothing can change in between.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, SystemNotification, Window, div, px,
};
use nexql_ai::agent::{
    AppRequest, ReadOnlyLock, ToolDef, ToolResult, find_sensitive, scrub_output, tool_is_read_only,
};
use nexql_policy::AccessMode;
use nexql_proto::{CallHandle, ToolAnnotations, ToolBackend, ToolCallResult, ToolDescriptor};
use nexql_tools::ToolName;
use serde_json::Value;
use tokio::sync::oneshot;
use uuid::Uuid;

use super::agent_ui::{
    app_command_tools, is_asking_action, is_quiet, switched, text, works_anywhere,
};
use super::conn_workspace::WorkspaceKey;
use super::{NexqlDesktopApp, windows};
use crate::access::FollowsFocus as _;
use crate::kit::{Btn, zpx};
use crate::profiles::mode_label;

/// How long a card waits for the person.
const ASK_FOR: Duration = Duration::from_secs(120);
/// How long the window gets to perform a command.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(90);

const READ_ONLY_CHAT: &str = "the chat is in Ask or Plan mode, which changes nothing. Describe the \
     change instead; the person can switch to Agent mode to run it.";

/// An agent outside the app, on one connection.
pub(crate) struct ControlClient {
    /// What the person sees it called.
    pub label: String,
    allowed: Box<dyn Fn() -> bool + Send + Sync>,
    /// Engaged while it may change nothing: the chat's Ask and Plan modes.
    lock: ReadOnlyLock,
    /// The window and connection it last saw or used.
    at: Mutex<Option<(u64, WorkspaceKey)>>,
}

impl ControlClient {
    /// `allowed` is asked before every command.
    pub fn new(
        label: impl Into<String>,
        allowed: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            allowed: Box::new(allowed),
            lock: ReadOnlyLock::default(),
            at: Mutex::new(None),
        }
    }

    /// Follows the mode of the chat this agent answers.
    pub fn locked_by(mut self, lock: ReadOnlyLock) -> Self {
        self.lock = lock;
        self
    }

    pub(super) fn is_at(&self, window: u64, key: WorkspaceKey) {
        if let Ok(mut at) = self.at.lock() {
            *at = Some((window, key));
        }
    }

    /// Why the window is not where this agent believes it is, if so.
    pub(super) fn moved(&self, window: u64, key: &WorkspaceKey) -> Option<String> {
        let at = self.at.lock().ok()?;
        let (seen_window, seen_key) = at.as_ref()?;
        if seen_key != key {
            Some(switched(seen_key, key))
        } else if *seen_window != window {
            Some("the person moved to another window. Call app_state before going on.".into())
        } else {
            None
        }
    }
}

/// One command on its way to a window.
pub(crate) struct ControlCall {
    pub client: Arc<ControlClient>,
    pub name: String,
    pub args: Value,
    /// Whether the person decides first.
    pub asks: bool,
    /// Already refused outside the window: it only goes in the audit log.
    pub refused: Option<&'static str>,
    pub reply: oneshot::Sender<ToolResult>,
}

/// Takes a call to a window; false when there is none.
type Sink = Box<dyn Fn(ControlCall) -> bool + Send + Sync>;

/// The name a command has outside the app, where it sits beside the database
/// tools.
fn exposed(name: &str) -> String {
    if name.starts_with("app_") {
        name.to_string()
    } else {
        format!("app_{name}")
    }
}

/// The window's commands as MCP tools, next to the database tools if given.
pub(crate) struct ControlBackend {
    client: Arc<ControlClient>,
    tools: Vec<ToolDef>,
    database: Option<Arc<dyn ToolBackend>>,
    sink: Sink,
}

impl ControlBackend {
    pub fn new(
        client: ControlClient,
        database: Option<Arc<dyn ToolBackend>>,
        sink: impl Fn(ControlCall) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            client: Arc::new(client),
            tools: app_command_tools(),
            database,
            sink: Box::new(sink),
        }
    }

    /// Starts out where the person was when they asked.
    pub(super) fn at(self, window: u64, key: WorkspaceKey) -> Self {
        self.client.is_at(window, key);
        self
    }

    /// Whether the mode lets this tool, by its name outside the app, run now.
    /// A name nobody knows may change something.
    fn mode_allows(&self, name: &str) -> bool {
        if !self.client.lock.is_engaged() {
            return true;
        }
        match self.tools.iter().find(|t| exposed(&t.name) == name) {
            Some(tool) => tool.read_only,
            None => ToolName::parse(name).is_some_and(tool_is_read_only),
        }
    }

    async fn control(&self, tool: &ToolDef, args: Value) -> ToolResult {
        if !(self.client.allowed)() {
            return ToolResult::err(
                "this program may not control the app. The person can allow it in Settings, Integrations.",
            );
        }
        if let Some(why) = find_sensitive(&args) {
            let (reply, _) = oneshot::channel();
            // Without the arguments: they hold the secret.
            (self.sink)(ControlCall {
                client: Arc::clone(&self.client),
                name: tool.name.clone(),
                args: Value::Null,
                asks: false,
                refused: Some("secret"),
                reply,
            });
            return ToolResult::err(format!("refused: {why}"));
        }
        let asks = !tool.read_only;
        let (reply, answer) = oneshot::channel();
        let sent = (self.sink)(ControlCall {
            client: Arc::clone(&self.client),
            name: tool.name.clone(),
            args,
            asks,
            refused: None,
            reply,
        });
        if !sent {
            return ToolResult::err("the window is closed");
        }
        let limit = if asks {
            ASK_FOR + ANSWER_TIMEOUT
        } else {
            ANSWER_TIMEOUT
        };
        match tokio::time::timeout(limit, answer).await {
            Ok(Ok(result)) => ToolResult {
                content: scrub_output(&result.content),
                ..result
            },
            Ok(Err(_)) => ToolResult::err("the window did not answer"),
            Err(_) => ToolResult::err("the window took too long to answer"),
        }
    }
}

#[async_trait]
impl ToolBackend for ControlBackend {
    async fn list_tools(&self) -> Vec<ToolDescriptor> {
        let mut out = match &self.database {
            Some(database) => database.list_tools().await,
            None => Vec::new(),
        };
        if (self.client.allowed)() {
            out.extend(self.tools.iter().map(|t| ToolDescriptor {
                name: exposed(&t.name),
                title: String::new(),
                output_schema: None,
                description: t.description.clone(),
                input_schema: t.input_schema.clone(),
                annotations: Some(ToolAnnotations {
                    read_only_hint: Some(t.read_only),
                    destructive_hint: Some(!t.read_only),
                    idempotent_hint: Some(false),
                    open_world_hint: Some(false),
                }),
            }));
        }
        out.retain(|t| self.mode_allows(&t.name));
        out
    }

    async fn call_tool_cancellable(
        &self,
        name: &str,
        arguments: Value,
        handle: CallHandle,
    ) -> ToolCallResult {
        let ours = self.tools.iter().any(|t| exposed(&t.name) == name);
        match &self.database {
            Some(database) if !ours && self.mode_allows(name) => {
                database
                    .call_tool_cancellable(name, arguments, handle)
                    .await
            }
            _ => self.call_tool(name, arguments).await,
        }
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> ToolCallResult {
        if !self.mode_allows(name) {
            return ToolCallResult {
                text: format!("`{name}` was not run: {READ_ONLY_CHAT}"),
                structured: None,
                is_error: true,
            };
        }
        let result = match self.tools.iter().find(|t| exposed(&t.name) == name) {
            Some(tool) => self.control(tool, arguments).await,
            None => match &self.database {
                Some(database) => return database.call_tool(name, arguments).await,
                None => ToolResult::err(format!("unknown tool `{name}`")),
            },
        };
        ToolCallResult {
            text: result.content,
            structured: None,
            is_error: result.is_error,
        }
    }
}

/// What the person was shown. Allowing it only counts while this still holds.
#[derive(Debug, Clone, PartialEq)]
struct Shown {
    key: WorkspaceKey,
    mode: AccessMode,
    /// For a command that acts on a tab.
    tab: Option<Uuid>,
    /// The SQL it runs or writes.
    sql: Option<String>,
    /// The connection form it tests or saves, secrets left out.
    form: Option<String>,
    /// The settings of the saved connection it names.
    profile: Option<u64>,
    /// The query it stops, or the result it exports or edits.
    target: Option<String>,
}

/// A call waiting for the person's answer.
pub(super) struct ControlAsk {
    /// So that a click lands on the card it was drawn on.
    id: Uuid,
    call: ControlCall,
    shown: Shown,
    since: Instant,
}

impl NexqlDesktopApp {
    pub(super) fn on_control_call(
        &mut self,
        call: ControlCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.expire_control_ask();
        if call.refused.is_some() {
            self.audit_app_command(
                &call.name,
                &call.args,
                Some("refused"),
                Some(&call.client.label),
            );
            return;
        }
        if let Some(why) = self.control_refusal(&call, cx) {
            if !is_quiet(&call.name) {
                self.audit_app_command(
                    &call.name,
                    &call.args,
                    Some("refused"),
                    Some(&call.client.label),
                );
            }
            let _ = call.reply.send(ToolResult::err(why));
            return;
        }
        if !call.asks {
            self.perform_control(call, window, cx);
            return;
        }
        if !window.is_window_active() {
            // Never the statement: a lock screen would show it.
            cx.show_system_notification(SystemNotification {
                tag: "nexql-control".into(),
                title: "An agent is waiting for you".into(),
                body: format!("{} asks to do something in NexQL.", call.client.label).into(),
                actions: Vec::new(),
            });
        }
        self.control_ask = Some(ControlAsk {
            id: Uuid::new_v4(),
            shown: self.control_shown(&call.name, &call.args, cx),
            call,
            since: Instant::now(),
        });
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let waiting = this.update(cx, |app, cx| {
                    if app.expire_control_ask() {
                        cx.notify();
                    }
                    app.control_ask.is_some()
                });
                if !waiting.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn control_refusal(&self, call: &ControlCall, cx: &Context<Self>) -> Option<String> {
        if self.strict_privacy() {
            return Some("agents cannot control the app in HIPAA strict mode.".into());
        }
        if !(call.client.allowed)() {
            return Some("the person turned off control of the app.".into());
        }
        if call.asks && call.client.lock.is_engaged() {
            return Some(READ_ONLY_CHAT.into());
        }
        if is_quiet(&call.name) {
            return None;
        }
        // Otherwise a call that needs no answer could change what the person
        // is being asked about.
        // In any window: they share connections and settings.
        if self.control_ask.is_some()
            || windows::others(self.seq, cx)
                .iter()
                .any(|(_, other)| other.read(cx).control_ask.is_some())
        {
            return Some(
                "the person is still deciding about an earlier request. Try again later.".into(),
            );
        }
        // The card would be titled with whatever the agent wrote.
        if call.name == "app_action" && !is_asking_action(text(&call.args, "id").unwrap_or("")) {
            return Some("unknown id, or one that needs no approval. Use app_list_actions.".into());
        }
        if call.name == "run_notebook_cell"
            && let Some(why) = self.notebook_elsewhere()
        {
            return Some(why);
        }
        if works_anywhere(&call.name) {
            return None;
        }
        call.client.moved(self.seq, &self.ws.key())
    }

    fn perform_control(&mut self, call: ControlCall, window: &mut Window, cx: &mut Context<Self>) {
        let ControlCall {
            client,
            name,
            args,
            reply,
            ..
        } = call;
        let request = AppRequest { name, args, reply };
        self.run_app_command_for(Some(&client), request, window, cx);
    }

    /// Reads the arguments the way the command itself will.
    fn control_shown(&self, name: &str, args: &Value, cx: &Context<Self>) -> Shown {
        let index = args.get("index").and_then(Value::as_u64);
        let id = text(args, "id").unwrap_or("");
        let sql = match name {
            "run_sql" | "editor_set_sql" => {
                args.get("sql").and_then(Value::as_str).map(str::to_string)
            }
            // Run takes the selection or the statement at the caret.
            "app_action" if id == "run_query" => Some(self.sql_to_run(cx)),
            "app_action" if id == "save_query" => Some(self.editor.read(cx).value().to_string()),
            "run_notebook_cell" => index
                .and_then(|i| self.notebook.cells.get(i as usize))
                .map(|c| c.cell.value.clone()),
            _ => None,
        };
        let tab = match name {
            "close_tab" => index.map(|i| i as usize),
            "app_action" | "editor_set_sql" => Some(self.active_tab),
            _ => None,
        };
        let form = matches!(name, "test_connection_form" | "save_connection_form")
            .then(|| self.connection_form_summary(cx))
            .flatten();
        let profile = match name {
            "connect_connection" | "delete_connection" | "set_default_connection" => {
                self.require_connection_name(args).ok()
            }
            _ => None,
        }
        .map(|name| self.settings_fingerprint(&name));
        let target = match (name, id) {
            ("app_action", "cancel_query") => self.ws.running.as_ref().map(|r| r.id.to_string()),
            ("app_action", "export_csv" | "export_json" | "toggle_row_editing") => {
                let results = self.ws.pane.table.read(cx).delegate();
                let columns: Vec<&str> = results.schema().iter().map(|c| c.name.as_str()).collect();
                Some(format!(
                    "{} {} {columns:?}",
                    self.ws.pane.results_gen,
                    results.total_rows()
                ))
            }
            _ => None,
        };
        Shown {
            key: self.ws.key(),
            mode: self.ws.access_mode,
            tab: tab.and_then(|i| self.tabs.get(i)).map(|t| t.id),
            sql,
            form,
            profile,
            target,
        }
    }

    /// What the open connection dialog holds, except the password: the person
    /// types that while the card waits.
    fn connection_form_summary(&self, cx: &Context<Self>) -> Option<String> {
        let form = &self.conn_form;
        if !form.open {
            return None;
        }
        let mut lines = vec![match &form.editing_profile {
            Some(name) => format!("changes the saved connection: {name}"),
            None => "adds a new connection".to_string(),
        }];
        let mut add = |label: &str, value: &str| {
            if !value.is_empty() {
                lines.push(format!("{label}: {value}"));
            }
        };
        add("platform", form.preset.label());
        add("environment", &form.environment);
        add("access mode", &form.access_mode);
        add("pooler mode", &form.pooler_mode);
        add("sslmode", &form.sslmode);
        add("sign-in", form.sign_in.label());
        add("ssh tunnel", if form.ssh_enabled { "on" } else { "off" });
        add("proxy", if form.proxy_enabled { "on" } else { "off" });
        for (label, input) in [
            ("name", &form.name_input),
            ("folder", &form.group_input),
            ("tags", &form.tags_input),
            ("host", &form.host_input),
            ("port", &form.port_input),
            ("database", &form.database_input),
            ("user", &form.username_input),
            ("root certificate", &form.sslrootcert_input),
            ("client certificate", &form.sslcert_input),
            ("client key", &form.sslkey_input),
            ("ssh host", &form.ssh_host_input),
            ("ssh port", &form.ssh_port_input),
            ("ssh user", &form.ssh_user_input),
            ("ssh key", &form.ssh_key_input),
            ("ssh jump", &form.ssh_jump_input),
            ("aws region", &form.aws_region_input),
            ("aws profile", &form.aws_profile_input),
            ("proxy host", &form.proxy_host_input),
            ("proxy port", &form.proxy_port_input),
            ("proxy user", &form.proxy_user_input),
            ("max rows", &form.max_rows_input),
            ("statement timeout", &form.statement_timeout_input),
        ] {
            add(label, input.read(cx).value().as_ref());
        }
        Some(lines.join("\n"))
    }

    /// Drops a card that nobody answered, or whose agent has gone or lost its
    /// permission. Returns whether it did.
    fn expire_control_ask(&mut self) -> bool {
        let Some(ask) = &self.control_ask else {
            return false;
        };
        let why = if ask.call.reply.is_closed() || !(ask.call.client.allowed)() {
            "the request was withdrawn."
        } else if ask.call.client.lock.is_engaged() {
            READ_ONLY_CHAT
        } else if self.strict_privacy() {
            "agents cannot control the app in HIPAA strict mode."
        } else if ask.since.elapsed() >= ASK_FOR {
            "the person did not answer in time."
        } else {
            return false;
        };
        self.refuse_control_ask("expired", why);
        true
    }

    fn refuse_control_ask(&mut self, how: &str, why: &str) {
        if let Some(ask) = self.control_ask.take() {
            let call = ask.call;
            self.audit_app_command(&call.name, &call.args, Some(how), Some(&call.client.label));
            let _ = call.reply.send(ToolResult::err(why));
        }
    }

    #[cfg(test)]
    pub(super) fn control_ask_sql(&self) -> Option<&str> {
        self.control_ask.as_ref()?.shown.sql.as_deref()
    }

    /// The person's click on the card with this id. A card that has been
    /// replaced since it was drawn takes no answer.
    fn answer_control_card(
        &mut self,
        id: Uuid,
        allow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.control_ask.as_ref().is_some_and(|ask| ask.id == id) {
            self.answer_control(allow, window, cx);
        }
    }

    /// The person's answer to the card.
    pub(super) fn answer_control(
        &mut self,
        allow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        if !allow {
            self.refuse_control_ask("declined", "the person declined.");
            return;
        }
        if self.expire_control_ask() {
            return;
        }
        let Some(ask) = &self.control_ask else {
            return;
        };
        if self.control_shown(&ask.call.name, &ask.call.args, cx) != ask.shown {
            let why =
                "the app changed while the person was deciding. Call app_state and ask again.";
            self.refuse_control_ask("stale", why);
            self.warn(
                "Not done: the connection, tab or SQL changed after the agent asked.",
                cx,
            );
            return;
        }
        if let Some(ask) = self.control_ask.take() {
            self.perform_control(ask.call, window, cx);
        }
    }

    pub(super) fn render_control_ask(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ask = self.control_ask.as_ref()?;
        let ControlCall {
            client, name, args, ..
        } = &ask.call;
        let id = ask.id;
        let what = match name.as_str() {
            "app_action" => text(args, "id").unwrap_or(name),
            other => other,
        }
        .replace('_', " ");
        let on = format!(
            "On {} in {} mode.",
            self.target_name(&ask.shown.key),
            mode_label(ask.shown.mode)
        );
        let tab = ask
            .shown
            .tab
            .and_then(|id| self.tabs.iter().find(|t| t.id == id))
            .map(|t| format!(" Tab: {}.", t.title))
            .unwrap_or_default();
        let body = match ask.shown.sql.as_ref().or(ask.shown.form.as_ref()) {
            Some(text) => visible(text),
            None => visible(&serde_json::to_string_pretty(args).unwrap_or_default()),
        };
        let card = self.ask_card(
            format!("Allow {} to: {what}?", client.label),
            format!("{on}{tab}"),
            body,
            ask.shown.sql.is_some(),
            cx,
        );
        Some(
            v_flex()
                .id("control-ask")
                .debug_selector(|| "control-ask".into())
                // Clicks must not reach what is underneath.
                .occlude()
                .w_full()
                .gap_2()
                .p_2()
                .rounded(zpx(14.))
                .shadow_lg()
                .bg(self.c(self.palette.bg2))
                .border_1()
                .border_color(self.c(self.palette.border))
                .child(
                    // The whole statement can be read, however long.
                    div()
                        .id("control-ask-body")
                        .max_h(px(360.))
                        .scrolls("control-ask-body")
                        .child(card),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            self.button("control-decline", "Decline", Btn::Normal)
                                .debug_selector(|| "control-decline".into())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.answer_control_card(id, false, window, cx)
                                })),
                        )
                        .child(
                            self.button("control-allow", "Allow once", Btn::Primary)
                                .debug_selector(|| "control-allow".into())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.answer_control_card(id, true, window, cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// Writes out characters that would draw the text in another order, or not at
/// all: the person must read what runs.
fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hidden = (c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
            || matches!(c,
                '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}'
                | '\u{e0000}'..='\u{e007f}');
        if hidden {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::json;
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};

    use super::*;

    struct Database;

    #[async_trait]
    impl ToolBackend for Database {
        async fn list_tools(&self) -> Vec<ToolDescriptor> {
            ["run_select", "execute_sql"]
                .map(|name| ToolDescriptor {
                    name: name.into(),
                    title: String::new(),
                    output_schema: None,
                    description: String::new(),
                    input_schema: json!({"type": "object"}),
                    annotations: None,
                })
                .into()
        }
        async fn call_tool(&self, name: &str, _: Value) -> ToolCallResult {
            ToolCallResult {
                text: format!("database:{name}"),
                structured: None,
                is_error: false,
            }
        }
        /// Says that it was given the handle a cancel arrives on.
        async fn call_tool_cancellable(
            &self,
            name: &str,
            arguments: Value,
            _: CallHandle,
        ) -> ToolCallResult {
            let mut result = self.call_tool(name, arguments).await;
            result.text.push_str(" cancellable");
            result
        }
    }

    #[tokio::test]
    async fn a_cancel_reaches_the_database_tools_only() {
        let backend = ControlBackend::new(
            ControlClient::new("agent", || true),
            Some(Arc::new(Database)),
            |call| call.reply.send(ToolResult::ok(call.name)).is_ok(),
        );
        // Over the protocol: only the server makes the handle.
        let call = |id: u8, name: &str| {
            json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                   "params": {"name": name, "arguments": {}}})
        };
        let input = [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "t", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            call(2, "run_select"),
            call(3, "app_state"),
        ]
        .map(|message| format!("{message}\n"))
        .concat();
        let (mut client, server) = tokio::io::duplex(1024 * 1024);
        let (reader, writer) = tokio::io::split(server);
        let serving =
            tokio::spawn(nexql_proto::StdioServer::new(Arc::new(backend)).serve(reader, writer));
        client.write_all(input.as_bytes()).await.unwrap();
        let mut answers = tokio::io::BufReader::new(client).lines();
        let mut text = std::collections::BTreeMap::new();
        while text.len() < 2 {
            let line = answers.next_line().await.unwrap().expect("an answer");
            let answer: Value = serde_json::from_str(&line).unwrap();
            if let Some(id @ 2..) = answer["id"].as_u64() {
                text.insert(id, answer["result"]["content"][0]["text"].to_string());
            }
        }
        assert_eq!(text[&2], "\"database:run_select cancellable\"");
        assert!(!text[&3].contains("cancellable"), "{}", text[&3]);
        serving.abort();
    }

    #[test]
    fn outside_names_are_unique_and_clash_with_no_database_tool() {
        let names: std::collections::BTreeSet<String> = app_command_tools()
            .iter()
            .map(|t| exposed(&t.name))
            .collect();
        assert_eq!(names.len(), app_command_tools().len());
        assert!(names.iter().all(|n| n.starts_with("app_")));
        for tool in nexql_tools::ToolName::for_profile(nexql_tools::ToolProfile::Full) {
            assert!(!tool.as_str().starts_with("app_"));
        }
    }

    #[test]
    fn characters_that_hide_or_reorder_text_are_written_out() {
        assert_eq!(
            visible("select 'é';\n\tselect 2"),
            "select 'é';\n\tselect 2"
        );
        assert_eq!(
            visible("a\u{202e}b\u{200b}c\u{7}"),
            "a\\u{202e}b\\u{200b}c\\u{7}"
        );
    }

    #[tokio::test]
    async fn the_commands_come_and_go_with_the_permission() {
        let on = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&on);
        let backend = ControlBackend::new(
            ControlClient::new("agent", move || flag.load(Ordering::SeqCst)),
            Some(Arc::new(Database)),
            |call| call.reply.send(ToolResult::ok(call.name)).is_ok(),
        );
        assert_eq!(backend.list_tools().await.len(), 2);
        let refused = backend.call_tool("app_state", json!({})).await;
        assert!(refused.is_error, "{}", refused.text);

        on.store(true, Ordering::SeqCst);
        assert_eq!(
            backend.list_tools().await.len(),
            2 + app_command_tools().len()
        );
        let opened = backend
            .call_tool("app_open_object", json!({"name": "t"}))
            .await;
        assert_eq!(opened.text, "open_object");
        let select = backend.call_tool("run_select", json!({})).await;
        assert_eq!(select.text, "database:run_select");
        let secret = backend
            .call_tool("app_open_connection_form", json!({"password": "x"}))
            .await;
        assert!(secret.is_error, "{}", secret.text);

        on.store(false, Ordering::SeqCst);
        assert!(backend.call_tool("app_state", json!({})).await.is_error);
    }

    #[tokio::test]
    async fn a_read_only_chat_gets_no_command_that_asks() {
        let lock = ReadOnlyLock::default();
        let backend = ControlBackend::new(
            ControlClient::new("cli", || true).locked_by(lock.clone()),
            Some(Arc::new(Database)),
            |_| false,
        );
        let write = || backend.call_tool("execute_sql", json!({"sql": "x"}));
        assert!(!write().await.is_error, "Agent mode passes it on");
        // The person leaves Agent mode, also in the middle of an answer.
        lock.engage();
        for name in ["execute_sql", "apply_ddl", "set_approval_mode", "made_up"] {
            let refused = backend.call_tool(name, json!({})).await;
            assert!(refused.is_error, "{name}: {}", refused.text);
        }
        let select = backend.call_tool("run_select", json!({})).await;
        assert_eq!(select.text, "database:run_select");
        let names: Vec<String> = backend
            .list_tools()
            .await
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert!(names.contains(&"app_navigate".to_string()));
        assert!(names.contains(&"run_select".to_string()));
        assert!(!names.contains(&"execute_sql".to_string()));
        assert!(!names.contains(&"app_run_sql".to_string()));
        assert!(
            backend
                .call_tool("app_run_sql", json!({"sql": "x"}))
                .await
                .is_error
        );
    }
}
