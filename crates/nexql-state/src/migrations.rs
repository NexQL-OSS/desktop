use rusqlite::Connection;

use crate::store::StateError;

/// Current local SQLite schema version.
pub const CURRENT_SCHEMA_VERSION: i64 = 1;

const MIGRATION_V1: &str = r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
    version     INTEGER PRIMARY KEY,
    applied_at  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS history (
    id              TEXT PRIMARY KEY,
    profile_id      TEXT NOT NULL,
    database_name   TEXT NOT NULL,
    sql_text        TEXT NOT NULL,
    statement_count INTEGER NOT NULL,
    duration_ms     INTEGER NOT NULL,
    row_count       INTEGER,
    succeeded       INTEGER NOT NULL,
    error_code      TEXT,
    created_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_history_created_at ON history(created_at DESC);

CREATE TABLE IF NOT EXISTS saved_queries (
    id              TEXT PRIMARY KEY,
    title           TEXT NOT NULL,
    profile_id      TEXT,
    database_name   TEXT,
    sql_text        TEXT NOT NULL,
    tags_json       TEXT NOT NULL DEFAULT '[]',
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS workspaces (
    id              TEXT PRIMARY KEY,
    layout_json     TEXT NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS cell_outputs (
    notebook_id     TEXT NOT NULL,
    cell_id         TEXT NOT NULL,
    payload_json    TEXT NOT NULL,
    updated_at      INTEGER NOT NULL,
    PRIMARY KEY (notebook_id, cell_id)
);

CREATE TABLE IF NOT EXISTS query_baselines (
    sql_hash        TEXT PRIMARY KEY,
    sample_count    INTEGER NOT NULL,
    mean_ms         REAL NOT NULL,
    m2              REAL NOT NULL,
    min_ms          REAL NOT NULL,
    max_ms          REAL NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS audit_log (
    id              TEXT PRIMARY KEY,
    actor           TEXT NOT NULL,
    profile_id      TEXT NOT NULL,
    database_name   TEXT NOT NULL,
    access_mode     TEXT NOT NULL,
    action          TEXT NOT NULL,
    sql_text        TEXT NOT NULL,
    approved_by     TEXT,
    created_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_audit_created_at ON audit_log(created_at DESC);
"#;

/// Applies forward-only additive migrations.
///
/// Queries must always select explicit columns rather than `SELECT *` so an
/// older N-1 binary tolerates nullable columns added by version N.
pub fn apply_migrations(conn: &Connection) -> Result<(), StateError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;",
    )?;

    conn.execute_batch(MIGRATION_V1)?;
    let now = chrono::Utc::now().timestamp();
    conn.execute(
        "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
        rusqlite::params![CURRENT_SCHEMA_VERSION, now],
    )?;
    Ok(())
}
