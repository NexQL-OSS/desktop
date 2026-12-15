//! The agent loop: model → tool calls → results → model, until done.

use std::sync::Arc;

use async_trait::async_trait;
use nexql_state::PrivacyMode;
use serde_json::Value;
use tokio::sync::{mpsc::UnboundedSender, watch};

use super::backend::ToolRouter;
use super::permissions::{AgentMode, Decision, PermissionPolicy, Verdict};
use super::sse::{SseParser, StreamAccumulator};
use super::types::{AgentMessage, AssistantTurn, ToolCall, ToolDef, ToolResult, Usage};
use super::wire::build_agent_request;
use crate::error::AiError;
use crate::privacy::{PrivacyBoundary, redact_phi_patterns, wrap_untrusted_db_content};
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
        match self.cfg.kind.wire() {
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
                    .replace(":generateContent?", ":streamGenerateContent?alt=sse&");
            }
            Wire::None => {}
        }

        let mut parser = SseParser::default();
        let mut acc = StreamAccumulator::new(self.cfg.kind);
        AiClient
            .post_stream(built, |chunk| {
                for ev in parser.push(chunk) {
                    if let Some(delta) = acc.on_event(&ev) {
                        let _ = events.send(AgentEvent::TextDelta(delta));
                    }
                }
            })
            .await?;
        if let Some(ev) = parser.finish()
            && let Some(delta) = acc.on_event(&ev)
        {
            let _ = events.send(AgentEvent::TextDelta(delta));
        }
        if let Some(msg) = acc.take_error() {
            return Err(AiError::Http(msg));
        }
        Ok(acc.into_turn())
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
    TextDelta(String),
    Text(String),
    ToolStarted(ToolCall),
    ToolFinished {
        call_id: String,
        name: String,
        content: String,
        is_error: bool,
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
    pub max_steps: usize,
    pub boundary: PrivacyBoundary,
    pub provider: crate::provider::AiProviderKind,
}

const MAX_RESULT_CHARS: usize = 24_000;

pub struct AgentSession {
    pub config: AgentConfig,
    pub mode: AgentMode,
    pub policy: PermissionPolicy,
    pub messages: Vec<AgentMessage>,
    pub usage: Usage,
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

    /// Redacts, size-caps and wraps a tool result before it reaches the model.
    fn sanitize(&self, def: Option<&ToolDef>, input: &Value, r: ToolResult) -> ToolResult {
        // Catalog look-ups (information_schema, pg_catalog) hold no patient data,
        // so they stay open under HipaaStrict; see `catalog::is_catalog_only`.
        let catalog_read = def.is_some_and(|d| d.read_only)
            && super::catalog::sql_of(input).is_some_and(super::catalog::is_catalog_only);
        if self.config.boundary.mode == PrivacyMode::HipaaStrict
            && def.is_none_or(|d| d.returns_rows)
            && !catalog_read
            && !r.is_error
        {
            return ToolResult::err(
                "Row data is blocked under HipaaStrict privacy mode. Catalog queries on information_schema and pg_catalog still work; search_schema and describe_object do not need rows.",
            );
        }
        let (mut text, _) = redact_phi_patterns(&r.content);
        if text.chars().count() > MAX_RESULT_CHARS {
            text = text.chars().take(MAX_RESULT_CHARS).collect::<String>() + "\n…[truncated]";
        }
        if r.is_error {
            ToolResult::err(text)
        } else {
            let src = def.map_or("tool", |d| d.name.as_str());
            ToolResult::ok(wrap_untrusted_db_content(src, &text))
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
        self.config.boundary.check_provider(self.config.provider)?;
        let (clean, _) = redact_phi_patterns(user_text.trim());
        self.messages.push(AgentMessage::User(clean));

        for _ in 0..self.config.max_steps.max(1) {
            if cancel.is_cancelled() {
                return Ok(StopReason::Cancelled);
            }
            let tools: Vec<ToolDef> = router
                .tools()
                .into_iter()
                .filter(|t| self.mode == AgentMode::Agent || t.read_only)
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
            });
            if turn.tool_calls.is_empty() {
                return Ok(StopReason::Done);
            }

            let mut cancelled = false;
            for call in turn.tool_calls {
                let def = tools.iter().find(|t| t.name == call.name);
                let result = if cancelled || cancel.is_cancelled() {
                    cancelled = true;
                    ToolResult::err("cancelled by user")
                } else {
                    let _ = events.send(AgentEvent::ToolStarted(call.clone()));
                    match def {
                        None => {
                            ToolResult::err(format!("unknown or unavailable tool `{}`", call.name))
                        }
                        Some(d) => match self.policy.decide(d, self.mode) {
                            Verdict::Deny(why) => ToolResult::err(format!("blocked: {why}")),
                            verdict => {
                                let decision = if verdict == Verdict::Ask {
                                    tokio::select! {
                                        _ = cancel.cancelled() => Decision::Deny,
                                        d = approver.approve(&call, d) => d,
                                    }
                                } else {
                                    Decision::Allow
                                };
                                match decision {
                                    Decision::Deny => ToolResult::err(if cancel.is_cancelled() {
                                        "cancelled by user"
                                    } else {
                                        "the user declined to run this tool"
                                    }),
                                    other => {
                                        if other == Decision::AllowSession {
                                            self.policy.allow_for_session(&d.name);
                                        }
                                        tokio::select! {
                                            _ = cancel.cancelled() => ToolResult::err("cancelled by user"),
                                            r = router.call(&call.name, call.input.clone()) => self.sanitize(Some(d), &call.input, r),
                                        }
                                    }
                                }
                            }
                        },
                    }
                };
                if cancel.is_cancelled() {
                    cancelled = true;
                }
                let _ = events.send(AgentEvent::ToolFinished {
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                    content: result.content.clone(),
                    is_error: result.is_error,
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
            ]
        }
        async fn call(&self, name: &str, _: Value) -> ToolResult {
            self.calls.fetch_add(1, Ordering::SeqCst);
            ToolResult::ok(format!("{name}-done"))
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

    #[tokio::test]
    async fn step_cap_stops_loop() {
        let mut s = session(PrivacyMode::default(), 2);
        let script = (0..5)
            .map(|i| turn("", vec![call(&i.to_string(), "read")]))
            .collect();
        let (r, b) = run(&mut s, script, Decision::Allow).await;
        assert_eq!(r, StopReason::MaxSteps);
        assert_eq!(b.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn hipaa_strict_blocks_row_tools() {
        let mut s = session(PrivacyMode::HipaaStrict, 5);
        let (_, b) = run(
            &mut s,
            vec![turn("", vec![call("1", "rows")]), turn("x", vec![])],
            Decision::Allow,
        )
        .await;
        assert_eq!(b.calls.load(Ordering::SeqCst), 1);
        match &s.messages[2] {
            AgentMessage::ToolResult {
                content, is_error, ..
            } => {
                assert!(*is_error);
                assert!(content.contains("HipaaStrict"));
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
        assert_eq!(results, vec![false, true]);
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
}
