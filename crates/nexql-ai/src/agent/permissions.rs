//! Tool permission policy: what runs without asking.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use super::types::ToolDef;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    /// Answer questions. Read-only tools run freely; changes are not made.
    #[default]
    Ask,
    /// Investigate, then propose a plan. Changes are not made.
    Plan,
    /// Carry out the task. Anything that changes data asks first.
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Ask,
    Deny(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Allow this tool for the rest of the session.
    AllowSession,
    Deny,
}

#[derive(Debug, Clone, Default)]
pub struct PermissionPolicy {
    /// Per-tool overrides from settings.
    pub rules: BTreeMap<String, Rule>,
    session_allowed: HashSet<String>,
}

impl PermissionPolicy {
    pub fn new(rules: BTreeMap<String, Rule>) -> Self {
        Self {
            rules,
            session_allowed: HashSet::new(),
        }
    }

    pub fn allow_for_session(&mut self, tool: &str) {
        self.session_allowed.insert(tool.to_string());
    }

    pub fn decide(&self, tool: &ToolDef, mode: AgentMode) -> Verdict {
        match self.rules.get(&tool.name) {
            Some(Rule::Deny) => return Verdict::Deny("denied by permission rule".into()),
            // An explicit allow never overrides the read-only modes.
            Some(Rule::Allow) if mode == AgentMode::Agent || tool.read_only => {
                return Verdict::Allow;
            }
            _ => {}
        }
        if tool.read_only {
            return Verdict::Allow;
        }
        if mode != AgentMode::Agent {
            return Verdict::Deny(format!(
                "Not run: {} mode is read-only. Describe the change instead; the user can switch to Agent mode to run it.",
                if mode == AgentMode::Plan {
                    "Plan"
                } else {
                    "Ask"
                }
            ));
        }
        if self.session_allowed.contains(&tool.name) {
            return Verdict::Allow;
        }
        Verdict::Ask
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn def(name: &str, read_only: bool) -> ToolDef {
        ToolDef {
            name: name.into(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
            server: "x".into(),
            read_only,
            returns_rows: false,
        }
    }

    #[test]
    fn writes_ask_reads_allow_plan_denies() {
        let mut p = PermissionPolicy::default();
        assert_eq!(p.decide(&def("r", true), AgentMode::Ask), Verdict::Allow);
        assert!(matches!(
            p.decide(&def("w", false), AgentMode::Ask),
            Verdict::Deny(_)
        ));
        assert_eq!(p.decide(&def("w", false), AgentMode::Agent), Verdict::Ask);
        assert!(matches!(
            p.decide(&def("w", false), AgentMode::Plan),
            Verdict::Deny(_)
        ));
        p.allow_for_session("w");
        assert_eq!(p.decide(&def("w", false), AgentMode::Agent), Verdict::Allow);
        assert!(matches!(
            p.decide(&def("w", false), AgentMode::Plan),
            Verdict::Deny(_)
        ));
    }

    #[test]
    fn rules_override_but_not_plan() {
        let mut rules = BTreeMap::new();
        rules.insert("w".to_string(), Rule::Allow);
        rules.insert("r".to_string(), Rule::Deny);
        let p = PermissionPolicy::new(rules);
        assert_eq!(p.decide(&def("w", false), AgentMode::Agent), Verdict::Allow);
        assert!(matches!(
            p.decide(&def("w", false), AgentMode::Ask),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            p.decide(&def("w", false), AgentMode::Plan),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            p.decide(&def("r", true), AgentMode::Ask),
            Verdict::Deny(_)
        ));
    }
}
