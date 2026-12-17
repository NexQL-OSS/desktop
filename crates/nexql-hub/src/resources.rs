//! MCP Resources and Prompts exposed by the NexQL Desktop MCP Hub.
//!
//! Gives any attached MCP client zero-tool-call visibility into the hub's
//! active connections and standard NexQL workflow prompts.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use nexql_proto::{PromptBackend, ResourceBackend, RpcFailure};
use nexql_tools::{PromptCatalog, ToolSession};
use serde_json::{Value, json};

/// Exposes live Desktop Hub context and configured connections as MCP resources.
pub struct HubResourceBackend {
    session: Arc<ToolSession>,
}

impl HubResourceBackend {
    pub fn new(session: Arc<ToolSession>) -> Self {
        Self { session }
    }
}

#[async_trait]
impl ResourceBackend for HubResourceBackend {
    async fn list_resources(&self, _cursor: Option<String>) -> Result<Value, RpcFailure> {
        Ok(json!({
            "resources": [
                {
                    "uri": "nexql://context",
                    "name": "Active NexQL Hub Context",
                    "description": "Current active connection, database, and access mode on the Desktop MCP Hub.",
                    "mimeType": "application/json"
                },
                {
                    "uri": "nexql://connections",
                    "name": "Configured NexQL Connections",
                    "description": "All connection profiles available through the Desktop MCP Hub (secrets excluded).",
                    "mimeType": "application/json"
                }
            ]
        }))
    }

    async fn read_resource(&self, uri: &str) -> Result<Value, RpcFailure> {
        match uri {
            "nexql://context" => {
                let (active_id, active_db) = self.session.active_context().await;
                let conns = self.session.connections();
                let active = conns.iter().find(|c| c.id == active_id);
                let payload = json!({
                    "activeConnectionId": active_id,
                    "activeConnectionName": active.map(|c| c.name.as_str()),
                    "database": active_db,
                    "host": active.and_then(|c| c.host.as_deref()),
                    "port": active.and_then(|c| c.port),
                    "accessMode": format!("{:?}", self.session.access_mode()),
                    "connectionCount": conns.len(),
                });
                Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
                    }]
                }))
            }
            "nexql://connections" => {
                let (active_id, _) = self.session.active_context().await;
                let conns = self.session.connections();
                let items: Vec<Value> = conns
                    .iter()
                    .map(|c| {
                        json!({
                            "id": c.id,
                            "name": c.name,
                            "host": c.host,
                            "port": c.port,
                            "database": c.database,
                            "active": active_id == c.id,
                        })
                    })
                    .collect();
                Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": serde_json::to_string_pretty(&items).unwrap_or_default()
                    }]
                }))
            }
            other => Err(RpcFailure {
                code: -32002,
                message: format!("unknown hub resource: {other}"),
            }),
        }
    }

    fn list_templates(&self) -> Value {
        json!({ "resourceTemplates": [] })
    }
}

/// Exposes NexQL's built-in MCP prompt templates on the Desktop Hub.
pub struct HubPromptBackend;

#[async_trait]
impl PromptBackend for HubPromptBackend {
    async fn list_prompts(&self) -> Value {
        json!({ "prompts": PromptCatalog::list() })
    }

    async fn get_prompt(&self, name: &str, arguments: Value) -> Result<Value, RpcFailure> {
        let mut args = HashMap::new();
        if let Some(obj) = arguments.as_object() {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    args.insert(k.clone(), s.to_string());
                } else {
                    args.insert(k.clone(), v.to_string());
                }
            }
        }
        let res = PromptCatalog::get(name, &args).map_err(|e| RpcFailure {
            code: e.code(),
            message: e.to_string(),
        })?;
        serde_json::to_value(res).map_err(|e| RpcFailure {
            code: -32603,
            message: e.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexql_conn::ConnectionParams;
    use nexql_policy::{AccessMode, PolicyCaps};
    use nexql_tools::{ConnectionInfo, policy_from_profile};

    #[tokio::test]
    async fn hub_resources_and_prompts_return_live_session_metadata() {
        let session = ToolSession::from_connections(
            vec![ConnectionInfo {
                id: "prod".into(),
                name: "Production".into(),
                host: Some("db.prod.internal".into()),
                port: Some(5432),
                database: Some("nexql_prod".into()),
                params: ConnectionParams {
                    host: Some("db.prod.internal".into()),
                    port: Some(5432),
                    dbname: Some("nexql_prod".into()),
                    user: Some("readonly_analyst".into()),
                    ..Default::default()
                },
                policy: policy_from_profile(None, AccessMode::Read, PolicyCaps::default()),
            }],
            Some("prod".into()),
        )
        .await
        .unwrap();

        let resources = HubResourceBackend::new(session);
        let list = resources.list_resources(None).await.unwrap();
        assert_eq!(list["resources"].as_array().unwrap().len(), 2);

        let ctx = resources.read_resource("nexql://context").await.unwrap();
        let ctx_text = ctx["contents"][0]["text"].as_str().unwrap();
        assert!(ctx_text.contains("nexql_prod"));
        assert!(ctx_text.contains("Production"));

        let conns = resources
            .read_resource("nexql://connections")
            .await
            .unwrap();
        let conns_text = conns["contents"][0]["text"].as_str().unwrap();
        assert!(conns_text.contains("db.prod.internal"));

        let prompts = HubPromptBackend.list_prompts().await;
        assert!(!prompts["prompts"].as_array().unwrap().is_empty());
    }
}
