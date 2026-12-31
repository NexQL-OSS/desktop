//! The agent loop: model → tool calls → results → model, until done.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nexql_state::PrivacyMode;
use serde_json::Value;
use tokio::sync::{mpsc::UnboundedSender, watch};

use super::backend::ToolRouter;
use super::permissions::{AgentMode, Decision, PermissionPolicy, Verdict};
use super::sse::{SseParser, StreamAccumulator};
use super::types::{
    AgentMessage, AssistantTurn, ImageAttachment, ToolCall, ToolDef, ToolResult, Usage,
};
use super::wire::{build_agent_request, parse_agent_response};
use crate::error::AiError;
use crate::privacy::{
    PrivacyBoundary, mask_row_data, redact_phi_patterns, wrap_untrusted_db_content,
};
use crate::provider::{
    AiClient, AiProviderConfig, AiProviderKind, Wire, resolve_effective_api_key,
};

/// Cooperative cancellation shared between the UI and a running turn.
#[derive(Clone)]
pub struct CancelToken {
    tx: Arc<watch::Sender<bool>>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self {
            tx: Arc::new(watch::channel(false).0),
        }
    }
    pub fn cancel(&self) {
        self.tx.send_replace(true);
    }
    pub fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }
    pub async fn cancelled(&self) {
        let mut rx = self.tx.subscribe();
        let _ = rx.wait_for(|v| *v).await;
    }
}

/// One model round-trip. Implemented over HTTP SSE in production, mocked in tests.
#[async_trait]
pub trait Completer: Send + Sync {
    async fn complete(
        &self,
        system_prompt: &str,
        messages: &[AgentMessage],
        tools: &[ToolDef],
        events: &UnboundedSender<AgentEvent>,
    ) -> Result<AssistantTurn, AiError>;
}

pub struct HttpCompleter {
    pub cfg: AiProviderConfig,
    pub explicit_api_key: Option<String>,
    /// Longest wait for the response to start and then between chunks.
    /// See [`HttpCompleter::default_idle_timeout`].
    pub idle_timeout: Duration,
}

impl HttpCompleter {
    pub fn new(cfg: AiProviderConfig) -> Self {
        let idle_timeout = Self::default_idle_timeout(cfg.kind);
        Self {
            cfg,
            explicit_api_key: None,
            idle_timeout,
        }
    }

    /// A local model may first have to load into memory, which can take
    /// minutes; a cloud provider that is silent this long is stuck.
    pub fn default_idle_timeout(kind: AiProviderKind) -> Duration {
        if kind.is_local() {
            Duration::from_secs(300)
        } else {
            Duration::from_secs(90)
        }
    }
}

#[async_trait]
impl Completer for HttpCompleter {
    async fn complete(
        &self,
        system_prompt: &str,
        messages: &[AgentMessage],
        tools: &[ToolDef],
        events: &UnboundedSender<AgentEvent>,
    ) -> Result<AssistantTurn, AiError> {
        let key = resolve_effective_api_key(&self.cfg, self.explicit_api_key.as_deref());
        let mut built =
            build_agent_request(&self.cfg, system_prompt, messages, tools, key.as_deref())?;
        // Enable SSE streaming per provider protocol.
        match self.cfg.wire() {
            Wire::OpenAiResponses => {
                built.body["stream"] = serde_json::json!(true);
            }
            Wire::OpenAiChat => {
                built.body["stream"] = serde_json::json!(true);
                // Some OpenAI-compatible servers reject `stream_options`.
                if !matches!(
                    self.cfg.kind,
                    AiProviderKind::Custom | AiProviderKind::Moonshot | AiProviderKind::LmStudio
                ) {
                    built.body["stream_options"] = serde_json::json!({"include_usage": true});
                }
            }
            Wire::Anthropic => {
                built.body["stream"] = serde_json::json!(true);
            }
            Wire::Gemini => {
                built.url = built
                    .url
                    .replace(":generateContent", ":streamGenerateContent?alt=sse");
            }
            Wire::None | Wire::Cli => {}
        }

        let mut parser = SseParser::default();
        let mut acc = StreamAccumulator::new(&self.cfg);
        let body = AiClient
            .post_stream(&built, self.idle_timeout, |chunk| {
                for ev in parser.push(chunk) {
                    let delta = acc.on_event(&ev);
                    if let Some(thought) = acc.take_reasoning() {
                        let _ = events.send(AgentEvent::ReasoningDelta(thought));
                    }
                    if let Some(delta) = delta {
                        let _ = events.send(AgentEvent::TextDelta(delta));
                    }
                }
            })
            .await?;
        if !body.event_stream {
            // The server ignored the stream flag and sent one JSON body.
            return parse_agent_response(&self.cfg, &body.text);
        }
        if let Some(ev) = parser.finish()
            && let Some(delta) = acc.on_event(&ev)
        {
            let _ = events.send(AgentEvent::TextDelta(delta));
        }
        acc.into_turn()
    }
}

/// Asks the user whether a tool call may run.
#[async_trait]
pub trait Approver: Send + Sync {
    async fn approve(&self, call: &ToolCall, def: &ToolDef) -> Decision;
}

/// A question to the person: may this tool call run? Answer on `reply`.
pub struct ApprovalRequest {
    pub call: ToolCall,
    pub def: ToolDef,
    pub reply: tokio::sync::oneshot::Sender<Decision>,
}

/// An [`Approver`] that forwards each question to the UI over a channel and
/// waits for the answer. A dropped reply counts as a refusal.
pub struct ChannelApprover {
    pub requests: UnboundedSender<ApprovalRequest>,
}

#[async_trait]
impl Approver for ChannelApprover {
    async fn approve(&self, call: &ToolCall, def: &ToolDef) -> Decision {
        let (reply, answer) = tokio::sync::oneshot::channel();
        let asked = self.requests.send(ApprovalRequest {
            call: call.clone(),
            def: def.clone(),
            reply,
        });
        if asked.is_err() {
            return Decision::Deny;
        }
        answer.await.unwrap_or(Decision::Deny)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// The model thinking aloud, from providers that stream it. Not part of
    /// the answer.
    ReasoningDelta(String),
    TextDelta(String),
    Text(String),
    ToolStarted(ToolCall),
    ToolFinished {
        call_id: String,
        name: String,
        /// What the model was given (redacted, clipped, wrapped).
        content: String,
        is_error: bool,
        /// PHI-like items redacted from the result.
        redacted: usize,
        /// One line for a step row: the result size, or the error's first line.
        summary: String,
    },
    Usage(Usage),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Done,
    MaxSteps,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub system_prompt: String,
    /// Most model rounds in one turn. Each round may call several tools.
    pub max_steps: usize,
    pub boundary: PrivacyBoundary,
    pub provider: crate::provider::AiProviderKind,
    /// Longest tool result passed to the model, in characters.
    pub max_result_chars: usize,
    /// Longest a single tool call may take before it is abandoned and the
    /// model is told it timed out.
    pub tool_timeout: Duration,
}

/// A sensible [`AgentConfig::tool_timeout`]: above the statement timeouts
/// agent sessions use, so it only fires when something below is stuck.
pub const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(60);

/// A sensible [`AgentConfig::max_result_chars`].
pub const DEFAULT_MAX_RESULT_CHARS: usize = 24_000;

/// A tool result after the privacy boundary.
struct Sanitized {
    result: ToolResult,
    redacted: usize,
    summary: String,
}

/// Cuts `text` to at most `max` characters, on a character boundary, and
/// says so.
pub fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        None => text.to_string(),
        Some((cut, _)) => format!(
            "{}\n… [truncated: {} of {} characters shown]",
            &text[..cut],
            max,
            text.chars().count()
        ),
    }
}

fn first_line(s: &str) -> String {
    let line = s.lines().next().unwrap_or_default().trim();
    if line.chars().count() > 80 {
        format!("{}…", line.chars().take(80).collect::<String>())
    } else {
        line.to_string()
    }
}

fn size_label(bytes: usize, redacted: usize) -> String {
    let size = if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    };
    if redacted > 0 {
        format!("{size} · {redacted} redacted")
    } else {
        size
    }
}

pub struct AgentSession {
    pub config: AgentConfig,
    pub mode: AgentMode,
    pub policy: PermissionPolicy,
    pub messages: Vec<AgentMessage>,
    pub usage: Usage,
}

fn target_scope_for_call(default_scope: &str, args: &Value) -> String {
    let conn = args
        .get("connection_id")
        .or_else(|| args.get("connectionId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let db = args
        .get("database")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (conn, db) {
        (Some(c), Some(d)) => format!("{c}/{d}"),
        (Some(c), None) => c.to_string(),
        (None, Some(d)) => format!("{default_scope}/{d}"),
        (None, None) => default_scope.to_string(),
    }
}

impl AgentSession {
    pub fn new(config: AgentConfig, policy: PermissionPolicy) -> Self {
        Self {
            config,
            mode: AgentMode::default(),
            policy,
            messages: Vec::new(),
            usage: Usage::default(),
        }
    }

    /// Redacts, size-caps and wraps a tool result before it reaches the
    /// model. Errors are wrapped too: a database error can quote values.
    fn sanitize(&self, def: Option<&ToolDef>, args: &Value, r: ToolResult) -> Sanitized {
        if r.local {
            let summary = first_line(&r.content);
            return Sanitized {
                result: r,
                redacted: 0,
                summary,
            };
        }
        // Under HIPAA-strict, row data is masked, never refused: the call
        // runs and the model sees the shape, counts and safe columns.
        // Catalog look-ups (information_schema, pg_catalog) hold no patient
        // data, so they stay open under HipaaStrict; see `catalog::is_catalog_only`.
        let catalog_read = def.is_some_and(|d| d.read_only)
            && super::catalog::sql_of(args).is_some_and(super::catalog::is_catalog_only);
        let (content, masked) = if self.config.boundary.mode == PrivacyMode::HipaaStrict
            && def.is_none_or(|d| d.returns_rows)
            && !catalog_read
        {
            let column = ["column", "columnName", "column_name"]
                .iter()
                .find_map(|k| args.get(*k).and_then(Value::as_str));
            mask_row_data(&r.content, column)
        } else {
            (r.content.clone(), 0)
        };
        let (text, patterns) = redact_phi_patterns(&content);
        let redacted = masked + patterns;
        let summary = if r.is_error {
            first_line(&text)
        } else {
            size_label(r.content.len(), redacted)
        };
        let src = def.map_or("tool", |d| d.name.as_str());
        let wrapped = wrap_untrusted_db_content(src, &clip(&text, self.config.max_result_chars));
        Sanitized {
            result: if r.is_error {
                ToolResult::err(wrapped)
            } else {
                ToolResult::ok(wrapped)
            },
            redacted,
            summary,
        }
    }

    /// Runs one user turn to completion (or cancel / step cap).
    pub async fn run_turn(
        &mut self,
        user_text: &str,
        completer: &dyn Completer,
        router: &ToolRouter,
        approver: &dyn Approver,
        events: &UnboundedSender<AgentEvent>,
        cancel: &CancelToken,
    ) -> Result<StopReason, AiError> {
        self.run_turn_with_images(
            user_text,
            Vec::new(),
            completer,
            router,
            approver,
            events,
            cancel,
        )
        .await
    }

    /// Runs one user turn with optional attached images.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_turn_with_images(
        &mut self,
        user_text: &str,
        images: Vec<ImageAttachment>,
        completer: &dyn Completer,
        router: &ToolRouter,
        approver: &dyn Approver,
        events: &UnboundedSender<AgentEvent>,
        cancel: &CancelToken,
    ) -> Result<StopReason, AiError> {
        self.config.boundary.check_provider(self.config.provider)?;
        let (clean, _) = redact_phi_patterns(user_text.trim());
        self.messages.push(if images.is_empty() {
            AgentMessage::User(clean)
        } else {
            AgentMessage::UserWithImages {
                text: clean,
                images,
            }
        });
        // Calls that failed in this turn, by name and arguments.
        let mut failed: HashMap<String, String> = HashMap::new();

        for _ in 0..self.config.max_steps.max(1) {
            if cancel.is_cancelled() {
                return Ok(StopReason::Cancelled);
            }
            let mode = self.policy.effective_mode(self.mode);
            let tools: Vec<ToolDef> = router
                .tools()
                .into_iter()
                .filter(|t| mode == AgentMode::Agent || t.read_only)
                .collect();

            let turn = tokio::select! {
                _ = cancel.cancelled() => return Ok(StopReason::Cancelled),
                r = completer.complete(&self.config.system_prompt, &self.messages, &tools, events) => r?,
            };
            self.usage.add(turn.usage);
            let _ = events.send(AgentEvent::Usage(turn.usage));
            if !turn.text.is_empty() {
                let _ = events.send(AgentEvent::Text(turn.text.clone()));
            }
            self.messages.push(AgentMessage::Assistant {
                text: turn.text,
                tool_calls: turn.tool_calls.clone(),
                reasoning_items: turn.reasoning_items.clone(),
            });
            if turn.tool_calls.is_empty() {
                return Ok(StopReason::Done);
            }

            let mut cancelled = false;
            for call in turn.tool_calls {
                let key = format!("{}\u{0}{}", call.name, call.input);
                let def = tools.iter().find(|t| t.name == call.name);
                let local = |msg: String| Sanitized {
                    summary: first_line(&msg),
                    result: ToolResult::local(msg, true),
                    redacted: 0,
                };
                let out = if cancelled || cancel.is_cancelled() {
                    cancelled = true;
                    local("cancelled by user".into())
                } else {
                    let _ = events.send(AgentEvent::ToolStarted(call.clone()));
                    match def {
                        None => local(format!(
                            "Tool `{}` is not available. Use only the tools offered in this \
                             conversation.",
                            call.name
                        )),
                        Some(d) => {
                            let call_scope = target_scope_for_call(&self.policy.scope, &call.input);
                            match self.policy.decide_for(d, self.mode, &call_scope) {
                                Verdict::Deny(why) => local(format!("blocked: {why}")),
                                verdict => {
                                    let decision = if verdict == Verdict::Ask {
                                        tokio::select! {
                                            _ = cancel.cancelled() => Decision::Deny,
                                            d = approver.approve(&call, d) => d,
                                        }
                                    } else {
                                        Decision::Allow
                                    };
                                    // The mode may have changed while the card waited.
                                    let revoked =
                                        match self.policy.decide_for(d, self.mode, &call_scope) {
                                            Verdict::Deny(why) => Some(why),
                                            _ => None,
                                        };
                                    match decision {
                                        _ if let Some(why) = revoked => {
                                            local(format!("blocked: {why}"))
                                        }
                                        Decision::Deny => local(if cancel.is_cancelled() {
                                            "cancelled by user".into()
                                        } else {
                                            "the user declined to run this tool".into()
                                        }),
                                        other => {
                                            if other == Decision::AllowSession {
                                                self.policy.allow_for_session_for(d, &call_scope);
                                            }
                                            if let Some(prev) = failed.get(&key) {
                                                // Same call, same arguments: it would fail the same
                                                // way. Saying so ends retry loops.
                                                local(format!(
                                                    "Not run again: this exact call already failed in \
                                                     this answer ({prev}). Change the arguments, use \
                                                     another tool, or tell the user what went wrong."
                                                ))
                                            } else {
                                                let limit = self.config.tool_timeout;
                                                tokio::select! {
                                                    _ = cancel.cancelled() => local("cancelled by user".into()),
                                                    r = tokio::time::timeout(limit, router.call(&call.name, call.input.clone())) => match r {
                                                        Ok(r) => self.sanitize(Some(d), &call.input, r),
                                                        Err(_) => local(format!(
                                                            "`{}` did not finish within {}s and was abandoned. \
                                                             The database or server may be slow or unreachable; \
                                                             try a narrower request or tell the user.",
                                                            call.name,
                                                            limit.as_secs()
                                                        )),
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                };
                if cancel.is_cancelled() {
                    cancelled = true;
                }
                let result = out.result;
                if result.is_error && !failed.contains_key(&key) {
                    failed.insert(key, out.summary.clone());
                }
                let _ = events.send(AgentEvent::ToolFinished {
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                    content: result.content.clone(),
                    is_error: result.is_error,
                    redacted: out.redacted,
                    summary: out.summary,
                });
                self.messages.push(AgentMessage::ToolResult {
                    call_id: call.id,
                    name: call.name,
                    content: result.content,
                    is_error: result.is_error,
                });
            }
            if cancelled {
                return Ok(StopReason::Cancelled);
            }
        }

        // The transcript must not end on tool results with no reply after
        // them, or the next turn is malformed for some providers. Avoid
        // repeating the previous assistant bubble's text verbatim.
        let steps = self.config.max_steps.max(1);
        let text =
            format!("Stopped after {steps} rounds of tool calls. Say \"continue\" to keep going.");
        let _ = events.send(AgentEvent::Text(text.clone()));
        self.messages.push(AgentMessage::Assistant {
            text,
            tool_calls: Vec::new(),
            reasoning_items: Vec::new(),
        });
        Ok(StopReason::MaxSteps)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::{Value, json};
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;
    use crate::agent::backend::ToolBackend;
    use crate::provider::AiProviderKind;

    struct Script(Mutex<Vec<AssistantTurn>>);
    #[async_trait]
    impl Completer for Script {
        async fn complete(
            &self,
            _: &str,
            _: &[AgentMessage],
            _: &[ToolDef],
            _: &UnboundedSender<AgentEvent>,
        ) -> Result<AssistantTurn, AiError> {
            let mut q = self.0.lock().unwrap();
            Ok(if q.is_empty() {
                AssistantTurn::default()
            } else {
                q.remove(0)
            })
        }
    }

    struct Backend {
        calls: AtomicUsize,
    }
    #[async_trait]
    impl ToolBackend for Backend {
        fn tools(&self) -> Vec<ToolDef> {
            let d = |n: &str, ro: bool, rows: bool| ToolDef {
                name: n.into(),
                description: String::new(),
                input_schema: json!({"type":"object"}),
                server: "t".into(),
                read_only: ro,
                returns_rows: rows,
            };
            vec![
                d("read", true, false),
                d("write", false, false),
                d("rows", true, true),
                d("people", true, true),
                d("fails", true, false),
                d("local", true, false),
                d("slow", true, false),
            ]
        }
        async fn call(&self, name: &str, _: Value) -> ToolResult {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match name {
                "fails" => ToolResult::err("ERROR: key (email)=(a@b.co) exists\nDETAIL: more"),
                "local" => ToolResult::local("shown as a card", false),
                "people" => {
                    ToolResult::ok(r#"{"columns":["name","status"],"rows":[["Ann Lee","paid"]]}"#)
                }
                "slow" => {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    ToolResult::ok("late")
                }
                _ => ToolResult::ok(format!("{name}-done contact a@b.co")),
            }
        }
    }

    struct Fixed(Decision);
    #[async_trait]
    impl Approver for Fixed {
        async fn approve(&self, _: &ToolCall, _: &ToolDef) -> Decision {
            self.0
        }
    }

    fn call(id: &str, name: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            input: json!({}),
            signature: None,
        }
    }

    fn turn(text: &str, calls: Vec<ToolCall>) -> AssistantTurn {
        AssistantTurn {
            text: text.into(),
            tool_calls: calls,
            ..Default::default()
        }
    }

    fn session(mode: PrivacyMode, max_steps: usize) -> AgentSession {
        let mut s = AgentSession::new(
            AgentConfig {
                system_prompt: "S".into(),
                max_steps,
                boundary: PrivacyBoundary::new(mode, true),
                provider: AiProviderKind::LocalOllama,
                max_result_chars: DEFAULT_MAX_RESULT_CHARS,
                tool_timeout: DEFAULT_TOOL_TIMEOUT,
            },
            PermissionPolicy::default(),
        );
        s.mode = AgentMode::Agent;
        s
    }

    async fn run(
        s: &mut AgentSession,
        script: Vec<AssistantTurn>,
        approver: Decision,
    ) -> (StopReason, Arc<Backend>) {
        let backend = Arc::new(Backend {
            calls: AtomicUsize::new(0),
        });
        let router = ToolRouter::new(vec![backend.clone()]);
        let (tx, _rx) = unbounded_channel();
        let r = s
            .run_turn(
                "go",
                &Script(Mutex::new(script)),
                &router,
                &Fixed(approver),
                &tx,
                &CancelToken::new(),
            )
            .await
            .unwrap();
        (r, backend)
    }

    #[tokio::test]
    async fn loops_through_tool_then_finishes() {
        let mut s = session(PrivacyMode::default(), 5);
        let (r, b) = run(
            &mut s,
            vec![turn("", vec![call("1", "read")]), turn("answer", vec![])],
            Decision::Deny,
        )
        .await;
        assert_eq!(r, StopReason::Done);
        assert_eq!(b.calls.load(Ordering::SeqCst), 1);
        match &s.messages[2] {
            AgentMessage::ToolResult { content, .. } => {
                assert!(content.contains("read-done"));
                assert!(content.contains("untrusted_db_data"));
            }
            m => panic!("{m:?}"),
        }
    }

    #[tokio::test]
    async fn write_needs_approval() {
        let mut s = session(PrivacyMode::default(), 5);
        let (_, b) = run(
            &mut s,
            vec![turn("", vec![call("1", "write")]), turn("x", vec![])],
            Decision::Deny,
        )
        .await;
        assert_eq!(b.calls.load(Ordering::SeqCst), 0);

        let mut s = session(PrivacyMode::default(), 5);
        let (_, b) = run(
            &mut s,
            vec![turn("", vec![call("1", "write")]), turn("x", vec![])],
            Decision::AllowSession,
        )
        .await;
        assert_eq!(b.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            s.policy.decide(
                &ToolDef {
                    name: "write".into(),
                    description: String::new(),
                    input_schema: json!({}),
                    server: String::new(),
                    read_only: false,
                    returns_rows: false
                },
                AgentMode::Agent
            ),
            Verdict::Allow
        );
    }

    #[tokio::test]
    async fn plan_mode_hides_writes() {
        let mut s = session(PrivacyMode::default(), 5);
        s.mode = AgentMode::Plan;
        let (_, b) = run(
            &mut s,
            vec![turn("", vec![call("1", "write")]), turn("x", vec![])],
            Decision::Allow,
        )
        .await;
        assert_eq!(b.calls.load(Ordering::SeqCst), 0);
    }

    /// Approves, but the person leaves Agent mode while the card is up.
    struct LeavesAgentMode(crate::agent::ReadOnlyLock);
    #[async_trait]
    impl Approver for LeavesAgentMode {
        async fn approve(&self, _: &ToolCall, _: &ToolDef) -> Decision {
            self.0.engage();
            Decision::AllowSession
        }
    }

    #[tokio::test]
    async fn leaving_agent_mode_stops_the_writes_of_a_running_answer() {
        let mut s = session(PrivacyMode::default(), 5);
        let backend = Arc::new(Backend {
            calls: AtomicUsize::new(0),
        });
        let approver = LeavesAgentMode(s.policy.lock.clone());
        let (tx, _rx) = unbounded_channel();
        s.run_turn(
            "go",
            &Script(Mutex::new(vec![
                turn("", vec![call("1", "write"), call("2", "write")]),
                turn("", vec![call("3", "write")]),
                turn("x", vec![]),
            ])),
            &ToolRouter::new(vec![backend.clone()]),
            &approver,
            &tx,
            &CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn step_cap_stops_loop() {
        let mut s = session(PrivacyMode::default(), 2);
        let script = (0..5)
            .map(|i| turn("", vec![call(&i.to_string(), "read")]))
            .collect();
        let (r, b) = run(&mut s, script, Decision::Allow).await;
        assert_eq!(r, StopReason::MaxSteps);
        assert_eq!(b.calls.load(Ordering::SeqCst), 2);
        // The transcript ends on an answer, not on tool results.
        assert!(matches!(
            s.messages.last(),
            Some(AgentMessage::Assistant { text, tool_calls, .. }) if tool_calls.is_empty() && text.contains("2 rounds")
        ));
    }

    #[tokio::test]
    async fn hipaa_strict_runs_row_tools_and_masks_identifiers() {
        let mut s = session(PrivacyMode::HipaaStrict, 5);
        let (_, b) = run(
            &mut s,
            vec![turn("", vec![call("1", "people")]), turn("x", vec![])],
            Decision::Allow,
        )
        .await;
        assert_eq!(b.calls.load(Ordering::SeqCst), 1, "the call ran");
        match &s.messages[2] {
            AgentMessage::ToolResult {
                content, is_error, ..
            } => {
                assert!(!*is_error, "{content}");
                assert!(!content.contains("Ann Lee"), "{content}");
                assert!(content.contains(crate::privacy::MASKED), "{content}");
                assert!(content.contains("paid"), "safe columns stay: {content}");
            }
            m => panic!("{m:?}"),
        }
    }

    #[tokio::test]
    async fn hipaa_strict_still_allows_catalog_queries() {
        let mut s = session(PrivacyMode::HipaaStrict, 5);
        let mut catalog = call("1", "rows");
        catalog.input =
            json!({"sql": "SELECT table_name FROM information_schema.tables ORDER BY 1"});
        let mut data = call("2", "rows");
        data.input = json!({"sql": "SELECT * FROM patients"});
        let (_, _) = run(
            &mut s,
            vec![turn("", vec![catalog, data]), turn("x", vec![])],
            Decision::Allow,
        )
        .await;
        let results: Vec<bool> = s
            .messages
            .iter()
            .filter_map(|m| match m {
                AgentMessage::ToolResult { is_error, .. } => Some(*is_error),
                _ => None,
            })
            .collect();
        // Neither call is refused: catalog reads pass untouched and the data
        // read runs with its values masked (see the test above).
        assert_eq!(results, vec![false, false]);
    }

    #[tokio::test]
    async fn cancel_keeps_transcript_valid() {
        let mut s = session(PrivacyMode::default(), 5);
        let backend = Arc::new(Backend {
            calls: AtomicUsize::new(0),
        });
        let router = ToolRouter::new(vec![backend.clone()]);
        let (tx, _rx) = unbounded_channel();
        let cancel = CancelToken::new();
        cancel.cancel();
        let r = s
            .run_turn(
                "go",
                &Script(Mutex::new(vec![turn("", vec![call("1", "read")])])),
                &router,
                &Fixed(Decision::Allow),
                &tx,
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(r, StopReason::Cancelled);
        assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn results_are_redacted_wrapped_and_summarized() {
        let mut s = session(PrivacyMode::default(), 5);
        let backend = Arc::new(Backend {
            calls: AtomicUsize::new(0),
        });
        let router = ToolRouter::new(vec![backend]);
        let (tx, mut rx) = unbounded_channel();
        s.run_turn(
            "go",
            &Script(Mutex::new(vec![
                turn(
                    "",
                    vec![call("1", "read"), call("2", "fails"), call("3", "local")],
                ),
                turn("x", vec![]),
            ])),
            &router,
            &Fixed(Decision::Deny),
            &tx,
            &CancelToken::new(),
        )
        .await
        .unwrap();
        drop(tx);
        let mut finished = Vec::new();
        while let Some(ev) = rx.recv().await {
            if let AgentEvent::ToolFinished {
                content,
                is_error,
                redacted,
                summary,
                ..
            } = ev
            {
                finished.push((content, is_error, redacted, summary));
            }
        }
        let (content, is_error, redacted, summary) = &finished[0];
        assert!(!is_error);
        assert!(content.contains("untrusted_db_data") && !content.contains("a@b.co"));
        assert_eq!(*redacted, 1);
        assert!(summary.ends_with("1 redacted"), "{summary}");

        // Errors can quote values: redacted and wrapped too, first line shown.
        let (content, is_error, _, summary) = &finished[1];
        assert!(is_error);
        assert!(content.contains("untrusted_db_data") && !content.contains("a@b.co"));
        assert!(summary.starts_with("ERROR: key") && !summary.contains("DETAIL"));

        // The app's own text goes through as is.
        let (content, is_error, _, _) = &finished[2];
        assert!(!is_error);
        assert_eq!(content, "shown as a card");
    }

    #[test]
    fn clip_respects_char_boundaries() {
        assert_eq!(clip("héllo", 10), "héllo");
        let c = clip("héllo", 2);
        assert!(c.starts_with("hé\n"));
        assert!(c.contains("2 of 5"));
    }

    #[tokio::test]
    async fn a_stuck_tool_is_abandoned_and_the_turn_goes_on() {
        let mut s = session(PrivacyMode::default(), 5);
        s.config.tool_timeout = Duration::from_millis(50);
        let started = std::time::Instant::now();
        let (r, _) = run(
            &mut s,
            vec![turn("", vec![call("1", "slow")]), turn("answer", vec![])],
            Decision::Allow,
        )
        .await;
        assert_eq!(r, StopReason::Done);
        assert!(started.elapsed() < Duration::from_secs(5));
        match &s.messages[2] {
            AgentMessage::ToolResult {
                content, is_error, ..
            } => {
                assert!(*is_error);
                assert!(content.contains("did not finish"), "{content}");
            }
            m => panic!("{m:?}"),
        }
    }

    #[tokio::test]
    async fn an_identical_failed_call_is_not_run_again() {
        let mut s = session(PrivacyMode::default(), 5);
        let (r, b) = run(
            &mut s,
            vec![
                turn("", vec![call("1", "fails")]),
                turn("", vec![call("2", "fails")]),
                turn("gave up", vec![]),
            ],
            Decision::Allow,
        )
        .await;
        assert_eq!(r, StopReason::Done);
        assert_eq!(b.calls.load(Ordering::SeqCst), 1, "second call not run");
        match &s.messages[4] {
            AgentMessage::ToolResult {
                content, is_error, ..
            } => {
                assert!(*is_error);
                assert!(content.contains("Not run again"), "{content}");
                assert!(!content.contains("a@b.co"), "{content}");
            }
            m => panic!("{m:?}"),
        }
    }
}
