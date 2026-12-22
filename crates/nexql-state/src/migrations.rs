use rusqlite::{Connection, OptionalExtension as _};

use crate::store::StateError;

/// Current local SQLite schema version.
pub const CURRENT_SCHEMA_VERSION: i64 = 3;

/// The oldest schema version an app may know and still use a database this
/// build writes. Raise it only for a change older apps cannot live with, and
/// not before 1.0: 0.2.x does not look at it.
const MIN_READER_VERSION: i64 = 1;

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

/// AI chats. Additive: a version 1 binary never reads this table.
const MIGRATION_V2: &str = r#"
CREATE TABLE IF NOT EXISTS ai_sessions (
    id              TEXT PRIMARY KEY,
    title           TEXT NOT NULL,
    profile_id      TEXT,
    model           TEXT NOT NULL DEFAULT '',
    transcript_json TEXT NOT NULL,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_ai_sessions_updated ON ai_sessions(updated_at DESC);
"#;

/// Notes about the file itself, such as who may use it. Additive: older
/// binaries never read this table.
const MIGRATION_V3: &str = r#"
CREATE TABLE IF NOT EXISTS state_meta (
    key     TEXT PRIMARY KEY,
    value   TEXT NOT NULL
);
"#;

/// What a database file says about itself. Reading it changes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileVersion {
    /// Newest migration applied; 0 for a file without any.
    pub schema: i64,
    /// Schema version an app has to know to use the file.
    pub min_reader: i64,
    /// The app version that raised `min_reader`, to tell the person.
    pub min_app: Option<String>,
}

fn has_table(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT count(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |r| r.get(0),
    )
}

fn meta(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM state_meta WHERE key = ?1", [key], |r| {
        r.get(0)
    })
    .optional()
}

pub(crate) fn file_version(conn: &Connection) -> rusqlite::Result<FileVersion> {
    let schema = if has_table(conn, "schema_migrations")? {
        conn.query_row(
            "SELECT coalesce(max(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )?
    } else {
        0
    };
    let (min_reader, min_app) = if has_table(conn, "state_meta")? {
        (
            meta(conn, "min_reader_version")?.and_then(|v| v.parse().ok()),
            meta(conn, "min_reader_app")?,
        )
    } else {
        (None, None)
    };
    Ok(FileVersion {
        schema,
        min_reader: min_reader.unwrap_or(0),
        min_app,
    })
}

/// Applies forward-only additive migrations, all of them or none.
///
/// Queries must always select explicit columns rather than `SELECT *` so an
/// older N-1 binary tolerates nullable columns added by version N.
pub fn apply_migrations(conn: &Connection) -> Result<(), StateError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;",
    )?;

    // Rolls back when dropped before the commit.
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(MIGRATION_V1)?;
    tx.execute_batch(MIGRATION_V2)?;
    tx.execute_batch(MIGRATION_V3)?;
    let now = chrono::Utc::now().timestamp();
    for version in 1..=CURRENT_SCHEMA_VERSION {
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
            rusqlite::params![version, now],
        )?;
    }
    // A newer build may have written a higher number: never lower it.
    tx.execute(
        "INSERT OR IGNORE INTO state_meta (key, value) VALUES ('min_reader_version', ?1)",
        [MIN_READER_VERSION.to_string()],
    )?;
    tx.commit()?;
    Ok(())
}
