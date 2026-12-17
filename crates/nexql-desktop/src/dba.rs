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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackupFormat {
    #[default]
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

/// A table, view or sequence, by its exact schema and name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ObjectRef {
    pub schema: String,
    pub name: String,
}

impl ObjectRef {
    pub fn new(schema: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            schema: schema.into(),
            name: name.into(),
        }
    }
}

/// Quotes one name for a `pg_dump` pattern. The tool reads `--schema` and
/// `--table` values as patterns (`*` and `?` match, case folds, `.` splits);
/// inside double quotes none of that applies, so only the exact name matches.
pub fn dump_pattern_part(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The `pg_dump` pattern for exactly this object.
pub fn dump_table_pattern(object: &ObjectRef) -> String {
    format!(
        "{}.{}",
        dump_pattern_part(&object.schema),
        dump_pattern_part(&object.name)
    )
}

/// A choice on the backup page that can be unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupOpt {
    Clean,
    Create,
    Inserts,
    Compress,
    Jobs,
}

#[derive(Debug, Clone, Default)]
pub struct BackupOptions {
    pub format: BackupFormat,
    pub schema_only: bool,
    pub data_only: bool,
    pub jobs: u16,
    pub output_path: PathBuf,
    /// Only these schemas. Empty means all.
    pub schemas: Vec<String>,
    /// Only these tables. Empty means all.
    pub tables: Vec<ObjectRef>,
    pub exclude_tables: Vec<ObjectRef>,
    pub no_owner: bool,
    pub no_privileges: bool,
    /// Drop objects first (`--clean --if-exists`). Plain SQL only.
    pub clean: bool,
    /// Add `CREATE DATABASE` (`--create`). Plain SQL only.
    pub create: bool,
    /// `INSERT` statements instead of `COPY`.
    pub inserts: bool,
    /// Compression level 0 to 9. `None` keeps the tool's default.
    pub compress: Option<u8>,
}

impl BackupOptions {
    /// Why `opt` cannot be used with the other choices, which `pg_dump` would
    /// refuse. `None` when it can.
    pub fn blocked(&self, opt: BackupOpt) -> Option<&'static str> {
        let plain = self.format == BackupFormat::PlainSql;
        let both = self.schema_only && self.data_only;
        let (schema_only, data_only) = (self.schema_only && !both, self.data_only && !both);
        match opt {
            BackupOpt::Clean if !plain => Some(
                "Clean is for plain SQL scripts. For other formats, choose it when you restore.",
            ),
            BackupOpt::Clean if data_only => {
                Some("Clean drops objects, so it cannot go with data only.")
            }
            BackupOpt::Create if !plain => Some(
                "Create database is for plain SQL scripts. For other formats, choose it when you restore.",
            ),
            BackupOpt::Create if data_only => {
                Some("Create database needs the schema, so it cannot go with data only.")
            }
            BackupOpt::Inserts if schema_only => {
                Some("Inserts only matter when data is backed up.")
            }
            BackupOpt::Compress if self.format == BackupFormat::Tar => {
                Some("Tar archives cannot be compressed.")
            }
            BackupOpt::Compress if plain => {
                Some("Plain SQL is written as text. Use Custom or Directory to compress.")
            }
            BackupOpt::Jobs if self.format != BackupFormat::Directory => {
                Some("Parallel jobs need the Directory format.")
            }
            _ => None,
        }
    }

    /// The options with every blocked choice switched off.
    pub fn normalized(&self) -> Self {
        let mut o = self.clone();
        if o.schema_only && o.data_only {
            o.schema_only = false;
            o.data_only = false;
        }
        if self.blocked(BackupOpt::Clean).is_some() {
            o.clean = false;
        }
        if self.blocked(BackupOpt::Create).is_some() {
            o.create = false;
        }
        if self.blocked(BackupOpt::Inserts).is_some() {
            o.inserts = false;
        }
        if self.blocked(BackupOpt::Compress).is_some() {
            o.compress = None;
        }
        if self.blocked(BackupOpt::Jobs).is_some() {
            o.jobs = 1;
        }
        o
    }
}

/// Options for `pg_restore`.
#[derive(Debug, Clone, Default)]
pub struct RestoreOptions {
    pub no_owner: bool,
    pub no_privileges: bool,
    pub single_transaction: bool,
    pub schema_only: bool,
    pub data_only: bool,
    pub jobs: u16,
    /// Drop objects first (`--clean --if-exists`).
    pub clean: bool,
    /// Only these schemas. Empty means all.
    pub schemas: Vec<String>,
    /// Only these tables. Empty means all.
    pub tables: Vec<ObjectRef>,
}

impl RestoreOptions {
    /// Why a single transaction and parallel jobs exclude each other.
    pub const TX_JOBS: &'static str =
        "A single transaction cannot run in parallel jobs. Set jobs to 1 to use it.";

    pub fn normalized(&self) -> Self {
        let mut o = self.clone();
        if o.schema_only && o.data_only {
            o.schema_only = false;
            o.data_only = false;
        }
        if o.single_transaction && o.jobs > 1 {
            o.jobs = 1;
        }
        if o.data_only {
            o.clean = false;
        }
        o
    }
}

/// Creates `path` readable by its owner only, failing if it exists, so a
/// backup is never world-readable while it is being written.
pub fn create_private_file(path: &Path) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path).map(|_| ())
}

/// `pg_dumpall` flags for roles and tablespaces only.
pub fn build_pg_dumpall_globals_args(output_path: &Path, no_role_passwords: bool) -> Vec<String> {
    let mut args = vec![
        "--no-password".to_string(),
        "--globals-only".to_string(),
        format!("--file={}", output_path.display()),
    ];
    if no_role_passwords {
        args.push("--no-role-passwords".to_string());
    }
    args
}

/// A plain SQL script is restored with `psql`; archives go to `pg_restore`.
pub fn is_plain_sql_file(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
}

/// `psql` flags to run a plain SQL backup, stopping at the first error.
pub fn build_psql_restore_args(
    database: &str,
    input_path: &Path,
    single_transaction: bool,
) -> Vec<String> {
    let mut args = vec![
        "--no-password".to_string(),
        format!("--dbname={database}"),
        "--set=ON_ERROR_STOP=1".to_string(),
        format!("--file={}", input_path.display()),
    ];
    if single_transaction {
        args.push("--single-transaction".to_string());
    }
    args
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

/// `pg_dump` flags. Connection settings come from [`libpq_env`]. Choices
/// `pg_dump` would refuse are left out (see [`BackupOptions::blocked`]).
pub fn build_pg_dump_args(opts: &BackupOptions) -> Vec<String> {
    let o = opts.normalized();
    let mut args = vec![
        "--no-password".to_string(),
        format!("--format={}", o.format.flag_value()),
        format!("--file={}", o.output_path.display()),
    ];
    if o.schema_only {
        args.push("--schema-only".to_string());
    } else if o.data_only {
        args.push("--data-only".to_string());
    }
    if o.format == BackupFormat::Directory && o.jobs > 1 {
        args.push(format!("--jobs={}", o.jobs));
    }
    for (flag, on) in [
        ("--no-owner", o.no_owner),
        ("--no-privileges", o.no_privileges),
        ("--clean", o.clean),
        ("--if-exists", o.clean),
        ("--create", o.create),
        ("--inserts", o.inserts),
    ] {
        if on {
            args.push(flag.to_string());
        }
    }
    if let Some(level) = o.compress {
        args.push(format!("--compress={}", level.min(9)));
    }
    for schema in &o.schemas {
        args.push(format!("--schema={}", dump_pattern_part(schema)));
    }
    for table in &o.tables {
        args.push(format!("--table={}", dump_table_pattern(table)));
    }
    for table in &o.exclude_tables {
        args.push(format!("--exclude-table={}", dump_table_pattern(table)));
    }
    args
}

/// `pg_restore` flags. `database` is required, or `pg_restore` only prints SQL.
/// `pg_restore` matches names exactly, so they are passed as they are.
pub fn build_pg_restore_args(
    database: &str,
    input_path: &Path,
    opts: &RestoreOptions,
) -> Vec<String> {
    let o = opts.normalized();
    let mut args = vec!["--no-password".to_string(), format!("--dbname={database}")];
    for (flag, on) in [
        ("--clean", o.clean),
        ("--if-exists", o.clean),
        ("--no-owner", o.no_owner),
        ("--no-privileges", o.no_privileges),
        ("--single-transaction", o.single_transaction),
        ("--schema-only", o.schema_only),
        ("--data-only", o.data_only),
    ] {
        if on {
            args.push(flag.to_string());
        }
    }
    if o.jobs > 1 {
        args.push(format!("--jobs={}", o.jobs));
    }
    // A table is named without its schema, so its schema narrows the match.
    let mut schemas: Vec<&str> = o.schemas.iter().map(String::as_str).collect();
    for table in &o.tables {
        if !schemas.contains(&table.schema.as_str()) {
            schemas.push(&table.schema);
        }
    }
    for schema in schemas {
        args.push(format!("--schema={schema}"));
    }
    for table in &o.tables {
        args.push(format!("--table={}", table.name));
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
            jobs: 1,
            output_path: PathBuf::from("/tmp/backup.dump"),
            ..Default::default()
        });
        assert!(dump.contains(&"--format=c".to_string()));
        let restore = build_pg_restore_args(
            &database_name(&params),
            Path::new("/tmp/backup.dump"),
            &RestoreOptions {
                clean: true,
                jobs: 4,
                ..Default::default()
            },
        );
        assert!(restore.contains(&"--dbname=nexql_prod".to_string()));
        assert!(restore.contains(&"--jobs=4".to_string()));
        for arg in dump.iter().chain(&restore) {
            assert!(!arg.contains("ULTRA_SECRET_TOKEN"));
        }
    }

    fn dump(opts: BackupOptions) -> Vec<String> {
        build_pg_dump_args(&BackupOptions {
            output_path: PathBuf::from("/tmp/b"),
            jobs: 1,
            ..opts
        })
    }

    #[test]
    fn dump_patterns_match_only_the_exact_name() {
        assert_eq!(dump_pattern_part("Orders"), "\"Orders\"");
        assert_eq!(dump_pattern_part("a.b*c?"), "\"a.b*c?\"");
        assert_eq!(dump_pattern_part("we\"ird"), "\"we\"\"ird\"");
        let args = dump(BackupOptions {
            schemas: vec!["Sales".into()],
            tables: vec![ObjectRef::new("Sales", "t.*")],
            exclude_tables: vec![ObjectRef::new("public", "log?")],
            ..Default::default()
        });
        assert!(args.contains(&"--schema=\"Sales\"".to_string()));
        assert!(args.contains(&"--table=\"Sales\".\"t.*\"".to_string()));
        assert!(args.contains(&"--exclude-table=\"public\".\"log?\"".to_string()));
    }

    #[test]
    fn dump_options_become_flags_and_blocked_ones_are_dropped() {
        let plain = dump(BackupOptions {
            format: BackupFormat::PlainSql,
            no_owner: true,
            no_privileges: true,
            clean: true,
            create: true,
            inserts: true,
            ..Default::default()
        });
        for flag in [
            "--no-owner",
            "--no-privileges",
            "--clean",
            "--if-exists",
            "--create",
            "--inserts",
        ] {
            assert!(plain.contains(&flag.to_string()), "{flag}");
        }
        assert!(!plain.iter().any(|a| a.starts_with("--compress")));

        let custom = dump(BackupOptions {
            format: BackupFormat::Custom,
            clean: true,
            create: true,
            compress: Some(12),
            jobs: 4,
            ..Default::default()
        });
        assert!(custom.contains(&"--compress=9".to_string()));
        assert!(!custom.contains(&"--clean".to_string()));
        assert!(!custom.contains(&"--create".to_string()));
        assert!(!custom.iter().any(|a| a.starts_with("--jobs")));

        let tar = dump(BackupOptions {
            format: BackupFormat::Tar,
            compress: Some(5),
            ..Default::default()
        });
        assert!(!tar.iter().any(|a| a.starts_with("--compress")));

        let data = dump(BackupOptions {
            format: BackupFormat::PlainSql,
            data_only: true,
            clean: true,
            create: true,
            ..Default::default()
        });
        assert!(data.contains(&"--data-only".to_string()));
        assert!(!data.contains(&"--clean".to_string()) && !data.contains(&"--create".to_string()));

        let both = dump(BackupOptions {
            schema_only: true,
            data_only: true,
            ..Default::default()
        });
        assert!(!both.contains(&"--schema-only".to_string()));
        assert!(!both.contains(&"--data-only".to_string()));
    }

    #[test]
    fn blocked_options_say_why() {
        let tar = BackupOptions {
            format: BackupFormat::Tar,
            ..Default::default()
        };
        assert!(tar.blocked(BackupOpt::Compress).is_some());
        assert!(tar.blocked(BackupOpt::Clean).is_some());
        assert!(tar.blocked(BackupOpt::Jobs).is_some());
        let dir = BackupOptions {
            format: BackupFormat::Directory,
            ..Default::default()
        };
        assert!(dir.blocked(BackupOpt::Jobs).is_none());
        assert!(dir.blocked(BackupOpt::Compress).is_none());
    }

    #[test]
    fn restore_args_cover_the_options() {
        let args = build_pg_restore_args(
            "app",
            Path::new("/tmp/a.dump"),
            &RestoreOptions {
                no_owner: true,
                no_privileges: true,
                single_transaction: true,
                data_only: true,
                jobs: 4,
                schemas: vec!["sales".into()],
                tables: vec![ObjectRef::new("public", "orders")],
                ..Default::default()
            },
        );
        for flag in [
            "--no-owner",
            "--no-privileges",
            "--single-transaction",
            "--data-only",
            "--schema=sales",
            "--schema=public",
            "--table=orders",
        ] {
            assert!(args.contains(&flag.to_string()), "{flag}");
        }
        // A single transaction cannot be parallel.
        assert!(!args.iter().any(|a| a.starts_with("--jobs")));
        assert_eq!(args.last().unwrap(), "/tmp/a.dump");
        let parallel = build_pg_restore_args(
            "app",
            Path::new("/tmp/a.dump"),
            &RestoreOptions {
                jobs: 3,
                ..Default::default()
            },
        );
        assert!(parallel.contains(&"--jobs=3".to_string()));
    }

    #[test]
    fn globals_and_psql_args() {
        let roles = build_pg_dumpall_globals_args(Path::new("/tmp/g.sql"), true);
        assert!(roles.contains(&"--globals-only".to_string()));
        assert!(roles.contains(&"--no-role-passwords".to_string()));
        assert!(roles.contains(&"--file=/tmp/g.sql".to_string()));
        let with_pw = build_pg_dumpall_globals_args(Path::new("/tmp/g.sql"), false);
        assert!(!with_pw.contains(&"--no-role-passwords".to_string()));
        let psql = build_psql_restore_args("app", Path::new("/tmp/a.sql"), true);
        assert!(psql.contains(&"--no-password".to_string()));
        assert!(psql.contains(&"--set=ON_ERROR_STOP=1".to_string()));
        assert!(psql.contains(&"--single-transaction".to_string()));
        assert!(
            !psql
                .iter()
                .any(|a| a != "--no-password" && a.contains("password"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_files_are_owner_only_and_never_overwrite() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("b.sql");
        create_private_file(&p).unwrap();
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(create_private_file(&p).is_err());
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
