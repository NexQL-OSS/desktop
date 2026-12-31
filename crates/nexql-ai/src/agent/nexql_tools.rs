//! In-process `ToolBackend` backed directly by `nexql-tools::ToolRouter`.

use std::sync::Arc;

use async_trait::async_trait;
use nexql_tools::{ToolName, ToolProfile, ToolRouter as NexqlToolRouter, ToolSpec};
use serde_json::Value;

use super::backend::ToolBackend;
use super::types::{ToolDef, ToolResult};

/// Returns true for tools whose output may include table rows (masked under HipaaStrict).
pub fn tool_returns_rows(name: ToolName) -> bool {
    matches!(
        name,
        ToolName::RunSelect
            | ToolName::SampleValues
            | ToolName::ExportQuery
            | ToolName::ExecuteSql
            | ToolName::EditRow
            | ToolName::ImportData
    )
}

/// Whether a database tool may run in Ask and Plan mode.
///
/// Building the schema index reads the catalog and writes only the local index
/// cache, never the database, so it needs no approval. Without it
/// inspect_or_search finds nothing.
pub fn tool_is_read_only(name: ToolName) -> bool {
    name.hints().read_only
        || matches!(
            name,
            ToolName::RefreshIndex | ToolName::ResolveTarget | ToolName::SwitchConnection
        )
}

pub fn spec_to_tool_def(spec: &ToolSpec) -> ToolDef {
    ToolDef {
        name: spec.name.as_str().to_string(),
        description: spec.description.to_string(),
        input_schema: spec.input_schema.clone(),
        server: "nexql".to_string(),
        read_only: tool_is_read_only(spec.name),
        returns_rows: tool_returns_rows(spec.name),
    }
}

/// Exposes `nexql_tools::ToolRouter` as a [`ToolBackend`] with zero subprocess overhead.
pub struct NexqlToolsBackend {
    router: Arc<NexqlToolRouter>,
    tools: Vec<ToolDef>,
    /// Set by hosts (like NexQL Desktop's built-in assistant) whose own
    /// permission policy + approval card already gates every write call before
    /// it reaches [`ToolBackend::call`]. Keeps `critical` and read-only
    /// connection checks enforced inside `nexql-tools`.
    host_approved_writes: bool,
}

impl NexqlToolsBackend {
    pub fn new(router: Arc<NexqlToolRouter>) -> Self {
        let tools = router.specs().iter().map(spec_to_tool_def).collect();
        Self {
            router,
            tools,
            host_approved_writes: false,
        }
    }

    pub fn with_host_approved_writes(mut self, enabled: bool) -> Self {
        self.host_approved_writes = enabled;
        self
    }

    /// Estimates the schema token cost of a `ToolProfile` (4 chars/token heuristic).
    pub fn profile_token_estimate(profile: ToolProfile) -> usize {
        nexql_tools::tools_for_profile(profile)
            .iter()
            .map(|s| (s.description.len() + s.input_schema.to_string().len()) / 4)
            .sum()
    }
}

fn augment_access_mode_error(text: String) -> String {
    if text.contains("this client cannot show an approval prompt (MCP elicitation)") {
        format!(
            "{text}\n\n[NexQL Desktop] Explain to the user which access mode is required (e.g. switch the connection to ADMIN in the title bar / connection badge) and give them the exact SQL command in a ```sql block so they can run it themselves or retry after switching. Do not mention MCP elicitation or other clients."
        )
    } else {
        text
    }
}

#[async_trait]
impl ToolBackend for NexqlToolsBackend {
    fn tools(&self) -> Vec<ToolDef> {
        self.tools.clone()
    }

    async fn call(&self, name: &str, mut args: Value) -> ToolResult {
        if self.host_approved_writes
            && ToolName::parse(name).is_some_and(|t| !tool_is_read_only(t))
            && let Some(obj) = args.as_object_mut()
        {
            obj.insert("approved_by_user".to_string(), Value::Bool(true));
        }
        let outcome = self.router.call(name, args).await;
        if outcome.is_error {
            let text = if self.host_approved_writes {
                augment_access_mode_error(outcome.text)
            } else {
                outcome.text
            };
            ToolResult::err(text)
        } else {
            ToolResult::ok(outcome.text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_read_only_and_row_flags() {
        let specs = nexql_tools::tools_for_profile(ToolProfile::Full);
        let defs: Vec<ToolDef> = specs.iter().map(spec_to_tool_def).collect();
        let select = defs.iter().find(|d| d.name == "run_select").unwrap();
        assert!(select.read_only);
        assert!(select.returns_rows);
        let exec = defs.iter().find(|d| d.name == "execute_sql").unwrap();
        assert!(!exec.read_only);
        assert!(exec.returns_rows);
        let explain = defs.iter().find(|d| d.name == "explain_query").unwrap();
        assert!(explain.read_only);
        assert!(!explain.returns_rows);
        assert!(
            NexqlToolsBackend::profile_token_estimate(ToolProfile::Query)
                < NexqlToolsBackend::profile_token_estimate(ToolProfile::Full)
        );
    }

    #[test]
    fn augments_access_mode_elicitation_errors() {
        let raw = "tool execution failed: Needs the user's approval in a prompt: apply DDL (CreateExtensionStmt). It was not run because it needs admin access and this connection is set to write, and this client cannot show an approval prompt (MCP elicitation).";
        let out = augment_access_mode_error(raw.to_string());
        assert!(out.starts_with(raw));
        assert!(out.contains("[NexQL Desktop]"));
        assert!(out.contains("ADMIN"));
        assert!(out.contains("```sql"));

        let other = "ERROR 42P01: relation does not exist";
        assert_eq!(augment_access_mode_error(other.to_string()), other);
    }
}
