use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hmac::{Hmac, Mac};
use russh::AlgorithmKind;
use russh::client::{self, AuthResult};
use russh::keys::PublicKeyOrCertificate;
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::key::PrivateKeyWithHashAlg;
use russh::keys::{Algorithm, HashAlg, PrivateKey, PublicKey, decode_secret_key};
use sha1::Sha1;
use tokio::io::{AsyncRead, AsyncWrite, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::error::EngineError;
use crate::proxy::ProxyConfig;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// Outcome of verifying an SSH host key against `known_hosts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyCheck {
    Trusted,
    Unknown { fingerprint: String },
    Mismatch { expected: String, actual: String },
    Revoked { fingerprint: String },
}

/// Passphrase of an encrypted private key. It is only held in memory: `Debug`
/// prints a placeholder and the bytes are wiped when the value is dropped.
#[derive(Clone)]
pub struct SshPassphrase(Zeroizing<String>);

impl SshPassphrase {
    pub fn new(passphrase: String) -> Self {
        Self(Zeroizing::new(passphrase))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SshPassphrase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SshPassphrase(<redacted>)")
    }
}

#[derive(Clone)]
pub enum SshAuthMethod {
    /// Keys offered by the running `ssh-agent` (`SSH_AUTH_SOCK`).
    Agent,
    Password(String),
    /// A key file. If `ssh-agent` already holds this key it is used first, so
    /// an encrypted key needs no passphrase once it was added with `ssh-add`.
    PrivateKey {
        path: PathBuf,
        passphrase: Option<SshPassphrase>,
    },
}

impl std::fmt::Debug for SshAuthMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Agent => f.write_str("Agent"),
            Self::Password(_) => f.write_str("Password(<redacted>)"),
            Self::PrivateKey { path, passphrase } => f
                .debug_struct("PrivateKey")
                .field("path", path)
                .field("passphrase", passphrase)
                .finish(),
        }
    }
}

/// One SSH server to log in to.
#[derive(Debug, Clone)]
pub struct SshHop {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuthMethod,
}

#[derive(Debug, Clone)]
pub struct SshTunnelConfig {
    /// The SSH server that can reach PostgreSQL.
    pub server: SshHop,
    /// Optional bastion used to reach `server`.
    pub jump: Option<SshHop>,
    pub target_pg_host: String,
    pub target_pg_port: u16,
    pub known_hosts_path: PathBuf,
    /// Fingerprints the user has just approved for hosts that are not yet in
    /// `known_hosts`. An approved key is recorded there.
    pub confirmed_fingerprints: Vec<String>,
}

fn hashed_host_matches(field: &str, candidate: &str) -> bool {
    let Some(rest) = field.strip_prefix("|1|") else {
        return false;
    };
    let Some((salt, hash)) = rest.split_once('|') else {
        return false;
    };
    let (Ok(salt), Ok(hash)) = (
        data_encoding::BASE64.decode(salt.as_bytes()),
        data_encoding::BASE64.decode(hash.as_bytes()),
    ) else {
        return false;
    };
    let Ok(mut mac) = <Hmac<Sha1> as Mac>::new_from_slice(&salt) else {
        return false;
    };
    mac.update(candidate.as_bytes());
    mac.verify_slice(&hash).is_ok()
}

/// OpenSSH wildcard match: `*` matches any run of characters (including none),
/// `?` matches exactly one. Comparison is ASCII case-insensitive, like
/// `match_pattern` in OpenSSH's `match.c`.
fn wildcard_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    // Position after the last `*` in the pattern and the text index it is
    // currently anchored to, for backtracking.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p + 1, t));
                p += 1;
            }
            Some(&c) if c == b'?' || c.eq_ignore_ascii_case(&text[t]) => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((after_star, anchored)) => {
                    p = after_star;
                    t = anchored + 1;
                    star = Some((after_star, anchored + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

/// Result of matching a name against a `known_hosts` host field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostFieldMatch {
    /// No pattern matched.
    None,
    /// A positive pattern matched and no negated one did.
    Matched,
    /// A `!pattern` matched: the line must not be used for this host.
    Negated,
}

/// Matches `name` against a comma-separated `known_hosts` host field, following
/// OpenSSH's `match_hostname`: a pattern prefixed with `!` that matches makes
/// the whole field fail, even when another pattern matched.
///
/// `name` is `host` for port 22 and `[host]:port` otherwise. Hashed entries
/// (`|1|salt|hash`) are compared by HMAC and never act as wildcards.
pub fn match_host_field(field: &str, name: &str) -> HostFieldMatch {
    let mut result = HostFieldMatch::None;
    for pattern in field.split(',') {
        let (negated, pattern) = match pattern.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, pattern),
        };
        if pattern.is_empty() {
            continue;
        }
        let matched = if pattern.starts_with("|1|") {
            hashed_host_matches(pattern, name)
        } else {
            wildcard_match(pattern.as_bytes(), name.as_bytes())
        };
        if matched {
            if negated {
                return HostFieldMatch::Negated;
            }
            result = HostFieldMatch::Matched;
        }
    }
    result
}

/// Verifies `actual_fingerprint` against OpenSSH `known_hosts` text content.
///
/// Understands plain, `[host]:port`, wildcard (`*`, `?`), negated (`!`) and
/// hashed (`|1|salt|hash`) host fields and `@revoked` markers.
/// `@cert-authority` lines are ignored. A key is only `Trusted` when a line
/// whose host field matches lists exactly that key.
pub fn verify_known_host_entry(
    known_hosts_content: &str,
    host: &str,
    port: u16,
    actual_fingerprint: &str,
) -> HostKeyCheck {
    let bracketed = format!("[{host}]:{port}");
    let lookup_name = if port == 22 { host } else { bracketed.as_str() };
    let mut matched_host_expected: Option<String> = None;
    let mut trusted = false;

    for raw_line in known_hosts_content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace().peekable();
        let revoked = parts.next_if_eq(&"@revoked").is_some();
        if parts.peek().is_some_and(|p| p.starts_with('@')) {
            continue;
        }
        let Some(hosts_field) = parts.next() else {
            continue;
        };
        let Some(key_type_or_fp) = parts.next() else {
            continue;
        };
        let key_blob = parts.next();

        let host_matches = match match_host_field(hosts_field, lookup_name) {
            HostFieldMatch::Matched => true,
            HostFieldMatch::Negated => false,
            // A literal `[host]:22` entry is accepted too, as some tools
            // write it. Wildcards are not widened this way.
            HostFieldMatch::None => {
                port == 22
                    && hosts_field
                        .split(',')
                        .any(|h| h.eq_ignore_ascii_case(&bracketed))
            }
        };
        if !host_matches {
            continue;
        }

        let candidate_fp = if key_type_or_fp.starts_with("SHA256:") {
            key_type_or_fp.to_string()
        } else if let Some(b64) = key_blob {
            if let Ok(pk) = PublicKey::from_openssh(&format!("{key_type_or_fp} {b64}")) {
                pk.fingerprint(HashAlg::Sha256).to_string()
            } else {
                continue;
            }
        } else {
            continue;
        };

        if candidate_fp == actual_fingerprint {
            if revoked {
                return HostKeyCheck::Revoked {
                    fingerprint: candidate_fp,
                };
            }
            trusted = true;
        } else if !revoked {
            matched_host_expected.get_or_insert(candidate_fp);
        }
    }

    if trusted {
        return HostKeyCheck::Trusted;
    }
    match matched_host_expected {
        Some(expected) => HostKeyCheck::Mismatch {
            expected,
            actual: actual_fingerprint.to_string(),
        },
        None => HostKeyCheck::Unknown {
            fingerprint: actual_fingerprint.to_string(),
        },
    }
}

struct TunnelSshHandler {
    host: String,
    port: u16,
    known_hosts_path: PathBuf,
    confirmed_fingerprints: Vec<String>,
    rejected: Arc<Mutex<Option<HostKeyCheck>>>,
}

impl client::Handler for TunnelSshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // Host certificates are not asked for (`@cert-authority` lines are
        // not supported), so one that comes anyway is refused.
        let PublicKeyOrCertificate::PublicKey {
            key: server_public_key,
            ..
        } = server_public_key
        else {
            return Ok(false);
        };
        let fp = server_public_key.fingerprint(HashAlg::Sha256).to_string();
        let content = std::fs::read_to_string(&self.known_hosts_path).unwrap_or_default();
        let verdict = verify_known_host_entry(&content, &self.host, self.port, &fp);
        match verdict {
            HostKeyCheck::Trusted => Ok(true),
            HostKeyCheck::Unknown { .. } if self.confirmed_fingerprints.contains(&fp) => {
                if let Err(e) = russh::keys::known_hosts::learn_known_hosts_path(
                    &self.host,
                    self.port,
                    server_public_key,
                    &self.known_hosts_path,
                ) {
                    tracing::warn!("could not record SSH host key: {e}");
                }
                Ok(true)
            }
            other => {
                if let Ok(mut slot) = self.rejected.lock() {
                    *slot = Some(other);
                }
                Ok(false)
            }
        }
    }
}

type Session = client::Handle<TunnelSshHandler>;

async fn connect_hop<S>(
    stream: S,
    hop: &SshHop,
    cfg: &SshTunnelConfig,
) -> Result<Session, EngineError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let rejected = Arc::new(Mutex::new(None));
    let handler = TunnelSshHandler {
        host: hop.host.clone(),
        port: hop.port,
        known_hosts_path: cfg.known_hosts_path.clone(),
        confirmed_fingerprints: cfg.confirmed_fingerprints.clone(),
        rejected: Arc::clone(&rejected),
    };
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        ..Default::default()
    });
    let connected = tokio::time::timeout(
        CONNECT_TIMEOUT,
        client::connect_stream(config, stream, handler),
    )
    .await
    .map_err(|_| EngineError::Ssh(format!("timed out talking to {}", hop.host)))?;

    let mut session = match connected {
        Ok(session) => session,
        Err(e) => {
            let verdict = rejected.lock().ok().and_then(|mut slot| slot.take());
            return Err(match verdict {
                Some(HostKeyCheck::Unknown { fingerprint }) => EngineError::SshUnknownHost {
                    host: hop.host.clone(),
                    port: hop.port,
                    fingerprint,
                },
                Some(HostKeyCheck::Mismatch { expected, actual }) => {
                    EngineError::SshHostKey(format!(
                        "the key offered by {} does not match known_hosts (expected {expected}, \
                         got {actual}). This can be a man-in-the-middle attack",
                        hop.host
                    ))
                }
                Some(HostKeyCheck::Revoked { fingerprint }) => EngineError::SshHostKey(format!(
                    "the key offered by {} is marked @revoked ({fingerprint})",
                    hop.host
                )),
                _ => EngineError::Ssh(match e {
                    russh::Error::NoCommonAlgo { kind, theirs, .. } => {
                        no_common_algorithm(&hop.host, &kind, &theirs)
                    }
                    e => format!("connect to {}: {e}", hop.host),
                }),
            });
        }
    };
    authenticate(&mut session, hop).await?;
    Ok(session)
}

/// Names what an old server is missing, so its administrator can turn it on.
fn no_common_algorithm(host: &str, kind: &AlgorithmKind, theirs: &[String]) -> String {
    let what = match kind {
        AlgorithmKind::Kex => "key exchange",
        AlgorithmKind::Key => "host key type",
        AlgorithmKind::Cipher => "cipher",
        AlgorithmKind::Mac => "MAC (message check)",
        AlgorithmKind::Compression => "compression",
    };
    format!(
        "{host} has no {what} that NexQL supports. It offers only: {}. \
         A newer one has to be turned on in the SSH server's settings",
        theirs.join(", ")
    )
}

/// The hash to sign with: RSA keys need one, and SHA-1 is never used.
async fn signature_hash(
    session: &Session,
    host: &str,
    algorithm: &Algorithm,
) -> Result<Option<HashAlg>, EngineError> {
    if !matches!(algorithm, Algorithm::Rsa { .. }) {
        return Ok(None);
    }
    match session.best_supported_rsa_hash().await {
        Ok(Some(Some(hash))) => Ok(Some(hash)),
        Ok(Some(None)) => Err(EngineError::Ssh(format!(
            "{host} accepts RSA keys only with ssh-rsa (SHA-1) signatures, which NexQL does not \
             make. Use an Ed25519 key, or turn on rsa-sha2-512 in the SSH server's settings"
        ))),
        // The server did not say; every OpenSSH since 7.2 takes this one.
        Ok(None) => Ok(Some(HashAlg::Sha512)),
        Err(e) => Err(EngineError::Ssh(e.to_string())),
    }
}

/// Why a private key file could not be turned into a usable key.
#[derive(Debug, PartialEq, Eq)]
enum KeyLoadError {
    NeedsPassphrase,
    WrongPassphrase,
    Other(String),
}

/// True when the key text is encrypted. OpenSSH keys say so in their header;
/// PEM keys are marked `ENCRYPTED`.
fn key_is_encrypted(content: &str) -> bool {
    if content.contains("-----BEGIN OPENSSH PRIVATE KEY-----") {
        return PrivateKey::from_openssh(content).is_ok_and(|k| k.is_encrypted());
    }
    content.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----")
        || content.contains("Proc-Type: 4,ENCRYPTED")
}

/// Public half of a key file without decrypting it: OpenSSH keys store it in
/// clear, otherwise the `.pub` file next to it is used.
fn public_key_of(content: &str, path: &Path) -> Option<PublicKey> {
    if let Ok(key) = PrivateKey::from_openssh(content) {
        return Some(key.public_key().clone());
    }
    let mut pub_path = path.as_os_str().to_owned();
    pub_path.push(".pub");
    russh::keys::load_public_key(PathBuf::from(pub_path)).ok()
}

fn decode_private_key(
    content: &str,
    passphrase: Option<&SshPassphrase>,
) -> Result<PrivateKey, KeyLoadError> {
    if !key_is_encrypted(content) {
        return decode_secret_key(content, None).map_err(|e| KeyLoadError::Other(e.to_string()));
    }
    let Some(passphrase) = passphrase else {
        return Err(KeyLoadError::NeedsPassphrase);
    };
    // The decoder's error text is not shown: a failed decryption of a valid
    // key file means the passphrase is wrong.
    decode_secret_key(content, Some(passphrase.expose())).map_err(|_| KeyLoadError::WrongPassphrase)
}

/// The running `ssh-agent`: `SSH_AUTH_SOCK` on Unix, the OpenSSH agent's named
/// pipe on Windows (`SSH_AUTH_SOCK` names another pipe when set).
#[cfg(unix)]
async fn connect_agent() -> Result<AgentClient<tokio::net::UnixStream>, russh::keys::Error> {
    AgentClient::connect_env().await
}

#[cfg(windows)]
async fn connect_agent()
-> Result<AgentClient<tokio::net::windows::named_pipe::NamedPipeClient>, russh::keys::Error> {
    let pipe =
        std::env::var_os("SSH_AUTH_SOCK").unwrap_or_else(|| r"\\.\pipe\openssh-ssh-agent".into());
    AgentClient::connect_named_pipe(pipe).await
}

/// Tries the `ssh-agent` identity that matches `public`, if an agent is
/// running and holds it. Agent problems are not errors here: the key file is
/// the fallback.
async fn try_agent_key(session: &mut Session, user: &str, public: &PublicKey) -> bool {
    let Ok(mut agent) = connect_agent().await else {
        return false;
    };
    let Ok(identities) = agent.request_identities().await else {
        return false;
    };
    let Some(key) = identities.into_iter().find_map(|identity| match identity {
        AgentIdentity::PublicKey { key, .. } if key.key_data() == public.key_data() => Some(key),
        _ => None,
    }) else {
        return false;
    };
    let Ok(hash) = signature_hash(session, "", &key.algorithm()).await else {
        return false;
    };
    session
        .authenticate_publickey_with(user, key, hash, &mut agent)
        .await
        .is_ok_and(|result| result.success())
}

async fn authenticate(session: &mut Session, hop: &SshHop) -> Result<(), EngineError> {
    let result = match &hop.auth {
        SshAuthMethod::Password(pw) => session
            .authenticate_password(&hop.user, pw)
            .await
            .map_err(|e| EngineError::Ssh(e.to_string()))?,
        SshAuthMethod::PrivateKey { path, passphrase } => {
            let content = Zeroizing::new(std::fs::read_to_string(path).map_err(|e| {
                EngineError::Ssh(format!("read private key {}: {e}", path.display()))
            })?);
            if let Some(public) = public_key_of(&content, path)
                && try_agent_key(session, &hop.user, &public).await
            {
                return Ok(());
            }
            let key = decode_private_key(&content, passphrase.as_ref()).map_err(|e| match e {
                KeyLoadError::NeedsPassphrase => EngineError::SshKeyPassphrase {
                    key_path: path.clone(),
                    wrong: false,
                },
                KeyLoadError::WrongPassphrase => EngineError::SshKeyPassphrase {
                    key_path: path.clone(),
                    wrong: true,
                },
                KeyLoadError::Other(e) => {
                    EngineError::Ssh(format!("load private key {}: {e}", path.display()))
                }
            })?;
            let hash = signature_hash(session, &hop.host, &key.algorithm()).await?;
            let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
            session
                .authenticate_publickey(&hop.user, key)
                .await
                .map_err(|e| EngineError::Ssh(e.to_string()))?
        }
        SshAuthMethod::Agent => {
            let mut agent = connect_agent()
                .await
                .map_err(|e| EngineError::Ssh(format!("ssh-agent: {e}")))?;
            let identities = agent
                .request_identities()
                .await
                .map_err(|e| EngineError::Ssh(format!("ssh-agent: {e}")))?;
            if identities.is_empty() {
                return Err(EngineError::Ssh(
                    "ssh-agent holds no keys (run ssh-add, or set identity_file)".into(),
                ));
            }
            let mut last = None;
            // An RSA key the server cannot use does not stop the others.
            let mut unusable = None;
            for identity in identities {
                // A certificate also comes as a plain key.
                let AgentIdentity::PublicKey { key, .. } = identity else {
                    continue;
                };
                let hash = match signature_hash(session, &hop.host, &key.algorithm()).await {
                    Ok(hash) => hash,
                    Err(e) => {
                        unusable = Some(e);
                        continue;
                    }
                };
                let result = session
                    .authenticate_publickey_with(&hop.user, key, hash, &mut agent)
                    .await
                    .map_err(|e| EngineError::Ssh(format!("ssh-agent: {e}")))?;
                let done = result.success();
                last = Some(result);
                if done {
                    break;
                }
            }
            match (last, unusable) {
                (Some(result), _) => result,
                (None, Some(e)) => return Err(e),
                (None, None) => {
                    return Err(EngineError::Ssh(
                        "ssh-agent holds no plain keys, only certificates".into(),
                    ));
                }
            }
        }
    };
    match result {
        AuthResult::Success => Ok(()),
        AuthResult::Failure {
            partial_success: true,
            remaining_methods,
        } => Err(EngineError::Ssh(format!(
            "{} accepted the first step for user {} and asks for another one ({}), which NexQL \
             does not support",
            hop.host,
            hop.user,
            remaining_methods
                .iter()
                .map(<&str>::from)
                .collect::<Vec<_>>()
                .join(", ")
        ))),
        AuthResult::Failure { .. } => Err(EngineError::Ssh(format!(
            "{} rejected the login for user {}",
            hop.host, hop.user
        ))),
    }
}

/// Active local loopback forwarder backed by a `russh` SSH session, or by a
/// proxy (see [`crate::proxy`]).
pub struct TunnelHandle {
    local_addr: SocketAddr,
    forward_task: JoinHandle<()>,
    _session: Option<Arc<Session>>,
    _jump: Option<Session>,
}

impl TunnelHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub(crate) fn for_proxy(local_addr: SocketAddr, forward_task: JoinHandle<()>) -> Self {
        Self {
            local_addr,
            forward_task,
            _session: None,
            _jump: None,
        }
    }

    /// What carries the connection, for the status bar.
    pub fn label(&self) -> &'static str {
        if self._session.is_some() {
            "SSH"
        } else {
            "proxy"
        }
    }
}

impl Drop for TunnelHandle {
    fn drop(&mut self) {
        self.forward_task.abort();
    }
}

async fn tcp_connect(
    host: &str,
    port: u16,
    proxy: Option<&ProxyConfig>,
) -> Result<TcpStream, EngineError> {
    if let Some(proxy) = proxy {
        return proxy.dial(host, port).await;
    }
    tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| EngineError::Ssh(format!("timed out connecting to {host}:{port}")))?
        .map_err(|e| EngineError::Ssh(format!("connect to {host}:{port}: {e}")))
}

/// Opens a verified SSH tunnel and binds an ephemeral `127.0.0.1:0` listener.
pub async fn open_ssh_tunnel(cfg: SshTunnelConfig) -> Result<TunnelHandle, EngineError> {
    open_ssh_tunnel_via(cfg, None).await
}

/// [`open_ssh_tunnel`], reaching the first SSH server through `proxy`.
pub async fn open_ssh_tunnel_via(
    cfg: SshTunnelConfig,
    proxy: Option<&ProxyConfig>,
) -> Result<TunnelHandle, EngineError> {
    let (session, jump) = match &cfg.jump {
        None => {
            let stream = tcp_connect(&cfg.server.host, cfg.server.port, proxy).await?;
            (connect_hop(stream, &cfg.server, &cfg).await?, None)
        }
        Some(hop) => {
            let stream = tcp_connect(&hop.host, hop.port, proxy).await?;
            let bastion = connect_hop(stream, hop, &cfg).await?;
            let channel = bastion
                .channel_open_direct_tcpip(
                    cfg.server.host.clone(),
                    u32::from(cfg.server.port),
                    "127.0.0.1",
                    0,
                )
                .await
                .map_err(|e| {
                    EngineError::Ssh(format!("jump host cannot reach {}: {e}", cfg.server.host))
                })?;
            let session = connect_hop(channel.into_stream(), &cfg.server, &cfg).await?;
            (session, Some(bastion))
        }
    };

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let local_addr = listener.local_addr()?;
    let session = Arc::new(session);
    let session_ref = Arc::clone(&session);
    let target_host = cfg.target_pg_host;
    let target_port = u32::from(cfg.target_pg_port);

    let forward_task = tokio::spawn(async move {
        while let Ok((mut tcp_stream, peer_addr)) = listener.accept().await {
            let sess = Arc::clone(&session_ref);
            let host = target_host.clone();
            tokio::spawn(async move {
                if let Ok(channel) = sess
                    .channel_open_direct_tcpip(
                        host,
                        target_port,
                        peer_addr.ip().to_string(),
                        u32::from(peer_addr.port()),
                    )
                    .await
                {
                    let mut chan_stream = channel.into_stream();
                    let _ = copy_bidirectional(&mut tcp_stream, &mut chan_stream).await;
                }
            });
        }
    });

    Ok(TunnelHandle {
        local_addr,
        forward_task,
        _session: Some(session),
        _jump: jump,
    })
}

/// `~/.ssh/known_hosts` for the current user.
pub fn default_known_hosts_path(home: &Path) -> PathBuf {
    home.join(".ssh").join("known_hosts")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_hosts_verification_trusted_unknown_mismatch() {
        let kh = "\
# comment
db.example.com SHA256:abcdef123456
[bastion.example.com]:2222 SHA256:999888777
@revoked old.example.com SHA256:leaked
";
        assert_eq!(
            verify_known_host_entry(kh, "db.example.com", 22, "SHA256:abcdef123456"),
            HostKeyCheck::Trusted
        );
        assert_eq!(
            verify_known_host_entry(kh, "bastion.example.com", 2222, "SHA256:999888777"),
            HostKeyCheck::Trusted
        );
        assert_eq!(
            verify_known_host_entry(kh, "db.example.com", 22, "SHA256:evil_mitm"),
            HostKeyCheck::Mismatch {
                expected: "SHA256:abcdef123456".into(),
                actual: "SHA256:evil_mitm".into(),
            }
        );
        assert_eq!(
            verify_known_host_entry(kh, "new-host.internal", 22, "SHA256:newfp"),
            HostKeyCheck::Unknown {
                fingerprint: "SHA256:newfp".into(),
            }
        );
        assert_eq!(
            verify_known_host_entry(kh, "old.example.com", 22, "SHA256:leaked"),
            HostKeyCheck::Revoked {
                fingerprint: "SHA256:leaked".into(),
            }
        );
    }

    #[test]
    fn hashed_known_hosts_entries_match() {
        let salt = b"0123456789abcdefghij";
        let line = |name: &str| {
            let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(salt).unwrap();
            mac.update(name.as_bytes());
            format!(
                "|1|{}|{} SHA256:hashedfp\n",
                data_encoding::BASE64.encode(salt),
                data_encoding::BASE64.encode(&mac.finalize().into_bytes()),
            )
        };
        assert_eq!(
            verify_known_host_entry(&line("secret.host"), "secret.host", 22, "SHA256:hashedfp"),
            HostKeyCheck::Trusted
        );
        assert_eq!(
            verify_known_host_entry(
                &line("[secret.host]:2200"),
                "secret.host",
                2200,
                "SHA256:hashedfp"
            ),
            HostKeyCheck::Trusted
        );
        assert!(matches!(
            verify_known_host_entry(&line("secret.host"), "other.host", 22, "SHA256:hashedfp"),
            HostKeyCheck::Unknown { .. }
        ));
    }

    #[test]
    fn wildcards_follow_openssh_rules() {
        assert!(wildcard_match(b"*.example.com", b"db.example.com"));
        assert!(wildcard_match(b"*.example.com", b"a.b.example.com"));
        assert!(!wildcard_match(b"*.example.com", b"example.com"));
        assert!(wildcard_match(b"db?.internal", b"db1.internal"));
        assert!(!wildcard_match(b"db?.internal", b"db12.internal"));
        assert!(wildcard_match(b"DB.Example.COM", b"db.example.com"));
        assert!(wildcard_match(b"*", b"anything"));
        assert!(wildcard_match(b"a*b*c", b"aXXbYYbc"));
        assert!(!wildcard_match(b"a*b*c", b"aXXbYYb"));
        assert!(wildcard_match(b"10.0.*.?", b"10.0.12.7"));
        assert!(wildcard_match(
            b"[*.example.com]:2222",
            b"[db.example.com]:2222"
        ));
        assert!(!wildcard_match(
            b"[*.example.com]:2222",
            b"[db.example.com]:22"
        ));
    }

    #[test]
    fn negated_patterns_veto_the_whole_line() {
        assert_eq!(
            match_host_field("*.example.com,!bad.example.com", "bad.example.com"),
            HostFieldMatch::Negated
        );
        // Order does not matter: the negation still wins.
        assert_eq!(
            match_host_field("!bad.example.com,*.example.com", "bad.example.com"),
            HostFieldMatch::Negated
        );
        assert_eq!(
            match_host_field("*.example.com,!bad.example.com", "good.example.com"),
            HostFieldMatch::Matched
        );
        // A lone negation never matches anything positively.
        assert_eq!(
            match_host_field("!bad.example.com", "good.example.com"),
            HostFieldMatch::None
        );
        assert_eq!(match_host_field("a,,b", "c"), HostFieldMatch::None);
    }

    #[test]
    fn wildcard_known_hosts_entries_are_matched() {
        let kh = "\
*.corp.example SHA256:corpkey
[*.corp.example]:2222 SHA256:altport
db?.lab SHA256:labkey
*.corp.example,!rogue.corp.example SHA256:negated
";
        assert_eq!(
            verify_known_host_entry(kh, "pg.corp.example", 22, "SHA256:corpkey"),
            HostKeyCheck::Trusted
        );
        assert_eq!(
            verify_known_host_entry(kh, "pg.corp.example", 2222, "SHA256:altport"),
            HostKeyCheck::Trusted
        );
        // The port-22 wildcard must not vouch for another port.
        assert_eq!(
            verify_known_host_entry(kh, "pg.corp.example", 2222, "SHA256:corpkey"),
            HostKeyCheck::Mismatch {
                expected: "SHA256:altport".into(),
                actual: "SHA256:corpkey".into(),
            }
        );
        assert_eq!(
            verify_known_host_entry(kh, "db7.lab", 22, "SHA256:labkey"),
            HostKeyCheck::Trusted
        );
        // A wildcard entry with another key is a mismatch, not unknown.
        assert!(matches!(
            verify_known_host_entry(kh, "pg.corp.example", 22, "SHA256:mitm"),
            HostKeyCheck::Mismatch { .. }
        ));
        assert!(matches!(
            verify_known_host_entry(kh, "db77.lab", 22, "SHA256:labkey"),
            HostKeyCheck::Unknown { .. }
        ));
    }

    #[test]
    fn a_negated_host_is_never_trusted_by_that_line() {
        let kh = "*.corp.example,!rogue.corp.example SHA256:corpkey\n";
        assert_eq!(
            verify_known_host_entry(kh, "pg.corp.example", 22, "SHA256:corpkey"),
            HostKeyCheck::Trusted
        );
        // The excluded host gets no trust from the line and must be confirmed.
        assert_eq!(
            verify_known_host_entry(kh, "rogue.corp.example", 22, "SHA256:corpkey"),
            HostKeyCheck::Unknown {
                fingerprint: "SHA256:corpkey".into(),
            }
        );
        // Negation also stops the old literal `[host]:22` fallback.
        let kh = "[rogue.corp.example]:22,!rogue.corp.example SHA256:corpkey\n";
        assert!(matches!(
            verify_known_host_entry(kh, "rogue.corp.example", 22, "SHA256:corpkey"),
            HostKeyCheck::Unknown { .. }
        ));
    }

    #[test]
    fn revoked_wildcards_and_comma_lists() {
        let kh = "\
@revoked *.corp.example SHA256:leaked
alpha.corp.example,beta.corp.example SHA256:leaked
gamma.corp.example,delta.corp.example SHA256:good
";
        assert!(matches!(
            verify_known_host_entry(kh, "alpha.corp.example", 22, "SHA256:leaked"),
            HostKeyCheck::Revoked { .. }
        ));
        assert_eq!(
            verify_known_host_entry(kh, "delta.corp.example", 22, "SHA256:good"),
            HostKeyCheck::Trusted
        );
    }

    #[test]
    fn negated_hashed_entries_veto() {
        let salt = b"0123456789abcdefghij";
        let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(salt).unwrap();
        mac.update(b"secret.host");
        let hashed = format!(
            "|1|{}|{}",
            data_encoding::BASE64.encode(salt),
            data_encoding::BASE64.encode(&mac.finalize().into_bytes()),
        );
        let kh = format!("*,!{hashed} SHA256:any\n");
        assert!(matches!(
            verify_known_host_entry(&kh, "secret.host", 22, "SHA256:any"),
            HostKeyCheck::Unknown { .. }
        ));
        assert_eq!(
            verify_known_host_entry(&kh, "other.host", 22, "SHA256:any"),
            HostKeyCheck::Trusted
        );
    }

    fn test_key() -> PrivateKey {
        let pair = russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[9u8; 32]);
        PrivateKey::from(pair)
    }

    fn openssh_text(key: &PrivateKey) -> String {
        key.to_openssh(russh::keys::ssh_key::LineEnding::LF)
            .unwrap()
            .to_string()
    }

    #[test]
    fn encrypted_keys_ask_for_a_passphrase_and_reject_a_wrong_one() {
        let plain = test_key();
        let encrypted = plain
            .encrypt(&mut russh::keys::key::safe_rng(), "correct horse")
            .unwrap();
        let text = openssh_text(&encrypted);

        assert!(key_is_encrypted(&text));
        assert_eq!(
            decode_private_key(&text, None).unwrap_err(),
            KeyLoadError::NeedsPassphrase
        );
        assert_eq!(
            decode_private_key(&text, Some(&SshPassphrase::new("wrong".into()))).unwrap_err(),
            KeyLoadError::WrongPassphrase
        );
        let key =
            decode_private_key(&text, Some(&SshPassphrase::new("correct horse".into()))).unwrap();
        assert_eq!(key.public_key().key_data(), plain.public_key().key_data());

        // The public half is readable without the passphrase, so a key that
        // ssh-agent already holds is used without asking.
        let public = public_key_of(&text, Path::new("/nonexistent/id_ed25519")).unwrap();
        assert_eq!(public.key_data(), plain.public_key().key_data());
    }

    #[test]
    fn unencrypted_keys_ignore_the_passphrase() {
        let text = openssh_text(&test_key());
        assert!(!key_is_encrypted(&text));
        assert!(decode_private_key(&text, None).is_ok());
        assert!(decode_private_key(&text, Some(&SshPassphrase::new("x".into()))).is_ok());
        assert!(key_is_encrypted(
            "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----\n"
        ));
        assert!(key_is_encrypted(
            "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n-----END RSA PRIVATE KEY-----\n"
        ));
    }

    #[test]
    fn passphrases_and_passwords_never_appear_in_debug_output() {
        let auth = SshAuthMethod::PrivateKey {
            path: PathBuf::from("/k"),
            passphrase: Some(SshPassphrase::new("hunter2-secret".into())),
        };
        let printed = format!("{auth:?}");
        assert!(!printed.contains("hunter2-secret"), "{printed}");
        assert!(printed.contains("redacted"));
        let printed = format!("{:?}", SshAuthMethod::Password("pw-secret".into()));
        assert!(!printed.contains("pw-secret"));
        let err = EngineError::SshKeyPassphrase {
            key_path: PathBuf::from("/k"),
            wrong: true,
        };
        assert!(err.to_string().contains("/k"));
    }

    #[test]
    fn auth_methods_and_hops_never_print_secrets() {
        assert_eq!(format!("{:?}", SshAuthMethod::Agent), "Agent");
        let pw = SshAuthMethod::Password("hunter2".into());
        assert_eq!(format!("{pw:?}"), "Password(<redacted>)");
        let key = SshAuthMethod::PrivateKey {
            path: PathBuf::from("/keys/id_ed25519"),
            passphrase: Some(SshPassphrase::new("pp-secret".into())),
        };
        let shown = format!("{key:?}");
        assert!(shown.contains("/keys/id_ed25519") && !shown.contains("pp-secret"));
        let hop = SshHop {
            host: "bastion".into(),
            port: 22,
            user: "jump".into(),
            auth: pw,
        };
        assert!(!format!("{hop:?}").contains("hunter2"));
    }

    #[test]
    fn hashed_known_hosts_fields_that_are_malformed_never_match() {
        for field in [
            "|2|c2FsdA==|aGFzaA==",
            "|1|c2FsdA==",
            "|1|!!|aGFzaA==",
            "|1|c2FsdA==|!!",
        ] {
            assert!(!hashed_host_matches(field, "db.example.com"), "{field}");
            let kh = format!("{field} SHA256:any\n");
            assert!(matches!(
                verify_known_host_entry(&kh, "db.example.com", 22, "SHA256:any"),
                HostKeyCheck::Unknown { .. }
            ));
        }
    }

    #[test]
    fn full_key_lines_are_checked_and_junk_lines_are_skipped() {
        let key = test_key();
        let public = key.public_key().clone();
        let fp = public.fingerprint(HashAlg::Sha256).to_string();
        let line = public.to_openssh().unwrap();
        let (kind, blob) = line.split_once(' ').unwrap();
        let kh = format!(
            "\
@cert-authority *.example.com {line}
lonely-host-field
db.example.com {kind}
db.example.com {kind} not-base64!!
db.example.com {line}
@revoked old.example.com {line}
[bracketed.example.com]:22 {line}
"
        );
        // `blob` is the base64 part; the full line is what known_hosts stores.
        assert!(!blob.is_empty());
        assert_eq!(
            verify_known_host_entry(&kh, "db.example.com", 22, &fp),
            HostKeyCheck::Trusted
        );
        assert_eq!(
            verify_known_host_entry(&kh, "bracketed.example.com", 22, &fp),
            HostKeyCheck::Trusted,
            "a literal [host]:22 entry is accepted"
        );
        assert_eq!(
            verify_known_host_entry(&kh, "old.example.com", 22, &fp),
            HostKeyCheck::Revoked {
                fingerprint: fp.clone()
            }
        );
        assert_eq!(
            verify_known_host_entry(&kh, "nobody.example.com", 22, &fp),
            HostKeyCheck::Unknown { fingerprint: fp }
        );
    }

    #[test]
    fn public_halves_come_from_the_key_or_its_pub_file() {
        let dir = tempfile::tempdir().unwrap();
        let key = test_key();
        let pubkey = key.public_key().clone();

        // OpenSSH private keys carry their public half in clear.
        let from_text = public_key_of(&openssh_text(&key), &dir.path().join("id")).unwrap();
        assert_eq!(from_text, pubkey);

        // Other formats use the `.pub` file next to them.
        let id = dir.path().join("id_pem");
        std::fs::write(&id, "-----BEGIN PRIVATE KEY-----\nnot used\n").unwrap();
        assert!(public_key_of(&std::fs::read_to_string(&id).unwrap(), &id).is_none());
        std::fs::write(dir.path().join("id_pem.pub"), pubkey.to_openssh().unwrap()).unwrap();
        assert_eq!(
            public_key_of(&std::fs::read_to_string(&id).unwrap(), &id).unwrap(),
            pubkey
        );

        assert!(key_is_encrypted("-----BEGIN ENCRYPTED PRIVATE KEY-----\nx"));
        assert!(key_is_encrypted("Proc-Type: 4,ENCRYPTED\nDEK-Info: x"));
        assert!(!key_is_encrypted("-----BEGIN PRIVATE KEY-----"));
    }

    fn offered(key: &PrivateKey) -> PublicKeyOrCertificate {
        PublicKeyOrCertificate::PublicKey {
            key: key.public_key().clone(),
            hash_alg: None,
        }
    }

    fn err_of<T>(result: Result<T, EngineError>) -> EngineError {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(e) => e,
        }
    }

    #[tokio::test]
    async fn host_key_checks_trust_learn_or_refuse() {
        use russh::client::Handler;

        let dir = tempfile::tempdir().unwrap();
        let known = dir.path().join("known_hosts");
        let key = test_key();
        let fp = key.public_key().fingerprint(HashAlg::Sha256).to_string();
        std::fs::write(
            &known,
            format!(
                "db.example.com {}\n",
                key.public_key().to_openssh().unwrap()
            ),
        )
        .unwrap();
        let handler = |host: &str, confirmed: Vec<String>| TunnelSshHandler {
            host: host.into(),
            port: 22,
            known_hosts_path: known.clone(),
            confirmed_fingerprints: confirmed,
            rejected: Arc::new(Mutex::new(None)),
        };

        let mut trusted = handler("db.example.com", Vec::new());
        assert!(trusted.check_server_key(&offered(&key)).await.unwrap());

        // An unknown host is refused unless the person approved its key.
        let mut refused = handler("new.example.com", Vec::new());
        assert!(!refused.check_server_key(&offered(&key)).await.unwrap());
        let verdict = refused.rejected.lock().unwrap().take();
        assert_eq!(
            verdict,
            Some(HostKeyCheck::Unknown {
                fingerprint: fp.clone()
            })
        );

        let mut approved = handler("new.example.com", vec![fp.clone()]);
        assert!(approved.check_server_key(&offered(&key)).await.unwrap());
        let mut again = handler("new.example.com", Vec::new());
        assert!(again.check_server_key(&offered(&key)).await.unwrap());

        // A different key for a known host is a mismatch and is refused.
        let other = PrivateKey::from(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(
            &[4u8; 32],
        ));
        let mut mitm = handler("db.example.com", vec![fp.clone()]);
        assert!(!mitm.check_server_key(&offered(&other)).await.unwrap());
        assert!(matches!(
            mitm.rejected.lock().unwrap().take(),
            Some(HostKeyCheck::Mismatch { .. })
        ));
    }

    #[tokio::test]
    async fn tunnels_fail_clearly_when_nothing_listens() {
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let live = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live_port = live.local_addr().unwrap().port();
        let stream = tcp_connect("127.0.0.1", live_port, None).await;
        assert!(stream.is_ok());
        let err = err_of(tcp_connect("127.0.0.1", closed, None).await);
        assert!(
            err.to_string().contains(&format!("127.0.0.1:{closed}")),
            "{err}"
        );

        let proxy = ProxyConfig {
            kind: crate::proxy::ProxyKind::Socks5,
            host: "127.0.0.1".into(),
            port: closed,
            user: None,
            password: None,
        };
        let err = err_of(tcp_connect("db.internal", 5432, Some(&proxy)).await);
        assert!(err.to_string().contains("proxy"), "{err}");

        let hop = |port: u16| SshHop {
            host: "127.0.0.1".into(),
            port,
            user: "ops".into(),
            auth: SshAuthMethod::Agent,
        };
        let cfg = |jump: Option<SshHop>| SshTunnelConfig {
            server: hop(closed),
            jump,
            target_pg_host: "db.internal".into(),
            target_pg_port: 5432,
            known_hosts_path: PathBuf::from("/nonexistent/known_hosts"),
            confirmed_fingerprints: Vec::new(),
        };
        let err = err_of(open_ssh_tunnel(cfg(None)).await);
        assert!(err.to_string().contains("connect to 127.0.0.1"), "{err}");
        let err = err_of(open_ssh_tunnel(cfg(Some(hop(closed)))).await);
        assert!(err.to_string().contains("connect to 127.0.0.1"), "{err}");
        let err = err_of(open_ssh_tunnel_via(cfg(None), Some(&proxy)).await);
        assert!(err.to_string().contains("proxy"), "{err}");
        drop(live);
    }

    #[tokio::test]
    async fn proxied_tunnel_handles_report_their_transport() {
        let addr: SocketAddr = "127.0.0.1:55432".parse().unwrap();
        let task = tokio::spawn(async {});
        let handle = TunnelHandle::for_proxy(addr, task);
        assert_eq!(handle.local_addr(), addr);
        assert_eq!(handle.label(), "proxy");
        assert_eq!(
            default_known_hosts_path(Path::new("/home/x")),
            PathBuf::from("/home/x/.ssh/known_hosts")
        );
    }

    #[test]
    fn hosts_match_by_name_port_and_wildcard_in_any_case() {
        assert_eq!(
            match_host_field("DB.Example.COM", "db.example.com"),
            HostFieldMatch::Matched
        );
        assert_eq!(
            match_host_field("!bad.example.com", "bad.example.com"),
            HostFieldMatch::Negated
        );
        assert_eq!(
            match_host_field("other.example.com", "db.example.com"),
            HostFieldMatch::None
        );
    }
}
