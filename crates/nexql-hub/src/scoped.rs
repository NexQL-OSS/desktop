use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use nexql_proto::{CallHandle, ToolAnnotations, ToolBackend, ToolCallResult, ToolDescriptor};
use nexql_tools::{ToolName, ToolRouter, ToolSession};
use serde_json::{Value, json};

/// Per-client session context ensuring concurrent MCP clients never hijack
/// each other's active database or connection profile (ADR-005).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSessionContext {
    pub client_id: String,
    pub active_profile: Option<String>,
    pub active_database: Option<String>,
}

impl McpSessionContext {
    pub fn new(
        client_id: impl Into<String>,
        active_profile: Option<String>,
        active_database: Option<String>,
    ) -> Self {
        Self {
            client_id: client_id.into(),
            active_profile,
            active_database,
        }
    }
}

/// Tools that save, read or move connection profiles. The app manages those
/// itself: an agent given read-only database tools must not get a profile (and
/// its `password_command` or access mode) written. The router only hides such
/// tools from the list, so they are refused here too.
fn manages_profiles(name: &str) -> bool {
    matches!(
        ToolName::parse(name),
        Some(
            ToolName::AddDatabase
                | ToolName::SetupConnection
                | ToolName::SaveProfile
                | ToolName::TestProfile
                | ToolName::ExportProfile
                | ToolName::ImportProfile
        )
    )
}

/// Bridges `nexql_tools::ToolRouter` into `nexql_proto::ToolBackend` with
/// isolated per-client `active_profile` / `active_database` scoping.
pub struct ScopedToolBackend {
    session: Arc<ToolSession>,
    router: ToolRouter,
    ctx: RwLock<McpSessionContext>,
}

impl ScopedToolBackend {
    pub fn new(session: Arc<ToolSession>, router: ToolRouter, ctx: McpSessionContext) -> Self {
        Self {
            session,
            router,
            ctx: RwLock::new(ctx),
        }
    }

    pub fn session_context(&self) -> McpSessionContext {
        self.ctx
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| McpSessionContext::new("poisoned", None, None))
    }

    fn apply_scope_defaults(&self, args: Value) -> Value {
        let mut obj = match args {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        let scoped = self.session_context();
        if !obj.contains_key("connection_id")
            && let Some(profile) = scoped.active_profile
        {
            obj.insert("connection_id".to_string(), Value::String(profile));
        }
        if !obj.contains_key("database")
            && let Some(db) = scoped.active_database
        {
            obj.insert("database".to_string(), Value::String(db));
        }
        Value::Object(obj)
    }

    fn handle_scoped_switch(&self, args: &Value) -> ToolCallResult {
        let conn_id = args
            .get("connection_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let db = args
            .get("database")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let connections = self.session.connections();
        if let Some(target_id) = conn_id
            && !connections.iter().any(|c| c.id == target_id)
        {
            return ToolCallResult {
                text: format!("Unknown connection profile '{target_id}'"),
                structured: None,
                is_error: true,
            };
        }

        if let Ok(mut guard) = self.ctx.write() {
            if let Some(id) = conn_id {
                guard.active_profile = Some(id.to_string());
                if db.is_none() {
                    guard.active_database = connections
                        .iter()
                        .find(|c| c.id == id)
                        .and_then(|c| c.database.clone());
                }
            }
            if let Some(database) = db {
                guard.active_database = Some(database.to_string());
            }
            let payload = json!({
                "client_id": guard.client_id,
                "connection_id": guard.active_profile,
                "database": guard.active_database,
            });
            return ToolCallResult {
                text: payload.to_string(),
                structured: Some(payload),
                is_error: false,
            };
        }

        ToolCallResult {
            text: "scoped context lock poisoned".to_string(),
            structured: None,
            is_error: true,
        }
    }
}

#[async_trait]
impl ToolBackend for ScopedToolBackend {
    async fn list_tools(&self) -> Vec<ToolDescriptor> {
        self.router
            .specs()
            .iter()
            .filter(|spec| !manages_profiles(spec.name.as_str()))
            .map(|spec| {
                let hints = spec.name.hints();
                ToolDescriptor {
                    name: spec.name.as_str().to_string(),
                    title: spec.title.to_string(),
                    output_schema: spec.output_schema.clone(),
                    description: spec.description.to_string(),
                    input_schema: spec.input_schema.clone(),
                    annotations: Some(ToolAnnotations {
                        read_only_hint: Some(hints.read_only),
                        destructive_hint: Some(hints.destructive),
                        idempotent_hint: Some(hints.idempotent),
                        open_world_hint: Some(hints.open_world),
                    }),
                }
            })
            .collect()
    }

    /// Cancelling a request stops its query in PostgreSQL too.
    async fn call_tool_cancellable(
        &self,
        name: &str,
        arguments: Value,
        handle: CallHandle,
    ) -> ToolCallResult {
        let cancel = handle.clone();
        nexql_tools::cancel::run(
            async move { cancel.cancelled().await },
            move |message| handle.progress(message),
            self.call_tool(name, arguments),
        )
        .await
        // Never sent: a cancelled request gets no response.
        .unwrap_or_else(|| ToolCallResult {
            text: "The request was cancelled.".into(),
            structured: None,
            is_error: true,
        })
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> ToolCallResult {
        if name == "switch_connection" {
            return self.handle_scoped_switch(&arguments);
        }
        if manages_profiles(name) {
            return ToolCallResult {
                text: format!(
                    "`{name}` is not offered here: connections are added and changed in NexQL Desktop."
                ),
                structured: None,
                is_error: true,
            };
        }
        let scoped_args = self.apply_scope_defaults(arguments);
        let outcome = self.router.call(name, scoped_args).await;
        ToolCallResult {
            text: outcome.text,
            structured: outcome.structured,
            is_error: outcome.is_error,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use nexql_policy::{AccessMode, PolicyCaps};
    use nexql_tools::{ConnectionInfo, policy_from_profile};
    use tokio::io::AsyncWriteExt as _;

    use super::*;

    /// Needs `NEXQL_TEST_PG_URL`, like the engine's live tests.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancelled_request_stops_its_query() {
        let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
            eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
            return;
        };
        let params = nexql_conn::params_from_url(&url).unwrap();
        let info = ConnectionInfo {
            id: "local".into(),
            name: "local".into(),
            host: params.host.clone(),
            port: params.port,
            database: params.dbname.clone(),
            params: nexql_conn::ConnectionParams {
                url: Some(url),
                ..params
            },
            policy: policy_from_profile(None, AccessMode::Read, PolicyCaps::default()),
        };
        let session = ToolSession::from_connections(vec![info], Some("local".into()))
            .await
            .unwrap();
        let backend = |session: &Arc<ToolSession>| {
            ScopedToolBackend::new(
                session.clone(),
                ToolRouter::new(session.clone()),
                McpSessionContext::new("test", Some("local".into()), None),
            )
        };
        // A join too large to finish, with a name to find it by.
        let mark = format!("cancel_{}", uuid::Uuid::new_v4().simple());
        let slow = format!(
            "SELECT count(*) AS {mark} FROM generate_series(1, 100000) a, generate_series(1, 100000) b"
        );
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let (reader, writer) = tokio::io::split(server);
        let serving = tokio::spawn({
            let backend = Arc::new(backend(&session));
            async move { crate::ipc::serve_client(reader, writer, backend, "test").await }
        });
        let mut send = async |message: Value| {
            client
                .write_all(format!("{message}\n").as_bytes())
                .await
                .unwrap();
        };
        send(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "t", "version": "1"}}}),
        )
        .await;
        send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
        send(
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": "run_select", "arguments": {"sql": slow}}}),
        )
        .await;

        let watcher = backend(&session);
        let running = async || {
            let sql = format!(
                "SELECT count(*) AS n FROM pg_stat_activity WHERE state = 'active' \
                 AND pid <> pg_backend_pid() AND query LIKE '%{mark}%'"
            );
            let out = watcher.call_tool("run_select", json!({ "sql": sql })).await;
            assert!(!out.is_error, "{}", out.text);
            let result = out.structured.unwrap();
            let n = result["rows"][0][0].to_string();
            // `bigint` arrives as text.
            n.trim_matches('"')
                .parse::<u32>()
                .unwrap_or_else(|_| panic!("not a count: {result}"))
                > 0
        };
        let wait_for = async |wanted: bool| {
            for _ in 0..100 {
                if running().await == wanted {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            false
        };
        assert!(wait_for(true).await, "the query never started");
        send(
            json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": {"requestId": 2}}),
        )
        .await;
        assert!(wait_for(false).await, "the query still runs");
        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(5), serving).await;
    }
}
