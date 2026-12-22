//! SSH tunnel behaviour against a small SSH server inside the test, so that it
//! runs on every platform and covers what a throwaway `sshd` cannot: password
//! login, servers with only old algorithms, and logins in two steps.
//! `live_ssh.rs` covers the real OpenSSH.

use std::borrow::Cow;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nexql_desktop_engine::{
    EngineError, SshAuthMethod, SshHop, SshPassphrase, SshTunnelConfig, open_ssh_tunnel,
};
use russh::keys::ssh_key::{LineEnding, private::RsaKeypair};
use russh::keys::{Algorithm, HashAlg, PrivateKey, PublicKey};
use russh::server::{self, Auth, ChannelOpenHandle, Msg};
use russh::{Channel, MethodKind, MethodSet, Preferred, mac};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

const USER: &str = "tester";
const PASSWORD: &str = "open sesame";

#[derive(Clone, Default)]
struct Rules {
    /// The key that may log in.
    key: Option<PublicKey>,
    /// The right password is only the first of two steps.
    two_steps: bool,
}

struct Handler(Rules);

impl server::Handler for Handler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if user != USER || password != PASSWORD {
            return Ok(Auth::reject());
        }
        if self.0.two_steps {
            let mut next = MethodSet::empty();
            next.push(MethodKind::KeyboardInteractive);
            return Ok(Auth::Reject {
                proceed_with_methods: Some(next),
                partial_success: true,
            });
        }
        Ok(Auth::Accept)
    }

    async fn auth_publickey_offered(
        &mut self,
        user: &str,
        offer: server::PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        let known = self
            .0
            .key
            .as_ref()
            .is_some_and(|k| k.key_data() == offer.public_key.key_data());
        Ok(if user == USER && known {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        // Only reached with a valid signature by a key accepted above.
        Ok(Auth::Accept)
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _from: &str,
        _from_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let target = TcpStream::connect((host.to_string(), port as u16)).await;
        let Ok(mut target) = target else {
            return Ok(()); // dropping `reply` refuses the channel
        };
        reply.accept().await;
        tokio::spawn(async move {
            let mut stream = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut target).await;
        });
        Ok(())
    }
}

fn ed25519() -> PrivateKey {
    PrivateKey::random(&mut russh::keys::key::safe_rng(), Algorithm::Ed25519).unwrap()
}

fn rsa() -> PrivateKey {
    RsaKeypair::random(&mut russh::keys::key::safe_rng(), 2048)
        .unwrap()
        .into()
}

fn save(dir: &Path, name: &str, key: &PrivateKey) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
    path
}

async fn start(host_key: PrivateKey, rules: Rules, preferred: Preferred) -> SocketAddr {
    let config = Arc::new(server::Config {
        keys: vec![host_key],
        preferred,
        auth_rejection_time: std::time::Duration::from_millis(5),
        ..Default::default()
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (config, handler) = (Arc::clone(&config), Handler(rules.clone()));
            tokio::spawn(async move {
                if let Ok(session) = server::run_stream(config, stream, handler).await {
                    let _ = session.await;
                }
            });
        }
    });
    addr
}

/// Stands in for PostgreSQL: sends back what it gets.
async fn echo() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut read, mut write) = stream.split();
                let _ = tokio::io::copy(&mut read, &mut write).await;
            });
        }
    });
    addr
}

fn hop(server: SocketAddr, auth: SshAuthMethod) -> SshHop {
    SshHop {
        host: server.ip().to_string(),
        port: server.port(),
        user: USER.into(),
        auth,
    }
}

fn config(
    server: SocketAddr,
    target: SocketAddr,
    dir: &Path,
    host_key: &PrivateKey,
    auth: SshAuthMethod,
) -> SshTunnelConfig {
    SshTunnelConfig {
        server: hop(server, auth),
        jump: None,
        target_pg_host: target.ip().to_string(),
        target_pg_port: target.port(),
        known_hosts_path: dir.join("known_hosts"),
        confirmed_fingerprints: vec![fingerprint(host_key)],
    }
}

fn fingerprint(key: &PrivateKey) -> String {
    key.public_key().fingerprint(HashAlg::Sha256).to_string()
}

fn key_file(path: PathBuf) -> SshAuthMethod {
    SshAuthMethod::PrivateKey {
        path,
        passphrase: None,
    }
}

async fn carries_data(config: SshTunnelConfig) {
    let tunnel = open_ssh_tunnel(config).await.expect("tunnel");
    let mut stream = TcpStream::connect(tunnel.local_addr()).await.unwrap();
    // More than one SSH packet and window update.
    let sent: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
    let (mut read, mut write) = stream.split();
    let mut got = vec![0; sent.len()];
    let (wrote, read) = tokio::join!(write.write_all(&sent), read.read_exact(&mut got));
    wrote.unwrap();
    read.unwrap();
    assert!(got == sent, "the tunnel changed the data");
}

async fn refusal(config: SshTunnelConfig) -> EngineError {
    match open_ssh_tunnel(config).await {
        Err(e) => e,
        Ok(_) => panic!("the tunnel opened"),
    }
}

#[tokio::test]
async fn a_password_logs_in_and_a_wrong_one_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let host_key = ed25519();
    let server = start(host_key.clone(), Rules::default(), Preferred::DEFAULT).await;
    let target = echo().await;
    let with = |password: &str| {
        let auth = SshAuthMethod::Password(password.into());
        config(server, target, dir.path(), &host_key, auth)
    };
    carries_data(with(PASSWORD)).await;
    let error = refusal(with("wrong")).await.to_string();
    assert!(
        error.contains("rejected the login for user tester"),
        "{error}"
    );
    assert!(
        !error.contains("wrong"),
        "never shows the password: {error}"
    );
}

#[tokio::test]
async fn ed25519_rsa_and_encrypted_keys_log_in() {
    let dir = tempfile::tempdir().unwrap();
    let target = echo().await;
    let host_key = rsa();
    for (name, key) in [("ed25519", ed25519()), ("rsa", rsa())] {
        let rules = Rules {
            key: Some(key.public_key().clone()),
            ..Default::default()
        };
        let server = start(host_key.clone(), rules, Preferred::DEFAULT).await;
        let with = |auth| config(server, target, dir.path(), &host_key, auth);

        carries_data(with(key_file(save(dir.path(), name, &key)))).await;

        let locked = key
            .encrypt(&mut russh::keys::key::safe_rng(), "correct horse")
            .unwrap();
        let path = save(dir.path(), &format!("{name}-locked"), &locked);
        carries_data(with(SshAuthMethod::PrivateKey {
            path: path.clone(),
            passphrase: Some(SshPassphrase::new("correct horse".into())),
        }))
        .await;
        assert!(matches!(
            refusal(with(key_file(path))).await,
            EngineError::SshKeyPassphrase { wrong: false, .. }
        ));

        let other = save(dir.path(), &format!("{name}-other"), &ed25519());
        let error = refusal(with(key_file(other))).await.to_string();
        assert!(error.contains("rejected the login"), "{error}");
    }
}

#[tokio::test]
async fn a_jump_host_carries_the_second_login() {
    let dir = tempfile::tempdir().unwrap();
    let target = echo().await;
    let (near_key, far_key) = (ed25519(), ed25519());
    let near = start(near_key.clone(), Rules::default(), Preferred::DEFAULT).await;
    let far = start(far_key.clone(), Rules::default(), Preferred::DEFAULT).await;
    let auth = SshAuthMethod::Password(PASSWORD.into());
    let mut jumped = config(far, target, dir.path(), &far_key, auth.clone());
    jumped.jump = Some(hop(near, auth));
    // The jump host's key is checked too.
    assert!(matches!(
        refusal(jumped.clone()).await,
        EngineError::SshUnknownHost { fingerprint: f, .. } if f == fingerprint(&near_key)
    ));
    jumped.confirmed_fingerprints.push(fingerprint(&near_key));
    carries_data(jumped).await;
}

#[tokio::test]
async fn an_unknown_host_asks_and_a_changed_key_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let target = echo().await;
    let host_key = ed25519();
    let server = start(host_key.clone(), Rules::default(), Preferred::DEFAULT).await;
    let auth = SshAuthMethod::Password(PASSWORD.into());
    let first = config(server, target, dir.path(), &host_key, auth);

    let mut unconfirmed = first.clone();
    unconfirmed.confirmed_fingerprints.clear();
    assert!(matches!(
        refusal(unconfirmed.clone()).await,
        EngineError::SshUnknownHost { fingerprint: f, .. } if f == fingerprint(&host_key)
    ));
    assert!(!first.known_hosts_path.exists());

    // Confirmed once, remembered after that.
    carries_data(first.clone()).await;
    carries_data(unconfirmed).await;

    // Another key on record: refused, even when the new one is "confirmed".
    let line = format!(
        "[{}]:{} {}\n",
        server.ip(),
        server.port(),
        ed25519().public_key().to_openssh().unwrap()
    );
    std::fs::write(&first.known_hosts_path, line).unwrap();
    assert!(matches!(refusal(first).await, EngineError::SshHostKey(_)));
}

#[tokio::test]
async fn an_old_server_is_told_what_it_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let target = echo().await;
    let host_key = ed25519();
    let old = Preferred {
        mac: Cow::Borrowed(&[mac::HMAC_SHA1]),
        cipher: Cow::Borrowed(&[russh::cipher::AES_128_CTR]),
        ..Preferred::DEFAULT
    };
    let server = start(host_key.clone(), Rules::default(), old).await;
    let auth = SshAuthMethod::Password(PASSWORD.into());
    let error = refusal(config(server, target, dir.path(), &host_key, auth))
        .await
        .to_string();
    assert!(error.contains("hmac-sha1"), "{error}");
    assert!(error.contains("no MAC"), "{error}");
}

#[tokio::test]
async fn a_second_login_step_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let target = echo().await;
    let host_key = ed25519();
    let rules = Rules {
        two_steps: true,
        ..Default::default()
    };
    let server = start(host_key.clone(), rules, Preferred::DEFAULT).await;
    let auth = SshAuthMethod::Password(PASSWORD.into());
    let error = refusal(config(server, target, dir.path(), &host_key, auth))
        .await
        .to_string();
    assert!(error.contains("keyboard-interactive"), "{error}");
}

#[tokio::test]
async fn an_rsa_key_never_signs_with_sha1() {
    let dir = tempfile::tempdir().unwrap();
    let target = echo().await;
    let (host_key, key) = (ed25519(), rsa());
    let rules = Rules {
        key: Some(key.public_key().clone()),
        ..Default::default()
    };
    let old = Preferred {
        key: Cow::Owned(vec![Algorithm::Ed25519, Algorithm::Rsa { hash: None }]),
        ..Preferred::DEFAULT
    };
    let server = start(host_key.clone(), rules, old).await;
    let auth = key_file(save(dir.path(), "rsa", &key));
    let error = refusal(config(server, target, dir.path(), &host_key, auth))
        .await
        .to_string();
    assert!(error.contains("ssh-rsa (SHA-1)"), "{error}");
}
