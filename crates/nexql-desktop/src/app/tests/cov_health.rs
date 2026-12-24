//! The Health page against real servers: each finding comes from a situation
//! made for it, in a database of the test's own.

use super::*;

use nexql_desktop_engine::{ActiveQueryRegistry, PinnedSession, PoolerMode};

use super::super::dba_view::execute;
use crate::health::{Check, Finding, Report};
use crate::palette::PaletteAction;

/// Another client of the server, outside the app.
pub(super) struct Side {
    runtime: tokio::runtime::Runtime,
    session: PinnedSession,
}

impl Side {
    pub(super) fn connect(url: &str) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let params = nexql_conn::params_from_url(url).unwrap();
        let session = runtime
            .block_on(PinnedSession::connect(
                params,
                PoolerMode::Session,
                ActiveQueryRegistry::default(),
            ))
            .unwrap();
        Self { runtime, session }
    }

    pub(super) fn run(&self, sql: &str) {
        self.runtime
            .block_on(execute(&self.session, sql, AccessMode::Admin))
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    pub(super) fn value(&self, sql: &str) -> String {
        let rows = self.runtime.block_on(self.session.query_rows(sql)).unwrap();
        rows[0][0].clone().unwrap_or_default()
    }
}

pub(super) fn pg_url() -> Option<String> {
    let url = std::env::var("NEXQL_TEST_PG_URL").ok();
    if url.is_none() {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
    }
    url
}

/// The same server, another database.
fn db_url(url: &str, database: &str) -> String {
    let (base, query) = url.split_once('?').unwrap_or((url, ""));
    let (head, _) = base.rsplit_once('/').unwrap();
    format!("{head}/{database}?{query}")
}

/// A database that is dropped when the test ends, passed or not.
struct Scratch {
    url: String,
    name: &'static str,
    roles: Vec<&'static str>,
}

impl Scratch {
    fn new(server: &str, name: &'static str) -> Self {
        let admin = Side::connect(server);
        admin.run(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"));
        admin.run(&format!("CREATE DATABASE {name}"));
        Self {
            url: server.to_string(),
            name,
            roles: Vec::new(),
        }
    }

    fn db(&self) -> String {
        db_url(&self.url, self.name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let admin = Side::connect(&self.url);
        admin.run(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        ));
        for role in &self.roles {
            admin.run(&format!("DROP ROLE IF EXISTS {role}"));
        }
    }
}

/// The app on `url`, in READ mode.
fn reading(cx: &mut TestAppContext, url: &str) -> (tempfile::TempDir, App, VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = format!("default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n");
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    wait_until(&mut cx, &app, "connection", |app, _| app.live().is_some());
    app.update(&mut cx, |app, cx| app.set_access_mode(AccessMode::Read, cx));
    (dir, app, cx)
}

fn checked(cx: &mut VisualTestContext, app: &App) -> Report {
    wait_until(cx, app, "the health report", |app, _| {
        app.ws.dba.health.report.is_some() && !app.ws.dba.health.in_flight
    });
    draw(cx);
    app.read_with(cx, |app, _| app.ws.dba.health.report.clone().unwrap())
}

fn open_health(cx: &mut VisualTestContext, app: &App) -> Report {
    app.update_in(cx, |app, window, cx| {
        app.perform_action(PaletteAction::OpenHealth, window, cx);
    });
    app.read_with(cx, |app, _| {
        assert_eq!(app.active_rail, RailSection::Dashboard);
        assert_eq!(app.ws.dba.tab, DbaTab::Health);
    });
    checked(cx, app)
}

fn found<'a>(report: &'a Report, check: Check, subject: &str) -> Option<&'a Finding> {
    report
        .findings
        .iter()
        .find(|f| f.check == check && f.subject.contains(subject))
}

fn has<'a>(report: &'a Report, check: Check, subject: &str) -> &'a Finding {
    found(report, check, subject)
        .unwrap_or_else(|| panic!("no {check:?} finding for {subject}: {report:#?}"))
}

const BLOAT: &str = "\
    CREATE TABLE \"Sch\".bloated (id int, pad text) WITH (autovacuum_enabled = false); \
    INSERT INTO \"Sch\".bloated SELECT g, repeat('x', 40) FROM generate_series(1, 100000) g; \
    CREATE INDEX bloated_id ON \"Sch\".bloated (id); \
    DELETE FROM \"Sch\".bloated WHERE id % 10 <> 0; \
    VACUUM (ANALYZE) \"Sch\".bloated; \
    CREATE TABLE \"Sch\".compact (id int, pad text); \
    INSERT INTO \"Sch\".compact SELECT g, repeat('x', 40) FROM generate_series(1, 100000) g; \
    CREATE INDEX compact_id ON \"Sch\".compact (id); \
    VACUUM (ANALYZE) \"Sch\".compact";

#[gpui_kit::test]
fn every_finding_comes_from_a_real_situation(cx: &mut TestAppContext) {
    let Some(server) = pg_url() else { return };
    let scratch = Scratch::new(&server, "cov_health_findings");
    let url = scratch.db();
    let side = Side::connect(&url);
    side.run("CREATE SCHEMA \"Sch\"");
    side.run(BLOAT);
    side.run(
        "CREATE TABLE \"Sch\".\"Dup\" (a int, b int, c int UNIQUE, d int PRIMARY KEY); \
         CREATE INDEX dup_a1 ON \"Sch\".\"Dup\" (a); \
         CREATE INDEX dup_a2 ON \"Sch\".\"Dup\" (a); \
         CREATE INDEX dup_a_desc ON \"Sch\".\"Dup\" (a DESC); \
         CREATE INDEX dup_a_part ON \"Sch\".\"Dup\" (a) WHERE a > 0; \
         CREATE INDEX dup_c ON \"Sch\".\"Dup\" (c); \
         CREATE INDEX never_b ON \"Sch\".\"Dup\" (b); \
         CREATE TABLE \"Sch\".used (a int); \
         INSERT INTO \"Sch\".used SELECT generate_series(1, 1000); \
         CREATE INDEX used_a ON \"Sch\".used (a)",
    );
    // A table far bigger than the ring a sequential scan reads it through,
    // rewritten so that none of it is in shared buffers.
    side.run(
        "CREATE TABLE \"Sch\".cold (pad text) WITH (fillfactor = 10, autovacuum_enabled = false); \
         INSERT INTO \"Sch\".cold SELECT repeat('x', 700) FROM generate_series(1, 5000); \
         VACUUM FULL \"Sch\".cold; SELECT pg_stat_reset()",
    );
    for _ in 0..40 {
        side.run("SELECT count(*) FROM \"Sch\".cold");
    }
    // After the reset, which would forget this scan.
    side.run("SET enable_seqscan = off");
    side.run("SELECT * FROM \"Sch\".used WHERE a = 1");
    side.run("RESET enable_seqscan");

    side.run(
        "CREATE TABLE \"Sch\".dead (id int) WITH (autovacuum_enabled = false); \
         INSERT INTO \"Sch\".dead SELECT generate_series(1, 5000); \
         DELETE FROM \"Sch\".dead WHERE id <= 3000; \
         SELECT pg_stat_force_next_flush()",
    );

    // The lock keeps the anti-wraparound autovacuum from freezing it first.
    side.run(
        "CREATE TABLE \"Sch\".aged (id int) \
         WITH (autovacuum_enabled = false, autovacuum_freeze_max_age = 100000)",
    );
    let holder = Side::connect(&url);
    holder.run("BEGIN; LOCK TABLE \"Sch\".aged IN SHARE UPDATE EXCLUSIVE MODE");
    side.run("SET synchronous_commit = off");
    side.run(
        "DO $$ BEGIN FOR i IN 1..101000 LOOP PERFORM pg_current_xact_id(); COMMIT; \
         END LOOP; END $$",
    );

    let (_dir, app, mut cx) = reading(cx, &url);
    let report = open_health(&mut cx, &app);
    assert!(!report.in_recovery);
    assert!(report.gaps.is_empty(), "{:?}", report.gaps);

    let dup = has(&report, Check::DuplicateIndexes, "dup_a2");
    assert_eq!(dup.sql, "DROP INDEX CONCURRENTLY \"Sch\".\"dup_a2\";");
    assert!(dup.detail.contains("dup_a1"));
    // The one behind the unique constraint stays; its plain copy goes.
    let beside = has(&report, Check::DuplicateIndexes, "dup_c on");
    assert!(beside.detail.contains("Dup_c_key"));
    let duplicates: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::DuplicateIndexes)
        .map(|f| f.subject.as_str())
        .collect();
    assert_eq!(duplicates.len(), 2, "{duplicates:?}");

    let unused = has(&report, Check::UnusedIndexes, "never_b");
    assert_eq!(unused.sql, "DROP INDEX CONCURRENTLY \"Sch\".\"never_b\";");
    for kept in ["used_a", "Dup_c_key", "Dup_pkey"] {
        assert!(
            found(&report, Check::UnusedIndexes, kept).is_none(),
            "{kept}"
        );
    }
    let since = report.notes.iter().find(|n| n.0 == Check::UnusedIndexes);
    let since = &since.unwrap().1;
    assert!(since.contains("counted since 2") && since.contains("replica"));

    let table = has(&report, Check::TableBloat, "Sch.bloated");
    assert!(table.sql.ends_with("VACUUM (ANALYZE) \"Sch\".\"bloated\";"));
    let index = has(&report, Check::IndexBloat, "bloated_id");
    assert_eq!(
        index.sql,
        "REINDEX INDEX CONCURRENTLY \"Sch\".\"bloated_id\";"
    );
    assert!(found(&report, Check::TableBloat, "compact").is_none());
    assert!(found(&report, Check::IndexBloat, "compact_id").is_none());

    let dead = has(&report, Check::DeadRows, "Sch.dead");
    assert_eq!(dead.sql, "VACUUM (ANALYZE) \"Sch\".\"dead\";");
    assert!(dead.detail.contains("3,000 dead rows"), "{}", dead.detail);

    let aged = has(&report, Check::Wraparound, "Sch.aged");
    assert_eq!(aged.sql, "VACUUM (FREEZE, ANALYZE) \"Sch\".\"aged\";");

    let cache = has(&report, Check::CacheHit, "Tables and indexes");
    assert!(cache.sql.contains("pg_statio_user_tables"));

    // The page's button opens the statement, and nothing runs it.
    let at = report
        .findings
        .iter()
        .position(|f| f.check == Check::Wraparound)
        .unwrap();
    let button: &'static str = Box::leak(format!("health-open-{at}").into_boxed_str());
    let tabs = app.read_with(&cx, |app, _| app.tabs.len());
    click_control(&mut cx, button);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.active_rail, RailSection::Sql);
        assert_eq!(app.tabs.len(), tabs + 1);
        assert_eq!(app.tabs[app.active_tab].sql, report.findings[at].sql);
        assert!(app.ws.running.is_none());
    });
    let drop = report
        .findings
        .iter()
        .position(|f| f.sql.contains("dup_a2"))
        .unwrap();
    app.update_in(&mut cx, |app, window, cx| {
        app.open_health_statement(drop, window, cx);
    });
    cx.run_until_parked();
    app.read_with(&cx, |app, _| {
        assert_eq!(app.tabs[app.active_tab].sql, report.findings[drop].sql);
        assert!(app.ws.running.is_none());
    });
    assert_eq!(
        side.value("SELECT to_regclass('\"Sch\".dup_a2') IS NOT NULL"),
        "t"
    );
    assert_eq!(
        side.value(
            "SELECT age(relfrozenxid) > 100000 FROM pg_class WHERE oid = '\"Sch\".aged'::regclass"
        ),
        "t"
    );

    // Refresh reads again: what was fixed is gone.
    side.run("DROP INDEX \"Sch\".dup_a2");
    holder.run("ROLLBACK");
    app.update_in(&mut cx, |app, window, cx| {
        app.run_menu_command(MenuCommand::Health, window, cx);
    });
    draw(&mut cx);
    click_control(&mut cx, "health-refresh");
    wait_until(&mut cx, &app, "a second report", |app, _| {
        let report = app.ws.dba.health.report.as_ref().unwrap();
        !app.ws.dba.health.in_flight && found(report, Check::DuplicateIndexes, "dup_a2").is_none()
    });
}

#[gpui_kit::test]
fn a_healthy_database_says_so(cx: &mut TestAppContext) {
    let Some(server) = pg_url() else { return };
    let scratch = Scratch::new(&server, "cov_health_empty");
    let url = scratch.db();
    let (_dir, app, mut cx) = reading(cx, &url);
    let report = open_health(&mut cx, &app);
    // Databases of other tests on this server may be old or have replicas.
    assert!(report.gaps.is_empty(), "{:?}", report.gaps);
    for check in Check::ALL {
        if !matches!(check, Check::Wraparound | Check::Replication) {
            assert!(
                !report.findings.iter().any(|f| f.check == check),
                "{report:#?}"
            );
        }
    }
    if report.nothing_to_do() {
        assert!(cx.debug_bounds("health-nothing").is_some());
    }
}

#[gpui_kit::test]
fn a_role_without_rights_is_told_what_it_could_not_read(cx: &mut TestAppContext) {
    let Some(server) = pg_url() else { return };
    let mut scratch = Scratch::new(&server, "cov_health_role");
    let admin = Side::connect(&server);
    admin.run("DROP ROLE IF EXISTS cov_health_nobody; CREATE ROLE cov_health_nobody LOGIN");
    scratch.roles.push("cov_health_nobody");
    let side = Side::connect(&scratch.db());
    side.run("CREATE SCHEMA \"Sch\"");
    side.run(BLOAT);
    side.run("GRANT USAGE ON SCHEMA \"Sch\" TO cov_health_nobody");

    let url = scratch.db().replace("//postgres@", "//cov_health_nobody@");
    assert_ne!(url, scratch.db(), "the test URL names the postgres user");
    let (_dir, app, mut cx) = reading(cx, &url);
    let report = open_health(&mut cx, &app);
    for check in [Check::TableBloat, Check::IndexBloat] {
        let gap = report.gaps.iter().find(|g| g.check == Some(check));
        let gap = gap.unwrap_or_else(|| panic!("no gap for {check:?}: {report:#?}"));
        assert!(gap.reason.contains("needs SELECT"), "{}", gap.reason);
    }
    assert!(found(&report, Check::TableBloat, "bloated").is_none());
    // What needs no rights is still judged.
    has(&report, Check::UnusedIndexes, "bloated_id");
}

#[gpui_kit::test]
fn a_locked_index_fails_one_check_and_no_other(cx: &mut TestAppContext) {
    let Some(server) = pg_url() else { return };
    let scratch = Scratch::new(&server, "cov_health_locked");
    let url = scratch.db();
    let side = Side::connect(&url);
    side.run("CREATE TABLE t (a int); CREATE INDEX t_a1 ON t (a); CREATE INDEX t_a2 ON t (a)");
    side.run("BEGIN; REINDEX INDEX t_a1");
    let (_dir, app, mut cx) = reading(cx, &url);
    let report = open_health(&mut cx, &app);
    let gap = report
        .gaps
        .iter()
        .find(|g| g.check == Some(Check::UnusedIndexes))
        .unwrap_or_else(|| panic!("no gap: {report:#?}"));
    assert!(gap.reason.contains("holds a lock"), "{}", gap.reason);
    has(&report, Check::DuplicateIndexes, "t_a2");
    side.run("ROLLBACK");
}

/// Needs a streaming standby of the test server in
/// `NEXQL_TEST_PG_STANDBY_URL`.
#[gpui_kit::test]
fn replication_lag_is_seen_from_both_ends(cx: &mut TestAppContext) {
    let (Some(server), Ok(standby)) = (pg_url(), std::env::var("NEXQL_TEST_PG_STANDBY_URL")) else {
        eprintln!("skipped: NEXQL_TEST_PG_STANDBY_URL is not set");
        return;
    };
    let mut scratch = Scratch::new(&server, "cov_health_lag");
    let primary = Side::connect(&scratch.db());
    primary.run("DROP ROLE IF EXISTS cov_health_blind; CREATE ROLE cov_health_blind LOGIN");
    scratch.roles.push("cov_health_blind");
    let replay = Side::connect(&standby);
    replay.run("SELECT pg_wal_replay_pause()");
    primary.run(
        "CREATE TABLE wal (pad text); \
         INSERT INTO wal SELECT repeat('x', 1000) FROM generate_series(1, 30000)",
    );
    // Until the standby has received it all.
    let end = primary.value("SELECT pg_current_wal_lsn()");
    let received = format!("SELECT pg_last_wal_receive_lsn() >= '{end}'");
    let deadline = Instant::now() + Duration::from_secs(20);
    while replay.value(&received) != "t" {
        assert!(Instant::now() < deadline, "the standby receives the WAL");
        std::thread::sleep(Duration::from_millis(100));
    }

    let (_dir, app, mut vcx) = reading(cx, &scratch.db());
    let report = open_health(&mut vcx, &app);
    let lag = has(&report, Check::Replication, "replica ");
    assert!(lag.detail.contains("behind"), "{}", lag.detail);

    let blind = scratch.db().replace("//postgres@", "//cov_health_blind@");
    let (_dir2, app, mut vcx) = reading(cx, &blind);
    let report = open_health(&mut vcx, &app);
    assert!(
        report
            .gaps
            .iter()
            .any(|g| g.text().starts_with("Replication lag: needs pg_monitor")),
        "{report:#?}"
    );

    let (_dir3, app, mut vcx) = reading(cx, &standby);
    let report = open_health(&mut vcx, &app);
    replay.run("SELECT pg_wal_replay_resume()");
    assert!(report.in_recovery);
    assert!(report.gaps.is_empty(), "{:?}", report.gaps);
    let lag = has(&report, Check::Replication, "This standby");
    assert!(lag.detail.contains("not replayed"), "{}", lag.detail);
}
