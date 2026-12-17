//! Turns a `config.toml` profile into live connections: credentials, access
//! ceiling, pooler mode and SSH tunnel.

use std::path::{Path, PathBuf};

use nexql_conn::{ConnectionParams, ProfileConfig, params_from_url, resolve_profile};
use nexql_desktop_engine::{
    ActiveQueryRegistry, EngineError, PinnedSession, PoolerMode, SshAuthMethod, SshHop,
    SshPassphrase, SshTunnelConfig, default_known_hosts_path, open_ssh_tunnel,
};
use nexql_hub::paths::expand_home;
use nexql_hub::{DesktopProfile, SshProfile};
use nexql_policy::AccessMode;

/// The highest access mode a profile lets the user switch to. A value we do not
/// understand is treated as read-only.
pub fn access_ceiling(access_mode: Option<&str>) -> AccessMode {
    match access_mode.map(str::parse::<AccessMode>) {
        None => AccessMode::Admin,
        Some(Ok(mode)) => mode,
        Some(Err(_)) => AccessMode::Read,
    }
}

fn rank(mode: AccessMode) -> u8 {
    match mode {
        AccessMode::Read => 0,
        AccessMode::Write => 1,
        AccessMode::Admin => 2,
    }
}

/// The mode the toggle moves to: one step up, wrapping to READ at the ceiling.
pub fn next_mode(current: AccessMode, ceiling: AccessMode) -> AccessMode {
    let next = match current {
        AccessMode::Read => AccessMode::Write,
        AccessMode::Write => AccessMode::Admin,
        AccessMode::Admin => AccessMode::Read,
    };
    if rank(next) > rank(ceiling) {
        AccessMode::Read
    } else {
        next
    }
}

/// `mode`, or the ceiling when that is lower.
pub fn limit_mode(mode: AccessMode, ceiling: AccessMode) -> AccessMode {
    if rank(mode) > rank(ceiling) {
        ceiling
    } else {
        mode
    }
}

pub fn mode_label(mode: AccessMode) -> &'static str {
    match mode {
        AccessMode::Read => "READ",
        AccessMode::Write => "WRITE",
        AccessMode::Admin => "ADMIN",
    }
}

pub fn pooler_mode(raw: Option<&str>) -> PoolerMode {
    match raw {
        Some("session") => PoolerMode::Session,
        Some("transaction") => PoolerMode::Transaction,
        _ => PoolerMode::Auto,
    }
}

/// Parses a jump host written as `[user@]host[:port]`.
fn parse_jump(raw: &str, default_user: &str) -> Result<(String, String, u16), String> {
    let (user, rest) = match raw.rsplit_once('@') {
        Some((user, rest)) => (user.to_string(), rest),
        None => (default_user.to_string(), raw),
    };
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) => (
            host,
            port.parse()
                .map_err(|_| format!("jump host \"{raw}\" has an invalid port"))?,
        ),
        None => (rest, 22),
    };
    if host.is_empty() {
        return Err(format!("jump host \"{raw}\" has no host name"));
    }
    Ok((user, host.to_string(), port))
}

/// A tunnel replaces the port we dial, so a URL profile is first split into
/// its parts.
fn split_url(params: ConnectionParams) -> Result<ConnectionParams, String> {
    let Some(url) = params.url.as_deref() else {
        return Ok(params);
    };
    let parsed = params_from_url(url).map_err(|e| e.to_string())?;
    Ok(ConnectionParams {
        engine: params.engine,
        host: params.host.or(parsed.host),
        port: params.port.or(parsed.port),
        dbname: params.dbname.or(parsed.dbname),
        user: params.user.or(parsed.user),
        password: params.password.or(parsed.password),
        sslmode: params.sslmode.or(parsed.sslmode),
        sslcert: params.sslcert.or(parsed.sslcert),
        sslkey: params.sslkey.or(parsed.sslkey),
        sslrootcert: params.sslrootcert.or(parsed.sslrootcert),
        url: None,
    })
}

pub fn tunnel_config(
    ssh: &SshProfile,
    params: &ConnectionParams,
    home: &Path,
    default_user: &str,
    confirmed_fingerprints: Vec<String>,
    passphrase: Option<SshPassphrase>,
) -> Result<SshTunnelConfig, String> {
    let user = ssh.user.clone().unwrap_or_else(|| default_user.to_string());
    let auth = match &ssh.identity_file {
        Some(path) => SshAuthMethod::PrivateKey {
            path: expand_home(path, home),
            passphrase,
        },
        None => SshAuthMethod::Agent,
    };
    let jump = match &ssh.jump {
        Some(raw) => {
            let (jump_user, host, port) = parse_jump(raw, &user)?;
            Some(SshHop {
                host,
                port,
                user: jump_user,
                auth: auth.clone(),
            })
        }
        None => None,
    };
    Ok(SshTunnelConfig {
        server: SshHop {
            host: ssh.host.clone(),
            port: ssh.port.unwrap_or(22),
            user,
            auth,
        },
        jump,
        target_pg_host: params.host.clone().unwrap_or_else(|| "127.0.0.1".into()),
        target_pg_port: params.port.unwrap_or(5432),
        known_hosts_path: default_known_hosts_path(home),
        confirmed_fingerprints,
    })
}

#[derive(Debug, Clone)]
pub enum ConnectError {
    /// The SSH server is new to us; the user has to confirm its key.
    UnknownHost {
        host: String,
        port: u16,
        fingerprint: String,
    },
    /// The SSH key is encrypted and not in `ssh-agent`; ask for its
    /// passphrase. `wrong` is set when the one given did not decrypt it.
    KeyPassphrase {
        key_path: PathBuf,
        wrong: bool,
    },
    Failed(String),
}

impl From<EngineError> for ConnectError {
    fn from(err: EngineError) -> Self {
        match err {
            EngineError::SshUnknownHost {
                host,
                port,
                fingerprint,
            } => Self::UnknownHost {
                host,
                port,
                fingerprint,
            },
            EngineError::SshKeyPassphrase { key_path, wrong } => {
                Self::KeyPassphrase { key_path, wrong }
            }
            other => Self::Failed(other.to_string()),
        }
    }
}

/// Two connections: one runs the user's SQL, the other serves the explorer,
/// dashboard and cancel requests while that SQL is still running.
pub struct Opened {
    pub session: PinnedSession,
    pub meta: PinnedSession,
}

#[derive(Clone)]
pub struct ConnectRequest {
    pub name: String,
    pub profile: ProfileConfig,
    pub desktop: DesktopProfile,
    pub confirmed_fingerprints: Vec<String>,
    /// Passphrase the user typed for this profile's SSH key, held in memory only.
    pub ssh_passphrase: Option<SshPassphrase>,
    /// Another database on the same server, instead of the profile's own.
    pub database: Option<String>,
}

pub async fn open(
    request: ConnectRequest,
    registry: ActiveQueryRegistry,
) -> Result<Opened, ConnectError> {
    let target = Target::resolve(request).await?;
    let session = target.open(registry.clone()).await?;
    let meta = target.open(registry).await?;
    Ok(Opened { session, meta })
}

/// One session for `request`, with nothing else opened: a schema diff's
/// other side.
pub async fn open_single(
    request: ConnectRequest,
    registry: ActiveQueryRegistry,
) -> Result<PinnedSession, ConnectError> {
    Target::resolve(request).await?.open(registry).await
}

/// Where a request connects, with the password already resolved.
struct Target {
    params: ConnectionParams,
    pooler: PoolerMode,
    desktop: DesktopProfile,
    confirmed_fingerprints: Vec<String>,
    ssh_passphrase: Option<SshPassphrase>,
}

impl Target {
    async fn resolve(request: ConnectRequest) -> Result<Self, ConnectError> {
        let ConnectRequest {
            name,
            profile,
            desktop,
            confirmed_fingerprints,
            ssh_passphrase,
            database,
        } = request;
        // May run `password_command` or talk to the keyring.
        let params = tokio::task::spawn_blocking(move || resolve_profile(&name, &profile))
            .await
            .map_err(|e| ConnectError::Failed(e.to_string()))?
            .map_err(|e| ConnectError::Failed(e.to_string()))?;
        let params = match database {
            Some(database) => ConnectionParams {
                dbname: Some(database),
                ..split_url(params).map_err(ConnectError::Failed)?
            },
            None => params,
        };
        Ok(Self {
            params,
            pooler: pooler_mode(desktop.pooler_mode.as_deref()),
            desktop,
            confirmed_fingerprints,
            ssh_passphrase,
        })
    }

    async fn open(&self, registry: ActiveQueryRegistry) -> Result<PinnedSession, ConnectError> {
        open_one(
            &self.params,
            self.pooler,
            self.desktop.ssh.as_ref(),
            &self.confirmed_fingerprints,
            self.ssh_passphrase.as_ref(),
            registry,
        )
        .await
    }
}

/// Connects once with `request` and reports the server version, for the
/// connection editor's Test button. Nothing is kept open.
pub async fn test_connection(request: ConnectRequest) -> Result<String, ConnectError> {
    let ConnectRequest {
        name,
        profile,
        desktop,
        confirmed_fingerprints,
        ssh_passphrase,
        database: _,
    } = request;
    let params = tokio::task::spawn_blocking(move || resolve_profile(&name, &profile))
        .await
        .map_err(|e| ConnectError::Failed(e.to_string()))?
        .map_err(|e| ConnectError::Failed(e.to_string()))?;
    let session = open_one(
        &params,
        pooler_mode(desktop.pooler_mode.as_deref()),
        desktop.ssh.as_ref(),
        &confirmed_fingerprints,
        ssh_passphrase.as_ref(),
        ActiveQueryRegistry::default(),
    )
    .await?;
    let rows = session
        .query_rows("SELECT version()")
        .await
        .map_err(|e| ConnectError::Failed(e.to_string()))?;
    Ok(rows
        .into_iter()
        .next()
        .and_then(|row| row.into_iter().next().flatten())
        .unwrap_or_else(|| "PostgreSQL".to_string()))
}

async fn open_one(
    params: &ConnectionParams,
    pooler: PoolerMode,
    ssh: Option<&SshProfile>,
    confirmed: &[String],
    passphrase: Option<&SshPassphrase>,
    registry: ActiveQueryRegistry,
) -> Result<PinnedSession, ConnectError> {
    let Some(ssh) = ssh else {
        return Ok(PinnedSession::connect(params.clone(), pooler, registry).await?);
    };
    let params = split_url(params.clone()).map_err(ConnectError::Failed)?;
    let home = nexql_hub::paths::home_dir().unwrap_or_default();
    let user = nexql_hub::paths::os_user().unwrap_or_default();
    let config = tunnel_config(
        ssh,
        &params,
        &home,
        &user,
        confirmed.to_vec(),
        passphrase.cloned(),
    )
    .map_err(ConnectError::Failed)?;
    let tunnel = open_ssh_tunnel(config).await?;
    Ok(PinnedSession::connect_with_tunnel(params, pooler, registry, Some(tunnel)).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_toggle_never_passes_the_profile_ceiling() {
        let read_only = access_ceiling(Some("read"));
        assert_eq!(next_mode(AccessMode::Read, read_only), AccessMode::Read);
        let write = access_ceiling(Some("write"));
        assert_eq!(next_mode(AccessMode::Read, write), AccessMode::Write);
        assert_eq!(next_mode(AccessMode::Write, write), AccessMode::Read);
        assert_eq!(access_ceiling(None), AccessMode::Admin);
        assert_eq!(access_ceiling(Some("everything")), AccessMode::Read);
    }

    #[test]
    fn ssh_settings_become_a_tunnel_with_a_jump_host() {
        let ssh = SshProfile {
            host: "db-gate".into(),
            port: None,
            user: Some("deploy".into()),
            identity_file: Some("~/.ssh/id_ed25519".into()),
            jump: Some("hop@bastion.example:2222".into()),
        };
        let params = split_url(ConnectionParams {
            url: Some("postgres://app@pg.internal:6432/orders".into()),
            ..Default::default()
        })
        .unwrap();
        let config = tunnel_config(
            &ssh,
            &params,
            Path::new("/home/u"),
            "u",
            vec![],
            Some(SshPassphrase::new("typed-by-user".into())),
        )
        .unwrap();
        assert_eq!(config.server.port, 22);
        assert_eq!(config.target_pg_host, "pg.internal");
        assert_eq!(config.target_pg_port, 6432);
        let jump = config.jump.clone().unwrap();
        assert_eq!((jump.user.as_str(), jump.port), ("hop", 2222));
        assert!(matches!(
            config.server.auth,
            SshAuthMethod::PrivateKey { ref path, ref passphrase }
                if path == Path::new("/home/u/.ssh/id_ed25519")
                    && passphrase.as_ref().map(SshPassphrase::expose) == Some("typed-by-user")
        ));
        // The jump host uses the same key, so it gets the same passphrase.
        assert!(matches!(
            jump.auth,
            SshAuthMethod::PrivateKey {
                passphrase: Some(_),
                ..
            }
        ));
        assert!(!format!("{:?}", config.server).contains("typed-by-user"));
        assert!(parse_jump("host:abc", "u").is_err());
    }
}
