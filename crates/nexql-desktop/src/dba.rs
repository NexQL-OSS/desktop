use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use nexql_conn::ConnectionParams;
use nexql_desktop_engine::quote_ident;
use uuid::Uuid;

/// The columns of a session row, read by [`parse_sessions`]. `$WHERE` is
/// replaced by each query's filter.
macro_rules! session_sql {
    ($with:literal, $from:literal, $where:literal, $order:literal) => {
        concat!(
            $with,
            "SELECT a.pid,\n",
            "       coalesce(a.usename, ''),\n",
            "       coalesce(a.application_name, ''),\n",
            "       coalesce(host(a.client_addr), 'local'),\n",
            "       coalesce(a.state, ''),\n",
            "       coalesce(a.wait_event_type, ''),\n",
            "       coalesce(a.wait_event, ''),\n",
            "       extract(epoch FROM clock_timestamp() - a.query_start)::float8,\n",
            "       extract(epoch FROM clock_timestamp() - a.xact_start)::float8,\n",
            "       array_to_string(pg_blocking_pids(a.pid), ' '),\n",
            "       CASE WHEN a.wait_event_type = 'Lock' THEN\n",
            "         (SELECT l.mode || ' on ' || coalesce(l.relation::regclass::text, l.locktype)\n",
            "            FROM pg_locks l WHERE l.pid = a.pid AND NOT l.granted LIMIT 1)\n",
            "       END,\n",
            "       left(coalesce(a.query, ''), 4000)\n",
            "FROM ",
            $from,
            "\nWHERE ",
            $where,
            "\nORDER BY ",
            $order
        )
    };
}

/// Client sessions on this database: blocked ones first, then the longest
/// running, then idle ones.
pub const ACTIVITY_QUERY_SQL: &str = session_sql!(
    "",
    "pg_stat_activity a",
    "a.datname = current_database() AND a.pid <> pg_backend_pid()\n  AND a.backend_type = 'client backend'",
    "cardinality(pg_blocking_pids(a.pid)) > 0 DESC,\n  a.state = 'active' DESC,\n  a.state LIKE 'idle in transaction%' DESC,\n  a.query_start NULLS LAST"
);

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

/// Every session that blocks or is blocked, on any database.
pub const LOCKS_SQL: &str = session_sql!(
    "WITH b AS (SELECT pid, pg_blocking_pids(pid) AS blockers FROM pg_stat_activity)\n",
    "pg_stat_activity a JOIN b USING (pid)",
    "cardinality(b.blockers) > 0 OR a.pid IN (SELECT unnest(blockers) FROM b)",
    "a.pid"
);

/// One server session, as the Activity and Locks tabs show it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionRow {
    pub pid: i32,
    pub user: String,
    pub application: String,
    pub client: String,
    pub state: String,
    pub wait_type: String,
    pub wait_event: String,
    /// Seconds since the current (or last) statement started.
    pub query_secs: Option<f64>,
    /// Seconds since the transaction started, if one is open.
    pub xact_secs: Option<f64>,
    pub blocked_by: Vec<i32>,
    /// The lock it waits for, e.g. `RowExclusiveLock on orders`.
    pub waiting_for: Option<String>,
    pub query: String,
}

/// How a session row is highlighted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionLevel {
    Normal,
    /// Running long, or idle in a transaction for a while.
    Attention,
    /// Blocked by another session, or idle in an aborted transaction.
    Problem,
}

/// A statement or transaction older than this gets attention.
pub const SLOW_SECS: f64 = 60.0;

impl SessionRow {
    pub fn is_idle(&self) -> bool {
        self.state == "idle"
    }

    pub fn is_idle_in_transaction(&self) -> bool {
        self.state.starts_with("idle in transaction")
    }

    pub fn level(&self) -> SessionLevel {
        if !self.blocked_by.is_empty() || self.state == "idle in transaction (aborted)" {
            SessionLevel::Problem
        } else if (self.state == "active" && self.query_secs.unwrap_or(0.0) >= SLOW_SECS)
            || (self.is_idle_in_transaction() && self.xact_secs.unwrap_or(0.0) >= SLOW_SECS)
        {
            SessionLevel::Attention
        } else {
            SessionLevel::Normal
        }
    }

    /// The time worth showing: the statement's for active sessions, the
    /// transaction's for idle-in-transaction ones, since-last-statement for
    /// idle ones.
    pub fn shown_secs(&self) -> Option<f64> {
        if self.is_idle_in_transaction() {
            self.xact_secs.or(self.query_secs)
        } else {
            self.query_secs
        }
    }

    /// `wait_event_type: wait_event`, or empty when not waiting.
    pub fn wait(&self) -> String {
        match (self.wait_type.as_str(), self.wait_event.as_str()) {
            ("", _) => String::new(),
            (t, "") => t.to_string(),
            (t, e) => format!("{t}: {e}"),
        }
    }
}

/// Parses the rows of [`ACTIVITY_QUERY_SQL`] or [`LOCKS_SQL`].
pub fn parse_sessions(rows: &[Vec<Option<String>>]) -> Vec<SessionRow> {
    let text = |row: &[Option<String>], i: usize| row.get(i).cloned().flatten().unwrap_or_default();
    let num = |row: &[Option<String>], i: usize| {
        row.get(i)
            .and_then(|v| v.as_deref())
            .and_then(|v| v.parse::<f64>().ok())
    };
    rows.iter()
        .filter_map(|row| {
            Some(SessionRow {
                pid: text(row, 0).parse().ok()?,
                user: text(row, 1),
                application: text(row, 2),
                client: text(row, 3),
                state: text(row, 4),
                wait_type: text(row, 5),
                wait_event: text(row, 6),
                query_secs: num(row, 7),
                xact_secs: num(row, 8),
                blocked_by: text(row, 9)
                    .split_whitespace()
                    .filter_map(|p| p.parse().ok())
                    .collect(),
                waiting_for: row.get(10).cloned().flatten().filter(|s| !s.is_empty()),
                query: text(row, 11),
            })
        })
        .collect()
}

/// One running VACUUM, from [`PROGRESS_VACUUM_SQL`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VacuumProgress {
    pub pid: i32,
    pub database: String,
    pub table: String,
    pub phase: String,
    pub heap_total: i64,
    pub heap_scanned: i64,
    pub heap_vacuumed: i64,
    pub index_passes: i64,
    pub dead_items: i64,
}

impl VacuumProgress {
    /// How far through the table it is, 0 to 1.
    pub fn fraction(&self) -> f64 {
        if self.heap_total <= 0 {
            return 0.0;
        }
        (self.heap_scanned.max(self.heap_vacuumed) as f64 / self.heap_total as f64).clamp(0.0, 1.0)
    }
}

pub fn parse_vacuum_progress(rows: &[Vec<Option<String>>]) -> Vec<VacuumProgress> {
    let text = |row: &[Option<String>], i: usize| row.get(i).cloned().flatten().unwrap_or_default();
    let int = |row: &[Option<String>], i: usize| text(row, i).parse::<i64>().unwrap_or(0);
    rows.iter()
        .filter_map(|row| {
            Some(VacuumProgress {
                pid: text(row, 0).parse().ok()?,
                database: text(row, 1),
                table: text(row, 2),
                phase: text(row, 3),
                heap_total: int(row, 4),
                heap_scanned: int(row, 5),
                heap_vacuumed: int(row, 6),
                index_passes: int(row, 7),
                dead_items: int(row, 8),
            })
        })
        .collect()
}

/// What the Activity tab counts above its table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionCounts {
    pub total: usize,
    pub active: usize,
    pub idle: usize,
    pub idle_in_transaction: usize,
    pub blocked: usize,
}

pub fn count_sessions(sessions: &[SessionRow]) -> SessionCounts {
    let mut c = SessionCounts {
        total: sessions.len(),
        ..Default::default()
    };
    for s in sessions {
        if s.state == "active" {
            c.active += 1;
        } else if s.is_idle() {
            c.idle += 1;
        } else if s.is_idle_in_transaction() {
            c.idle_in_transaction += 1;
        }
        if !s.blocked_by.is_empty() {
            c.blocked += 1;
        }
    }
    c
}

/// Orders sessions so that each blocker is followed by what it blocks, with the
/// depth to indent by. Deadlocked sessions appear once.
pub fn lock_tree(sessions: &[SessionRow]) -> Vec<(usize, SessionRow)> {
    let by_pid: BTreeMap<i32, &SessionRow> = sessions.iter().map(|s| (s.pid, s)).collect();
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

        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&path)?;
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
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = fs::metadata(&path_copy).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600);
            }
        }
        assert!(!path_copy.exists());
    }

    fn session_row(values: [&str; 12]) -> Vec<Option<String>> {
        values
            .iter()
            .map(|v| (!v.is_empty()).then(|| v.to_string()))
            .collect()
    }

    #[test]
    fn sessions_parse_and_are_classified() {
        let rows = vec![
            session_row([
                "41",
                "app",
                "checkout-api",
                "10.0.0.5",
                "active",
                "Lock",
                "relation",
                "16.5",
                "16.6",
                "40 39",
                "RowExclusiveLock on orders",
                "update orders set x = 1",
            ]),
            session_row([
                "42",
                "app",
                "",
                "local",
                "idle in transaction",
                "Client",
                "ClientRead",
                "2",
                "120",
                "",
                "",
                "select 1",
            ]),
            session_row([
                "43", "etl", "loader", "local", "active", "", "", "75", "75", "", "", "copy t",
            ]),
            session_row([
                "44", "app", "", "local", "idle", "", "", "900", "", "", "", "select 2",
            ]),
            session_row(["not a pid", "", "", "", "", "", "", "", "", "", "", ""]),
        ];
        let s = parse_sessions(&rows);
        assert_eq!(s.len(), 4, "rows without a pid are skipped");
        assert_eq!(s[0].blocked_by, vec![40, 39]);
        assert_eq!(
            s[0].waiting_for.as_deref(),
            Some("RowExclusiveLock on orders")
        );
        assert_eq!(s[0].wait(), "Lock: relation");
        assert_eq!(s[0].level(), SessionLevel::Problem);
        assert_eq!(
            s[1].level(),
            SessionLevel::Attention,
            "idle in tx for 2 min"
        );
        assert_eq!(
            s[1].shown_secs(),
            Some(120.0),
            "transaction age, not statement age"
        );
        assert_eq!(s[2].level(), SessionLevel::Attention, "active for 75 s");
        assert_eq!(s[3].level(), SessionLevel::Normal);
        assert_eq!(s[3].wait(), "");
        assert_eq!(
            count_sessions(&s),
            SessionCounts {
                total: 4,
                active: 2,
                idle: 1,
                idle_in_transaction: 1,
                blocked: 1
            }
        );
    }

    #[test]
    fn lock_tree_nests_waiters_under_their_blocker() {
        let session = |pid, blocked_by: &[i32]| SessionRow {
            pid,
            blocked_by: blocked_by.to_vec(),
            ..Default::default()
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

    #[test]
    fn vacuum_progress_parses_and_measures() {
        let row = |v: &[&str]| v.iter().map(|s| Some(s.to_string())).collect::<Vec<_>>();
        let rows = vec![
            row(&[
                "42",
                "shop",
                "public.orders",
                "scanning heap",
                "200",
                "50",
                "10",
                "0",
                "7",
            ]),
            row(&["x", "shop", "t", "", "", "", "", "", ""]),
        ];
        let p = parse_vacuum_progress(&rows);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].table, "public.orders");
        assert!((p[0].fraction() - 0.25).abs() < 1e-9);
        assert_eq!(VacuumProgress::default().fraction(), 0.0);
    }
}
