//! Provider-neutral agent types. The transcript is append-only.

use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::AiError;

/// A tool the model may call.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDef {
    /// Name exposed to the model (`[a-zA-Z0-9_-]{1,64}`).
    pub name: String,
    pub description: String,
    /// JSON Schema (object) for the arguments.
    pub input_schema: Value,
    /// Backend label: `nexql` for in-process tools, else the MCP server name.
    pub server: String,
    /// True only when the tool cannot change data. Unknown tools are writes.
    pub read_only: bool,
    /// True when results may contain table rows (masked under HipaaStrict).
    pub returns_rows: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
    /// Gemini's opaque `thoughtSignature` for this call. Gemini 3 rejects a
    /// conversation whose function calls come back without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

/// An image attached to a user message (e.g. pasted from the clipboard).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub label: String,
    pub mime_type: String,
    pub data_base64: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AgentMessage {
    User(String),
    UserWithImages {
        text: String,
        images: Vec<ImageAttachment>,
    },
    Assistant {
        text: String,
        tool_calls: Vec<ToolCall>,
        /// OpenAI Responses output items (reasoning) to replay verbatim on the
        /// next round; empty for other providers.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reasoning_items: Vec<Value>,
    },
    ToolResult {
        call_id: String,
        name: String,
        content: String,
        is_error: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    pub input_tokens: usize,
    pub output_tokens: usize,
    /// Input tokens the provider served from its prompt cache.
    pub cache_read_tokens: usize,
}

impl Usage {
    pub fn add(&mut self, other: Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
    }
}

/// One model response: text and/or tool calls.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AssistantTurn {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Usage,
    pub model: String,
    /// OpenAI Responses output items (reasoning) to replay verbatim.
    pub reasoning_items: Vec<Value>,
}

impl AssistantTurn {
    /// Reads the calls a model wrote into its text (see [`super::dsml`]).
    pub(super) fn with_written_calls(mut self) -> Result<Self, AiError> {
        // Ids differ from those of other rounds in the conversation.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if !self.tool_calls.is_empty() {
            return Ok(self);
        }
        if let Some((text, calls)) = super::dsml::split_calls(&self.text) {
            self.text = text;
            self.tool_calls = calls
                .into_iter()
                .map(|(name, input)| ToolCall {
                    id: format!("call_text_{}", NEXT.fetch_add(1, Ordering::Relaxed)),
                    name,
                    input,
                    signature: None,
                })
                .collect();
        } else if super::dsml::is_markup(&self.text) {
            return Err(AiError::Http(
                "the model's tool call was cut off. Ask again, or for a smaller step".into(),
            ));
        }
        Ok(self)
    }
}

/// Outcome of a tool execution.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub content: String,
    pub is_error: bool,
    /// Text the app wrote itself (not read from a database or another
    /// server), passed to the model as is. Only a backend that writes the
    /// whole text itself may set it, through [`ToolResult::local`].
    pub local: bool,
}

impl ToolResult {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            local: false,
        }
    }
    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            local: false,
        }
    }
    /// A result written by the app itself, such as "shown to the user as an
    /// approval card". It skips redaction and untrusted-data wrapping.
    pub fn local(content: impl Into<String>, is_error: bool) -> Self {
        Self {
            content: content.into(),
            is_error,
            local: true,
        }
    }
}
