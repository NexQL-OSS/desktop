//! Agentic tool-calling loop, permission policy, in-process `nexql-tools`,
//! SSE streaming, and MCP stdio hub.

pub mod actions;
pub mod app_control;
pub mod backend;
pub mod catalog;
pub mod commands;
mod dsml;
pub mod external;
pub mod mcp;
pub mod mentions;
pub mod nexql_tools;
pub mod permissions;
pub mod prompt;
pub mod sensitive;
pub mod session;
pub mod sse;
pub mod types;
pub mod wire;

pub use actions::{SuggestedAction, extract_actions, strip_actions_for_display};
pub use app_control::{APP_SERVER, AppControlBackend, AppRequest};
pub use backend::{ToolBackend, ToolRouter};
pub use commands::{
    CommandAction, CommandKind, SlashCommand, all_commands, builtin_commands, expand_template,
    filter_commands, read_project_rules,
};
pub use external::{
    CliOutcome, CliRequest, McpLaunch, build_invocation, find_program, render_prompt, resolve_mcp,
    run_cli,
};
pub use mcp::{
    McpClient, McpHub, McpServerConfig, ServerStatus, exposed_name, load_mcp_servers,
    load_mcp_servers_merged, parse_mcp_servers,
};
pub use mentions::{
    Trigger, TriggerKind, active_trigger, apply_completion, parse_slash, prepare_context_item,
    prepare_item, referenced,
};
pub use nexql_tools::{NexqlToolsBackend, spec_to_tool_def, tool_is_read_only, tool_returns_rows};
pub use permissions::{AgentMode, Decision, PermissionPolicy, ReadOnlyLock, Rule, Verdict};
pub use prompt::{ContextItem, TurnConnection, TurnContext, render_turn_context, system_prompt};
pub use sensitive::{find_sensitive, is_sensitive_key, mask_url_passwords, scrub_output};
pub use session::{
    AgentConfig, AgentEvent, AgentSession, ApprovalRequest, Approver, CancelToken, ChannelApprover,
    Completer, DEFAULT_MAX_RESULT_CHARS, DEFAULT_TOOL_TIMEOUT, HttpCompleter, StopReason, clip,
};
pub use sse::{SseEvent, SseParser, StreamAccumulator};
pub use types::{
    AgentMessage, AssistantTurn, ImageAttachment, ToolCall, ToolDef, ToolResult, Usage,
};
pub use wire::{build_agent_request, gemini_schema, parse_agent_response, provider_error};
