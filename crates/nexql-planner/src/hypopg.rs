use nexql_desktop_engine::{PinnedSession, ensure_read_only, quote_literal};
use pg_query::protobuf::node::Node as NodeEnum;

use crate::PlannerError;
use crate::diff::PlanDiff;
use crate::plan::ExplainPlan;

#[derive(Debug, Clone)]
pub struct WhatIfResult {
    pub index_ddl: String,
    pub safe_migration_sql: String,
    pub before: ExplainPlan,
    pub after: ExplainPlan,
    pub diff: PlanDiff,
}

/// Ensures `ddl` parses as a single PostgreSQL `CREATE INDEX` statement.
pub fn validate_candidate_index_ddl(ddl: &str) -> Result<String, PlannerError> {
    let trimmed = ddl.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return Err(PlannerError::UnsafeSql("Index DDL cannot be empty".into()));
    }
    let parsed = nexql_policy::parse_statement(trimmed)
        .map_err(|e| PlannerError::UnsafeSql(format!("Invalid SQL syntax: {e}")))?;
    if parsed.protobuf.stmts.len() != 1 {
        return Err(PlannerError::UnsafeSql(
            "Candidate must be a single CREATE INDEX statement".into(),
        ));
    }
    let node = parsed
        .protobuf
        .stmts
        .first()
        .and_then(|s| s.stmt.as_ref())
        .and_then(|n| n.node.as_ref());
    if !matches!(node, Some(NodeEnum::IndexStmt(_))) {
        return Err(PlannerError::UnsafeSql(
            "Only CREATE INDEX statements can be tested in hypopg".into(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Converts a validated `CREATE INDEX` into a safe non-blocking `CONCURRENTLY` migration.
pub fn to_concurrent_migration(ddl: &str) -> String {
    let trimmed = ddl.trim().trim_end_matches(';').trim();
    let lower = trimmed.to_ascii_lowercase();
    let body = if lower.starts_with("create unique index concurrently if not exists ")
        || lower.starts_with("create index concurrently if not exists ")
    {
        trimmed.to_string()
    } else if lower.starts_with("create unique index ") {
        format!(
            "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS {}",
            &trimmed["create unique index ".len()..]
        )
    } else if lower.starts_with("create index ") {
        format!(
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS {}",
            &trimmed["create index ".len()..]
        )
    } else {
        trimmed.to_string()
    };
    format!("{body};")
}

/// Strips `CONCURRENTLY` and `IF NOT EXISTS` before passing DDL to `hypopg_create_index`.
fn to_hypopg_create_arg(ddl: &str) -> String {
    let mut out = ddl.trim().trim_end_matches(';').trim().to_string();
    for needle in [
        "CONCURRENTLY ",
        "concurrently ",
        "IF NOT EXISTS ",
        "if not exists ",
    ] {
        out = out.replace(needle, "");
    }
    out
}

pub async fn check_hypopg_available(session: &PinnedSession) -> Result<bool, PlannerError> {
    let rows = session
        .query_rows("SELECT EXISTS (SELECT 1 FROM pg_extension WHERE extname = 'hypopg')::text")
        .await?;
    let available = rows
        .first()
        .and_then(|r| r.first())
        .and_then(|v| v.as_deref())
        .is_some_and(|s| s == "t" || s.eq_ignore_ascii_case("true"));
    Ok(available)
}

/// Runs `EXPLAIN (FORMAT JSON)` before and after a virtual `hypopg` index,
/// always resetting session hypothetical indexes afterwards.
pub async fn evaluate_what_if(
    session: &PinnedSession,
    query_sql: &str,
    index_ddl: &str,
) -> Result<WhatIfResult, PlannerError> {
    let clean_query = query_sql.trim().trim_end_matches(';').trim();
    ensure_read_only(clean_query)
        .map_err(|e| PlannerError::UnsafeSql(format!("What-if query must be read-only: {e}")))?;

    let validated = validate_candidate_index_ddl(index_ddl)?;
    let safe_migration_sql = to_concurrent_migration(&validated);

    if !check_hypopg_available(session).await? {
        return Err(PlannerError::UnsafeSql(
            "Extension `hypopg` is not installed on this database (`CREATE EXTENSION hypopg;` needed)".into(),
        ));
    }

    let explain_sql = format!("EXPLAIN (FORMAT JSON) {clean_query}");
    let before_raw = fetch_explain_json(session, &explain_sql).await?;
    let before = ExplainPlan::from_json_str(&before_raw)?;

    let hypo_arg = to_hypopg_create_arg(&validated);
    let create_sql = format!("SELECT hypopg_create_index({})", quote_literal(&hypo_arg));
    let create_res = session.query_rows(&create_sql).await;
    if let Err(err) = create_res {
        let _ = session.query_rows("SELECT hypopg_reset()").await;
        return Err(PlannerError::Engine(err));
    }

    let after_res = fetch_explain_json(session, &explain_sql).await;
    let _ = session.query_rows("SELECT hypopg_reset()").await;
    let after_raw = after_res?;
    let after = ExplainPlan::from_json_str(&after_raw)?;
    let diff = PlanDiff::compare(&before, &after);

    Ok(WhatIfResult {
        index_ddl: validated,
        safe_migration_sql,
        before,
        after,
        diff,
    })
}

async fn fetch_explain_json(
    session: &PinnedSession,
    explain_sql: &str,
) -> Result<String, PlannerError> {
    let rows = session.query_rows(explain_sql).await?;
    let raw = rows
        .first()
        .and_then(|r| r.first())
        .and_then(|v| v.as_deref())
        .ok_or_else(|| PlannerError::InvalidPlan("EXPLAIN returned zero rows".into()))?;
    Ok(raw.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_must_be_exactly_one_create_index() {
        assert_eq!(
            validate_candidate_index_ddl("  CREATE INDEX ON orders (total);  ").unwrap(),
            "CREATE INDEX ON orders (total)"
        );
        for bad in [
            "",
            "   ;",
            "CREATE INDEX a ON t(x); DROP TABLE t",
            "not sql at all (",
            "SELECT 1",
            "CREATE TABLE t (a int)",
        ] {
            let err = validate_candidate_index_ddl(bad).unwrap_err();
            assert!(matches!(err, PlannerError::UnsafeSql(_)), "{bad}: {err}");
        }
    }

    #[test]
    fn migrations_are_built_concurrently_and_idempotently() {
        assert_eq!(
            to_concurrent_migration("CREATE INDEX idx ON t (a);"),
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx ON t (a);"
        );
        assert_eq!(
            to_concurrent_migration("create unique index u on t (a)"),
            "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS u on t (a);"
        );
        // Already concurrent statements are kept as they are.
        assert_eq!(
            to_concurrent_migration("CREATE INDEX CONCURRENTLY IF NOT EXISTS i ON t (a)"),
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS i ON t (a);"
        );
        assert_eq!(
            to_concurrent_migration("create unique index concurrently if not exists i on t (a);"),
            "create unique index concurrently if not exists i on t (a);"
        );
        // Anything else is passed through with a terminating semicolon.
        assert_eq!(to_concurrent_migration("SELECT 1"), "SELECT 1;");
    }

    #[test]
    fn hypothetical_index_arguments_drop_concurrency_clauses() {
        assert_eq!(
            to_hypopg_create_arg("CREATE INDEX CONCURRENTLY IF NOT EXISTS idx ON t (a);"),
            "CREATE INDEX idx ON t (a)"
        );
        assert_eq!(
            to_hypopg_create_arg("create index concurrently on t (a)"),
            "create index on t (a)"
        );
    }
}
