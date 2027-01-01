//! The window's side of [`crate::ext::AgentHost`], and the single entry point
//! every "Ask AI" control goes through.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{Context, Window};
use nexql_ai::AiProviderConfig;
use nexql_conn::{ConnectionParams, ProfileConfig};
use nexql_planner::{ApprovalCard, WhatIfResult, evaluate_what_if, validate_approval_gate};
use nexql_policy::AccessMode;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::conn_workspace::WorkspaceKey;
use super::query::{Origin, audit};
use super::{NexqlDesktopApp, RailSection, ResultTab};
use crate::ext::{
    AgentHost, AgentIntent, AgentPanel, HostSnapshot, ProposedSql, SchemaColumn, SchemaObject,
};

impl NexqlDesktopApp {
    /// Opens the assistant and hands it `intent`: the extension's agent panel
    /// when the build has one, otherwise the built-in drawer.
    pub(super) fn open_assistant(
        &mut self,
        mut intent: AgentIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The error goes into the prompt, and can quote row values.
        if self.strict_privacy()
            && let AgentIntent::ExplainError { error, .. } | AgentIntent::FixQuery { error, .. } =
                &mut intent
        {
            *error = nexql_ai::scrub_error_values(error);
        }
        self.ai_drawer_open = true;
        if let Some(panel) = self.ensure_agent_panel(window, cx) {
            // After this update ends, so the panel can read the window.
            window.defer(cx, move |window, cx| panel.invoke(intent, window, cx));
            cx.notify();
            return;
        }
        match intent {
            AgentIntent::Focus => {
                let input = self.ai.prompt_input.clone();
                input.update(cx, |input, cx| input.focus(window, cx));
            }
            AgentIntent::TestIndex { ddl } => self.run_hypopg_what_if(ddl, cx),
            other => {
                if let Some(prompt) = other.default_prompt()
                    && !self.send_ai_prompt(prompt.clone(), cx)
                {
                    // An answer is still coming: keep the request in the
                    // composer for the person to send when it is done.
                    let input = self.ai.prompt_input.clone();
                    input.update(cx, |input, cx| input.set_value(prompt, window, cx));
                }
            }
        }
        cx.notify();
    }

    /// The extension's panel, created the first time it is needed.
    pub(super) fn ensure_agent_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Rc<dyn AgentPanel>> {
        if self.agent_panel.is_none() {
            let extension = self.env.extensions.agent.clone()?;
            let host = AgentHost::new(
                cx.entity().downgrade(),
                Arc::clone(&self.env.runtime),
                Arc::clone(&self.env.state_store),
            );
            self.agent_panel = Some(extension.open(host, window, cx));
        }
        self.agent_panel.clone()
    }

    pub(crate) fn host_snapshot(&self, cx: &gpui_kit::App) -> HostSnapshot {
        HostSnapshot {
            palette: self.palette.clone(),
            profile: self.ws.profile.clone(),
            database: self.database_name(),
            connected: self.live().is_some(),
            access_mode: self.ws.access_mode,
            privacy: self.env.settings.privacy,
            ai: self.env.settings.ai.clone(),
            editor_sql: self.editor.read(cx).value().to_string(),
            last_error: self.ws.pane.last_error.clone(),
            explain_text: (!self.ws.explain_text.trim().is_empty())
                .then(|| self.ws.explain_text.clone()),
            ai_spent_usd: self.ai.budget.spent_usd,
            ai_budget_usd: self.env.settings.ai.monthly_budget_usd,
        }
    }

    pub(crate) fn host_schema_objects(&self) -> Vec<SchemaObject> {
        self.ws
            .schema_index
            .borrow()
            .objects
            .iter()
            .map(|o| SchemaObject {
                schema: o.schema.clone(),
                name: o.name.clone(),
                kind: o.kind.label().to_string(),
            })
            .collect()
    }

    pub(crate) fn host_object_columns(&self, schema: &str, name: &str) -> Vec<SchemaColumn> {
        self.ws
            .schema_index
            .borrow()
            .columns
            .iter()
            .filter(|c| c.schema == schema && c.table == name)
            .map(|c| SchemaColumn {
                name: c.name.clone(),
                type_name: c.type_name.clone(),
            })
            .collect()
    }

    pub(crate) fn host_tool_scope(
        &self,
    ) -> Option<(String, String, ConnectionParams, Option<ProfileConfig>)> {
        let live = self.live()?;
        let profile = self.ws.profile.clone()?;
        let database = self.database_name();
        let mut params = live.meta.params().clone();
        if live.meta.is_tunneled() {
            // The tunnel listens on loopback; `params` already has its port.
            params.host = Some("127.0.0.1".into());
        }
        params.dbname = Some(database.clone());
        let profile_config = self.config.profiles.get(&profile).cloned();
        Some((profile, database, params, profile_config))
    }

    /// [`Self::host_tool_scope`] for the extension's panel, remembering where
    /// it has worked.
    pub(crate) fn host_panel_scope(
        &self,
    ) -> Option<(String, String, ConnectionParams, Option<ProfileConfig>)> {
        let scope = self.host_tool_scope()?;
        self.panel_targets.borrow_mut().insert(self.ws.key());
        Some(scope)
    }

    pub(crate) fn host_open_in_new_tab(
        &mut self,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_rail = RailSection::Sql;
        self.open_tab(None, sql, window, cx);
    }

    pub(crate) fn host_replace_editor_sql(
        &mut self,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_rail = RailSection::Sql;
        self.editor
            .update(cx, |editor, cx| editor.set_value(sql, window, cx));
        cx.notify();
    }

    pub(crate) fn host_run_approved(
        &mut self,
        proposal: ProposedSql,
        proposed_on: Option<(&str, &str)>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match proposed_on {
            Some((profile, database)) => {
                if self.ws.profile.as_deref() != Some(profile) || self.database_name() != database {
                    return Err(format!(
                        "This was proposed for {profile}/{database}. Switch to it to run it."
                    ));
                }
            }
            // The panel does not say, so it must be unambiguous.
            None => {
                let here = self.ws.key();
                let elsewhere = self
                    .panel_targets
                    .borrow()
                    .iter()
                    .find(|target| **target != here)
                    .map(WorkspaceKey::label);
                if let Some(other) = elsewhere {
                    return Err(format!(
                        "This may have been proposed for {other}, which the assistant also worked on. \
                         Open the SQL in a tab of the connection you mean and run it there."
                    ));
                }
            }
        }
        let read_only = nexql_desktop_engine::ensure_read_only(&proposal.sql).is_ok();
        let card = ApprovalCard {
            id: Uuid::new_v4(),
            title: proposal.title,
            rationale: proposal.rationale,
            sql: proposal.sql,
            plan_diff: None,
            requires_mode: if read_only {
                AccessMode::Read
            } else {
                AccessMode::Write
            },
        };
        validate_approval_gate(&card, true, self.ws.access_mode).map_err(|e| e.to_string())?;
        let profile = self.ws.profile.clone().unwrap_or_else(|| "default".into());
        if let Err(err) = audit(
            &self.env.state_store,
            &profile,
            &self.database_name(),
            self.ws.access_mode,
            "ai_agent_approved",
            &card.sql,
        ) {
            self.log(format!("Audit log warning: {err}"));
        }
        if self.run(card.sql, self.ws.access_mode, Origin::Maintenance, cx) {
            self.show_result_tab(ResultTab::Messages);
            Ok(())
        } else {
            Err("The statement did not start. See the Messages tab.".into())
        }
    }

    pub(crate) fn host_test_index(
        &mut self,
        ddl: String,
        cx: &mut Context<Self>,
    ) -> Result<JoinHandle<Result<WhatIfResult, String>>, String> {
        if !self.tab_matches(cx) {
            return Err("The open tab runs on another connection.".into());
        }
        let session = self
            .live()
            .map(|l| Arc::clone(&l.meta))
            .ok_or("Connect to PostgreSQL first to test an index with hypopg.")?;
        let query_sql = self.editor.read(cx).value().to_string();
        if query_sql.trim().is_empty() {
            return Err("Put the query to test in the active SQL editor, then try again.".into());
        }
        Ok(self.env.runtime.spawn(async move {
            evaluate_what_if(&session, &query_sql, &ddl)
                .await
                .map_err(|e| e.to_string())
        }))
    }

    pub(crate) fn host_record_ai_usage(
        &mut self,
        input_tokens: usize,
        output_tokens: usize,
        cx: &mut Context<Self>,
    ) -> f64 {
        let kind = self.env.settings.ai.kind;
        let cost = self
            .ai
            .budget
            .record_usage(input_tokens, output_tokens, kind);
        self.publish(super::windows::Change::AiSpent(cost));
        cx.notify();
        cost
    }

    pub(crate) fn host_set_ai_config(
        &mut self,
        config: AiProviderConfig,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.ai.budget.monthly_limit_usd = config.monthly_budget_usd;
        self.env.settings.ai = config;
        let path = self.env.config_dir.join("settings.json");
        let saved = self.env.settings.save(&path).map_err(|e| e.to_string());
        self.publish_settings();
        cx.notify();
        saved
    }

    pub(crate) fn host_open_ai_settings(&mut self, cx: &mut Context<Self>) {
        self.active_rail = RailSection::Settings;
        self.settings_page = super::settings_view::SettingsPage::Ai;
        cx.notify();
    }

    pub(crate) fn host_close_panel(&mut self, cx: &mut Context<Self>) {
        self.ai_drawer_open = false;
        self.workspace_dirty = true;
        cx.notify();
    }

    pub(crate) fn host_log(&mut self, message: String) {
        self.log(message);
    }
}
