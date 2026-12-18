//! Scheduled jobs: pg_cron's jobs and runs, pgAgent's jobs, and the
//! statements that change a pg_cron job. Nothing here runs anything.

use nexql_desktop_engine::quote_literal;

type Rows = [Vec<Option<String>>];

/// Which scheduler this database has. `cron.database_name` is a superuser
/// setting, so for other roles it is NULL.
pub const PROBE_SQL: &str = "\
SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_extension WHERE extname = 'pg_cron')::text,
       EXISTS (SELECT 1 FROM pg_catalog.pg_available_extensions WHERE name = 'pg_cron')::text,
       (SELECT setting FROM pg_catalog.pg_settings WHERE name = 'cron.database_name'),
       current_database()::text,
       (SELECT count(*) = 2 FROM pg_catalog.pg_class c
          JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'pgagent' AND c.relname IN ('pga_job', 'pga_joblog'))::text,
       EXISTS (SELECT 1 FROM pg_catalog.pg_class c
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                WHERE n.nspname = 'cron' AND c.relname = 'job_run_details')::text";

/// Read through `to_jsonb`, because versions before 1.3 have no `jobname`.
pub const JOBS_SQL: &str = "\
SELECT j.jobid::text, to_jsonb(j) ->> 'jobname', j.schedule, j.command,
       j.database::text, j.username::text, j.active::text
  FROM cron.job j
 ORDER BY j.jobid";

/// The last runs of each job. The table can be huge and is indexed by run
/// only, so this looks at the newest runs and no further.
pub const RUNS_SQL: &str = "\
SELECT jobid::text, status, to_char(start_time, 'YYYY-MM-DD HH24:MI:SS'),
       extract(epoch FROM end_time - start_time)::text, left(return_message, 1000)
  FROM (SELECT r.*, row_number() OVER (PARTITION BY r.jobid ORDER BY r.runid DESC) AS n
          FROM (SELECT * FROM cron.job_run_details ORDER BY runid DESC LIMIT 10000) r) recent
 WHERE n <= 10
 ORDER BY jobid, runid DESC";

pub const AGENT_SQL: &str = "\
SELECT j.jobname::text, j.jobenabled::text,
       to_char(j.jobnextrun, 'YYYY-MM-DD HH24:MI:SS'),
       to_char(l.jlgstart, 'YYYY-MM-DD HH24:MI:SS'),
       l.jlgstatus::text, left(j.jobdesc, 300)
  FROM pgagent.pga_job j
  LEFT JOIN LATERAL (SELECT jlgstart, jlgstatus FROM pgagent.pga_joblog
                      WHERE jlgjobid = j.jobid ORDER BY jlgid DESC LIMIT 1) l ON true
 ORDER BY j.jobname, j.jobid";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Probe {
    pub installed: bool,
    pub available: bool,
    /// The database pg_cron lives in, when this role may see it.
    pub home: Option<String>,
    pub database: String,
    pub pgagent: bool,
    pub has_runs: bool,
}

pub fn parse_probe(rows: &Rows) -> Probe {
    let col = |i: usize| rows.first().and_then(|r| r.get(i)).cloned().flatten();
    let yes = |i: usize| col(i).as_deref() == Some("true");
    Probe {
        installed: yes(0),
        available: yes(1),
        home: col(2).filter(|d| !d.is_empty()),
        database: col(3).unwrap_or_default(),
        pgagent: yes(4),
        has_runs: yes(5),
    }
}

/// Why pg_cron's jobs are not listed, and a script that helps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub help: String,
    pub sql: Option<String>,
}

pub fn notice(p: &Probe) -> Option<Notice> {
    if p.installed {
        return None;
    }
    if let Some(home) = p.home.as_ref().filter(|home| **home != p.database) {
        return Some(Notice {
            title: format!("pg_cron lives in the database \"{home}\""),
            help: format!(
                "You are connected to \"{}\". pg_cron keeps all jobs in one database (cron.database_name): open \"{home}\" to see and change them. A job there can still run in this database.",
                p.database
            ),
            sql: None,
        });
    }
    if p.home.is_some() {
        return Some(Notice {
            title: "pg_cron is loaded but not created here".into(),
            help: "The server is ready for it. Create the extension in this database to start scheduling.".into(),
            sql: Some("CREATE EXTENSION pg_cron;\n".into()),
        });
    }
    let setup = format!(
        "-- 1. Install the pg_cron package on the server, then as a superuser:\n\
         -- Keep what SHOW shared_preload_libraries lists already and add pg_cron to it.\n\
         -- ALTER SYSTEM SET shared_preload_libraries = 'pg_cron';\n\
         -- ALTER SYSTEM SET cron.database_name = {};\n\
         -- 2. Restart the server, then:\n\
         CREATE EXTENSION pg_cron;\n",
        // In a comment, so a line break in the name must not end it.
        quote_literal(&p.database.replace(['\n', '\r'], " "))
    );
    Some(Notice {
        title: "No job scheduler in this database".into(),
        help: if p.available {
            "pg_cron is on the server but not set up in this database. pg_cron lives in one database only (cron.database_name), often \"postgres\": if it is already set up, connect to that one. Otherwise load it with shared_preload_libraries, restart, and create the extension. Managed services have a switch for it in their console."
        } else {
            "pg_cron runs SQL on a schedule inside the server. Install its package on the server (for example postgresql-16-cron), or turn it on in your service's console, load it with shared_preload_libraries, restart, and create the extension."
        }
        .into(),
        sql: Some(setup),
    })
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CronJob {
    pub id: i64,
    pub name: String,
    pub schedule: String,
    pub command: String,
    pub database: String,
    pub username: String,
    pub active: bool,
    /// Newest first.
    pub runs: Vec<CronRun>,
}

impl CronJob {
    pub fn title(&self) -> String {
        if self.name.is_empty() {
            format!("Job {}", self.id)
        } else {
            self.name.clone()
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CronRun {
    pub status: String,
    pub started: String,
    pub seconds: Option<f64>,
    pub message: String,
}

pub fn parse_jobs(jobs: &Rows, runs: &Rows) -> Vec<CronJob> {
    let text = |row: &[Option<String>], i: usize| row.get(i).cloned().flatten().unwrap_or_default();
    jobs.iter()
        .filter_map(|row| {
            let id = text(row, 0);
            Some(CronJob {
                id: id.parse().ok()?,
                name: text(row, 1),
                schedule: text(row, 2),
                command: text(row, 3),
                database: text(row, 4),
                username: text(row, 5),
                active: text(row, 6) == "true",
                runs: runs
                    .iter()
                    .filter(|r| text(r, 0) == id)
                    .map(|r| CronRun {
                        status: text(r, 1),
                        started: text(r, 2),
                        seconds: text(r, 3).parse().ok(),
                        message: text(r, 4),
                    })
                    .collect(),
            })
        })
        .collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentJob {
    pub name: String,
    pub enabled: bool,
    pub next_run: String,
    pub last_run: String,
    pub status: String,
    pub description: String,
}

pub fn parse_agent_jobs(rows: &Rows) -> Vec<AgentJob> {
    rows.iter()
        .map(|row| {
            let col = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
            AgentJob {
                name: col(0),
                enabled: col(1) == "true",
                next_run: col(2),
                last_run: col(3),
                status: match col(4).as_str() {
                    "r" => "running",
                    "s" => "succeeded",
                    "f" => "failed",
                    "i" => "no steps",
                    "d" => "aborted",
                    _ => "",
                }
                .into(),
                description: col(5),
            }
        })
        .collect()
}

/// What the New and Edit form holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobSpec {
    pub name: String,
    pub schedule: String,
    pub command: String,
    /// Blank: the database pg_cron lives in.
    pub database: String,
}

/// Catches slips only: the server has the last word.
fn check(spec: &JobSpec) -> Result<(), String> {
    let schedule = spec.schedule.trim();
    let words: Vec<_> = schedule.split_whitespace().collect();
    let every = matches!(words.as_slice(), [n, "second" | "seconds"] if n.parse::<u32>().is_ok_and(|n| (1..60).contains(&n)));
    if !(schedule.starts_with('@') || words.len() == 5 || every) {
        return Err(
            "The schedule needs five parts (minute, hour, day, month, weekday), or \"30 seconds\"."
                .into(),
        );
    }
    if spec.command.trim().is_empty() {
        return Err("Type the SQL the job runs.".into());
    }
    Ok(())
}

pub fn create_sql(spec: &JobSpec, home: &str) -> Result<String, String> {
    check(spec)?;
    let schedule = quote_literal(spec.schedule.trim());
    let command = quote_literal(&spec.command);
    let name = spec.name.trim();
    let database = spec.database.trim();
    if !database.is_empty() && database != home {
        if name.is_empty() {
            return Err("A job in another database needs a name.".into());
        }
        return Ok(format!(
            "SELECT cron.schedule_in_database({}, {schedule}, {command}, {});",
            quote_literal(name),
            quote_literal(database)
        ));
    }
    Ok(if name.is_empty() {
        format!("SELECT cron.schedule({schedule}, {command});")
    } else {
        format!(
            "SELECT cron.schedule({}, {schedule}, {command});",
            quote_literal(name)
        )
    })
}

/// Sets only what changed. pg_cron cannot rename a job.
pub fn edit_sql(job: &CronJob, spec: &JobSpec) -> Result<String, String> {
    check(spec)?;
    let mut sets = String::new();
    if spec.schedule.trim() != job.schedule {
        sets.push_str(&format!(
            ", schedule := {}",
            quote_literal(spec.schedule.trim())
        ));
    }
    if spec.command != job.command {
        sets.push_str(&format!(", command := {}", quote_literal(&spec.command)));
    }
    let database = spec.database.trim();
    if !database.is_empty() && database != job.database {
        sets.push_str(&format!(", database := {}", quote_literal(database)));
    }
    if sets.is_empty() {
        return Err("Nothing changed yet.".into());
    }
    Ok(format!(
        "SELECT cron.alter_job(job_id := {}{sets});",
        job.id
    ))
}

pub fn active_sql(id: i64, active: bool) -> String {
    format!("SELECT cron.alter_job(job_id := {id}, active := {active});")
}

pub fn delete_sql(id: i64) -> String {
    format!("SELECT cron.unschedule({id});")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, schedule: &str, command: &str, database: &str) -> JobSpec {
        JobSpec {
            name: name.into(),
            schedule: schedule.into(),
            command: command.into(),
            database: database.into(),
        }
    }

    #[test]
    fn builds_job_statements() {
        assert_eq!(
            create_sql(&spec("it's", "0 3 * * *", "VACUUM", ""), "postgres").unwrap(),
            "SELECT cron.schedule('it''s', '0 3 * * *', 'VACUUM');"
        );
        assert_eq!(
            create_sql(&spec("", "30 seconds", "SELECT 1", "postgres"), "postgres").unwrap(),
            "SELECT cron.schedule('30 seconds', 'SELECT 1');"
        );
        assert_eq!(
            create_sql(&spec("n", "@daily", "SELECT 1", "shop"), "postgres").unwrap(),
            "SELECT cron.schedule_in_database('n', '@daily', 'SELECT 1', 'shop');"
        );
        assert!(create_sql(&spec("n", "0 3 * *", "SELECT 1", ""), "postgres").is_err());
        assert!(create_sql(&spec("n", "90 seconds", "SELECT 1", ""), "postgres").is_err());
        assert!(create_sql(&spec("n", "0 3 * * *", "  ", ""), "postgres").is_err());
        assert_eq!(delete_sql(7), "SELECT cron.unschedule(7);");
        assert_eq!(
            active_sql(7, false),
            "SELECT cron.alter_job(job_id := 7, active := false);"
        );
    }

    #[test]
    fn an_edit_sets_only_what_changed() {
        let job = CronJob {
            id: 3,
            schedule: "0 3 * * *".into(),
            command: "SELECT 1".into(),
            database: "shop".into(),
            ..CronJob::default()
        };
        assert!(edit_sql(&job, &spec("", "0 3 * * *", "SELECT 1", "shop")).is_err());
        assert_eq!(
            edit_sql(&job, &spec("", "0 4 * * *", "SELECT 1", "shop")).unwrap(),
            "SELECT cron.alter_job(job_id := 3, schedule := '0 4 * * *');"
        );
    }

    #[test]
    fn says_where_pg_cron_is() {
        let probe = |installed, home: Option<&str>| Probe {
            installed,
            home: home.map(Into::into),
            database: "shop".into(),
            ..Probe::default()
        };
        assert_eq!(notice(&probe(true, None)), None);
        let elsewhere = notice(&probe(false, Some("postgres"))).unwrap();
        assert!(elsewhere.title.contains("postgres") && elsewhere.sql.is_none());
        let here = notice(&probe(false, Some("shop"))).unwrap();
        assert_eq!(here.sql.as_deref(), Some("CREATE EXTENSION pg_cron;\n"));
        let nowhere = notice(&probe(false, None)).unwrap();
        assert!(
            nowhere
                .sql
                .unwrap()
                .contains("cron.database_name = 'shop';")
        );
    }

    #[test]
    fn gives_each_job_its_runs() {
        let s = |v: &str| Some(v.to_string());
        let jobs = [
            vec![
                s("1"),
                None,
                s("* * * * *"),
                s("a"),
                s("d"),
                s("u"),
                s("true"),
            ],
            vec![
                s("2"),
                s("two"),
                s("* * * * *"),
                s("b"),
                s("d"),
                s("u"),
                s("false"),
            ],
        ];
        let runs = [vec![
            s("2"),
            s("failed"),
            s("2026-01-01 00:00:00"),
            s("1.5"),
            s("no"),
        ]];
        let parsed = parse_jobs(&jobs, &runs);
        assert_eq!(parsed[0].title(), "Job 1");
        assert!(parsed[0].active && parsed[0].runs.is_empty());
        assert_eq!(parsed[1].runs[0].seconds, Some(1.5));
        assert_eq!(parsed[1].runs[0].status, "failed");
    }
}
