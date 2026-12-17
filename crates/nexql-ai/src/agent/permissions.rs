//! Tool permission policy: what runs without asking.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use super::app_control::APP_SERVER;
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
    /// The connection the next calls run on. "Allow for session" holds only
    /// for the connection it was given on.
    pub scope: String,
    /// The same for the app's own commands: the window moves this when a
    /// command of the answer takes the assistant to another connection.
    pub app_scope: Arc<Mutex<String>>,
    /// (connection, tool)
    session_allowed: HashSet<(String, String)>,
}

impl PermissionPolicy {
    pub fn new(rules: BTreeMap<String, Rule>) -> Self {
        Self {
            rules,
            scope: String::new(),
            app_scope: Default::default(),
            session_allowed: HashSet::new(),
        }
    }

    pub fn allow_for_session(&mut self, tool: &ToolDef) {
        let key = self.allow_key(tool);
        self.session_allowed.insert(key);
    }

    fn allow_key(&self, tool: &ToolDef) -> (String, String) {
        let scope = if tool.server == APP_SERVER {
            self.app_scope
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        } else {
            self.scope.clone()
        };
        (scope, tool.name.clone())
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
        if self.session_allowed.contains(&self.allow_key(tool)) {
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
        p.allow_for_session(&def("w", false));
        assert_eq!(p.decide(&def("w", false), AgentMode::Agent), Verdict::Allow);
        assert!(matches!(
            p.decide(&def("w", false), AgentMode::Plan),
            Verdict::Deny(_)
        ));
    }

    #[test]
    fn a_session_allow_stays_with_its_connection() {
        let mut p = PermissionPolicy::new(BTreeMap::new());
        let tool = def("w", false);
        let mut app = def("app_w", false);
        app.server = APP_SERVER.into();
        p.scope = "a".into();
        *p.app_scope.lock().unwrap() = "a".into();
        p.allow_for_session(&tool);
        p.allow_for_session(&app);
        assert_eq!(p.decide(&app, AgentMode::Agent), Verdict::Allow);

        // An app command took the assistant elsewhere during the answer.
        *p.app_scope.lock().unwrap() = "b".into();
        assert_eq!(p.decide(&app, AgentMode::Agent), Verdict::Ask);
        assert_eq!(p.decide(&tool, AgentMode::Agent), Verdict::Allow);
        // The next question is asked somewhere else.
        p.scope = "b".into();
        assert_eq!(p.decide(&tool, AgentMode::Agent), Verdict::Ask);
        p.scope = "a".into();
        assert_eq!(p.decide(&tool, AgentMode::Agent), Verdict::Allow);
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
