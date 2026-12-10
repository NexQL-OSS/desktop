use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use nexql_conn::ConnectionParams;
use nexql_desktop_engine::quote_ident;
use uuid::Uuid;

pub const ACTIVITY_QUERY_SQL: &str = "\
SELECT pid,
       usename,
       datname,
       state,
       wait_event_type,
       wait_event,
       age(clock_timestamp(), query_start)::text AS duration,
       pg_blocking_pids(pid)::text AS blocking_pids,
       left(query, 200) AS query
FROM pg_stat_activity
WHERE datname = current_database()
  AND pid <> pg_backend_pid()
ORDER BY query_start DESC NULLS LAST;";

/// Works on every supported server: the dead-tuple column was renamed in 17.
pub const PROGRESS_VACUUM_SQL: &str = "\
SELECT p.pid,
       p.datname,
       p.relid::regclass::text AS table_name,
       p.phase,
       p.heap_blks_total,
       p.heap_blks_scanned,
       p.heap_blks_vacuumed,
       p.index_vacuum_count,
       coalesce(to_jsonb(p) ->> 'num_dead_item_ids',
                to_jsonb(p) ->> 'num_dead_tuples') AS dead_items
FROM pg_stat_progress_vacuum p";

/// One `(label, value)` row per headline number.
pub const DASHBOARD_SQL: &str = "\
WITH a AS (
  SELECT * FROM pg_stat_activity
  WHERE datname = current_database() AND pid <> pg_backend_pid()
), d AS (
  SELECT * FROM pg_stat_database WHERE datname = current_database()
)
SELECT label, value FROM (VALUES
  (1, 'Server version', current_setting('server_version')),
  (2, 'Database size', pg_size_pretty(pg_database_size(current_database()))),
  (3, 'Connections (all databases)',
      (SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'client backend')::text
      || ' of ' || current_setting('max_connections')),
  (4, 'Active here', (SELECT count(*) FROM a WHERE state = 'active')::text),
  (5, 'Idle in transaction', (SELECT count(*) FROM a WHERE state LIKE 'idle in transaction%')::text),
  (6, 'Waiting on locks', (SELECT count(*) FROM a WHERE wait_event_type = 'Lock')::text),
  (7, 'Longest running query',
      coalesce((SELECT max(clock_timestamp() - query_start) FROM a WHERE state = 'active')::text, 'none')),
  (8, 'Cache hit ratio',
      coalesce((SELECT round(100.0 * blks_hit / nullif(blks_hit + blks_read, 0), 2) FROM d)::text || ' %', 'n/a')),
  (9, 'Commits / rollbacks', (SELECT xact_commit || ' / ' || xact_rollback FROM d)),
  (10, 'Deadlocks', (SELECT deadlocks FROM d)::text),
  (11, 'Temp files written', (SELECT pg_size_pretty(temp_bytes) FROM d))
) AS t(position, label, value)
ORDER BY position";

/// Every session that blocks or is blocked.
pub const LOCKS_SQL: &str = "\
WITH s AS (
  SELECT pid, usename, state, wait_event_type, pg_blocking_pids(pid) AS blockers,
         age(clock_timestamp(), query_start)::text AS duration,
         left(regexp_replace(query, '\\s+', ' ', 'g'), 160) AS query
  FROM pg_stat_activity
)
SELECT pid, usename, state, array_to_string(blockers, ' '), duration, query
FROM s
WHERE cardinality(blockers) > 0
   OR pid IN (SELECT unnest(blockers) FROM s)
ORDER BY pid";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockSession {
    pub pid: i32,
    pub user: String,
    pub state: String,
    pub blocked_by: Vec<i32>,
    pub duration: String,
    pub query: String,
}

/// Parses the rows of [`LOCKS_SQL`].
pub fn parse_lock_rows(rows: &[Vec<Option<String>>]) -> Vec<LockSession> {
    let text = |row: &[Option<String>], i: usize| row.get(i).cloned().flatten().unwrap_or_default();
    rows.iter()
        .filter_map(|row| {
            Some(LockSession {
                pid: text(row, 0).parse().ok()?,
                user: text(row, 1),
                state: text(row, 2),
                blocked_by: text(row, 3)
                    .split_whitespace()
                    .filter_map(|p| p.parse().ok())
                    .collect(),
                duration: text(row, 4),
                query: text(row, 5),
            })
        })
        .collect()
}

/// Orders sessions so that each blocker is followed by what it blocks, with the
/// depth to indent by. Deadlocked sessions appear once.
pub fn lock_tree(sessions: &[LockSession]) -> Vec<(usize, LockSession)> {
    let by_pid: BTreeMap<i32, &LockSession> = sessions.iter().map(|s| (s.pid, s)).collect();
    let mut children: BTreeMap<i32, Vec<i32>> = BTreeMap::new();
    for session in sessions {
        for blocker in &session.blocked_by {
            children.entry(*blocker).or_default().push(session.pid);
        }
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut visit = |root: i32| {
        let mut stack = vec![(0usize, root)];
        while let Some((depth, pid)) = stack.pop() {
            let Some(session) = by_pid.get(&pid) else {
                continue;
            };
            if !seen.insert(pid) {
                continue;
            }
            out.push((depth, (*session).clone()));
            for child in children.get(&pid).into_iter().flatten().rev() {
                stack.push((depth + 1, *child));
            }
        }
    };
    // Heads of chains first, then anything left over inside a cycle.
    for session in sessions {
        let waits_on_listed = session.blocked_by.iter().any(|p| by_pid.contains_key(p));
        if !waits_on_listed {
            visit(session.pid);
        }
    }
    for session in sessions {
        visit(session.pid);
    }
    out
}

pub fn cancel_backend_sql(pid: i32) -> String {
    format!("SELECT pg_cancel_backend({pid})")
}

pub fn terminate_backend_sql(pid: i32) -> String {
    format!("SELECT pg_terminate_backend({pid})")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenanceOp {
    Vacuum,
    VacuumAnalyze,
    VacuumFull,
    Analyze,
    ReindexTable,
}

impl MaintenanceOp {
    pub fn label(self) -> &'static str {
        match self {
            Self::Vacuum => "VACUUM",
            Self::VacuumAnalyze => "VACUUM ANALYZE",
            Self::VacuumFull => "VACUUM FULL",
            Self::Analyze => "ANALYZE",
            Self::ReindexTable => "REINDEX",
        }
    }
}

/// Splits `schema.table` into its parts, honouring `"quoted.names"`. Unquoted
/// parts are taken as typed.
fn split_qualified(raw: &str) -> Result<Vec<String>, String> {
    let mut parts = vec![String::new()];
    let mut chars = raw.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        let last = parts.len() - 1;
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                parts[last].push('"');
            }
            '"' => quoted = !quoted,
            '.' if !quoted => parts.push(String::new()),
            c => parts[last].push(c),
        }
    }
    if quoted || parts.len() > 2 || parts.iter().any(String::is_empty) {
        return Err(format!("`{raw}` is not a table name (use schema.table)"));
    }
    Ok(parts)
}

pub fn build_maintenance_sql(
    op: MaintenanceOp,
    table_ref: &str,
    verbose: bool,
) -> Result<String, String> {
    let trimmed = table_ref.trim();
    if trimmed.is_empty() {
        return Err("Target table name is required for maintenance".into());
    }
    let table = split_qualified(trimmed)?
        .iter()
        .map(|p| quote_ident(p))
        .collect::<Vec<_>>()
        .join(".");
    let command = match (op, verbose) {
        (MaintenanceOp::Vacuum, false) => "VACUUM",
        (MaintenanceOp::Vacuum, true) => "VACUUM (VERBOSE)",
        (MaintenanceOp::VacuumAnalyze, false) => "VACUUM (ANALYZE)",
        (MaintenanceOp::VacuumAnalyze, true) => "VACUUM (VERBOSE, ANALYZE)",
        (MaintenanceOp::VacuumFull, false) => "VACUUM (FULL)",
        (MaintenanceOp::VacuumFull, true) => "VACUUM (FULL, VERBOSE)",
        (MaintenanceOp::Analyze, false) => "ANALYZE",
        (MaintenanceOp::Analyze, true) => "ANALYZE VERBOSE",
        (MaintenanceOp::ReindexTable, false) => "REINDEX TABLE",
        (MaintenanceOp::ReindexTable, true) => "REINDEX (VERBOSE) TABLE",
    };
    Ok(format!("{command} {table};"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupFormat {
    Custom,
    PlainSql,
    Directory,
    Tar,
}

impl BackupFormat {
    pub fn flag_value(self) -> &'static str {
        match self {
            Self::Custom => "c",
            Self::PlainSql => "p",
            Self::Directory => "d",
            Self::Tar => "t",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Custom => "Custom (.dump)",
            Self::PlainSql => "Plain SQL (.sql)",
            Self::Directory => "Directory",
            Self::Tar => "Tar (.tar)",
        }
    }
}

#[derive(Debug, Clone)]
pub struct BackupOptions {
    pub format: BackupFormat,
    pub schema_only: bool,
    pub data_only: bool,
    pub jobs: u16,
    pub output_path: PathBuf,
}

/// Ephemeral `0600` `.pgpass` credential file removed automatically when dropped.
pub struct PgPassTempFile {
    path: PathBuf,
}

impl PgPassTempFile {
    pub fn create(params: &ConnectionParams) -> std::io::Result<Option<Self>> {
        let params = with_url_fields(params);
        let Some(ref password) = params.password else {
            return Ok(None);
        };
        let dir =
            std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
        let path = dir.join(format!("nexql-pgpass-{}.conf", Uuid::new_v4()));

        let field = |v: &Option<String>| {
            v.as_deref()
                .filter(|s| !s.is_empty())
                .map_or_else(|| "*".to_string(), escape_pgpass_field)
        };
        let port = params
            .port
            .map_or_else(|| "*".to_string(), |p| p.to_string());

        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        writeln!(
            file,
            "{}:{port}:{}:{}:{}",
            field(&params.host),
            field(&params.dbname),
            field(&params.user),
            escape_pgpass_field(password)
        )?;
        file.flush()?;
        Ok(Some(Self { path }))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PgPassTempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn escape_pgpass_field(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace(':', "\\:")
}

/// Profiles may be given as one URL; the PostgreSQL tools need the parts.
fn with_url_fields(params: &ConnectionParams) -> ConnectionParams {
    let Some(Ok(parsed)) = params.url.as_deref().map(nexql_conn::params_from_url) else {
        return params.clone();
    };
    ConnectionParams {
        host: params.host.clone().or(parsed.host),
        port: params.port.or(parsed.port),
        dbname: params.dbname.clone().or(parsed.dbname),
        user: params.user.clone().or(parsed.user),
        password: params.password.clone().or(parsed.password),
        sslmode: params.sslmode.clone().or(parsed.sslmode),
        sslcert: params.sslcert.clone().or(parsed.sslcert),
        sslkey: params.sslkey.clone().or(parsed.sslkey),
        sslrootcert: params.sslrootcert.clone().or(parsed.sslrootcert),
        ..params.clone()
    }
}

/// Environment for `psql`, `pg_dump` and `pg_restore` so they connect with the
/// same server and TLS settings as the app. Passwords go through `PGPASSFILE`.
pub fn libpq_env(
    params: &ConnectionParams,
    tunneled: bool,
    pgpass: Option<&Path>,
) -> Vec<(String, String)> {
    let params = with_url_fields(params);
    let port = params.port.map(|p| p.to_string());
    let mut env: Vec<(String, String)> = [
        ("PGHOST", params.host.as_deref()),
        ("PGPORT", port.as_deref()),
        ("PGDATABASE", params.dbname.as_deref()),
        ("PGUSER", params.user.as_deref()),
        ("PGSSLMODE", params.sslmode.as_deref()),
        ("PGSSLROOTCERT", params.sslrootcert.as_deref()),
        ("PGSSLCERT", params.sslcert.as_deref()),
        ("PGSSLKEY", params.sslkey.as_deref()),
    ]
    .into_iter()
    .filter_map(|(key, value)| {
        value
            .filter(|v| !v.is_empty())
            .map(|v| (key.to_string(), v.to_string()))
    })
    .collect();
    env.push(("PGAPPNAME".into(), "NexQL Desktop".into()));
    if tunneled {
        env.push(("PGHOSTADDR".into(), "127.0.0.1".into()));
    }
    if let Some(path) = pgpass {
        env.push(("PGPASSFILE".into(), path.display().to_string()));
    }
    env
}

/// `pg_dump` flags. Connection settings come from [`libpq_env`].
pub fn build_pg_dump_args(opts: &BackupOptions) -> Vec<String> {
    let mut args = vec![
        "--no-password".to_string(),
        format!("--format={}", opts.format.flag_value()),
        format!("--file={}", opts.output_path.display()),
    ];
    if opts.schema_only && !opts.data_only {
        args.push("--schema-only".to_string());
    } else if opts.data_only && !opts.schema_only {
        args.push("--data-only".to_string());
    }
    if opts.format == BackupFormat::Directory && opts.jobs > 1 {
        args.push(format!("--jobs={}", opts.jobs));
    }
    args
}

/// `pg_restore` flags. `database` is required, or `pg_restore` only prints SQL.
pub fn build_pg_restore_args(
    database: &str,
    input_path: &Path,
    clean: bool,
    jobs: u16,
) -> Vec<String> {
    let mut args = vec!["--no-password".to_string(), format!("--dbname={database}")];
    if clean {
        args.push("--clean".to_string());
        args.push("--if-exists".to_string());
    }
    if jobs > 1 {
        args.push(format!("--jobs={jobs}"));
    }
    args.push(input_path.display().to_string());
    args
}

/// Database name the tools should restore into.
pub fn database_name(params: &ConnectionParams) -> String {
    with_url_fields(params)
        .dbname
        .unwrap_or_else(|| "postgres".into())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn maintenance_sql_quotes_identifiers_and_supports_verbose() {
        assert_eq!(
            build_maintenance_sql(MaintenanceOp::VacuumAnalyze, "public.orders", false).unwrap(),
            "VACUUM (ANALYZE) \"public\".\"orders\";"
        );
        assert_eq!(
            build_maintenance_sql(MaintenanceOp::VacuumFull, "\"public\".\"a.b\"", true).unwrap(),
            "VACUUM (FULL, VERBOSE) \"public\".\"a.b\";"
        );
        assert_eq!(
            build_maintenance_sql(MaintenanceOp::ReindexTable, "orders", false).unwrap(),
            "REINDEX TABLE \"orders\";"
        );
        assert!(build_maintenance_sql(MaintenanceOp::Analyze, "   ", false).is_err());
        assert!(build_maintenance_sql(MaintenanceOp::Analyze, "a.b.c", false).is_err());
    }

    #[test]
    fn backup_tools_get_tls_settings_and_never_the_password() {
        let params = ConnectionParams {
            url: Some(
                "postgres://svc_ro:ULTRA_SECRET_TOKEN@db.internal:5432/nexql_prod?sslmode=require"
                    .into(),
            ),
            ..Default::default()
        };
        let env = libpq_env(&params, false, None);
        assert!(
            env.contains(&("PGSSLMODE".into(), "require".into())),
            "{env:?}"
        );
        assert!(env.contains(&("PGHOST".into(), "db.internal".into())));
        assert!(!env.iter().any(|(_, v)| v.contains("ULTRA_SECRET_TOKEN")));

        let dump = build_pg_dump_args(&BackupOptions {
            format: BackupFormat::Custom,
            schema_only: false,
            data_only: false,
            jobs: 1,
            output_path: PathBuf::from("/tmp/backup.dump"),
        });
        assert!(dump.contains(&"--format=c".to_string()));
        let restore = build_pg_restore_args(
            &database_name(&params),
            Path::new("/tmp/backup.dump"),
            true,
            4,
        );
        assert!(restore.contains(&"--dbname=nexql_prod".to_string()));
        assert!(restore.contains(&"--jobs=4".to_string()));
        for arg in dump.iter().chain(&restore) {
            assert!(!arg.contains("ULTRA_SECRET_TOKEN"));
        }
    }

    #[test]
    fn pgpass_temp_file_sets_0600_and_cleans_up_on_drop() {
        let params = ConnectionParams {
            host: Some("127.0.0.1".into()),
            port: Some(5432),
            dbname: Some("app".into()),
            user: Some("postgres".into()),
            password: Some("sec:ret\\1".into()),
            ..Default::default()
        };
        let path_copy;
        {
            let pgpass = PgPassTempFile::create(&params).unwrap().unwrap();
            path_copy = pgpass.path().to_path_buf();
            let contents = fs::read_to_string(&path_copy).unwrap();
            assert_eq!(contents, "127.0.0.1:5432:app:postgres:sec\\:ret\\\\1\n");
            let mode = fs::metadata(&path_copy).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert!(!path_copy.exists());
    }

    #[test]
    fn lock_tree_nests_waiters_under_their_blocker() {
        let session = |pid, blocked_by: &[i32]| LockSession {
            pid,
            user: String::new(),
            state: String::new(),
            blocked_by: blocked_by.to_vec(),
            duration: String::new(),
            query: String::new(),
        };
        let sessions = [
            session(30, &[20]),
            session(20, &[10]),
            session(10, &[]),
            session(40, &[10]),
            // A deadlock pair must not loop forever.
            session(50, &[60]),
            session(60, &[50]),
        ];
        let tree: Vec<(usize, i32)> = lock_tree(&sessions)
            .into_iter()
            .map(|(d, s)| (d, s.pid))
            .collect();
        assert_eq!(
            tree,
            vec![(0, 10), (1, 20), (2, 30), (1, 40), (0, 50), (1, 60)]
        );
    }
}
