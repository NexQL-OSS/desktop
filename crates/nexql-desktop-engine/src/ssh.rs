use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hmac::{Hmac, Mac};
use russh::client;
use russh::keys::agent::client::AgentClient;
use russh::keys::key::PrivateKeyWithHashAlg;
use russh::keys::{HashAlg, PublicKey, load_secret_key};
use sha1::Sha1;
use tokio::io::{AsyncRead, AsyncWrite, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use crate::error::EngineError;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// Outcome of verifying an SSH host key against `known_hosts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyCheck {
    Trusted,
    Unknown { fingerprint: String },
    Mismatch { expected: String, actual: String },
    Revoked { fingerprint: String },
}

#[derive(Debug, Clone)]
pub enum SshAuthMethod {
    /// Keys offered by the running `ssh-agent` (`SSH_AUTH_SOCK`).
    Agent,
    Password(String),
    PrivateKey {
        path: PathBuf,
        passphrase: Option<String>,
    },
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

/// Verifies `actual_fingerprint` against OpenSSH `known_hosts` text content.
///
/// Understands plain, `[host]:port` and hashed (`|1|salt|hash`) host fields and
/// `@revoked` markers. `@cert-authority` lines are ignored.
pub fn verify_known_host_entry(
    known_hosts_content: &str,
    host: &str,
    port: u16,
    actual_fingerprint: &str,
) -> HostKeyCheck {
    let bracketed = format!("[{host}]:{port}");
    let hashed_name = if port == 22 { host } else { bracketed.as_str() };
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

        let host_matches = hosts_field.split(',').any(|h| {
            hashed_host_matches(h, hashed_name) || h == bracketed || (port == 22 && h == host)
        });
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

#[async_trait::async_trait]
impl client::Handler for TunnelSshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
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
                _ => EngineError::Ssh(format!("connect to {}: {e}", hop.host)),
            });
        }
    };
    authenticate(&mut session, hop).await?;
    Ok(session)
}

async fn authenticate(session: &mut Session, hop: &SshHop) -> Result<(), EngineError> {
    let rejected = || {
        EngineError::Ssh(format!(
            "{} rejected the login for user {}",
            hop.host, hop.user
        ))
    };
    let accepted = match &hop.auth {
        SshAuthMethod::Password(pw) => session
            .authenticate_password(&hop.user, pw)
            .await
            .map_err(|e| EngineError::Ssh(e.to_string()))?,
        SshAuthMethod::PrivateKey { path, passphrase } => {
            let key = load_secret_key(path, passphrase.as_deref()).map_err(|e| {
                EngineError::Ssh(format!("load private key {}: {e}", path.display()))
            })?;
            let hash = key.algorithm().is_rsa().then_some(HashAlg::Sha512);
            let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash)
                .map_err(|e| EngineError::Ssh(format!("key hash algorithm: {e}")))?;
            session
                .authenticate_publickey(&hop.user, key)
                .await
                .map_err(|e| EngineError::Ssh(e.to_string()))?
        }
        SshAuthMethod::Agent => {
            let mut agent = AgentClient::connect_env()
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
            let mut accepted = false;
            for key in identities {
                accepted = session
                    .authenticate_publickey_with(&hop.user, key, &mut agent)
                    .await
                    .map_err(|e| EngineError::Ssh(format!("ssh-agent: {e}")))?;
                if accepted {
                    break;
                }
            }
            accepted
        }
    };
    if accepted { Ok(()) } else { Err(rejected()) }
}

/// Active local loopback forwarder backed by a `russh` SSH session.
pub struct TunnelHandle {
    local_addr: SocketAddr,
    forward_task: JoinHandle<()>,
    _session: Arc<Session>,
    _jump: Option<Session>,
}

impl TunnelHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

impl Drop for TunnelHandle {
    fn drop(&mut self) {
        self.forward_task.abort();
    }
}

async fn tcp_connect(host: &str, port: u16) -> Result<TcpStream, EngineError> {
    tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| EngineError::Ssh(format!("timed out connecting to {host}:{port}")))?
        .map_err(|e| EngineError::Ssh(format!("connect to {host}:{port}: {e}")))
}

/// Opens a verified SSH tunnel and binds an ephemeral `127.0.0.1:0` listener.
pub async fn open_ssh_tunnel(cfg: SshTunnelConfig) -> Result<TunnelHandle, EngineError> {
    let (session, jump) = match &cfg.jump {
        None => {
            let stream = tcp_connect(&cfg.server.host, cfg.server.port).await?;
            (connect_hop(stream, &cfg.server, &cfg).await?, None)
        }
        Some(hop) => {
            let stream = tcp_connect(&hop.host, hop.port).await?;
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
        _session: session,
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
}
