//! Connecting, disconnecting, access mode and loading the live catalog.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use gpui_kit::{Context, Window};
use nexql_conn::ConfigFile;
use nexql_desktop_engine::{PinnedSession, ServerEvent, SshPassphrase, catalog};
use nexql_hub::read_desktop_profile;
use nexql_policy::AccessMode;
use tokio::sync::broadcast::error::RecvError;

use super::conn_workspace::WorkspaceKey;
use super::query::PendingRun;
use super::server_tree::ServerList;
use super::{CatalogSnapshot, NexqlDesktopApp, RailSection, UiEvent};
use crate::completion::SchemaIndex;
use crate::profiles::{
    self, ConnectError, ConnectRequest, Opened, limit_mode, mode_label, next_mode,
};

#[derive(Clone)]
pub(super) struct Live {
    pub session: Arc<PinnedSession>,
    pub meta: Arc<PinnedSession>,
}

/// What the explorer can open on a database.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum DatabaseTool {
    SqlFile,
    Notebook,
    Psql,
}

pub(super) enum ConnState {
    Offline,
    Connecting,
    Live(Live),
    /// The server or network closed a previously live connection.
    Disconnected(String),
    Failed(String),
}

pub(super) struct HostKeyPrompt {
    pub host: String,
    pub port: u16,
    pub fingerprint: String,
}

/// The profile's SSH key is encrypted and not loaded in `ssh-agent`.
pub(super) struct PassphrasePrompt {
    pub profile: String,
    pub key_path: String,
    /// The last passphrase given did not decrypt the key.
    pub wrong: bool,
}

pub(super) fn load_config(path: &Path, messages: &mut Vec<String>) -> ConfigFile {
    if !path.exists() {
        return ConfigFile::default();
    }
    match nexql_conn::load_path_migrated(path) {
        Ok((config, _)) => config,
        Err(err) => {
            messages.push(format!("Could not load {}: {err}", path.display()));
            ConfigFile::default()
        }
    }
}

pub(super) fn sorted_profile_names(config: &ConfigFile) -> Vec<String> {
    let mut names: Vec<String> = config.profiles.keys().cloned().collect();
    names.sort();
    names
}

/// Each profile's folder (`prod/eu`): the shared `folder` key, else the
/// `desktop.group` that Desktop 0.2.1 and older wrote.
pub(super) fn load_profile_groups(
    config_path: &Path,
    names: &[String],
) -> BTreeMap<String, String> {
    let shared = ConfigFile::load_path(config_path).unwrap_or_default();
    let mut groups = BTreeMap::new();
    for name in names {
        let folder = shared
            .profiles
            .get(name)
            .and_then(|p| p.folder.as_deref())
            .and_then(nexql_hub::normalize_folder)
            .or_else(|| {
                read_desktop_profile(config_path, name)
                    .ok()?
                    .group
                    .as_deref()
                    .and_then(nexql_hub::normalize_folder)
            });
        if let Some(folder) = folder {
            groups.insert(name.clone(), folder);
        }
    }
    groups
}

/// Each profile's `environment`, where it names one.
pub(super) fn load_profile_envs(path: &Path, names: &[String]) -> BTreeMap<String, String> {
    names
        .iter()
        .filter_map(|name| {
            let env = read_desktop_profile(path, name).ok()?.environment?;
            Some((name.clone(), env))
        })
        .collect()
}

/// The database a profile connects to unless told another.
pub(super) fn own_database(profile: &nexql_conn::ProfileConfig) -> String {
    profile
        .dbname
        .clone()
        .or_else(|| {
            profile
                .url
                .as_deref()
                .and_then(|url| nexql_conn::params_from_url(url).ok())
                .and_then(|p| p.dbname)
        })
        .unwrap_or_else(|| "postgres".into())
}

impl NexqlDesktopApp {
    pub(super) fn live(&self) -> Option<&Live> {
        match &self.ws.conn {
            ConnState::Live(live) => Some(live),
            _ => None,
        }
    }

    pub(super) fn connection_label(&self) -> String {
        let name = match &self.ws.profile {
            Some(_) => self.target_name(&self.ws.key()),
            None => "no profile".into(),
        };
        match &self.ws.conn {
            ConnState::Offline if self.profile_names.is_empty() => "No connections yet".into(),
            ConnState::Offline => format!("{name} · not connected"),
            ConnState::Connecting => format!("{name} · connecting..."),
            ConnState::Live(live) => {
                let tunnel = live
                    .session
                    .tunnel_label()
                    .map(|via| format!(" · {via}"))
                    .unwrap_or_default();
                format!(
                    "{name} · {:?}{tunnel}",
                    live.session.capabilities().effective_mode
                )
            }
            ConnState::Disconnected(_) => format!("{name} · disconnected"),
            ConnState::Failed(_) => format!("{name} · connection failed"),
        }
    }

    /// Closes every open database of `name`, because it was edited or
    /// deleted.
    pub(super) fn close_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        self.close_parked(|ws| ws.profile.as_deref() == Some(name));
        if self.ws.profile.as_deref() == Some(name) {
            self.drop_connection(false, cx);
            self.ws.dba.notify.close();
        }
        self.ai.tools = None;
    }

    /// Closes every open database of the profile on screen.
    /// False when one of them holds work that would be lost.
    pub(super) fn disconnect(&mut self, cx: &mut Context<Self>) -> bool {
        let profile = self.ws.profile.clone();
        if self.refuse_close(|ws| ws.profile == profile, cx) {
            return false;
        }
        self.close_parked(|ws| ws.profile == profile);
        self.pending_reveal = None;
        self.drop_connection(false, cx);
        self.ws.dba.notify.close();
        self.forget_fold(&self.ws.key());
        self.ws.schema_wanted = false;
        true
    }

    /// Closes the connection on screen, with everything read through it.
    pub(super) fn drop_connection(&mut self, same_server: bool, cx: &mut Context<Self>) {
        self.end_connection(same_server, cx);
        for table in self.ws.tables() {
            table.update(cx, |table, cx| {
                table.delegate_mut().drop_earlier();
                table.refresh(cx);
            });
        }
    }

    /// Ends the connection to make it again, which keeps pinned results.
    /// `same_server` keeps the server-wide lists of the explorer (databases,
    /// roles, tablespaces) on screen, for a switch between the databases of
    /// one server.
    fn end_connection(&mut self, same_server: bool, cx: &mut Context<Self>) {
        if self.notebook_conn.as_ref() == Some(&self.ws.key()) {
            for cell in &mut self.notebook.cells {
                cell.status = crate::notebook::CellRunStatus::Idle;
            }
        }
        // Whatever the old connection still sends is now stale.
        self.ws.id = self.new_workspace_id();
        if let Some(running) = self.ws.running.take() {
            self.answer_agent_waits(
                running.id,
                &nexql_ai::agent::ToolResult::err(
                    "the connection was closed and the query cancelled.",
                ),
            );
            let registry = self.registry.clone();
            self.env.runtime.spawn(async move {
                let _ = registry.cancel(running.id).await;
            });
        }
        self.ws.conn = ConnState::Offline;
        self.ws.settings = None;
        self.ws.stale = false;
        self.clear_mode_offer();
        self.ws.pending_tool = None;
        self.ws.access_mode = AccessMode::Read;
        self.ws.access_ceiling = AccessMode::Read;
        self.ws.max_rows = None;
        self.ws.reconnect_mode = None;
        self.ws.pending_run = None;
        self.ws.host_key_prompt = None;
        self.ws.passphrase_prompt = None;
        self.ws.notebook_queue.clear();
        self.reset_all_results(cx);
        self.ws.explain_text.clear();
        self.ws.explain_plan = None;
        self.ws.baseline_plan = None;
        self.stop_psql();
        self.ws.dba.forget_server();
        *self.ws.schema_index.borrow_mut() = SchemaIndex::default();
        self.ws.table_tree.clear();
        if same_server {
            self.ws.server_tree.forget_database();
        } else {
            self.ws.server_tree.clear();
        }
        self.ws.erd_selected = None;
        self.ws.erd_schema = None;
        self.ws.erd_positions.clear();
        self.ws.erd_drag = None;
        self.ws.erd_link_from = None;
        self.ws.erd_link_mode = false;
        self.ws.catalog_loading = false;
        self.ws.schema_read = false;
        self.ws.selected_object = None;
        self.ws.object_detail = None;
        self.ws.dep_trail.clear();
        self.ws.focus = None;
        self.ws.parts.clear();
        self.ws.names.clear();
        self.ws.named_focus = None;
        cx.notify();
    }

    /// Opens `name` on its own database, or switches to it when it is open.
    pub(super) fn connect_profile(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = WorkspaceKey {
            profile: Some(name.to_string()),
            database: None,
        };
        self.open_connection(key, window, cx);
    }

    /// Opens another database on the server of the active profile. The one
    /// on screen stays open.
    pub(super) fn switch_database(
        &mut self,
        database: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self.ws.profile.clone() else {
            return;
        };
        let database = (database != self.profile_database(&name)).then(|| database.to_string());
        let key = WorkspaceKey {
            profile: Some(name),
            database,
        };
        self.open_connection(key.clone(), window, cx);
        self.unfold_database(&key);
    }

    /// Shows `key`'s workspace, connecting it unless it is already live or on
    /// its way: a failed one tries again.
    pub(super) fn open_connection(
        &mut self,
        key: WorkspaceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sibling = self.show_workspace(key, window, cx);
        if !self.ws.connecting_or_live() {
            self.connect_current(sibling.unwrap_or(false), cx);
        }
        // A tab may have been waiting for a connection to belong to.
        self.follow_workspace(window, cx);
        cx.notify();
    }

    /// Opens a tool on `database`, switching to it first when another one is
    /// connected.
    pub(super) fn open_database_tool(
        &mut self,
        database: &str,
        tool: DatabaseTool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.live().is_some() && self.database_name() == database {
            self.show_database_tool(tool, window, cx);
        } else {
            self.switch_database(database, window, cx);
            self.ws.pending_tool = Some(tool);
            if self.live().is_some() {
                self.open_pending_tool(window, cx);
            }
        }
    }

    /// Opens the tool that waited for the connection, if any.
    pub(super) fn open_pending_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tool) = self.ws.pending_tool.take() {
            self.show_database_tool(tool, window, cx);
        }
    }

    fn show_database_tool(
        &mut self,
        tool: DatabaseTool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match tool {
            DatabaseTool::SqlFile => self.new_sql_file(window, cx),
            DatabaseTool::Notebook => self.new_notebook(window, cx),
            DatabaseTool::Psql => self.open_psql(window, cx),
        }
        cx.notify();
    }

    /// Shows an empty SQL file on the database on screen. Switching to a
    /// database may have just opened one, which is then used.
    fn new_sql_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.ws.key();
        let empty = self
            .tabs
            .iter()
            .position(|t| t.conn.as_ref() == Some(&key) && t.sql.trim().is_empty());
        match empty {
            Some(index) => self.select_tab(index, window, cx),
            None => self.open_tab(None, String::new(), window, cx),
        }
        self.active_rail = RailSection::Sql;
    }

    /// The database the explorer shows as connected: the live one, or the one
    /// being connected to.
    pub(super) fn active_database(&self) -> Option<String> {
        if self.live().is_some() {
            return Some(self.database_name());
        }
        let name = self.ws.profile.as_deref()?;
        Some(
            self.ws
                .database_override
                .clone()
                .unwrap_or_else(|| self.profile_database(name)),
        )
    }

    /// The database a profile names, before any switch.
    pub(super) fn profile_database(&self, name: &str) -> String {
        self.config
            .profiles
            .get(name)
            .map(own_database)
            .unwrap_or_default()
    }

    /// How to open another connection of the workspace: profile `name`, on
    /// the database it was switched to.
    pub(super) fn connect_request(&self, name: &str) -> Result<ConnectRequest, String> {
        let profile = self
            .config
            .profiles
            .get(name)
            .cloned()
            .ok_or_else(|| format!("Profile \"{name}\" was not found"))?;
        // Never connect without the tunnel the profile asks for.
        let desktop = read_desktop_profile(&self.env.config_path, name)
            .map_err(|err| format!("Could not read the settings of \"{name}\": {err}"))?;
        Ok(ConnectRequest {
            name: name.to_string(),
            profile,
            desktop,
            confirmed_fingerprints: self.confirmed_fingerprints.clone(),
            ssh_passphrase: self.ssh_passphrases.get(name).cloned(),
            database: self.ws.database_override.clone(),
        })
    }

    /// Connects the workspace on screen. `same_server` keeps the explorer's
    /// server-wide lists.
    pub(super) fn connect_current(&mut self, same_server: bool, cx: &mut Context<Self>) {
        let Some(name) = self.ws.profile.clone() else {
            return;
        };
        self.end_connection(same_server, cx);
        if !same_server && !self.background {
            // A new connection opens unfolded.
            self.folded_conns.remove(&name);
        }
        self.workspace_dirty = true;
        let Some(profile) = self.config.profiles.get(&name).cloned() else {
            self.ws.conn = ConnState::Failed(format!("Profile \"{name}\" was not found"));
            return;
        };
        self.ws.access_ceiling = profiles::access_ceiling(profile.access_mode.as_deref());
        self.ws.max_rows = profile.max_rows.filter(|&n| n > 0).map(|n| n as usize);
        self.ws.conn = ConnState::Connecting;
        self.ws.settings = Some(self.settings_fingerprint(&name));

        let request = match self.connect_request(&name) {
            Ok(request) => request,
            Err(why) => {
                self.on_connect_failed(ConnectError::Failed(why));
                return;
            }
        };
        let workspace = self.ws.id;
        let registry = self.registry.clone();
        let events = self.events.clone();
        self.env.runtime.spawn(async move {
            let event = match profiles::open(request, registry).await {
                Ok(opened) => UiEvent::Connected {
                    workspace,
                    opened: Box::new(opened),
                },
                Err(error) => UiEvent::ConnectFailed { workspace, error },
            };
            let _ = events.send(event);
        });
        cx.notify();
    }

    /// Reconnects the active workspace with the same profile, database, access
    /// mode, commit mode and limits.
    pub(super) fn reconnect(&mut self, cx: &mut Context<Self>) {
        if self.ws.profile.is_none() {
            self.warn("No connection selected to reconnect.", cx);
            return;
        }
        let reconnect_mode = self.ws.reconnect_mode.unwrap_or(self.ws.access_mode);
        let pending_run = self.ws.pending_run.take();
        let commit_mode = self.ws.commit_mode;
        self.connect_current(true, cx);
        self.ws.commit_mode = commit_mode;
        if matches!(self.ws.conn, ConnState::Connecting) {
            self.ws.reconnect_mode = Some(reconnect_mode);
            self.ws.pending_run = pending_run;
        }
        cx.notify();
    }

    /// Marks the active workspace as disconnected after the server or network
    /// closed the session. Preserves the access mode so a reconnect restores it.
    pub(super) fn mark_disconnected(
        &mut self,
        reason: String,
        lost_tx: bool,
        cx: &mut Context<Self>,
    ) {
        let already_disconnected = matches!(self.ws.conn, ConnState::Disconnected(_));
        let mode = self.ws.reconnect_mode.unwrap_or(self.ws.access_mode);
        let msg = if lost_tx {
            format!("Connection lost ({reason}). Your open transaction was lost.")
        } else {
            format!("Connection lost: {reason}")
        };
        if let Some(running) = self.ws.running.take() {
            self.answer_agent_waits(
                running.id,
                &nexql_ai::agent::ToolResult::err("the connection to the server was lost."),
            );
        }
        self.ws.conn = ConnState::Disconnected(msg.clone());
        self.ws.reconnect_mode = Some(mode);
        if self
            .watch
            .as_ref()
            .is_some_and(|w| w.connection == self.ws.key())
        {
            self.stop_watch("the connection dropped", cx);
        }
        self.stop_psql();
        if !already_disconnected || lost_tx {
            self.log(msg.clone());
            if !self.background {
                // Said in every tab: they all lost it.
                let hidden = std::mem::take(&mut self.pane_hidden);
                self.warn(msg, cx);
                self.pane_hidden = hidden;
            }
        }
        cx.notify();
    }

    pub(super) fn on_connected(&mut self, opened: Opened, cx: &mut Context<Self>) {
        crate::telemetry::track(
            "connection_opened",
            &[("connectionKind", "postgres".into())],
        );
        let live = Live {
            session: Arc::new(opened.session),
            meta: Arc::new(opened.meta),
        };
        let workspace = self.ws.id;
        let events = self.events.clone();
        let mut server_events = live.session.subscribe_events();
        self.env.runtime.spawn(async move {
            loop {
                match server_events.recv().await {
                    Ok(event) => {
                        if events.send(UiEvent::Server { workspace, event }).is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        });
        self.ws.conn = ConnState::Live(live);
        self.start_listener();
        self.refresh_live_db_tools();
        let name = self.ws.profile.clone().unwrap_or_default();
        self.ws.access_mode = match self.ws.reconnect_mode.take() {
            Some(mode) => limit_mode(mode, self.ws.access_ceiling),
            None => crate::access_memory::recall_or(
                &self.env.state_store,
                &name,
                self.ws.access_ceiling,
                crate::first_run::default_mode(self.profile_envs.get(&name).map(String::as_str)),
            ),
        };
        self.log(format!(
            "Connected to \"{name}\" in {} mode.",
            mode_label(self.ws.access_mode)
        ));
        self.explain_read_mode_once(cx);
        self.mention_old_server_once(cx);
        // Until someone looks inside the database, its server's list of
        // databases is all that is read.
        if self.ws.schema_wanted || self.unfolded_dbs.contains(&self.ws.key().label()) {
            self.load_catalog();
        } else {
            self.reload_server_groups();
        }
        if let Some(pending) = self.ws.pending_run.take() {
            let mode = limit_mode(pending.mode, self.ws.access_ceiling);
            self.start_run(PendingRun { mode, ..pending }, cx);
        }
    }

    /// Reads the schema of the database on screen once, now or as soon as it
    /// is connected.
    pub(super) fn want_schema(&mut self) {
        self.ws.schema_wanted = true;
        if !self.ws.schema_read {
            self.load_catalog();
        }
    }

    /// What is on screen shows objects of the schema.
    pub(super) fn page_needs_schema(&self) -> bool {
        self.palette_open
            || self.ddl_dialog.is_some()
            || self.active_rail == RailSection::Erd
            || (self.active_rail == RailSection::Dashboard
                && self.ws.dba.tab == super::dba_view::DbaTab::SchemaDiff)
    }

    pub(super) fn on_connect_failed(&mut self, error: ConnectError) {
        self.ws.pending_run = None;
        self.ws.reconnect_mode = None;
        crate::telemetry::track(
            "connection_error",
            &[("errorCategory", "connect_failed".into())],
        );
        match error {
            ConnectError::UnknownHost {
                host,
                port,
                fingerprint,
            } => {
                self.ws.host_key_prompt = Some(HostKeyPrompt {
                    host,
                    port,
                    fingerprint,
                });
                self.sidebar_open |= !self.background;
                self.ws.conn = ConnState::Failed("Confirm the SSH host key to continue".into());
            }
            ConnectError::KeyPassphrase { key_path, wrong } => {
                let profile = self.ws.profile.clone().unwrap_or_default();
                // A passphrase that did not work is not kept.
                self.ssh_passphrases.remove(&profile);
                let key_path = key_path.display().to_string();
                self.log(if wrong {
                    format!("The passphrase for SSH key {key_path} is wrong.")
                } else {
                    format!("SSH key {key_path} needs its passphrase.")
                });
                self.ws.passphrase_prompt = Some(PassphrasePrompt {
                    profile,
                    key_path,
                    wrong,
                });
                self.sidebar_open |= !self.background;
                self.ws.conn = ConnState::Failed("Enter the SSH key passphrase to continue".into());
            }
            ConnectError::Failed(message) => {
                if !self.background {
                    self.pending_reveal = None;
                }
                self.log(format!("Connect error: {message}"));
                self.ws.conn = ConnState::Failed(message);
            }
        }
    }

    pub(super) fn trust_host_key(&mut self, cx: &mut Context<Self>) {
        if let Some(prompt) = self.ws.host_key_prompt.take() {
            self.confirmed_fingerprints.push(prompt.fingerprint);
            self.connect_current(false, cx);
        }
    }

    /// Uses the typed passphrase for this connection attempt and keeps it in
    /// memory (never on disk) until the app quits, like `ssh-agent` would.
    pub(super) fn submit_ssh_passphrase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.ws.passphrase_prompt.take() else {
            return;
        };
        let typed = self.ssh_passphrase_input.read(cx).value().to_string();
        self.ssh_passphrase_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        if typed.is_empty() {
            self.ws.passphrase_prompt = Some(prompt);
            cx.notify();
            return;
        }
        self.ssh_passphrases
            .insert(prompt.profile.clone(), SshPassphrase::new(typed));
        self.connect_current(false, cx);
    }

    pub(super) fn cancel_ssh_passphrase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ws.passphrase_prompt = None;
        self.ssh_passphrase_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    pub(super) fn on_server_event(&mut self, event: ServerEvent, cx: &mut Context<Self>) {
        match event {
            ServerEvent::Notice { severity, message } => {
                self.log(format!("{severity}: {message}"));
            }
            ServerEvent::Notification {
                channel,
                payload,
                process_id,
            } => self.log(format!("NOTIFY {channel} (pid {process_id}): {payload}")),
            ServerEvent::Disconnected(reason) => {
                let lost_tx = self.live().is_some_and(|l| l.session.in_transaction());
                self.mark_disconnected(reason, lost_tx, cx);
            }
        }
    }

    /// Keeps the current mode for the next time this connection opens.
    pub(super) fn remember_access_mode(&mut self) {
        let Some(name) = self.ws.profile.clone() else {
            return;
        };
        if let Err(why) =
            crate::access_memory::remember(&self.env.state_store, &name, self.ws.access_mode)
        {
            self.log(format!("Could not save the access mode: {why}"));
        }
    }

    pub(super) fn cycle_access_mode(&mut self, cx: &mut Context<Self>) {
        let next = next_mode(self.ws.access_mode, self.ws.access_ceiling);
        if next == self.ws.access_mode {
            let why = "This profile is read-only (access_mode in config.toml).";
            self.log(why);
            self.offer_mode(AccessMode::Write, why, None, cx);
            return;
        }
        self.set_access_mode(next, cx);
    }

    /// Moves to `mode`, or to the profile's ceiling when that is lower.
    pub(super) fn set_access_mode(&mut self, mode: AccessMode, cx: &mut Context<Self>) {
        let next = limit_mode(mode, self.ws.access_ceiling);
        self.clear_mode_offer();
        self.ws.access_mode = next;
        self.remember_access_mode();
        if self.ws.psql.is_some() {
            self.stop_psql();
            self.log("psql was stopped because the access mode changed.");
        }
        self.log(format!("Access mode is now {}.", mode_label(next)));
        cx.notify();
    }

    pub(super) fn load_catalog(&mut self) {
        let Some(live) = self.live() else {
            return;
        };
        let meta = Arc::clone(&live.meta);
        let workspace = self.ws.id;
        let events = self.events.clone();
        self.ws.catalog_loading = true;
        self.ws.schema_read = true;
        // On a new connection the databases come first: they are quick to
        // read and give the tree its shape while the schema loads.
        let databases_first =
            self.ws.server_tree.databases_open && self.ws.server_tree.databases.is_none();
        self.ws.server_tree.databases_fresh = databases_first;
        let search_dir = self.env.data_dir.join("search");
        let profile = self.ws.profile.clone();
        let database = self.database_name();
        self.env.runtime.spawn(async move {
            if databases_first {
                let infos = catalog::list_database_infos(&meta)
                    .await
                    .map_err(|e| e.to_string());
                let list = ServerList::Databases(infos);
                let _ = events.send(UiEvent::ServerList { workspace, list });
            }
            let result = async {
                let objects = catalog::list_objects(&meta).await?;
                let columns = catalog::list_columns(&meta).await?;
                let foreign_keys = catalog::list_foreign_keys(&meta).await?;
                // Only links use these, so failing to read them is not an error.
                let parts = catalog::list_parts(&meta).await.unwrap_or_default();
                let _ = events.send(UiEvent::CatalogParts { workspace, parts });
                Ok::<_, nexql_desktop_engine::EngineError>((objects, columns, foreign_keys))
            }
            .await
            .map_err(|e| e.to_string());
            let found = result.as_ref().ok().map(|(o, c, _)| (o.clone(), c.clone()));
            let _ = events.send(UiEvent::Catalog { workspace, result });
            // Many queries, so it does not hold the schema back.
            let names = catalog::list_names(&meta).await;
            let _ = events.send(UiEvent::CatalogNames { workspace, names });
            // Kept for searching this database once it is closed.
            if let Some(((objects, columns), profile)) = found.zip(profile) {
                crate::search::keep(&meta, &search_dir, profile, database, &objects, &columns)
                    .await;
            }
        });
    }

    pub(super) fn on_catalog(&mut self, result: Result<CatalogSnapshot, String>) {
        self.ws.catalog_loading = false;
        self.forget_search_cache();
        // Objects may have changed; opened tables read their parts again,
        // and keep showing the old ones until the new ones arrive.
        let open: Vec<u32> = self.ws.table_tree.open.iter().copied().collect();
        for oid in open {
            self.load_table_parts(oid);
        }
        self.reload_server_groups();
        match result {
            Ok((objects, columns, foreign_keys)) => {
                let mut schemas = objects.iter().map(|o| o.schema.clone());
                if let Some(first) = schemas.next()
                    && schemas.all(|s| s == first)
                {
                    self.ws.expanded_schemas.insert(first);
                }
                *self.ws.schema_index.borrow_mut() = SchemaIndex {
                    objects,
                    columns,
                    foreign_keys,
                    ..Default::default()
                };
            }
            Err(err) => self.log(format!("Could not read the schema: {err}")),
        }
    }
}
