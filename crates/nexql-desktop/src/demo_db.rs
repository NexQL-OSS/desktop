//! "Try the demo DB": creates `nexql_demo` on a local server the person picked
//! and loads a small shop into it. `CREATE DATABASE` is the one deliberate
//! write to that server, and only runs after the welcome page asked; the seed
//! then only touches the new, empty database.

use nexql_conn::{ProfileConfig, params_from_url};
use nexql_desktop_engine::{ActiveQueryRegistry, PinnedSession, QueryEvent};
use nexql_hub::DesktopProfile;
use nexql_policy::AccessMode;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::profiles::{self, ConnectRequest};

pub const DEMO_DATABASE: &str = "nexql_demo";
/// The demo shop: customers, orders and `billing.invoices`.
pub const SEED_SQL: &str = include_str!("../resources/demo_seed.sql");

/// What [`create`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DemoOutcome {
    Created,
    /// `nexql_demo` was already there; nothing was changed.
    AlreadyThere,
}

/// True for the hosts of this machine: an empty host (libpq's default
/// socket), a socket directory, `localhost` or a loopback address.
pub fn is_local_host(host: Option<&str>) -> bool {
    let Some(host) = host.map(str::trim).filter(|h| !h.is_empty()) else {
        return true;
    };
    host.starts_with('/')
        || host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// A profile that reaches a server on this machine directly: a local host,
/// no SSH tunnel and no proxy. Only those are offered for the demo.
pub fn is_local_profile(profile: &ProfileConfig, desktop: &DesktopProfile) -> bool {
    if desktop.ssh.is_some() || desktop.proxy.is_some() {
        return false;
    }
    let host = profile.host.clone().or_else(|| {
        profile
            .url
            .as_deref()
            .and_then(|url| params_from_url(url).ok())
            .and_then(|p| p.host)
    });
    is_local_host(host.as_deref())
}

fn connect_error(err: profiles::ConnectError) -> String {
    match err {
        profiles::ConnectError::Failed(message) => message,
        // Local profiles have no SSH tunnel; this is only a safety net.
        _ => "Connect to this server once from the sidebar first.".into(),
    }
}

async fn run(session: &PinnedSession, sql: &str) -> Result<(), String> {
    let (tx, mut rx) = mpsc::channel::<QueryEvent>(64);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let result = session
        .execute_script(Uuid::new_v4(), sql, AccessMode::Admin, tx)
        .await
        .map_err(|e| e.to_string());
    let _ = drain.await;
    result
}

/// Creates and seeds `nexql_demo` on `request`'s server. When it already
/// exists nothing is run.
pub async fn create(request: ConnectRequest) -> Result<DemoOutcome, String> {
    let registry = ActiveQueryRegistry::default();
    let server = profiles::open_single(request.clone(), registry.clone())
        .await
        .map_err(connect_error)?;
    let exists = server
        .query_rows(&format!(
            "SELECT 1 FROM pg_database WHERE datname = '{DEMO_DATABASE}'"
        ))
        .await
        .map_err(|e| e.to_string())?;
    if !exists.is_empty() {
        return Ok(DemoOutcome::AlreadyThere);
    }
    run(&server, &format!("CREATE DATABASE {DEMO_DATABASE}")).await?;
    drop(server);

    let demo = ConnectRequest {
        database: Some(DEMO_DATABASE.into()),
        ..request
    };
    let session = profiles::open_single(demo, registry)
        .await
        .map_err(connect_error)?;
    run(&session, SEED_SQL)
        .await
        .map_err(|e| format!("{DEMO_DATABASE} was created, but the sample data failed: {e}"))?;
    Ok(DemoOutcome::Created)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seed_parses_and_has_the_shop() {
        let parsed = pg_query::parse(SEED_SQL, 0).expect("seed SQL parses");
        let tables = parsed.tables();
        for table in ["customers", "orders", "billing.invoices"] {
            assert!(
                tables.iter().any(|name| name == table),
                "{table} missing from {tables:?}"
            );
        }
        // Splits the way the engine runs it.
        let statements = nexql_desktop_engine::split_statements(SEED_SQL).unwrap();
        assert!(statements.len() >= 10);
        // The leading comment travels with the first statement.
        assert!(statements[0].sql.trim_end().ends_with("BEGIN"));
        // Never touches anything but the new database's own objects.
        let lower = SEED_SQL.to_ascii_lowercase();
        for banned in ["drop ", "create database", "alter system", "create role"] {
            assert!(!lower.contains(banned), "{banned}");
        }
    }

    #[test]
    fn local_hosts() {
        for host in [
            None,
            Some(""),
            Some("localhost"),
            Some("LOCALHOST"),
            Some("127.0.0.1"),
            Some("::1"),
            Some("[::1]"),
            Some("/run/postgresql"),
        ] {
            assert!(is_local_host(host), "{host:?}");
        }
        for host in ["db.example.com", "10.0.0.5", "192.168.1.2"] {
            assert!(!is_local_host(Some(host)), "{host}");
        }
    }

    #[test]
    fn tunnelled_or_remote_profiles_are_not_local() {
        let local = ProfileConfig {
            host: Some("localhost".into()),
            ..Default::default()
        };
        assert!(is_local_profile(&local, &DesktopProfile::default()));
        let by_url = ProfileConfig {
            url: Some("postgres://me@127.0.0.1:5433/app".into()),
            ..Default::default()
        };
        assert!(is_local_profile(&by_url, &DesktopProfile::default()));
        let remote = ProfileConfig {
            url: Some("postgres://me@db.example.com/app".into()),
            ..Default::default()
        };
        assert!(!is_local_profile(&remote, &DesktopProfile::default()));
        let tunnelled = DesktopProfile {
            ssh: Some(Default::default()),
            ..Default::default()
        };
        assert!(!is_local_profile(&local, &tunnelled));
    }

    #[test]
    fn connect_failures_pass_through_and_other_errors_get_the_sidebar_hint() {
        assert_eq!(
            connect_error(profiles::ConnectError::Failed("connection refused".into())),
            "connection refused"
        );
        assert_eq!(
            connect_error(profiles::ConnectError::KeyPassphrase {
                key_path: std::path::PathBuf::from("/home/me/.ssh/id_ed25519"),
                wrong: true,
            }),
            "Connect to this server once from the sidebar first."
        );
    }

    /// Drops the demo database if an earlier run left it behind.
    async fn drop_demo(request: ConnectRequest) {
        let Ok(server) = profiles::open_single(request, ActiveQueryRegistry::default()).await
        else {
            return;
        };
        let _ = run(&server, &format!("DROP DATABASE IF EXISTS {DEMO_DATABASE}")).await;
    }

    #[tokio::test]
    async fn create_seeds_the_demo_once_and_then_leaves_it_alone() {
        let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
            eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
            return;
        };
        let request = ConnectRequest {
            name: "demo-test".into(),
            profile: ProfileConfig {
                url: Some(url),
                ..Default::default()
            },
            desktop: Default::default(),
            confirmed_fingerprints: Vec::new(),
            ssh_passphrase: None,
            database: None,
        };
        drop_demo(request.clone()).await;

        assert_eq!(create(request.clone()).await.unwrap(), DemoOutcome::Created);

        let demo = ConnectRequest {
            database: Some(DEMO_DATABASE.into()),
            ..request.clone()
        };
        let session = profiles::open_single(demo, ActiveQueryRegistry::default())
            .await
            .unwrap();
        let rows = session
            .query_rows("SELECT count(*) FROM customers")
            .await
            .unwrap();
        let customers: i64 = rows[0][0].as_deref().unwrap().parse().unwrap();
        assert!(customers > 0, "the seed loads customers");
        drop(session);

        assert_eq!(
            create(request.clone()).await.unwrap(),
            DemoOutcome::AlreadyThere
        );
        drop_demo(request).await;
    }
}
