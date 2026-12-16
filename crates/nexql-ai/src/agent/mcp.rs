//! Minimal MCP stdio client + hub (JSON-RPC 2.0, newline-delimited).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, oneshot};

use super::backend::ToolBackend;
use super::types::{ToolDef, ToolResult};
use crate::error::AiError;

const PROTOCOL_VERSION: &str = "2025-06-18";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const INIT_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct McpServerConfig {
    #[serde(skip)]
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub enabled: bool,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            enabled: true,
        }
    }
}

#[derive(Deserialize, Default)]
struct ServersFile {
    #[serde(default)]
    mcp_servers: BTreeMap<String, McpServerConfig>,
}

/// Parses `[mcp_servers.<name>]` tables (command, args, env, enabled).
pub fn parse_mcp_servers(toml_src: &str) -> Result<Vec<McpServerConfig>, AiError> {
    let f: ServersFile = toml::from_str(toml_src).map_err(|e| AiError::Json(e.to_string()))?;
    Ok(f.mcp_servers
        .into_iter()
        .map(|(name, mut c)| {
            c.name = name;
            c
        })
        .filter(|c| c.enabled && !c.command.trim().is_empty())
        .collect())
}

/// Loads servers from a file; a missing file means none configured.
pub fn load_mcp_servers(path: &Path) -> Result<Vec<McpServerConfig>, AiError> {
    match std::fs::read_to_string(path) {
        Ok(s) => parse_mcp_servers(&s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(AiError::Http(format!("read {}: {e}", path.display()))),
    }
}

/// Loads and merges servers from multiple TOML files (later files override by name).
pub fn load_mcp_servers_merged(paths: &[&Path]) -> Result<Vec<McpServerConfig>, AiError> {
    let mut by_name: BTreeMap<String, McpServerConfig> = BTreeMap::new();
    for path in paths {
        for cfg in load_mcp_servers(path)? {
            by_name.insert(cfg.name.clone(), cfg);
        }
    }
    Ok(by_name.into_values().collect())
}

/// Model-safe tool name: `[a-zA-Z0-9_-]`, at most 64 chars.
pub fn exposed_name(server: &str, tool: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let mut n = format!("{}__{}", clean(server), clean(tool));
    n.truncate(64);
    n
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

pub struct McpClient {
    pub name: String,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Pending,
    next_id: AtomicU64,
    _child: Mutex<Child>,
    /// exposed name → original tool name
    originals: HashMap<String, String>,
    tools: Vec<ToolDef>,
}

impl McpClient {
    pub async fn connect(cfg: &McpServerConfig) -> Result<Self, AiError> {
        let mut command = Command::new(&cfg.command);
        // CREATE_NO_WINDOW: the server must not open a console window.
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let mut child = command
            .args(&cfg.args)
            .envs(&cfg.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| AiError::Http(format!("spawn `{}`: {e}", cfg.command)))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AiError::Http("no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AiError::Http("no stdout".into()))?;

        let pending: Pending = Arc::default();
        let p = pending.clone();
        let (srv_tx, mut srv_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let has_method = v.get("method").is_some();
                if let (Some(id), false) = (v.get("id").and_then(Value::as_u64), has_method) {
                    if let Some(tx) = p.lock().await.remove(&id) {
                        let r = match v.get("error") {
                            Some(e) => {
                                Err(e["message"].as_str().unwrap_or("MCP error").to_string())
                            }
                            None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                        };
                        let _ = tx.send(r);
                    }
                } else if has_method && v.get("id").is_some() {
                    let _ = srv_tx.send(v);
                }
            }
            // Server exited: fail everything still waiting.
            for (_, tx) in p.lock().await.drain() {
                let _ = tx.send(Err("MCP server exited".into()));
            }
        });

        let stdin = Arc::new(Mutex::new(stdin));
        let reply_stdin = Arc::clone(&stdin);
        tokio::spawn(async move {
            while let Some(req) = srv_rx.recv().await {
                let method = req["method"].as_str().unwrap_or_default();
                let body = if method == "ping" {
                    json!({"jsonrpc":"2.0","id":req["id"],"result":{}})
                } else {
                    json!({"jsonrpc":"2.0","id":req["id"],
                           "error":{"code":-32601,"message":"method not supported by NexQL Desktop"}})
                };
                let mut line = body.to_string();
                line.push('\n');
                let mut w = reply_stdin.lock().await;
                if w.write_all(line.as_bytes()).await.is_err() || w.flush().await.is_err() {
                    break;
                }
            }
        });

        let mut client = Self {
            name: cfg.name.clone(),
            stdin,
            pending,
            next_id: AtomicU64::new(1),
            _child: Mutex::new(child),
            originals: HashMap::new(),
            tools: Vec::new(),
        };

        tokio::time::timeout(INIT_TIMEOUT, client.initialize())
            .await
            .map_err(|_| AiError::Http(format!("MCP `{}` initialize timed out", cfg.name)))??;
        Ok(client)
    }

    async fn write(&self, v: &Value) -> Result<(), AiError> {
        let mut line = v.to_string();
        line.push('\n');
        let mut w = self.stdin.lock().await;
        w.write_all(line.as_bytes())
            .await
            .map_err(|e| AiError::Http(format!("MCP write: {e}")))?;
        w.flush().await.map_err(|e| AiError::Http(e.to_string()))
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, AiError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        self.write(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        let res = tokio::time::timeout(REQUEST_TIMEOUT, rx).await;
        match res {
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(AiError::Http(format!("MCP `{method}` timed out")))
            }
            Ok(Err(_)) => Err(AiError::Http("MCP connection closed".into())),
            Ok(Ok(Err(msg))) => Err(AiError::Http(msg)),
            Ok(Ok(Ok(v))) => Ok(v),
        }
    }

    async fn initialize(&mut self) -> Result<(), AiError> {
        self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "nexql-desktop", "version": env!("CARGO_PKG_VERSION")}
            }),
        )
        .await?;
        self.write(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await?;

        let mut cursor: Option<String> = None;
        loop {
            let params = cursor.as_ref().map_or(json!({}), |c| json!({"cursor": c}));
            let r = self.request("tools/list", params).await?;
            for t in r["tools"].as_array().map(Vec::as_slice).unwrap_or_default() {
                let Some(orig) = t["name"].as_str() else {
                    continue;
                };
                let exposed = exposed_name(&self.name, orig);
                let schema = if t["inputSchema"].is_object() {
                    t["inputSchema"].clone()
                } else {
                    json!({"type":"object"})
                };
                self.originals.insert(exposed.clone(), orig.to_string());
                self.tools.push(ToolDef {
                    name: exposed,
                    description: t["description"].as_str().unwrap_or_default().to_string(),
                    input_schema: schema,
                    server: self.name.clone(),
                    read_only: t["annotations"]["readOnlyHint"].as_bool().unwrap_or(false),
                    returns_rows: true,
                });
            }
            cursor = r["nextCursor"].as_str().map(str::to_string);
            if cursor.is_none() {
                return Ok(());
            }
        }
    }

    pub fn tool_defs(&self) -> &[ToolDef] {
        &self.tools
    }

    pub async fn call_tool(&self, exposed: &str, args: Value) -> ToolResult {
        let Some(orig) = self.originals.get(exposed) else {
            return ToolResult::err(format!("unknown tool `{exposed}`"));
        };
        match self
            .request("tools/call", json!({"name": orig, "arguments": args}))
            .await
        {
            Err(e) => ToolResult::err(e.to_string()),
            Ok(v) => {
                let mut text = String::new();
                for c in v["content"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                {
                    match c["type"].as_str() {
                        Some("text") => {
                            text.push_str(c["text"].as_str().unwrap_or_default());
                            text.push('\n');
                        }
                        Some(other) => text.push_str(&format!("[{other} content omitted]\n")),
                        None => {}
                    }
                }
                if text.is_empty() && !v["structuredContent"].is_null() {
                    text = v["structuredContent"].to_string();
                }
                let text = text.trim_end().to_string();
                if v["isError"].as_bool().unwrap_or(false) {
                    ToolResult::err(text)
                } else {
                    ToolResult::ok(text)
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerStatus {
    Connected { tools: usize },
    Failed(String),
}

/// Owns the connected servers; exposes them as one [`ToolBackend`].
#[derive(Default)]
pub struct McpHub {
    clients: Vec<McpClient>,
    status: Vec<(String, ServerStatus)>,
}

impl McpHub {
    /// Connects every server concurrently; failures are recorded, not fatal.
    pub async fn start(configs: &[McpServerConfig]) -> Self {
        let results = futures_join(configs).await;
        let mut hub = Self::default();
        for (cfg, r) in configs.iter().zip(results) {
            match r {
                Ok(c) => {
                    hub.status.push((
                        cfg.name.clone(),
                        ServerStatus::Connected {
                            tools: c.tools.len(),
                        },
                    ));
                    hub.clients.push(c);
                }
                Err(e) => {
                    tracing::warn!("mcp server {} failed: {e}", cfg.name);
                    hub.status
                        .push((cfg.name.clone(), ServerStatus::Failed(e.to_string())));
                }
            }
        }
        hub
    }

    pub fn status(&self) -> &[(String, ServerStatus)] {
        &self.status
    }
}

async fn futures_join(configs: &[McpServerConfig]) -> Vec<Result<McpClient, AiError>> {
    let handles: Vec<_> = configs
        .iter()
        .cloned()
        .map(|c| tokio::spawn(async move { McpClient::connect(&c).await }))
        .collect();
    let mut out = Vec::new();
    for h in handles {
        out.push(
            h.await
                .unwrap_or_else(|e| Err(AiError::Http(format!("task failed: {e}")))),
        );
    }
    out
}

#[async_trait]
impl ToolBackend for McpHub {
    fn tools(&self) -> Vec<ToolDef> {
        self.clients.iter().flat_map(|c| c.tools.clone()).collect()
    }

    async fn call(&self, name: &str, args: Value) -> ToolResult {
        for c in &self.clients {
            if c.originals.contains_key(name) {
                return c.call_tool(name, args).await;
            }
        }
        ToolResult::err(format!("unknown tool `{name}`"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_servers_and_skips_disabled() {
        let s = parse_mcp_servers(
            r#"
[mcp_servers.fs]
command = "npx"
args = ["-y", "server-fs"]
[mcp_servers.fs.env]
ROOT = "/tmp"
[mcp_servers.off]
command = "x"
enabled = false
[mcp_servers.empty]
"#,
        )
        .unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].name, "fs");
        assert_eq!(s[0].env["ROOT"], "/tmp");
    }

    #[test]
    fn exposed_names_are_safe_and_bounded() {
        assert_eq!(exposed_name("my srv", "read.file"), "my_srv__read_file");
        assert_eq!(exposed_name(&"a".repeat(80), "t").len(), 64);
    }

    /// End-to-end against a tiny shell-script MCP server.
    #[tokio::test]
    async fn talks_to_stdio_server() {
        let script = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{}}}";;
    *'"method":"tools/list"'*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"tools\":[{\"name\":\"echo\",\"description\":\"e\",\"inputSchema\":{\"type\":\"object\"},\"annotations\":{\"readOnlyHint\":true}}]}}";;
    *'"method":"tools/call"'*) echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"pong\"}]}}";;
  esac
done
"#;
        let cfg = McpServerConfig {
            name: "t".into(),
            command: "sh".into(),
            args: vec!["-c".into(), script.into()],
            ..Default::default()
        };
        let hub = McpHub::start(&[cfg]).await;
        assert_eq!(hub.status()[0].1, ServerStatus::Connected { tools: 1 });
        let tools = hub.tools();
        assert_eq!(tools[0].name, "t__echo");
        assert!(tools[0].read_only);
        let r = hub.call("t__echo", json!({})).await;
        assert_eq!(r, ToolResult::ok("pong"));
    }
}
