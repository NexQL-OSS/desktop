//! Turns a `config.toml` profile into live connections: credentials, access
//! ceiling, pooler mode, proxy and SSH tunnel.

use std::path::{Path, PathBuf};

use nexql_conn::{
    ConnectionParams, ProfileConfig, params_from_url, resolve_profile,
    resolve_stored_profile_password,
};
use nexql_desktop_engine::{
    ActiveQueryRegistry, EngineError, PinnedSession, PoolerMode, ProxyConfig, ProxyKind,
    ProxyPassword, SshAuthMethod, SshHop, SshPassphrase, SshTunnelConfig, default_known_hosts_path,
    open_proxy_forward, open_ssh_tunnel_via,
};
use nexql_hub::paths::expand_home;
use nexql_hub::{DesktopProfile, ProxyProfile, SshProfile};
use nexql_policy::AccessMode;

use crate::cloud_login;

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

/// The keyring entry that holds the proxy password of `profile`.
pub fn proxy_secret_name(profile: &str) -> String {
    format!("proxy-password-{profile}")
}

/// Turns the saved proxy settings into ones that can be dialled. `typed` is a
/// password from the open form, used instead of the stored one. Blocks on the
/// keyring.
fn proxy_config(
    profile: &str,
    proxy: &ProxyProfile,
    typed: Option<String>,
) -> Result<ProxyConfig, String> {
    let kind = ProxyKind::parse(&proxy.kind)
        .ok_or_else(|| format!("Unknown proxy type \"{}\".", proxy.kind))?;
    let password = match (typed, &proxy.credential_provider) {
        (Some(typed), _) => Some(typed),
        (None, Some(provider)) => Some(
            resolve_stored_profile_password(
                &proxy_secret_name(profile),
                proxy.password_file.as_deref().map(Path::new),
                Some(provider),
            )
            .map_err(|_| {
                "The saved proxy password could not be read. Edit the connection and type it again."
                    .to_string()
            })?,
        ),
        (None, None) => None,
    };
    Ok(ProxyConfig {
        kind,
        host: proxy.host.clone(),
        port: proxy.port.unwrap_or(match kind {
            ProxyKind::Socks5 => 1080,
            ProxyKind::Http => 8080,
        }),
        user: proxy.user.clone(),
        password: password.map(ProxyPassword::new),
    })
}

/// Finds the password of `profile`. Runs its `password_command`, if it has
/// one, or talks to the keyring.
async fn resolve_params(name: String, profile: ProfileConfig) -> Result<ConnectionParams, String> {
    tokio::task::spawn_blocking(move || {
        let profile = cloud_login::enforce_tls(&profile)?.unwrap_or(profile);
        resolve_profile(&name, &profile).map_err(|e| cloud_login::explain(&profile, &e))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// `params` of an open session, for another program or pool that is about to
/// connect with them. Login tokens live for minutes, so a profile with a
/// `password_command` is asked again; other passwords stay as they are.
pub async fn refresh_login(
    name: &str,
    profile: Option<&ProfileConfig>,
    mut params: ConnectionParams,
) -> Result<ConnectionParams, String> {
    let Some(profile) = profile.filter(|p| p.password_command.is_some()) else {
        return Ok(params);
    };
    let fresh = resolve_params(name.to_string(), profile.clone()).await?;
    if fresh.password.is_some() {
        params.password = fresh.password;
        if params.url.is_some() {
            params.url = fresh.url;
        }
    }
    Ok(params)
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
    ssh: Option<SshProfile>,
    proxy: Option<ProxyConfig>,
    confirmed_fingerprints: Vec<String>,
    ssh_passphrase: Option<SshPassphrase>,
    statement_timeout_ms: Option<u32>,
}

impl Target {
    async fn resolve(request: ConnectRequest) -> Result<Self, ConnectError> {
        Self::resolve_with(request, None).await
    }

    async fn resolve_with(
        request: ConnectRequest,
        proxy_password: Option<String>,
    ) -> Result<Self, ConnectError> {
        let ConnectRequest {
            name,
            profile,
            desktop,
            confirmed_fingerprints,
            ssh_passphrase,
            database,
        } = request;
        let proxy = match desktop.proxy {
            Some(proxy) => {
                let name = name.clone();
                tokio::task::spawn_blocking(move || proxy_config(&name, &proxy, proxy_password))
                    .await
                    .map_err(|e| ConnectError::Failed(e.to_string()))?
                    .map(Some)
                    .map_err(ConnectError::Failed)?
            }
            None => None,
        };
        let statement_timeout_ms = profile.statement_timeout_ms.filter(|&ms| ms > 0);
        let params = resolve_params(name, profile)
            .await
            .map_err(ConnectError::Failed)?;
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
            ssh: desktop.ssh,
            proxy,
            confirmed_fingerprints,
            ssh_passphrase,
            statement_timeout_ms,
        })
    }

    async fn open(&self, registry: ActiveQueryRegistry) -> Result<PinnedSession, ConnectError> {
        let session = open_one(
            &self.params,
            self.pooler,
            self.ssh.as_ref(),
            self.proxy.as_ref(),
            &self.confirmed_fingerprints,
            self.ssh_passphrase.as_ref(),
            registry,
        )
        .await?;
        if let Some(ms) = self.statement_timeout_ms {
            session.apply_statement_timeout(ms).await?;
        }
        Ok(session)
    }
}

/// Connects once with `request` and reports the server version, for the
/// connection editor's Test button. Nothing is kept open. `proxy_password` is
/// one typed in the form and not saved yet.
pub async fn test_connection(
    request: ConnectRequest,
    proxy_password: Option<String>,
) -> Result<String, ConnectError> {
    let session = Target::resolve_with(request, proxy_password)
        .await?
        .open(ActiveQueryRegistry::default())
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
    proxy: Option<&ProxyConfig>,
    confirmed: &[String],
    passphrase: Option<&SshPassphrase>,
    registry: ActiveQueryRegistry,
) -> Result<PinnedSession, ConnectError> {
    if ssh.is_none() && proxy.is_none() {
        return Ok(PinnedSession::connect(params.clone(), pooler, registry).await?);
    }
    let params = split_url(params.clone()).map_err(ConnectError::Failed)?;
    let Some(ssh) = ssh else {
        let forward = match proxy {
            Some(proxy) => {
                let host = params.host.clone().unwrap_or_else(|| "127.0.0.1".into());
                let port = params.port.unwrap_or(5432);
                Some(open_proxy_forward(proxy.clone(), host, port).await?)
            }
            None => None,
        };
        return Ok(PinnedSession::connect_with_tunnel(params, pooler, registry, forward).await?);
    };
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
    // With both, the proxy carries the SSH connection.
    let tunnel = open_ssh_tunnel_via(config, proxy).await?;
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
    fn proxy_settings_get_default_ports_and_the_typed_password() {
        let mut proxy = ProxyProfile {
            kind: "socks5".into(),
            host: "gate".into(),
            user: Some("bob".into()),
            ..Default::default()
        };
        let config = proxy_config("p", &proxy, Some("typed".into())).unwrap();
        assert_eq!((config.kind, config.port), (ProxyKind::Socks5, 1080));
        assert_eq!(
            config.password.as_ref().map(ProxyPassword::expose),
            Some("typed")
        );
        proxy.kind = "http".into();
        let config = proxy_config("p", &proxy, None).unwrap();
        assert_eq!((config.kind, config.port), (ProxyKind::Http, 8080));
        assert!(config.password.is_none());
        proxy.kind = "ftp".into();
        assert!(proxy_config("p", &proxy, None).is_err());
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
