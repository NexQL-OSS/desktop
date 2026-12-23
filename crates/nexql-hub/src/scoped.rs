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
