//! Agentic tool-calling loop, permission policy, in-process `nexql-tools`,
//! SSE streaming, and MCP stdio hub.

pub mod backend;
pub mod mcp;
pub mod nexql_tools;
pub mod permissions;
pub mod session;
pub mod sse;
pub mod types;
pub mod wire;

pub use backend::{ToolBackend, ToolRouter};
pub use mcp::{
    McpClient, McpHub, McpServerConfig, ServerStatus, exposed_name, load_mcp_servers,
    load_mcp_servers_merged, parse_mcp_servers,
};
pub use nexql_tools::{NexqlToolsBackend, spec_to_tool_def, tool_returns_rows};
pub use permissions::{AgentMode, Decision, PermissionPolicy, Rule, Verdict};
pub use session::{
    AgentConfig, AgentEvent, AgentSession, Approver, CancelToken, Completer,
    DEFAULT_MAX_RESULT_CHARS, DEFAULT_TOOL_TIMEOUT, HttpCompleter, StopReason, clip,
};
pub use sse::{SseEvent, SseParser, StreamAccumulator};
pub use types::{AgentMessage, AssistantTurn, ToolCall, ToolDef, ToolResult, Usage};
pub use wire::{build_agent_request, gemini_schema, parse_agent_response, provider_error};
