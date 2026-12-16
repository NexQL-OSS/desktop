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

use super::server_tree::ServerList;
use super::{CatalogSnapshot, NexqlDesktopApp, UiEvent};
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
    Notebook,
    Psql,
}

pub(super) enum ConnState {
    Offline,
    Connecting,
    Live(Live),
    Failed(String),
}

pub(super) struct HostKeyPrompt {
    pub profile: String,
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

pub(super) fn load_profile_groups(
    config_path: &Path,
    names: &[String],
) -> BTreeMap<String, String> {
    let mut groups = BTreeMap::new();
    for name in names {
        if let Ok(desktop) = read_desktop_profile(config_path, name)
            && let Some(group) = desktop.group
        {
            let trimmed = group.trim();
            if !trimmed.is_empty() {
                groups.insert(name.clone(), trimmed.to_string());
            }
        }
    }
    groups
}

impl NexqlDesktopApp {
    pub(super) fn live(&self) -> Option<&Live> {
        match &self.conn {
            ConnState::Live(live) => Some(live),
            _ => None,
        }
    }

    pub(super) fn connection_label(&self) -> String {
        let name = match (&self.active_profile, &self.database_override) {
            (Some(name), Some(db)) => format!("{name}/{db}"),
            (Some(name), None) => name.clone(),
            (None, _) => "no profile".into(),
        };
        match &self.conn {
            ConnState::Offline if self.profile_names.is_empty() => "No connections yet".into(),
            ConnState::Offline => format!("{name} · not connected"),
            ConnState::Connecting => format!("{name} · connecting..."),
            ConnState::Live(live) => {
                let tunnel = if live.session.is_tunneled() {
                    " · SSH"
                } else {
                    ""
                };
                format!(
                    "{name} · {:?}{tunnel}",
                    live.session.capabilities().effective_mode
                )
            }
            ConnState::Failed(_) => format!("{name} · connection failed"),
        }
    }

    /// Drops the connection and everything that came from it, so nothing from
    /// one server can be shown or edited against another.
    pub(super) fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.drop_connection(false, cx);
    }

    /// `same_server` keeps the server-wide lists of the explorer (databases,
    /// roles, tablespaces) on screen, for a switch between the databases of
    /// one server.
    fn drop_connection(&mut self, same_server: bool, cx: &mut Context<Self>) {
        self.generation += 1;
        if let Some(running) = self.running.take() {
            let registry = self.registry.clone();
            self.env.runtime.spawn(async move {
                let _ = registry.cancel(running.id).await;
            });
        }
        self.conn = ConnState::Offline;
        self.clear_mode_offer();
        self.pending_tool = None;
        self.access_mode = AccessMode::Read;
        self.access_ceiling = AccessMode::Read;
        self.host_key_prompt = None;
        self.passphrase_prompt = None;
        self.last_exec_ms = None;
        self.last_error = None;
        self.notebook_queue.clear();
        for cell in &mut self.notebook.cells {
            cell.status = crate::notebook::CellRunStatus::Idle;
        }
        self.reset_results(cx);
        self.explain_text.clear();
        self.explain_plan = None;
        self.baseline_plan = None;
        self.stop_psql();
        self.dba.forget_server();
        *self.schema_index.borrow_mut() = SchemaIndex::default();
        self.table_tree.clear();
        if same_server {
            self.server_tree.forget_database();
        } else {
            self.server_tree.clear();
        }
        self.erd_selected = None;
        self.erd_schema = None;
        self.catalog_loading = false;
        self.selected_object = None;
        self.object_detail = None;
        cx.notify();
    }

    pub(super) fn connect_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        self.connect_profile_to(name, None, false, cx);
    }

    /// Opens another database on the server of the active profile.
    pub(super) fn switch_database(&mut self, database: &str, cx: &mut Context<Self>) {
        let Some(name) = self.active_profile.clone() else {
            return;
        };
        let database = (database != self.profile_database(&name)).then(|| database.to_string());
        self.connect_profile_to(&name, database, true, cx);
        // The new database opens; the rest of the tree stays as it was.
        self.collapsed_sections.remove("active-db");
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
            self.switch_database(database, cx);
            self.pending_tool = Some(tool);
        }
    }

    /// Opens the tool that waited for the connection, if any.
    pub(super) fn open_pending_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tool) = self.pending_tool.take() {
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
            DatabaseTool::Notebook => self.new_notebook(window, cx),
            DatabaseTool::Psql => self.open_psql(window, cx),
        }
        cx.notify();
    }

    /// The database the explorer shows as connected: the live one, or the one
    /// being connected to.
    pub(super) fn active_database(&self) -> Option<String> {
        if self.live().is_some() {
            return Some(self.database_name());
        }
        let name = self.active_profile.as_deref()?;
        Some(
            self.database_override
                .clone()
                .unwrap_or_else(|| self.profile_database(name)),
        )
    }

    /// The database a profile names, before any switch.
    pub(super) fn profile_database(&self, name: &str) -> String {
        let Some(profile) = self.config.profiles.get(name) else {
            return String::new();
        };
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

    fn connect_profile_to(
        &mut self,
        name: &str,
        database: Option<String>,
        same_server: bool,
        cx: &mut Context<Self>,
    ) {
        let same_server = same_server && self.active_profile.as_deref() == Some(name);
        self.drop_connection(same_server, cx);
        if !same_server {
            // A new connection opens unfolded.
            self.collapsed_sections.remove("active-connection");
            self.collapsed_sections.remove("active-db");
        }
        self.active_profile = Some(name.to_string());
        self.database_override = database.clone();
        self.workspace_dirty = true;
        let Some(profile) = self.config.profiles.get(name).cloned() else {
            self.conn = ConnState::Failed(format!("Profile \"{name}\" was not found"));
            return;
        };
        self.access_ceiling = profiles::access_ceiling(profile.access_mode.as_deref());
        self.conn = ConnState::Connecting;

        // Never connect without the tunnel the profile asks for.
        let desktop = match read_desktop_profile(&self.env.config_path, name) {
            Ok(desktop) => desktop,
            Err(err) => {
                self.on_connect_failed(ConnectError::Failed(format!(
                    "Could not read the settings of \"{name}\": {err}"
                )));
                return;
            }
        };

        let request = ConnectRequest {
            name: name.to_string(),
            profile,
            desktop,
            confirmed_fingerprints: self.confirmed_fingerprints.clone(),
            ssh_passphrase: self.ssh_passphrases.get(name).cloned(),
            database,
        };
        let generation = self.generation;
        let registry = self.registry.clone();
        let events = self.events.clone();
        self.env.runtime.spawn(async move {
            let event = match profiles::open(request, registry).await {
                Ok(opened) => UiEvent::Connected {
                    generation,
                    opened: Box::new(opened),
                },
                Err(error) => UiEvent::ConnectFailed { generation, error },
            };
            let _ = events.send(event);
        });
        cx.notify();
    }

    pub(super) fn on_connected(&mut self, opened: Opened) {
        crate::telemetry::track(
            "connection_opened",
            &[("connectionKind", "postgres".into())],
        );
        let live = Live {
            session: Arc::new(opened.session),
            meta: Arc::new(opened.meta),
        };
        let generation = self.generation;
        let events = self.events.clone();
        let mut server_events = live.session.subscribe_events();
        self.env.runtime.spawn(async move {
            loop {
                match server_events.recv().await {
                    Ok(event) => {
                        if events.send(UiEvent::Server { generation, event }).is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        });
        self.conn = ConnState::Live(live);
        let name = self.active_profile.clone().unwrap_or_default();
        self.access_mode =
            crate::access_memory::recall(&self.env.state_store, &name, self.access_ceiling);
        self.log(format!(
            "Connected to \"{name}\" in {} mode.",
            mode_label(self.access_mode)
        ));
        self.load_catalog();
    }

    pub(super) fn on_connect_failed(&mut self, error: ConnectError) {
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
                self.host_key_prompt = Some(HostKeyPrompt {
                    profile: self.active_profile.clone().unwrap_or_default(),
                    host,
                    port,
                    fingerprint,
                });
                self.sidebar_open = true;
                self.conn = ConnState::Failed("Confirm the SSH host key to continue".into());
            }
            ConnectError::KeyPassphrase { key_path, wrong } => {
                let profile = self.active_profile.clone().unwrap_or_default();
                // A passphrase that did not work is not kept.
                self.ssh_passphrases.remove(&profile);
                let key_path = key_path.display().to_string();
                self.log(if wrong {
                    format!("The passphrase for SSH key {key_path} is wrong.")
                } else {
                    format!("SSH key {key_path} needs its passphrase.")
                });
                self.passphrase_prompt = Some(PassphrasePrompt {
                    profile,
                    key_path,
                    wrong,
                });
                self.sidebar_open = true;
                self.conn = ConnState::Failed("Enter the SSH key passphrase to continue".into());
            }
            ConnectError::Failed(message) => {
                self.log(format!("Connect error: {message}"));
                self.conn = ConnState::Failed(message);
            }
        }
    }

    pub(super) fn trust_host_key(&mut self, cx: &mut Context<Self>) {
        if let Some(prompt) = self.host_key_prompt.take() {
            self.confirmed_fingerprints.push(prompt.fingerprint);
            self.connect_profile(&prompt.profile, cx);
        }
    }

    /// Uses the typed passphrase for this connection attempt and keeps it in
    /// memory (never on disk) until the app quits, like `ssh-agent` would.
    pub(super) fn submit_ssh_passphrase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.passphrase_prompt.take() else {
            return;
        };
        let typed = self.ssh_passphrase_input.read(cx).value().to_string();
        self.ssh_passphrase_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        if typed.is_empty() {
            self.passphrase_prompt = Some(prompt);
            cx.notify();
            return;
        }
        self.ssh_passphrases
            .insert(prompt.profile.clone(), SshPassphrase::new(typed));
        self.connect_profile(&prompt.profile, cx);
    }

    pub(super) fn cancel_ssh_passphrase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.passphrase_prompt = None;
        self.ssh_passphrase_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    pub(super) fn on_server_event(&mut self, event: ServerEvent) {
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
                self.log(format!("Disconnected: {reason}"));
                self.conn = ConnState::Failed(format!("Disconnected: {reason}"));
                self.running = None;
                self.access_mode = AccessMode::Read;
                self.stop_psql();
            }
        }
    }

    /// Keeps the current mode for the next time this connection opens.
    pub(super) fn remember_access_mode(&mut self) {
        let Some(name) = self.active_profile.clone() else {
            return;
        };
        if let Err(why) =
            crate::access_memory::remember(&self.env.state_store, &name, self.access_mode)
        {
            self.log(format!("Could not save the access mode: {why}"));
        }
    }

    pub(super) fn cycle_access_mode(&mut self, cx: &mut Context<Self>) {
        let next = next_mode(self.access_mode, self.access_ceiling);
        if next == self.access_mode {
            let why = "This profile is read-only (access_mode in config.toml).";
            self.log(why);
            self.offer_mode(AccessMode::Write, why, None, cx);
            return;
        }
        self.set_access_mode(next, cx);
    }

    /// Moves to `mode`, or to the profile's ceiling when that is lower.
    pub(super) fn set_access_mode(&mut self, mode: AccessMode, cx: &mut Context<Self>) {
        let next = limit_mode(mode, self.access_ceiling);
        self.clear_mode_offer();
        self.access_mode = next;
        self.remember_access_mode();
        if self.psql.is_some() {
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
        let generation = self.generation;
        let events = self.events.clone();
        self.catalog_loading = true;
        // On a new connection the databases come first: they are quick to
        // read and give the tree its shape while the schema loads.
        let databases_first =
            self.server_tree.databases_open && self.server_tree.databases.is_none();
        self.server_tree.databases_fresh = databases_first;
        self.env.runtime.spawn(async move {
            if databases_first {
                let infos = catalog::list_database_infos(&meta)
                    .await
                    .map_err(|e| e.to_string());
                let list = ServerList::Databases(infos);
                let _ = events.send(UiEvent::ServerList { generation, list });
            }
            let result = async {
                let objects = catalog::list_objects(&meta).await?;
                let columns = catalog::list_columns(&meta).await?;
                let foreign_keys = catalog::list_foreign_keys(&meta).await?;
                Ok::<_, nexql_desktop_engine::EngineError>((objects, columns, foreign_keys))
            }
            .await
            .map_err(|e| e.to_string());
            let _ = events.send(UiEvent::Catalog { generation, result });
        });
    }

    pub(super) fn on_catalog(&mut self, result: Result<CatalogSnapshot, String>) {
        self.catalog_loading = false;
        // Objects may have changed; opened tables read their parts again,
        // and keep showing the old ones until the new ones arrive.
        let open: Vec<u32> = self.table_tree.open.iter().copied().collect();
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
                    self.expanded_schemas.insert(first);
                }
                *self.schema_index.borrow_mut() = SchemaIndex {
                    objects,
                    columns,
                    foreign_keys,
                };
            }
            Err(err) => self.log(format!("Could not read the schema: {err}")),
        }
    }
}
