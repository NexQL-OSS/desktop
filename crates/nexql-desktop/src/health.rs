//! What the Health tab reads and how it judges it: one query per check, and
//! an assessment that turns their rows into findings, each with a statement
//! the person can look at and run. Nothing here runs anything.

use std::collections::BTreeMap;

use nexql_desktop_engine::quote_ident;

use crate::dashboard::{fmt_bytes, fmt_count, fmt_duration};

pub type Rows = Vec<Vec<Option<String>>>;

/// Tables and indexes smaller than this many 8 kB pages are not estimated.
const MIN_PAGES: u32 = 128;
const BLOAT_RATIO: f64 = 0.4;
const BLOAT_BYTES: f64 = 1_048_576.0;
const DEAD_ROWS: f64 = 1_000.0;
const DEAD_PCT: f64 = 10.0;
/// Where a transaction id age stops being only late and becomes urgent.
const XID_CRITICAL: f64 = 1_500_000_000.0;
const LAG_BYTES: f64 = 16.0 * 1_048_576.0;
const LAG_BYTES_CRITICAL: f64 = 1_073_741_824.0;
const LAG_SECS: f64 = 30.0;
const LAG_SECS_CRITICAL: f64 = 300.0;
/// Fewer block reads than this say nothing about the cache.
const CACHE_MIN_BLOCKS: f64 = 10_000.0;
const CACHE_PCT: f64 = 95.0;
const CACHE_PCT_CRITICAL: f64 = 80.0;
/// The most findings one query returns.
const LIMIT: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Check {
    TableBloat,
    IndexBloat,
    UnusedIndexes,
    DuplicateIndexes,
    Wraparound,
    DeadRows,
    Replication,
    CacheHit,
}

impl Check {
    pub const ALL: [Self; 8] = [
        Self::Wraparound,
        Self::DeadRows,
        Self::TableBloat,
        Self::IndexBloat,
        Self::UnusedIndexes,
        Self::DuplicateIndexes,
        Self::Replication,
        Self::CacheHit,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::TableBloat => "Table bloat (estimate)",
            Self::IndexBloat => "Index bloat (estimate)",
            Self::UnusedIndexes => "Unused indexes",
            Self::DuplicateIndexes => "Duplicate indexes",
            Self::Wraparound => "Transaction id wraparound",
            Self::DeadRows => "Dead rows and autovacuum",
            Self::Replication => "Replication lag",
            Self::CacheHit => "Cache hit rate",
        }
    }

    pub fn sql(self) -> String {
        let body = match self {
            Self::TableBloat => TABLE_BLOAT_SQL,
            Self::IndexBloat => INDEX_BLOAT_SQL,
            Self::UnusedIndexes => UNUSED_SQL,
            Self::DuplicateIndexes => DUPLICATE_SQL,
            Self::Wraparound => WRAPAROUND_SQL,
            Self::DeadRows => DEAD_ROWS_SQL,
            Self::Replication => REPLICATION_SQL,
            Self::CacheHit => CACHE_SQL,
        };
        // A table someone holds exclusively must not stall the whole page.
        format!(
            "SET LOCAL lock_timeout = '3s';\n{}",
            body.replace("$MIN_PAGES", &MIN_PAGES.to_string())
                .replace("$LIMIT", &LIMIT.to_string())
        )
    }
}

/// What every check needs to know about the server.
pub const CONTEXT_SQL: &str = "\
SELECT pg_is_in_recovery(),
       pg_has_role(current_user, 'pg_read_all_stats', 'USAGE'),
       (SELECT to_char(stats_reset, 'YYYY-MM-DD HH24:MI')
          FROM pg_stat_database WHERE datname = current_database())";

const TABLE_BLOAT_SQL: &str = "\
SELECT n.nspname, c.relname, c.relpages, c.reltuples,
       coalesce((SELECT split_part(o, '=', 2) FROM unnest(c.reloptions) o
                  WHERE o LIKE 'fillfactor=%'), '100'),
       count(a.attnum), count(s.attname),
       coalesce(sum((1 - s.null_frac) * s.avg_width), 0),
       coalesce(bool_or(s.null_frac > 0), false),
       current_setting('block_size'),
       has_table_privilege(c.oid, 'SELECT')
FROM pg_class c
JOIN pg_namespace n ON n.oid = c.relnamespace
JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
LEFT JOIN pg_stats s ON s.schemaname = n.nspname AND s.tablename = c.relname
                    AND s.attname = a.attname AND NOT s.inherited
WHERE c.relkind IN ('r', 'm') AND c.relpages >= $MIN_PAGES
  AND n.nspname NOT IN ('pg_catalog', 'information_schema')
  AND n.nspname NOT LIKE 'pg_toast%' AND n.nspname NOT LIKE 'pg_temp%'
GROUP BY n.nspname, c.relname, c.oid, c.relpages, c.reltuples, c.reloptions";

const INDEX_BLOAT_SQL: &str = "\
SELECT n.nspname, ic.relname, ic.relpages, ic.reltuples,
       coalesce((SELECT split_part(o, '=', 2) FROM unnest(ic.reloptions) o
                  WHERE o LIKE 'fillfactor=%'), '90'),
       count(a.attnum), count(s.attname),
       coalesce(sum((1 - s.null_frac) * s.avg_width), 0),
       coalesce(bool_or(s.null_frac > 0), false),
       current_setting('block_size'),
       has_table_privilege(t.oid, 'SELECT'),
       t.relname
FROM pg_index i
JOIN pg_class ic ON ic.oid = i.indexrelid
JOIN pg_class t ON t.oid = i.indrelid
JOIN pg_namespace n ON n.oid = t.relnamespace
JOIN pg_am am ON am.oid = ic.relam AND am.amname = 'btree'
CROSS JOIN LATERAL generate_series(0, i.indnatts - 1) AS k
JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = i.indkey[k]
LEFT JOIN pg_stats s ON s.schemaname = n.nspname AND s.tablename = t.relname
                    AND s.attname = a.attname AND NOT s.inherited
WHERE ic.relkind = 'i' AND i.indisvalid AND ic.relpages >= $MIN_PAGES
  AND i.indexprs IS NULL
  AND n.nspname NOT IN ('pg_catalog', 'information_schema')
  AND n.nspname NOT LIKE 'pg_toast%' AND n.nspname NOT LIKE 'pg_temp%'
GROUP BY n.nspname, ic.relname, ic.relpages, ic.reltuples, ic.reloptions, t.oid, t.relname";

const UNUSED_SQL: &str = "\
SELECT n.nspname, t.relname, c.relname, pg_relation_size(c.oid)
FROM pg_index i
JOIN pg_class c ON c.oid = i.indexrelid
JOIN pg_class t ON t.oid = i.indrelid
JOIN pg_namespace n ON n.oid = c.relnamespace
JOIN pg_stat_all_indexes s ON s.indexrelid = i.indexrelid
WHERE s.idx_scan = 0 AND i.indisvalid
  AND NOT i.indisunique AND NOT i.indisprimary AND NOT i.indisexclusion
  AND NOT i.indisreplident AND c.relkind = 'i' AND NOT c.relispartition
  AND NOT EXISTS (SELECT 1 FROM pg_constraint k WHERE k.conindid = i.indexrelid)
  AND n.nspname NOT IN ('pg_catalog', 'information_schema')
  AND n.nspname NOT LIKE 'pg_toast%' AND n.nspname NOT LIKE 'pg_temp%'
ORDER BY 4 DESC, 1, 3
LIMIT $LIMIT";

const DUPLICATE_SQL: &str = "\
SELECT n.nspname, t.relname, c.relname, i.indrelid, i.indexrelid,
       concat_ws(chr(31), c.relam, i.indnkeyatts, i.indkey::text, i.indclass::text,
         i.indcollation::text, i.indoption::text,
         coalesce(pg_get_expr(i.indexprs, i.indrelid), ''),
         coalesce(pg_get_expr(i.indpred, i.indrelid), ''),
         coalesce(c.reloptions::text, ''),
         (SELECT coalesce(string_agg(coalesce(a.attoptions::text, ''), ';' ORDER BY a.attnum), '')
            FROM pg_attribute a WHERE a.attrelid = i.indexrelid),
         coalesce(to_jsonb(i) ->> 'indnullsnotdistinct', 'false')),
       EXISTS (SELECT 1 FROM pg_constraint k WHERE k.conindid = i.indexrelid),
       i.indisprimary, i.indisunique, i.indisreplident, i.indisclustered
FROM pg_index i
JOIN pg_class c ON c.oid = i.indexrelid
JOIN pg_class t ON t.oid = i.indrelid
JOIN pg_namespace n ON n.oid = c.relnamespace
WHERE i.indisvalid AND c.relkind = 'i' AND NOT c.relispartition
  AND n.nspname NOT IN ('pg_catalog', 'information_schema')
  AND n.nspname NOT LIKE 'pg_toast%' AND n.nspname NOT LIKE 'pg_temp%'
  AND EXISTS (SELECT 1 FROM pg_index o WHERE o.indrelid = i.indrelid
                AND o.indexrelid <> i.indexrelid AND o.indkey::text = i.indkey::text)
ORDER BY n.nspname, t.relname, i.indexrelid";

const WRAPAROUND_SQL: &str = "\
WITH g AS (SELECT current_setting('autovacuum_freeze_max_age')::bigint AS max_age),
t AS (
  SELECT n.nspname, c.relname,
         greatest(age(c.relfrozenxid), age(toast.relfrozenxid)) AS age,
         least(g.max_age,
               coalesce((SELECT split_part(o, '=', 2)::bigint FROM unnest(c.reloptions) o
                          WHERE o LIKE 'autovacuum_freeze_max_age=%'), g.max_age)) AS max_age
  FROM g, pg_class c
  JOIN pg_namespace n ON n.oid = c.relnamespace
  LEFT JOIN pg_class toast ON toast.oid = c.reltoastrelid
  WHERE c.relkind IN ('r', 'm') AND c.relpersistence <> 't'
)
SELECT 'database', datname, NULL, age(datfrozenxid), g.max_age,
       datname = current_database()
FROM pg_database, g WHERE datallowconn
UNION ALL
(SELECT 'table', nspname, relname, age, max_age, true FROM t
  WHERE age > max_age ORDER BY age DESC LIMIT $LIMIT)";

const DEAD_ROWS_SQL: &str = "\
SELECT schemaname, relname, n_live_tup, n_dead_tup,
       to_char(last_autovacuum, 'YYYY-MM-DD HH24:MI'),
       to_char(last_vacuum, 'YYYY-MM-DD HH24:MI')
FROM pg_stat_user_tables
WHERE n_dead_tup >= 1000 AND 10 * n_dead_tup >= n_live_tup + n_dead_tup
ORDER BY n_dead_tup DESC
LIMIT $LIMIT";

const REPLICATION_SQL: &str = "\
SELECT 'replica', coalesce(application_name, ''), coalesce(host(client_addr), 'local'),
       CASE WHEN pg_is_in_recovery()
            THEN pg_wal_lsn_diff(pg_last_wal_replay_lsn(), replay_lsn)
            ELSE pg_wal_lsn_diff(pg_current_wal_lsn(), replay_lsn) END,
       extract(epoch FROM replay_lag)
FROM pg_stat_replication
UNION ALL
SELECT 'standby', (SELECT count(*) FROM pg_stat_wal_receiver)::text, NULL,
       pg_wal_lsn_diff(pg_last_wal_receive_lsn(), pg_last_wal_replay_lsn()),
       extract(epoch FROM clock_timestamp() - pg_last_xact_replay_timestamp())
WHERE pg_is_in_recovery()";

const CACHE_SQL: &str = "\
SELECT d.blks_hit, d.blks_read,
       (SELECT sum(idx_blks_hit) FROM pg_statio_user_indexes),
       (SELECT sum(idx_blks_read) FROM pg_statio_user_indexes)
FROM pg_stat_database d WHERE d.datname = current_database()";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Note,
    Warning,
    Critical,
}

impl Severity {
    /// Shown next to the colour, which never says it alone.
    pub fn label(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Warning => "Warning",
            Self::Critical => "Critical",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub check: Check,
    pub severity: Severity,
    pub subject: String,
    pub detail: String,
    /// Proposed only: it opens in an editor tab.
    pub sql: String,
}

/// Something a check could not read, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Gap {
    pub check: Option<Check>,
    pub reason: String,
}

impl Gap {
    pub fn text(&self) -> String {
        let what = self.check.map_or("Server details", Check::title);
        format!("{what}: {}", self.reason)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    pub in_recovery: bool,
    pub findings: Vec<Finding>,
    pub gaps: Vec<Gap>,
    /// What qualifies a check's answer.
    pub notes: Vec<(Check, String)>,
}

impl Report {
    pub fn nothing_to_do(&self) -> bool {
        self.findings.is_empty() && self.gaps.is_empty()
    }

    fn gap(&mut self, check: Check, reason: impl Into<String>) {
        self.gaps.push(Gap {
            check: Some(check),
            reason: reason.into(),
        });
    }

    fn note(&mut self, check: Check, text: impl Into<String>) {
        self.notes.push((check, text.into()));
    }

    fn find(
        &mut self,
        check: Check,
        severity: Severity,
        subject: impl Into<String>,
        detail: impl Into<String>,
        sql: impl Into<String>,
    ) {
        let mut sql = sql.into();
        if self.in_recovery {
            sql = format!("-- This server is a standby: run this on the primary.\n{sql}");
        }
        self.findings.push(Finding {
            check,
            severity,
            subject: subject.into(),
            detail: detail.into(),
            sql,
        });
    }
}

struct Context {
    read_all_stats: bool,
    stats_since: Option<String>,
}

fn text(row: &[Option<String>], i: usize) -> &str {
    row.get(i).and_then(|v| v.as_deref()).unwrap_or("")
}

fn num(row: &[Option<String>], i: usize) -> Option<f64> {
    row.get(i)?.as_deref()?.parse().ok()
}

fn yes(row: &[Option<String>], i: usize) -> bool {
    matches!(text(row, i), "t" | "true")
}

fn qualified(schema: &str, name: &str) -> String {
    format!("{}.{}", quote_ident(schema), quote_ident(name))
}

/// Why a query failed, in words the person can act on.
fn why(error: &str) -> String {
    if error.contains("lock timeout") {
        "another session holds a lock on a table this reads. Refresh later.".into()
    } else if error.contains("permission denied") {
        format!("your role may not read it ({error}). pg_monitor usually covers this.")
    } else {
        error.to_string()
    }
}

/// Judges what the queries returned. A check that failed is named in the
/// gaps and does not affect the others.
pub fn assess(
    context: Result<Rows, String>,
    results: &BTreeMap<Check, Result<Rows, String>>,
) -> Report {
    let mut report = Report::default();
    let context = match context {
        Ok(rows) => {
            let row = rows.first().map(Vec::as_slice).unwrap_or_default();
            report.in_recovery = yes(row, 0);
            Context {
                read_all_stats: yes(row, 1),
                stats_since: row.get(2).cloned().flatten(),
            }
        }
        Err(error) => {
            report.gaps.push(Gap {
                check: None,
                reason: why(&error),
            });
            Context {
                read_all_stats: false,
                stats_since: None,
            }
        }
    };
    for check in Check::ALL {
        let rows = match results.get(&check) {
            Some(Ok(rows)) => rows,
            Some(Err(error)) => {
                report.gap(check, why(error));
                continue;
            }
            None => {
                report.gap(check, "not read.");
                continue;
            }
        };
        match check {
            Check::TableBloat => table_bloat(&mut report, rows),
            Check::IndexBloat => index_bloat(&mut report, rows),
            Check::UnusedIndexes => unused(&mut report, &context, rows),
            Check::DuplicateIndexes => duplicates(&mut report, rows),
            Check::Wraparound => wraparound(&mut report, rows),
            Check::DeadRows => dead_rows(&mut report, rows),
            Check::Replication => replication(&mut report, &context, rows),
            Check::CacheHit => cache(&mut report, &context, rows),
        }
    }
    report
        .findings
        .sort_by_key(|f| std::cmp::Reverse(f.severity));
    report
}

fn align8(n: f64) -> f64 {
    (n / 8.0).ceil() * 8.0
}

/// One row of a bloat query.
struct Stats {
    pages: f64,
    tuples: f64,
    fill: f64,
    columns: f64,
    analyzed: f64,
    width: f64,
    nulls: bool,
    block: f64,
}

impl Stats {
    fn read(row: &[Option<String>]) -> Option<Self> {
        Some(Self {
            pages: num(row, 2)?,
            tuples: num(row, 3)?,
            fill: num(row, 4)? / 100.0,
            columns: num(row, 5)?,
            analyzed: num(row, 6)?,
            width: num(row, 7)?,
            nulls: yes(row, 8),
            block: num(row, 9)?,
        })
    }

    /// Bytes beyond what the rows should need, and their share of the whole,
    /// when both are large enough to mention.
    fn waste(&self, tuple_bytes: f64, special: f64, extra_pages: f64) -> Option<(f64, f64)> {
        let usable = (self.block - 24.0 - special) * self.fill;
        // A line pointer of 4 bytes goes with each tuple.
        let per_page = (usable / (tuple_bytes + 4.0)).floor().max(1.0);
        let expected = (self.tuples / per_page).ceil() + extra_pages;
        let waste = (self.pages - expected) * self.block;
        let ratio = (self.pages - expected) / self.pages;
        (ratio >= BLOAT_RATIO && waste >= BLOAT_BYTES).then_some((waste, ratio))
    }
}

/// The rows that can be estimated, noting the others by cause.
fn estimable<'a>(
    report: &mut Report,
    check: Check,
    what: &str,
    rows: &'a Rows,
) -> Vec<(&'a [Option<String>], Stats)> {
    let (mut unreadable, mut unanalyzed) = (0, 0);
    let mut out = Vec::new();
    for row in rows {
        let Some(sized) = Stats::read(row) else {
            continue;
        };
        if sized.analyzed < sized.columns && !yes(row, 10) {
            unreadable += 1;
        } else if sized.analyzed < sized.columns || sized.tuples < 0.0 {
            unanalyzed += 1;
        } else {
            out.push((row.as_slice(), sized));
        }
    }
    if unreadable > 0 {
        report.gap(
            check,
            format!(
                "{unreadable} {what} not estimated: your role cannot read their column \
                 statistics (needs SELECT on the table, or pg_read_all_data)."
            ),
        );
    }
    if unanalyzed > 0 {
        report.note(
            check,
            format!("{unanalyzed} {what} not estimated: run ANALYZE on their tables first."),
        );
    }
    out
}

fn table_bloat(report: &mut Report, rows: &Rows) {
    let check = Check::TableBloat;
    for (row, s) in estimable(report, check, "tables", rows) {
        let header = align8(
            23.0 + if s.nulls {
                (s.columns / 8.0).ceil()
            } else {
                0.0
            },
        );
        let Some((waste, ratio)) = s.waste(header + align8(s.width), 0.0, 0.0) else {
            continue;
        };
        let (schema, table) = (text(row, 0), text(row, 1));
        let name = qualified(schema, table);
        report.find(
            check,
            Severity::Warning,
            format!("{schema}.{table}"),
            format!(
                "About {} of {} looks empty ({:.0}%), estimated from statistics.",
                fmt_bytes(waste),
                fmt_bytes(s.pages * s.block),
                ratio * 100.0
            ),
            format!(
                "-- Makes the empty space reusable. Only VACUUM FULL, which locks the table,\n\
                 -- or pg_repack gives it back to the disk.\nVACUUM (ANALYZE) {name};"
            ),
        );
    }
}

fn index_bloat(report: &mut Report, rows: &Rows) {
    let check = Check::IndexBloat;
    for (row, s) in estimable(report, check, "indexes", rows) {
        let header = 8.0 + if s.nulls { 4.0 } else { 0.0 };
        // 16 bytes of each B-tree page are its own; page 0 describes the tree.
        let Some((waste, ratio)) = s.waste(align8(header + s.width), 16.0, 1.0) else {
            continue;
        };
        let (schema, index, table) = (text(row, 0), text(row, 1), text(row, 11));
        report.find(
            check,
            Severity::Warning,
            format!("{schema}.{index} on {table}"),
            format!(
                "About {} of {} looks empty ({:.0}%), estimated from statistics.",
                fmt_bytes(waste),
                fmt_bytes(s.pages * s.block),
                ratio * 100.0
            ),
            format!("REINDEX INDEX CONCURRENTLY {};", qualified(schema, index)),
        );
    }
}

fn unused(report: &mut Report, context: &Context, rows: &Rows) {
    let check = Check::UnusedIndexes;
    let since = match &context.stats_since {
        Some(at) => format!("Scans counted since {at}."),
        None => "Scans counted since statistics were first collected (never reset).".into(),
    };
    let replica = if report.in_recovery {
        "These are this standby's own counts: the primary and other replicas are not included."
    } else {
        "A replica's own use of an index is not included: check replicas before dropping one."
    };
    report.note(check, format!("{since} {replica}"));
    for row in rows {
        let (schema, table, index) = (text(row, 0), text(row, 1), text(row, 2));
        report.find(
            check,
            Severity::Note,
            format!("{schema}.{index} on {table}"),
            format!(
                "Never scanned. Takes {}.",
                fmt_bytes(num(row, 3).unwrap_or(0.0))
            ),
            format!("DROP INDEX CONCURRENTLY {};", qualified(schema, index)),
        );
    }
    cut_off(report, check, rows.len());
}

fn cut_off(report: &mut Report, check: Check, rows: usize) {
    if rows >= LIMIT {
        report.note(check, format!("Only the first {LIMIT} are listed."));
    }
}

struct Index<'a> {
    schema: &'a str,
    table: &'a str,
    name: &'a str,
    oid: f64,
    constraint: bool,
    primary: bool,
    unique: bool,
    replica_identity: bool,
    clustered: bool,
}

impl Index<'_> {
    /// Something depends on this very index, so it is never proposed.
    fn protected(&self) -> bool {
        self.constraint || self.primary || self.replica_identity
    }
}

fn duplicates(report: &mut Report, rows: &Rows) {
    let check = Check::DuplicateIndexes;
    let mut groups: BTreeMap<(&str, &str), Vec<Index>> = BTreeMap::new();
    for row in rows {
        groups
            .entry((text(row, 3), text(row, 5)))
            .or_default()
            .push(Index {
                schema: text(row, 0),
                table: text(row, 1),
                name: text(row, 2),
                oid: num(row, 4).unwrap_or(0.0),
                constraint: yes(row, 6),
                primary: yes(row, 7),
                unique: yes(row, 8),
                replica_identity: yes(row, 9),
                clustered: yes(row, 10),
            });
    }
    for mut group in groups.into_values().filter(|g| g.len() > 1) {
        // The one that stays comes first. A unique index outranks one that
        // enforces nothing.
        group.sort_by(|a, b| {
            let rank = |i: &Index| {
                (
                    i.unique,
                    i.constraint,
                    i.primary,
                    i.replica_identity,
                    i.clustered,
                )
            };
            rank(b).cmp(&rank(a)).then(a.oid.total_cmp(&b.oid))
        });
        let keep = &group[0];
        for other in &group[1..] {
            let subject = format!("{}.{} on {}", other.schema, other.name, other.table);
            if other.protected() {
                let table = qualified(other.schema, other.table).replace('\'', "''");
                report.find(
                    check,
                    Severity::Note,
                    subject,
                    format!(
                        "Same definition as {}. Both are needed by a constraint or replica \
                         identity, so neither is proposed for dropping.",
                        keep.name
                    ),
                    format!(
                        "SELECT conname, pg_get_constraintdef(oid)\nFROM pg_constraint\n\
                         WHERE conrelid = '{table}'::regclass;"
                    ),
                );
            } else {
                report.find(
                    check,
                    Severity::Warning,
                    subject,
                    format!("Same definition as {}, which stays.", keep.name),
                    format!(
                        "DROP INDEX CONCURRENTLY {};",
                        qualified(other.schema, other.name)
                    ),
                );
            }
        }
    }
}

fn wraparound(report: &mut Report, rows: &Rows) {
    let check = Check::Wraparound;
    let mut oldest = 0.0_f64;
    for row in rows {
        let (Some(age), Some(max_age)) = (num(row, 3), num(row, 4)) else {
            continue;
        };
        oldest = oldest.max(age);
        if age <= max_age {
            continue;
        }
        let severity = if age >= XID_CRITICAL {
            Severity::Critical
        } else {
            Severity::Warning
        };
        let detail = format!(
            "Oldest unfrozen transaction id is {} old; autovacuum should freeze it at {}. \
             Long transactions, replication slots and prepared transactions can hold it back.",
            fmt_count(age),
            fmt_count(max_age)
        );
        if text(row, 0) == "table" {
            let (schema, table) = (text(row, 1), text(row, 2));
            report.find(
                check,
                severity,
                format!("{schema}.{table}"),
                detail,
                format!("VACUUM (FREEZE, ANALYZE) {};", qualified(schema, table)),
            );
        } else {
            let database = text(row, 1);
            let sql = if yes(row, 5) {
                "VACUUM (FREEZE, ANALYZE);".to_string()
            } else {
                format!(
                    "-- Connect to database {} and run this there.\nVACUUM (FREEZE, ANALYZE);",
                    // A line break in the name would end the comment.
                    quote_ident(database).replace(char::is_control, " ")
                )
            };
            report.find(check, severity, format!("database {database}"), detail, sql);
        }
    }
    report.note(
        check,
        format!("Oldest age found: {} transactions.", fmt_count(oldest)),
    );
}

fn dead_rows(report: &mut Report, rows: &Rows) {
    let check = Check::DeadRows;
    if report.in_recovery {
        report.note(
            check,
            "A standby does not count dead rows or vacuums: look on the primary.",
        );
    }
    for row in rows {
        let (Some(live), Some(dead)) = (num(row, 2), num(row, 3)) else {
            continue;
        };
        let pct = 100.0 * dead / (live + dead).max(1.0);
        if dead < DEAD_ROWS || pct < DEAD_PCT {
            continue;
        }
        let (schema, table) = (text(row, 0), text(row, 1));
        let vacuumed = match (text(row, 4), text(row, 5)) {
            ("", "") => "Never vacuumed, as far as statistics go.".into(),
            ("", manual) => format!("Never autovacuumed; vacuumed {manual}."),
            (auto, _) => format!("Last autovacuum {auto}."),
        };
        report.find(
            check,
            Severity::Warning,
            format!("{schema}.{table}"),
            format!("{} dead rows ({pct:.0}%). {vacuumed}", fmt_count(dead)),
            format!("VACUUM (ANALYZE) {};", qualified(schema, table)),
        );
    }
    cut_off(report, check, rows.len());
}

fn lag_severity(bytes: f64, secs: f64) -> Option<Severity> {
    if bytes >= LAG_BYTES_CRITICAL || secs >= LAG_SECS_CRITICAL {
        Some(Severity::Critical)
    } else if bytes >= LAG_BYTES || secs >= LAG_SECS {
        Some(Severity::Warning)
    } else {
        None
    }
}

const REPLICAS_SQL: &str = "SELECT * FROM pg_stat_replication;";

fn replication(report: &mut Report, context: &Context, rows: &Rows) {
    let check = Check::Replication;
    let mut replicas = 0;
    let mut hidden = false;
    for row in rows {
        let bytes = num(row, 3);
        if text(row, 0) == "standby" {
            let receiving = num(row, 1).unwrap_or(0.0) > 0.0;
            let bytes = bytes.unwrap_or(0.0);
            // The age of the last replayed transaction grows on an idle
            // primary too, so it only counts while there is WAL to replay.
            let secs = if bytes > 0.0 {
                num(row, 4).unwrap_or(0.0)
            } else {
                0.0
            };
            let sql = "SELECT pg_last_wal_receive_lsn(), pg_last_wal_replay_lsn(),\n       \
                       pg_last_xact_replay_timestamp();";
            if !receiving {
                report.find_on_standby(
                    Severity::Warning,
                    "This standby",
                    "It is not streaming from a primary.",
                    sql,
                );
            } else if let Some(severity) = lag_severity(bytes, secs) {
                report.find_on_standby(
                    severity,
                    "This standby",
                    format!(
                        "{} received but not replayed, {} behind.",
                        fmt_bytes(bytes),
                        fmt_duration(secs)
                    ),
                    sql,
                );
            }
            report.note(
                check,
                format!("Standby: {} left to replay.", fmt_bytes(bytes)),
            );
            continue;
        }
        replicas += 1;
        let Some(bytes) = bytes else {
            // Without the role every column is hidden; with it, a client that
            // replays nothing (pg_receivewal) reports none.
            hidden |= !context.read_all_stats;
            continue;
        };
        let secs = num(row, 4).unwrap_or(0.0);
        if let Some(severity) = lag_severity(bytes, secs) {
            report.find(
                check,
                severity,
                format!("replica {} ({})", text(row, 1), text(row, 2)),
                format!(
                    "{} behind, replay lag {}.",
                    fmt_bytes(bytes),
                    fmt_duration(secs)
                ),
                REPLICAS_SQL,
            );
        }
    }
    if hidden {
        report.gap(check, "needs pg_monitor to see how far replicas are.");
    }
    if replicas == 0 && !report.in_recovery {
        report.note(check, "No replica is streaming from this server.");
    } else if replicas > 0 {
        report.note(check, format!("Replicas streaming: {replicas}."));
    }
}

impl Report {
    /// A finding about the standby itself, whose statement is for here.
    fn find_on_standby(
        &mut self,
        severity: Severity,
        subject: &str,
        detail: impl Into<String>,
        sql: &str,
    ) {
        self.findings.push(Finding {
            check: Check::Replication,
            severity,
            subject: subject.into(),
            detail: detail.into(),
            sql: sql.into(),
        });
    }
}

fn cache(report: &mut Report, context: &Context, rows: &Rows) {
    let check = Check::CacheHit;
    let Some(row) = rows.first() else {
        report.gap(
            check,
            "the server returned no statistics for this database.",
        );
        return;
    };
    let since = context
        .stats_since
        .as_ref()
        .map_or_else(String::new, |at| format!(" since {at}"));
    let mut rates = Vec::new();
    for (what, hit, read, view) in [
        ("Tables and indexes", 0, 1, "pg_statio_user_tables"),
        ("Indexes", 2, 3, "pg_statio_user_indexes"),
    ] {
        let (hit, read) = (num(row, hit).unwrap_or(0.0), num(row, read).unwrap_or(0.0));
        let total = hit + read;
        if total < CACHE_MIN_BLOCKS {
            rates.push(format!("{what}: too few block reads to judge"));
            continue;
        }
        let pct = 100.0 * hit / total;
        rates.push(format!("{what}: {pct:.1}% from cache"));
        if pct >= CACHE_PCT {
            continue;
        }
        let severity = if pct < CACHE_PCT_CRITICAL {
            Severity::Critical
        } else {
            Severity::Warning
        };
        let column = if view == "pg_statio_user_tables" {
            "heap_blks_read"
        } else {
            "idx_blks_read"
        };
        report.find(
            check,
            severity,
            what,
            format!("Only {pct:.1}% of block reads came from shared buffers{since}."),
            format!(
                "-- What was read from disk most. More shared_buffers or better indexes help.\n\
                 SELECT * FROM {view} ORDER BY {column} DESC LIMIT 20;"
            ),
        );
    }
    report.note(check, format!("{}{since}.", rates.join(". ")));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(rows: &[&[&str]]) -> Rows {
        rows.iter()
            .map(|r| {
                r.iter()
                    .map(|v| (!v.is_empty()).then(|| v.to_string()))
                    .collect()
            })
            .collect()
    }

    fn all_empty() -> BTreeMap<Check, Result<Rows, String>> {
        Check::ALL
            .into_iter()
            .map(|c| (c, Ok(Vec::new())))
            .chain([(Check::CacheHit, Ok(rows(&[&["0", "0", "", ""]])))])
            .collect()
    }

    fn judged(check: Check, data: &[&[&str]]) -> Report {
        let mut results = all_empty();
        results.insert(check, Ok(rows(data)));
        assess(Ok(rows(&[&["f", "t", ""]])), &results)
    }

    fn of(report: &Report, check: Check) -> Vec<&Finding> {
        report
            .findings
            .iter()
            .filter(|f| f.check == check)
            .collect()
    }

    #[test]
    fn a_failed_check_is_named_and_hides_nothing_else() {
        let mut results = all_empty();
        results.insert(Check::UnusedIndexes, Err("lock timeout".into()));
        results.insert(
            Check::Replication,
            Err("permission denied for view x".into()),
        );
        results.insert(
            Check::DeadRows,
            Ok(rows(&[&["public", "T", "10", "5000", "", ""]])),
        );
        results.remove(&Check::CacheHit);
        let report = assess(Err("boom".into()), &results);
        let gaps: Vec<String> = report.gaps.iter().map(Gap::text).collect();
        assert!(gaps.iter().any(|g| g == "Server details: boom"), "{gaps:?}");
        assert!(
            gaps.iter()
                .any(|g| g.starts_with("Unused indexes: another"))
        );
        assert!(gaps.iter().any(|g| g.contains("pg_monitor")));
        assert!(gaps.iter().any(|g| g == "Cache hit rate: not read."));
        assert_eq!(of(&report, Check::DeadRows).len(), 1);
        assert_eq!(
            of(&report, Check::DeadRows)[0].sql,
            "VACUUM (ANALYZE) \"public\".\"T\";"
        );
        assert!(!report.nothing_to_do());
    }

    #[test]
    fn dead_rows_need_a_count_and_a_share() {
        let report = judged(
            Check::DeadRows,
            &[
                &["s", "few", "1", "999", "", ""],
                &["s", "small_share", "100000", "2000", "", ""],
                &["s", "many", "3000", "2000", "2026-01-01 10:00", ""],
            ],
        );
        let found = of(&report, Check::DeadRows);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].subject, "s.many");
        assert!(found[0].detail.contains("Last autovacuum 2026-01-01"));
    }

    // schema, name, pages, tuples, fill, columns, analyzed, width, nulls,
    // block size, may select, table
    fn sized(pages: &str, tuples: &str, analyzed: &str, select: &str) -> Vec<String> {
        [
            "s", "o", pages, tuples, "100", "2", analyzed, "40", "f", "8192", select, "t",
        ]
        .map(String::from)
        .to_vec()
    }

    fn bloat(check: Check, row: Vec<String>) -> Report {
        let refs: Vec<&str> = row.iter().map(String::as_str).collect();
        judged(check, &[&refs])
    }

    #[test]
    fn bloat_is_the_space_the_rows_do_not_need() {
        // 40 bytes of data and a 24 byte header fit 120 to a page.
        let full = bloat(Check::TableBloat, sized("1000", "120000", "2", "t"));
        assert!(full.findings.is_empty(), "{:?}", full.findings);
        let hollow = bloat(Check::TableBloat, sized("1000", "12000", "2", "t"));
        assert_eq!(hollow.findings.len(), 1);
        assert!(hollow.findings[0].detail.contains("90%"));
        assert!(
            hollow.findings[0]
                .sql
                .ends_with("VACUUM (ANALYZE) \"s\".\"o\";")
        );
        // Much empty space in a small table is not worth a finding.
        let small = bloat(Check::TableBloat, sized("120", "120", "2", "t"));
        assert!(small.findings.is_empty());

        let index = bloat(Check::IndexBloat, sized("1000", "12000", "2", "t"));
        assert_eq!(
            index.findings[0].sql,
            "REINDEX INDEX CONCURRENTLY \"s\".\"o\";"
        );
    }

    #[test]
    fn missing_statistics_are_said_by_cause() {
        let hidden = bloat(Check::TableBloat, sized("1000", "10", "0", "f"));
        assert!(hidden.findings.is_empty());
        assert!(hidden.gaps[0].reason.contains("needs SELECT"));
        let never = bloat(Check::TableBloat, sized("1000", "-1", "0", "t"));
        assert!(never.gaps.is_empty());
        assert!(never.notes.iter().any(|(_, n)| n.contains("run ANALYZE")));
    }

    fn index(name: &str, oid: &str, flags: [&str; 5]) -> Vec<String> {
        let mut row = vec!["S", "t", name, "1", oid, "same"];
        row.extend(flags);
        row.into_iter().map(String::from).collect()
    }

    fn duplicate(indexes: &[Vec<String>]) -> Report {
        let refs: Vec<Vec<&str>> = indexes
            .iter()
            .map(|r| r.iter().map(String::as_str).collect())
            .collect();
        let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
        judged(Check::DuplicateIndexes, &slices)
    }

    #[test]
    fn duplicates_never_drop_what_something_depends_on() {
        // constraint, primary, unique, replica identity, clustered
        let plain = ["f"; 5];
        let constraint = ["t", "f", "t", "f", "f"];
        let report = duplicate(&[index("a", "1", plain), index("b\"x", "2", constraint)]);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(
            report.findings[0].sql,
            "DROP INDEX CONCURRENTLY \"S\".\"a\";"
        );
        let report = duplicate(&[
            index("old", "1", plain),
            index("u", "2", ["f", "f", "t", "f", "f"]),
        ]);
        assert!(report.findings[0].sql.contains("\"old\""), "unique stays");
        let report = duplicate(&[index("first", "1", plain), index("second", "2", plain)]);
        assert!(report.findings[0].sql.contains("\"second\""));
        let report = duplicate(&[index("c1", "1", constraint), index("c2", "2", constraint)]);
        assert_eq!(report.findings.len(), 1);
        assert!(!report.findings[0].sql.contains("DROP"));
        // Another definition is no duplicate.
        let mut other = index("b", "2", plain);
        other[5] = "different".into();
        assert!(
            duplicate(&[index("a", "1", plain), other])
                .findings
                .is_empty()
        );
    }

    #[test]
    fn a_database_name_stays_inside_its_comment() {
        let row = ["database", "a\nb", "", "1600000000", "200000000", "f"];
        let report = judged(Check::Wraparound, &[&row]);
        assert_eq!(
            of(&report, Check::Wraparound)[0].sql,
            "-- Connect to database \"a b\" and run this there.\nVACUUM (FREEZE, ANALYZE);"
        );
    }

    #[test]
    fn wraparound_levels() {
        let report = judged(
            Check::Wraparound,
            &[
                &["database", "young", "", "1000", "200000000", "f"],
                &["database", "old", "", "1600000000", "200000000", "f"],
                &["table", "s", "t", "150000", "100000", "t"],
            ],
        );
        let found = of(&report, Check::Wraparound);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].severity, Severity::Critical);
        assert!(found[0].sql.contains("Connect to database \"old\""));
        assert_eq!(found[1].sql, "VACUUM (FREEZE, ANALYZE) \"s\".\"t\";");
    }

    #[test]
    fn replication_lag_and_what_a_role_cannot_see() {
        let report = judged(
            Check::Replication,
            &[
                &["replica", "near", "local", "100", "1"],
                &["replica", "far", "10.0.0.1", "20000000", "2"],
                &["replica", "slow", "10.0.0.2", "0", "400"],
                // With the role, no position means the client keeps none.
                &["replica", "receivewal", "local", "", ""],
            ],
        );
        assert!(report.gaps.is_empty());
        let found = of(&report, Check::Replication);
        assert_eq!(found.len(), 2);
        assert!(found[0].subject.contains("slow"));
        assert_eq!(found[0].severity, Severity::Critical);
        assert!(found[1].subject.contains("far"));

        let mut results = all_empty();
        results.insert(
            Check::Replication,
            Ok(rows(&[&["replica", "x", "local", "", ""]])),
        );
        let blind = assess(Ok(rows(&[&["f", "f", ""]])), &results);
        assert_eq!(
            blind.gaps[0].text(),
            "Replication lag: needs pg_monitor to see how far replicas are."
        );
    }

    #[test]
    fn a_standby_is_judged_as_one() {
        let mut results = all_empty();
        results.insert(
            Check::Replication,
            Ok(rows(&[&["standby", "0", "", "0", "900"]])),
        );
        results.insert(
            Check::DeadRows,
            Ok(rows(&[&["s", "t", "0", "5000", "", ""]])),
        );
        let report = assess(Ok(rows(&[&["t", "t", ""]])), &results);
        assert!(
            of(&report, Check::Replication)[0]
                .detail
                .contains("not streaming")
        );
        assert!(!of(&report, Check::Replication)[0].sql.contains("primary."));
        assert!(
            of(&report, Check::DeadRows)[0]
                .sql
                .starts_with("-- This server is a standby")
        );
        // Streaming with nothing left to replay is fine however old the last
        // transaction is.
        results.insert(
            Check::Replication,
            Ok(rows(&[&["standby", "1", "", "0", "900"]])),
        );
        let report = assess(Ok(rows(&[&["t", "t", ""]])), &results);
        assert!(of(&report, Check::Replication).is_empty());
    }

    #[test]
    fn cache_rate_needs_enough_reads() {
        let quiet = judged(Check::CacheHit, &[&["10", "90", "", ""]]);
        assert!(quiet.findings.is_empty());
        let cold = judged(Check::CacheHit, &[&["5000", "15000", "99000", "1000"]]);
        assert_eq!(cold.findings.len(), 1);
        assert_eq!(cold.findings[0].severity, Severity::Critical);
        assert!(cold.notes.iter().any(|(_, n)| n.contains("99.0%")));
    }

    #[test]
    fn unused_indexes_say_since_when_and_what_is_missing() {
        let mut results = all_empty();
        results.insert(Check::UnusedIndexes, Ok(rows(&[&["s", "t", "i", "16384"]])));
        let report = assess(Ok(rows(&[&["f", "t", "2026-01-02 03:04"]])), &results);
        let note = &report.notes.iter().find(|n| n.0 == Check::UnusedIndexes);
        let note = &note.unwrap().1;
        assert!(note.contains("2026-01-02 03:04") && note.contains("replica"));
        assert_eq!(report.findings[0].severity, Severity::Note);
    }
}
