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
const MCP_PACKAGE: &str = "nexql-mcp@0.8.1";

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
            AgentMessage::UserWithImages { text, images } => {
                let tags = images
                    .iter()
                    .map(|img| format!("[Attached image: {}]", img.label))
                    .collect::<Vec<_>>()
                    .join(" ");
                Some(if text.trim().is_empty() {
                    format!("User: {tags}")
                } else {
                    format!("User: {text}\n{tags}")
                })
            }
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
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"mcp__nexql__inspect_or_search","input":{"query":"x"}}]}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"found"}]}]}}"#,
                r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"ok"}}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}]}}"#,
                r#"{"type":"result","is_error":false,"result":"ok","usage":{"input_tokens":3,"output_tokens":1}}"#,
            ],
        );
        assert_eq!(parser.text, "ok");
        assert_eq!(parser.usage.input_tokens, 3);
        assert_eq!(tool_names(&ev), ["inspect_or_search", "inspect_or_search"]);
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

    fn exe() -> String {
        std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
        args.windows(2).any(|w| w[0] == flag && w[1] == value)
    }

    fn request<'a>(
        kind: AiProviderKind,
        program: &'a str,
        model: &'a str,
        mcp: Option<&'a McpLaunch>,
        dir: &'a Path,
    ) -> CliRequest<'a> {
        CliRequest {
            kind,
            program,
            model,
            prompt: "hi",
            mcp,
            dir,
        }
    }

    fn nexql_mcp() -> McpLaunch {
        McpLaunch {
            command: "/opt/nexql-mcp".into(),
            args: vec!["--stdio".into()],
        }
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[cfg(unix)]
    /// `probe_version`, retried while the script just written is "Text file
    /// busy": another test thread forking can briefly hold its write handle.
    #[cfg(unix)]
    async fn probe_fresh(program: &str) -> Result<String, String> {
        let mut out = probe_version(program).await;
        for _ in 0..50 {
            match &out {
                Err(e) if e.contains("busy") => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    out = probe_version(program).await;
                }
                _ => break,
            }
        }
        out
    }

    #[cfg(unix)]
    fn script(dir: &Path, name: &str, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    fn sh(dir: &Path, body: &str) -> Invocation {
        Invocation {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), body.into()],
            env: Vec::new(),
            stdin: "hello\n".into(),
            cwd: dir.to_path_buf(),
        }
    }

    #[test]
    fn text_of_flattens_every_shape() {
        assert_eq!(text_of(&Value::Null), "");
        assert_eq!(text_of(&json!("plain")), "plain");
        assert_eq!(
            text_of(&json!(["a", {"text": "b"}, {"content": [{"text": "c"}]}])),
            "a\nb\nc"
        );
        assert_eq!(text_of(&json!({"other": 1})), r#"{"other":1}"#);
        assert_eq!(text_of(&json!(42)), "42");
    }

    #[test]
    fn prompt_without_tools_says_so_and_skips_empty_turns() {
        let history = [
            AgentMessage::Assistant {
                text: "   ".into(),
                tool_calls: vec![],
                reasoning_items: vec![],
            },
            AgentMessage::ToolResult {
                call_id: "1".into(),
                name: "x".into(),
                content: "r".into(),
                is_error: false,
            },
        ];
        let p = render_prompt("  sys  ", &history, "now", false);
        assert!(p.starts_with("sys"));
        assert!(p.contains("No database tools are available"));
        assert!(!p.contains("Conversation so far"));
        assert!(p.ends_with("## Current request\n\nnow"));
    }

    #[test]
    fn find_program_handles_blank_paths_and_files() {
        assert_eq!(find_program("  "), None);
        assert_eq!(find_program("/no/such/dir/tool"), None);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tool");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(find_program(file.to_str().unwrap()), Some(file.clone()));
        #[cfg(unix)]
        assert!(find_program("sh").is_some());
    }

    #[test]
    fn mcp_launch_appends_the_server_args() {
        // Depends on what is installed here; checked only when one is found.
        if let Some(launch) = resolve_mcp(vec!["--config".into(), "c.toml".into()]) {
            assert!(!launch.command.is_empty());
            assert_eq!(launch.args.last().map(String::as_str), Some("c.toml"));
        }
    }

    #[test]
    fn claude_flags_depend_on_mcp_and_model() {
        let dir = tempfile::tempdir().unwrap();
        let exe = exe();
        let mcp = nexql_mcp();
        let with = build_invocation(&request(
            AiProviderKind::ClaudeCode,
            &exe,
            "opus",
            Some(&mcp),
            dir.path(),
        ))
        .unwrap();
        assert!(has_pair(&with.args, "--allowedTools", "mcp__nexql__*"));
        assert!(has_pair(&with.args, "--model", "opus"));
        assert!(with.args.iter().any(|a| a.contains("/opt/nexql-mcp")));
        let without = build_invocation(&request(
            AiProviderKind::ClaudeCode,
            &exe,
            "default",
            None,
            dir.path(),
        ))
        .unwrap();
        assert!(has_pair(&without.args, "--disallowedTools", "mcp__*"));
        assert!(!without.args.iter().any(|a| a == "--model"));
        assert!(!without.args.iter().any(|a| a == "--mcp-config"));
    }

    #[test]
    fn codex_and_opencode_pass_the_server_and_model() {
        let dir = tempfile::tempdir().unwrap();
        let exe = exe();
        let mcp = nexql_mcp();
        let codex = build_invocation(&request(
            AiProviderKind::Codex,
            &exe,
            "gpt-x",
            Some(&mcp),
            dir.path(),
        ))
        .unwrap();
        assert!(has_pair(&codex.args, "--model", "gpt-x"));
        assert!(
            codex
                .args
                .contains(&"mcp_servers.nexql.command=\"/opt/nexql-mcp\"".to_string())
        );
        assert!(
            codex
                .args
                .contains(&"mcp_servers.nexql.args=[\"--stdio\"]".to_string())
        );
        assert!(
            codex
                .args
                .contains(&"mcp_servers.nexql.tool_timeout_sec=240".to_string())
        );
        assert_eq!(codex.args.last().map(String::as_str), Some("-"));
        let plain = build_invocation(&request(
            AiProviderKind::Codex,
            &exe,
            "auto",
            None,
            dir.path(),
        ))
        .unwrap();
        assert!(!plain.args.iter().any(|a| a.contains("mcp_servers")));
        assert!(!plain.args.iter().any(|a| a == "--model"));

        let oc = build_invocation(&request(
            AiProviderKind::OpenCode,
            &exe,
            "anthropic/x",
            Some(&mcp),
            dir.path(),
        ))
        .unwrap();
        assert!(has_pair(&oc.args, "--model", "anthropic/x"));
        assert_eq!(oc.env[0].0, "OPENCODE_CONFIG_CONTENT");
        let config: Value = serde_json::from_str(&oc.env[0].1).unwrap();
        assert_eq!(config["mcp"]["nexql"]["command"][0], "/opt/nexql-mcp");
        assert_eq!(config["mcp"]["nexql"]["command"][1], "--stdio");
        assert_eq!(config["agent"]["nexql-sql"]["tools"]["nexql_*"], true);
        assert_eq!(config["permission"]["bash"], "deny");
        let plain = build_invocation(&request(
            AiProviderKind::OpenCode,
            &exe,
            "",
            None,
            dir.path(),
        ))
        .unwrap();
        let config: Value = serde_json::from_str(&plain.env[0].1).unwrap();
        assert!(config.get("mcp").is_none());
    }

    #[test]
    fn copilot_cursor_and_gemini_take_the_server_in_their_own_format() {
        let dir = tempfile::tempdir().unwrap();
        let exe = exe();
        let mcp = nexql_mcp();
        let cop = build_invocation(&request(
            AiProviderKind::CopilotCli,
            &exe,
            "m1",
            Some(&mcp),
            dir.path(),
        ))
        .unwrap();
        assert!(cop.args.contains(&"--available-tools=nexql".to_string()));
        assert!(cop.args.contains(&"--allow-tool=nexql".to_string()));
        assert!(has_pair(&cop.args, "--model", "m1"));
        let idx = cop
            .args
            .iter()
            .position(|a| a == "--additional-mcp-config")
            .unwrap();
        let cfg: Value = serde_json::from_str(&cop.args[idx + 1]).unwrap();
        assert_eq!(cfg["mcpServers"]["nexql"]["type"], "local");
        assert_eq!(cfg["mcpServers"]["nexql"]["tools"][0], "*");
        let none = build_invocation(&request(
            AiProviderKind::CopilotCli,
            &exe,
            "",
            None,
            dir.path(),
        ))
        .unwrap();
        assert!(none.args.contains(&"--available-tools=none".to_string()));

        let cursor_dir = tempfile::tempdir().unwrap();
        let cur = build_invocation(&request(
            AiProviderKind::Cursor,
            &exe,
            "auto",
            Some(&mcp),
            cursor_dir.path(),
        ))
        .unwrap();
        assert!(!cur.args.iter().any(|a| a == "--model"));
        assert!(cur.args.contains(&"--trust".to_string()));
        let servers = read_json(&cursor_dir.path().join(".cursor/mcp.json"));
        assert_eq!(servers["mcpServers"]["nexql"]["command"], "/opt/nexql-mcp");
        let perms = read_json(&cursor_dir.path().join(".cursor/cli.json"));
        assert_eq!(perms["permissions"]["allow"][0], "Mcp(nexql:*)");
        assert!(
            perms["permissions"]["deny"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d == "Shell(*)")
        );
        let bare_dir = tempfile::tempdir().unwrap();
        build_invocation(&request(
            AiProviderKind::Cursor,
            &exe,
            "",
            None,
            bare_dir.path(),
        ))
        .unwrap();
        let servers = read_json(&bare_dir.path().join(".cursor/mcp.json"));
        assert!(servers["mcpServers"].as_object().unwrap().is_empty());
        // A config file that cannot be written is reported, not panicked on.
        let file = dir.path().join("not-a-dir");
        std::fs::write(&file, "x").unwrap();
        let err = build_invocation(&request(AiProviderKind::Cursor, &exe, "auto", None, &file))
            .unwrap_err();
        assert!(matches!(err, AiError::ProviderNotConfigured(..)));

        let gem_dir = tempfile::tempdir().unwrap();
        let gem = build_invocation(&request(
            AiProviderKind::GeminiCli,
            &exe,
            "pro",
            Some(&mcp),
            gem_dir.path(),
        ))
        .unwrap();
        assert!(has_pair(&gem.args, "--allowed-mcp-server-names", "nexql"));
        assert!(
            gem.env
                .contains(&("GEMINI_CLI_TRUST_WORKSPACE".to_string(), "true".to_string()))
        );
        let settings = read_json(&gem_dir.path().join(".gemini/settings.json"));
        assert_eq!(settings["mcpServers"]["nexql"]["trust"], true);
        let gem_none_dir = tempfile::tempdir().unwrap();
        let gem = build_invocation(&request(
            AiProviderKind::GeminiCli,
            &exe,
            "",
            None,
            gem_none_dir.path(),
        ))
        .unwrap();
        assert!(!gem.args.iter().any(|a| a == "--allowed-mcp-server-names"));
        let settings = read_json(&gem_none_dir.path().join(".gemini/settings.json"));
        assert!(settings["mcpServers"].as_object().unwrap().is_empty());

        let err = build_invocation(&request(
            AiProviderKind::Anthropic,
            &exe,
            "",
            None,
            dir.path(),
        ))
        .unwrap_err();
        assert!(matches!(err, AiError::UnsupportedProvider(_)));
    }

    #[test]
    fn claude_streams_thinking_and_skips_repeats() {
        let (parser, ev) = events(
            AiProviderKind::ClaudeCode,
            &[
                r#"{"type":"stream_event","event":{"delta":{"type":"thinking_delta","thinking":"hmm"}}}"#,
                r#"{"type":"stream_event","event":{"delta":{"type":"signature_delta"}}}"#,
                r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"Hi"}}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hi"}]}}"#,
                r#"{"type":"unknown_kind"}"#,
                "not json",
            ],
        );
        assert!(ev.contains(&AgentEvent::ReasoningDelta("hmm".into())));
        assert_eq!(parser.text, "Hi");
    }

    #[test]
    fn claude_result_fills_in_text_only_when_nothing_streamed() {
        let (p, ev) = events(
            AiProviderKind::ClaudeCode,
            &[r#"{"type":"result","is_error":false,"result":"whole answer"}"#],
        );
        assert_eq!(p.text, "whole answer");
        assert!(ev.contains(&AgentEvent::TextDelta("whole answer".into())));

        let (p, _) = events(
            AiProviderKind::ClaudeCode,
            &[
                r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"A"}}}"#,
                r#"{"type":"result","is_error":false,"result":"A"}"#,
            ],
        );
        assert_eq!(p.text, "A");

        // Whole messages that were not streamed are joined by a blank line.
        let (p, _) = events(
            AiProviderKind::ClaudeCode,
            &[
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"one"}]}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"two"}]}}"#,
            ],
        );
        assert_eq!(p.text, "one\n\ntwo");

        let (p, _) = events(
            AiProviderKind::ClaudeCode,
            &[r#"{"type":"result","is_error":true,"result":"rate limited"}"#],
        );
        assert_eq!(p.error.as_deref(), Some("rate limited"));
    }

    #[test]
    fn tool_steps_are_deduplicated_and_summarised() {
        let (_, ev) = events(
            AiProviderKind::ClaudeCode,
            &[
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"mcp__nexql__query","input":{}}]}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"mcp__nexql__query","input":{}}]}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"unknown","content":"x"}]}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"","is_error":true}]}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u2","name":"mcp__nexql__orient","input":{}}]}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u2","content":"hello"}]}}"#,
            ],
        );
        let starts = ev
            .iter()
            .filter(|e| matches!(e, AgentEvent::ToolStarted(_)))
            .count();
        assert_eq!(starts, 2);
        assert!(matches!(
            &ev[1],
            AgentEvent::ToolFinished { is_error: true, summary, .. } if summary == "failed"
        ));
        assert!(matches!(
            &ev[3],
            AgentEvent::ToolFinished { is_error: false, content, summary, .. }
                if content == "hello" && summary == "5 characters"
        ));
    }

    #[test]
    fn cursor_streams_partials_and_reports_tools() {
        let (p, ev) = events(
            AiProviderKind::Cursor,
            &[
                r#"{"type":"assistant","timestamp_ms":1,"message":{"content":[{"type":"text","text":"Hel"}]}}"#,
                r#"{"type":"assistant","timestamp_ms":2,"message":{"content":[{"type":"text","text":"lo"}]}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hello"}]}}"#,
                r#"{"type":"tool_call","subtype":"started","call_id":"c1","tool_call":{"readToolCall":{"args":{"toolName":"nexql-orient","args":{"q":1}}}}}"#,
                r#"{"type":"tool_call","subtype":"completed","call_id":"c1","tool_call":{"readToolCall":{"result":{"error":{"message":"bad"}}}}}"#,
                r#"{"type":"tool_call","subtype":"started","call_id":"c2","tool_call":{"writeToolCall":{"args":{"name":"other_tool"}}}}"#,
                r#"{"type":"tool_call","subtype":"completed","call_id":"c2","tool_call":{"writeToolCall":{"result":{"success":{"content":"ok"}}}}}"#,
            ],
        );
        assert_eq!(p.text, "Hello");
        assert_eq!(
            tool_names(&ev),
            ["orient", "orient", "other_tool", "other_tool"]
        );
        assert!(
            ev.iter()
                .any(|e| matches!(e, AgentEvent::ToolFinished { call_id, is_error: true, .. } if call_id == "c1"))
        );

        let (_, ev) = events(
            AiProviderKind::Cursor,
            &[r#"{"type":"tool_call","subtype":"started","call_id":"c3","tool_call":{}}"#],
        );
        assert_eq!(tool_names(&ev), ["tool"]);
    }

    #[test]
    fn codex_failures_usage_and_reasoning() {
        let (p, ev) = events(
            AiProviderKind::Codex,
            &[
                r#"{"type":"item.started","item":{"id":"i1","type":"mcp_tool_call","tool":"orient","arguments":{}}}"#,
                r#"{"type":"item.completed","item":{"id":"i1","type":"mcp_tool_call","status":"failed","error":{"message":"db down"},"result":null}}"#,
                r#"{"type":"item.completed","item":{"id":"i2","type":"reasoning","text":"thinking"}}"#,
                r#"{"type":"item.completed","item":{"id":"i3","type":"agent_message","text":"first"}}"#,
                r#"{"type":"item.completed","item":{"id":"i4","type":"agent_message","text":"second"}}"#,
                r#"{"type":"turn.completed","usage":{"input_tokens":4,"output_tokens":2,"cached_input_tokens":1}}"#,
                r#"{"type":"item.started","item":{"id":"i5","type":"command_execution"}}"#,
            ],
        );
        assert!(
            ev.iter().any(|e| matches!(e, AgentEvent::ToolFinished { is_error: true, content, .. } if content.contains("db down")))
        );
        assert!(ev.contains(&AgentEvent::ReasoningDelta("thinking".into())));
        assert_eq!(p.text, "first\n\nsecond");
        assert_eq!(p.usage.input_tokens, 4);
        assert_eq!(p.usage.cache_read_tokens, 1);

        let (p, _) = events(
            AiProviderKind::Codex,
            &[r#"{"type":"error","message":"login needed"}"#],
        );
        assert_eq!(p.error.as_deref(), Some("login needed"));
    }

    #[test]
    fn opencode_steps_errors_and_usage() {
        let (p, ev) = events(
            AiProviderKind::OpenCode,
            &[
                r#"{"type":"reasoning","part":{"text":"plan"}}"#,
                r#"{"type":"tool_use","part":{"id":"t1","tool":"nexql_orient","state":{"status":"running","input":{}}}}"#,
                r#"{"type":"tool_use","part":{"callID":"t1","tool":"nexql_orient","state":{"status":"error","input":{},"error":"no such table\nmore"}}}"#,
                r#"{"type":"tool_use","part":{"callID":"t2","tool":"nexql_query","state":{"status":"completed","input":{},"content":"rows"}}}"#,
                r#"{"type":"step_finish","part":{"tokens":{"input":5,"output":3,"cache":{"read":2}}}}"#,
            ],
        );
        assert!(ev.contains(&AgentEvent::ReasoningDelta("plan".into())));
        assert_eq!(tool_names(&ev), ["orient", "orient", "query", "query"]);
        assert!(matches!(
            &ev[2],
            AgentEvent::ToolFinished { is_error: true, summary, .. } if summary == "no such table"
        ));
        assert!(matches!(
            &ev[4],
            AgentEvent::ToolFinished { content, is_error: false, .. } if content == "rows"
        ));
        assert_eq!(p.usage.input_tokens, 5);
        assert_eq!(p.usage.cache_read_tokens, 2);

        let (p, _) = events(
            AiProviderKind::OpenCode,
            &[r#"{"type":"error","error":{"name":"APIError"}}"#],
        );
        assert_eq!(p.error.as_deref(), Some("APIError"));
        let (p, _) = events(
            AiProviderKind::OpenCode,
            &[r#"{"type":"error","error":"plain"}"#],
        );
        assert_eq!(p.error.as_deref(), Some("plain"));
    }

    #[test]
    fn copilot_reasoning_failures_and_exit_codes() {
        let (p, ev) = events(
            AiProviderKind::CopilotCli,
            &[
                r#"{"type":"assistant.reasoning_delta","data":{"deltaContent":"ponder"}}"#,
                r#"{"type":"tool.execution_start","data":{"toolCallId":"k1","toolName":"nexql-orient","arguments":{}}}"#,
                r#"{"type":"tool.execution_complete","data":{"toolCallId":"k1","success":false,"error":{"message":"denied"}}}"#,
                r#"{"type":"assistant.message","data":{"content":"whole","outputTokens":7}}"#,
            ],
        );
        assert!(ev.contains(&AgentEvent::ReasoningDelta("ponder".into())));
        assert_eq!(p.text, "whole");
        assert_eq!(p.usage.output_tokens, 7);
        assert!(
            ev.iter()
                .any(|e| matches!(e, AgentEvent::ToolFinished { is_error: true, .. }))
        );

        let (p, _) = events(
            AiProviderKind::CopilotCli,
            &[r#"{"type":"session.error","data":{"message":"auth failed"}}"#],
        );
        assert_eq!(p.error.as_deref(), Some("auth failed"));
        let (p, _) = events(
            AiProviderKind::CopilotCli,
            &[r#"{"type":"result","exitCode":2}"#],
        );
        assert_eq!(p.error.as_deref(), Some("the run failed"));
        let (p, _) = events(
            AiProviderKind::CopilotCli,
            &[r#"{"type":"result","exitCode":0}"#],
        );
        assert!(p.error.is_none());
    }

    #[test]
    fn gemini_errors_warnings_and_stats() {
        let (p, ev) = events(
            AiProviderKind::GeminiCli,
            &[
                r#"{"type":"message","role":"user","content":"ignored"}"#,
                r#"{"type":"tool_use","tool_id":"g1","tool_name":"orient","parameters":{}}"#,
                r#"{"type":"tool_result","tool_id":"g1","status":"error","error":{"message":"nope"}}"#,
                r#"{"type":"error","severity":"warning","message":"slow"}"#,
                r#"{"type":"result","status":"success","stats":{"input_tokens":6,"output_tokens":1,"cached":3}}"#,
                r#"{"type":"something_else"}"#,
            ],
        );
        assert_eq!(p.text, "");
        assert!(p.error.is_none());
        assert_eq!(p.usage.input_tokens, 6);
        assert_eq!(p.usage.cache_read_tokens, 3);
        assert!(
            ev.iter()
                .any(|e| matches!(e, AgentEvent::ToolFinished { is_error: true, .. }))
        );
        let (p, _) = events(
            AiProviderKind::GeminiCli,
            &[r#"{"type":"error","severity":"error","message":"bad key"}"#],
        );
        assert_eq!(p.error.as_deref(), Some("bad key"));
        let (p, _) = events(
            AiProviderKind::GeminiCli,
            &[r#"{"type":"result","status":"error","error":{"message":"quota"}}"#],
        );
        assert_eq!(p.error.as_deref(), Some("quota"));
    }

    #[test]
    fn a_kind_without_a_cli_parses_nothing() {
        let mut parser = StreamParser::new(AiProviderKind::Offline);
        assert!(parser.push(r#"{"type":"result","result":"x"}"#).is_empty());
        assert_eq!(parser.text, "");
    }

    #[test]
    fn sign_in_failures_get_a_hint() {
        let e = friendly(AiProviderKind::Codex, " Not signed in: run the login ").to_string();
        assert!(e.contains("Sign in by running"), "{e}");
        let e = friendly(AiProviderKind::Codex, "boom").to_string();
        assert!(!e.contains("Sign in"), "{e}");
        assert!(e.contains("boom"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_cli_forwards_events_and_returns_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let body = r##"read line; printf '%s\n' "{\"type\":\"result\",\"is_error\":false,\"result\":\"got $line $NEXQL_T\",\"usage\":{\"input_tokens\":2,\"output_tokens\":1}}""##;
        let mut inv = sh(dir.path(), body);
        inv.env = vec![("NEXQL_T".into(), "envok".into())];
        let out = run_cli(
            AiProviderKind::ClaudeCode,
            inv,
            &tx,
            &CancelToken::new(),
            10,
        )
        .await
        .unwrap();
        assert_eq!(out.text, "got hello envok");
        assert_eq!(out.stop, StopReason::Done);
        drop(tx);
        let mut seen = Vec::new();
        while let Some(ev) = rx.recv().await {
            seen.push(ev);
        }
        assert!(seen.contains(&AgentEvent::TextDelta("got hello envok".into())));
        assert!(seen.contains(&AgentEvent::Usage(Usage {
            input_tokens: 2,
            output_tokens: 1,
            cache_read_tokens: 0,
        })));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_cli_reports_the_cli_error_stderr_or_silence() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = CancelToken::new();
        let body = r#"echo '{"type":"result","is_error":true,"result":"quota gone"}'"#;
        let err = run_cli(
            AiProviderKind::ClaudeCode,
            sh(dir.path(), body),
            &tx,
            &cancel,
            10,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("quota gone"), "{err}");

        let err = run_cli(
            AiProviderKind::ClaudeCode,
            sh(dir.path(), "echo 'please log in' >&2"),
            &tx,
            &cancel,
            10,
        )
        .await
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("please log in") && msg.contains("Sign in"),
            "{msg}"
        );

        let err = run_cli(
            AiProviderKind::ClaudeCode,
            sh(dir.path(), "true"),
            &tx,
            &cancel,
            10,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("returned no answer"), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_stops_the_process_and_keeps_partial_text() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = CancelToken::new();
        cancel.cancel();
        let out = run_cli(
            AiProviderKind::ClaudeCode,
            sh(dir.path(), "exec sleep 30"),
            &tx,
            &cancel,
            10,
        )
        .await
        .unwrap();
        assert_eq!(out.stop, StopReason::Cancelled);
        assert_eq!(out.text, "");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn tool_budget_stops_a_runaway_cli() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let body = r#"echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"mcp__nexql__x","input":{}}]}}'; echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b","name":"mcp__nexql__x","input":{}}]}}'; exec sleep 30"#;
        let out = run_cli(
            AiProviderKind::ClaudeCode,
            sh(dir.path(), body),
            &tx,
            &CancelToken::new(),
            1,
        )
        .await
        .unwrap();
        assert_eq!(out.stop, StopReason::MaxSteps);
    }

    #[tokio::test]
    async fn a_program_that_will_not_start_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let inv = Invocation {
            program: PathBuf::from("/nonexistent/nexql-test-cli"),
            args: vec![],
            env: vec![],
            stdin: String::new(),
            cwd: dir.path().to_path_buf(),
        };
        let err = run_cli(AiProviderKind::ClaudeCode, inv, &tx, &CancelToken::new(), 1)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Claude Code"), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn model_lists_and_version_probes_read_the_cli() {
        let dir = tempfile::tempdir().unwrap();
        let program = script(
            dir.path(),
            "opencode",
            "echo 'openai/gpt-4o'\necho 'not a model'\necho '  anthropic/claude  '\necho 'x/y z'\necho \"$1\" >/dev/null",
        );
        let models = cli_models(AiProviderKind::OpenCode, &program)
            .await
            .unwrap();
        assert_eq!(models, ["auto", "openai/gpt-4o", "anthropic/claude"]);

        let missing = cli_models(AiProviderKind::OpenCode, "/no/such/opencode")
            .await
            .unwrap_err();
        assert!(missing.to_string().contains("was not found"), "{missing}");

        let claude = cli_models(AiProviderKind::ClaudeCode, "claude")
            .await
            .unwrap();
        assert_eq!(claude[0], "auto");
        assert!(claude.contains(&"opus".to_string()));

        let version = script(dir.path(), "tool-v", "echo\necho 'tool 1.2.3'");
        assert_eq!(probe_fresh(&version).await.unwrap(), "tool 1.2.3");
        let broken = script(dir.path(), "tool-bad", "exit 3");
        let err = probe_fresh(&broken).await.unwrap_err();
        assert!(err.contains("failed"), "{err}");
        let err = probe_version("no-such-cli-nexql-test").await.unwrap_err();
        assert!(err.contains("was not found"), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn text_only_questions_run_the_cli_without_tools() {
        let dir = tempfile::tempdir().unwrap();
        let program = script(
            dir.path(),
            "claude",
            r##"cat >/dev/null
printf '%s\n' '{"type":"result","result":"done"}'"##,
        );
        let cfg = AiProviderConfig {
            kind: AiProviderKind::ClaudeCode,
            base_url: program,
            model: String::new(),
            ..Default::default()
        };
        let resp = complete_text(
            &cfg,
            "SYS",
            &[AiMessage {
                role: "user".into(),
                content: "Q".into(),
            }],
        )
        .await
        .unwrap();
        assert_eq!(resp.content, "done");
        assert_eq!(resp.model, "auto");

        // The program must exist before the kind is checked.
        let cfg = AiProviderConfig {
            kind: AiProviderKind::Anthropic,
            base_url: "/bin/sh".into(),
            ..Default::default()
        };
        assert!(matches!(
            complete_text(&cfg, "S", &[]).await,
            Err(AiError::UnsupportedProvider(_))
        ));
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
