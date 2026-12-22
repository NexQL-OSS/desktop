use std::path::Path;

use nexql_conn::params_from_url;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::HubError;
use crate::interop::{SharedProfileUpdate, SshProfile, load_and_update_profile_lossless};
use crate::jsonc::strip_jsonc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImportSource {
    PgAdmin,
    PgServiceConf,
    DBeaver,
    #[default]
    DatabaseUrl,
    EnvFile,
    PgPass,
    VsCode,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedConnection {
    pub name: String,
    pub group: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub database: Option<String>,
    pub username: Option<String>,
    pub sslmode: Option<String>,
    pub ssh_host: Option<String>,
    pub ssh_port: Option<u16>,
    pub ssh_user: Option<String>,
    pub ssh_identity_file: Option<String>,
    /// The source marked this connection read-only.
    pub read_only: bool,
    pub source: ImportSource,
}

/// Imports connections from pgAdmin 4's exported `servers.json`.
pub fn import_pgadmin_servers_json(raw: &str) -> Result<Vec<ImportedConnection>, HubError> {
    let root: Value = serde_json::from_str(raw)?;
    let Some(servers) = root.get("Servers").and_then(Value::as_object) else {
        return Err(HubError::Config(
            "pgAdmin servers.json missing top-level `Servers` object".into(),
        ));
    };

    let mut out = Vec::new();
    for (key, item) in servers {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let str_field = |k: &str| {
            obj.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let port = obj
            .get("Port")
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
            .and_then(|p| u16::try_from(p).ok());

        let use_ssh = obj
            .get("UseSSHTunnel")
            .and_then(|v| {
                v.as_bool()
                    .or_else(|| v.as_u64().map(|n| n != 0))
                    .or_else(|| {
                        v.as_str()
                            .map(|s| s == "1" || s.eq_ignore_ascii_case("true"))
                    })
            })
            .unwrap_or(false);

        let ssh_port = obj
            .get("TunnelPort")
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
            .and_then(|p| u16::try_from(p).ok());

        out.push(ImportedConnection {
            name: str_field("Name").unwrap_or_else(|| format!("pgadmin-{key}")),
            group: str_field("Group"),
            host: str_field("Host"),
            port,
            database: str_field("MaintenanceDB"),
            username: str_field("Username"),
            sslmode: str_field("SSLMode"),
            ssh_host: if use_ssh {
                str_field("TunnelHost")
            } else {
                None
            },
            ssh_port: if use_ssh { ssh_port } else { None },
            ssh_user: if use_ssh {
                str_field("TunnelUsername")
            } else {
                None
            },
            source: ImportSource::PgAdmin,
            ..Default::default()
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Parses libpq `pg_service.conf` INI sections into connection records.
pub fn import_pg_service_conf(raw: &str) -> Vec<ImportedConnection> {
    let mut out = Vec::new();
    let mut current: Option<ImportedConnection> = None;

    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if let Some(prev) = current.take() {
                out.push(prev);
            }
            let name = line[1..line.len() - 1].trim();
            if !name.is_empty() {
                current = Some(ImportedConnection {
                    name: name.to_string(),
                    group: None,
                    host: None,
                    port: None,
                    database: None,
                    username: None,
                    sslmode: None,
                    ssh_host: None,
                    ssh_port: None,
                    ssh_user: None,
                    source: ImportSource::PgServiceConf,
                    ..Default::default()
                });
            }
            continue;
        }
        if let Some((k, v)) = line.split_once('=')
            && let Some(ref mut conn) = current
        {
            let key = k.trim();
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            match key {
                "host" => conn.host = Some(val.to_string()),
                "port" => conn.port = val.parse().ok(),
                "dbname" => conn.database = Some(val.to_string()),
                "user" => conn.username = Some(val.to_string()),
                "sslmode" => conn.sslmode = Some(val.to_string()),
                _ => {}
            }
        }
    }
    if let Some(last) = current {
        out.push(last);
    }
    out
}

/// Imports PostgreSQL connections from DBeaver's `data-sources.json`.
pub fn import_dbeaver_data_sources_json(raw: &str) -> Result<Vec<ImportedConnection>, HubError> {
    let root: Value = serde_json::from_str(raw)?;
    let Some(conns) = root.get("connections").and_then(Value::as_object) else {
        return Err(HubError::Config(
            "DBeaver data-sources.json missing `connections` object".into(),
        ));
    };

    let mut out = Vec::new();
    for (id, entry) in conns {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let provider = obj.get("provider").and_then(Value::as_str).unwrap_or("");
        if !provider.eq_ignore_ascii_case("postgresql") {
            continue;
        }
        let cfg = obj.get("configuration").and_then(Value::as_object);
        let cfg_str = |k: &str| {
            cfg.and_then(|m| m.get(k))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let port = cfg
            .and_then(|m| m.get("port"))
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
            .and_then(|p| u16::try_from(p).ok());

        out.push(ImportedConnection {
            name: obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| id.clone()),
            group: obj
                .get("folder")
                .and_then(Value::as_str)
                .map(str::to_string),
            host: cfg_str("host"),
            port,
            database: cfg_str("database"),
            username: cfg_str("user"),
            sslmode: None,
            ssh_host: None,
            ssh_port: None,
            ssh_user: None,
            source: ImportSource::DBeaver,
            ..Default::default()
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Imports a single PostgreSQL connection from a `postgres://` or `postgresql://` URL.
/// Strips any embedded password so callers store it separately in the keyring.
pub fn import_database_url(name: &str, url: &str) -> Result<ImportedConnection, HubError> {
    let params = params_from_url(url)?;
    Ok(ImportedConnection {
        name: name.to_string(),
        group: None,
        host: params.host,
        port: params.port,
        database: params.dbname,
        username: params.user,
        sslmode: params.sslmode,
        ssh_host: None,
        ssh_port: None,
        ssh_user: None,
        source: ImportSource::DatabaseUrl,
        ..Default::default()
    })
}

/// Extracts PostgreSQL connection candidates from a `.env` file (`DATABASE_URL`,
/// `POSTGRES_URL`, or any `KEY=postgres[ql]://...` entry), stripping passwords.
pub fn import_env_file(raw: &str) -> Vec<ImportedConnection> {
    let mut out: Vec<ImportedConnection> = Vec::new();
    for raw_line in raw.lines() {
        let mut line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("export ") {
            line = rest.trim();
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim().trim_matches('"').trim_matches('\'').trim();
        if !(val.starts_with("postgres://") || val.starts_with("postgresql://")) {
            continue;
        }
        let Ok(mut conn) = import_database_url(key, val) else {
            continue;
        };
        let derived = key
            .strip_suffix("_DATABASE_URL")
            .or_else(|| key.strip_suffix("_POSTGRES_URL"))
            .or_else(|| key.strip_suffix("_PG_URL"))
            .map(|prefix| prefix.to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                conn.database
                    .clone()
                    .or_else(|| conn.host.clone())
                    .unwrap_or_else(|| key.to_ascii_lowercase())
            });
        let mut name = derived.clone();
        let mut suffix = 2;
        while out.iter().any(|c| c.name == name) {
            name = format!("{derived}-{suffix}");
            suffix += 1;
        }
        conn.name = name;
        conn.source = ImportSource::EnvFile;
        out.push(conn);
    }
    out
}

/// Splits a `.pgpass` line on unescaped colons.
fn pgpass_fields(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        let last = fields.len() - 1;
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    fields[last].push(next);
                }
            }
            ':' => fields.push(String::new()),
            c => fields[last].push(c),
        }
    }
    fields
}

/// Lists the servers named in `~/.pgpass`. Passwords are not copied: the shared
/// connection library reads them from that file when connecting.
pub fn import_pgpass(raw: &str) -> Vec<ImportedConnection> {
    let mut out: Vec<ImportedConnection> = Vec::new();
    for line in raw.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let fields = pgpass_fields(line);
        let [host, port, database, user, _password] = fields.as_slice() else {
            continue;
        };
        // A wildcard host or user does not describe a connection.
        if host == "*" || user == "*" {
            continue;
        }
        let database = (database != "*").then(|| database.clone());
        let name = format!(
            "{user}@{host}/{}",
            database.as_deref().unwrap_or("postgres")
        );
        if out.iter().any(|c| c.name == name) {
            continue;
        }
        out.push(ImportedConnection {
            name,
            host: Some(host.clone()),
            port: port.parse().ok(),
            database,
            username: Some(user.clone()),
            source: ImportSource::PgPass,
            ..Default::default()
        });
    }
    out
}

/// Imports `postgresExplorer.connections` from a VS Code `settings.json`.
/// Passwords live in VS Code's secret storage and cannot be read.
pub fn import_vscode_settings(raw: &str) -> Result<Vec<ImportedConnection>, HubError> {
    let root: Value = serde_json::from_str(&strip_jsonc(raw))?;
    let Some(list) = root
        .get("postgresExplorer.connections")
        .and_then(Value::as_array)
    else {
        return Ok(Vec::new());
    };
    let text = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let port = |v: &Value| {
        v.get("port")
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
    };
    Ok(list
        .iter()
        .filter_map(|c| {
            let host = text(c, "host")?;
            let ssh = c
                .get("ssh")
                .filter(|s| s.get("enabled").and_then(Value::as_bool) == Some(true));
            Some(ImportedConnection {
                name: text(c, "name").unwrap_or_else(|| host.clone()),
                group: text(c, "group"),
                port: port(c),
                database: text(c, "database"),
                username: text(c, "username"),
                sslmode: text(c, "sslmode"),
                ssh_host: ssh.and_then(|s| text(s, "host")),
                ssh_port: ssh.and_then(port),
                ssh_user: ssh.and_then(|s| text(s, "username")),
                ssh_identity_file: ssh.and_then(|s| text(s, "privateKeyPath")),
                read_only: c.get("readOnlyMode").and_then(Value::as_bool) == Some(true),
                host: Some(host),
                source: ImportSource::VsCode,
            })
        })
        .collect())
}

/// Adds `connection` to the shared config as a new profile. Returns the profile
/// name, or `None` when a profile for the same server, database and user already
/// exists.
pub fn save_imported_profile(
    config_path: &Path,
    connection: &ImportedConnection,
) -> Result<Option<String>, HubError> {
    let existing = if config_path.exists() {
        nexql_conn::load_path_migrated(config_path)?.0
    } else {
        nexql_conn::ConfigFile::default()
    };
    let same = existing.profiles.values().any(|p| {
        p.host == connection.host
            && p.port.unwrap_or(5432) == connection.port.unwrap_or(5432)
            && p.dbname == connection.database
            && p.user == connection.username
    });
    if same {
        return Ok(None);
    }
    let mut name = connection.name.clone();
    let mut n = 2;
    while existing.profiles.contains_key(&name) {
        name = format!("{} ({n})", connection.name);
        n += 1;
    }
    load_and_update_profile_lossless(
        config_path,
        &name,
        &SharedProfileUpdate {
            host: connection.host.clone(),
            port: connection.port,
            dbname: connection.database.clone(),
            user: connection.username.clone(),
            sslmode: connection.sslmode.clone(),
            access_mode: connection.read_only.then(|| "read".to_string()),
            folder: connection.group.clone(),
            desktop_ssh: connection.ssh_host.clone().map(|host| SshProfile {
                host,
                port: connection.ssh_port,
                user: connection.ssh_user.clone(),
                identity_file: connection.ssh_identity_file.clone(),
                jump: None,
            }),
            ..Default::default()
        },
    )?;
    Ok(Some(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_pgpass_without_copying_passwords() {
        let raw =
            "# comment\ndb.internal:5432:app:alice:s3cr\\:et\n*:*:*:bob:x\nhost:6432:*:carol:y\n";
        let parsed = import_pgpass(raw);
        let names: Vec<&str> = parsed.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["alice@db.internal/app", "carol@host/postgres"]);
        assert!(!format!("{parsed:?}").contains("s3cr"));
    }

    #[test]
    fn imports_vscode_connections_and_saves_them_once() {
        let raw = r#"{
            // user settings
            "postgresExplorer.connections": [
                {"id": "1", "name": "Prod", "host": "db", "port": 5432, "username": "ro",
                 "database": "claims", "readOnlyMode": true, "group": "Health",
                 "ssh": {"enabled": true, "host": "bastion", "port": 22, "username": "j",
                         "privateKeyPath": "~/.ssh/id"}},
            ],
        }"#;
        let parsed = import_vscode_settings(raw).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].ssh_host.as_deref(), Some("bastion"));
        assert!(parsed[0].read_only);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(
            save_imported_profile(&path, &parsed[0]).unwrap(),
            Some("Prod".into())
        );
        assert_eq!(save_imported_profile(&path, &parsed[0]).unwrap(), None);
        let (config, _) = nexql_conn::load_path_migrated(&path).unwrap();
        assert_eq!(config.profiles["Prod"].access_mode.as_deref(), Some("read"));
        let desktop = crate::interop::read_desktop_profile(&path, "Prod").unwrap();
        assert_eq!(desktop.ssh.unwrap().host, "bastion");
    }

    #[test]
    fn imports_pgadmin_servers_json() {
        let raw = r#"{
            "Servers": {
                "1": {
                    "Name": "Prod Claims",
                    "Group": "Healthcare",
                    "Host": "db.prod.internal",
                    "Port": 5432,
                    "MaintenanceDB": "claims",
                    "Username": "dba_ro",
                    "SSLMode": "verify-full",
                    "UseSSHTunnel": 1,
                    "TunnelHost": "bastion.internal",
                    "TunnelPort": 22,
                    "TunnelUsername": "jump"
                }
            }
        }"#;
        let parsed = import_pgadmin_servers_json(raw).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "Prod Claims");
        assert_eq!(parsed[0].group.as_deref(), Some("Healthcare"));
        assert_eq!(parsed[0].ssh_host.as_deref(), Some("bastion.internal"));
        assert_eq!(parsed[0].ssh_port, Some(22));
    }

    #[test]
    fn imports_pg_service_conf() {
        let raw = r#"
# comment
[analytics]
host=analytics.internal
port=6432
dbname=warehouse
user=reader
sslmode=require
"#;
        let parsed = import_pg_service_conf(raw);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "analytics");
        assert_eq!(parsed[0].port, Some(6432));
        assert_eq!(parsed[0].database.as_deref(), Some("warehouse"));
    }

    #[test]
    fn imports_dbeaver_postgresql_only() {
        let raw = r#"{
            "connections": {
                "pg1": {
                    "provider": "postgresql",
                    "name": "Local PG",
                    "folder": "Dev",
                    "configuration": {
                        "host": "127.0.0.1",
                        "port": "5432",
                        "database": "app",
                        "user": "postgres"
                    }
                },
                "my1": {
                    "provider": "mysql",
                    "name": "Ignored MySQL",
                    "configuration": { "host": "localhost" }
                }
            }
        }"#;
        let parsed = import_dbeaver_data_sources_json(raw).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "Local PG");
        assert_eq!(parsed[0].port, Some(5432));
    }

    #[test]
    fn imports_database_url_without_leaking_password() {
        let parsed = import_database_url(
            "neon-ro",
            "postgresql://analyst:secret123@ep-cool-pooler.neon.tech:5432/neondb?sslmode=verify-full",
        )
        .unwrap();
        assert_eq!(parsed.host.as_deref(), Some("ep-cool-pooler.neon.tech"));
        assert_eq!(parsed.database.as_deref(), Some("neondb"));
        assert_eq!(parsed.sslmode.as_deref(), Some("verify-full"));
    }

    #[test]
    fn imports_env_file_urls_without_leaking_passwords() {
        let raw = r#"
# comment
PORT=3000
export DATABASE_URL="postgresql://app:s3cret@db.internal:5432/orders?sslmode=require"
ANALYTICS_DATABASE_URL='postgres://ro:pw@analytics.internal:6432/warehouse'
"#;
        let parsed = import_env_file(raw);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "orders");
        assert_eq!(parsed[0].host.as_deref(), Some("db.internal"));
        assert_eq!(parsed[0].sslmode.as_deref(), Some("require"));
        assert_eq!(parsed[1].name, "analytics");
        assert_eq!(parsed[1].port, Some(6432));
        assert!(!format!("{parsed:?}").contains("s3cret"));
    }

    #[test]
    fn pgadmin_export_tolerates_loose_fields() {
        assert!(import_pgadmin_servers_json(r#"{"Groups": {}}"#).is_err());
        let raw = r#"{
            "Servers": {
                "7": "not an object",
                "2": {"Host": "a.internal", "Port": "5433", "UseSSHTunnel": "true",
                      "TunnelHost": "j1", "TunnelPort": "2222", "TunnelUsername": "u1"},
                "3": {"Name": "  ", "Host": "b.internal", "Port": 70000,
                      "UseSSHTunnel": "false", "TunnelHost": "j2"},
                "4": {"Name": "Zed", "Host": "c.internal", "UseSSHTunnel": 0,
                      "TunnelHost": "j3", "Port": 6432},
                "5": {"Name": "Yes", "UseSSHTunnel": "1", "TunnelHost": "j4"},
                "6": {"Name": "Flag", "UseSSHTunnel": true, "TunnelHost": "j5", "TunnelPort": 99999}
            }
        }"#;
        let parsed = import_pgadmin_servers_json(raw).unwrap();
        let by_name = |n: &str| parsed.iter().find(|c| c.name == n).unwrap().clone();
        assert_eq!(parsed.len(), 5, "the non-object server is skipped");
        assert_eq!(by_name("pgadmin-2").port, Some(5433));
        assert_eq!(by_name("pgadmin-2").ssh_port, Some(2222));
        assert_eq!(by_name("pgadmin-3").port, None, "out of range port");
        assert_eq!(by_name("pgadmin-3").ssh_host, None, "tunnel off");
        assert_eq!(by_name("Zed").ssh_host, None, "numeric 0 is off");
        assert_eq!(by_name("Zed").port, Some(6432));
        assert_eq!(by_name("Yes").ssh_host.as_deref(), Some("j4"));
        assert_eq!(by_name("Flag").ssh_host.as_deref(), Some("j5"));
        assert_eq!(by_name("Flag").ssh_port, None, "out of range tunnel port");
    }

    #[test]
    fn pg_service_conf_skips_blank_values_and_unknown_keys() {
        let raw = "orphan=1\n; note\n[]\n[one]\nhost=\nport=nope\napplication_name=x\nhost=db.one\n[two]\n";
        let parsed = import_pg_service_conf(raw);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "one");
        assert_eq!(parsed[0].host.as_deref(), Some("db.one"));
        assert_eq!(parsed[0].port, None);
        assert_eq!(parsed[1].name, "two");
        assert_eq!(parsed[1].host, None);
        assert_eq!(parsed[1].source, ImportSource::PgServiceConf);
    }

    #[test]
    fn dbeaver_names_fall_back_to_the_entry_id_and_bad_files_fail() {
        assert!(import_dbeaver_data_sources_json("{}").is_err());
        let raw = r#"{"connections": {
            "abc-1": {"provider": "PostgreSQL", "configuration": {"host": "h", "port": 70000}},
            "abc-2": "not an object"
        }}"#;
        let parsed = import_dbeaver_data_sources_json(raw).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "abc-1", "no name: the id is used");
        assert_eq!(parsed[0].port, None);
        assert_eq!(parsed[0].group, None);
    }

    #[test]
    fn env_file_names_repeat_and_skip_what_is_not_a_url() {
        let raw = "\
NOT_A_PAIR
REPORTING=postgres://u:p@rep.internal:5432/rep
HOSTONLY=postgres://u@host.only:5432
BROKEN=postgres://h:notaport/db
DATABASE_URL=postgres://h1:5432/app
DATABASE_URL=postgres://h2:5432/app
";
        let parsed = import_env_file(raw);
        let names: Vec<&str> = parsed.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["rep", "host.only", "app", "app-2"]);
        assert!(parsed.iter().all(|c| c.source == ImportSource::EnvFile));
    }

    #[test]
    fn pgpass_rejects_short_lines_and_duplicates_and_bad_ports() {
        let raw = "db:5432:app\nhost:abc:app:alice:pw\nhost:5432:app:alice:pw\nhost:5432:app:alice:again\n";
        let parsed = import_pgpass(raw);
        assert_eq!(parsed.len(), 1, "short line and duplicate are dropped");
        assert_eq!(parsed[0].port, None, "a bad port is kept as unknown");
        assert_eq!(parsed[0].source, ImportSource::PgPass);
        assert_eq!(
            pgpass_fields(r"a\:b:c\\d:e\"),
            vec!["a:b".to_string(), r"c\d".to_string(), "e".to_string()]
        );
    }

    #[test]
    fn vscode_settings_without_connections_or_hosts() {
        assert!(import_vscode_settings("{}").unwrap().is_empty());
        let raw = r#"{"postgresExplorer.connections": [
            {"name": "no host"},
            {"host": "h", "ssh": {"enabled": false, "host": "nope"}, "port": 70000}
        ]}"#;
        let parsed = import_vscode_settings(raw).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "h", "name falls back to the host");
        assert_eq!(parsed[0].ssh_host, None, "disabled tunnels are ignored");
        assert_eq!(parsed[0].port, None);
        assert!(!parsed[0].read_only);
    }

    #[test]
    fn a_taken_profile_name_gets_a_numbered_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let other = ImportedConnection {
            name: "Prod".into(),
            host: Some("other.internal".into()),
            database: Some("claims".into()),
            username: Some("ro".into()),
            ..Default::default()
        };
        assert_eq!(
            save_imported_profile(&path, &other).unwrap(),
            Some("Prod".into())
        );
        let same_name_new_server = ImportedConnection {
            host: Some("db.internal".into()),
            ..other.clone()
        };
        assert_eq!(
            save_imported_profile(&path, &same_name_new_server).unwrap(),
            Some("Prod (2)".into())
        );
        let (config, _) = nexql_conn::load_path_migrated(&path).unwrap();
        assert!(config.profiles.contains_key("Prod (2)"));
    }
}
