//! Tool backends and the router that merges them.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use super::types::{ToolDef, ToolResult};

/// A source of tools (in-process nexql-tools, an MCP server, ...).
#[async_trait]
pub trait ToolBackend: Send + Sync {
    fn tools(&self) -> Vec<ToolDef>;
    async fn call(&self, name: &str, args: Value) -> ToolResult;
}

/// Merges backends; first backend that exposes a name wins.
#[derive(Clone, Default)]
pub struct ToolRouter {
    backends: Vec<Arc<dyn ToolBackend>>,
}

impl ToolRouter {
    pub fn new(backends: Vec<Arc<dyn ToolBackend>>) -> Self {
        Self { backends }
    }

    pub fn push(&mut self, backend: Arc<dyn ToolBackend>) {
        self.backends.push(backend);
    }

    /// Deduplicated tool list across all backends.
    pub fn tools(&self) -> Vec<ToolDef> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for b in &self.backends {
            for t in b.tools() {
                if seen.insert(t.name.clone()) {
                    out.push(t);
                }
            }
        }
        out
    }

    pub async fn call(&self, name: &str, args: Value) -> ToolResult {
        for b in &self.backends {
            if b.tools().iter().any(|t| t.name == name) {
                return b.call(name, args).await;
            }
        }
        ToolResult::err(format!("unknown tool `{name}`"))
    }
}
