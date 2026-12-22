//! SSH tunnel behaviour against a real `sshd`. Run with
//! `scripts/test-ssh.sh`, which starts a throwaway server as the current user.
//! Without `NEXQL_TEST_SSH_PORT` the test is skipped.

use std::path::PathBuf;

use nexql_conn::ConnectionParams;
use nexql_desktop_engine::{
    ActiveQueryRegistry, EngineError, PinnedSession, PoolerMode, SshAuthMethod, SshHop,
    SshPassphrase, SshTunnelConfig, open_ssh_tunnel,
};

#[tokio::test]
async fn tunnel_verifies_the_host_key_and_carries_postgres() {
    let (Ok(port), Ok(key), Ok(url)) = (
        std::env::var("NEXQL_TEST_SSH_PORT"),
        std::env::var("NEXQL_TEST_SSH_KEY"),
        std::env::var("NEXQL_TEST_PG_URL"),
    ) else {
        eprintln!("skipped: NEXQL_TEST_SSH_PORT / NEXQL_TEST_SSH_KEY / NEXQL_TEST_PG_URL not set");
        return;
    };
    let port: u16 = port.parse().expect("port");
    let user = std::env::var("USER").expect("USER");
    let pg = nexql_conn::params_from_url(&url).expect("valid test url");
    let dir = tempfile::tempdir().expect("tempdir");
    let known_hosts = dir.path().join("known_hosts");

    let hop = |auth: SshAuthMethod| SshHop {
        host: "127.0.0.1".into(),
        port,
        user: user.clone(),
        auth,
    };
    let key_auth = SshAuthMethod::PrivateKey {
        path: PathBuf::from(&key),
        passphrase: None,
    };
    let config = |auth: SshAuthMethod, confirmed: Vec<String>| SshTunnelConfig {
        server: hop(auth),
        jump: None,
        target_pg_host: pg.host.clone().expect("host"),
        target_pg_port: pg.port.expect("port"),
        known_hosts_path: known_hosts.clone(),
        confirmed_fingerprints: confirmed,
    };

    // 1. An unknown host is never trusted silently.
    let fingerprint = match open_ssh_tunnel(config(key_auth.clone(), Vec::new())).await {
        Err(EngineError::SshUnknownHost { fingerprint, .. }) => fingerprint,
        Err(e) => panic!("expected an unknown-host prompt, got {e}"),
        Ok(_) => panic!("unknown host was trusted"),
    };
    assert!(!known_hosts.exists());

    // 2. Once confirmed, the tunnel carries a real PostgreSQL session.
    let tunnel = open_ssh_tunnel(config(key_auth.clone(), vec![fingerprint]))
        .await
        .expect("tunnel after confirmation");
    let params = ConnectionParams {
        url: None,
        ..pg.clone()
    };
    let session = PinnedSession::connect_with_tunnel(
        params,
        PoolerMode::Session,
        ActiveQueryRegistry::default(),
        Some(tunnel),
    )
    .await
    .expect("postgres through tunnel");
    let rows = session.query_rows("SELECT 41 + 1").await.expect("query");
    assert_eq!(rows[0][0].as_deref(), Some("42"));
    drop(session);

    // 3. The key was remembered, also when reached through a jump host.
    let mut jumped = config(key_auth.clone(), Vec::new());
    jumped.jump = Some(hop(key_auth.clone()));
    open_ssh_tunnel(jumped).await.expect("through a jump host");

    // 4. ssh-agent authentication.
    if std::env::var("SSH_AUTH_SOCK").is_ok() {
        open_ssh_tunnel(config(SshAuthMethod::Agent, Vec::new()))
            .await
            .expect("agent authentication");
    }

    // 5. RSA with a SHA-2 signature, and a key with a passphrase. They are
    // next to the first key, and the agent does not hold them.
    let beside = |name: &str| PathBuf::from(&key).with_file_name(name);
    let passphrase = |text: &str| Some(SshPassphrase::new(text.into()));
    let locked = |text: Option<&str>| SshAuthMethod::PrivateKey {
        path: beside("locked_key"),
        passphrase: text.and_then(passphrase),
    };
    let rsa = SshAuthMethod::PrivateKey {
        path: beside("rsa_key"),
        passphrase: None,
    };
    open_ssh_tunnel(config(rsa, Vec::new())).await.expect("RSA");
    open_ssh_tunnel(config(locked(Some("correct horse")), Vec::new()))
        .await
        .expect("a key with a passphrase");
    for (text, wrong) in [(None, false), (Some("battery staple"), true)] {
        match open_ssh_tunnel(config(locked(text), Vec::new())).await {
            Err(EngineError::SshKeyPassphrase { wrong: w, .. }) => assert_eq!(w, wrong),
            Err(e) => panic!("expected to be asked for the passphrase, got {e}"),
            Ok(_) => panic!("a locked key was used without its passphrase"),
        }
    }

    // 6. A different key on record means refusal, even if the user "confirms".
    let other = std::fs::read_to_string(format!("{key}.pub")).expect("public key");
    std::fs::write(&known_hosts, format!("[127.0.0.1]:{port} {other}")).expect("write");
    match open_ssh_tunnel(config(key_auth, Vec::new())).await {
        Err(EngineError::SshHostKey(_)) => {}
        Err(e) => panic!("expected a host key mismatch, got {e}"),
        Ok(_) => panic!("mismatched host key was accepted"),
    }
}
