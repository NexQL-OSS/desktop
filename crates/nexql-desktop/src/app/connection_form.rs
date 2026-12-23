//! Structured PostgreSQL connection editor (platform presets, URL autofill,
//! host/port/db/user/password, environment & access mode, SSL/TLS, SSH tunnel,
//! query limits, and live Test Connection).

use std::path::Path;
use std::time::Instant;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{AppContext as _, Context, Entity, Window};
use nexql_conn::{ProfileConfig, params_from_url, store_profile_password};
use nexql_hub::interop::{delete_profile_lossless, set_default_profile_lossless};
use nexql_hub::{
    DesktopProfile, ProxyProfile, SharedProfileUpdate, SshProfile,
    load_and_update_profile_lossless, normalize_folder, parse_tags, read_desktop_profile,
};

use super::{NexqlDesktopApp, UiEvent};
use crate::cloud_login::{self, LoginTarget, SignIn};
use crate::profiles::{self, ConnectRequest};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum PlatformPreset {
    #[default]
    Vanilla,
    Neon,
    Supabase,
    Timescale,
    Yugabyte,
    Rds,
    Aurora,
    CloudSql,
    AlloyDb,
    AzureFlexible,
}

impl PlatformPreset {
    pub const ALL: [Self; 10] = [
        Self::Vanilla,
        Self::Neon,
        Self::Supabase,
        Self::Timescale,
        Self::Yugabyte,
        Self::Rds,
        Self::Aurora,
        Self::CloudSql,
        Self::AlloyDb,
        Self::AzureFlexible,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Vanilla => "PostgreSQL",
            Self::Neon => "Neon",
            Self::Supabase => "Supabase",
            Self::Timescale => "TimescaleDB",
            Self::Yugabyte => "YugabyteDB",
            Self::Rds => "AWS RDS",
            Self::Aurora => "AWS Aurora",
            Self::CloudSql => "Cloud SQL",
            Self::AlloyDb => "AlloyDB",
            Self::AzureFlexible => "Azure PG",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Vanilla => "Self-hosted, Docker, or any standard PostgreSQL server.",
            Self::Neon => {
                "Use the direct endpoint (or -pooler with Transaction pooler mode). SSL required."
            }
            Self::Supabase => {
                "Prefer direct connection or session pooler (5432). Use Transaction mode for port 6543."
            }
            Self::Timescale => {
                "Timescale Cloud or self-hosted extension — full PostgreSQL compatibility."
            }
            Self::Yugabyte => "YSQL wire protocol (default port 5433).",
            Self::Rds => "Use the RDS instance endpoint. SSL Mode require.",
            Self::Aurora => "Cluster writer endpoint recommended. SSL Mode require.",
            Self::CloudSql => "Use Cloud SQL Auth Proxy or SSL client certs.",
            Self::AlloyDb => {
                "AlloyDB for PostgreSQL — use instance IP or Auth Proxy. SSL Mode require."
            }
            Self::AzureFlexible => {
                "Flexible Server endpoint from the Azure portal. SSL Mode require."
            }
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::Yugabyte => 5433,
            _ => 5432,
        }
    }

    pub fn default_sslmode(self) -> &'static str {
        match self {
            Self::Vanilla | Self::Yugabyte => "",
            _ => "require",
        }
    }
}

pub(super) const SSL_MODES: &[(&str, &str)] = &[
    ("", "Prefer (default)"),
    ("disable", "Disable"),
    ("allow", "Allow"),
    ("prefer", "Prefer"),
    ("require", "Require"),
    ("verify-ca", "Verify CA"),
    ("verify-full", "Verify Full"),
];

pub(super) const ENVIRONMENTS: &[(&str, &str)] = &[
    ("", "None"),
    ("development", "Development"),
    ("staging", "Staging"),
    ("production", "Production"),
];

pub(super) const ACCESS_MODES: &[(&str, &str)] = &[
    ("read", "Read-only"),
    ("write", "Read / Write"),
    ("admin", "Admin"),
];

pub(super) const POOLER_MODES: &[(&str, &str)] = &[
    ("auto", "Auto"),
    ("session", "Session"),
    ("transaction", "Transaction"),
];

pub(super) const PROXY_KINDS: &[(&str, &str)] = &[("socks5", "SOCKS5"), ("http", "HTTP CONNECT")];

pub(super) struct ConnectionFormState {
    pub open: bool,
    pub editing_profile: Option<String>,
    pub preset: PlatformPreset,
    pub url_paste_input: Entity<InputState>,
    pub name_input: Entity<InputState>,
    /// The folder (`prod/eu`), saved as the shared `folder` key.
    pub group_input: Entity<InputState>,
    /// Comma-separated tags, saved as the shared `tags` key.
    pub tags_input: Entity<InputState>,
    pub host_input: Entity<InputState>,
    pub port_input: Entity<InputState>,
    pub database_input: Entity<InputState>,
    pub username_input: Entity<InputState>,
    pub sign_in: SignIn,
    pub custom_password_command: Option<String>,
    pub password_input: Entity<InputState>,
    pub aws_region_input: Entity<InputState>,
    pub aws_profile_input: Entity<InputState>,
    pub environment: String,
    pub access_mode: String,
    pub pooler_mode: String,
    pub sslmode: String,
    pub sslrootcert_input: Entity<InputState>,
    pub sslcert_input: Entity<InputState>,
    pub sslkey_input: Entity<InputState>,
    pub ssh_enabled: bool,
    pub ssh_host_input: Entity<InputState>,
    pub ssh_port_input: Entity<InputState>,
    pub ssh_user_input: Entity<InputState>,
    pub ssh_key_input: Entity<InputState>,
    pub ssh_jump_input: Entity<InputState>,
    pub proxy_enabled: bool,
    pub proxy_kind: String,
    pub proxy_host_input: Entity<InputState>,
    pub proxy_port_input: Entity<InputState>,
    pub proxy_user_input: Entity<InputState>,
    pub proxy_password_input: Entity<InputState>,
    pub proxy_credential_provider: Option<String>,
    pub proxy_password_file: Option<String>,
    pub max_rows_input: Entity<InputState>,
    pub statement_timeout_input: Entity<InputState>,
    pub ssl_section_open: bool,
    pub ssh_section_open: bool,
    pub proxy_section_open: bool,
    pub limits_section_open: bool,
    pub testing: bool,
    pub saving: bool,
    pub status_message: Option<(bool, String)>,
}

fn text_input(
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut Context<NexqlDesktopApp>,
) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
}

impl ConnectionFormState {
    pub fn new(window: &mut Window, cx: &mut Context<NexqlDesktopApp>) -> Self {
        let url_paste_input = text_input(
            "postgresql://user:password@host:5432/database?sslmode=require",
            window,
            cx,
        );
        let name_input = text_input("e.g. production-db", window, cx);
        let group_input = text_input("Optional, e.g. prod/eu", window, cx);
        let tags_input = text_input("Optional, e.g. prod, billing", window, cx);
        // Folder suggestions follow what is typed.
        cx.subscribe(&group_input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let host_input = text_input("localhost", window, cx);
        let port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("5432")
                .default_value("5432")
        });
        let database_input = text_input("postgres", window, cx);
        let username_input = text_input("postgres", window, cx);
        let password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("•••••••• (stored in keyring)")
                .masked(true)
        });
        let aws_region_input = text_input("Auto from RDS host (e.g. us-east-1)", window, cx);
        let aws_profile_input = text_input("Default AWS CLI profile", window, cx);
        let sslrootcert_input = text_input("/path/to/ca-certificate.crt", window, cx);
        let sslcert_input = text_input("/path/to/client-cert.crt", window, cx);
        let sslkey_input = text_input("/path/to/client-key.key", window, cx);
        let ssh_host_input = text_input("bastion.example.com", window, cx);
        let ssh_port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("22")
                .default_value("22")
        });
        let ssh_user_input = text_input("ubuntu", window, cx);
        let ssh_key_input = text_input("~/.ssh/id_ed25519 (blank = ssh-agent)", window, cx);
        let ssh_jump_input = text_input("Optional [user@]jump-host[:port]", window, cx);
        let proxy_host_input = text_input("proxy.example.com", window, cx);
        let proxy_port_input = text_input("1080 or 8080", window, cx);
        let proxy_user_input = text_input("Optional user name", window, cx);
        let proxy_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("•••••••• (stored in keyring)")
                .masked(true)
        });
        let max_rows_input = text_input("e.g. 5000 (blank = unlimited)", window, cx);
        let statement_timeout_input = text_input("e.g. 30000 ms (blank = none)", window, cx);

        Self {
            open: false,
            editing_profile: None,
            preset: PlatformPreset::Vanilla,
            url_paste_input,
            name_input,
            group_input,
            tags_input,
            host_input,
            port_input,
            database_input,
            username_input,
            sign_in: SignIn::Password,
            custom_password_command: None,
            password_input,
            aws_region_input,
            aws_profile_input,
            environment: String::new(),
            access_mode: "write".to_string(),
            pooler_mode: "auto".to_string(),
            sslmode: String::new(),
            sslrootcert_input,
            sslcert_input,
            sslkey_input,
            ssh_enabled: false,
            ssh_host_input,
            ssh_port_input,
            ssh_user_input,
            ssh_key_input,
            ssh_jump_input,
            proxy_enabled: false,
            proxy_kind: "socks5".to_string(),
            proxy_host_input,
            proxy_port_input,
            proxy_user_input,
            proxy_password_input,
            proxy_credential_provider: None,
            proxy_password_file: None,
            max_rows_input,
            statement_timeout_input,
            ssl_section_open: false,
            ssh_section_open: false,
            proxy_section_open: false,
            limits_section_open: false,
            testing: false,
            saving: false,
            status_message: None,
        }
    }
}

fn non_empty(input: &Entity<InputState>, cx: &gpui_kit::App) -> Option<String> {
    let val = input.read(cx).value().trim().to_string();
    (!val.is_empty()).then_some(val)
}

fn set_input(
    input: &Entity<InputState>,
    val: impl Into<String>,
    window: &mut Window,
    cx: &mut Context<NexqlDesktopApp>,
) {
    let text = val.into();
    input.update(cx, |state, cx| state.set_value(text, window, cx));
}

/// What the last Test of a saved connection found.
#[derive(Debug, Clone)]
pub(super) enum ProfileTest {
    Running,
    Passed(String),
    Failed(String),
}

fn describe_test_error(err: profiles::ConnectError) -> String {
    match err {
        profiles::ConnectError::UnknownHost {
            host,
            port,
            fingerprint,
        } => format!(
            "Untrusted SSH host {host}:{port} ({fingerprint}). Connect from the sidebar once to trust its host key."
        ),
        profiles::ConnectError::KeyPassphrase { key_path, .. } => format!(
            "The SSH key {} is encrypted. Connect from the sidebar once to enter its passphrase.",
            key_path.display()
        ),
        profiles::ConnectError::Failed(msg) => msg,
    }
}

pub(super) struct ParsedConnectionForm {
    pub name: String,
    pub password: Option<String>,
    pub proxy_password: Option<String>,
    pub profile: ProfileConfig,
    pub desktop: DesktopProfile,
}

impl NexqlDesktopApp {
    /// Tests a saved connection without opening it or touching the editor.
    pub(super) fn test_saved_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(profile) = self.config.profiles.get(name).cloned() else {
            return;
        };
        if matches!(self.profile_tests.get(name), Some(ProfileTest::Running)) {
            return;
        }
        let desktop = match read_desktop_profile(&self.env.config_path, name) {
            Ok(desktop) => desktop,
            Err(err) => {
                self.profile_tests
                    .insert(name.to_string(), ProfileTest::Failed(err.to_string()));
                cx.notify();
                return;
            }
        };
        self.profile_tests
            .insert(name.to_string(), ProfileTest::Running);
        let request = ConnectRequest {
            name: name.to_string(),
            profile,
            desktop,
            confirmed_fingerprints: self.confirmed_fingerprints.clone(),
            ssh_passphrase: self.ssh_passphrases.get(name).cloned(),
            database: None,
        };
        let name = name.to_string();
        let events = self.events.clone();
        self.env.runtime.spawn(async move {
            let started = Instant::now();
            let result = match profiles::test_connection(request, None).await {
                Ok(version) => {
                    let short = version.split(" on ").next().unwrap_or(&version).to_string();
                    Ok(format!(
                        "Connected in {} ms — {short}",
                        started.elapsed().as_millis()
                    ))
                }
                Err(err) => Err(describe_test_error(err)),
            };
            let _ = events.send(UiEvent::ProfileTestDone { name, result });
        });
        cx.notify();
    }

    pub(super) fn on_profile_test_done(
        &mut self,
        name: String,
        result: Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        self.profile_tests.insert(
            name,
            match result {
                Ok(msg) => ProfileTest::Passed(msg),
                Err(msg) => ProfileTest::Failed(msg),
            },
        );
        cx.notify();
    }

    pub(super) fn open_new_connection_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.conn_form.open = true;
        self.conn_form.editing_profile = None;
        self.conn_form.preset = PlatformPreset::Vanilla;
        self.conn_form.sign_in = SignIn::Password;
        self.conn_form.custom_password_command = None;
        self.conn_form.environment.clear();
        self.conn_form.access_mode = "write".into();
        self.conn_form.pooler_mode = "auto".into();
        self.conn_form.sslmode.clear();
        self.conn_form.ssh_enabled = false;
        self.conn_form.proxy_enabled = false;
        self.conn_form.proxy_kind = "socks5".into();
        self.conn_form.proxy_credential_provider = None;
        self.conn_form.proxy_password_file = None;
        self.conn_form.ssl_section_open = false;
        self.conn_form.ssh_section_open = false;
        self.conn_form.proxy_section_open = false;
        self.conn_form.limits_section_open = false;
        self.conn_form.testing = false;
        self.conn_form.saving = false;
        self.conn_form.status_message = None;

        for input in [
            &self.conn_form.url_paste_input,
            &self.conn_form.name_input,
            &self.conn_form.group_input,
            &self.conn_form.tags_input,
            &self.conn_form.host_input,
            &self.conn_form.database_input,
            &self.conn_form.username_input,
            &self.conn_form.password_input,
            &self.conn_form.aws_region_input,
            &self.conn_form.aws_profile_input,
            &self.conn_form.sslrootcert_input,
            &self.conn_form.sslcert_input,
            &self.conn_form.sslkey_input,
            &self.conn_form.ssh_host_input,
            &self.conn_form.ssh_user_input,
            &self.conn_form.ssh_key_input,
            &self.conn_form.ssh_jump_input,
            &self.conn_form.proxy_host_input,
            &self.conn_form.proxy_port_input,
            &self.conn_form.proxy_user_input,
            &self.conn_form.proxy_password_input,
            &self.conn_form.max_rows_input,
            &self.conn_form.statement_timeout_input,
        ] {
            set_input(input, "", window, cx);
        }
        set_input(&self.conn_form.port_input, "5432", window, cx);
        set_input(&self.conn_form.ssh_port_input, "22", window, cx);
        cx.notify();
    }

    /// Fills the open dialog from the assistant's request. Only plain
    /// connection details are accepted: never the password, key files,
    /// certificates or tokens, which the person types or picks themselves.
    /// Returns the names of the fields that were filled.
    pub(super) fn prefill_connection_form(
        &mut self,
        args: &serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<&'static str> {
        let text = |key: &str| -> Option<String> {
            match args.get(key)? {
                serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
                serde_json::Value::Number(n) => Some(n.to_string()),
                _ => None,
            }
        };
        let mut filled = Vec::new();
        if let Some(platform) = text("platform") {
            let wanted = platform.to_ascii_lowercase();
            if let Some(preset) = PlatformPreset::ALL.into_iter().find(|p| {
                p.label().to_ascii_lowercase() == wanted
                    || format!("{p:?}").to_ascii_lowercase() == wanted
            }) {
                self.apply_platform_preset(preset, window, cx);
                filled.push("platform");
            }
        }
        for (key, input) in [
            ("name", self.conn_form.name_input.clone()),
            ("group", self.conn_form.group_input.clone()),
            ("folder", self.conn_form.group_input.clone()),
            ("tags", self.conn_form.tags_input.clone()),
            ("host", self.conn_form.host_input.clone()),
            ("port", self.conn_form.port_input.clone()),
            ("database", self.conn_form.database_input.clone()),
            ("user", self.conn_form.username_input.clone()),
            ("ssh_host", self.conn_form.ssh_host_input.clone()),
            ("ssh_port", self.conn_form.ssh_port_input.clone()),
            ("ssh_user", self.conn_form.ssh_user_input.clone()),
            ("ssh_jump", self.conn_form.ssh_jump_input.clone()),
        ] {
            if let Some(value) = text(key) {
                set_input(&input, value, window, cx);
                filled.push(match key {
                    "name" => "name",
                    "group" => "group",
                    "folder" => "folder",
                    "tags" => "tags",
                    "host" => "host",
                    "port" => "port",
                    "database" => "database",
                    "user" => "user",
                    "ssh_host" => "ssh_host",
                    "ssh_port" => "ssh_port",
                    "ssh_user" => "ssh_user",
                    _ => "ssh_jump",
                });
            }
        }
        if let Some(env) = text("environment")
            && let Some((value, _)) = ENVIRONMENTS
                .iter()
                .find(|(v, label)| !v.is_empty() && (*v == env || label.eq_ignore_ascii_case(&env)))
        {
            self.conn_form.environment = (*value).to_string();
            filled.push("environment");
        }
        // The assistant can ask for read-only or read / write. Admin is the
        // person's choice.
        if let Some(mode) = text("access_mode").map(|m| m.to_ascii_lowercase())
            && (mode == "read" || mode == "write")
        {
            self.conn_form.access_mode = mode;
            filled.push("access_mode");
        }
        if let Some(mode) = text("sslmode")
            && SSL_MODES.iter().any(|(v, _)| !v.is_empty() && *v == mode)
        {
            self.conn_form.sslmode = mode;
            self.conn_form.ssl_section_open = true;
            filled.push("sslmode");
        }
        if let Some(enabled) = args.get("ssh_enabled").and_then(|v| v.as_bool()) {
            self.conn_form.ssh_enabled = enabled;
            self.conn_form.ssh_section_open = enabled;
            filled.push("ssh_enabled");
        }
        cx.notify();
        filled
    }

    pub(super) fn open_connection_editor_for(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.config.profiles.get(name).cloned() else {
            self.settings_note = format!("Profile \"{name}\" was not found.");
            cx.notify();
            return;
        };
        let desktop = read_desktop_profile(&self.env.config_path, name).unwrap_or_default();
        let url_parsed = profile.url.as_deref().and_then(|u| params_from_url(u).ok());

        let host = profile
            .host
            .clone()
            .or_else(|| url_parsed.as_ref().and_then(|p| p.host.clone()))
            .unwrap_or_default();
        let port = profile
            .port
            .or_else(|| url_parsed.as_ref().and_then(|p| p.port))
            .unwrap_or(5432);
        let dbname = profile
            .dbname
            .clone()
            .or_else(|| url_parsed.as_ref().and_then(|p| p.dbname.clone()))
            .unwrap_or_default();
        let user = profile
            .user
            .clone()
            .or_else(|| url_parsed.as_ref().and_then(|p| p.user.clone()))
            .unwrap_or_default();
        let sslmode = profile
            .sslmode
            .clone()
            .or_else(|| url_parsed.as_ref().and_then(|p| p.sslmode.clone()))
            .unwrap_or_default();

        self.conn_form.open = true;
        self.conn_form.editing_profile = Some(name.to_string());
        self.conn_form.preset = PlatformPreset::Vanilla;
        self.conn_form.environment = desktop.environment.clone().unwrap_or_default();
        self.conn_form.access_mode = profile
            .access_mode
            .as_deref()
            .unwrap_or("write")
            .to_ascii_lowercase();
        self.conn_form.pooler_mode = desktop
            .pooler_mode
            .clone()
            .unwrap_or_else(|| "auto".to_string());
        self.conn_form.sslmode = sslmode.clone();
        self.conn_form.testing = false;
        self.conn_form.saving = false;
        self.conn_form.status_message = None;

        let detected = cloud_login::detect(profile.password_command.as_deref(), &host, port, &user);
        self.conn_form.sign_in = detected.sign_in;
        self.conn_form.custom_password_command = (detected.sign_in == SignIn::Custom)
            .then(|| profile.password_command.clone())
            .flatten();

        set_input(&self.conn_form.url_paste_input, "", window, cx);
        set_input(&self.conn_form.name_input, name, window, cx);
        set_input(
            &self.conn_form.group_input,
            profile
                .folder
                .clone()
                .or_else(|| desktop.group.clone())
                .unwrap_or_default(),
            window,
            cx,
        );
        set_input(
            &self.conn_form.tags_input,
            profile.tags.join(", "),
            window,
            cx,
        );
        set_input(&self.conn_form.host_input, host, window, cx);
        set_input(&self.conn_form.port_input, port.to_string(), window, cx);
        set_input(&self.conn_form.database_input, dbname, window, cx);
        set_input(&self.conn_form.username_input, user, window, cx);
        set_input(&self.conn_form.password_input, "", window, cx);
        set_input(
            &self.conn_form.aws_region_input,
            detected.region.unwrap_or_default(),
            window,
            cx,
        );
        set_input(
            &self.conn_form.aws_profile_input,
            detected.aws_profile.unwrap_or_default(),
            window,
            cx,
        );
        set_input(
            &self.conn_form.sslrootcert_input,
            profile.sslrootcert.clone().unwrap_or_default(),
            window,
            cx,
        );
        set_input(
            &self.conn_form.sslcert_input,
            profile.sslcert.clone().unwrap_or_default(),
            window,
            cx,
        );
        set_input(
            &self.conn_form.sslkey_input,
            profile.sslkey.clone().unwrap_or_default(),
            window,
            cx,
        );
        self.conn_form.ssl_section_open = !sslmode.is_empty()
            || profile.sslrootcert.is_some()
            || profile.sslcert.is_some()
            || profile.sslkey.is_some();

        if let Some(ssh) = desktop.ssh {
            self.conn_form.ssh_enabled = true;
            self.conn_form.ssh_section_open = true;
            set_input(&self.conn_form.ssh_host_input, ssh.host, window, cx);
            set_input(
                &self.conn_form.ssh_port_input,
                ssh.port.unwrap_or(22).to_string(),
                window,
                cx,
            );
            set_input(
                &self.conn_form.ssh_user_input,
                ssh.user.unwrap_or_default(),
                window,
                cx,
            );
            set_input(
                &self.conn_form.ssh_key_input,
                ssh.identity_file.unwrap_or_default(),
                window,
                cx,
            );
            set_input(
                &self.conn_form.ssh_jump_input,
                ssh.jump.unwrap_or_default(),
                window,
                cx,
            );
        } else {
            self.conn_form.ssh_enabled = false;
            self.conn_form.ssh_section_open = false;
            set_input(&self.conn_form.ssh_host_input, "", window, cx);
            set_input(&self.conn_form.ssh_port_input, "22", window, cx);
            set_input(&self.conn_form.ssh_user_input, "", window, cx);
            set_input(&self.conn_form.ssh_key_input, "", window, cx);
            set_input(&self.conn_form.ssh_jump_input, "", window, cx);
        }

        if let Some(proxy) = desktop.proxy {
            self.conn_form.proxy_enabled = true;
            self.conn_form.proxy_section_open = true;
            self.conn_form.proxy_kind = proxy.kind;
            self.conn_form.proxy_credential_provider = proxy.credential_provider;
            self.conn_form.proxy_password_file = proxy.password_file;
            set_input(&self.conn_form.proxy_host_input, proxy.host, window, cx);
            set_input(
                &self.conn_form.proxy_port_input,
                proxy.port.map(|p| p.to_string()).unwrap_or_default(),
                window,
                cx,
            );
            set_input(
                &self.conn_form.proxy_user_input,
                proxy.user.unwrap_or_default(),
                window,
                cx,
            );
            set_input(&self.conn_form.proxy_password_input, "", window, cx);
        } else {
            self.conn_form.proxy_enabled = false;
            self.conn_form.proxy_section_open = false;
            self.conn_form.proxy_kind = "socks5".into();
            self.conn_form.proxy_credential_provider = None;
            self.conn_form.proxy_password_file = None;
            set_input(&self.conn_form.proxy_host_input, "", window, cx);
            set_input(&self.conn_form.proxy_port_input, "", window, cx);
            set_input(&self.conn_form.proxy_user_input, "", window, cx);
            set_input(&self.conn_form.proxy_password_input, "", window, cx);
        }

        set_input(
            &self.conn_form.max_rows_input,
            profile.max_rows.map(|v| v.to_string()).unwrap_or_default(),
            window,
            cx,
        );
        set_input(
            &self.conn_form.statement_timeout_input,
            profile
                .statement_timeout_ms
                .map(|v| v.to_string())
                .unwrap_or_default(),
            window,
            cx,
        );
        self.conn_form.limits_section_open =
            profile.max_rows.is_some() || profile.statement_timeout_ms.is_some();
        cx.notify();
    }

    pub(super) fn apply_platform_preset(
        &mut self,
        preset: PlatformPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.conn_form.preset = preset;
        set_input(
            &self.conn_form.port_input,
            preset.default_port().to_string(),
            window,
            cx,
        );
        self.conn_form.sslmode = preset.default_sslmode().to_string();
        if !self.conn_form.sslmode.is_empty() {
            self.conn_form.ssl_section_open = true;
        }
        cx.notify();
    }

    pub(super) fn apply_url_to_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self
            .conn_form
            .url_paste_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if raw.is_empty() {
            self.conn_form.status_message = Some((
                true,
                "Paste a postgres:// or postgresql:// URL first.".into(),
            ));
            cx.notify();
            return;
        }
        match params_from_url(&raw) {
            Ok(params) => {
                if let Some(host) = &params.host {
                    set_input(&self.conn_form.host_input, host.clone(), window, cx);
                }
                if let Some(port) = params.port {
                    set_input(&self.conn_form.port_input, port.to_string(), window, cx);
                }
                if let Some(db) = &params.dbname {
                    set_input(&self.conn_form.database_input, db.clone(), window, cx);
                }
                if let Some(user) = &params.user {
                    set_input(&self.conn_form.username_input, user.clone(), window, cx);
                }
                if let Some(pw) = &params.password {
                    self.conn_form.sign_in = SignIn::Password;
                    set_input(&self.conn_form.password_input, pw.clone(), window, cx);
                }
                if let Some(ssl) = &params.sslmode {
                    self.conn_form.sslmode = ssl.clone();
                    self.conn_form.ssl_section_open = true;
                }
                if self.conn_form.editing_profile.is_none()
                    && non_empty(&self.conn_form.name_input, cx).is_none()
                {
                    let suggested = params
                        .dbname
                        .clone()
                        .or_else(|| params.host.clone())
                        .unwrap_or_else(|| "postgres".into());
                    set_input(&self.conn_form.name_input, suggested, window, cx);
                }
                self.conn_form.status_message = Some((
                    false,
                    "Parsed URL into fields below. Review and Test or Save.".into(),
                ));
            }
            Err(err) => {
                self.conn_form.status_message = Some((true, format!("Invalid URL: {err}")));
            }
        }
        cx.notify();
    }

    pub(super) fn build_profile_from_form(
        &self,
        cx: &gpui_kit::App,
    ) -> Result<ParsedConnectionForm, String> {
        let name = if let Some(ref existing) = self.conn_form.editing_profile {
            existing.clone()
        } else {
            non_empty(&self.conn_form.name_input, cx)
                .ok_or_else(|| "Connection Name is required.".to_string())?
        };
        let host = non_empty(&self.conn_form.host_input, cx)
            .ok_or_else(|| "Host is required.".to_string())?;
        let port_raw = non_empty(&self.conn_form.port_input, cx).unwrap_or_else(|| "5432".into());
        let port: u16 = port_raw
            .parse()
            .map_err(|_| format!("Port \"{port_raw}\" must be a number between 1 and 65535."))?;
        if port == 0 {
            return Err("Port must be greater than 0.".into());
        }

        let dbname = non_empty(&self.conn_form.database_input, cx);
        let user = non_empty(&self.conn_form.username_input, cx);
        let aws_region = non_empty(&self.conn_form.aws_region_input, cx);
        let aws_profile = non_empty(&self.conn_form.aws_profile_input, cx);

        if self.conn_form.sign_in.is_cloud() && !cloud_login::is_tls(&self.conn_form.sslmode) {
            return Err(cloud_login::tls_needed(self.conn_form.sign_in));
        }

        let existing = self.config.profiles.get(&name);
        let (password, password_command) = match self.conn_form.sign_in {
            SignIn::Password => (non_empty(&self.conn_form.password_input, cx), None),
            SignIn::Custom => (
                None,
                self.conn_form
                    .custom_password_command
                    .clone()
                    .or_else(|| existing.and_then(|p| p.password_command.clone())),
            ),
            cloud => {
                let cmd = cloud_login::command(
                    cloud,
                    LoginTarget {
                        host: &host,
                        port,
                        user: user.as_deref().unwrap_or_default(),
                        region: aws_region.as_deref(),
                        aws_profile: aws_profile.as_deref(),
                    },
                )?;
                (None, cmd)
            }
        };

        let sslmode = (!self.conn_form.sslmode.trim().is_empty())
            .then(|| self.conn_form.sslmode.trim().to_string());
        let sslrootcert = non_empty(&self.conn_form.sslrootcert_input, cx);
        let sslcert = non_empty(&self.conn_form.sslcert_input, cx);
        let sslkey = non_empty(&self.conn_form.sslkey_input, cx);
        if sslcert.is_some() != sslkey.is_some() {
            return Err("Both Client Cert and Client Key paths must be provided together.".into());
        }

        let ssh = if self.conn_form.ssh_enabled {
            let ssh_host = non_empty(&self.conn_form.ssh_host_input, cx)
                .ok_or_else(|| "SSH Host is required when SSH Tunnel is enabled.".to_string())?;
            let ssh_port = match non_empty(&self.conn_form.ssh_port_input, cx) {
                Some(p) => Some(
                    p.parse::<u16>()
                        .map_err(|_| format!("SSH Port \"{p}\" is invalid."))?,
                ),
                None => Some(22),
            };
            Some(SshProfile {
                host: ssh_host,
                port: ssh_port,
                user: non_empty(&self.conn_form.ssh_user_input, cx),
                identity_file: non_empty(&self.conn_form.ssh_key_input, cx),
                jump: non_empty(&self.conn_form.ssh_jump_input, cx),
            })
        } else {
            None
        };

        let (proxy, proxy_password) = if self.conn_form.proxy_enabled {
            let proxy_host = non_empty(&self.conn_form.proxy_host_input, cx)
                .ok_or_else(|| "Proxy Host is required when Proxy is enabled.".to_string())?;
            if proxy_host
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
            {
                return Err("Proxy Host cannot contain spaces or control characters.".into());
            }
            let proxy_port = match non_empty(&self.conn_form.proxy_port_input, cx) {
                Some(p) => {
                    let port: u16 = p.parse().map_err(|_| {
                        format!("Proxy Port \"{p}\" must be a number between 1 and 65535.")
                    })?;
                    if port == 0 {
                        return Err("Proxy Port must be greater than 0.".into());
                    }
                    Some(port)
                }
                None => None,
            };
            let proxy_kind = if self.conn_form.proxy_kind == "http" {
                "http".to_string()
            } else {
                "socks5".to_string()
            };
            let proxy_user = non_empty(&self.conn_form.proxy_user_input, cx);
            let proxy_password = non_empty(&self.conn_form.proxy_password_input, cx);
            if proxy_user.is_none() && proxy_password.is_some() {
                return Err("Proxy User is required when a Proxy Password is set.".into());
            }
            if proxy_kind == "http" && proxy_user.as_deref().is_some_and(|u| u.contains(':')) {
                return Err("HTTP Proxy User cannot contain a colon.".into());
            }
            let (credential_provider, password_file) = if proxy_user.is_some() {
                (
                    self.conn_form.proxy_credential_provider.clone(),
                    self.conn_form.proxy_password_file.clone(),
                )
            } else {
                (None, None)
            };
            (
                Some(ProxyProfile {
                    kind: proxy_kind,
                    host: proxy_host,
                    port: proxy_port,
                    user: proxy_user,
                    credential_provider,
                    password_file,
                }),
                proxy_password,
            )
        } else {
            (None, None)
        };

        let max_rows = match non_empty(&self.conn_form.max_rows_input, cx) {
            Some(raw) => Some(
                raw.parse::<u32>()
                    .map_err(|_| format!("Max Rows \"{raw}\" must be a positive integer."))?,
            ),
            None => None,
        };
        let statement_timeout_ms = match non_empty(&self.conn_form.statement_timeout_input, cx) {
            Some(raw) => Some(
                raw.parse::<u32>()
                    .map_err(|_| format!("Statement Timeout \"{raw}\" must be milliseconds."))?,
            ),
            None => None,
        };

        let profile = ProfileConfig {
            url: None,
            host: Some(host),
            port: Some(port),
            dbname,
            user,
            password: None,
            password_command,
            password_file: existing.and_then(|p| p.password_file.clone()),
            credential_provider: existing.and_then(|p| p.credential_provider.clone()),
            sslmode,
            sslcert,
            sslkey,
            sslrootcert,
            access_mode: Some(self.conn_form.access_mode.clone()),
            max_rows,
            statement_timeout_ms,
            folder: normalize_folder(self.conn_form.group_input.read(cx).value().as_ref()),
            tags: parse_tags(self.conn_form.tags_input.read(cx).value().as_ref()),
            ..Default::default()
        };
        let desktop = DesktopProfile {
            pooler_mode: (self.conn_form.pooler_mode != "auto")
                .then(|| self.conn_form.pooler_mode.clone()),
            ssh,
            proxy,
            group: None,
            environment: (!self.conn_form.environment.is_empty())
                .then(|| self.conn_form.environment.clone()),
        };
        Ok(ParsedConnectionForm {
            name,
            password,
            proxy_password,
            profile,
            desktop,
        })
    }

    pub(super) fn save_connection_form(&mut self, cx: &mut Context<Self>) {
        let parsed = match self.build_profile_from_form(cx) {
            Ok(p) => p,
            Err(why) => {
                self.conn_form.status_message = Some((true, why));
                cx.notify();
                return;
            }
        };
        let is_new = self.conn_form.editing_profile.is_none();
        if is_new && self.config.profiles.contains_key(&parsed.name) {
            self.conn_form.status_message = Some((
                true,
                format!("A connection named \"{}\" already exists.", parsed.name),
            ));
            cx.notify();
            return;
        }
        // Saving reconnects, which would drop what its connections hold.
        if let Some(name) = self.conn_form.editing_profile.clone()
            && self.refuse_close(|ws| ws.profile.as_ref() == Some(&name), cx)
        {
            self.conn_form.status_message = Some((
                true,
                "This connection has unfinished work; see the Messages tab.".into(),
            ));
            return;
        }
        self.conn_form.saving = true;
        self.conn_form.status_message = Some((false, "Saving connection…".into()));

        let config_path = self.env.config_path.clone();
        let events = self.events.clone();
        self.env.runtime.spawn_blocking(move || {
            let res = save_profile_to_disk(&config_path, parsed).map(|name| (name, is_new));
            let _ = events.send(UiEvent::ConnectionSaved(res));
        });
        cx.notify();
    }

    pub(super) fn on_connection_saved(
        &mut self,
        result: Result<(String, bool), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.conn_form.saving = false;
        self.reload_profiles();
        match result {
            Ok((name, is_new)) => {
                self.profile_tests.remove(&name);
                self.conn_form.open = false;
                self.conn_form.editing_profile = None;
                self.conn_form.status_message = None;
                set_input(&self.conn_form.password_input, "", window, cx);
                set_input(&self.conn_form.proxy_password_input, "", window, cx);
                self.settings_note = if is_new {
                    format!("Added \"{name}\".")
                } else {
                    format!("Updated \"{name}\".")
                };
                self.finish_onboarding();
                self.sidebar_open = true;
                self.publish(super::windows::Change::Profiles(Some(name.clone())));
                // Its server or credentials may have changed.
                self.mark_profile_changed(&name);
                let held = self
                    .workspaces()
                    .any(|ws| ws.profile.as_ref() == Some(&name) && ws.unsaved().is_some());
                if held {
                    // Work begun while it was being saved is not thrown away.
                    self.close_parked(|ws| ws.stale && ws.idle());
                    self.reconnect_stale(cx);
                    self.warn(
                        format!(
                            "\"{name}\" was saved. A connection with unfinished work keeps the old settings until it is done."
                        ),
                        cx,
                    );
                } else {
                    self.close_profile(&name, cx);
                    self.connect_profile(&name, window, cx);
                }
            }
            Err(why) => {
                self.conn_form.status_message = Some((true, why));
            }
        }
        cx.notify();
    }

    pub(super) fn test_connection_form(&mut self, cx: &mut Context<Self>) {
        let mut parsed = match self.build_profile_from_form(cx) {
            Ok(p) => p,
            Err(why) => {
                self.conn_form.status_message = Some((true, why));
                cx.notify();
                return;
            }
        };
        if let Some(pw) = parsed.password.take() {
            parsed.profile.password = Some(pw);
        }
        self.conn_form.testing = true;
        self.conn_form.status_message = Some((false, "Testing connection…".into()));

        let proxy_password = parsed.proxy_password.take();
        let request = ConnectRequest {
            name: parsed.name,
            profile: parsed.profile,
            desktop: parsed.desktop,
            confirmed_fingerprints: self.confirmed_fingerprints.clone(),
            ssh_passphrase: None,
            database: None,
        };
        let events = self.events.clone();
        self.env.runtime.spawn(async move {
            let started = Instant::now();
            let res = match profiles::test_connection(request, proxy_password).await {
                Ok(version) => {
                    let ms = started.elapsed().as_millis();
                    let short = version.split(" on ").next().unwrap_or(&version);
                    Ok(format!("Connected in {ms} ms — {short}"))
                }
                Err(err) => Err(describe_test_error(err)),
            };
            let _ = events.send(UiEvent::ConnectionTestDone(res));
        });
        cx.notify();
    }

    pub(super) fn on_connection_test_done(&mut self, result: Result<String, String>) {
        self.conn_form.testing = false;
        self.conn_form.status_message = Some(match result {
            Ok(msg) => (false, msg),
            Err(err) => (true, err),
        });
    }

    /// False when its connections hold work that would be lost.
    pub(super) fn delete_connection_profile(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        if self.refuse_close(|ws| ws.profile.as_deref() == Some(name), cx) {
            return false;
        }
        self.close_profile(name, cx);
        if self.ws.profile.as_deref() == Some(name) {
            self.ws.profile = None;
            self.ws.database_override = None;
            self.workspace_dirty = true;
        }
        if self.conn_form.editing_profile.as_deref() == Some(name) {
            self.conn_form.open = false;
            self.conn_form.editing_profile = None;
        }
        match delete_profile_lossless(&self.env.config_path, name) {
            Ok(true) => {
                // Best effort: the password may never have been stored.
                if let Ok(entry) = keyring::Entry::new("nexql-mcp", name) {
                    let _ = entry.delete_credential();
                }
                if let Ok(entry) =
                    keyring::Entry::new("nexql-mcp", &profiles::proxy_secret_name(name))
                {
                    let _ = entry.delete_credential();
                }
                self.reload_profiles();
                self.publish(super::windows::Change::Profiles(Some(name.to_string())));
                self.profile_tests.remove(name);
                if let Err(why) = crate::access_memory::forget(&self.env.state_store, name) {
                    self.log(format!("Could not forget the access mode: {why}"));
                }
                if let Err(why) = crate::connection_marks::forget(&self.env.state_store, name) {
                    self.log(format!("Could not forget what \"{name}\" was told: {why}"));
                }
                self.settings_note = format!("Deleted connection \"{name}\".");
            }
            Ok(false) => {
                self.settings_note = format!("Connection \"{name}\" was not found.");
            }
            Err(err) => {
                self.settings_note = format!("Could not delete \"{name}\": {err}");
            }
        }
        cx.notify();
        true
    }

    pub(super) fn set_default_connection_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        let saved = set_default_profile_lossless(&self.env.config_path, Some(name));
        if saved.is_ok() {
            self.publish(super::windows::Change::Profiles(None));
        }
        match saved {
            Ok(()) => {
                self.reload_profiles();
                self.settings_note = format!("\"{name}\" is now the default connection.");
            }
            Err(err) => {
                self.settings_note = format!("Could not set default: {err}");
            }
        }
        cx.notify();
    }
}

pub(super) fn save_profile_to_disk(
    config_path: &Path,
    parsed: ParsedConnectionForm,
) -> Result<String, String> {
    let stored = match parsed.password.filter(|p| !p.is_empty()) {
        Some(pw) => Some(
            store_profile_password(&parsed.name, &pw)
                .map_err(|e| format!("Could not store password securely: {e}"))?,
        ),
        None => None,
    };

    let mut proxy = parsed.desktop.proxy;
    if let (Some(proxy), Some(pw)) = (
        proxy.as_mut(),
        parsed.proxy_password.filter(|p| !p.is_empty()),
    ) {
        let stored_proxy = store_profile_password(&profiles::proxy_secret_name(&parsed.name), &pw)
            .map_err(|e| format!("Could not store proxy password securely: {e}"))?;
        proxy.credential_provider = Some(stored_proxy.provider);
        proxy.password_file = stored_proxy.password_file;
    }

    // `desktop.group` is where Desktop 0.2.1 kept the folder.
    let folder = parsed
        .profile
        .folder
        .clone()
        .or_else(|| parsed.desktop.group.as_deref().and_then(normalize_folder));
    let update = SharedProfileUpdate {
        host: parsed.profile.host,
        port: parsed.profile.port,
        dbname: parsed.profile.dbname,
        user: parsed.profile.user,
        access_mode: parsed.profile.access_mode,
        sslmode: parsed.profile.sslmode.clone(),
        sslcert: parsed.profile.sslcert.clone(),
        sslkey: parsed.profile.sslkey.clone(),
        sslrootcert: parsed.profile.sslrootcert.clone(),
        max_rows: parsed.profile.max_rows,
        statement_timeout_ms: parsed.profile.statement_timeout_ms,
        desktop_pooler_mode: parsed.desktop.pooler_mode.clone(),
        desktop_ssh: parsed.desktop.ssh.clone(),
        desktop_proxy: proxy.clone(),
        desktop_group: None,
        desktop_environment: parsed.desktop.environment.clone(),
        credential_provider: stored.as_ref().map(|s| s.provider.clone()),
        password_file: stored.and_then(|s| s.password_file),
        password_command: parsed.profile.password_command.clone(),
        clear_password_command: parsed.profile.password_command.is_none(),
        clear_url: true,
        clear_access_mode: false,
        clear_sslmode: parsed.profile.sslmode.is_none(),
        clear_ssl_certs: parsed.profile.sslcert.is_none() && parsed.profile.sslrootcert.is_none(),
        clear_limits: parsed.profile.max_rows.is_none()
            && parsed.profile.statement_timeout_ms.is_none(),
        clear_desktop_pooler_mode: parsed.desktop.pooler_mode.is_none(),
        clear_desktop_ssh: parsed.desktop.ssh.is_none(),
        clear_desktop_proxy: proxy.is_none(),
        clear_desktop_group: false,
        clear_desktop_environment: parsed.desktop.environment.is_none(),
        clear_folder: folder.is_none(),
        folder,
        tags: Some(parsed.profile.tags.clone()),
    };

    load_and_update_profile_lossless(config_path, &parsed.name, &update)
        .map_err(|e| e.to_string())?;
    Ok(parsed.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_profile_writes_shared_folder_and_tags() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let form = |folder: Option<&str>, tags: Vec<String>| ParsedConnectionForm {
            name: "eu".into(),
            password: None,
            proxy_password: None,
            profile: ProfileConfig {
                host: Some("eu.internal".into()),
                port: Some(5432),
                folder: folder.map(str::to_string),
                tags,
                ..Default::default()
            },
            desktop: DesktopProfile::default(),
        };
        save_profile_to_disk(
            &config_path,
            form(Some("prod/eu"), vec!["prod".into(), "billing".into()]),
        )
        .unwrap();
        let (cfg, _) = nexql_conn::load_path_migrated(&config_path).unwrap();
        assert_eq!(cfg.profiles["eu"].folder.as_deref(), Some("prod/eu"));
        assert_eq!(cfg.profiles["eu"].tags, vec!["prod", "billing"]);
        let desktop = read_desktop_profile(&config_path, "eu").unwrap();
        assert_eq!(desktop.group.as_deref(), Some("prod/eu"));

        save_profile_to_disk(&config_path, form(None, Vec::new())).unwrap();
        let raw = std::fs::read_to_string(&config_path).unwrap();
        assert!(!raw.contains("folder") && !raw.contains("tags") && !raw.contains("group"));
    }

    #[test]
    fn save_profile_round_trips_proxy_and_cloud_password_command() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");

        let proxy = ProxyProfile {
            kind: "socks5".into(),
            host: "proxy.corp".into(),
            port: Some(1080),
            user: Some("alice".into()),
            credential_provider: None,
            password_file: None,
        };
        let cmd = "gcloud sql generate-login-token".to_string();
        let mut form = ParsedConnectionForm {
            name: "cloud_db".into(),
            password: None,
            proxy_password: Some("proxy-secret-never-in-toml".into()),
            profile: ProfileConfig {
                host: Some("db.cloud.internal".into()),
                port: Some(5432),
                dbname: Some("app".into()),
                user: Some("alice@example.com".into()),
                sslmode: Some("require".into()),
                password_command: Some(cmd.clone()),
                access_mode: Some("read".into()),
                ..Default::default()
            },
            desktop: DesktopProfile {
                proxy: Some(proxy),
                ..Default::default()
            },
        };
        save_profile_to_disk(&config_path, form).unwrap();

        let raw = std::fs::read_to_string(&config_path).unwrap();
        assert!(!raw.contains("proxy-secret-never-in-toml"));
        let desktop = read_desktop_profile(&config_path, "cloud_db").unwrap();
        let saved_proxy = desktop.proxy.unwrap();
        assert_eq!(saved_proxy.kind, "socks5");
        assert_eq!(saved_proxy.host, "proxy.corp");
        assert_eq!(saved_proxy.port, Some(1080));
        assert_eq!(saved_proxy.user.as_deref(), Some("alice"));
        assert!(saved_proxy.credential_provider.is_some());

        let (cfg, _) = nexql_conn::load_path_migrated(&config_path).unwrap();
        assert_eq!(
            cfg.profiles["cloud_db"].password_command.as_deref(),
            Some(cmd.as_str())
        );

        // Switching back to Password and turning off Proxy clears both fields.
        form = ParsedConnectionForm {
            name: "cloud_db".into(),
            password: None,
            proxy_password: None,
            profile: ProfileConfig {
                host: Some("db.cloud.internal".into()),
                port: Some(5432),
                dbname: Some("app".into()),
                user: Some("alice@example.com".into()),
                sslmode: Some("require".into()),
                password_command: None,
                access_mode: Some("read".into()),
                ..Default::default()
            },
            desktop: DesktopProfile::default(),
        };
        save_profile_to_disk(&config_path, form).unwrap();
        assert_eq!(
            read_desktop_profile(&config_path, "cloud_db")
                .unwrap()
                .proxy,
            None
        );
        let (cfg, _) = nexql_conn::load_path_migrated(&config_path).unwrap();
        assert_eq!(cfg.profiles["cloud_db"].password_command, None);
    }
}
