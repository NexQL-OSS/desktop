//! Agents that run their own tool loop: Claude Code, Codex, OpenCode, Copilot,
//! Cursor and Gemini CLIs.
//!
//! The app starts the person's own CLI, on their login, in a throw-away folder.
//! The only tools it is given are NexQL's MCP server's, and built-in tools
//! (shell, file and web access) are switched off or denied. The app never reads
//! or forwards the CLI's credentials.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;

use super::sensitive::scrub_output;
use super::session::{AgentEvent, CancelToken, DEFAULT_MAX_RESULT_CHARS, StopReason, clip};
use super::types::{AgentMessage, ToolCall, Usage};
use crate::error::AiError;
use crate::provider::{AiMessage, AiProviderConfig, AiProviderKind, AiResponse};

/// Name of the MCP server every agent is given.
pub const MCP_NAME: &str = "nexql";

/// The NexQL MCP release fetched through `npx` when no binary is installed.
const MCP_PACKAGE: &str = "nexql-mcp@0.7.7";

/// A tool call may sit behind a slow query or a first-time index build.
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// How to start the MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpLaunch {
    pub command: String,
    pub args: Vec<String>,
}

/// One question for an external agent.
#[derive(Debug, Clone)]
pub struct CliRequest<'a> {
    pub kind: AiProviderKind,
    /// Executable name or path.
    pub program: &'a str,
    /// `auto` or empty leaves the choice to the CLI.
    pub model: &'a str,
    /// The whole prompt; see [`render_prompt`].
    pub prompt: &'a str,
    /// The database tools; `None` asks a text-only question.
    pub mcp: Option<&'a McpLaunch>,
    /// An empty private folder: the working directory and home of any
    /// per-run config files. Never the person's project.
    pub dir: &'a Path,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Invocation {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub stdin: String,
    pub cwd: PathBuf,
}

/// Finds `program` as a path or on `PATH`.
pub fn find_program(program: &str) -> Option<PathBuf> {
    let program = program.trim();
    if program.is_empty() {
        return None;
    }
    if program.contains(std::path::MAIN_SEPARATOR) || program.contains('/') {
        let path = PathBuf::from(program);
        return path.is_file().then_some(path);
    }
    let names: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|dir| {
        names
            .iter()
            .map(|ext| dir.join(format!("{program}{ext}")))
            .find(|p| p.is_file())
    })
}

/// The MCP server to hand to agents: `$NEXQL_MCP_BIN`, an installed
/// `nexql-mcp`, or `npx`. `server_args` are appended.
pub fn resolve_mcp(server_args: Vec<String>) -> Option<McpLaunch> {
    let installed = std::env::var("NEXQL_MCP_BIN")
        .ok()
        .and_then(|p| find_program(&p))
        .or_else(|| find_program("nexql-mcp"));
    let (command, mut args) = match installed {
        Some(path) => (path, Vec::new()),
        None => (
            find_program("npx")?,
            vec!["-y".to_string(), MCP_PACKAGE.to_string()],
        ),
    };
    args.extend(server_args);
    Some(McpLaunch {
        command: command.to_string_lossy().into_owned(),
        args,
    })
}

/// Instructions, the earlier conversation and the question as one text: every
/// run starts a new CLI session.
pub fn render_prompt(
    system: &str,
    history: &[AgentMessage],
    message: &str,
    has_tools: bool,
) -> String {
    let mut out = String::from(system.trim());
    if has_tools {
        out.push_str(&format!(
            "\n\nAn MCP server named `{MCP_NAME}` is attached with PostgreSQL schema, search and \
             query tools. Use it for every database question: never guess table or column names, \
             and do not look for them in files. Its database tools are read-only; offer changes \
             as SQL for the person to run."
        ));
    } else {
        out.push_str("\n\nNo database tools are available for this question.");
    }
    let earlier: Vec<String> = history
        .iter()
        .filter_map(|m| match m {
            AgentMessage::User(text) => Some(format!("User: {text}")),
            AgentMessage::Assistant { text, .. } if !text.trim().is_empty() => {
                Some(format!("Assistant: {text}"))
            }
            _ => None,
        })
        .collect();
    if !earlier.is_empty() {
        out.push_str("\n\n## Conversation so far\n\n");
        out.push_str(&earlier.join("\n\n"));
    }
    out.push_str("\n\n## Current request\n\n");
    out.push_str(message);
    out
}

fn text_of(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().map(text_of).collect::<Vec<_>>().join("\n"),
        Value::Object(map) => match map.get("text").or_else(|| map.get("content")) {
            Some(inner) => text_of(inner),
            None => value.to_string(),
        },
        other => other.to_string(),
    }
}

fn write_json(path: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_vec_pretty(value)?)
}

/// Builds the command for `req`, writing any config files it needs into
/// `req.dir`.
pub fn build_invocation(req: &CliRequest<'_>) -> Result<Invocation, AiError> {
    let label = req.kind.label();
    let program = find_program(req.program).ok_or_else(|| {
        AiError::ProviderNotConfigured(
            label.into(),
            format!(
                "`{}` was not found. Install it, or set its path under Settings > AI.",
                req.program
            ),
        )
    })?;
    let model = Some(req.model.trim()).filter(|m| !matches!(*m, "" | "auto" | "default"));
    let mut args: Vec<String> = Vec::new();
    let mut env: Vec<(String, String)> = Vec::new();
    let mut stdin = req.prompt.to_string();
    let push = |args: &mut Vec<String>, items: &[&str]| {
        args.extend(items.iter().map(|s| s.to_string()));
    };
    let server = req
        .mcp
        .map(|m| json!({ "command": m.command, "args": m.args }));
    let io = |e: std::io::Error| AiError::ProviderNotConfigured(label.into(), e.to_string());

    match req.kind {
        AiProviderKind::ClaudeCode => {
            push(
                &mut args,
                &[
                    "-p",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--include-partial-messages",
                    "--no-session-persistence",
                    "--disable-slash-commands",
                    "--tools",
                    "",
                    "--setting-sources",
                    "user",
                    "--permission-mode",
                    "dontAsk",
                    "--max-turns",
                    "25",
                    "--strict-mcp-config",
                ],
            );
            match &server {
                Some(server) => {
                    args.push("--mcp-config".into());
                    args.push(json!({ "mcpServers": { MCP_NAME: server } }).to_string());
                    args.push("--allowedTools".into());
                    args.push(format!("mcp__{MCP_NAME}__*"));
                }
                None => push(&mut args, &["--disallowedTools", "mcp__*"]),
            }
            if let Some(m) = model {
                push(&mut args, &["--model", m]);
            }
        }
        AiProviderKind::Codex => {
            push(
                &mut args,
                &[
                    "exec",
                    "--json",
                    "--sandbox",
                    "read-only",
                    "--skip-git-repo-check",
                    "--ephemeral",
                    "--ignore-user-config",
                    "--disable",
                    "shell_tool",
                    "-c",
                    "approval_policy=\"never\"",
                ],
            );
            if let Some(mcp) = req.mcp {
                // JSON strings and arrays of them are valid TOML values.
                let key = format!("mcp_servers.{MCP_NAME}");
                for set in [
                    format!("{key}.command={}", json!(mcp.command)),
                    format!("{key}.args={}", json!(mcp.args)),
                    format!("{key}.default_tools_approval_mode=\"approve\""),
                    // A command may wait for the person first.
                    format!("{key}.tool_timeout_sec=240"),
                ] {
                    push(&mut args, &["-c", &set]);
                }
            }
            if let Some(m) = model {
                push(&mut args, &["--model", m]);
            }
            args.push("-".into());
        }
        AiProviderKind::OpenCode => {
            push(
                &mut args,
                &[
                    "run",
                    "--format",
                    "json",
                    "--standalone",
                    "--agent",
                    "nexql-sql",
                ],
            );
            if let Some(m) = model {
                push(&mut args, &["--model", m]);
            }
            let tools = json!({ "*": false, format!("{MCP_NAME}_*"): true });
            let mut config = json!({
                "permission": {
                    "bash": "deny", "edit": "deny", "read": "deny", "glob": "deny",
                    "grep": "deny", "webfetch": "deny", "external_directory": "deny"
                },
                "agent": { "nexql-sql": {
                    "description": "NexQL PostgreSQL assistant",
                    "mode": "primary",
                    "tools": tools
                } }
            });
            if let Some(mcp) = req.mcp {
                let command: Vec<&String> =
                    std::iter::once(&mcp.command).chain(&mcp.args).collect();
                config["mcp"] = json!({ MCP_NAME: {
                    "type": "local", "command": command, "enabled": true
                } });
            }
            env.push(("OPENCODE_CONFIG_CONTENT".into(), config.to_string()));
        }
        AiProviderKind::CopilotCli => {
            push(
                &mut args,
                &[
                    "--output-format",
                    "json",
                    "--disable-builtin-mcps",
                    "--no-custom-instructions",
                ],
            );
            match &server {
                Some(server) => {
                    let mut server = server.clone();
                    server["type"] = json!("local");
                    server["tools"] = json!(["*"]);
                    args.push("--additional-mcp-config".into());
                    args.push(json!({ "mcpServers": { MCP_NAME: server } }).to_string());
                    args.push(format!("--available-tools={MCP_NAME}"));
                    args.push(format!("--allow-tool={MCP_NAME}"));
                }
                // A name no tool has: nothing is offered.
                None => args.push("--available-tools=none".into()),
            }
            if let Some(m) = model {
                push(&mut args, &["--model", m]);
            }
        }
        AiProviderKind::Cursor => {
            push(
                &mut args,
                &[
                    "-p",
                    "--output-format",
                    "stream-json",
                    "--stream-partial-output",
                    "--approve-mcps",
                    "--trust",
                ],
            );
            if let Some(m) = model {
                push(&mut args, &["--model", m]);
            }
            let servers = match &server {
                Some(s) => json!({ MCP_NAME: s }),
                None => json!({}),
            };
            write_json(
                &req.dir.join(".cursor/mcp.json"),
                &json!({ "mcpServers": servers }),
            )
            .map_err(io)?;
            write_json(
                &req.dir.join(".cursor/cli.json"),
                &json!({ "permissions": {
                    "allow": [format!("Mcp({MCP_NAME}:*)")],
                    "deny": ["Shell(*)", "Read(**)", "Write(**)", "WebFetch(*)"]
                } }),
            )
            .map_err(io)?;
        }
        AiProviderKind::GeminiCli => {
            push(&mut args, &["--output-format", "stream-json"]);
            if req.mcp.is_some() {
                push(&mut args, &["--allowed-mcp-server-names", MCP_NAME]);
            }
            if let Some(m) = model {
                push(&mut args, &["--model", m]);
            }
            let servers = match &server {
                Some(s) => {
                    let mut s = s.clone();
                    s["trust"] = json!(true);
                    json!({ MCP_NAME: s })
                }
                None => json!({}),
            };
            write_json(
                &req.dir.join(".gemini/settings.json"),
                &json!({ "mcpServers": servers, "tools": { "core": [] } }),
            )
            .map_err(io)?;
            env.push(("GEMINI_CLI_TRUST_WORKSPACE".into(), "true".into()));
        }
        other => {
            return Err(AiError::UnsupportedProvider(format!(
                "{} is not an external agent",
                other.label()
            )));
        }
    }
    if !stdin.ends_with('\n') {
        stdin.push('\n');
    }
    Ok(Invocation {
        program,
        args,
        env,
        stdin,
        cwd: req.dir.to_path_buf(),
    })
}

/// Turns a CLI's JSON lines into [`AgentEvent`]s.
pub struct StreamParser {
    kind: AiProviderKind,
    /// The whole answer so far.
    pub text: String,
    pub usage: Usage,
    /// What the CLI itself reported as having gone wrong.
    pub error: Option<String>,
    running: Vec<(String, String)>,
    /// Text arrived in pieces, so the closing full message is a repeat.
    streamed: bool,
}

impl StreamParser {
    pub fn new(kind: AiProviderKind) -> Self {
        Self {
            kind,
            text: String::new(),
            usage: Usage::default(),
            error: None,
            running: Vec::new(),
            streamed: false,
        }
    }

    fn delta(&mut self, text: &str, out: &mut Vec<AgentEvent>) {
        if !text.is_empty() {
            self.text.push_str(text);
            self.streamed = true;
            out.push(AgentEvent::TextDelta(text.to_string()));
        }
    }

    /// A complete message, for CLIs that do not stream pieces.
    fn block(&mut self, text: &str, out: &mut Vec<AgentEvent>) {
        if !text.trim().is_empty() {
            if !self.text.is_empty() {
                self.text.push_str("\n\n");
                out.push(AgentEvent::TextDelta("\n\n".into()));
            }
            self.text.push_str(text);
            out.push(AgentEvent::TextDelta(text.to_string()));
        }
    }

    fn start(&mut self, id: &str, name: &str, input: Value, out: &mut Vec<AgentEvent>) {
        if self.running.iter().any(|(i, _)| i == id) {
            return;
        }
        // Each CLI spells the server prefix its own way.
        let name = [
            format!("mcp__{MCP_NAME}__"),
            format!("{MCP_NAME}-"),
            format!("{MCP_NAME}_"),
        ]
        .iter()
        .find_map(|p| name.strip_prefix(p.as_str()))
        .unwrap_or(name)
        .to_string();
        self.running.push((id.to_string(), name.clone()));
        out.push(AgentEvent::ToolStarted(ToolCall {
            id: id.to_string(),
            name,
            input,
            signature: None,
        }));
    }

    fn finish(&mut self, id: &str, content: &str, is_error: bool, out: &mut Vec<AgentEvent>) {
        let Some(at) = self.running.iter().position(|(i, _)| i == id) else {
            return;
        };
        let (call_id, name) = self.running.remove(at);
        let content = clip(&scrub_output(content), DEFAULT_MAX_RESULT_CHARS);
        let summary = if is_error {
            clip(content.lines().next().unwrap_or("failed"), 120)
        } else {
            format!("{} characters", content.chars().count())
        };
        out.push(AgentEvent::ToolFinished {
            call_id,
            name,
            content,
            is_error,
            redacted: 0,
            summary,
        });
    }

    fn count(&mut self, input: &Value, output: &Value, cached: &Value) {
        let n = |v: &Value| v.as_u64().unwrap_or(0) as usize;
        self.usage.add(Usage {
            input_tokens: n(input),
            output_tokens: n(output),
            cache_read_tokens: n(cached),
        });
    }

    /// One line of output. Lines that are not events are ignored.
    pub fn push(&mut self, line: &str) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            return out;
        };
        let kind = v["type"].as_str().unwrap_or_default();
        match self.kind {
            AiProviderKind::ClaudeCode | AiProviderKind::Cursor => self.claude(kind, &v, &mut out),
            AiProviderKind::Codex => self.codex(kind, &v, &mut out),
            AiProviderKind::OpenCode => self.opencode(kind, &v, &mut out),
            AiProviderKind::CopilotCli => self.copilot(kind, &v, &mut out),
            AiProviderKind::GeminiCli => self.gemini(kind, &v, &mut out),
            _ => {}
        }
        out
    }

    /// Claude Code's `stream-json`; Cursor uses the same outline.
    fn claude(&mut self, kind: &str, v: &Value, out: &mut Vec<AgentEvent>) {
        match kind {
            "stream_event" => {
                let delta = &v["event"]["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => {
                        self.delta(delta["text"].as_str().unwrap_or_default(), out)
                    }
                    Some("thinking_delta") => out.push(AgentEvent::ReasoningDelta(
                        delta["thinking"].as_str().unwrap_or_default().to_string(),
                    )),
                    _ => {}
                }
            }
            "assistant" | "user" => {
                for part in v["message"]["content"].as_array().into_iter().flatten() {
                    match part["type"].as_str() {
                        Some("tool_use") => self.start(
                            part["id"].as_str().unwrap_or_default(),
                            part["name"].as_str().unwrap_or_default(),
                            part["input"].clone(),
                            out,
                        ),
                        Some("tool_result") => self.finish(
                            part["tool_use_id"].as_str().unwrap_or_default(),
                            &text_of(&part["content"]),
                            part["is_error"].as_bool().unwrap_or(false),
                            out,
                        ),
                        Some("text") if kind == "assistant" => {
                            let text = part["text"].as_str().unwrap_or_default();
                            if self.kind == AiProviderKind::Cursor {
                                // Partial messages carry a timestamp; the
                                // closing one repeats them.
                                if v.get("timestamp_ms").is_some() || !self.streamed {
                                    self.delta(text, out);
                                }
                            } else if !self.streamed {
                                self.block(text, out);
                            }
                        }
                        _ => {}
                    }
                }
            }
            // Cursor reports tools as their own events.
            "tool_call" => {
                let id = v["call_id"].as_str().unwrap_or_default();
                let call = v["tool_call"]
                    .as_object()
                    .and_then(|m| m.values().next())
                    .cloned()
                    .unwrap_or(Value::Null);
                if v["subtype"] == "started" {
                    let args = &call["args"];
                    let name = args["toolName"]
                        .as_str()
                        .or_else(|| args["name"].as_str())
                        .unwrap_or("tool");
                    self.start(id, name, args["args"].clone(), out);
                } else {
                    let result = &call["result"];
                    let failed = result.get("error").is_some();
                    self.finish(id, &text_of(result), failed, out);
                }
            }
            "result" => {
                let u = &v["usage"];
                self.count(
                    &u["input_tokens"],
                    &u["output_tokens"],
                    &u["cache_read_input_tokens"],
                );
                if v["is_error"].as_bool().unwrap_or(false) {
                    self.error = Some(text_of(&v["result"]));
                } else if self.text.is_empty() {
                    self.block(&text_of(&v["result"]), out);
                }
            }
            _ => {}
        }
    }

    fn codex(&mut self, kind: &str, v: &Value, out: &mut Vec<AgentEvent>) {
        let item = &v["item"];
        let id = item["id"].as_str().unwrap_or_default();
        match (kind, item["type"].as_str()) {
            ("item.started", Some("mcp_tool_call")) => self.start(
                id,
                item["tool"].as_str().unwrap_or_default(),
                item["arguments"].clone(),
                out,
            ),
            ("item.completed", Some("mcp_tool_call")) => {
                let failed = item["status"] == "failed" || !item["error"].is_null();
                let content = if failed && !item["error"].is_null() {
                    text_of(&item["error"])
                } else {
                    text_of(&item["result"])
                };
                self.finish(id, &content, failed, out);
            }
            ("item.completed", Some("agent_message")) => {
                self.block(item["text"].as_str().unwrap_or_default(), out)
            }
            ("item.completed", Some("reasoning")) => out.push(AgentEvent::ReasoningDelta(
                item["text"].as_str().unwrap_or_default().to_string(),
            )),
            ("turn.completed", _) => {
                let u = &v["usage"];
                self.count(
                    &u["input_tokens"],
                    &u["output_tokens"],
                    &u["cached_input_tokens"],
                );
            }
            ("turn.failed", _) => self.error = Some(text_of(&v["error"]["message"])),
            ("error", _) => self.error = Some(text_of(&v["message"])),
            _ => {}
        }
    }

    fn opencode(&mut self, kind: &str, v: &Value, out: &mut Vec<AgentEvent>) {
        let part = &v["part"];
        match kind {
            "text" => self.block(part["text"].as_str().unwrap_or_default(), out),
            "reasoning" => out.push(AgentEvent::ReasoningDelta(
                part["text"].as_str().unwrap_or_default().to_string(),
            )),
            "tool_use" => {
                let id = part["callID"]
                    .as_str()
                    .or_else(|| part["id"].as_str())
                    .unwrap_or_default();
                let state = &part["state"];
                self.start(
                    id,
                    part["tool"].as_str().unwrap_or_default(),
                    state["input"].clone(),
                    out,
                );
                match state["status"].as_str() {
                    Some("completed") => {
                        let content = state
                            .get("output")
                            .or_else(|| state.get("content"))
                            .map(text_of)
                            .unwrap_or_default();
                        self.finish(id, &content, false, out);
                    }
                    Some("error") => self.finish(id, &text_of(&state["error"]), true, out),
                    _ => {}
                }
            }
            "step_finish" => {
                let t = &part["tokens"];
                self.count(&t["input"], &t["output"], &t["cache"]["read"]);
            }
            "error" => {
                let e = &v["error"];
                self.error = Some(text_of(
                    e.get("message").or_else(|| e.get("name")).unwrap_or(e),
                ));
            }
            _ => {}
        }
    }

    fn copilot(&mut self, kind: &str, v: &Value, out: &mut Vec<AgentEvent>) {
        let data = &v["data"];
        let id = data["toolCallId"].as_str().unwrap_or_default();
        match kind {
            "assistant.message_delta" => {
                self.delta(data["deltaContent"].as_str().unwrap_or_default(), out)
            }
            "assistant.reasoning_delta" => out.push(AgentEvent::ReasoningDelta(
                data["deltaContent"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            )),
            "assistant.message" => {
                if !self.streamed {
                    self.block(data["content"].as_str().unwrap_or_default(), out);
                }
                self.count(&Value::Null, &data["outputTokens"], &Value::Null);
            }
            "tool.execution_start" => self.start(
                id,
                data["toolName"].as_str().unwrap_or_default(),
                data["arguments"].clone(),
                out,
            ),
            "tool.execution_complete" => {
                let failed = data["success"] == false;
                let body = if failed {
                    &data["error"]
                } else {
                    &data["result"]
                };
                self.finish(id, &text_of(body), failed, out);
            }
            "session.error" => self.error = Some(text_of(&data["message"])),
            "result" if v["exitCode"].as_i64().is_some_and(|c| c != 0) => {
                self.error
                    .get_or_insert_with(|| "the run failed".to_string());
            }
            _ => {}
        }
    }

    fn gemini(&mut self, kind: &str, v: &Value, out: &mut Vec<AgentEvent>) {
        let id = v["tool_id"].as_str().unwrap_or_default();
        match kind {
            "message" if v["role"] == "assistant" => {
                self.delta(v["content"].as_str().unwrap_or_default(), out)
            }
            "tool_use" => self.start(
                id,
                v["tool_name"].as_str().unwrap_or_default(),
                v["parameters"].clone(),
                out,
            ),
            "tool_result" => {
                let failed = v["status"] == "error";
                let body = if failed { &v["error"] } else { &v["output"] };
                self.finish(id, &text_of(body), failed, out);
            }
            "error" if v["severity"] != "warning" => self.error = Some(text_of(&v["message"])),
            "result" => {
                let s = &v["stats"];
                self.count(&s["input_tokens"], &s["output_tokens"], &s["cached"]);
                if v["status"] == "error" {
                    self.error = Some(text_of(&v["error"]["message"]));
                }
            }
            _ => {}
        }
    }
}

/// What one run produced.
#[derive(Debug)]
pub struct CliOutcome {
    pub text: String,
    pub stop: StopReason,
}

fn friendly(kind: AiProviderKind, detail: &str) -> AiError {
    let detail = clip(&scrub_output(detail.trim()), 1500);
    let lower = detail.to_lowercase();
    let signed_out = [
        "log in",
        "login",
        "authenticat",
        "not signed in",
        "api key",
        "unauthorized",
    ]
    .iter()
    .any(|k| lower.contains(k));
    let hint = if signed_out {
        " Sign in by running the CLI once in a terminal, then retry."
    } else {
        ""
    };
    AiError::ProviderNotConfigured(kind.label().into(), format!("{detail}{hint}"))
}

/// Runs `inv`, forwarding events as they arrive. Cancelling kills the process.
pub async fn run_cli(
    kind: AiProviderKind,
    inv: Invocation,
    events: &UnboundedSender<AgentEvent>,
    cancel: &CancelToken,
    max_tool_calls: usize,
) -> Result<CliOutcome, AiError> {
    let fail = |e: std::io::Error| friendly(kind, &e.to_string());
    let mut child = Command::new(&inv.program)
        .args(&inv.args)
        .envs(inv.env)
        .current_dir(&inv.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(fail)?;

    let mut stdin = child.stdin.take();
    let prompt = inv.stdin;
    // Written off the reading path: a long prompt must not deadlock against a
    // CLI that starts talking before it has read everything.
    let writer = tokio::spawn(async move {
        if let Some(pipe) = stdin.as_mut() {
            let _ = pipe.write_all(prompt.as_bytes()).await;
            let _ = pipe.shutdown().await;
        }
    });
    let stderr = child.stderr.take();
    let errors = tokio::spawn(async move {
        let mut kept = Vec::new();
        if let Some(mut pipe) = stderr {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = pipe.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                kept.extend_from_slice(&chunk[..n]);
                let extra = kept.len().saturating_sub(8192);
                kept.drain(..extra);
            }
        }
        String::from_utf8_lossy(&kept).into_owned()
    });

    let mut parser = StreamParser::new(kind);
    let Some(stdout) = child.stdout.take() else {
        return Err(friendly(kind, "no output pipe"));
    };
    let mut lines = BufReader::new(stdout).lines();
    let mut tool_calls = 0;
    loop {
        let line = tokio::select! {
            () = cancel.cancelled() => {
                let _ = child.kill().await;
                writer.abort();
                errors.abort();
                return Ok(CliOutcome { text: parser.text, stop: StopReason::Cancelled });
            }
            line = tokio::time::timeout(IDLE_TIMEOUT, lines.next_line()) => line,
        };
        let line = match line {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => break,
            Ok(Err(e)) => return Err(fail(e)),
            Err(_) => {
                return Err(friendly(
                    kind,
                    "no output for five minutes; the run was stopped",
                ));
            }
        };
        for event in parser.push(&line) {
            tool_calls += usize::from(matches!(event, AgentEvent::ToolStarted(_)));
            let _ = events.send(event);
        }
        // Not every CLI caps its own loop.
        if tool_calls > max_tool_calls {
            let _ = child.kill().await;
            writer.abort();
            errors.abort();
            return Ok(CliOutcome {
                text: parser.text,
                stop: StopReason::MaxSteps,
            });
        }
    }
    let status = child.wait().await.map_err(fail)?;
    writer.abort();
    let stderr = errors.await.unwrap_or_default();
    if parser.usage != Usage::default() {
        let _ = events.send(AgentEvent::Usage(parser.usage));
    }
    if let Some(why) = parser.error {
        return Err(friendly(kind, &why));
    }
    if parser.text.trim().is_empty() {
        let why = if stderr.trim().is_empty() {
            format!("it returned no answer ({status})")
        } else {
            stderr
        };
        return Err(friendly(kind, &why));
    }
    Ok(CliOutcome {
        text: parser.text,
        stop: StopReason::Done,
    })
}

/// Model ids to offer. Only OpenCode can list them; the others take what the
/// person types.
pub async fn cli_models(kind: AiProviderKind, program: &str) -> Result<Vec<String>, AiError> {
    if kind != AiProviderKind::OpenCode {
        return Ok(kind
            .suggested_models()
            .iter()
            .map(|m| m.to_string())
            .collect());
    }
    let path = find_program(program).ok_or_else(|| friendly(kind, "`opencode` was not found"))?;
    let run = Command::new(path)
        .arg("models")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .map_err(|_| friendly(kind, "listing models took too long"))?
        .map_err(|e| friendly(kind, &e.to_string()))?;
    let mut models = vec!["auto".to_string()];
    models.extend(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| l.contains('/') && !l.contains(' '))
            .map(str::to_string),
    );
    Ok(models)
}

/// A text-only question with no tools, such as a chat summary.
pub async fn complete_text(
    cfg: &AiProviderConfig,
    system: &str,
    messages: &[AiMessage],
) -> Result<AiResponse, AiError> {
    let dir = tempfile::tempdir().map_err(|e| friendly(cfg.kind, &e.to_string()))?;
    let mut prompt = format!("{system}\n");
    for m in messages {
        prompt.push('\n');
        prompt.push_str(&m.content);
    }
    let model = cfg.effective_model();
    let inv = build_invocation(&CliRequest {
        kind: cfg.kind,
        program: cfg.program(),
        model: &model,
        prompt: &prompt,
        mcp: None,
        dir: dir.path(),
    })?;
    let (events, _rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = run_cli(cfg.kind, inv, &events, &CancelToken::new(), 0).await?;
    Ok(AiResponse {
        content: outcome.text,
        model,
        input_tokens: 0,
        output_tokens: 0,
    })
}

/// The CLI's version line, to check it is installed and starts.
pub async fn probe_version(program: &str) -> Result<String, String> {
    let path = find_program(program).ok_or_else(|| format!("`{program}` was not found."))?;
    let run = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .map_err(|_| "it did not answer within 20 seconds".to_string())?
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&output.stdout);
    match text.lines().find(|l| !l.trim().is_empty()) {
        Some(line) if output.status.success() => Ok(line.trim().to_string()),
        _ => Err(format!("`{program} --version` failed ({})", output.status)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mcp_package_is_the_version_this_build_uses() {
        let lock = include_str!("../../../../Cargo.lock");
        let (_, rest) = lock
            .split_once("name = \"nexql-policy\"\nversion = \"")
            .expect("nexql-policy is locked");
        let version = rest.split('"').next().unwrap();
        assert_eq!(MCP_PACKAGE, format!("nexql-mcp@{version}"));
    }

    /// Runs itself again with a stdin that stays open and silent, the way a
    /// terminal does, and checks CLIs that read it.
    #[cfg(unix)]
    #[test]
    fn checking_a_cli_does_not_hand_it_our_stdin() {
        use std::os::unix::fs::PermissionsExt;
        const INNER: &str = "NEXQL_TEST_OPEN_STDIN";
        if std::env::var_os(INNER).is_none() {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("agent::external::tests::checking_a_cli_does_not_hand_it_our_stdin")
                .env(INNER, "1")
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let open = child.stdin.take();
            let status = child.wait().unwrap();
            drop(open);
            assert!(status.success());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("cli");
        std::fs::write(
            &cli,
            "#!/bin/sh\nread -r line\necho \"a/b $1\" | tr -d ' '\n",
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let program = cli.to_str().unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let soon = Duration::from_secs(10);
            let version = tokio::time::timeout(soon, probe_version(program)).await;
            assert_eq!(version.expect("answers at once").unwrap(), "a/b--version");
            let models =
                tokio::time::timeout(soon, cli_models(AiProviderKind::OpenCode, program)).await;
            assert_eq!(
                models.expect("answers at once").unwrap(),
                ["auto", "a/bmodels"]
            );
        });
    }

    const CLIS: [AiProviderKind; 6] = [
        AiProviderKind::ClaudeCode,
        AiProviderKind::Codex,
        AiProviderKind::OpenCode,
        AiProviderKind::CopilotCli,
        AiProviderKind::Cursor,
        AiProviderKind::GeminiCli,
    ];

    fn events(kind: AiProviderKind, lines: &[&str]) -> (StreamParser, Vec<AgentEvent>) {
        let mut parser = StreamParser::new(kind);
        let events = lines.iter().flat_map(|l| parser.push(l)).collect();
        (parser, events)
    }

    fn tool_names(events: &[AgentEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ToolStarted(c) => Some(c.name.clone()),
                AgentEvent::ToolFinished { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn every_cli_gets_only_the_nexql_tools() {
        let dir = tempfile::tempdir().unwrap();
        let mcp = McpLaunch {
            command: "/opt/nexql-mcp".into(),
            args: vec!["--stdio".into()],
        };
        let exe = std::env::current_exe().unwrap();
        for kind in CLIS {
            let inv = build_invocation(&CliRequest {
                kind,
                program: exe.to_str().unwrap(),
                model: "auto",
                prompt: "hi",
                mcp: Some(&mcp),
                dir: dir.path(),
            })
            .unwrap();
            let files: String = [
                ".cursor/mcp.json",
                ".cursor/cli.json",
                ".gemini/settings.json",
            ]
            .iter()
            .filter_map(|f| std::fs::read_to_string(dir.path().join(f)).ok())
            .collect();
            let all = format!("{:?} {:?} {files}", inv.args, inv.env);
            assert!(all.contains("nexql-mcp"), "{kind:?} has no MCP server");
            assert!(!all.contains("--model"), "{kind:?} passes `auto` on");
            assert!(!all.contains("yolo"), "{kind:?}");
            assert!(!all.contains("dangerously"), "{kind:?}");
            assert_eq!(inv.stdin, "hi\n");
        }
    }

    #[test]
    fn a_missing_cli_is_explained() {
        let dir = tempfile::tempdir().unwrap();
        let err = build_invocation(&CliRequest {
            kind: AiProviderKind::Codex,
            program: "no-such-agent-cli",
            model: "",
            prompt: "hi",
            mcp: None,
            dir: dir.path(),
        })
        .unwrap_err();
        assert!(err.to_string().contains("was not found"));
    }

    #[test]
    fn claude_streams_text_and_tool_steps() {
        let (parser, ev) = events(
            AiProviderKind::ClaudeCode,
            &[
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"mcp__nexql__search_schema","input":{"query":"x"}}]}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"found"}]}]}}"#,
                r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"ok"}}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}]}}"#,
                r#"{"type":"result","is_error":false,"result":"ok","usage":{"input_tokens":3,"output_tokens":1}}"#,
            ],
        );
        assert_eq!(parser.text, "ok");
        assert_eq!(parser.usage.input_tokens, 3);
        assert_eq!(tool_names(&ev), ["search_schema", "search_schema"]);
    }

    #[test]
    fn codex_opencode_copilot_and_gemini_events() {
        let cases: [(AiProviderKind, &[&str]); 4] = [
            (
                AiProviderKind::Codex,
                &[
                    r#"{"type":"item.started","item":{"id":"i1","type":"mcp_tool_call","tool":"orient","arguments":{}}}"#,
                    r#"{"type":"item.completed","item":{"id":"i1","type":"mcp_tool_call","result":{"content":[{"type":"text","text":"r"}]},"error":null,"status":"completed"}}"#,
                    r#"{"type":"item.completed","item":{"id":"i2","type":"agent_message","text":"ok"}}"#,
                ],
            ),
            (
                AiProviderKind::OpenCode,
                &[
                    r#"{"type":"tool_use","part":{"callID":"c","tool":"nexql_orient","state":{"status":"completed","input":{},"output":"r"}}}"#,
                    r#"{"type":"text","part":{"text":"ok"}}"#,
                ],
            ),
            (
                AiProviderKind::CopilotCli,
                &[
                    r#"{"type":"tool.execution_start","data":{"toolCallId":"c","toolName":"nexql-orient","arguments":{}}}"#,
                    r#"{"type":"tool.execution_complete","data":{"toolCallId":"c","success":true,"result":{"content":"r"}}}"#,
                    r#"{"type":"assistant.message_delta","data":{"deltaContent":"ok"}}"#,
                    r#"{"type":"assistant.message","data":{"content":"ok","outputTokens":2}}"#,
                ],
            ),
            (
                AiProviderKind::GeminiCli,
                &[
                    r#"{"type":"tool_use","tool_id":"c","tool_name":"orient","parameters":{}}"#,
                    r#"{"type":"tool_result","tool_id":"c","status":"success","output":"r"}"#,
                    r#"{"type":"message","role":"assistant","content":"ok","delta":true}"#,
                ],
            ),
        ];
        for (kind, lines) in cases {
            let (parser, ev) = events(kind, lines);
            assert_eq!(parser.text, "ok", "{kind:?}");
            assert_eq!(tool_names(&ev), ["orient", "orient"], "{kind:?}");
            assert!(parser.error.is_none(), "{kind:?}");
        }
    }

    #[test]
    fn a_reported_error_is_kept() {
        let (parser, _) = events(
            AiProviderKind::Codex,
            &[r#"{"type":"turn.failed","error":{"message":"quota"}}"#],
        );
        assert_eq!(parser.error.as_deref(), Some("quota"));
    }

    #[test]
    fn earlier_turns_are_part_of_the_prompt() {
        let history = [
            AgentMessage::User("first".into()),
            AgentMessage::Assistant {
                text: "answer".into(),
                tool_calls: Vec::new(),
                reasoning_items: Vec::new(),
            },
        ];
        let prompt = render_prompt("sys", &history, "second", true);
        for part in [
            "sys",
            "User: first",
            "Assistant: answer",
            "second",
            "`nexql`",
        ] {
            assert!(prompt.contains(part), "{part}");
        }
    }

    /// Runs each installed CLI against the real MCP server with no database
    /// behind it. Spends a little of the person's plan, so it is opt-in:
    /// `cargo test -p nexql-ai -- --ignored live_cli --nocapture`.
    #[tokio::test]
    #[ignore = "calls the installed agent CLIs"]
    async fn live_cli() {
        let only = std::env::var("NEXQL_LIVE_CLI").unwrap_or_default();
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        std::fs::write(
            &config,
            "default_profile = \"demo\"\n[profiles.demo]\nhost = \"127.0.0.1\"\nport = 1\n\
             dbname = \"demo\"\nuser = \"demo\"\naccess_mode = \"read\"\n",
        )
        .unwrap();
        let mcp = resolve_mcp(vec![
            "--config".into(),
            config.to_string_lossy().into_owned(),
            "--stdio".into(),
        ])
        .expect("nexql-mcp or npx");
        let prompt = "Call the nexql `list_connections` tool once, then reply with the \
                      connection name only.";
        for kind in CLIS {
            if !only.is_empty() && only != kind.id() {
                continue;
            }
            if find_program(kind.default_base_url()).is_none() {
                println!("{}: not installed", kind.id());
                continue;
            }
            let work = tempfile::tempdir().unwrap();
            let inv = build_invocation(&CliRequest {
                kind,
                program: kind.default_base_url(),
                model: &std::env::var("NEXQL_LIVE_MODEL").unwrap_or_default(),
                prompt,
                mcp: Some(&mcp),
                dir: work.path(),
            })
            .unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let result = run_cli(kind, inv, &tx, &CancelToken::new(), 5).await;
            drop(tx);
            let mut steps = Vec::new();
            while let Some(ev) = rx.recv().await {
                if !matches!(ev, AgentEvent::TextDelta(_) | AgentEvent::ReasoningDelta(_)) {
                    steps.push(format!("{ev:?}").chars().take(200).collect::<String>());
                }
            }
            println!("{}: {result:?}\n  {}", kind.id(), steps.join("\n  "));
        }
    }
}
