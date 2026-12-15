//! Lets the assistant drive the application window.
//!
//! The window registers its commands as [`ToolDef`]s (one place, one list).
//! A call travels over a channel to the window's own thread, which performs
//! it and answers with a short text. This backend only checks the call on the
//! way in (no secrets, see [`super::sensitive`]) and scrubs the answer on the
//! way out. Whether a command asks for approval follows the same
//! `read_only` flag as every other tool: navigating and reading run freely,
//! anything that changes data, settings or connections asks first.

use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use super::backend::ToolBackend;
use super::sensitive::{find_sensitive, scrub_output};
use super::types::{ToolDef, ToolResult};

/// The backend label shown on these tools.
pub const APP_SERVER: &str = "app";

/// How long the window gets to answer before the call counts as failed.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(90);

/// One command on its way to the window.
pub struct AppRequest {
    pub name: String,
    pub args: Value,
    pub reply: oneshot::Sender<ToolResult>,
}

/// Exposes the window's commands as tools.
pub struct AppControlBackend {
    tools: Vec<ToolDef>,
    requests: UnboundedSender<AppRequest>,
}

impl AppControlBackend {
    /// `tools` come from the window's command registry; they are labelled
    /// [`APP_SERVER`] and never return data rows.
    pub fn new(mut tools: Vec<ToolDef>, requests: UnboundedSender<AppRequest>) -> Self {
        for tool in &mut tools {
            tool.server = APP_SERVER.to_string();
            tool.returns_rows = false;
        }
        Self { tools, requests }
    }
}

#[async_trait]
impl ToolBackend for AppControlBackend {
    fn tools(&self) -> Vec<ToolDef> {
        self.tools.clone()
    }

    async fn call(&self, name: &str, args: Value) -> ToolResult {
        if !self.tools.iter().any(|t| t.name == name) {
            return ToolResult::err(format!("unknown app command `{name}`"));
        }
        if let Some(why) = find_sensitive(&args) {
            return ToolResult::err(format!("refused: {why}"));
        }
        let (reply, answer) = oneshot::channel();
        let sent = self.requests.send(AppRequest {
            name: name.to_string(),
            args,
            reply,
        });
        if sent.is_err() {
            return ToolResult::err("the window is closed");
        }
        match tokio::time::timeout(ANSWER_TIMEOUT, answer).await {
            Ok(Ok(result)) => ToolResult {
                content: scrub_output(&result.content),
                is_error: result.is_error,
                local: false,
            },
            Ok(Err(_)) => ToolResult::err("the window did not answer"),
            Err(_) => ToolResult::err("the window took too long to answer"),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;

    fn tool(name: &str) -> ToolDef {
        ToolDef {
            name: name.into(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
            server: "x".into(),
            read_only: true,
            returns_rows: true,
        }
    }

    #[tokio::test]
    async fn secrets_never_reach_the_window() {
        let (tx, mut rx) = unbounded_channel();
        let backend = AppControlBackend::new(vec![tool("fill_form")], tx);
        let result = backend
            .call("fill_form", json!({"host": "db", "password": "hunter2"}))
            .await;
        assert!(result.is_error);
        assert!(result.content.contains("secret"));
        assert!(rx.try_recv().is_err(), "nothing was sent to the window");

        let url = backend
            .call("fill_form", json!({"host": "postgres://u:p4ss@db/x"}))
            .await;
        assert!(url.is_error);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn answers_are_scrubbed_and_tools_are_labelled() {
        let (tx, mut rx) = unbounded_channel::<AppRequest>();
        let backend = AppControlBackend::new(vec![tool("ping")], tx);
        assert_eq!(backend.tools()[0].server, APP_SERVER);
        assert!(!backend.tools()[0].returns_rows);

        let window = tokio::spawn(async move {
            let req = rx.recv().await.unwrap();
            assert_eq!(req.name, "ping");
            let _ = req
                .reply
                .send(ToolResult::ok("see postgres://me:secret@db/x"));
        });
        let result = backend.call("ping", json!({})).await;
        window.await.unwrap();
        assert!(!result.is_error);
        assert_eq!(result.content, "see postgres://me:***@db/x");
    }

    #[tokio::test]
    async fn unknown_commands_and_a_closed_window_fail_cleanly() {
        let (tx, rx) = unbounded_channel();
        let backend = AppControlBackend::new(vec![tool("ping")], tx);
        assert!(backend.call("nope", json!({})).await.is_error);
        drop(rx);
        assert!(backend.call("ping", json!({})).await.is_error);
    }
}
