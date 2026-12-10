use serde::{Deserialize, Serialize};

/// Connection pooler mode per ADR-009.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PoolerMode {
    /// Detect transaction poolers (Supabase `:6543`, Neon `-pooler`, RDS Proxy) automatically.
    #[default]
    Auto,
    /// Full PostgreSQL session semantics (named prepared statements, LISTEN, WITH HOLD cursors).
    Session,
    /// Transaction pooling (unnamed/typed queries only, `SET LOCAL` inside tx, no LISTEN/WITH HOLD).
    Transaction,
}

/// Capabilities permitted for the resolved pooler mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolerCapabilities {
    pub effective_mode: PoolerMode,
    pub supports_named_prepared: bool,
    pub supports_session_set: bool,
    pub supports_listen: bool,
    pub supports_hold_cursor: bool,
    pub detected_pooler: Option<&'static str>,
}

/// Detects whether a host/port matches a known managed transaction pooler.
pub fn detect_pooler_mode(
    host: Option<&str>,
    port: Option<u16>,
) -> (PoolerMode, Option<&'static str>) {
    let host_lc = host.unwrap_or("").to_ascii_lowercase();
    if (host_lc.contains("supabase.com") || host_lc.contains("pooler.supabase"))
        && port == Some(6543)
    {
        return (PoolerMode::Transaction, Some("Supabase Supavisor (:6543)"));
    }
    if host_lc.contains("-pooler.") && host_lc.contains("neon.tech") {
        return (PoolerMode::Transaction, Some("Neon PgBouncer (-pooler)"));
    }
    if host_lc.contains(".proxy-") && host_lc.ends_with(".rds.amazonaws.com") {
        return (PoolerMode::Transaction, Some("AWS RDS Proxy"));
    }
    if port == Some(6432) {
        return (PoolerMode::Transaction, Some("PgBouncer (:6432)"));
    }
    (PoolerMode::Session, None)
}

pub fn resolve_pooler_capabilities(
    configured: PoolerMode,
    host: Option<&str>,
    port: Option<u16>,
) -> PoolerCapabilities {
    let (detected_mode, detected_name) = detect_pooler_mode(host, port);
    let effective = match configured {
        PoolerMode::Auto => detected_mode,
        explicit => explicit,
    };
    match effective {
        PoolerMode::Transaction => PoolerCapabilities {
            effective_mode: PoolerMode::Transaction,
            supports_named_prepared: false,
            supports_session_set: false,
            supports_listen: false,
            supports_hold_cursor: false,
            detected_pooler: detected_name,
        },
        PoolerMode::Session | PoolerMode::Auto => PoolerCapabilities {
            effective_mode: PoolerMode::Session,
            supports_named_prepared: true,
            supports_session_set: true,
            supports_listen: true,
            supports_hold_cursor: true,
            detected_pooler: detected_name,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pooler_auto_detects_supabase_neon_rds_proxy() {
        let supa = resolve_pooler_capabilities(
            PoolerMode::Auto,
            Some("aws-0-us-east-1.pooler.supabase.com"),
            Some(6543),
        );
        assert_eq!(supa.effective_mode, PoolerMode::Transaction);
        assert!(!supa.supports_named_prepared);
        assert!(!supa.supports_listen);

        let neon = resolve_pooler_capabilities(
            PoolerMode::Auto,
            Some("ep-cool-rain-1234-pooler.us-east-2.aws.neon.tech"),
            Some(5432),
        );
        assert_eq!(neon.effective_mode, PoolerMode::Transaction);

        let rds = resolve_pooler_capabilities(
            PoolerMode::Auto,
            Some("mydb.proxy-abcd1234.us-east-1.rds.amazonaws.com"),
            Some(5432),
        );
        assert_eq!(rds.effective_mode, PoolerMode::Transaction);

        let direct = resolve_pooler_capabilities(PoolerMode::Auto, Some("db.internal"), Some(5432));
        assert_eq!(direct.effective_mode, PoolerMode::Session);
        assert!(direct.supports_named_prepared);
        assert!(direct.supports_listen);
    }
}
