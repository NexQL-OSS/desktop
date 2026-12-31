#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use thiserror::Error;
use uuid::Uuid;

use crate::migrations::{CURRENT_SCHEMA_VERSION, apply_migrations, file_version};
use crate::models::{
    AiSessionRecord, AiSessionSummary, AuditEntry, CellOutputRecord, HistoryEntry, NewAuditEntry,
    NewHistoryEntry, PrivacyMode, QueryBaseline, SavedQuery, WorkspaceLayout,
};

#[derive(Debug, Error)]
pub enum StateError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("state lock poisoned")]
    LockPoisoned,
    #[error("the key does not open this state database")]
    BadKey,
    /// The file was written by a newer app and says older ones must not use
    /// it. It has not been changed.
    #[error("the local database needs {}", match .needs_app {
        Some(version) => format!("NexQL Desktop {version} or newer"),
        None => "a newer NexQL Desktop".to_string(),
    })]
    TooNew { needs_app: Option<String> },
    /// The copy made before an update could not be written, so the update did
    /// not run and the file is as it was.
    #[error("the local database could not be backed up before updating it: {0}")]
    Backup(String),
}

const REDACTED: &str = "/* unparseable SQL redacted under HipaaStrict */";

/// Prepares SQL text for storage.
///
/// Under `PrivacyMode::HipaaStrict` every string and number literal becomes a
/// `$n` placeholder and every comment is dropped, in all kinds of statements.
/// Text that cannot be tokenized is never stored.
pub fn sanitize_sql_for_storage(sql: &str, privacy: PrivacyMode) -> String {
    match privacy {
        PrivacyMode::Standard => sql.to_string(),
        PrivacyMode::HipaaStrict => redact(sql).unwrap_or_else(|| REDACTED.to_string()),
    }
}

fn redact(sql: &str) -> Option<String> {
    use pg_query::protobuf::Token;

    let scanned = pg_query::scan(sql).ok()?;
    let mut out = String::with_capacity(sql.len());
    let mut copied = 0usize;
    let mut parameter = 0usize;
    for token in &scanned.tokens {
        let start = usize::try_from(token.start).ok()?;
        let end = usize::try_from(token.end).ok()?;
        let replacement = match Token::try_from(token.token) {
            Ok(Token::SqlComment | Token::CComment) => String::new(),
            Ok(
                Token::Sconst
                | Token::Usconst
                | Token::Bconst
                | Token::Xconst
                | Token::Fconst
                | Token::Iconst,
            ) => {
                parameter += 1;
                format!("${parameter}")
            }
            _ => continue,
        };
        out.push_str(sql.get(copied..start)?);
        out.push_str(&replacement);
        copied = end;
    }
    out.push_str(sql.get(copied..)?);
    Some(out.trim().to_string())
}

/// Escapes LIKE wildcards so `%`, `_` and `\` in a search are literal.
fn like_escape(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    for c in word.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// True when the file starts with the unencrypted SQLite header.
fn is_plaintext_database(path: &Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 16];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut header))
        .is_ok()
        && &header == b"SQLite format 3\0"
}

#[cfg(unix)]
fn restrict_to_owner(path: &Path, mode: u32) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Windows has no mode bits; the file keeps its profile folder's per-user ACL.
#[cfg(not(unix))]
fn restrict_to_owner(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

fn open_with_key(path: &Path, key_hex: &str) -> Result<Connection, StateError> {
    if key_hex.len() != 64 || !key_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(StateError::BadKey);
    }
    let conn = Connection::open(path)?;
    conn.execute_batch(&format!("PRAGMA key = \"x'{key_hex}'\";"))?;
    // The key is only checked on the first read.
    // Only "not a database" means a wrong key: a locked or unreadable file is
    // some other problem, and the caller moves a file with a wrong key aside.
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
        .map_err(|e| match e.sqlite_error_code() {
            Some(rusqlite::ErrorCode::NotADatabase) => StateError::BadKey,
            _ => StateError::Sqlite(e),
        })?;
    Ok(conn)
}

/// `state.db.v2.bak`: the copy made before schema version 2 was updated.
fn backup_path(path: &Path, version: i64) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".v{version}.bak"));
    path.with_file_name(name)
}

/// The copy made before the last schema update of the database at `path`, if
/// there is one.
pub fn latest_backup(path: &Path) -> Option<PathBuf> {
    backups(path)
        .into_iter()
        .max_by_key(|(version, _)| *version)
        .map(|(_, file)| file)
}

fn backups(path: &Path) -> Vec<(i64, PathBuf)> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return Vec::new();
    };
    let prefix = format!("{name}.v");
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name();
            let version = file
                .to_str()?
                .strip_prefix(&prefix)?
                .strip_suffix(".bak")?
                .parse()
                .ok()?;
            Some((version, entry.path()))
        })
        .collect()
}

/// Writes an encrypted copy of the open database next to it, and removes the
/// copies of earlier updates once the new one is complete.
fn back_up(
    conn: &Connection,
    path: &Path,
    version: i64,
    key_hex: &str,
) -> Result<PathBuf, StateError> {
    let target = backup_path(path, version);
    let mut partial = target.clone().into_os_string();
    // Two copies of the app may start at once.
    partial.push(format!(".part-{}", std::process::id()));
    let partial = PathBuf::from(partial);
    let failed = |e: String| {
        let _ = std::fs::remove_file(&partial);
        StateError::Backup(e)
    };
    let _ = std::fs::remove_file(&partial);

    // Exists before SQLite writes to it, so it is never readable by others.
    std::fs::File::create(&partial).map_err(|e| failed(e.to_string()))?;
    restrict_to_owner(&partial, 0o600).map_err(|e| failed(e.to_string()))?;
    let quoted = partial.to_string_lossy().replace('\'', "''");
    conn.execute_batch(&format!(
        "ATTACH DATABASE '{quoted}' AS backup KEY \"x'{key_hex}'\";"
    ))
    .map_err(|e| failed(e.to_string()))?;
    let copied = conn.query_row("SELECT sqlcipher_export('backup')", [], |_| Ok(()));
    let detached = conn.execute_batch("DETACH DATABASE backup;");
    copied.and(detached).map_err(|e| failed(e.to_string()))?;

    // A copy that does not open is worse than none: it would be trusted.
    let same = open_with_key(&partial, key_hex)
        .and_then(|copy| Ok(file_version(&copy)?.schema == version))
        .map_err(|e| failed(e.to_string()))?;
    if !same {
        return Err(failed("the copy is not complete".into()));
    }
    std::fs::File::options()
        .write(true)
        .open(&partial)
        .and_then(|f| f.sync_all())
        .and_then(|()| std::fs::rename(&partial, &target))
        .map_err(|e| failed(e.to_string()))?;
    for (_, old) in backups(path).into_iter().filter(|(_, f)| *f != target) {
        let _ = std::fs::remove_file(old);
    }
    Ok(target)
}

/// Rewrites a database from an earlier build, which was not encrypted.
fn encrypt_existing(path: &Path, key_hex: &str) -> Result<(), StateError> {
    let encrypted = path.with_extension("db.encrypting");
    let _ = std::fs::remove_file(&encrypted);
    let quoted = encrypted.to_string_lossy().replace('\'', "''");
    {
        let conn = Connection::open(path)?;
        conn.execute_batch(&format!(
            "ATTACH DATABASE '{quoted}' AS encrypted KEY \"x'{key_hex}'\"; \
             SELECT sqlcipher_export('encrypted'); \
             DETACH DATABASE encrypted;"
        ))?;
    }
    std::fs::rename(&encrypted, path)?;
    Ok(())
}

/// Thread-safe handle to the local NexQL Desktop SQLite store.
pub struct StateStore {
    conn: Mutex<Connection>,
    privacy: PrivacyMode,
}

impl StateStore {
    /// Opens (or creates) an encrypted `state.db` at `path` and applies
    /// additive migrations. `key_hex` is 32 random bytes in hex. A plaintext
    /// database found at `path` is encrypted in place. Before an older schema
    /// is updated, an encrypted copy is written beside the file (see
    /// [`latest_backup`]). A file that says it needs a newer app is refused
    /// and left alone.
    pub fn open(
        path: impl AsRef<Path>,
        privacy: PrivacyMode,
        key_hex: &str,
    ) -> Result<Self, StateError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            restrict_to_owner(parent, 0o700)?;
        }
        if is_plaintext_database(path) {
            encrypt_existing(path, key_hex)?;
        }
        let conn = open_with_key(path, key_hex)?;
        let found = file_version(&conn)?;
        if found.min_reader > CURRENT_SCHEMA_VERSION {
            return Err(StateError::TooNew {
                needs_app: found.min_app,
            });
        }
        restrict_to_owner(path, 0o600)?;
        if (1..CURRENT_SCHEMA_VERSION).contains(&found.schema) {
            back_up(&conn, path, found.schema, key_hex)?;
        }
        apply_migrations(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            privacy,
        })
    }

    /// Opens an ephemeral in-memory store (intended for tests).
    pub fn open_in_memory(privacy: PrivacyMode) -> Result<Self, StateError> {
        let conn = Connection::open_in_memory()?;
        apply_migrations(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            privacy,
        })
    }

    pub fn privacy(&self) -> PrivacyMode {
        self.privacy
    }

    /// Executes a closure with raw SQLite access (useful for migration / N-1 tests).
    pub fn with_connection<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StateError>,
    ) -> Result<T, StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        f(&guard)
    }

    pub fn record_history(&self, entry: &NewHistoryEntry) -> Result<HistoryEntry, StateError> {
        let id = Uuid::new_v4().to_string();
        let sql_text = sanitize_sql_for_storage(&entry.sql, self.privacy);
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        guard.execute(
            "INSERT INTO history (
                id, profile_id, database_name, sql_text, statement_count,
                duration_ms, row_count, succeeded, error_code, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                entry.profile_id,
                entry.database_name,
                sql_text,
                entry.statement_count,
                entry.duration_ms,
                entry.row_count,
                i64::from(entry.succeeded),
                entry.error_code,
                entry.created_at,
            ],
        )?;
        Ok(HistoryEntry {
            id,
            profile_id: entry.profile_id.clone(),
            database_name: entry.database_name.clone(),
            sql_text,
            statement_count: entry.statement_count,
            duration_ms: entry.duration_ms,
            row_count: entry.row_count,
            succeeded: entry.succeeded,
            error_code: entry.error_code.clone(),
            created_at: entry.created_at,
        })
    }

    pub fn list_history(&self, limit: usize) -> Result<Vec<HistoryEntry>, StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        let mut stmt = guard.prepare(
            "SELECT id, profile_id, database_name, sql_text, statement_count,
                    duration_ms, row_count, succeeded, error_code, created_at
             FROM history
             ORDER BY created_at DESC, rowid DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            let succeeded_int: i64 = row.get(7)?;
            Ok(HistoryEntry {
                id: row.get(0)?,
                profile_id: row.get(1)?,
                database_name: row.get(2)?,
                sql_text: row.get(3)?,
                statement_count: row.get(4)?,
                duration_ms: row.get(5)?,
                row_count: row.get(6)?,
                succeeded: succeeded_int != 0,
                error_code: row.get(8)?,
                created_at: row.get(9)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Searches every kept history entry, newest first. Every whitespace
    /// separated word has to occur, in any order and without case. The SQL
    /// text is never logged or stored by this search.
    pub fn search_history(
        &self,
        text: &str,
        profile: Option<&str>,
        failed_only: bool,
        limit: usize,
    ) -> Result<Vec<HistoryEntry>, StateError> {
        let limit = limit.min(200) as i64;
        let mut sql = String::from(
            "SELECT id, profile_id, database_name, sql_text, statement_count,
                    duration_ms, row_count, succeeded, error_code, created_at
             FROM history WHERE 1 = 1",
        );
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        for word in text.split_whitespace() {
            let pattern = format!("%{}%", like_escape(word));
            args.push(pattern.into());
            sql.push_str(&format!(
                " AND LOWER(sql_text) LIKE LOWER(?{}) ESCAPE '\\'",
                args.len()
            ));
        }
        if let Some(profile) = profile {
            args.push(profile.to_string().into());
            sql.push_str(&format!(" AND profile_id = ?{}", args.len()));
        }
        if failed_only {
            sql.push_str(" AND succeeded = 0");
        }
        args.push(limit.into());
        sql.push_str(&format!(
            " ORDER BY created_at DESC, rowid DESC LIMIT ?{}",
            args.len()
        ));
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        let mut stmt = guard.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), |row| {
            let succeeded_int: i64 = row.get(7)?;
            Ok(HistoryEntry {
                id: row.get(0)?,
                profile_id: row.get(1)?,
                database_name: row.get(2)?,
                sql_text: row.get(3)?,
                statement_count: row.get(4)?,
                duration_ms: row.get(5)?,
                row_count: row.get(6)?,
                succeeded: succeeded_int != 0,
                error_code: row.get(8)?,
                created_at: row.get(9)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Purges expired history rows according to the active [`PrivacyMode`].
    pub fn purge_expired(&self, now_epoch_secs: i64) -> Result<usize, StateError> {
        let cutoff = now_epoch_secs - self.privacy.retention_secs();
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        let mut deleted =
            guard.execute("DELETE FROM history WHERE created_at < ?1", params![cutoff])?;
        deleted += guard.execute(
            "DELETE FROM ai_sessions WHERE updated_at < ?1",
            params![cutoff],
        )?;
        Ok(deleted)
    }

    /// Saves a chat, keeping only the [`MAX_AI_SESSIONS`] most recent.
    pub fn save_ai_session(&self, rec: &AiSessionRecord) -> Result<(), StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        guard.execute(
            "INSERT INTO ai_sessions (id, title, profile_id, model, transcript_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                profile_id = excluded.profile_id,
                model = excluded.model,
                transcript_json = excluded.transcript_json,
                updated_at = excluded.updated_at",
            params![
                rec.id,
                rec.title,
                rec.profile_id,
                rec.model,
                rec.transcript_json,
                rec.created_at,
                rec.updated_at,
            ],
        )?;
        guard.execute(
            "DELETE FROM ai_sessions WHERE id NOT IN
               (SELECT id FROM ai_sessions ORDER BY updated_at DESC LIMIT ?1)",
            params![MAX_AI_SESSIONS],
        )?;
        Ok(())
    }

    pub fn list_ai_sessions(&self, limit: usize) -> Result<Vec<AiSessionSummary>, StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        let mut stmt = guard.prepare(
            "SELECT id, title, profile_id, model, updated_at
             FROM ai_sessions ORDER BY updated_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok(AiSessionSummary {
                id: row.get(0)?,
                title: row.get(1)?,
                profile_id: row.get(2)?,
                model: row.get(3)?,
                updated_at: row.get(4)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn load_ai_session(&self, id: &str) -> Result<Option<AiSessionRecord>, StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        let mut stmt = guard.prepare(
            "SELECT id, title, profile_id, model, transcript_json, created_at, updated_at
             FROM ai_sessions WHERE id = ?1",
        )?;
        let mut rows = stmt.query_map(params![id], |row| {
            Ok(AiSessionRecord {
                id: row.get(0)?,
                title: row.get(1)?,
                profile_id: row.get(2)?,
                model: row.get(3)?,
                transcript_json: row.get(4)?,
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })?;
        rows.next().transpose().map_err(Into::into)
    }

    pub fn delete_ai_session(&self, id: &str) -> Result<(), StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        guard.execute("DELETE FROM ai_sessions WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn upsert_saved_query(&self, query: &SavedQuery) -> Result<(), StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        Self::write_saved_query(&guard, query)?;
        Ok(())
    }

    /// Stores several saved queries in one transaction, so an import lands
    /// whole or not at all.
    pub fn upsert_saved_queries(&self, queries: &[SavedQuery]) -> Result<(), StateError> {
        let mut guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        let tx = guard.transaction()?;
        for query in queries {
            Self::write_saved_query(&tx, query)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Writes one saved query row. Shared by the single and batched upserts.
    fn write_saved_query(conn: &Connection, query: &SavedQuery) -> Result<(), rusqlite::Error> {
        conn.execute(
            "INSERT INTO saved_queries (id, title, profile_id, database_name, sql_text, tags_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                profile_id = excluded.profile_id,
                database_name = excluded.database_name,
                sql_text = excluded.sql_text,
                tags_json = excluded.tags_json,
                updated_at = excluded.updated_at",
            params![
                query.id,
                query.title,
                query.profile_id,
                query.database_name,
                query.sql_text,
                query.tags_json,
                query.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn list_saved_queries(&self) -> Result<Vec<SavedQuery>, StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        let mut stmt = guard.prepare(
            "SELECT id, title, profile_id, database_name, sql_text, tags_json, updated_at
             FROM saved_queries
             ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(SavedQuery {
                id: row.get(0)?,
                title: row.get(1)?,
                profile_id: row.get(2)?,
                database_name: row.get(3)?,
                sql_text: row.get(4)?,
                tags_json: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn delete_saved_query(&self, id: &str) -> Result<(), StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        guard.execute("DELETE FROM saved_queries WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn save_workspace(&self, ws: &WorkspaceLayout) -> Result<(), StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        guard.execute(
            "INSERT INTO workspaces (id, layout_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET
                layout_json = excluded.layout_json,
                updated_at = excluded.updated_at",
            params![ws.id, ws.layout_json, ws.updated_at],
        )?;
        Ok(())
    }

    pub fn load_workspace(&self, id: &str) -> Result<Option<WorkspaceLayout>, StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        guard
            .query_row(
                "SELECT id, layout_json, updated_at FROM workspaces WHERE id = ?1",
                params![id],
                |row| {
                    Ok(WorkspaceLayout {
                        id: row.get(0)?,
                        layout_json: row.get(1)?,
                        updated_at: row.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn put_cell_output(&self, record: &CellOutputRecord) -> Result<(), StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        guard.execute(
            "INSERT INTO cell_outputs (notebook_id, cell_id, payload_json, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(notebook_id, cell_id) DO UPDATE SET
                payload_json = excluded.payload_json,
                updated_at = excluded.updated_at",
            params![
                record.notebook_id,
                record.cell_id,
                record.payload_json,
                record.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_cell_output(
        &self,
        notebook_id: &str,
        cell_id: &str,
    ) -> Result<Option<CellOutputRecord>, StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        guard
            .query_row(
                "SELECT notebook_id, cell_id, payload_json, updated_at
                 FROM cell_outputs
                 WHERE notebook_id = ?1 AND cell_id = ?2",
                params![notebook_id, cell_id],
                |row| {
                    Ok(CellOutputRecord {
                        notebook_id: row.get(0)?,
                        cell_id: row.get(1)?,
                        payload_json: row.get(2)?,
                        updated_at: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    /// Updates Welford running mean and variance (`m2`) for `sql_hash`.
    pub fn update_baseline(
        &self,
        sql_hash: &str,
        duration_ms: f64,
        updated_at: i64,
    ) -> Result<QueryBaseline, StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        let existing = guard
            .query_row(
                "SELECT sql_hash, sample_count, mean_ms, m2, min_ms, max_ms, updated_at
                 FROM query_baselines WHERE sql_hash = ?1",
                params![sql_hash],
                |row| {
                    Ok(QueryBaseline {
                        sql_hash: row.get(0)?,
                        sample_count: row.get(1)?,
                        mean_ms: row.get(2)?,
                        m2: row.get(3)?,
                        min_ms: row.get(4)?,
                        max_ms: row.get(5)?,
                        updated_at: row.get(6)?,
                    })
                },
            )
            .optional()?;

        let next = match existing {
            Some(prev) => {
                let count = prev.sample_count + 1;
                let delta = duration_ms - prev.mean_ms;
                let mean = prev.mean_ms + delta / count as f64;
                let delta2 = duration_ms - mean;
                let m2 = prev.m2 + delta * delta2;
                QueryBaseline {
                    sql_hash: sql_hash.to_string(),
                    sample_count: count,
                    mean_ms: mean,
                    m2,
                    min_ms: prev.min_ms.min(duration_ms),
                    max_ms: prev.max_ms.max(duration_ms),
                    updated_at,
                }
            }
            None => QueryBaseline {
                sql_hash: sql_hash.to_string(),
                sample_count: 1,
                mean_ms: duration_ms,
                m2: 0.0,
                min_ms: duration_ms,
                max_ms: duration_ms,
                updated_at,
            },
        };

        guard.execute(
            "INSERT INTO query_baselines (sql_hash, sample_count, mean_ms, m2, min_ms, max_ms, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(sql_hash) DO UPDATE SET
                sample_count = excluded.sample_count,
                mean_ms = excluded.mean_ms,
                m2 = excluded.m2,
                min_ms = excluded.min_ms,
                max_ms = excluded.max_ms,
                updated_at = excluded.updated_at",
            params![
                next.sql_hash,
                next.sample_count,
                next.mean_ms,
                next.m2,
                next.min_ms,
                next.max_ms,
                next.updated_at,
            ],
        )?;

        Ok(next)
    }

    pub fn record_audit(&self, entry: &NewAuditEntry) -> Result<AuditEntry, StateError> {
        let id = Uuid::new_v4().to_string();
        let sql_text = sanitize_sql_for_storage(&entry.sql, self.privacy);
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        guard.execute(
            "INSERT INTO audit_log (
                id, actor, profile_id, database_name, access_mode,
                action, sql_text, approved_by, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                id,
                entry.actor,
                entry.profile_id,
                entry.database_name,
                entry.access_mode,
                entry.action,
                sql_text,
                entry.approved_by,
                entry.created_at,
            ],
        )?;
        Ok(AuditEntry {
            id,
            actor: entry.actor.clone(),
            profile_id: entry.profile_id.clone(),
            database_name: entry.database_name.clone(),
            access_mode: entry.access_mode.clone(),
            action: entry.action.clone(),
            sql_text,
            approved_by: entry.approved_by.clone(),
            created_at: entry.created_at,
        })
    }

    pub fn list_audit(&self, limit: usize) -> Result<Vec<AuditEntry>, StateError> {
        let guard = self.conn.lock().map_err(|_| StateError::LockPoisoned)?;
        let mut stmt = guard.prepare(
            "SELECT id, actor, profile_id, database_name, access_mode,
                    action, sql_text, approved_by, created_at
             FROM audit_log
             ORDER BY created_at DESC, rowid DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok(AuditEntry {
                id: row.get(0)?,
                actor: row.get(1)?,
                profile_id: row.get(2)?,
                database_name: row.get(3)?,
                access_mode: row.get(4)?,
                action: row.get(5)?,
                sql_text: row.get(6)?,
                approved_by: row.get(7)?,
                created_at: row.get(8)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }
}

/// Chats kept; older ones are dropped on save.
pub const MAX_AI_SESSIONS: i64 = 500;

#[cfg(test)]
mod tests {
    use super::*;

    fn history_entry(profile: &str, sql: &str, succeeded: bool, at: i64) -> NewHistoryEntry {
        NewHistoryEntry {
            profile_id: profile.into(),
            database_name: "db".into(),
            sql: sql.into(),
            statement_count: 1,
            duration_ms: 1,
            row_count: None,
            succeeded,
            error_code: None,
            created_at: at,
        }
    }

    #[test]
    fn history_search_matches_words_any_order_and_escapes_wildcards() {
        let store = StateStore::open_in_memory(PrivacyMode::Standard).expect("open store");
        for (profile, sql, ok, at) in [
            ("prod", "SELECT id FROM orders WHERE total > 10", true, 10),
            ("prod", "SELECT name FROM customers", false, 20),
            ("stage", "SELECT id FROM orders WHERE total > 10", true, 30),
            ("prod", "SELECT 100% done FROM t_100", true, 40),
        ] {
            store
                .record_history(&history_entry(profile, sql, ok, at))
                .unwrap();
        }

        let rows = store.search_history("orders id", None, false, 50).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].created_at, 30);
        assert_eq!(rows[1].created_at, 10);

        assert_eq!(
            store
                .search_history("orders id", Some("prod"), false, 50)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            store
                .search_history("select", None, true, 50)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            store
                .search_history("customers", Some("prod"), true, 50)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            store
                .search_history("orders", None, true, 50)
                .unwrap()
                .len(),
            0
        );
        // `%` and `_` are literal, not wildcards.
        let rows = store.search_history("100% t_1", None, false, 50).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].created_at, 40);
        assert_eq!(store.search_history("%", None, false, 50).unwrap().len(), 1);
        assert_eq!(store.search_history("_", None, false, 50).unwrap().len(), 1);

        // Newest first and limited.
        let limited = store.search_history("select", None, false, 2).unwrap();
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0].created_at, 40);
        assert_eq!(limited[1].created_at, 30);
        assert_eq!(
            store
                .search_history("select", None, false, 999)
                .unwrap()
                .len(),
            4
        );
        // Case does not matter.
        assert_eq!(
            store
                .search_history("CUSTOMERS", None, false, 50)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            store
                .search_history("sElEcT", None, false, 50)
                .unwrap()
                .len(),
            4
        );
    }

    #[test]
    fn ai_sessions_round_trip_and_are_listed_newest_first() {
        let store = StateStore::open_in_memory(PrivacyMode::Standard).expect("open store");
        for (id, at) in [("a", 10), ("b", 30), ("c", 20)] {
            store
                .save_ai_session(&AiSessionRecord {
                    id: id.into(),
                    title: format!("chat {id}"),
                    profile_id: Some("prod".into()),
                    model: "m".into(),
                    transcript_json: "[]".into(),
                    created_at: at,
                    updated_at: at,
                })
                .unwrap();
        }
        let ids: Vec<String> = store
            .list_ai_sessions(10)
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, ["b", "c", "a"]);
        assert_eq!(store.load_ai_session("c").unwrap().unwrap().title, "chat c");
        store.delete_ai_session("c").unwrap();
        assert!(store.load_ai_session("c").unwrap().is_none());
    }

    #[test]
    fn saved_query_batch_upsert_rolls_back_on_error() {
        let store = StateStore::open_in_memory(PrivacyMode::Standard).expect("open store");
        store
            .conn
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_bad_saved_query BEFORE INSERT ON saved_queries
                 WHEN NEW.title = 'boom'
                 BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )
            .unwrap();
        let query = |id: &str, title: &str| SavedQuery {
            id: id.into(),
            title: title.into(),
            profile_id: None,
            database_name: None,
            sql_text: "SELECT 1".into(),
            tags_json: "[]".into(),
            updated_at: 1,
        };
        let failed = store.upsert_saved_queries(&[
            query("550e8400-e29b-41d4-a716-446655440000", "good"),
            query("550e8400-e29b-41d4-a716-446655440001", "boom"),
        ]);
        assert!(failed.is_err());
        assert!(store.list_saved_queries().unwrap().is_empty());

        store
            .upsert_saved_queries(&[
                query("550e8400-e29b-41d4-a716-446655440000", "good"),
                query("550e8400-e29b-41d4-a716-446655440001", "fine"),
            ])
            .unwrap();
        assert_eq!(store.list_saved_queries().unwrap().len(), 2);
    }

    #[test]
    fn hipaa_strict_strips_sql_literals_from_history() {
        let store = StateStore::open_in_memory(PrivacyMode::HipaaStrict).expect("open store");
        let saved = store
            .record_history(&NewHistoryEntry {
                profile_id: "prod".into(),
                database_name: "claims".into(),
                sql: "SELECT id FROM patients WHERE ssn = '123-45-6789' AND email = 'alice@example.com'".into(),
                statement_count: 1,
                duration_ms: 12,
                row_count: Some(1),
                succeeded: true,
                error_code: None,
                created_at: 1_700_000_000,
            })
            .expect("record history");

        assert!(!saved.sql_text.contains("123-45-6789"));
        assert!(!saved.sql_text.contains("alice@example.com"));
        assert!(saved.sql_text.contains("$1"));

        let bad = store
            .record_history(&NewHistoryEntry {
                profile_id: "prod".into(),
                database_name: "claims".into(),
                sql: "SELECT FROM WHERE '999-99-9999'".into(),
                statement_count: 1,
                duration_ms: 2,
                row_count: None,
                succeeded: false,
                error_code: Some("42601".into()),
                created_at: 1_700_000_001,
            })
            .expect("record unparseable");
        assert!(!bad.sql_text.contains("999-99-9999"));
    }

    #[test]
    fn hipaa_strict_drops_comments_and_utility_literals() {
        for (sql, secret) in [
            ("SELECT 1 -- patient SSN 123-45-6789", "123-45-6789"),
            ("SELECT /* mrn 5551234 */ name FROM p", "5551234"),
            ("COMMENT ON TABLE p IS 'John Doe, born 1970'", "John Doe"),
            ("CREATE USER bob PASSWORD 'hunter2'", "hunter2"),
            ("COPY p FROM '/data/john_doe.csv'", "john_doe"),
            ("SELECT $tag$secret body$tag$", "secret body"),
            ("SELECT * FROM p WHERE mrn = 5551234", "5551234"),
            ("SELECT 'unterminated 123-45-6789", "123-45-6789"),
        ] {
            let stored = sanitize_sql_for_storage(sql, PrivacyMode::HipaaStrict);
            assert!(!stored.contains(secret), "{sql} was stored as {stored}");
        }
        assert_eq!(
            sanitize_sql_for_storage(
                "SELECT a FROM t WHERE b = 'x' AND c > 5",
                PrivacyMode::HipaaStrict
            ),
            "SELECT a FROM t WHERE b = $1 AND c > $2"
        );
    }

    #[test]
    fn state_file_is_encrypted_private_and_migrates_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let key = "11".repeat(32);

        // A database written by the earlier, unencrypted build.
        {
            let conn = Connection::open(&path).unwrap();
            apply_migrations(&conn).unwrap();
            conn.execute(
                "INSERT INTO workspaces (id, layout_json, updated_at) VALUES ('w', 'MARKER', 1)",
                [],
            )
            .unwrap();
        }
        assert!(is_plaintext_database(&path));

        let store = StateStore::open(&path, PrivacyMode::HipaaStrict, &key).unwrap();
        assert_eq!(
            store.load_workspace("w").unwrap().unwrap().layout_json,
            "MARKER"
        );
        drop(store);

        let bytes = std::fs::read(&path).unwrap();
        assert!(!is_plaintext_database(&path));
        assert!(!bytes.windows(6).any(|w| w == b"MARKER"));
        #[cfg(unix)]
        {
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(matches!(
            StateStore::open(&path, PrivacyMode::HipaaStrict, &"22".repeat(32)),
            Err(StateError::BadKey)
        ));
    }

    #[test]
    fn retention_purges_expired_history() {
        let store = StateStore::open_in_memory(PrivacyMode::HipaaStrict).expect("open store");
        let now = 1_800_000_000;
        let old_ts = now - (31 * 24 * 60 * 60);
        let fresh_ts = now - (5 * 24 * 60 * 60);

        store
            .record_history(&NewHistoryEntry {
                profile_id: "p".into(),
                database_name: "d".into(),
                sql: "SELECT 1".into(),
                statement_count: 1,
                duration_ms: 1,
                row_count: Some(1),
                succeeded: true,
                error_code: None,
                created_at: old_ts,
            })
            .unwrap();
        store
            .record_history(&NewHistoryEntry {
                profile_id: "p".into(),
                database_name: "d".into(),
                sql: "SELECT 2".into(),
                statement_count: 1,
                duration_ms: 2,
                row_count: Some(1),
                succeeded: true,
                error_code: None,
                created_at: fresh_ts,
            })
            .unwrap();

        let deleted = store.purge_expired(now).expect("purge expired");
        assert_eq!(deleted, 1);
        let remaining = store.list_history(10).expect("list");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].created_at, fresh_ts);
    }

    #[test]
    fn welford_baseline_converges() {
        let store = StateStore::open_in_memory(PrivacyMode::Standard).unwrap();
        for (i, ms) in [10.0, 20.0, 30.0].into_iter().enumerate() {
            store.update_baseline("q1", ms, 100 + i as i64).unwrap();
        }
        let baseline = store.update_baseline("q1", 40.0, 103).unwrap();
        assert_eq!(baseline.sample_count, 4);
        assert!((baseline.mean_ms - 25.0).abs() < 1e-9);
        assert!((baseline.min_ms - 10.0).abs() < 1e-9);
        assert!((baseline.max_ms - 40.0).abs() < 1e-9);
        // Sample variance of [10, 20, 30, 40] is 500/3 => stddev ~= 12.909944
        assert!((baseline.stddev_ms() - (500.0_f64 / 3.0).sqrt()).abs() < 1e-6);
    }

    #[test]
    fn n_minus_1_reader_tolerates_expanded_schema() {
        let store = StateStore::open_in_memory(PrivacyMode::Standard).unwrap();
        store
            .with_connection(|conn| {
                conn.execute_batch(
                    "ALTER TABLE history ADD COLUMN future_trace_id TEXT DEFAULT NULL;",
                )?;
                Ok(())
            })
            .expect("expand schema");

        store
            .record_history(&NewHistoryEntry {
                profile_id: "p".into(),
                database_name: "db".into(),
                sql: "SELECT 42".into(),
                statement_count: 1,
                duration_ms: 4,
                row_count: Some(1),
                succeeded: true,
                error_code: None,
                created_at: 10,
            })
            .unwrap();

        let rows = store.list_history(10).expect("N-1 reader should succeed");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].sql_text, "SELECT 42");
    }

    #[test]
    fn cell_outputs_upsert_and_load_by_notebook_and_cell() {
        let store = StateStore::open_in_memory(PrivacyMode::Standard).unwrap();
        assert!(store.get_cell_output("nb", "c1").unwrap().is_none());

        store
            .put_cell_output(&CellOutputRecord {
                notebook_id: "nb".into(),
                cell_id: "c1".into(),
                payload_json: "{\"rows\":1}".into(),
                updated_at: 5,
            })
            .unwrap();
        store
            .put_cell_output(&CellOutputRecord {
                notebook_id: "nb".into(),
                cell_id: "c1".into(),
                payload_json: "{\"rows\":2}".into(),
                updated_at: 9,
            })
            .unwrap();
        store
            .put_cell_output(&CellOutputRecord {
                notebook_id: "other".into(),
                cell_id: "c1".into(),
                payload_json: "{}".into(),
                updated_at: 1,
            })
            .unwrap();

        let loaded = store.get_cell_output("nb", "c1").unwrap().expect("stored");
        assert_eq!(loaded.payload_json, "{\"rows\":2}");
        assert_eq!(loaded.updated_at, 9);
        assert_eq!(loaded.notebook_id, "nb");
        assert!(store.get_cell_output("nb", "missing").unwrap().is_none());
    }

    #[test]
    fn audit_entries_are_sanitized_by_privacy_mode_and_listed_newest_first() {
        let entry = |sql: &str, at: i64| NewAuditEntry {
            actor: "ric".into(),
            profile_id: "prod".into(),
            database_name: "claims".into(),
            access_mode: "read_write".into(),
            action: "execute".into(),
            sql: sql.into(),
            approved_by: Some("lead".into()),
            created_at: at,
        };

        let standard = StateStore::open_in_memory(PrivacyMode::Standard).unwrap();
        assert_eq!(standard.privacy(), PrivacyMode::Standard);
        let kept = standard
            .record_audit(&entry("UPDATE p SET x = 'secret'", 1))
            .unwrap();
        assert_eq!(kept.sql_text, "UPDATE p SET x = 'secret'");
        assert_eq!(kept.approved_by.as_deref(), Some("lead"));
        assert!(!kept.id.is_empty());

        let strict = StateStore::open_in_memory(PrivacyMode::HipaaStrict).unwrap();
        assert_eq!(strict.privacy(), PrivacyMode::HipaaStrict);
        let redacted = strict
            .record_audit(&entry("UPDATE p SET x = 'secret'", 1))
            .unwrap();
        assert!(!redacted.sql_text.contains("secret"));
        strict.record_audit(&entry("SELECT 1", 3)).unwrap();
        strict.record_audit(&entry("SELECT 2", 2)).unwrap();

        let listed = strict.list_audit(2).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].created_at, 3);
        assert_eq!(listed[1].created_at, 2);
        assert_eq!(strict.list_audit(10).unwrap().len(), 3);
    }

    #[test]
    fn open_rejects_malformed_keys_and_the_wrong_key() {
        let good = "11".repeat(32);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        assert!(matches!(
            StateStore::open(&path, PrivacyMode::Standard, "abcd"),
            Err(StateError::BadKey)
        ));
        let non_hex = "zz".repeat(32);
        assert!(matches!(
            StateStore::open(&path, PrivacyMode::Standard, &non_hex),
            Err(StateError::BadKey)
        ));

        {
            let store = StateStore::open(&path, PrivacyMode::Standard, &good).unwrap();
            store
                .record_history(&NewHistoryEntry {
                    profile_id: "p".into(),
                    database_name: "db".into(),
                    sql: "SELECT 7".into(),
                    statement_count: 1,
                    duration_ms: 1,
                    row_count: None,
                    succeeded: true,
                    error_code: None,
                    created_at: 1,
                })
                .unwrap();
        }
        let wrong = "22".repeat(32);
        assert!(matches!(
            StateStore::open(&path, PrivacyMode::Standard, &wrong),
            Err(StateError::BadKey)
        ));
        let reopened = StateStore::open(&path, PrivacyMode::Standard, &good).unwrap();
        assert_eq!(reopened.list_history(10).unwrap().len(), 1);
    }

    const KEY: &str = "3131313131313131313131313131313131313131313131313131313131313131";

    /// A database as an app that knew only schema version 2 left it.
    fn version_2_file(dir: &Path) -> PathBuf {
        let path = dir.join("state.db");
        let store = StateStore::open(&path, PrivacyMode::Standard, KEY).unwrap();
        store
            .record_history(&NewHistoryEntry {
                profile_id: "p".into(),
                database_name: "db".into(),
                sql: "SELECT 'kept'".into(),
                statement_count: 1,
                duration_ms: 1,
                row_count: None,
                succeeded: true,
                error_code: None,
                created_at: 1,
            })
            .unwrap();
        store
            .with_connection(|conn| {
                conn.execute_batch(
                    "DROP TABLE state_meta; DELETE FROM schema_migrations WHERE version > 2;",
                )?;
                Ok(())
            })
            .unwrap();
        path
    }

    fn schema_of(path: &Path) -> i64 {
        file_version(&open_with_key(path, KEY).unwrap())
            .unwrap()
            .schema
    }

    #[test]
    fn an_encrypted_copy_is_made_before_the_schema_is_updated() {
        let dir = tempfile::tempdir().unwrap();
        let path = version_2_file(dir.path());
        std::fs::write(dir.path().join("state.db.v1.bak"), b"an earlier update").unwrap();

        let store = StateStore::open(&path, PrivacyMode::Standard, KEY).unwrap();
        assert_eq!(store.list_history(10).unwrap().len(), 1);
        drop(store);
        assert_eq!(schema_of(&path), CURRENT_SCHEMA_VERSION);

        let copy = latest_backup(&path).expect("a copy");
        assert_eq!(copy, dir.path().join("state.db.v2.bak"));
        assert_eq!(schema_of(&copy), 2, "from before the update");
        assert!(!is_plaintext_database(&copy));
        #[cfg(unix)]
        assert_eq!(
            std::fs::metadata(&copy).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!dir.path().join("state.db.v1.bak").exists(), "one is kept");

        // Nothing to update: no new copy, and the old one stays.
        let before = std::fs::read(&copy).unwrap();
        drop(StateStore::open(&path, PrivacyMode::Standard, KEY).unwrap());
        assert_eq!(std::fs::read(&copy).unwrap(), before);

        // The copy opens as a database of its own.
        let restored = StateStore::open(&copy, PrivacyMode::Standard, KEY).unwrap();
        assert_eq!(
            restored.list_history(10).unwrap()[0].sql_text,
            "SELECT 'kept'"
        );
    }

    #[test]
    fn a_new_database_needs_no_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        drop(StateStore::open(&path, PrivacyMode::Standard, KEY).unwrap());
        assert_eq!(latest_backup(&path), None);
    }

    #[test]
    fn a_failed_copy_leaves_the_database_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = version_2_file(dir.path());
        let earlier = dir.path().join("state.db.v1.bak");
        std::fs::write(&earlier, b"an earlier update").unwrap();
        // The copy cannot be put in place: a folder has its name.
        std::fs::create_dir_all(dir.path().join("state.db.v2.bak/x")).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(
            StateStore::open(&path, PrivacyMode::Standard, KEY),
            Err(StateError::Backup(_))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(schema_of(&path), 2);
        assert!(earlier.exists(), "the last good copy is kept");
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".part"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_file_for_newer_apps_is_refused_and_not_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let store = StateStore::open(&path, PrivacyMode::Standard, KEY).unwrap();
        store
            .with_connection(|conn| {
                conn.execute_batch(&format!(
                    "UPDATE state_meta SET value = '{}' WHERE key = 'min_reader_version'; \
                     INSERT INTO state_meta VALUES ('min_reader_app', '2.0.0'); \
                     INSERT INTO schema_migrations VALUES ({}, 1); \
                     PRAGMA wal_checkpoint(TRUNCATE);",
                    CURRENT_SCHEMA_VERSION + 1,
                    CURRENT_SCHEMA_VERSION + 1,
                ))?;
                Ok(())
            })
            .unwrap();
        drop(store);
        let before = std::fs::read(&path).unwrap();
        let err = StateStore::open(&path, PrivacyMode::Standard, KEY)
            .err()
            .expect("refused");
        assert!(matches!(err, StateError::TooNew { .. }));
        assert_eq!(
            err.to_string(),
            "the local database needs NexQL Desktop 2.0.0 or newer"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    /// Newer, but it does not ask for a newer app: used as it is, and its
    /// version is not lowered.
    #[test]
    fn a_newer_file_that_older_apps_may_use_stays_newer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let newer = CURRENT_SCHEMA_VERSION + 1;
        let store = StateStore::open(&path, PrivacyMode::Standard, KEY).unwrap();
        store
            .with_connection(|conn| {
                conn.execute_batch(&format!(
                    "UPDATE state_meta SET value = '2' WHERE key = 'min_reader_version'; \
                     INSERT INTO schema_migrations VALUES ({newer}, 1);"
                ))?;
                Ok(())
            })
            .unwrap();
        drop(store);
        drop(StateStore::open(&path, PrivacyMode::Standard, KEY).unwrap());
        let found = file_version(&open_with_key(&path, KEY).unwrap()).unwrap();
        assert_eq!((found.schema, found.min_reader), (newer, 2));
        assert_eq!(latest_backup(&path), None);
    }

    /// The caller moves a file with a wrong key aside, so a file that is only
    /// busy must not be reported as one.
    #[test]
    fn a_locked_file_is_not_a_wrong_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        drop(StateStore::open(&path, PrivacyMode::Standard, KEY).unwrap());
        let other = open_with_key(&path, KEY).unwrap();
        other
            .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE;")
            .unwrap();
        assert!(matches!(
            StateStore::open(&path, PrivacyMode::Standard, KEY),
            Err(StateError::Sqlite(_))
        ));
    }
}
