use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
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
    pub desktop_pooler_mode: Option<String>,
    pub desktop_ssh: Option<SshProfile>,
    pub desktop_group: Option<String>,
    /// Where the password was stored (never the password itself).
    pub credential_provider: Option<String>,
    pub password_file: Option<String>,
}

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

/// The `[profiles.<name>.desktop]` table, which only this app reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesktopProfile {
    pub pooler_mode: Option<String>,
    pub ssh: Option<SshProfile>,
    pub group: Option<String>,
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
    let Some(desktop) = doc
        .get("profiles")
        .and_then(|p| p.get(profile_name))
        .and_then(|p| p.get("desktop"))
    else {
        return Ok(DesktopProfile::default());
    };
    let string = |item: &Item, key: &str| {
        item.get(key)
            .and_then(Item::as_str)
            .map(str::to_string)
            .filter(|s| !s.is_empty())
    };
    let ssh = match desktop.get("ssh") {
        Some(ssh) => {
            let host = string(ssh, "host")
                .ok_or_else(|| HubError::Config("desktop.ssh needs a `host`".into()))?;
            let port = match ssh.get("port").and_then(Item::as_integer) {
                Some(p) => Some(u16::try_from(p).map_err(|_| {
                    HubError::Config(format!("desktop.ssh.port {p} is out of range"))
                })?),
                None => None,
            };
            Some(SshProfile {
                host,
                port,
                user: string(ssh, "user"),
                identity_file: string(ssh, "identity_file"),
                jump: string(ssh, "jump"),
            })
        }
        None => None,
    };
    Ok(DesktopProfile {
        pooler_mode: string(desktop, "pooler_mode"),
        ssh,
        group: string(desktop, "group"),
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
        if let Some(ref mode) = update.access_mode {
            prof["access_mode"] = value(mode.as_str());
        }
        for (key, field) in [
            ("sslmode", &update.sslmode),
            ("credential_provider", &update.credential_provider),
            ("password_file", &update.password_file),
        ] {
            if let Some(text) = field {
                prof[key] = value(text.as_str());
            }
        }
        if let Some(ref pooler) = update.desktop_pooler_mode {
            child_table(prof, "desktop")?["pooler_mode"] = value(pooler.as_str());
        }
        if let Some(ref group) = update.desktop_group {
            child_table(prof, "desktop")?["group"] = value(group.as_str());
        }
        if let Some(ref ssh) = update.desktop_ssh {
            let table = child_table(child_table(prof, "desktop")?, "ssh")?;
            table["host"] = value(ssh.host.as_str());
            if let Some(port) = ssh.port {
                table["port"] = value(i64::from(port));
            }
            for (key, field) in [
                ("user", &ssh.user),
                ("identity_file", &ssh.identity_file),
                ("jump", &ssh.jump),
            ] {
                if let Some(text) = field {
                    table[key] = value(text.as_str());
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

/// Replaces `path` through a temporary file that only the owner can read, since
/// connection settings may include passwords.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    let _ = fs::remove_file(&tmp);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, path)
}

/// Replaces `path` through a temporary file, like [`write_private_atomic`], but
/// keeps the permissions of the file being replaced (new files are owner-only).
/// A symlinked file (dotfile managers) is written at its target, so the link
/// stays a link.
pub fn write_atomic_keeping_mode(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let target = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    let mode = match fs::metadata(&target) {
        Ok(meta) => meta.permissions().mode() & 0o7777,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0o600,
        Err(e) => return Err(e),
    };
    let mut tmp = target.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    let _ = fs::remove_file(&tmp);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        file.set_permissions(fs::Permissions::from_mode(mode))?;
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
}
