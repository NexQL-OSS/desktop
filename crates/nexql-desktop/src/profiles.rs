//! Turns a `config.toml` profile into live connections: credentials, access
//! ceiling, pooler mode, proxy and SSH tunnel.

use std::path::{Path, PathBuf};

use nexql_conn::{
    ConfigFile, ConnectionParams, ProfileConfig, ResolveInputs, params_from_url,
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
        ssh: params.ssh,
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

/// Where libpq keeps saved passwords on Windows. The shared crate looks only at
/// `$HOME/.pgpass`, which still comes first when it is there.
fn windows_pgpass(home: Option<PathBuf>, appdata: Option<PathBuf>) -> Option<PathBuf> {
    home.map(|dir| dir.join(".pgpass"))
        .filter(|file| file.is_file())
        .or_else(|| appdata.map(|dir| dir.join("postgresql").join("pgpass.conf")))
}

/// `resolve_profile` of the shared crate, reading passwords from `pgpass`.
fn resolve_with_pgpass(
    name: &str,
    profile: &ProfileConfig,
    pgpass: Option<PathBuf>,
) -> Result<ConnectionParams, nexql_conn::ConnError> {
    let mut config = ConfigFile::default();
    config.profiles.insert(name.to_string(), profile.clone());
    let inputs = ResolveInputs {
        profile_names: vec![name.to_string()],
        config: Some(config),
        pgpass_path: pgpass,
        ..Default::default()
    };
    Ok(nexql_conn::resolve(&inputs)?.params)
}

/// Finds the password of `profile`. Runs its `password_command`, if it has
/// one, or talks to the keyring.
async fn resolve_params(name: String, profile: ProfileConfig) -> Result<ConnectionParams, String> {
    tokio::task::spawn_blocking(move || {
        let profile = cloud_login::enforce_tls(&profile)?.unwrap_or(profile);
        let folder = |name| std::env::var_os(name).map(PathBuf::from);
        // None: the shared crate's own place, `$HOME/.pgpass`.
        let pgpass = cfg!(windows)
            .then(|| windows_pgpass(folder("HOME"), folder("APPDATA")))
            .flatten();
        resolve_with_pgpass(&name, &profile, pgpass).map_err(|e| cloud_login::explain(&profile, &e))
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
    /// Instead of `~/.ssh/known_hosts`.
    known_hosts: Option<PathBuf>,
    proxy: Option<ProxyConfig>,
    confirmed_fingerprints: Vec<String>,
    ssh_passphrase: Option<SshPassphrase>,
    statement_timeout_ms: Option<u32>,
}

/// The tunnel to open for `params`, and its own `known_hosts` file if it has
/// one. nexql-mcp's settings are taken out of `params`: this app opens the
/// tunnel itself, and a pool that is given `params` later must not add a second.
fn take_tunnel(
    params: &mut ConnectionParams,
    own: Option<SshProfile>,
) -> (Option<SshProfile>, Option<PathBuf>) {
    let Some(shared) = params.ssh.take() else {
        return (own, None);
    };
    let key = shared.key.map(|key| key.to_string_lossy().into_owned());
    let ssh = match own {
        // Read from the same settings, where the path may hold a `${VAR}`.
        Some(own) if own.identity_file.as_ref().is_some_and(|k| k.contains("${")) => SshProfile {
            identity_file: key,
            ..own
        },
        Some(own) => own,
        None => SshProfile {
            host: shared.host,
            port: Some(shared.port),
            user: Some(shared.user),
            identity_file: key,
            jump: None,
        },
    };
    (Some(ssh), shared.known_hosts)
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
        let mut params = params;
        let (ssh, known_hosts) = take_tunnel(&mut params, desktop.ssh);
        Ok(Self {
            params,
            pooler: pooler_mode(desktop.pooler_mode.as_deref()),
            ssh,
            known_hosts,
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
            self.ssh
                .as_ref()
                .map(|ssh| (ssh, self.known_hosts.as_deref())),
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
    ssh: Option<(&SshProfile, Option<&Path>)>,
    proxy: Option<&ProxyConfig>,
    confirmed: &[String],
    passphrase: Option<&SshPassphrase>,
    registry: ActiveQueryRegistry,
) -> Result<PinnedSession, ConnectError> {
    if ssh.is_none() && proxy.is_none() {
        return Ok(PinnedSession::connect(params.clone(), pooler, registry).await?);
    }
    let params = split_url(params.clone()).map_err(ConnectError::Failed)?;
    let Some((ssh, known_hosts)) = ssh else {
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
    let mut config = tunnel_config(
        ssh,
        &params,
        &home,
        &user,
        confirmed.to_vec(),
        passphrase.cloned(),
    )
    .map_err(ConnectError::Failed)?;
    if let Some(known_hosts) = known_hosts {
        config.known_hosts_path = known_hosts.to_path_buf();
    }
    // With both, the proxy carries the SSH connection.
    let tunnel = open_ssh_tunnel_via(config, proxy).await?;
    Ok(PinnedSession::connect_with_tunnel(params, pooler, registry, Some(tunnel)).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_comes_from_the_windows_pgpass_file() {
        let dir = tempfile::tempdir().unwrap();
        let (home, appdata) = (dir.path().join("home"), dir.path().join("appdata"));
        std::fs::create_dir_all(appdata.join("postgresql")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let theirs = appdata.join("postgresql/pgpass.conf");
        std::fs::write(&theirs, "db.example:5433:*:ada:from\\:appdata\n").unwrap();
        let find = || windows_pgpass(Some(home.clone()), Some(appdata.clone()));
        assert_eq!(find(), Some(theirs));

        let profile = ProfileConfig {
            url: Some("postgres://ada@db.example:5433/shop".into()),
            ..Default::default()
        };
        let password = |file| {
            resolve_with_pgpass("pgpass-test", &profile, file)
                .unwrap()
                .password
        };
        assert_eq!(password(find()).as_deref(), Some("from:appdata"));

        // A `.pgpass` in the home folder is what earlier versions read.
        std::fs::write(home.join(".pgpass"), "*:*:*:*:from-home\n").unwrap();
        assert_eq!(password(find()).as_deref(), Some("from-home"));
        assert_eq!(windows_pgpass(None, None), None);
    }

    use std::time::Duration;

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

    #[test]
    fn modes_follow_the_ceiling_and_wrap_to_read() {
        assert_eq!(
            next_mode(AccessMode::Admin, AccessMode::Admin),
            AccessMode::Read
        );
        assert_eq!(
            next_mode(AccessMode::Write, AccessMode::Write),
            AccessMode::Read
        );
        assert_eq!(
            next_mode(AccessMode::Read, AccessMode::Admin),
            AccessMode::Write
        );
        assert_eq!(
            next_mode(AccessMode::Write, AccessMode::Admin),
            AccessMode::Admin
        );
        assert_eq!(
            limit_mode(AccessMode::Admin, AccessMode::Write),
            AccessMode::Write
        );
        assert_eq!(
            limit_mode(AccessMode::Read, AccessMode::Admin),
            AccessMode::Read
        );
        assert_eq!(mode_label(AccessMode::Read), "READ");
        assert_eq!(mode_label(AccessMode::Write), "WRITE");
        assert_eq!(mode_label(AccessMode::Admin), "ADMIN");
    }

    #[test]
    fn pooler_setting_maps_to_a_mode_with_auto_as_default() {
        assert_eq!(pooler_mode(Some("session")), PoolerMode::Session);
        assert_eq!(pooler_mode(Some("transaction")), PoolerMode::Transaction);
        assert_eq!(pooler_mode(Some("pgbouncer")), PoolerMode::Auto);
        assert_eq!(pooler_mode(None), PoolerMode::Auto);
    }

    #[test]
    fn jump_hosts_default_the_user_and_port_and_reject_empty_hosts() {
        assert_eq!(
            parse_jump("bastion", "me").unwrap(),
            ("me".to_string(), "bastion".to_string(), 22)
        );
        assert_eq!(
            parse_jump("ops@bastion:2200", "me").unwrap(),
            ("ops".to_string(), "bastion".to_string(), 2200)
        );
        assert!(parse_jump(":2222", "me").is_err());
        assert!(parse_jump("ops@", "me").is_err());
    }

    #[test]
    fn a_profile_without_a_url_keeps_its_parts_unchanged() {
        let params = ConnectionParams {
            host: Some("h".into()),
            ..Default::default()
        };
        let same = split_url(params.clone()).unwrap();
        assert_eq!(same.host, params.host);
        assert!(same.url.is_none());
    }

    #[tokio::test]
    async fn an_mcp_profile_with_ssh_settings_never_connects_directly() {
        let request = |ssh: Option<SshProfile>| ConnectRequest {
            name: "tunnel-test".into(),
            profile: ProfileConfig {
                host: Some("db.internal".into()),
                user: Some("app".into()),
                password: Some("x".into()),
                ssh_host: Some("gate".into()),
                ssh_port: Some(2200),
                ssh_user: Some("ada".into()),
                ssh_known_hosts: Some("/keys/known_hosts".into()),
                ..Default::default()
            },
            desktop: DesktopProfile {
                ssh,
                ..Default::default()
            },
            confirmed_fingerprints: vec![],
            ssh_passphrase: None,
            database: Some("other".into()),
        };
        let target = Target::resolve(request(None)).await.unwrap();
        let ssh = target.ssh.unwrap();
        assert_eq!((ssh.host.as_str(), ssh.port), ("gate", Some(2200)));
        assert_eq!(ssh.user.as_deref(), Some("ada"));
        assert_eq!(target.known_hosts, Some("/keys/known_hosts".into()));
        assert_eq!(target.params.ssh, None, "no second tunnel later");

        let own = SshProfile {
            host: "mine".into(),
            ..Default::default()
        };
        let target = Target::resolve(request(Some(own))).await.unwrap();
        assert_eq!(target.ssh.unwrap().host, "mine");
    }

    #[test]
    fn ssh_without_a_key_uses_the_agent_and_no_jump_host() {
        let ssh = SshProfile {
            host: "gate.example".into(),
            port: Some(2200),
            user: None,
            identity_file: None,
            jump: None,
        };
        let params = ConnectionParams {
            host: Some("10.0.0.5".into()),
            port: Some(5433),
            ..Default::default()
        };
        let config = tunnel_config(
            &ssh,
            &params,
            Path::new("/home/u"),
            "fallback",
            vec![],
            None,
        )
        .unwrap();
        assert_eq!(config.server.user, "fallback");
        assert_eq!(config.server.port, 2200);
        assert!(matches!(config.server.auth, SshAuthMethod::Agent));
        assert!(config.jump.is_none());
        assert_eq!(config.target_pg_host, "10.0.0.5");
        assert_eq!(config.target_pg_port, 5433);
        assert_eq!(config.confirmed_fingerprints, Vec::<String>::new());

        // Without a target host or port, the tunnel points at the local defaults.
        let bare = tunnel_config(
            &ssh,
            &ConnectionParams::default(),
            Path::new("/h"),
            "u",
            vec![],
            None,
        )
        .unwrap();
        assert_eq!(bare.target_pg_host, "127.0.0.1");
        assert_eq!(bare.target_pg_port, 5432);
    }

    #[test]
    fn proxy_passwords_come_from_the_typed_value_or_a_password_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("proxy.pw");
        std::fs::write(&file, "from-file\n").unwrap();
        let proxy = ProxyProfile {
            kind: "http".into(),
            host: "gate".into(),
            port: Some(3128),
            user: None,
            credential_provider: Some("file".into()),
            password_file: Some(file.to_string_lossy().into_owned()),
        };
        let config = proxy_config("corp", &proxy, None).unwrap();
        assert_eq!(config.port, 3128);
        assert_eq!(
            config.password.as_ref().map(ProxyPassword::expose),
            Some("from-file")
        );
        // A typed password wins over the stored one.
        let typed = proxy_config("corp", &proxy, Some("typed".into())).unwrap();
        assert_eq!(
            typed.password.as_ref().map(ProxyPassword::expose),
            Some("typed")
        );

        // A stored password that cannot be read gives the friendly message.
        let broken = ProxyProfile {
            password_file: None,
            ..proxy
        };
        let err = proxy_config("corp", &broken, None).unwrap_err();
        assert!(err.contains("could not be read"), "{err}");
        assert_eq!(proxy_secret_name("corp"), "proxy-password-corp");
    }

    #[test]
    fn connect_errors_keep_the_ssh_prompts_apart_from_failures() {
        let unknown: ConnectError = EngineError::SshUnknownHost {
            host: "gate".into(),
            port: 22,
            fingerprint: "SHA256:abc".into(),
        }
        .into();
        assert!(matches!(
            unknown,
            ConnectError::UnknownHost { ref host, port: 22, .. } if host == "gate"
        ));
        let locked: ConnectError = EngineError::SshKeyPassphrase {
            key_path: PathBuf::from("/keys/id"),
            wrong: true,
        }
        .into();
        assert!(matches!(
            locked,
            ConnectError::KeyPassphrase { wrong: true, .. }
        ));
        let other: ConnectError = EngineError::Cancelled.into();
        assert!(matches!(other, ConnectError::Failed(ref m) if m == "query cancelled"));
    }

    #[test]
    fn resolving_a_profile_uses_its_stored_password_and_refresh_is_a_noop_without_a_command() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let profile = ProfileConfig {
            host: Some("127.0.0.1".into()),
            port: Some(5432),
            dbname: Some("shop".into()),
            user: Some("app".into()),
            password: Some("stored-pw".into()),
            ..Default::default()
        };
        let params = rt
            .block_on(resolve_params("prod".into(), profile.clone()))
            .unwrap();
        assert_eq!(params.password.as_deref(), Some("stored-pw"));
        assert_eq!(params.dbname.as_deref(), Some("shop"));

        let untouched = ConnectionParams {
            password: Some("kept".into()),
            ..Default::default()
        };
        let same = rt
            .block_on(refresh_login("prod", Some(&profile), untouched.clone()))
            .unwrap();
        assert_eq!(same.password.as_deref(), Some("kept"));
        let none = rt.block_on(refresh_login("prod", None, untouched)).unwrap();
        assert_eq!(none.password.as_deref(), Some("kept"));
    }

    #[test]
    fn a_password_command_is_asked_again_when_a_login_is_refreshed() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let profile = ProfileConfig {
            host: Some("127.0.0.1".into()),
            password_command: Some("printf refreshed-token".into()),
            ..Default::default()
        };
        let stale = ConnectionParams {
            host: Some("127.0.0.1".into()),
            password: Some("expired-token".into()),
            ..Default::default()
        };
        let fresh = rt
            .block_on(refresh_login("prod", Some(&profile), stale))
            .unwrap();
        assert_eq!(fresh.password.as_deref(), Some("refreshed-token"));
    }

    #[test]
    fn connections_to_closed_ports_fail_with_an_error_not_a_hang() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let params = ConnectionParams {
            host: Some("127.0.0.1".into()),
            port: Some(port),
            user: Some("app".into()),
            dbname: Some("shop".into()),
            ..Default::default()
        };
        let proxy = ProxyConfig {
            kind: ProxyKind::Socks5,
            host: "127.0.0.1".into(),
            port,
            user: None,
            password: None,
        };
        let ssh = SshProfile {
            host: "127.0.0.1".into(),
            port: Some(port),
            user: Some("app".into()),
            identity_file: None,
            jump: None,
        };
        rt.block_on(async {
            let limit = Duration::from_secs(20);
            let through_proxy = tokio::time::timeout(
                limit,
                open_one(
                    &params,
                    PoolerMode::Auto,
                    None,
                    Some(&proxy),
                    &[],
                    None,
                    ActiveQueryRegistry::default(),
                ),
            )
            .await
            .expect("no hang");
            assert!(through_proxy.is_err());

            let through_ssh = tokio::time::timeout(
                limit,
                open_one(
                    &params,
                    PoolerMode::Auto,
                    Some((&ssh, None)),
                    None,
                    &[],
                    None,
                    ActiveQueryRegistry::default(),
                ),
            )
            .await
            .expect("no hang");
            assert!(through_ssh.is_err());
        });
    }
}
