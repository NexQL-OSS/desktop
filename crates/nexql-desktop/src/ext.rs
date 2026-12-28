//! Extension point for builds that add features to NexQL Desktop (ADR-001).
//!
//! The open-source binary runs with [`Extensions::default()`]. Another build
//! links this crate as a library and passes its own extensions to
//! [`crate::run`]. Today the only extension is the AI agent panel: when one is
//! given, it replaces the built-in assistant drawer, and every "Ask AI" entry
//! point (Explain error, Fix query, Optimize, Analyze plan) is routed to it.
//!
//! An extension talks to the window only through [`AgentHost`]. The host keeps
//! the window's rules in force: tools run on a read-only connection, and SQL an
//! agent proposes runs only after the person approves it, in a mode that
//! allows it, with an audit log entry.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{AnyView, App, WeakEntity, Window};
use nexql_ai::AiProviderConfig;
use nexql_conn::ConnectionParams;
use nexql_planner::WhatIfResult;
use nexql_policy::{AGENT_STATEMENT_TIMEOUT_MS, AccessMode, PolicyCaps};
use nexql_state::{PrivacyMode, StateStore};
use nexql_theme::ThemePalette;
use nexql_tools::{ConnectionInfo, ToolSession, policy_from_profile};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

use crate::app::NexqlDesktopApp;

/// Features added by the build that starts the app.
#[derive(Clone, Default)]
pub struct Extensions {
    pub agent: Option<Rc<dyn AgentExtension>>,
}

/// Builds the AI agent panel.
pub trait AgentExtension {
    /// Shown in the panel header, e.g. "Agent".
    fn name(&self) -> &'static str;

    /// Creates the panel. Called once, the first time the panel opens, while
    /// the window itself is being updated: build the view here, but call
    /// [`AgentHost`] methods only later (in `render`, `invoke` or a handler).
    fn open(&self, host: AgentHost, window: &mut Window, cx: &mut App) -> Rc<dyn AgentPanel>;
}

/// A live agent panel.
pub trait AgentPanel {
    fn view(&self) -> AnyView;

    /// Handles a request from elsewhere in the window. The window calls this
    /// after its own update has finished, so the panel may call
    /// [`AgentHost`] methods directly.
    fn invoke(&self, intent: AgentIntent, window: &mut Window, cx: &mut App);
}

/// What another part of the window asks the assistant to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentIntent {
    /// Focus the composer.
    Focus,
    /// Send this prompt as written.
    Ask(String),
    /// Explain why `sql` failed with `error`.
    ExplainError { sql: String, error: String },
    /// Propose a corrected version of `sql`.
    FixQuery { sql: String, error: String },
    /// Suggest a faster version of `sql`.
    Optimize { sql: String },
    /// Read the latest EXPLAIN plan for `sql` and suggest changes.
    AnalyzePlan { sql: String, plan: String },
    /// Test a candidate `CREATE INDEX` with hypopg.
    TestIndex { ddl: String },
}

impl AgentIntent {
    /// The prompt the built-in assistant sends for this intent. Extensions may
    /// use it too, or build their own.
    pub fn default_prompt(&self) -> Option<String> {
        match self {
            Self::Focus | Self::TestIndex { .. } => None,
            Self::Ask(prompt) => Some(prompt.clone()),
            Self::ExplainError { error, .. } => Some(format!(
                "Explain why the query in the editor failed and how to fix it.\n\nError:\n{error}"
            )),
            Self::FixQuery { error, .. } => Some(format!(
                "Rewrite the query in the editor so it runs. Reply with the corrected SQL in one ```sql block.\n\nError:\n{error}"
            )),
            Self::Optimize { .. } => {
                Some("Optimize the query in the editor and check for missing indexes.".into())
            }
            Self::AnalyzePlan { .. } => Some(
                "Explain the slowest operators in the latest EXPLAIN plan and propose concrete optimizations."
                    .into(),
            ),
        }
    }
}

/// The window's state, as an agent panel sees it.
#[derive(Debug, Clone)]
pub struct HostSnapshot {
    pub palette: ThemePalette,
    pub profile: Option<String>,
    pub database: String,
    pub connected: bool,
    pub access_mode: AccessMode,
    pub privacy: PrivacyMode,
    pub ai: AiProviderConfig,
    /// Text of the active SQL editor tab.
    pub editor_sql: String,
    /// The last statement error, if the last run failed.
    pub last_error: Option<String>,
    /// The latest EXPLAIN output, as shown in the Explain tab.
    pub explain_text: Option<String>,
    /// AI spend this month and the monthly limit, in US dollars.
    pub ai_spent_usd: f64,
    pub ai_budget_usd: f64,
}

/// A table, view or other object in the connected database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaObject {
    pub schema: String,
    pub name: String,
    /// "table", "view", "function" and so on.
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaColumn {
    pub name: String,
    pub type_name: String,
}

/// Where agent tools connect: the window's live connection, read-only.
#[derive(Debug, Clone)]
pub struct ToolScope {
    pub profile: String,
    pub database: String,
    params: ConnectionParams,
    profile_config: Option<nexql_conn::ProfileConfig>,
}

impl ToolScope {
    /// A scope for `database` reached with `params`. The window builds its own
    /// with [`AgentHost::tool_scope`]; this is for tests and tools that bring
    /// their own connection. Sessions opened from it are read-only either way.
    pub fn new(
        profile: impl Into<String>,
        database: impl Into<String>,
        params: ConnectionParams,
        profile_config: Option<nexql_conn::ProfileConfig>,
    ) -> Self {
        Self {
            profile: profile.into(),
            database: database.into(),
            params,
            profile_config,
        }
    }

    /// Identifies where sessions from this scope connect, so a caller can
    /// keep one session open across answers and open a new one when the
    /// target changes. A hash: no part of the connection, credentials
    /// included, can be read back from it.
    pub fn target_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let p = &self.params;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&self.profile, &self.database).hash(&mut h);
        format!("{:?}", p.engine).hash(&mut h);
        (&p.host, p.port, &p.dbname, &p.user, &p.password, &p.url).hash(&mut h);
        (&p.sslmode, &p.sslcert, &p.sslkey, &p.sslrootcert).hash(&mut h);
        format!("{:?}", self.profile_config).hash(&mut h);
        h.finish()
    }

    /// Writes a `nexql-mcp` config for this target into `dir`, for an agent
    /// that runs its own tools. The profile is read-only whatever the window
    /// allows, because nothing could ask for approval there. The password
    /// goes in its own file; both are private to this user and are removed
    /// with `dir`.
    #[cfg(test)]
    pub(crate) fn write_mcp_config(&self, dir: &std::path::Path) -> std::io::Result<PathBuf> {
        let p = &self.params;
        let mut profile = self.profile_config.clone().unwrap_or_default();
        profile.url = None;
        profile.host = p.host.clone();
        profile.port = p.port;
        profile.dbname = Some(self.database.clone());
        profile.user = p.user.clone();
        profile.sslmode = p.sslmode.clone();
        profile.sslcert = p.sslcert.clone();
        profile.sslkey = p.sslkey.clone();
        profile.sslrootcert = p.sslrootcert.clone();
        profile.password = None;
        profile.password_command = None;
        profile.password_file = None;
        profile.credential_provider = None;
        profile.access_mode = Some("read".into());
        // `host` and `port` above are what this session dials; a tunnel is
        // already in place there and must not be opened a second time.
        profile.ssh_host = None;
        profile.ssh_port = None;
        profile.ssh_user = None;
        profile.ssh_key = None;
        profile.ssh_known_hosts = None;
        if let Some(password) = &p.password {
            let file = dir.join("pgpass");
            write_private(&file, password)?;
            profile.password_file = Some(file.to_string_lossy().into_owned());
        }
        let config = nexql_conn::ConfigFile {
            default_profile: Some(self.profile.clone()),
            update_check: Some(false),
            // The app keeps its own audit log.
            audit_log: None,
            tools: Vec::new(),
            profiles: [(self.profile.clone(), profile)].into_iter().collect(),
        };
        let path = dir.join("config.toml");
        let text = toml::to_string(&config).map_err(std::io::Error::other)?;
        write_private(&path, &text)?;
        Ok(path)
    }

    /// Writes a `nexql-mcp` config containing multiple read-only targets into
    /// `dir`, for an agent that runs its own tools. Passwords go in separate
    /// private files removed with `dir`.
    pub(crate) fn write_multi_mcp_config(
        scopes: &[ToolScope],
        dir: &std::path::Path,
    ) -> std::io::Result<PathBuf> {
        let mut profiles = std::collections::HashMap::new();
        let mut default_profile = None;
        for (idx, scope) in scopes.iter().enumerate() {
            if profiles.contains_key(&scope.profile) {
                continue;
            }
            if default_profile.is_none() {
                default_profile = Some(scope.profile.clone());
            }
            let p = &scope.params;
            let mut profile = scope.profile_config.clone().unwrap_or_default();
            profile.url = None;
            profile.host = p.host.clone();
            profile.port = p.port;
            profile.dbname = Some(scope.database.clone());
            profile.user = p.user.clone();
            profile.sslmode = p.sslmode.clone();
            profile.sslcert = p.sslcert.clone();
            profile.sslkey = p.sslkey.clone();
            profile.sslrootcert = p.sslrootcert.clone();
            profile.password = None;
            profile.password_command = None;
            profile.password_file = None;
            profile.credential_provider = None;
            profile.access_mode = Some("read".into());
            profile.ssh_host = None;
            profile.ssh_port = None;
            profile.ssh_user = None;
            profile.ssh_key = None;
            profile.ssh_known_hosts = None;
            if let Some(password) = &p.password {
                let file = dir.join(format!("pgpass_{idx}"));
                write_private(&file, password)?;
                profile.password_file = Some(file.to_string_lossy().into_owned());
            }
            profiles.insert(scope.profile.clone(), profile);
        }
        let config = nexql_conn::ConfigFile {
            default_profile,
            update_check: Some(false),
            audit_log: None,
            tools: Vec::new(),
            profiles,
        };
        let path = dir.join("config.toml");
        let text = toml::to_string(&config).map_err(std::io::Error::other)?;
        write_private(&path, &text)?;
        Ok(path)
    }
}

/// Creates `path` readable by this user only.
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(text.as_bytes())
}

/// The policy for agent tool sessions: read-only, and statements capped at
/// [`AGENT_STATEMENT_TIMEOUT_MS`]. A chat waits on every tool call, so a
/// profile's longer interactive timeout (up to an hour) must not apply here.
fn agent_policy(profile: Option<&nexql_conn::ProfileConfig>) -> nexql_tools::ConnectionPolicy {
    let mut policy = policy_from_profile(
        profile,
        AccessMode::Read,
        PolicyCaps::default().with_statement_timeout_ms(AGENT_STATEMENT_TIMEOUT_MS),
    );
    policy.access_mode = AccessMode::Read;
    policy.caps.statement_timeout_ms = policy
        .caps
        .statement_timeout_ms
        .min(AGENT_STATEMENT_TIMEOUT_MS);
    policy
}

/// Policy for an in-process built-in assistant connection, honoring the
/// connection's own `access_mode` ceiling while capping statement timeout at
/// [`AGENT_STATEMENT_TIMEOUT_MS`].
fn chat_agent_policy(
    profile: Option<&nexql_conn::ProfileConfig>,
    access_mode: AccessMode,
    environment: Option<String>,
) -> nexql_tools::ConnectionPolicy {
    let mut policy = policy_from_profile(
        profile,
        access_mode,
        PolicyCaps::default().with_statement_timeout_ms(AGENT_STATEMENT_TIMEOUT_MS),
    );
    policy.access_mode = access_mode;
    policy.caps.statement_timeout_ms = policy
        .caps
        .statement_timeout_ms
        .min(AGENT_STATEMENT_TIMEOUT_MS);
    policy.environment = environment;
    policy
}

fn stricter_mode(a: AccessMode, b: AccessMode) -> AccessMode {
    match (a, b) {
        (AccessMode::Read, _) | (_, AccessMode::Read) => AccessMode::Read,
        (AccessMode::Write, _) | (_, AccessMode::Write) => AccessMode::Write,
        (AccessMode::Admin, AccessMode::Admin) => AccessMode::Admin,
    }
}

/// Opens a multi-connection [`ToolSession`] for the built-in assistant.
/// Each attached connection keeps its own `AccessMode` ceiling so reads and
/// approved writes run against the right pool and policy.
pub async fn multi_tool_session(
    scopes: Vec<(ToolScope, AccessMode, Option<String>)>,
    active_profile: Option<String>,
) -> Result<Arc<ToolSession>, String> {
    let mut by_profile: Vec<(ToolScope, AccessMode, Option<String>)> = Vec::new();
    for (scope, mode, env) in scopes {
        if let Some((_, existing_mode, _)) = by_profile
            .iter_mut()
            .find(|(s, _, _)| s.profile == scope.profile)
        {
            // Keep the stricter mode when the same profile is attached on
            // multiple databases.
            *existing_mode = stricter_mode(*existing_mode, mode);
            continue;
        }
        by_profile.push((scope, mode, env));
    }
    let mut infos = Vec::with_capacity(by_profile.len());
    for (scope, mode, env) in by_profile {
        let params = crate::profiles::refresh_login(
            &scope.profile,
            scope.profile_config.as_ref(),
            scope.params,
        )
        .await?;
        infos.push(ConnectionInfo {
            id: scope.profile.clone(),
            name: scope.profile.clone(),
            host: params.host.clone(),
            port: params.port,
            database: Some(scope.database.clone()),
            params,
            policy: chat_agent_policy(scope.profile_config.as_ref(), mode, env),
        });
    }
    ToolSession::from_connections(infos, active_profile)
        .await
        .map_err(|e| e.to_string())
}

/// Opens a [`ToolSession`] for `scope`. Its connections are always read-only,
/// whatever the window's mode, so a tool that runs without being approved can
/// never write.
pub async fn read_only_tool_session(scope: ToolScope) -> Result<Arc<ToolSession>, String> {
    // The login token the window connected with may have expired.
    let params =
        crate::profiles::refresh_login(&scope.profile, scope.profile_config.as_ref(), scope.params)
            .await?;
    let info = ConnectionInfo {
        id: scope.profile.clone(),
        name: scope.profile.clone(),
        host: params.host.clone(),
        port: params.port,
        database: Some(scope.database.clone()),
        params,
        policy: agent_policy(scope.profile_config.as_ref()),
    };
    ToolSession::from_connections(vec![info], Some(scope.profile))
        .await
        .map_err(|e| e.to_string())
}

/// SQL an agent proposes, waiting for the person to approve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedSql {
    pub title: String,
    pub rationale: String,
    pub sql: String,
}

/// The agent panel's handle on the window. Cheap to clone. Every method is a
/// no-op (or returns `None`) once the window has closed.
#[derive(Clone)]
pub struct AgentHost {
    app: WeakEntity<NexqlDesktopApp>,
    runtime: Arc<Runtime>,
    state_store: Arc<StateStore>,
}

impl AgentHost {
    pub(crate) fn new(
        app: WeakEntity<NexqlDesktopApp>,
        runtime: Arc<Runtime>,
        state_store: Arc<StateStore>,
    ) -> Self {
        Self {
            app,
            runtime,
            state_store,
        }
    }

    /// The app's async runtime, for network and database work.
    pub fn runtime(&self) -> Arc<Runtime> {
        Arc::clone(&self.runtime)
    }

    /// The encrypted local state database (ADR-007). Extensions keep their
    /// own tables in it, prefixed with their name.
    pub fn state_store(&self) -> Arc<StateStore> {
        Arc::clone(&self.state_store)
    }

    pub fn snapshot(&self, cx: &App) -> Option<HostSnapshot> {
        let app = self.app.upgrade()?;
        Some(app.read(cx).host_snapshot(cx))
    }

    /// Objects in the connected database, from the explorer's catalog.
    pub fn schema_objects(&self, cx: &App) -> Vec<SchemaObject> {
        self.app
            .upgrade()
            .map(|app| app.read(cx).host_schema_objects())
            .unwrap_or_default()
    }

    pub fn object_columns(&self, schema: &str, name: &str, cx: &App) -> Vec<SchemaColumn> {
        self.app
            .upgrade()
            .map(|app| app.read(cx).host_object_columns(schema, name))
            .unwrap_or_default()
    }

    /// The live connection, for [`read_only_tool_session`]. `None` when the
    /// window is not connected.
    pub fn tool_scope(&self, cx: &App) -> Option<ToolScope> {
        let app = self.app.upgrade()?;
        let (profile, database, params, profile_config) = app.read(cx).host_panel_scope()?;
        Some(ToolScope {
            profile,
            database,
            params,
            profile_config,
        })
    }

    /// Opens `sql` in a new editor tab.
    pub fn open_in_new_tab(&self, sql: String, window: &mut Window, cx: &mut App) {
        if let Some(app) = self.app.upgrade() {
            app.update(cx, |app, cx| app.host_open_in_new_tab(sql, window, cx));
        }
    }

    /// Replaces the text of the active editor tab with `sql`.
    pub fn replace_editor_sql(&self, sql: String, window: &mut Window, cx: &mut App) {
        if let Some(app) = self.app.upgrade() {
            app.update(cx, |app, cx| app.host_replace_editor_sql(sql, window, cx));
        }
    }

    /// Runs SQL the person has just approved. It goes through the approval
    /// gate (WRITE mode for anything that is not read-only), the audit log
    /// and the normal run path, so READ mode, the access ceiling and the
    /// policy all apply. Call it only from the person's click on an approval
    /// control, never on the agent's behalf.
    ///
    /// A [`ProposedSql`] does not say where it was made, so this refuses once
    /// [`Self::tool_scope`] has been given out for another connection than the
    /// one on screen. Use [`Self::run_approved_on`] to avoid that.
    pub fn run_approved(&self, proposal: ProposedSql, cx: &mut App) -> Result<(), String> {
        let app = self.app.upgrade().ok_or("The window is closed.")?;
        app.update(cx, |app, cx| app.host_run_approved(proposal, None, cx))
    }

    /// [`Self::run_approved`] for a proposal made with the tools of the scope
    /// whose [`ToolScope::profile`] and [`ToolScope::database`] these are. It
    /// runs only while that connection is on screen.
    pub fn run_approved_on(
        &self,
        profile: &str,
        database: &str,
        proposal: ProposedSql,
        cx: &mut App,
    ) -> Result<(), String> {
        let app = self.app.upgrade().ok_or("The window is closed.")?;
        app.update(cx, |app, cx| {
            app.host_run_approved(proposal, Some((profile, database)), cx)
        })
    }

    /// Tests a candidate `CREATE INDEX` with hypopg against the editor's
    /// query, on the live connection. Nothing is created: hypopg indexes
    /// exist only in the planner and are reset afterwards.
    pub fn test_index(
        &self,
        ddl: String,
        cx: &mut App,
    ) -> Result<JoinHandle<Result<WhatIfResult, String>>, String> {
        let app = self.app.upgrade().ok_or("The window is closed.")?;
        app.update(cx, |app, cx| app.host_test_index(ddl, cx))
    }

    /// Records AI tokens spent against the monthly budget. Returns the cost
    /// of this call in US dollars.
    pub fn record_ai_usage(&self, input_tokens: usize, output_tokens: usize, cx: &mut App) -> f64 {
        self.app
            .upgrade()
            .map(|app| {
                app.update(cx, |app, cx| {
                    app.host_record_ai_usage(input_tokens, output_tokens, cx)
                })
            })
            .unwrap_or(0.0)
    }

    /// Saves a new AI provider and model to `settings.json`.
    pub fn set_ai_config(&self, config: AiProviderConfig, cx: &mut App) -> Result<(), String> {
        let app = self.app.upgrade().ok_or("The window is closed.")?;
        app.update(cx, |app, cx| app.host_set_ai_config(config, cx))
    }

    /// Opens Settings at the AI section.
    pub fn open_ai_settings(&self, cx: &mut App) {
        if let Some(app) = self.app.upgrade() {
            app.update(cx, |app, cx| app.host_open_ai_settings(cx));
        }
    }

    /// Closes the agent panel.
    pub fn close_panel(&self, cx: &mut App) {
        if let Some(app) = self.app.upgrade() {
            app.update(cx, |app, cx| app.host_close_panel(cx));
        }
    }

    /// Adds a line to the window's Messages tab.
    pub fn log(&self, message: String, cx: &mut App) {
        if let Some(app) = self.app.upgrade() {
            app.update(cx, |app, cx| {
                app.host_log(message);
                cx.notify();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_sessions_are_read_only_with_a_short_timeout() {
        let profile = nexql_conn::ProfileConfig {
            access_mode: Some("write".into()),
            statement_timeout_ms: Some(600_000),
            ..Default::default()
        };
        let policy = agent_policy(Some(&profile));
        assert_eq!(policy.access_mode, AccessMode::Read);
        assert_eq!(policy.caps.statement_timeout_ms, AGENT_STATEMENT_TIMEOUT_MS);

        let tighter = nexql_conn::ProfileConfig {
            statement_timeout_ms: Some(1_000),
            ..Default::default()
        };
        assert_eq!(
            agent_policy(Some(&tighter)).caps.statement_timeout_ms,
            1_000
        );
        assert_eq!(
            agent_policy(None).caps.statement_timeout_ms,
            AGENT_STATEMENT_TIMEOUT_MS
        );
    }

    #[test]
    fn target_key_follows_the_target_and_hides_it() {
        let params = |password: &str| ConnectionParams {
            host: Some("db.internal".into()),
            port: Some(5432),
            user: Some("app".into()),
            password: Some(password.into()),
            ..Default::default()
        };
        let a = ToolScope::new("prod", "shop", params("s3cret"), None);
        let same = ToolScope::new("prod", "shop", params("s3cret"), None);
        let other_db = ToolScope::new("prod", "billing", params("s3cret"), None);
        let new_password = ToolScope::new("prod", "shop", params("rotated"), None);
        assert_eq!(a.target_key(), same.target_key());
        assert_ne!(a.target_key(), other_db.target_key());
        assert_ne!(a.target_key(), new_password.target_key());
        assert!(!a.target_key().to_string().contains("s3cret"));
    }

    #[test]
    fn default_prompts_match_each_intent() {
        assert_eq!(AgentIntent::Focus.default_prompt(), None);
        assert_eq!(
            AgentIntent::TestIndex {
                ddl: "CREATE INDEX ON t (a)".into()
            }
            .default_prompt(),
            None
        );
        assert_eq!(
            AgentIntent::Ask("why is it slow?".into()).default_prompt(),
            Some("why is it slow?".into())
        );
        let explain = AgentIntent::ExplainError {
            sql: "select 1".into(),
            error: "relation missing".into(),
        }
        .default_prompt()
        .unwrap();
        assert!(explain.starts_with("Explain why the query"));
        assert!(explain.ends_with("Error:\nrelation missing"));
        let fix = AgentIntent::FixQuery {
            sql: "selec 1".into(),
            error: "syntax".into(),
        }
        .default_prompt()
        .unwrap();
        assert!(fix.contains("```sql block"));
        assert!(fix.ends_with("Error:\nsyntax"));
        let optimize = AgentIntent::Optimize {
            sql: "select 1".into(),
        }
        .default_prompt()
        .unwrap();
        assert!(optimize.contains("missing indexes"));
        let plan = AgentIntent::AnalyzePlan {
            sql: "select 1".into(),
            plan: "Seq Scan".into(),
        }
        .default_prompt()
        .unwrap();
        assert!(plan.contains("EXPLAIN plan"));
    }

    #[test]
    fn mcp_config_is_read_only_and_keeps_the_password_in_its_own_file() {
        let dir = tempfile::tempdir().unwrap();
        let params = ConnectionParams {
            host: Some("db.internal".into()),
            port: Some(5433),
            user: Some("reader".into()),
            password: Some("hunter2-secret".into()),
            sslmode: Some("require".into()),
            ..Default::default()
        };
        let scope = ToolScope::new("prod", "shop", params, None);
        let path = scope.write_mcp_config(dir.path()).unwrap();
        assert_eq!(path, dir.path().join("config.toml"));

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("hunter2-secret"),
            "password leaked into config"
        );
        let parsed: nexql_conn::ConfigFile = toml::from_str(&text).unwrap();
        assert_eq!(parsed.default_profile.as_deref(), Some("prod"));
        assert_eq!(parsed.update_check, Some(false));
        let profile = parsed.profiles.get("prod").expect("profile written");
        assert_eq!(profile.host.as_deref(), Some("db.internal"));
        assert_eq!(profile.port, Some(5433));
        assert_eq!(profile.dbname.as_deref(), Some("shop"));
        assert_eq!(profile.user.as_deref(), Some("reader"));
        assert_eq!(profile.sslmode.as_deref(), Some("require"));
        assert_eq!(profile.access_mode.as_deref(), Some("read"));
        assert!(profile.password.is_none());

        let pgpass = dir.path().join("pgpass");
        assert_eq!(
            profile.password_file.as_deref(),
            Some(pgpass.to_string_lossy().as_ref())
        );
        assert_eq!(std::fs::read_to_string(&pgpass).unwrap(), "hunter2-secret");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&pgpass).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // A second write into the same folder refuses to overwrite.
        assert!(scope.write_mcp_config(dir.path()).is_err());
    }

    #[test]
    fn mcp_config_without_a_password_writes_no_secret_file() {
        let dir = tempfile::tempdir().unwrap();
        let params = ConnectionParams {
            host: Some("localhost".into()),
            ..Default::default()
        };
        let scope = ToolScope::new("local", "postgres", params, None);
        let path = scope.write_mcp_config(dir.path()).unwrap();
        assert!(!dir.path().join("pgpass").exists());
        let parsed: nexql_conn::ConfigFile =
            toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert!(parsed.profiles["local"].password_file.is_none());
    }

    #[test]
    fn write_private_creates_new_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("secret.txt");
        write_private(&file, "one").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one");
        assert!(write_private(&file, "two").is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one");
    }

    #[test]
    fn tool_sessions_open_for_a_profile_without_touching_the_window() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let params = ConnectionParams {
            host: Some("127.0.0.1".into()),
            port: Some(1),
            user: Some("reader".into()),
            dbname: Some("shop".into()),
            ..Default::default()
        };
        let scope = ToolScope::new("prod", "shop", params, None);
        let read = rt
            .block_on(read_only_tool_session(scope))
            .expect("agent session opens without a live server");
        assert_eq!(read.access_mode(), AccessMode::Read);
        let policy = read.connection_policy("prod").expect("profile registered");
        assert_eq!(policy.access_mode, AccessMode::Read);
        assert!(policy.caps.statement_timeout_ms <= AGENT_STATEMENT_TIMEOUT_MS);
    }

    #[test]
    fn multi_tool_session_preserves_per_connection_access_modes() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let make_scope = |profile: &str, db: &str| {
            ToolScope::new(
                profile,
                db,
                ConnectionParams {
                    host: Some("127.0.0.1".into()),
                    port: Some(1),
                    user: Some("app".into()),
                    dbname: Some(db.into()),
                    ..Default::default()
                },
                None,
            )
        };
        let session = rt
            .block_on(multi_tool_session(
                vec![
                    (
                        make_scope("staging", "app"),
                        AccessMode::Write,
                        Some("staging".into()),
                    ),
                    (
                        make_scope("prod", "app"),
                        AccessMode::Read,
                        Some("production".into()),
                    ),
                ],
                Some("staging".into()),
            ))
            .expect("multi session opens without live servers");
        assert_eq!(
            session.connection_policy("staging").unwrap().access_mode,
            AccessMode::Write
        );
        assert_eq!(
            session.connection_policy("prod").unwrap().access_mode,
            AccessMode::Read
        );
        assert_eq!(
            session
                .connection_policy("prod")
                .unwrap()
                .environment
                .as_deref(),
            Some("production")
        );
    }
}
