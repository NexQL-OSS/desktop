//! The DBA dashboard's data: live activity graphs (sessions, transactions,
//! tuples and block I/O over time), headline tiles with health levels, and
//! detail panels. Everything here is plain data and SQL, so it is tested
//! without a window; `app::dashboard_view` draws it.
//!
//! All SQL is read-only, works on PostgreSQL 12 and later, and degrades on
//! standbys and for roles without `pg_read_all_stats` (other sessions'
//! details read as NULL rather than failing).

use std::collections::VecDeque;

/// How many samples each graph keeps.
pub const HISTORY_POINTS: usize = 90;

/// Auto-refresh choices, in seconds. 0 means off.
pub const REFRESH_CHOICES: &[(u64, &str)] = &[
    (0, "Off"),
    (1, "1s"),
    (2, "2s"),
    (5, "5s"),
    (10, "10s"),
    (30, "30s"),
];

/// The default auto-refresh interval, in seconds.
pub const DEFAULT_REFRESH_SECS: u64 = 2;

/// Panels are heavier than the graphs: refresh them at most this often.
pub const PANEL_MIN_INTERVAL_SECS: u64 = 15;

/// What the graphs count: this database or every database on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    Database,
    Server,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Scope::Database => "This database",
            Scope::Server => "Whole server",
        }
    }

    /// One row of gauges and cumulative counters, read every tick.
    pub fn sample_sql(self) -> &'static str {
        match self {
            Scope::Database => SAMPLE_DATABASE_SQL,
            Scope::Server => SAMPLE_SERVER_SQL,
        }
    }
}

macro_rules! sample_sql {
    ($activity:literal, $database:literal) => {
        concat!(
            "WITH a AS (\n",
            "  SELECT state, wait_event_type FROM pg_stat_activity\n",
            "  WHERE backend_type = 'client backend' AND pid <> pg_backend_pid() AND ",
            $activity,
            "\n), d AS (\n",
            "  SELECT * FROM pg_stat_database WHERE ",
            $database,
            "\n)\n",
            "SELECT extract(epoch FROM clock_timestamp())::float8,\n",
            "  (SELECT count(*) FROM a),\n",
            "  (SELECT count(*) FROM a WHERE state = 'active'),\n",
            "  (SELECT count(*) FROM a WHERE state = 'idle'),\n",
            "  (SELECT count(*) FROM a WHERE state LIKE 'idle in transaction%'),\n",
            "  (SELECT count(*) FROM a WHERE wait_event_type = 'Lock'),\n",
            "  sum(xact_commit), sum(xact_rollback),\n",
            "  sum(tup_inserted), sum(tup_updated), sum(tup_deleted),\n",
            "  sum(tup_fetched), sum(tup_returned),\n",
            "  sum(blks_read), sum(blks_hit)\n",
            "FROM d"
        )
    };
}

pub const SAMPLE_DATABASE_SQL: &str = sample_sql!(
    "datname = current_database()",
    "datname = current_database()"
);
pub const SAMPLE_SERVER_SQL: &str = sample_sql!("true", "datname IS NOT NULL");

/// One reading of [`Scope::sample_sql`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Sample {
    /// Seconds since the epoch, on the server's clock.
    pub at: f64,
    pub total: f64,
    pub active: f64,
    pub idle: f64,
    pub idle_in_tx: f64,
    pub waiting: f64,
    pub commits: f64,
    pub rollbacks: f64,
    pub inserted: f64,
    pub updated: f64,
    pub deleted: f64,
    pub fetched: f64,
    pub returned: f64,
    pub reads: f64,
    pub hits: f64,
}

impl Sample {
    /// Reads the first row of a sample query. Missing values count as 0.
    pub fn parse(rows: &[Vec<Option<String>>]) -> Result<Self, String> {
        let row = rows.first().ok_or("the sample query returned no row")?;
        let n = |i: usize| -> f64 {
            row.get(i)
                .and_then(|v| v.as_deref())
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.0)
        };
        if row.len() < 15 {
            return Err(format!("the sample query returned {} columns", row.len()));
        }
        Ok(Self {
            at: n(0),
            total: n(1),
            active: n(2),
            idle: n(3),
            idle_in_tx: n(4),
            waiting: n(5),
            commits: n(6),
            rollbacks: n(7),
            inserted: n(8),
            updated: n(9),
            deleted: n(10),
            fetched: n(11),
            returned: n(12),
            reads: n(13),
            hits: n(14),
        })
    }
}

/// One point on the graphs: gauges as read, counters as per-second rates.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Point {
    /// Increases by one per point; a unique x value for the graphs.
    pub seq: u64,
    /// Clock time, `HH:MM:SS`, for tooltips.
    pub label: String,
    pub total: f64,
    pub active: f64,
    pub idle: f64,
    pub idle_in_tx: f64,
    pub waiting: f64,
    pub commits: f64,
    pub rollbacks: f64,
    pub inserted: f64,
    pub updated: f64,
    pub deleted: f64,
    pub fetched: f64,
    pub returned: f64,
    pub reads: f64,
    pub hits: f64,
}

/// The graphs' recent past. Rates need two samples, so the first sample
/// after a start, a scope change or a statistics reset only sets a baseline.
#[derive(Debug, Clone, Default)]
pub struct History {
    last: Option<Sample>,
    points: VecDeque<Point>,
    next_seq: u64,
}

impl History {
    pub fn points(&self) -> impl ExactSizeIterator<Item = &Point> + Clone {
        self.points.iter()
    }

    pub fn latest(&self) -> Option<&Point> {
        self.points.back()
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn clear(&mut self) {
        self.last = None;
        self.points.clear();
    }

    /// Adds a sample. Returns whether it made a new point.
    pub fn push(&mut self, s: Sample) -> bool {
        let Some(prev) = self.last.replace(s) else {
            return false;
        };
        let dt = s.at - prev.at;
        if dt <= 0.0 {
            return false;
        }
        let rate = |now: f64, before: f64| (now - before) / dt;
        let counters = [
            (s.commits, prev.commits),
            (s.rollbacks, prev.rollbacks),
            (s.inserted, prev.inserted),
            (s.updated, prev.updated),
            (s.deleted, prev.deleted),
            (s.fetched, prev.fetched),
            (s.returned, prev.returned),
            (s.reads, prev.reads),
            (s.hits, prev.hits),
        ];
        // A counter going backwards means the statistics were reset (or a
        // database was dropped from the server-wide sum): start again.
        if counters.iter().any(|(now, before)| now < before) {
            return false;
        }
        self.next_seq += 1;
        self.points.push_back(Point {
            seq: self.next_seq,
            label: clock_label(s.at),
            total: s.total,
            active: s.active,
            idle: s.idle,
            idle_in_tx: s.idle_in_tx,
            waiting: s.waiting,
            commits: rate(s.commits, prev.commits),
            rollbacks: rate(s.rollbacks, prev.rollbacks),
            inserted: rate(s.inserted, prev.inserted),
            updated: rate(s.updated, prev.updated),
            deleted: rate(s.deleted, prev.deleted),
            fetched: rate(s.fetched, prev.fetched),
            returned: rate(s.returned, prev.returned),
            reads: rate(s.reads, prev.reads),
            hits: rate(s.hits, prev.hits),
        });
        while self.points.len() > HISTORY_POINTS {
            self.points.pop_front();
        }
        true
    }
}

fn clock_label(epoch: f64) -> String {
    chrono::DateTime::from_timestamp(epoch.floor() as i64, 0)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

/// The colour role of a graph series, mapped to the theme when drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Accent,
    Good,
    Caution,
    Bad,
    Muted,
}

/// One line on a graph.
pub struct Series {
    pub name: &'static str,
    pub tone: Tone,
    pub value: fn(&Point) -> f64,
}

/// A graph on the dashboard: which point fields it draws, and their names.
pub struct Graph {
    pub id: &'static str,
    pub title: &'static str,
    pub unit: &'static str,
    pub series: &'static [Series],
}

const fn line(name: &'static str, tone: Tone, value: fn(&Point) -> f64) -> Series {
    Series { name, tone, value }
}

pub const GRAPHS: &[Graph] = &[
    Graph {
        id: "dash-graph-sessions",
        title: "Sessions",
        unit: "",
        series: &[
            line("Total", Tone::Accent, |p| p.total),
            line("Active", Tone::Good, |p| p.active),
            line("Idle", Tone::Muted, |p| p.idle),
            line("Idle in tx", Tone::Caution, |p| p.idle_in_tx),
        ],
    },
    Graph {
        id: "dash-graph-tps",
        title: "Transactions per second",
        unit: "/s",
        series: &[
            line("Commits", Tone::Good, |p| p.commits),
            line("Rollbacks", Tone::Bad, |p| p.rollbacks),
        ],
    },
    Graph {
        id: "dash-graph-tuples-in",
        title: "Tuples in",
        unit: "/s",
        series: &[
            line("Inserts", Tone::Good, |p| p.inserted),
            line("Updates", Tone::Accent, |p| p.updated),
            line("Deletes", Tone::Bad, |p| p.deleted),
        ],
    },
    Graph {
        id: "dash-graph-tuples-out",
        title: "Tuples out",
        unit: "/s",
        series: &[
            line("Fetched", Tone::Accent, |p| p.fetched),
            line("Returned", Tone::Muted, |p| p.returned),
        ],
    },
    Graph {
        id: "dash-graph-io",
        title: "Block I/O",
        unit: "/s",
        series: &[
            line("Reads", Tone::Caution, |p| p.reads),
            line("Cache hits", Tone::Good, |p| p.hits),
        ],
    },
];

/// Headline numbers, one row with the columns [`Kpis::parse`] reads.
pub const KPI_SQL: &str = "\
WITH d AS (
  SELECT * FROM pg_stat_database WHERE datname = current_database()
), a AS (
  SELECT state, wait_event_type, query_start, xact_start FROM pg_stat_activity
  WHERE datname = current_database() AND backend_type = 'client backend'
    AND pid <> pg_backend_pid()
), i AS (
  SELECT sum(idx_blks_hit) AS hit, sum(idx_blks_read) AS read FROM pg_statio_user_indexes
)
SELECT
  current_setting('server_version'),
  extract(epoch FROM clock_timestamp() - pg_postmaster_start_time())::bigint,
  pg_database_size(current_database()),
  (SELECT pg_get_userbyid(datdba) FROM pg_database WHERE datname = current_database()),
  (SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'client backend'),
  current_setting('max_connections')::int - current_setting('superuser_reserved_connections')::int,
  (SELECT count(*) FROM a WHERE state = 'active'),
  (SELECT count(*) FROM a WHERE state LIKE 'idle in transaction%'),
  (SELECT count(*) FROM a WHERE wait_event_type = 'Lock'),
  (SELECT extract(epoch FROM max(clock_timestamp() - query_start))::bigint
     FROM a WHERE state = 'active'),
  (SELECT extract(epoch FROM max(clock_timestamp() - xact_start))::bigint FROM a),
  (SELECT round(100.0 * blks_hit / nullif(blks_hit + blks_read, 0), 2) FROM d),
  (SELECT round(100.0 * hit / nullif(hit + read, 0), 2) FROM i),
  (SELECT deadlocks FROM d),
  (SELECT conflicts FROM d),
  (SELECT temp_files FROM d),
  (SELECT temp_bytes FROM d),
  (SELECT xact_commit FROM d),
  (SELECT xact_rollback FROM d),
  pg_is_in_recovery(),
  CASE WHEN pg_is_in_recovery()
       THEN pg_wal_lsn_diff(pg_last_wal_receive_lsn(), pg_last_wal_replay_lsn())
       ELSE (SELECT max(pg_wal_lsn_diff(pg_current_wal_lsn(), replay_lsn))
               FROM pg_stat_replication)
  END,
  (SELECT count(*) FROM pg_stat_replication),
  (SELECT count(*) FROM pg_extension),
  (SELECT count(*) FROM pg_prepared_xacts),
  (SELECT age(datfrozenxid) FROM pg_database WHERE datname = current_database())";

/// The parsed headline numbers. `None` where the server gave no value.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Kpis {
    pub version: String,
    pub uptime_secs: Option<f64>,
    pub size_bytes: Option<f64>,
    pub owner: String,
    pub connections: Option<f64>,
    pub max_connections: Option<f64>,
    pub active: Option<f64>,
    pub idle_in_tx: Option<f64>,
    pub waiting: Option<f64>,
    pub longest_query_secs: Option<f64>,
    pub oldest_xact_secs: Option<f64>,
    pub cache_hit_pct: Option<f64>,
    pub index_hit_pct: Option<f64>,
    pub deadlocks: Option<f64>,
    pub conflicts: Option<f64>,
    pub temp_files: Option<f64>,
    pub temp_bytes: Option<f64>,
    pub commits: Option<f64>,
    pub rollbacks: Option<f64>,
    pub in_recovery: bool,
    pub replication_lag_bytes: Option<f64>,
    pub replicas: Option<f64>,
    pub extensions: Option<f64>,
    pub prepared_xacts: Option<f64>,
    pub xid_age: Option<f64>,
}

impl Kpis {
    pub fn parse(rows: &[Vec<Option<String>>]) -> Result<Self, String> {
        let row = rows.first().ok_or("the headline query returned no row")?;
        if row.len() < 25 {
            return Err(format!("the headline query returned {} columns", row.len()));
        }
        let s = |i: usize| row[i].clone().unwrap_or_default();
        let n = |i: usize| row[i].as_deref().and_then(|v| v.parse::<f64>().ok());
        Ok(Self {
            version: s(0),
            uptime_secs: n(1),
            size_bytes: n(2),
            owner: s(3),
            connections: n(4),
            max_connections: n(5),
            active: n(6),
            idle_in_tx: n(7),
            waiting: n(8),
            longest_query_secs: n(9),
            oldest_xact_secs: n(10),
            cache_hit_pct: n(11),
            index_hit_pct: n(12),
            deadlocks: n(13),
            conflicts: n(14),
            temp_files: n(15),
            temp_bytes: n(16),
            commits: n(17),
            rollbacks: n(18),
            in_recovery: matches!(row[19].as_deref(), Some("t" | "true")),
            replication_lag_bytes: n(20),
            replicas: n(21),
            extensions: n(22),
            prepared_xacts: n(23),
            xid_age: n(24),
        })
    }
}

/// How a tile is coloured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Information, no judgement.
    Info,
    Ok,
    Warn,
    Bad,
}

/// One headline tile.
#[derive(Debug, Clone, PartialEq)]
pub struct Tile {
    pub label: &'static str,
    pub value: String,
    /// A second line: the limit, a ratio, or why the tile is coloured.
    pub detail: String,
    pub level: Level,
}

fn tile(label: &'static str, value: String, detail: impl Into<String>, level: Level) -> Tile {
    Tile {
        label,
        value,
        detail: detail.into(),
        level,
    }
}

/// The headline tiles, in display order, with their health levels.
pub fn tiles(k: &Kpis) -> Vec<Tile> {
    let mut out = Vec::new();
    out.push(tile(
        "Server",
        format!("PostgreSQL {}", k.version),
        if k.in_recovery {
            "standby (read-only)"
        } else {
            "primary"
        },
        Level::Info,
    ));
    out.push(tile(
        "Uptime",
        k.uptime_secs.map(fmt_duration).unwrap_or_else(na),
        "since the server started",
        Level::Info,
    ));
    out.push(tile(
        "Database size",
        k.size_bytes.map(fmt_bytes).unwrap_or_else(na),
        if k.owner.is_empty() {
            String::new()
        } else {
            format!("owner {}", k.owner)
        },
        Level::Info,
    ));

    let (conn_value, conn_detail, conn_level) = match (k.connections, k.max_connections) {
        (Some(used), Some(max)) if max > 0.0 => {
            let pct = 100.0 * used / max;
            (
                format!("{used:.0} / {max:.0}"),
                format!("{pct:.0}% of the slots for normal roles"),
                level_above(pct, 75.0, 90.0),
            )
        }
        (Some(used), _) => (format!("{used:.0}"), String::new(), Level::Info),
        _ => (na(), String::new(), Level::Info),
    };
    out.push(tile("Connections", conn_value, conn_detail, conn_level));

    out.push(tile(
        "Active here",
        count(k.active),
        "sessions running a statement",
        Level::Info,
    ));
    let idle_tx = k.idle_in_tx.unwrap_or(0.0);
    out.push(tile(
        "Idle in transaction",
        count(k.idle_in_tx),
        "hold locks and stop vacuum",
        level_above(idle_tx, 0.5, 5.0),
    ));
    let waiting = k.waiting.unwrap_or(0.0);
    out.push(tile(
        "Waiting on locks",
        count(k.waiting),
        "see the Locks tab",
        level_above(waiting, 0.5, 3.0),
    ));
    out.push(tile(
        "Longest running query",
        k.longest_query_secs
            .map(fmt_duration)
            .unwrap_or_else(|| "none".into()),
        "among active statements",
        level_above(k.longest_query_secs.unwrap_or(0.0), 60.0, 600.0),
    ));
    out.push(tile(
        "Oldest transaction",
        k.oldest_xact_secs
            .map(fmt_duration)
            .unwrap_or_else(|| "none".into()),
        "long transactions block vacuum",
        level_above(k.oldest_xact_secs.unwrap_or(0.0), 300.0, 3600.0),
    ));
    out.push(tile(
        "Cache hit ratio",
        k.cache_hit_pct.map(fmt_pct).unwrap_or_else(na),
        "table and index blocks found in memory",
        k.cache_hit_pct
            .map_or(Level::Info, |v| level_below(v, 99.0, 90.0)),
    ));
    out.push(tile(
        "Index hit ratio",
        k.index_hit_pct.map(fmt_pct).unwrap_or_else(na),
        "index blocks found in memory",
        k.index_hit_pct
            .map_or(Level::Info, |v| level_below(v, 99.0, 90.0)),
    ));
    let (commits, rollbacks) = (k.commits.unwrap_or(0.0), k.rollbacks.unwrap_or(0.0));
    let rollback_pct = if commits + rollbacks > 0.0 {
        100.0 * rollbacks / (commits + rollbacks)
    } else {
        0.0
    };
    out.push(tile(
        "Commits / rollbacks",
        format!("{} / {}", count(k.commits), count(k.rollbacks)),
        // Not judged: read-only tools, NexQL's own metadata reads included,
        // end their transactions with ROLLBACK.
        format!("{rollback_pct:.1}% rolled back, read-only tools included"),
        Level::Info,
    ));
    out.push(tile(
        "Deadlocks",
        count(k.deadlocks),
        "since statistics were reset",
        level_above(k.deadlocks.unwrap_or(0.0), 0.5, 10.0),
    ));
    out.push(tile(
        "Temp files",
        count(k.temp_files),
        format!(
            "{} written; raise work_mem if this grows",
            k.temp_bytes.map(fmt_bytes).unwrap_or_else(na)
        ),
        Level::Info,
    ));
    let lag = k.replication_lag_bytes;
    let replication_detail = if k.in_recovery {
        "replay behind receive".to_string()
    } else {
        format!("{} replica(s)", count(k.replicas))
    };
    out.push(tile(
        "Replication lag",
        match lag {
            Some(b) => fmt_bytes(b),
            None if k.in_recovery => na(),
            None => "no replicas".into(),
        },
        replication_detail,
        lag.map_or(Level::Info, |b| {
            level_above(b, 16.0 * 1024.0 * 1024.0, 1024.0 * 1024.0 * 1024.0)
        }),
    ));
    out.push(tile(
        "Transaction ID age",
        count(k.xid_age),
        "wraparound at 2.1 billion; vacuum freezes it",
        level_above(k.xid_age.unwrap_or(0.0), 500_000_000.0, 1_200_000_000.0),
    ));
    out.push(tile(
        "Prepared transactions",
        count(k.prepared_xacts),
        "forgotten ones hold locks",
        level_above(k.prepared_xacts.unwrap_or(0.0), 0.5, 5.0),
    ));
    out.push(tile(
        "Extensions",
        count(k.extensions),
        "installed in this database",
        Level::Info,
    ));
    out
}

fn level_above(v: f64, warn: f64, bad: f64) -> Level {
    if v >= bad {
        Level::Bad
    } else if v >= warn {
        Level::Warn
    } else {
        Level::Ok
    }
}

fn level_below(v: f64, warn: f64, bad: f64) -> Level {
    if v < bad {
        Level::Bad
    } else if v < warn {
        Level::Warn
    } else {
        Level::Ok
    }
}

fn na() -> String {
    "n/a".into()
}

fn count(v: Option<f64>) -> String {
    v.map(fmt_count).unwrap_or_else(na)
}

/// `1234567` as `1,234,567`.
pub fn fmt_count(v: f64) -> String {
    let digits = format!("{:.0}", v.abs());
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if v < 0.0 { format!("-{out}") } else { out }
}

pub fn fmt_bytes(b: f64) -> String {
    const UNITS: &[&str] = &["B", "kB", "MB", "GB", "TB", "PB"];
    let mut v = b;
    let mut unit = 0;
    while v.abs() >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{v:.0} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

pub fn fmt_duration(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    let (d, h, m, s) = (s / 86_400, s / 3_600 % 24, s / 60 % 60, s % 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

fn fmt_pct(v: f64) -> String {
    format!("{v:.2} %")
}

/// A number on a graph's axis: `1.2k`, `3.4M`.
pub fn fmt_axis(v: f64) -> String {
    let a = v.abs();
    if a >= 1e9 {
        format!("{:.1}G", v / 1e9)
    } else if a >= 1e6 {
        format!("{:.1}M", v / 1e6)
    } else if a >= 1e3 {
        format!("{:.1}k", v / 1e3)
    } else if a >= 10.0 || a == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

/// Whether a column is aligned right (numbers) or left (text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

/// A table on the dashboard.
pub struct Panel {
    pub key: &'static str,
    pub title: &'static str,
    /// Shown when the query returns no rows.
    pub empty: &'static str,
    /// A relation that must exist for the query to run (an extension's
    /// view). Without it the panel says so instead of failing.
    pub requires: Option<(&'static str, &'static str)>,
    pub columns: &'static [(&'static str, Align)],
    pub sql: &'static str,
}

use Align::{Left as L, Right as R};

pub const PANELS: &[Panel] = &[
    Panel {
        key: "top_tables",
        title: "Largest tables",
        empty: "No user tables.",
        requires: None,
        columns: &[("Table", L), ("Total", R), ("Indexes", R), ("Est. rows", R)],
        sql: "\
SELECT n.nspname || '.' || c.relname,
       pg_size_pretty(pg_total_relation_size(c.oid)),
       pg_size_pretty(pg_indexes_size(c.oid)),
       CASE WHEN c.reltuples < 0 THEN 'unknown' ELSE to_char(c.reltuples, 'FM999,999,999,999') END
FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
WHERE c.relkind IN ('r', 'p', 'm')
  AND n.nspname NOT IN ('pg_catalog', 'information_schema')
  AND n.nspname NOT LIKE 'pg_toast%'
ORDER BY pg_total_relation_size(c.oid) DESC
LIMIT 10",
    },
    Panel {
        key: "top_queries",
        title: "Top queries by total time",
        empty: "No statements recorded yet.",
        requires: Some((
            "pg_stat_statements",
            "Install the pg_stat_statements extension to see the slowest queries.",
        )),
        columns: &[
            ("Query", L),
            ("Calls", R),
            ("Total ms", R),
            ("Mean ms", R),
            ("Rows", R),
        ],
        // The time columns were renamed in 13; read whichever exists.
        sql: "\
WITH s AS (
  SELECT to_jsonb(p) AS j, p.query, p.calls, p.rows
  FROM pg_stat_statements p
  WHERE p.dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
), t AS (
  SELECT query, calls, rows,
         coalesce(j ->> 'total_exec_time', j ->> 'total_time')::float8 AS total,
         coalesce(j ->> 'mean_exec_time', j ->> 'mean_time')::float8 AS mean
  FROM s
)
SELECT left(regexp_replace(query, '\\s+', ' ', 'g'), 140),
       to_char(calls, 'FM999,999,999,999'),
       to_char(total, 'FM999,999,999,990.0'),
       to_char(mean, 'FM999,999,990.00'),
       to_char(rows, 'FM999,999,999,999')
FROM t
ORDER BY total DESC NULLS LAST
LIMIT 10",
    },
    Panel {
        key: "wait_events",
        title: "Wait events",
        empty: "No session is waiting.",
        requires: None,
        columns: &[("Type", L), ("Event", L), ("Sessions", R)],
        sql: "\
SELECT wait_event_type, wait_event, count(*)
FROM pg_stat_activity
WHERE backend_type = 'client backend' AND state = 'active'
  AND wait_event IS NOT NULL AND pid <> pg_backend_pid()
GROUP BY 1, 2
ORDER BY 3 DESC, 1, 2
LIMIT 10",
    },
    Panel {
        key: "by_application",
        title: "Connections by application",
        empty: "No other connections.",
        requires: None,
        columns: &[
            ("Application", L),
            ("User", L),
            ("State", L),
            ("Sessions", R),
        ],
        sql: "\
SELECT coalesce(nullif(application_name, ''), '(none)'), coalesce(usename, ''),
       coalesce(state, ''), count(*)
FROM pg_stat_activity
WHERE backend_type = 'client backend' AND datname = current_database()
  AND pid <> pg_backend_pid()
GROUP BY 1, 2, 3
ORDER BY 4 DESC, 1
LIMIT 12",
    },
    Panel {
        key: "vacuum_needed",
        title: "Tables needing vacuum",
        empty: "No table has many dead rows.",
        requires: None,
        columns: &[
            ("Table", L),
            ("Dead rows", R),
            ("Dead %", R),
            ("Last autovacuum", L),
        ],
        sql: "\
SELECT schemaname || '.' || relname,
       to_char(n_dead_tup, 'FM999,999,999,999'),
       round(100.0 * n_dead_tup / nullif(n_live_tup + n_dead_tup, 0), 1)::text,
       coalesce(to_char(greatest(last_autovacuum, last_vacuum), 'YYYY-MM-DD HH24:MI'), 'never')
FROM pg_stat_user_tables
WHERE n_dead_tup > 1000
  AND n_dead_tup > 0.1 * (n_live_tup + n_dead_tup)
ORDER BY n_dead_tup DESC
LIMIT 10",
    },
    Panel {
        key: "vacuum_progress",
        title: "Vacuum in progress",
        empty: "No vacuum is running.",
        requires: None,
        columns: &[("PID", R), ("Table", L), ("Phase", L), ("Scanned", R)],
        sql: "\
SELECT pid, relid::regclass::text, phase,
       CASE WHEN heap_blks_total > 0
            THEN round(100.0 * heap_blks_scanned / heap_blks_total, 1) || ' %'
            ELSE '' END
FROM pg_stat_progress_vacuum
ORDER BY pid",
    },
    Panel {
        key: "unused_indexes",
        title: "Unused indexes",
        empty: "Every index has been used since statistics were reset.",
        requires: None,
        columns: &[("Index", L), ("Table", L), ("Size", R)],
        sql: "\
SELECT s.schemaname || '.' || s.indexrelname, s.relname,
       pg_size_pretty(pg_relation_size(s.indexrelid))
FROM pg_stat_user_indexes s
JOIN pg_index i ON i.indexrelid = s.indexrelid
WHERE s.idx_scan = 0 AND NOT i.indisunique AND NOT i.indisprimary
  AND NOT EXISTS (SELECT 1 FROM pg_constraint c WHERE c.conindid = s.indexrelid)
ORDER BY pg_relation_size(s.indexrelid) DESC
LIMIT 10",
    },
    Panel {
        key: "seq_scans",
        title: "Tables read by sequential scans",
        empty: "No large table relies on sequential scans.",
        requires: None,
        columns: &[
            ("Table", L),
            ("Seq scans", R),
            ("Index scans", R),
            ("Rows read", R),
        ],
        sql: "\
SELECT schemaname || '.' || relname,
       to_char(seq_scan, 'FM999,999,999,999'),
       to_char(coalesce(idx_scan, 0), 'FM999,999,999,999'),
       to_char(seq_tup_read, 'FM999,999,999,999,999')
FROM pg_stat_user_tables
WHERE seq_scan > coalesce(idx_scan, 0) AND n_live_tup > 10000
ORDER BY seq_tup_read DESC
LIMIT 10",
    },
    Panel {
        key: "replicas",
        title: "Replicas",
        empty: "No replica is streaming from this server.",
        requires: None,
        columns: &[
            ("Name", L),
            ("Client", L),
            ("State", L),
            ("Sync", L),
            ("Replay lag", R),
        ],
        sql: "\
SELECT coalesce(application_name, ''), coalesce(client_addr::text, 'local'),
       coalesce(state, ''), coalesce(sync_state, ''),
       coalesce(replay_lag::text, '')
FROM pg_stat_replication
ORDER BY application_name",
    },
    Panel {
        key: "replication_slots",
        title: "Replication slots",
        empty: "No replication slots.",
        requires: None,
        columns: &[("Slot", L), ("Type", L), ("Active", L), ("WAL retained", R)],
        sql: "\
SELECT slot_name, slot_type, CASE WHEN active THEN 'yes' ELSE 'no' END,
       CASE WHEN pg_is_in_recovery() OR restart_lsn IS NULL THEN ''
            ELSE pg_size_pretty(pg_wal_lsn_diff(pg_current_wal_lsn(), restart_lsn)) END
FROM pg_replication_slots
ORDER BY slot_name",
    },
    Panel {
        key: "prepared",
        title: "Prepared transactions",
        empty: "No prepared transactions.",
        requires: None,
        columns: &[("GID", L), ("Owner", L), ("Database", L), ("Age", R)],
        sql: "\
SELECT gid, owner, database, date_trunc('second', now() - prepared)::text
FROM pg_prepared_xacts
ORDER BY prepared",
    },
    Panel {
        key: "settings",
        title: "Changed settings",
        empty: "Every setting has its default value.",
        requires: None,
        columns: &[("Setting", L), ("Value", L), ("Source", L), ("Restart", L)],
        sql: "\
SELECT name, setting || coalesce(' ' || unit, ''), source,
       CASE WHEN pending_restart THEN 'pending' ELSE '' END
FROM pg_settings
WHERE source NOT IN ('default', 'override', 'client', 'session')
ORDER BY pending_restart DESC, category, name",
    },
];

/// A friendlier reading of a panel error the person can fix, if it is one.
pub fn panel_hint(error: &str) -> Option<&'static str> {
    if error.contains("shared_preload_libraries") {
        Some(
            "pg_stat_statements is installed but not loaded. Add it to \
             shared_preload_libraries in postgresql.conf and restart the server.",
        )
    } else if error.contains("permission denied") {
        Some("Your role cannot read this. Grant it pg_read_all_stats (or pg_monitor).")
    } else {
        None
    }
}

/// Checks whether a panel's required relation exists.
pub fn exists_sql(relation: &str) -> String {
    format!(
        "SELECT to_regclass('{}') IS NOT NULL",
        relation.replace('\'', "''")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(values: &[&str]) -> Vec<Vec<Option<String>>> {
        vec![
            values
                .iter()
                .map(|v| (!v.is_empty()).then(|| v.to_string()))
                .collect(),
        ]
    }

    fn sample(at: f64, commits: f64, hits: f64) -> Sample {
        Sample {
            at,
            total: 5.0,
            active: 2.0,
            commits,
            hits,
            ..Default::default()
        }
    }

    #[test]
    fn rates_need_two_samples_and_restart_after_a_reset() {
        let mut h = History::default();
        assert!(!h.push(sample(100.0, 1000.0, 50.0)), "baseline only");
        assert!(h.push(sample(102.0, 1100.0, 250.0)));
        let p = h.latest().unwrap();
        assert_eq!(
            (p.commits, p.hits, p.total, p.active),
            (50.0, 100.0, 5.0, 2.0)
        );

        // pg_stat_reset(): counters drop, so no point and a new baseline.
        assert!(!h.push(sample(104.0, 10.0, 0.0)));
        assert!(h.push(sample(106.0, 30.0, 0.0)));
        assert_eq!(h.latest().unwrap().commits, 10.0);
        assert_eq!(h.len(), 2);

        // A repeated timestamp makes no point instead of dividing by zero.
        assert!(!h.push(sample(106.0, 40.0, 0.0)));
    }

    #[test]
    fn history_keeps_a_window() {
        let mut h = History::default();
        for i in 0..(HISTORY_POINTS + 20) {
            h.push(sample(i as f64, i as f64, 0.0));
        }
        assert_eq!(h.len(), HISTORY_POINTS);
        h.clear();
        assert_eq!(h.len(), 0);
        assert!(!h.push(sample(1.0, 1.0, 1.0)), "clear drops the baseline");
    }

    #[test]
    fn samples_parse_and_tolerate_nulls() {
        let mut values = vec!["1700000000.5", "4", "1", "3", "0", "0"];
        values.extend(["10", "1", "5", "6", "7", "80", "90", "", "100"]);
        let s = Sample::parse(&row(&values)).unwrap();
        assert_eq!(
            (s.at, s.total, s.commits, s.reads, s.hits),
            (1_700_000_000.5, 4.0, 10.0, 0.0, 100.0)
        );
        assert!(Sample::parse(&[]).is_err());
        assert!(Sample::parse(&row(&["1"])).is_err());
    }

    fn kpis() -> Kpis {
        Kpis {
            version: "16.4".into(),
            connections: Some(20.0),
            max_connections: Some(97.0),
            idle_in_tx: Some(0.0),
            waiting: Some(0.0),
            cache_hit_pct: Some(99.9),
            commits: Some(1000.0),
            rollbacks: Some(2.0),
            ..Default::default()
        }
    }

    fn level(tiles: &[Tile], label: &str) -> Level {
        tiles.iter().find(|t| t.label == label).unwrap().level
    }

    #[test]
    fn tiles_flag_what_needs_attention() {
        let t = tiles(&kpis());
        assert_eq!(level(&t, "Connections"), Level::Ok);
        assert_eq!(level(&t, "Cache hit ratio"), Level::Ok);
        assert_eq!(level(&t, "Idle in transaction"), Level::Ok);
        assert_eq!(level(&t, "Commits / rollbacks"), Level::Info);
        assert_eq!(
            level(&t, "Index hit ratio"),
            Level::Info,
            "no index reads yet"
        );

        let bad = Kpis {
            connections: Some(95.0),
            idle_in_tx: Some(7.0),
            waiting: Some(1.0),
            cache_hit_pct: Some(85.0),
            oldest_xact_secs: Some(7200.0),
            rollbacks: Some(500.0),
            in_recovery: true,
            replication_lag_bytes: Some(2.0 * 1024.0 * 1024.0 * 1024.0),
            ..kpis()
        };
        let t = tiles(&bad);
        assert_eq!(level(&t, "Connections"), Level::Bad);
        assert_eq!(level(&t, "Idle in transaction"), Level::Bad);
        assert_eq!(level(&t, "Waiting on locks"), Level::Warn);
        assert_eq!(level(&t, "Cache hit ratio"), Level::Bad);
        assert_eq!(level(&t, "Oldest transaction"), Level::Bad);
        assert_eq!(
            level(&t, "Commits / rollbacks"),
            Level::Info,
            "NexQL's own read-only reads roll back"
        );
        assert_eq!(level(&t, "Replication lag"), Level::Bad);
        let server = t.iter().find(|t| t.label == "Server").unwrap();
        assert!(server.detail.contains("standby"));
    }

    #[test]
    fn kpis_parse_with_missing_values() {
        let mut values = vec!["16.4", "90061", "8192", "app"];
        values.extend(["3", "97", "1", "0", "0", "", "", "99.5", ""]);
        values.extend([
            "0", "0", "0", "0", "10", "1", "f", "", "0", "2", "0", "1234",
        ]);
        let k = Kpis::parse(&row(&values)).unwrap();
        assert_eq!(k.owner, "app");
        assert_eq!(k.uptime_secs, Some(90061.0));
        assert_eq!(k.longest_query_secs, None);
        assert!(!k.in_recovery);
        let t = tiles(&k);
        let uptime = t.iter().find(|t| t.label == "Uptime").unwrap();
        assert_eq!(uptime.value, "1d 1h");
        let lag = t.iter().find(|t| t.label == "Replication lag").unwrap();
        assert_eq!(lag.value, "no replicas");
    }

    #[test]
    fn numbers_read_well() {
        assert_eq!(fmt_count(1_234_567.0), "1,234,567");
        assert_eq!(fmt_count(999.0), "999");
        assert_eq!(fmt_bytes(512.0), "512 B");
        assert_eq!(fmt_bytes(1536.0), "1.5 kB");
        assert_eq!(fmt_bytes(3.0 * 1024.0 * 1024.0 * 1024.0), "3.0 GB");
        assert_eq!(fmt_duration(59.4), "59s");
        assert_eq!(fmt_duration(61.0), "1m 1s");
        assert_eq!(fmt_duration(3_700.0), "1h 1m");
        assert_eq!(fmt_axis(1_500.0), "1.5k");
        assert_eq!(fmt_axis(2.25), "2.2");
        assert_eq!(fmt_axis(0.0), "0");
    }

    #[test]
    fn fixable_panel_errors_get_a_hint() {
        let e = "db error: ERROR: pg_stat_statements must be loaded via shared_preload_libraries";
        assert!(panel_hint(e).unwrap().contains("restart"));
        assert!(panel_hint("permission denied for view pg_stat_statements").is_some());
        assert!(panel_hint("syntax error").is_none());
    }

    #[test]
    fn every_panel_is_well_formed() {
        let mut keys = std::collections::HashSet::new();
        for p in PANELS {
            assert!(keys.insert(p.key), "duplicate key {}", p.key);
            assert!(!p.columns.is_empty());
            let sql = p.sql.trim_start().to_ascii_uppercase();
            assert!(
                sql.starts_with("SELECT") || sql.starts_with("WITH"),
                "{}",
                p.key
            );
        }
        assert_eq!(
            exists_sql("pg_stat_statements"),
            "SELECT to_regclass('pg_stat_statements') IS NOT NULL"
        );
    }
}
