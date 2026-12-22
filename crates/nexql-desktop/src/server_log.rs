//! The server's own log file, read over SQL: which file, which bytes, and
//! how to turn them into entries. Logs can hold statements with real data,
//! so nothing here is ever written to disk or to our own log.

use std::sync::LazyLock;

use nexql_desktop_engine::quote_literal;
use regex::Regex;

type Rows = [Vec<Option<String>>];

/// The most bytes one query returns.
pub const CHUNK: i64 = 256 * 1024;
/// The most bytes of a log kept in memory.
pub const MAX_TAIL: i64 = 2 * 1024 * 1024;

/// What the server and this role allow. Every column is readable by anyone:
/// settings a role may not see come back as NULL instead of failing.
pub const PROBE_SQL: &str = "\
SELECT (SELECT setting FROM pg_catalog.pg_settings WHERE name = 'logging_collector'),
       (SELECT setting FROM pg_catalog.pg_settings WHERE name = 'log_destination'),
       (SELECT setting FROM pg_catalog.pg_settings WHERE name = 'log_directory'),
       has_function_privilege(to_regprocedure('pg_catalog.pg_current_logfile(text)')::oid, 'EXECUTE')::text,
       has_function_privilege(to_regprocedure('pg_catalog.pg_ls_logdir()')::oid, 'EXECUTE')::text,
       has_function_privilege(to_regprocedure('pg_catalog.pg_read_binary_file(text,bigint,bigint)')::oid, 'EXECUTE')::text,
       has_function_privilege(to_regprocedure('pg_catalog.pg_read_file(text,bigint,bigint)')::oid, 'EXECUTE')::text,
       current_setting('server_version_num'),
       current_user::text,
       (SELECT string_agg(rolname::text, ',') FROM pg_catalog.pg_roles
         WHERE rolname IN ('rds_superuser', 'cloudsqlsuperuser', 'alloydbsuperuser',
                           'azure_pg_admin', 'neon_superuser', 'supabase_admin',
                           'tsdbadmin', 'doadmin'))";

/// The newest files of the log directory.
pub const FILES_SQL: &str = "\
SELECT name, size::text, to_char(modification, 'YYYY-MM-DD HH24:MI:SS')
  FROM pg_catalog.pg_ls_logdir()
 ORDER BY modification DESC, name
 LIMIT 20";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Probe {
    pub collector: Option<String>,
    pub destination: Option<String>,
    pub directory: Option<String>,
    pub may_find: bool,
    pub may_list: bool,
    pub may_read_binary: bool,
    pub may_read_text: bool,
    pub version: u32,
    pub role: String,
    /// The hosting service, where its admin role gives it away.
    pub service: Option<&'static str>,
}

pub fn parse_probe(rows: &Rows) -> Probe {
    let Some(row) = rows.first() else {
        return Probe::default();
    };
    let col = |i: usize| row.get(i).cloned().flatten();
    let yes = |i: usize| col(i).as_deref() == Some("true");
    let roles = col(9).unwrap_or_default();
    let service = [
        ("rds_superuser", "Amazon RDS or Aurora"),
        ("cloudsqlsuperuser", "Google Cloud SQL"),
        ("alloydbsuperuser", "Google AlloyDB"),
        ("azure_pg_admin", "Azure Database for PostgreSQL"),
        ("neon_superuser", "Neon"),
        ("supabase_admin", "Supabase"),
        ("tsdbadmin", "Timescale Cloud"),
        ("doadmin", "DigitalOcean"),
    ]
    .into_iter()
    .find(|(role, _)| roles.split(',').any(|r| r == *role))
    .map(|(_, name)| name);
    Probe {
        collector: col(0),
        destination: col(1),
        directory: col(2),
        may_find: yes(3),
        may_list: yes(4),
        may_read_binary: yes(5),
        may_read_text: yes(6),
        version: col(7).and_then(|v| v.parse().ok()).unwrap_or(0),
        role: col(8).unwrap_or_default(),
        service,
    }
}

/// Why the log cannot be shown, and what would fix it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub title: String,
    pub help: String,
    /// A script that fixes it, for someone who may run it.
    pub sql: Option<String>,
}

impl Problem {
    pub fn failed(error: String) -> Self {
        Self {
            title: "Could not read the server log".into(),
            help: error,
            sql: None,
        }
    }
}

/// What stands in the way of reading the log, if anything.
pub fn problem(p: &Probe) -> Option<Problem> {
    let may_read = p.may_read_binary || p.may_read_text;
    let allowed = p.may_find && p.may_list && may_read;
    if let (false, Some(service)) = (allowed, p.service) {
        return Some(Problem {
            title: format!("{service} does not open its log files to this role"),
            help: format!(
                "Managed services keep the files on a machine you cannot reach over SQL. Read the log in the {service} console or with its command line tool."
            ),
            sql: None,
        });
    }
    if p.collector.as_deref() == Some("off") {
        return Some(Problem {
            title: "The logging collector is off".into(),
            help: "The server writes its messages to its own error output, so there is no file it can read back. Look in the system journal, the container's log or /var/log/postgresql. To read the log here, turn logging_collector on and restart the server.".into(),
            sql: Some(
                "-- Needs a superuser, and a server restart to take effect.\nALTER SYSTEM SET logging_collector = on;\n"
                    .into(),
            ),
        });
    }
    if let Some(dest) = &p.destination
        && !dest
            .split(',')
            .any(|d| matches!(d.trim(), "stderr" | "csvlog" | "jsonlog"))
    {
        return Some(Problem {
            title: "The server does not log to a file".into(),
            help: format!(
                "log_destination is \"{dest}\". Add stderr, csvlog or jsonlog to it to read the log here."
            ),
            sql: None,
        });
    }
    if p.version != 0 && p.version < 100_000 {
        return Some(Problem {
            title: "This server is too old".into(),
            help: "Reading the log over SQL needs PostgreSQL 10 or newer.".into(),
            sql: None,
        });
    }
    if !allowed {
        let role = nexql_desktop_engine::quote_ident(&p.role);
        let mut sql = String::from("-- Run as a superuser.\n");
        let mut missing = Vec::new();
        if !p.may_find || !p.may_list {
            missing.push("membership in pg_monitor, to find the log files");
            sql.push_str(&format!("GRANT pg_monitor TO {role};\n"));
        }
        if !may_read {
            missing.push("EXECUTE on pg_read_binary_file, to read them");
            sql.push_str(&format!(
                "-- This also lets the role read other files in the data directory.\n\
                 GRANT EXECUTE ON FUNCTION pg_catalog.pg_read_binary_file(text, bigint, bigint) TO {role};\n"
            ));
        }
        return Some(Problem {
            title: format!("The role \"{}\" may not read the server log", p.role),
            help: format!("It needs {}.", missing.join(" and ")),
            sql: Some(sql),
        });
    }
    None
}

/// The files being written now, best format first.
pub fn current_files_sql(version: u32) -> String {
    // Servers before 15 raise an error for a format they do not know.
    let json = if version >= 150_000 {
        "pg_catalog.pg_current_logfile('jsonlog')"
    } else {
        "NULL::text"
    };
    format!(
        "SELECT pg_catalog.pg_current_logfile('csvlog'), {json}, \
         pg_catalog.pg_current_logfile('stderr')"
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogFile {
    pub name: String,
    pub size: i64,
    pub modified: String,
}

pub fn parse_files(rows: &Rows) -> Vec<LogFile> {
    rows.iter()
        .filter_map(|row| {
            let col = |i: usize| row.get(i).cloned().flatten();
            Some(LogFile {
                name: col(0)?,
                size: col(1)?.parse().ok()?,
                modified: col(2).unwrap_or_default(),
            })
        })
        .collect()
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The file to read and its full path: the one asked for while it still
/// exists, else the one being written, else the newest.
pub fn choose_file(
    wanted: Option<&str>,
    current: &Rows,
    files: &[LogFile],
    directory: Option<&str>,
) -> Option<(String, LogFile)> {
    let now = current
        .first()
        .and_then(|row| row.iter().flatten().find(|p| !p.is_empty()));
    let file = wanted
        .and_then(|w| files.iter().find(|f| f.name == w))
        .or_else(|| now.and_then(|p| files.iter().find(|f| f.name == file_name(p))))
        .or_else(|| files.first())?
        .clone();
    let dir = now
        .map(|p| p[..p.len() - file_name(p).len()].to_string())
        .or_else(|| directory.map(|d| format!("{}/", d.trim_end_matches('/'))))
        .unwrap_or_else(|| "log/".into());
    Some((format!("{dir}{}", file.name), file))
}

/// Reads `len` bytes of `path` from `offset`. As bytes, a chunk that splits
/// a character still works; the text function needs a whole first character.
pub fn read_sql(path: &str, offset: i64, len: i64, binary: bool) -> String {
    let path = quote_literal(path);
    if binary {
        format!(
            "SELECT pg_catalog.encode(pg_catalog.pg_read_binary_file({path}, {offset}, {len}), 'hex')"
        )
    } else {
        format!("SELECT pg_catalog.pg_read_file({path}, {offset}, {len})")
    }
}

pub fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    let digit = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    hex.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| Some(digit(pair[0])? << 4 | digit(pair[1])?))
        .collect()
}

/// The end of one log file, kept in memory only.
#[derive(Clone, Default)]
pub struct Tail {
    pub path: String,
    /// The first byte not read yet.
    pub next: i64,
    /// Whether `bytes` starts in the middle of the file.
    pub cut: bool,
    pub bytes: Vec<u8>,
}

impl Tail {
    /// A tail of `path` that starts `want` bytes before its end.
    pub fn new(path: &str, size: i64, want: i64) -> Self {
        let next = (size - want.clamp(CHUNK, MAX_TAIL)).max(0);
        Self {
            path: path.to_string(),
            next,
            cut: next > 0,
            bytes: Vec::new(),
        }
    }

    /// Whether the new bytes of a file of `size` can follow what is held.
    /// Not after a rotation, a truncation or a long gap.
    pub fn continues(&self, path: &str, size: i64) -> bool {
        self.path == path && size >= self.next && size - self.next <= MAX_TAIL
    }

    /// Adds the bytes read from `next`, dropping the oldest lines when there
    /// are too many.
    pub fn push(&mut self, chunk: &[u8]) {
        self.next += chunk.len() as i64;
        self.bytes.extend_from_slice(chunk);
        let max = MAX_TAIL as usize;
        if self.bytes.len() > max {
            let over = self.bytes.len() - max;
            let line = self.bytes[over..].iter().position(|b| *b == b'\n');
            self.bytes.drain(..line.map_or(over, |n| over + n));
            self.cut = true;
        }
    }

    pub fn entries(&self) -> Vec<LogEntry> {
        parse_log(&self.path, &String::from_utf8_lossy(&self.bytes), self.cut)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    /// LOG, INFO and NOTICE, and severities in another language.
    Info,
    Warning,
    Error,
    Fatal,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogEntry {
    pub time: String,
    pub severity: String,
    pub message: String,
    pub pid: String,
    /// `user@database`, where the format says it.
    pub who: String,
    /// DETAIL, HINT, CONTEXT, STATEMENT and the like, with their labels.
    pub extra: Vec<(String, String)>,
}

impl LogEntry {
    pub fn level(&self) -> Level {
        match self.severity.as_str() {
            s if s.starts_with("DEBUG") => Level::Debug,
            "WARNING" => Level::Warning,
            "ERROR" => Level::Error,
            "FATAL" | "PANIC" => Level::Fatal,
            _ => Level::Info,
        }
    }

    /// `needle` must be lowercase.
    pub fn matches(&self, needle: &str) -> bool {
        needle.is_empty()
            || self.message.to_lowercase().contains(needle)
            || self.who.to_lowercase().contains(needle)
            || self.pid == needle
            || self
                .extra
                .iter()
                .any(|(_, v)| v.to_lowercase().contains(needle))
    }

    /// The whole entry as text, for the clipboard.
    pub fn as_text(&self) -> String {
        let mut out = format!("{} [{}] {}: ", self.time, self.pid, self.severity);
        out.push_str(&self.message);
        for (label, value) in &self.extra {
            out.push_str(&format!("\n{label}: {value}"));
        }
        out
    }
}

/// The entries of a piece of the log at `path`, oldest first. `cut` says the
/// piece starts in the middle of the file, so its first part is dropped.
pub fn parse_log(path: &str, text: &str, cut: bool) -> Vec<LogEntry> {
    if path.ends_with(".csv") {
        return parse_csvlog(text, cut);
    }
    let mut text = text;
    if cut {
        text = text.split_once('\n').map_or("", |(_, rest)| rest);
    }
    // The last line may still be being written.
    text = text.rfind('\n').map_or("", |end| &text[..end]);
    if path.ends_with(".json") {
        parse_jsonlog(text)
    } else {
        parse_stderr(text)
    }
}

fn who(user: &str, database: &str) -> String {
    match (user.is_empty(), database.is_empty()) {
        (true, true) => String::new(),
        (false, true) => user.to_string(),
        _ => format!("{user}@{database}"),
    }
}

static CSV_START: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\.\d+ [^,\n]{1,12},").expect("valid regex")
});

fn parse_csvlog(text: &str, cut: bool) -> Vec<LogEntry> {
    let start = if cut {
        // Not the first line: the cut may fall just inside its time.
        let after = text.find('\n').map_or(text.len(), |n| n + 1);
        match CSV_START.find(&text[after..]) {
            Some(m) => after + m.start(),
            None => return Vec::new(),
        }
    } else {
        0
    };
    csv_records(&text[start..])
        .into_iter()
        .filter(|r| r.len() >= 14)
        .map(|r| {
            let extra = [
                ("DETAIL", 14),
                ("HINT", 15),
                ("QUERY", 16),
                ("CONTEXT", 18),
                ("STATEMENT", 19),
            ]
            .into_iter()
            .filter_map(|(label, i)| {
                let value = r.get(i).filter(|v| !v.is_empty())?;
                Some((label.to_string(), value.clone()))
            })
            .collect();
            LogEntry {
                time: r[0].clone(),
                severity: r[11].clone(),
                message: r[13].clone(),
                pid: r[3].clone(),
                who: who(&r[1], &r[2]),
                extra,
            }
        })
        .collect()
}

/// CSV with quoted commas and line breaks. An unfinished last record is left
/// out.
fn csv_records(text: &str) -> Vec<Vec<String>> {
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            '"' => quoted = !quoted,
            ',' if !quoted => record.push(std::mem::take(&mut field)),
            '\n' if !quoted => {
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
            }
            '\r' if !quoted => {}
            c => field.push(c),
        }
    }
    records
}

fn parse_jsonlog(text: &str) -> Vec<LogEntry> {
    text.lines()
        .filter_map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).ok()?;
            let get = |key: &str| match v.get(key) {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(serde_json::Value::Number(n)) => n.to_string(),
                _ => String::new(),
            };
            let extra = [
                ("DETAIL", "detail"),
                ("HINT", "hint"),
                ("QUERY", "internal_query"),
                ("CONTEXT", "context"),
                ("STATEMENT", "statement"),
            ]
            .into_iter()
            .map(|(label, key)| (label.to_string(), get(key)))
            .filter(|(_, value)| !value.is_empty())
            .collect();
            Some(LogEntry {
                time: get("timestamp"),
                severity: get("error_severity"),
                message: get("message"),
                pid: get("pid"),
                who: who(&get("user"), &get("dbname")),
                extra,
            })
        })
        .collect()
}

static STDERR_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(.*?)\b(DEBUG[1-5]?|INFO|NOTICE|WARNING|ERROR|LOG|FATAL|PANIC|DETAIL|HINT|QUERY|CONTEXT|STATEMENT|LOCATION): {1,2}(.*)$",
    )
    .expect("valid regex")
});
/// The time `%t` and `%m` print, or the epoch seconds of `%n`.
static PREFIX_TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\d{4}-\d{2}-\d{2}[ T]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?: (?:[A-Z]{2,5}\b|[+-]\d{2,4}))?|\b\d{10}\.\d{3}\b",
    )
    .expect("valid regex")
});
static PREFIX_PID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[(\d+)\]|\bpid=(\d+)").expect("valid regex"));
static PREFIX_WHO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\buser=([^, ]*),? ?db=([^, ]*)|\b([A-Za-z0-9_\-]+@[A-Za-z0-9_\-]+)\b")
        .expect("valid regex")
});

fn prefix_pid(prefix: &str) -> String {
    PREFIX_PID
        .captures(prefix)
        .and_then(|c| c.get(1).or_else(|| c.get(2)))
        .map(|m| m.as_str().to_string())
        .unwrap_or_default()
}

fn prefix_who(prefix: &str) -> String {
    let Some(c) = PREFIX_WHO.captures(prefix) else {
        return String::new();
    };
    match c.get(3) {
        Some(both) => both.as_str().to_string(),
        None => who(&c[1], &c[2]),
    }
}

/// The plain format: `log_line_prefix`, a severity and the message, with
/// later lines of a message indented by a tab.
fn parse_stderr(text: &str) -> Vec<LogEntry> {
    let mut entries: Vec<LogEntry> = Vec::new();
    // Where a continuation line goes: the entry, and whether to its extras.
    let mut open: Option<(usize, bool)> = None;
    for line in text.lines() {
        let found = (!line.starts_with('\t'))
            .then(|| STDERR_LINE.captures(line))
            .flatten();
        if let Some(c) = found {
            let (prefix, label, rest) = (&c[1], &c[2], &c[3]);
            let pid = prefix_pid(prefix);
            if matches!(
                label,
                "DETAIL" | "HINT" | "QUERY" | "CONTEXT" | "STATEMENT" | "LOCATION"
            ) {
                // Belongs to the last message of the same process; sessions
                // write in between each other.
                open = entries.iter().rposition(|e| e.pid == pid).map(|i| {
                    entries[i].extra.push((label.to_string(), rest.to_string()));
                    (i, true)
                });
                continue;
            }
            entries.push(LogEntry {
                time: PREFIX_TIME
                    .find(prefix)
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default(),
                severity: label.to_string(),
                message: rest.to_string(),
                pid,
                who: prefix_who(prefix),
                extra: Vec::new(),
            });
            open = Some((entries.len() - 1, false));
            continue;
        }
        // A server that logs in another language: a new message all the same.
        if let Some(m) = PREFIX_TIME.find(line).filter(|m| m.start() == 0) {
            entries.push(LogEntry {
                time: m.as_str().to_string(),
                message: line[m.end()..].trim_start().to_string(),
                pid: prefix_pid(line),
                ..LogEntry::default()
            });
            open = Some((entries.len() - 1, false));
            continue;
        }
        let Some((i, extra)) = open else {
            continue;
        };
        let line = line.strip_prefix('\t').unwrap_or(line);
        let entry = &mut entries[i];
        let target = match entry.extra.last_mut() {
            Some((_, value)) if extra => value,
            _ => &mut entry.message,
        };
        target.push('\n');
        target.push_str(line);
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed() -> Probe {
        Probe {
            collector: Some("on".into()),
            destination: Some("stderr".into()),
            may_find: true,
            may_list: true,
            may_read_binary: true,
            may_read_text: true,
            version: 160_000,
            role: "ops".into(),
            ..Probe::default()
        }
    }

    #[test]
    fn says_what_stands_in_the_way() {
        assert_eq!(problem(&allowed()), None);
        let off = Probe {
            collector: Some("off".into()),
            ..allowed()
        };
        assert!(problem(&off).unwrap().title.contains("collector is off"));
        let no_grant = Probe {
            may_list: false,
            may_read_binary: false,
            may_read_text: false,
            ..allowed()
        };
        let sql = problem(&no_grant).unwrap().sql.unwrap();
        assert!(sql.contains("GRANT pg_monitor TO \"ops\";"));
        assert!(sql.contains("pg_read_binary_file(text, bigint, bigint) TO \"ops\";"));
        let managed = Probe {
            service: Some("Neon"),
            ..no_grant
        };
        let p = problem(&managed).unwrap();
        assert!(p.title.contains("Neon") && p.sql.is_none());
        let syslog = Probe {
            destination: Some("syslog".into()),
            ..allowed()
        };
        assert!(problem(&syslog).unwrap().help.contains("syslog"));
    }

    #[test]
    fn finds_the_current_file_and_its_folder() {
        let file = |name: &str| LogFile {
            name: name.into(),
            size: 10,
            modified: String::new(),
        };
        let files = [file("b.log"), file("a.csv")];
        let current = [vec![Some("log/a.csv".to_string()), None, None]];
        let pick = |wanted| choose_file(wanted, &current, &files, None).unwrap().0;
        assert_eq!(pick(None), "log/a.csv");
        assert_eq!(pick(Some("b.log")), "log/b.log");
        assert_eq!(pick(Some("gone.log")), "log/a.csv");
        let none = [vec![None, None, None]];
        let (path, _) = choose_file(None, &none, &files, Some("/var/log/pg/")).unwrap();
        assert_eq!(path, "/var/log/pg/b.log");
    }

    #[test]
    fn reads_bounded_quoted_chunks() {
        assert_eq!(
            read_sql("log/it's.log", 5, 10, true),
            "SELECT pg_catalog.encode(pg_catalog.pg_read_binary_file('log/it''s.log', 5, 10), 'hex')"
        );
        assert_eq!(decode_hex("c3a9"), Some("é".as_bytes().to_vec()));
        assert_eq!(decode_hex("c3a"), None);
        assert_eq!(decode_hex("zz"), None);
        assert!(current_files_sql(140_000).contains("NULL::text"));
    }

    #[test]
    fn a_tail_follows_the_same_file_only() {
        let mut tail = Tail::new("log/a.log", CHUNK + 100, CHUNK);
        assert!(tail.cut);
        assert_eq!(tail.next, 100);
        tail.push(b"x\n");
        assert_eq!(tail.next, 102);
        assert!(tail.continues("log/a.log", 200));
        assert!(!tail.continues("log/a.log", 50), "truncated");
        assert!(!tail.continues("log/b.log", 200), "rotated");
        let mut long = Tail::new("log/a.log", 0, CHUNK);
        assert!(!long.cut);
        long.push("line\n".repeat(MAX_TAIL as usize / 4).as_bytes());
        assert!(long.cut && long.bytes.len() <= MAX_TAIL as usize);
    }

    #[test]
    fn parses_the_default_stderr_prefix() {
        let text = "\
half a line
2026-01-02 03:04:05.678 UTC [42] ERROR:  relation \"x\" does not exist at character 15
2026-01-02 03:04:05.700 UTC [43] LOG:  checkpoint starting: time
2026-01-02 03:04:05.678 UTC [42] STATEMENT:  SELECT *
\tFROM x
2026-01-02 03:04:06.000 UTC [44] LOG:  unfini";
        let e = parse_log("log/a.log", text, true);
        assert_eq!(e.len(), 2, "cut and unfinished lines are dropped");
        assert_eq!(e[0].time, "2026-01-02 03:04:05.678 UTC");
        assert_eq!(e[0].pid, "42");
        assert_eq!(e[0].level(), Level::Error);
        assert_eq!(
            e[0].extra,
            vec![("STATEMENT".to_string(), "SELECT *\nFROM x".to_string())]
        );
        assert_eq!(e[1].severity, "LOG");
        assert!(e[0].matches("from x") && !e[1].matches("from x"));
    }

    #[test]
    fn parses_other_common_prefixes() {
        let one = |line: &str| parse_log("a.log", &format!("{line}\n"), false).remove(0);
        let rds = one("2026-01-02 03:04:05 UTC:10.0.0.1(5432):ann@shop:[99]:FATAL:  no");
        assert_eq!((rds.pid.as_str(), rds.who.as_str()), ("99", "ann@shop"));
        assert_eq!(rds.level(), Level::Fatal);
        let badger = one("2026-01-02 03:04:05 CET [7]: [1-1] user=ann,db=shop WARNING:  hm");
        assert_eq!(badger.time, "2026-01-02 03:04:05 CET");
        assert_eq!(
            (badger.pid.as_str(), badger.who.as_str()),
            ("7", "ann@shop")
        );
        let bare = one("LOG:  hello");
        assert_eq!((bare.time.as_str(), bare.message.as_str()), ("", "hello"));
        let german = one("2026-01-02 03:04:05.000 CET [7] FEHLER:  nein");
        assert_eq!(german.level(), Level::Info);
        assert!(german.message.contains("nein"));
    }

    #[test]
    fn parses_csvlog_with_line_breaks() {
        let row = |msg: &str| {
            format!(
                "2026-01-02 03:04:05.678 UTC,\"ann\",\"shop\",42,\"[local]\",1.2,3,\"SELECT\",2026-01-02 03:00:00 UTC,1/2,0,ERROR,42P01,\"{msg}\",,\"a hint\",,,,\"SELECT 1,\n2\",8,,\"psql\"\n"
            )
        };
        let text = format!(
            "tail of a message\",,\n{}{}2026-01-02",
            row("say \"\"hi\"\""),
            row("b")
        );
        let e = parse_log("log/a.csv", &text, true);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].message, "say \"hi\"");
        assert_eq!(e[0].who, "ann@shop");
        assert_eq!(e[0].extra[1].1, "SELECT 1,\n2");
    }

    #[test]
    fn parses_jsonlog() {
        let text = "{\"timestamp\":\"2026-01-02 03:04:05.678 UTC\",\"user\":\"ann\",\"dbname\":\"shop\",\"pid\":42,\"error_severity\":\"WARNING\",\"message\":\"m\",\"detail\":\"d\"}\n{\"timest";
        let e = parse_log("log/a.json", text, false);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].pid, "42");
        assert_eq!(e[0].level(), Level::Warning);
        assert_eq!(e[0].extra, vec![("DETAIL".to_string(), "d".to_string())]);
    }

    fn cell(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    #[test]
    fn probe_row_reads_privileges_and_recognises_managed_hosts() {
        assert_eq!(parse_probe(&[]), Probe::default());
        let rows = vec![vec![
            cell("on"),
            cell("stderr,csvlog"),
            cell("log"),
            cell("true"),
            cell("true"),
            cell("false"),
            cell("true"),
            cell("160002"),
            cell("ann"),
            cell("pg_monitor,rds_superuser"),
        ]];
        let probe = parse_probe(&rows);
        assert_eq!(probe.collector.as_deref(), Some("on"));
        assert_eq!(probe.destination.as_deref(), Some("stderr,csvlog"));
        assert_eq!(probe.directory.as_deref(), Some("log"));
        assert!(probe.may_find && probe.may_list && probe.may_read_text);
        assert!(!probe.may_read_binary);
        assert_eq!(probe.version, 160_002);
        assert_eq!(probe.role, "ann");
        assert_eq!(probe.service, Some("Amazon RDS or Aurora"));

        // Nulls and unparsable numbers fall back to empty values.
        let blank = parse_probe(&[vec![None; 10]]);
        assert_eq!(blank.version, 0);
        assert_eq!(blank.role, "");
        assert_eq!(blank.service, None);
        assert!(!blank.may_find);
    }

    #[test]
    fn a_failed_probe_carries_the_error_as_help() {
        let p = Problem::failed("connection reset".into());
        assert_eq!(p.title, "Could not read the server log");
        assert_eq!(p.help, "connection reset");
        assert!(p.sql.is_none());
    }

    #[test]
    fn old_servers_and_partial_grants_get_their_own_advice() {
        let old = Probe {
            version: 90_600,
            ..allowed()
        };
        assert!(problem(&old).unwrap().title.contains("too old"));

        let only_read = Probe {
            may_list: false,
            ..allowed()
        };
        let sql = problem(&only_read).unwrap().sql.unwrap();
        assert!(sql.contains("pg_monitor"));
        assert!(!sql.contains("pg_read_binary_file"));

        let only_text_read = Probe {
            may_find: false,
            may_read_binary: false,
            ..allowed()
        };
        let sql = problem(&only_text_read).unwrap().sql.unwrap();
        assert!(sql.contains("GRANT pg_monitor"));
    }

    #[test]
    fn lists_log_files_and_reads_with_the_right_sql() {
        let rows = vec![
            vec![cell("a.log"), cell("42"), cell("2026-01-02")],
            vec![cell("bad"), cell("x"), None],
            vec![None, cell("1"), None],
            vec![cell("c.log"), cell("7"), None],
        ];
        let files = parse_files(&rows);
        assert_eq!(
            files,
            vec![
                LogFile {
                    name: "a.log".into(),
                    size: 42,
                    modified: "2026-01-02".into()
                },
                LogFile {
                    name: "c.log".into(),
                    size: 7,
                    modified: String::new()
                },
            ]
        );

        assert_eq!(
            read_sql("log/a.log", 0, 10, false),
            "SELECT pg_catalog.pg_read_file('log/a.log', 0, 10)"
        );
        assert_eq!(current_files_sql(90_000).matches("NULL::text").count(), 1);
    }

    #[test]
    fn chooses_files_with_no_hints_or_in_other_folders() {
        let file = |name: &str| LogFile {
            name: name.into(),
            size: 1,
            modified: String::new(),
        };
        let files = [file("b.log")];
        let none: Vec<Vec<Option<String>>> = vec![vec![None, None, None]];
        // Nothing to go on: the first listed file in the default folder.
        let (path, found) = choose_file(None, &none, &files, None).unwrap();
        assert_eq!((path.as_str(), found.name.as_str()), ("log/b.log", "b.log"));
        // No files at all: nothing to read.
        assert!(choose_file(None, &none, &[], None).is_none());

        // The file being written lives in its own folder.
        let current = vec![vec![cell("/data/pg_log/b.log"), None, None]];
        let (path, _) = choose_file(None, &current, &files, Some("/elsewhere")).unwrap();
        assert_eq!(path, "/data/pg_log/b.log");
    }

    #[test]
    fn decodes_hex_in_either_case_and_rejects_odd_lengths() {
        assert_eq!(decode_hex("C3A9"), Some("é".as_bytes().to_vec()));
        assert_eq!(decode_hex("00ff"), Some(vec![0, 255]));
        assert_eq!(decode_hex("abc"), None);
    }

    #[test]
    fn a_full_tail_drops_its_oldest_lines_and_keeps_the_newest() {
        let max = MAX_TAIL as usize;
        // No line break to resync on: the oldest bytes just go.
        let mut tail = Tail::new("log/a.log", 0, CHUNK);
        tail.push(&vec![b'q'; max + 10]);
        assert_eq!(tail.bytes.len(), max);
        assert!(tail.cut);
        assert_eq!(tail.next, (max + 10) as i64);

        // A break inside the dropped part: the kept bytes start at that break.
        let mut tail = Tail::new("log/a.log", 0, CHUNK);
        let mut data = vec![b'x'; max];
        data.push(b'\n');
        data.extend_from_slice(b"zzzz");
        tail.push(&data);
        assert!(tail.bytes.starts_with(b"\n"));
        assert!(tail.bytes.ends_with(b"zzzz"));
    }

    #[test]
    fn severities_map_to_levels_and_entries_render_as_text() {
        let entry = |severity: &str| LogEntry {
            severity: severity.into(),
            ..LogEntry::default()
        };
        assert_eq!(entry("DEBUG3").level(), Level::Debug);
        assert_eq!(entry("NOTICE").level(), Level::Info);
        assert_eq!(entry("WARNING").level(), Level::Warning);
        assert_eq!(entry("PANIC").level(), Level::Fatal);
        assert!(Level::Debug < Level::Fatal);

        let full = LogEntry {
            time: "2026-01-02 03:04:05 UTC".into(),
            severity: "ERROR".into(),
            message: "boom".into(),
            pid: "9".into(),
            who: "ann@shop".into(),
            extra: vec![("HINT".into(), "try again".into())],
        };
        assert_eq!(
            full.as_text(),
            "2026-01-02 03:04:05 UTC [9] ERROR: boom\nHINT: try again"
        );
        assert!(full.matches(""));
        assert!(full.matches("ann@shop") && full.matches("9") && full.matches("try again"));
        assert!(!full.matches("nothing like this"));
    }

    #[test]
    fn csvlog_pieces_that_are_not_whole_records_are_ignored() {
        // A cut piece with no record start in it yields nothing.
        assert!(parse_log("log/a.csv", "no record start here\n", true).is_empty());
        // A short record (not a Postgres csvlog row) is skipped.
        assert!(parse_log("log/a.csv", "2026-01-02 03:04:05.678 UTC,a,b\n", false).is_empty());
        // CRLF line endings are read like LF.
        let row = "2026-01-02 03:04:05.678 UTC,\"ann\",\"shop\",42,\"[local]\",1.2,3,\"SELECT\",2026-01-02 03:00:00 UTC,1/2,0,WARNING,01000,\"careful\",,,,,,\"SELECT 1\",8,,\"psql\"";
        let text = format!("{row}\r\n");
        let e = parse_log("log/a.csv", &text, false);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].message, "careful");
        assert_eq!(e[0].level(), Level::Warning);
        assert_eq!(
            e[0].extra,
            vec![("STATEMENT".to_string(), "SELECT 1".to_string())]
        );
    }

    #[test]
    fn jsonlog_skips_bad_lines_and_names_users_without_a_database() {
        let text = "not json at all\n{\"timestamp\":\"t\",\"user\":\"ann\",\"pid\":7,\"error_severity\":\"LOG\",\"message\":\"hi\",\"statement\":\"SELECT 2\"}\n";
        let e = parse_log("log/a.json", text, false);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].who, "ann");
        assert_eq!(e[0].pid, "7");
        assert_eq!(
            e[0].extra,
            vec![("STATEMENT".to_string(), "SELECT 2".to_string())]
        );
    }

    #[test]
    fn stderr_continuations_join_the_message_or_the_last_extra() {
        let text = "\
2026-01-02 03:04:05.678 UTC [5] ERROR:  first
\tsecond
plain line
2026-01-02 03:04:05.678 UTC [5] DETAIL:  d1
\tmore detail
2026-01-02 03:04:05.679 UTC [5] LOCATION:  func, file.c:1
\tlate
";
        let e = parse_log("log/a.log", text, false);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].message, "first\nsecond\nplain line");
        assert_eq!(
            e[0].extra,
            vec![
                ("DETAIL".to_string(), "d1\nmore detail".to_string()),
                ("LOCATION".to_string(), "func, file.c:1\nlate".to_string()),
            ]
        );
    }

    #[test]
    fn stderr_extras_and_stray_lines_without_a_message_are_dropped() {
        // An extra for a process with no message earlier in the piece.
        let orphan = parse_log(
            "log/a.log",
            "2026-01-02 03:04:05.678 UTC [99] HINT:  x\n",
            false,
        );
        assert!(orphan.is_empty());
        // Indented text before any message has nowhere to go.
        let stray = parse_log("log/a.log", "\tstray text\nLOG:  real\n", false);
        assert_eq!(stray.len(), 1);
        assert_eq!(stray[0].message, "real");
    }
}
