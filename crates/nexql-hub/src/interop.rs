use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use toml_edit::{DocumentMut, Item, Table, value};

use crate::error::HubError;

/// Non-secret connection fields editable through the shared `.nexql/config.toml` contract.
#[derive(Debug, Clone, Default)]
pub struct SharedProfileUpdate {
    pub host: Option<String>,
    pub port: Option<u16>,
    pub dbname: Option<String>,
    pub user: Option<String>,
    pub access_mode: Option<String>,
    pub sslmode: Option<String>,
    pub sslcert: Option<String>,
    pub sslkey: Option<String>,
    pub sslrootcert: Option<String>,
    pub max_rows: Option<u32>,
    pub statement_timeout_ms: Option<u32>,
    pub desktop_pooler_mode: Option<String>,
    pub desktop_ssh: Option<SshProfile>,
    pub desktop_proxy: Option<ProxyProfile>,
    pub desktop_group: Option<String>,
    pub desktop_environment: Option<String>,
    /// Where the password was stored (never the password itself).
    pub credential_provider: Option<String>,
    pub password_file: Option<String>,
    /// A command that prints the password, such as a cloud login token.
    pub password_command: Option<String>,
    pub clear_password_command: bool,
    pub clear_url: bool,
    pub clear_access_mode: bool,
    pub clear_sslmode: bool,
    pub clear_ssl_certs: bool,
    pub clear_limits: bool,
    pub clear_desktop_pooler_mode: bool,
    pub clear_desktop_ssh: bool,
    pub clear_desktop_proxy: bool,
    pub clear_desktop_group: bool,
    pub clear_desktop_environment: bool,
    /// `[profiles.<name>] folder`, shared with nexql-mcp and the extension: a
    /// slash-separated path such as `prod/eu`. Also mirrored to
    /// `desktop.group`, which NexQL Desktop 0.2.1 and older read instead.
    pub folder: Option<String>,
    /// Removes `folder` and the `desktop.group` mirror.
    pub clear_folder: bool,
    /// `[profiles.<name>] tags`. `Some(empty)` removes the key.
    pub tags: Option<Vec<String>>,
}

/// A folder path as stored: segments trimmed, empty ones dropped, joined by
/// `/`. `None` when nothing is left.
pub fn normalize_folder(raw: &str) -> Option<String> {
    let path = raw
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/");
    (!path.is_empty()).then_some(path)
}

/// Tags from comma-separated text: trimmed, a leading `#` dropped, inner
/// spaces turned into `-` (so `tag:` filters can name them), duplicates
/// dropped regardless of case. Order is kept.
pub fn parse_tags(raw: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for part in raw.split(',') {
        let tag = part
            .trim()
            .trim_start_matches('#')
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-");
        if !tag.is_empty() && !tags.iter().any(|t| t.eq_ignore_ascii_case(&tag)) {
            tags.push(tag);
        }
    }
    tags
}

/// nexql-mcp's tunnel settings, kept in the profile itself.
const SHARED_SSH_KEYS: [&str; 5] = [
    "ssh_host",
    "ssh_port",
    "ssh_user",
    "ssh_key",
    "ssh_known_hosts",
];

/// `[profiles.<name>.desktop.ssh]`: how to reach the database through SSH.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshProfile {
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    /// Private key path. Without it the running `ssh-agent` is used.
    pub identity_file: Option<String>,
    /// Bastion in `[user@]host[:port]` form.
    pub jump: Option<String>,
}

/// `[profiles.<name>.desktop.proxy]`: the proxy that leads to the database, or
/// to the SSH server when there is one too.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyProfile {
    /// `socks5` or `http`.
    pub kind: String,
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    /// Where the proxy password was stored (never the password itself). `None`
    /// when the proxy has no password.
    pub credential_provider: Option<String>,
    pub password_file: Option<String>,
}

/// The `[profiles.<name>.desktop]` table, which only this app reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesktopProfile {
    pub pooler_mode: Option<String>,
    pub ssh: Option<SshProfile>,
    pub proxy: Option<ProxyProfile>,
    pub group: Option<String>,
    pub environment: Option<String>,
}

/// Reads the desktop-only settings of one profile. Missing file, profile or
/// table all yield the default.
pub fn read_desktop_profile(
    config_path: impl AsRef<Path>,
    profile_name: &str,
) -> Result<DesktopProfile, HubError> {
    let config_path = config_path.as_ref();
    if !config_path.exists() {
        return Ok(DesktopProfile::default());
    }
    let doc = fs::read_to_string(config_path)?.parse::<DocumentMut>()?;
    let Some(profile) = doc.get("profiles").and_then(|p| p.get(profile_name)) else {
        return Ok(DesktopProfile::default());
    };
    let string = |item: &Item, key: &str| {
        item.get(key)
            .and_then(Item::as_str)
            .map(str::to_string)
            .filter(|s| !s.is_empty())
    };
    let port_of = |item: &Item, table: &str| match item.get("port").and_then(Item::as_integer) {
        Some(p) => u16::try_from(p)
            .map(Some)
            .map_err(|_| HubError::Config(format!("desktop.{table}.port {p} is out of range"))),
        None => Ok(None),
    };
    // nexql-mcp's own tunnel settings. They count unless the profile has
    // `desktop.ssh`: connecting without them would go around the tunnel.
    let shared_ssh = match string(profile, "ssh_host") {
        Some(host) => Some(SshProfile {
            host,
            port: match profile.get("ssh_port").and_then(Item::as_integer) {
                Some(p) => Some(
                    u16::try_from(p)
                        .map_err(|_| HubError::Config(format!("ssh_port {p} is out of range")))?,
                ),
                None => None,
            },
            user: string(profile, "ssh_user"),
            identity_file: string(profile, "ssh_key"),
            jump: None,
        }),
        None => None,
    };
    let Some(desktop) = profile.get("desktop") else {
        return Ok(DesktopProfile {
            ssh: shared_ssh,
            ..Default::default()
        });
    };
    let ssh = match desktop.get("ssh") {
        Some(ssh) => {
            let host = string(ssh, "host")
                .ok_or_else(|| HubError::Config("desktop.ssh needs a `host`".into()))?;
            Some(SshProfile {
                host,
                port: port_of(ssh, "ssh")?,
                user: string(ssh, "user"),
                identity_file: string(ssh, "identity_file"),
                jump: string(ssh, "jump"),
            })
        }
        None => shared_ssh,
    };
    // A proxy that cannot be read is an error: connecting without it would go
    // around what the profile asks for.
    let proxy = match desktop.get("proxy") {
        Some(proxy) => {
            let kind = string(proxy, "kind").unwrap_or_else(|| "socks5".into());
            if kind != "socks5" && kind != "http" {
                return Err(HubError::Config(format!(
                    "desktop.proxy.kind must be \"socks5\" or \"http\", not \"{kind}\""
                )));
            }
            Some(ProxyProfile {
                kind,
                host: string(proxy, "host")
                    .ok_or_else(|| HubError::Config("desktop.proxy needs a `host`".into()))?,
                port: port_of(proxy, "proxy")?,
                user: string(proxy, "user"),
                credential_provider: string(proxy, "credential_provider"),
                password_file: string(proxy, "password_file"),
            })
        }
        None => None,
    };
    Ok(DesktopProfile {
        pooler_mode: string(desktop, "pooler_mode"),
        ssh,
        proxy,
        group: string(desktop, "group"),
        environment: string(desktop, "environment"),
    })
}

/// A sub-table of `parent`, created when missing.
fn child_table<'a>(parent: &'a mut Table, key: &str) -> Result<&'a mut Table, HubError> {
    if !parent.contains_key(key) {
        parent[key] = Item::Table(Table::new());
    }
    parent[key]
        .as_table_mut()
        .ok_or_else(|| HubError::Config(format!("`{key}` must be a TOML table")))
}

/// Losslessly updates `[profiles.<name>]` in `config_path` under an advisory
/// `fs2` file lock and atomic temp-rename, preserving `[profiles.<name>.vscode]`
/// and `[profiles.<name>.desktop]` untouched (ADR-006).
pub fn load_and_update_profile_lossless(
    config_path: impl AsRef<Path>,
    profile_name: &str,
    update: &SharedProfileUpdate,
) -> Result<String, HubError> {
    let config_path = config_path.as_ref();
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let lock_path = config_path.with_extension("toml.lock");
    let lock_file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    FileExt::lock_exclusive(&lock_file)?;

    let res = (|| -> Result<String, HubError> {
        let existing = if config_path.exists() {
            fs::read_to_string(config_path)?
        } else {
            String::new()
        };
        let mut doc = existing.parse::<DocumentMut>()?;

        if !doc.contains_key("profiles") {
            doc["profiles"] = Item::Table(Table::new());
        }
        let profiles_tbl = doc["profiles"]
            .as_table_mut()
            .ok_or_else(|| HubError::Config("`profiles` must be a TOML table".into()))?;
        if !profiles_tbl.contains_key(profile_name) {
            profiles_tbl[profile_name] = Item::Table(Table::new());
        }
        let prof = profiles_tbl[profile_name]
            .as_table_mut()
            .ok_or_else(|| HubError::Config("profile entry must be a TOML table".into()))?;

        if update.clear_url {
            prof.remove("url");
        }
        if let Some(ref host) = update.host {
            prof["host"] = value(host.as_str());
        }
        if let Some(port) = update.port {
            prof["port"] = value(i64::from(port));
        }
        if let Some(ref dbname) = update.dbname {
            prof["dbname"] = value(dbname.as_str());
        }
        if let Some(ref user) = update.user {
            prof["user"] = value(user.as_str());
        }
        if update.clear_access_mode {
            prof.remove("access_mode");
        }
        if let Some(ref mode) = update.access_mode {
            prof["access_mode"] = value(mode.as_str());
        }
        if update.clear_sslmode {
            prof.remove("sslmode");
        }
        if update.clear_ssl_certs {
            for key in ["sslcert", "sslkey", "sslrootcert"] {
                prof.remove(key);
            }
        }
        if update.clear_limits {
            prof.remove("max_rows");
            prof.remove("statement_timeout_ms");
        }
        if let Some(max_rows) = update.max_rows {
            prof["max_rows"] = value(i64::from(max_rows));
        }
        if let Some(timeout_ms) = update.statement_timeout_ms {
            prof["statement_timeout_ms"] = value(i64::from(timeout_ms));
        }
        for (key, field) in [
            ("sslmode", &update.sslmode),
            ("sslcert", &update.sslcert),
            ("sslkey", &update.sslkey),
            ("sslrootcert", &update.sslrootcert),
            ("credential_provider", &update.credential_provider),
            ("password_file", &update.password_file),
        ] {
            if let Some(text) = field {
                prof[key] = value(text.as_str());
            }
        }
        if update.clear_password_command {
            prof.remove("password_command");
        }
        if let Some(ref command) = update.password_command {
            // An inline password would be used before the command.
            prof.remove("password");
            if prof.get("password_command").and_then(Item::as_str) != Some(command.as_str()) {
                prof["password_command"] = value(command.as_str());
            }
        }
        if update.clear_desktop_pooler_mode
            && let Some(desktop) = prof.get_mut("desktop").and_then(Item::as_table_mut)
        {
            desktop.remove("pooler_mode");
        }
        if update.clear_desktop_group
            && let Some(desktop) = prof.get_mut("desktop").and_then(Item::as_table_mut)
        {
            desktop.remove("group");
        }
        if update.clear_desktop_environment
            && let Some(desktop) = prof.get_mut("desktop").and_then(Item::as_table_mut)
        {
            desktop.remove("environment");
        }
        if update.clear_desktop_ssh {
            if let Some(desktop) = prof.get_mut("desktop").and_then(Item::as_table_mut) {
                desktop.remove("ssh");
            }
            // Read back as the tunnel when `desktop.ssh` is not there.
            for key in SHARED_SSH_KEYS {
                prof.remove(key);
            }
        }
        if update.clear_desktop_proxy
            && let Some(desktop) = prof.get_mut("desktop").and_then(Item::as_table_mut)
        {
            desktop.remove("proxy");
        }
        if let Some(ref pooler) = update.desktop_pooler_mode {
            child_table(prof, "desktop")?["pooler_mode"] = value(pooler.as_str());
        }
        if let Some(ref group) = update.desktop_group {
            child_table(prof, "desktop")?["group"] = value(group.as_str());
        }
        if let Some(ref environment) = update.desktop_environment {
            child_table(prof, "desktop")?["environment"] = value(environment.as_str());
        }
        if update.clear_folder {
            prof.remove("folder");
            if let Some(desktop) = prof.get_mut("desktop").and_then(Item::as_table_mut) {
                desktop.remove("group");
            }
        }
        if let Some(folder) = update.folder.as_deref().and_then(normalize_folder) {
            prof["folder"] = value(folder.as_str());
            child_table(prof, "desktop")?["group"] = value(folder.as_str());
        }
        if let Some(ref tags) = update.tags {
            if tags.is_empty() {
                prof.remove("tags");
            } else {
                let mut array = toml_edit::Array::new();
                for tag in tags {
                    array.push(tag.as_str());
                }
                prof["tags"] = value(array);
            }
        }
        if let Some(ref ssh) = update.desktop_ssh {
            let table = child_table(child_table(prof, "desktop")?, "ssh")?;
            table["host"] = value(ssh.host.as_str());
            if let Some(port) = ssh.port {
                table["port"] = value(i64::from(port));
            } else {
                table.remove("port");
            }
            for (key, field) in [
                ("user", &ssh.user),
                ("identity_file", &ssh.identity_file),
                ("jump", &ssh.jump),
            ] {
                if let Some(text) = field {
                    table[key] = value(text.as_str());
                } else {
                    table.remove(key);
                }
            }
        }

        if let Some(ref proxy) = update.desktop_proxy {
            let table = child_table(child_table(prof, "desktop")?, "proxy")?;
            table["kind"] = value(proxy.kind.as_str());
            table["host"] = value(proxy.host.as_str());
            if let Some(port) = proxy.port {
                table["port"] = value(i64::from(port));
            } else {
                table.remove("port");
            }
            for (key, field) in [
                ("user", &proxy.user),
                ("credential_provider", &proxy.credential_provider),
                ("password_file", &proxy.password_file),
            ] {
                if let Some(text) = field {
                    table[key] = value(text.as_str());
                } else {
                    table.remove(key);
                }
            }
        }

        let rendered = doc.to_string();
        write_private_atomic(config_path, rendered.as_bytes())?;
        Ok(rendered)
    })();

    let _ = FileExt::unlock(&lock_file);
    res
}

/// Losslessly removes `[profiles.<profile_name>]` from `config_path`, reassigning
/// `default_profile` if it pointed at the deleted profile.
pub fn delete_profile_lossless(
    config_path: impl AsRef<Path>,
    profile_name: &str,
) -> Result<bool, HubError> {
    let config_path = config_path.as_ref();
    if !config_path.exists() {
        return Ok(false);
    }
    let lock_path = config_path.with_extension("toml.lock");
    let lock_file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    FileExt::lock_exclusive(&lock_file)?;

    let res = (|| -> Result<bool, HubError> {
        let existing = fs::read_to_string(config_path)?;
        let mut doc = existing.parse::<DocumentMut>()?;
        let removed = doc
            .get_mut("profiles")
            .and_then(Item::as_table_mut)
            .is_some_and(|tbl| tbl.remove(profile_name).is_some());
        if !removed {
            return Ok(false);
        }
        if doc.get("default_profile").and_then(Item::as_str) == Some(profile_name) {
            let mut remaining: Vec<String> = doc
                .get("profiles")
                .and_then(Item::as_table)
                .map(|tbl| tbl.iter().map(|(k, _)| k.to_string()).collect())
                .unwrap_or_default();
            remaining.sort();
            if let Some(next) = remaining.first() {
                doc["default_profile"] = value(next.as_str());
            } else {
                doc.remove("default_profile");
            }
        }
        let rendered = doc.to_string();
        write_private_atomic(config_path, rendered.as_bytes())?;
        Ok(true)
    })();

    let _ = FileExt::unlock(&lock_file);
    res
}

/// Losslessly sets or clears `default_profile` in `config_path`.
pub fn set_default_profile_lossless(
    config_path: impl AsRef<Path>,
    profile_name: Option<&str>,
) -> Result<(), HubError> {
    let config_path = config_path.as_ref();
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock_path = config_path.with_extension("toml.lock");
    let lock_file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    FileExt::lock_exclusive(&lock_file)?;

    let res = (|| -> Result<(), HubError> {
        let existing = if config_path.exists() {
            fs::read_to_string(config_path)?
        } else {
            String::new()
        };
        let mut doc = existing.parse::<DocumentMut>()?;
        match profile_name {
            Some(name) => doc["default_profile"] = value(name),
            None => {
                doc.remove("default_profile");
            }
        }
        let rendered = doc.to_string();
        write_private_atomic(config_path, rendered.as_bytes())?;
        Ok(())
    })();

    let _ = FileExt::unlock(&lock_file);
    res
}

/// A new temporary file only the owner can read. Windows files inherit their
/// folder's ACL, which in a user profile is already per-user.
fn private_tmp_file(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path)
}

/// Replaces `path` through a temporary file that only the owner can read, since
/// connection settings may include passwords.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    let _ = fs::remove_file(&tmp);
    let mut file = private_tmp_file(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, path)
}

/// Replaces `path` through a temporary file, like [`write_private_atomic`], but
/// keeps the permissions of the file being replaced (new files are owner-only).
/// A symlinked file (dotfile managers) is written at its target, so the link
/// stays a link.
pub fn write_atomic_keeping_mode(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let target = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        match fs::metadata(&target) {
            Ok(meta) => meta.permissions().mode() & 0o7777,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0o600,
            Err(e) => return Err(e),
        }
    };
    let mut tmp = target.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    let _ = fs::remove_file(&tmp);
    let mut file = private_tmp_file(&tmp)?;
    let result = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, &target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Round-trip `.pgsql` notebook document (ADR-004, ADR-006).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PgsqlNotebook {
    pub cells: Vec<PgsqlCell>,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nexql_desktop: Option<Value>,
    /// Fields written by other tools, kept as they are.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PgsqlCell {
    /// `"sql"` or `"markdown"`, as written by the VS Code extension.
    pub kind: String,
    pub value: String,
    #[serde(default)]
    pub language: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl PgsqlCell {
    pub fn sql(value: impl Into<String>) -> Self {
        Self::of_kind("sql", value)
    }

    pub fn markdown(value: impl Into<String>) -> Self {
        Self::of_kind("markdown", value)
    }

    fn of_kind(kind: &str, value: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            value: value.into(),
            language: kind.into(),
            metadata: BTreeMap::new(),
            extra: BTreeMap::new(),
        }
    }

    /// Rewrites kinds from other notebook dialects into the two the extension
    /// understands.
    fn normalize(&mut self) {
        let markdown = matches!(self.kind.as_str(), "markdown" | "markup")
            || self.language.eq_ignore_ascii_case("markdown");
        self.kind = if markdown { "markdown" } else { "sql" }.into();
        if self.language.is_empty() {
            self.language = self.kind.clone();
        }
    }
}

impl PgsqlNotebook {
    /// Parses a `.pgsql` JSON notebook and immediately strips any embedded credentials.
    pub fn from_json_str_sanitized(raw: &str) -> Result<Self, HubError> {
        let mut nb: Self = serde_json::from_str(raw)?;
        for cell in &mut nb.cells {
            cell.normalize();
        }
        nb.strip_secrets();
        Ok(nb)
    }

    /// Serializes the notebook to pretty JSON while guaranteeing credentials
    /// (`username`, `password`) and inline result outputs are never written.
    pub fn to_json_string_sanitized(&self) -> Result<String, HubError> {
        let mut clean = self.clone();
        clean.strip_secrets();
        Ok(serde_json::to_string_pretty(&clean)?)
    }

    pub fn strip_secrets(&mut self) {
        const SECRETS: [&str; 2] = ["username", "password"];
        for key in SECRETS {
            self.metadata.remove(key);
        }
        // The extension nests its metadata under `custom.metadata`.
        for pointer in ["", "/metadata"] {
            if let Some(map) = self
                .metadata
                .get_mut("custom")
                .and_then(|v| v.pointer_mut(pointer))
                .and_then(Value::as_object_mut)
            {
                for key in SECRETS {
                    map.remove(key);
                }
            }
        }
        self.extra.remove("outputs");
        for cell in &mut self.cells {
            cell.metadata.remove("outputs");
            cell.extra.remove("outputs");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interop_config_toml_preserves_vscode_and_desktop_namespaces() {
        let fixture = include_str!("../../../interop-fixtures/config.toml");
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        fs::write(&cfg_path, fixture).unwrap();

        let updated = load_and_update_profile_lossless(
            &cfg_path,
            "prod",
            &SharedProfileUpdate {
                port: Some(6543),
                desktop_pooler_mode: Some("transaction".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let doc = updated.parse::<DocumentMut>().unwrap();
        let prod = doc["profiles"]["prod"].as_table().unwrap();
        assert_eq!(prod["port"].as_integer(), Some(6543));
        assert_eq!(prod["host"].as_str(), Some("db.prod.internal"));
        assert_eq!(prod["vscode"]["environment"].as_str(), Some("production"));
        assert_eq!(prod["vscode"]["group"].as_str(), Some("Healthcare"));
        assert_eq!(prod["desktop"]["pooler_mode"].as_str(), Some("transaction"));
        assert_eq!(
            prod["desktop"]["privacy_profile"].as_str(),
            Some("hipaa_strict")
        );
    }

    #[cfg(unix)]
    #[test]
    fn desktop_ssh_settings_round_trip_and_file_stays_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, include_str!("../../../interop-fixtures/config.toml")).unwrap();
        let ssh = SshProfile {
            host: "bastion.internal".into(),
            port: Some(2222),
            user: Some("deploy".into()),
            identity_file: Some("~/.ssh/id_ed25519".into()),
            jump: None,
        };
        load_and_update_profile_lossless(
            &path,
            "prod",
            &SharedProfileUpdate {
                desktop_ssh: Some(ssh.clone()),
                sslmode: Some("verify-full".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let desktop = read_desktop_profile(&path, "prod").unwrap();
        assert_eq!(desktop.ssh, Some(ssh));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // The shared loader still accepts the file.
        let (config, _) = nexql_conn::load_path_migrated(&path).unwrap();
        assert_eq!(
            config.profiles["prod"].sslmode.as_deref(),
            Some("verify-full")
        );
    }

    #[test]
    fn proxy_and_password_command_round_trip_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, include_str!("../../../interop-fixtures/config.toml")).unwrap();
        // A file from before proxies existed.
        assert_eq!(read_desktop_profile(&path, "prod").unwrap().proxy, None);

        let proxy = ProxyProfile {
            kind: "http".into(),
            host: "proxy.corp".into(),
            port: Some(3128),
            user: Some("alice".into()),
            credential_provider: Some("keyring".into()),
            password_file: None,
        };
        let command = "op read 'op://vault/db/password'";
        load_and_update_profile_lossless(
            &path,
            "prod",
            &SharedProfileUpdate {
                desktop_proxy: Some(proxy.clone()),
                password_command: Some(command.into()),
                ..Default::default()
            },
        )
        .unwrap();
        let desktop = read_desktop_profile(&path, "prod").unwrap();
        assert_eq!(desktop.proxy, Some(proxy));
        let (config, _) = nexql_conn::load_path_migrated(&path).unwrap();
        assert_eq!(
            config.profiles["prod"].password_command.as_deref(),
            Some(command)
        );

        load_and_update_profile_lossless(
            &path,
            "prod",
            &SharedProfileUpdate {
                clear_desktop_proxy: true,
                clear_password_command: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(read_desktop_profile(&path, "prod").unwrap().proxy, None);
        let (config, _) = nexql_conn::load_path_migrated(&path).unwrap();
        assert_eq!(config.profiles["prod"].password_command, None);
        assert!(fs::read_to_string(&path).unwrap().contains("Healthcare"));
    }

    #[test]
    fn a_proxy_that_cannot_be_read_is_an_error_not_a_direct_connection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for table in [
            "kind = \"socks4\"\nhost = \"p\"",
            "kind = \"http\"",
            "host = \"p\"\nport = 70000",
        ] {
            fs::write(&path, format!("[profiles.x.desktop.proxy]\n{table}\n")).unwrap();
            assert!(read_desktop_profile(&path, "x").is_err(), "{table}");
        }
        fs::write(&path, "[profiles.x.desktop.proxy]\nhost = \"p\"\n").unwrap();
        let proxy = read_desktop_profile(&path, "x").unwrap().proxy.unwrap();
        assert_eq!((proxy.kind.as_str(), proxy.port), ("socks5", None));
    }

    #[test]
    fn notebooks_from_the_extension_keep_unknown_fields() {
        let raw = r##"{
            "cells": [
                {"kind": "markdown", "value": "# hi", "language": "markdown"},
                {"kind": "sql", "value": "SELECT 1", "executionSummary": {"order": 3}},
                {"kind": "markup", "value": "old desktop cell", "language": "markdown"}
            ],
            "metadata": {"custom": {"metadata": {"password": "hunter2", "database": "app"}}},
            "someFutureField": 7
        }"##;
        let nb = PgsqlNotebook::from_json_str_sanitized(raw).unwrap();
        assert_eq!(nb.cells[1].language, "sql");
        assert_eq!(nb.cells[2].kind, "markdown");
        let out = nb.to_json_string_sanitized().unwrap();
        assert!(out.contains("someFutureField"));
        assert!(out.contains("executionSummary"));
        assert!(out.contains("\"database\": \"app\""));
        assert!(!out.contains("hunter2"));
    }

    #[test]
    fn interop_pgsql_notebook_round_trip_strips_secrets() {
        let fixture = include_str!("../../../interop-fixtures/sample.pgsql");
        let nb = PgsqlNotebook::from_json_str_sanitized(fixture).unwrap();
        assert!(!nb.metadata.contains_key("username"));
        assert!(!nb.metadata.contains_key("password"));
        assert_eq!(nb.cells.len(), 2);
        assert!(nb.nexql_desktop.is_some());

        let serialized = nb.to_json_string_sanitized().unwrap();
        assert!(!serialized.contains("SUPER_SECRET_PASSWORD"));
        assert!(!serialized.contains("SHOULD_BE_STRIPPED"));

        let reparsed = PgsqlNotebook::from_json_str_sanitized(&serialized).unwrap();
        assert_eq!(reparsed, nb);
    }

    #[test]
    fn lossless_edit_clears_optional_fields_and_deletes_profile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, include_str!("../../../interop-fixtures/config.toml")).unwrap();

        load_and_update_profile_lossless(
            &path,
            "prod",
            &SharedProfileUpdate {
                desktop_environment: Some("production".into()),
                desktop_ssh: Some(SshProfile {
                    host: "bastion.internal".into(),
                    port: Some(22),
                    user: Some("deploy".into()),
                    identity_file: None,
                    jump: None,
                }),
                max_rows: Some(500),
                statement_timeout_ms: Some(15_000),
                ..Default::default()
            },
        )
        .unwrap();

        let desktop = read_desktop_profile(&path, "prod").unwrap();
        assert_eq!(desktop.environment.as_deref(), Some("production"));
        assert!(desktop.ssh.is_some());

        load_and_update_profile_lossless(
            &path,
            "prod",
            &SharedProfileUpdate {
                clear_desktop_ssh: true,
                clear_desktop_environment: true,
                clear_limits: true,
                ..Default::default()
            },
        )
        .unwrap();

        let desktop = read_desktop_profile(&path, "prod").unwrap();
        assert!(desktop.ssh.is_none());
        assert!(desktop.environment.is_none());
        let (cfg, _) = nexql_conn::load_path_migrated(&path).unwrap();
        assert_eq!(cfg.profiles["prod"].max_rows, None);
        assert_eq!(cfg.profiles["prod"].statement_timeout_ms, None);
        assert!(fs::read_to_string(&path).unwrap().contains("Healthcare"));

        set_default_profile_lossless(&path, Some("prod")).unwrap();
        let (cfg, _) = nexql_conn::load_path_migrated(&path).unwrap();
        assert_eq!(cfg.default_profile.as_deref(), Some("prod"));

        assert!(delete_profile_lossless(&path, "prod").unwrap());
        assert!(!delete_profile_lossless(&path, "prod").unwrap());
        let (cfg, _) = nexql_conn::load_path_migrated(&path).unwrap();
        assert!(!cfg.profiles.contains_key("prod"));
    }

    #[test]
    fn update_without_folder_or_tags_leaves_old_file_byte_identical() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let old = include_str!("../../../interop-fixtures/config.toml");
        fs::write(&path, old).unwrap();
        load_and_update_profile_lossless(&path, "prod", &SharedProfileUpdate::default()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), old);
    }

    #[test]
    fn folder_and_tags_are_written_shared_and_mirrored_to_desktop_group() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, include_str!("../../../interop-fixtures/config.toml")).unwrap();

        load_and_update_profile_lossless(
            &path,
            "prod",
            &SharedProfileUpdate {
                folder: Some(" prod / eu /".into()),
                tags: Some(vec!["prod".into(), "billing".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        let (cfg, _) = nexql_conn::load_path_migrated(&path).unwrap();
        assert_eq!(cfg.profiles["prod"].folder.as_deref(), Some("prod/eu"));
        assert_eq!(cfg.profiles["prod"].tags, vec!["prod", "billing"]);
        // Desktop 0.2.1 groups by `desktop.group`.
        let desktop = read_desktop_profile(&path, "prod").unwrap();
        assert_eq!(desktop.group.as_deref(), Some("prod/eu"));
        // Other namespaces and unknown desktop keys stay.
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[profiles.prod.vscode]") && text.contains("sentinel_banner"));

        load_and_update_profile_lossless(
            &path,
            "prod",
            &SharedProfileUpdate {
                clear_folder: true,
                tags: Some(Vec::new()),
                ..Default::default()
            },
        )
        .unwrap();
        let (cfg, _) = nexql_conn::load_path_migrated(&path).unwrap();
        assert_eq!(cfg.profiles["prod"].folder, None);
        assert!(cfg.profiles["prod"].tags.is_empty());
        assert_eq!(read_desktop_profile(&path, "prod").unwrap().group, None);
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("folder") && !text.contains("tags"));
    }

    /// Keys written by a newer release (or another app) survive a desktop save.
    #[test]
    fn unknown_and_new_keys_survive_an_unrelated_edit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let raw = "[profiles.p]\nhost = \"h\"\nfolder = \"a/b\"\ntags = [\"x\"]\nfuture_key = 1\n";
        fs::write(&path, raw).unwrap();
        load_and_update_profile_lossless(
            &path,
            "p",
            &SharedProfileUpdate {
                port: Some(6432),
                ..Default::default()
            },
        )
        .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        for key in [
            "folder = \"a/b\"",
            "tags = [\"x\"]",
            "future_key = 1",
            "port = 6432",
        ] {
            assert!(text.contains(key), "{key} missing from:\n{text}");
        }
    }

    #[test]
    fn folder_and_tag_text_is_normalized() {
        assert_eq!(normalize_folder("  "), None);
        assert_eq!(normalize_folder("/prod//eu/ ").as_deref(), Some("prod/eu"));
        assert_eq!(
            parse_tags(" prod, #Billing ,, PROD, eu west"),
            vec!["prod", "Billing", "eu-west"]
        );
    }

    #[test]
    fn desktop_reads_are_lenient_about_missing_parts_and_strict_about_bad_ones() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("none.toml");
        assert_eq!(
            read_desktop_profile(&missing, "prod").unwrap(),
            DesktopProfile::default()
        );

        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[profiles.a]\nhost = \"h\"\n[profiles.b.desktop]\ngroup = \"g\"\n",
        )
        .unwrap();
        assert_eq!(
            read_desktop_profile(&path, "a").unwrap(),
            DesktopProfile::default()
        );
        assert_eq!(
            read_desktop_profile(&path, "b").unwrap().group.as_deref(),
            Some("g")
        );

        let cases = [
            ("[profiles.c.desktop.ssh]\nuser = \"u\"\n", "needs a `host`"),
            (
                "[profiles.c.desktop.ssh]\nhost = \"h\"\nport = 70000\n",
                "out of range",
            ),
            (
                "[profiles.c.desktop.proxy]\nkind = \"socks4\"\nhost = \"p\"\n",
                "must be \"socks5\" or \"http\"",
            ),
            (
                "[profiles.c.desktop.proxy]\nport = 1080\n",
                "desktop.proxy needs a `host`",
            ),
        ];
        for (body, expect) in cases {
            fs::write(&path, body).unwrap();
            let err = read_desktop_profile(&path, "c").unwrap_err();
            assert!(err.to_string().contains(expect), "{body}: {err}");
        }

        fs::write(
            &path,
            "[profiles.c.desktop.proxy]\nhost = \"p\"\nport = 1080\n",
        )
        .unwrap();
        let proxy = read_desktop_profile(&path, "c").unwrap().proxy.unwrap();
        assert_eq!(proxy.kind, "socks5", "socks5 is the default kind");
        assert_eq!(proxy.port, Some(1080));
    }

    #[test]
    fn non_table_shapes_in_the_config_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let update = SharedProfileUpdate::default();

        fs::write(&path, "profiles = 5\n").unwrap();
        let err = load_and_update_profile_lossless(&path, "p", &update).unwrap_err();
        assert!(err.to_string().contains("`profiles` must be a TOML table"));

        fs::write(&path, "[profiles]\np = 5\n").unwrap();
        let err = load_and_update_profile_lossless(&path, "p", &update).unwrap_err();
        assert!(
            err.to_string()
                .contains("profile entry must be a TOML table")
        );

        fs::write(&path, "[profiles.p]\ndesktop = 5\n").unwrap();
        let err = load_and_update_profile_lossless(
            &path,
            "p",
            &SharedProfileUpdate {
                desktop_group: Some("g".into()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("`desktop` must be a TOML table"));
    }

    #[test]
    fn clearing_desktop_fields_and_optional_ports_removes_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[profiles.p]\naccess_mode = \"read\"\n\
             [profiles.p.desktop]\npooler_mode = \"session\"\ngroup = \"g\"\nenvironment = \"prod\"\n\
             [profiles.p.desktop.ssh]\nhost = \"b\"\nport = 22\nuser = \"u\"\njump = \"j\"\nidentity_file = \"k\"\n\
             [profiles.p.desktop.proxy]\nkind = \"http\"\nhost = \"px\"\nport = 3128\nuser = \"pu\"\n\
             credential_provider = \"keyring\"\npassword_file = \"pf\"\n",
        )
        .unwrap();

        load_and_update_profile_lossless(
            &path,
            "p",
            &SharedProfileUpdate {
                clear_access_mode: true,
                clear_desktop_pooler_mode: true,
                clear_desktop_group: true,
                clear_desktop_environment: true,
                ..Default::default()
            },
        )
        .unwrap();
        let d = read_desktop_profile(&path, "p").unwrap();
        assert!(d.pooler_mode.is_none() && d.group.is_none() && d.environment.is_none());
        let (cfg, _) = nexql_conn::load_path_migrated(&path).unwrap();
        assert_eq!(cfg.profiles["p"].access_mode, None);

        // Optional ports and fields that are set to nothing are removed.
        load_and_update_profile_lossless(
            &path,
            "p",
            &SharedProfileUpdate {
                desktop_group: Some("g2".into()),
                desktop_ssh: Some(SshProfile {
                    host: "b2".into(),
                    port: None,
                    user: None,
                    identity_file: None,
                    jump: None,
                }),
                desktop_proxy: Some(ProxyProfile {
                    kind: "socks5".into(),
                    host: "px2".into(),
                    port: None,
                    user: None,
                    credential_provider: None,
                    password_file: None,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let d = read_desktop_profile(&path, "p").unwrap();
        assert_eq!(d.group.as_deref(), Some("g2"));
        let ssh = d.ssh.unwrap();
        assert_eq!((ssh.host.as_str(), ssh.port, ssh.user), ("b2", None, None));
        assert_eq!((ssh.identity_file, ssh.jump), (None, None));
        let proxy = d.proxy.unwrap();
        assert_eq!(
            (proxy.kind.as_str(), proxy.port, proxy.user),
            ("socks5", None, None)
        );

        load_and_update_profile_lossless(
            &path,
            "p",
            &SharedProfileUpdate {
                clear_desktop_ssh: true,
                clear_desktop_proxy: true,
                ..Default::default()
            },
        )
        .unwrap();
        let d = read_desktop_profile(&path, "p").unwrap();
        assert!(d.ssh.is_none() && d.proxy.is_none());
    }

    #[test]
    fn the_tunnel_of_an_mcp_profile_is_used_and_can_be_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let shared = "[profiles.p]\nhost = \"db\"\nssh_host = \"gate\"\nssh_port = 2200\n\
                      ssh_user = \"ada\"\nssh_key = \"~/.ssh/id\"\nssh_known_hosts = \"~/kh\"\n";
        fs::write(&path, shared).unwrap();
        let expected = SshProfile {
            host: "gate".into(),
            port: Some(2200),
            user: Some("ada".into()),
            identity_file: Some("~/.ssh/id".into()),
            jump: None,
        };
        let read = || read_desktop_profile(&path, "p").unwrap().ssh;
        assert_eq!(read(), Some(expected.clone()));

        fs::write(
            &path,
            format!("{shared}[profiles.p.desktop]\ngroup = \"g\"\n"),
        )
        .unwrap();
        assert_eq!(read(), Some(expected));

        // Desktop's own settings win.
        let own = format!("{shared}[profiles.p.desktop.ssh]\nhost = \"mine\"\n");
        fs::write(&path, own).unwrap();
        assert_eq!(read().unwrap().host, "mine");

        let update = SharedProfileUpdate {
            clear_desktop_ssh: true,
            ..Default::default()
        };
        load_and_update_profile_lossless(&path, "p", &update).unwrap();
        assert_eq!(read(), None);
        assert!(!fs::read_to_string(&path).unwrap().contains("ssh_"));

        fs::write(&path, "[profiles.p]\nssh_host = \"g\"\nssh_port = 70000\n").unwrap();
        assert!(read_desktop_profile(&path, "p").is_err());
    }

    #[test]
    fn default_profile_is_set_cleared_and_handed_on_when_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fresh").join("config.toml");
        set_default_profile_lossless(&path, Some("beta")).unwrap();
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("default_profile = \"beta\"")
        );
        set_default_profile_lossless(&path, None).unwrap();
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("default_profile")
        );

        // Deleting the default hands it to the first remaining profile by name.
        fs::write(
            &path,
            "default_profile = \"gamma\"\n[profiles.gamma]\nhost = \"g\"\n\
             [profiles.alpha]\nhost = \"a\"\n[profiles.beta]\nhost = \"b\"\n",
        )
        .unwrap();
        assert!(delete_profile_lossless(&path, "gamma").unwrap());
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("default_profile = \"alpha\"")
        );
        // Deleting a profile that is not the default leaves the default alone.
        assert!(delete_profile_lossless(&path, "beta").unwrap());
        assert!(!delete_profile_lossless(&path, "beta").unwrap());
        // Deleting the last profile clears the default.
        assert!(delete_profile_lossless(&path, "alpha").unwrap());
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("default_profile")
        );
        assert!(!delete_profile_lossless(dir.path().join("none.toml"), "x").unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn replacing_a_file_keeps_its_mode_and_links_stay_links() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let dir = tempfile::tempdir().unwrap();

        let target = dir.path().join("real.toml");
        fs::write(&target, "a").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        write_atomic_keeping_mode(&target, b"b").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"b");
        assert_eq!(mode(&target), 0o640);

        let link = dir.path().join("link.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write_atomic_keeping_mode(&link, b"c").unwrap();
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(&target).unwrap(), b"c");

        let fresh = dir.path().join("fresh.toml");
        write_atomic_keeping_mode(&fresh, b"d").unwrap();
        assert_eq!(mode(&fresh), 0o600, "new files are owner-only");

        // A failed replace leaves no temporary file behind.
        let blocked = dir.path().join("dir-target");
        fs::create_dir(&blocked).unwrap();
        assert!(write_atomic_keeping_mode(&blocked, b"x").is_err());
        assert!(!dir.path().join("dir-target.tmp").exists());

        let private = dir.path().join("private.toml");
        write_private_atomic(&private, b"secret").unwrap();
        assert_eq!(mode(&private), 0o600);
    }
}
