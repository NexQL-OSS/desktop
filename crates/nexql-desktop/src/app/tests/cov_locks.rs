//! The lock forecast before a schema change.

use super::cov_query::connected;
use super::*;

use super::super::ddl_dialog::DialogKind;
use super::super::query::Origin;
use crate::connection_marks::{Mark, has};
use crate::palette::PaletteAction;

fn start(cx: &mut VisualTestContext, app: &App, sql: &str) {
    set_sql(cx, app, sql);
    app.update(cx, |app, cx| app.run_whole_tab(cx));
    cx.run_until_parked();
}

/// Waits for the lookup and returns when the question is on screen.
fn question(cx: &mut VisualTestContext, app: &App) {
    wait_until(cx, app, "the lock question", |app, _| {
        app.ws.lock_forecast.as_ref().is_some_and(|p| p.ready)
    });
    draw(cx);
}

/// Waits until nothing is looked up, asked or running.
fn finished(cx: &mut VisualTestContext, app: &App) {
    wait_until(cx, app, "the run", |app, _| {
        app.ws.lock_forecast.is_none() && app.ws.running.is_none()
    });
    app.read_with(cx, |app, _| assert_eq!(app.ws.last_error, None));
}

/// Runs `sql`, agreeing if asked.
fn agree(cx: &mut VisualTestContext, app: &App, sql: &str) {
    start(cx, app, sql);
    wait_until(cx, app, sql, |app, _| {
        app.ws.lock_forecast.as_ref().is_none_or(|p| p.ready)
    });
    if asked(cx, app) {
        app.update(cx, |app, cx| app.confirm_locks(false, cx));
    }
    finished(cx, app);
}

/// A run that needs no answer.
fn run_unasked(cx: &mut VisualTestContext, app: &App, sql: &str) {
    start(cx, app, sql);
    finished(cx, app);
}

fn value_of(cx: &mut VisualTestContext, app: &App, sql: &str) -> String {
    run_unasked(cx, app, sql);
    cell(cx, app, 0, 0).unwrap()
}

fn columns(cx: &mut VisualTestContext, app: &App, table: &str) -> String {
    value_of(
        cx,
        app,
        &format!(
            "SELECT string_agg(attname, ',' ORDER BY attnum) FROM pg_attribute \
             WHERE attrelid = '{table}'::regclass AND attnum > 0 AND NOT attisdropped"
        ),
    )
}

fn asked(cx: &VisualTestContext, app: &App) -> bool {
    app.read_with(cx, |app, _| app.ws.lock_forecast.is_some())
}

fn setup(schema: &str) -> String {
    format!(
        "DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}; \
         CREATE TABLE {schema}.t (id int PRIMARY KEY, n int); \
         INSERT INTO {schema}.t SELECT g, g FROM generate_series(1, 1234) g; \
         ANALYZE {schema}.t"
    )
}

/// `connected` runs its setup through the app, which asks before it drops a
/// schema that an earlier, failed run left behind.
fn fresh(
    cx: &mut TestAppContext,
    schema: &str,
) -> Option<(tempfile::TempDir, App, VisualTestContext)> {
    let (dir, app, mut cx) = connected(cx, "")?;
    app.update(&mut cx, |app, _| {
        crate::connection_marks::clear(&app.env.state_store, Mark::LockForecastQuiet).unwrap();
    });
    agree(&mut cx, &app, &setup(schema));
    Some((dir, app, cx))
}

/// Another session, in a transaction that has run `sql`.
fn holding(app: &App, cx: &VisualTestContext, sql: &str) -> (tokio_postgres::Client, i32) {
    let url = std::env::var("NEXQL_TEST_PG_URL").unwrap();
    let runtime = app.read_with(cx, |app, _| Arc::clone(&app.env.runtime));
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .expect("connect");
        tokio::spawn(connection);
        client
            .batch_execute(&format!("BEGIN; {sql}"))
            .await
            .expect("take the lock");
        let row = client
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .expect("pid");
        let pid: i32 = row.get(0);
        (client, pid)
    })
}

#[gpui_kit::test]
fn a_change_to_an_existing_table_shows_its_locks_first(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = fresh(cx, "cov_locks") else {
        return;
    };
    let app = &app;
    let (other, pid) = holding(app, &cx, "SELECT count(*) FROM cov_locks.t");

    start(&mut cx, app, "ALTER TABLE cov_locks.t ADD COLUMN extra int");
    question(&mut cx, app);
    assert!(cx.debug_bounds("lock-prompt").is_some());
    assert!(cx.debug_bounds("lock-blockers").is_some());
    app.read_with(&cx, |app, _| {
        assert!(app.ws.running.is_none());
        let prompt = app.ws.lock_forecast.as_ref().unwrap();
        assert_eq!(prompt.problem, None);
        let facts = &prompt.facts[0];
        assert!(facts.found && !facts.locked, "{facts:?}");
        assert_eq!(facts.rows, Some(1234));
        assert!(facts.size.is_some());
        assert_eq!(facts.blockers.len(), 1, "{facts:?}");
        assert_eq!(facts.blockers[0].pid, Some(pid));
        assert_eq!(
            facts.blockers[0].state.as_deref(),
            Some("idle in transaction")
        );
    });
    // Nothing else starts while it is up, and Escape is a no.
    app.update(&mut cx, |app, cx| {
        assert!(!app.run("SELECT 1".into(), AccessMode::Write, Origin::Editor, cx));
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.perform_action(PaletteAction::CloseOverlay, window, cx);
    });
    assert!(!asked(&cx, app));
    drop(other);
    assert_eq!(columns(&mut cx, app, "cov_locks.t"), "id,n");

    // Yes runs it, also inside a transaction, whose own locks are no obstacle.
    run_unasked(&mut cx, app, "BEGIN");
    run_unasked(&mut cx, app, "SELECT count(*) FROM cov_locks.t");
    start(&mut cx, app, "ALTER TABLE cov_locks.t ADD COLUMN extra int");
    question(&mut cx, app);
    app.read_with(&cx, |app, _| {
        let facts = &app.ws.lock_forecast.as_ref().unwrap().facts[0];
        assert!(facts.blockers.is_empty(), "{facts:?}");
    });
    click_control(&mut cx, "lock-run");
    finished(&mut cx, app);
    run_unasked(&mut cx, app, "COMMIT");
    assert_eq!(columns(&mut cx, app, "cov_locks.t"), "id,n,extra");

    // A locked table: the lookup does not wait for it.
    let (other, pid) = holding(app, &cx, "LOCK TABLE cov_locks.t");
    start(&mut cx, app, "DROP INDEX cov_locks.t_pkey");
    question(&mut cx, app);
    app.read_with(&cx, |app, _| {
        let prompt = app.ws.lock_forecast.as_ref().unwrap();
        assert_eq!(prompt.problem, None);
        let facts = &prompt.facts[0];
        assert!(facts.locked && facts.size.is_none(), "{facts:?}");
        assert_eq!(facts.blockers[0].pid, Some(pid));
    });
    click_control(&mut cx, "lock-cancel");
    assert!(!asked(&cx, app));
    drop(other);
    agree(&mut cx, app, "DROP SCHEMA cov_locks CASCADE");
}

#[gpui_kit::test]
fn harmless_changes_are_not_asked_about(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = fresh(cx, "cov_locks_new") else {
        return;
    };
    let app = &app;
    for sql in [
        // New things only, though one statement would lock a table that is old.
        "CREATE TABLE cov_locks_new.fresh (id int); \
         CREATE INDEX ON cov_locks_new.fresh (id); \
         ALTER TABLE cov_locks_new.fresh ADD COLUMN x int",
        "DROP TABLE IF EXISTS cov_locks_new.never_there",
        "ANALYZE cov_locks_new.t",
        "COMMENT ON TABLE cov_locks_new.t IS 'numbers'",
        "UPDATE cov_locks_new.t SET n = 0 WHERE id = 1",
    ] {
        run_unasked(&mut cx, app, sql);
    }
    assert_eq!(columns(&mut cx, app, "cov_locks_new.fresh"), "id,x");

    // Emptying a table is one question, not two.
    start(&mut cx, app, "TRUNCATE cov_locks_new.fresh");
    app.update(&mut cx, |app, cx| {
        assert!(app.ws.whole_table.is_some());
        app.confirm_whole_table(false, cx);
    });
    assert!(!asked(&cx, app));
    finished(&mut cx, app);

    // READ mode refuses a change without a question.
    app.update(&mut cx, |app, cx| app.set_access_mode(AccessMode::Read, cx));
    start(&mut cx, app, "DROP TABLE cov_locks_new.t");
    assert!(!asked(&cx, app));
    wait_until(&mut cx, app, "the refusal", |app, _| {
        app.ws.running.is_none()
    });
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    agree(&mut cx, app, "DROP SCHEMA cov_locks_new CASCADE");
}

#[gpui_kit::test]
fn not_asking_again_is_per_connection_and_never_in_production(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = fresh(cx, "cov_locks_quiet") else {
        return;
    };
    let app = &app;
    start(&mut cx, app, "CREATE INDEX ON cov_locks_quiet.t (n)");
    question(&mut cx, app);
    click_control(&mut cx, "lock-quiet");
    finished(&mut cx, app);
    app.read_with(&cx, |app, _| {
        assert!(has(&app.env.state_store, Mark::LockForecastQuiet, "local"));
        assert!(!has(&app.env.state_store, Mark::WholeTableQuiet, "local"));
    });
    run_unasked(
        &mut cx,
        app,
        "ALTER TABLE cov_locks_quiet.t ADD COLUMN x int",
    );

    app.update(&mut cx, |app, _| {
        app.profile_envs.insert("local".into(), "Production".into());
    });
    start(&mut cx, app, "ALTER TABLE cov_locks_quiet.t DROP COLUMN x");
    question(&mut cx, app);
    assert!(cx.debug_bounds("lock-quiet").is_none());
    click_control(&mut cx, "lock-run");
    finished(&mut cx, app);
    assert_eq!(columns(&mut cx, app, "cov_locks_quiet.t"), "id,n");
    agree(&mut cx, app, "DROP SCHEMA cov_locks_quiet CASCADE");
}

#[gpui_kit::test]
fn cells_and_approved_statements_wait_for_the_answer(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = fresh(cx, "cov_locks_nb") else {
        return;
    };
    let app = &app;
    let load = |cx: &mut VisualTestContext| {
        app.update(cx, |app, cx| {
            let mut doc = crate::notebook::NotebookDocument::new_scratch();
            doc.cells.clear();
            for sql in [
                "ALTER TABLE cov_locks_nb.t ADD COLUMN x int",
                "SELECT count(*) FROM cov_locks_nb.t",
            ] {
                doc.insert_cell(doc.cells.len(), nexql_hub::PgsqlCell::sql(sql));
            }
            app.notebook = doc;
            app.run_all_notebook_cells(cx);
        });
        cx.run_until_parked();
    };
    load(&mut cx);
    question(&mut cx, app);
    click_control(&mut cx, "lock-cancel");
    app.read_with(&cx, |app, _| {
        assert!(app.ws.notebook_queue.is_empty(), "the rest does not run");
        assert!(
            app.notebook
                .cells
                .iter()
                .all(|c| c.status == CellRunStatus::Idle)
        );
    });
    load(&mut cx);
    question(&mut cx, app);
    click_control(&mut cx, "lock-run");
    wait_until(&mut cx, app, "both cells", |app, _| {
        app.notebook
            .cells
            .iter()
            .all(|c| matches!(c.status, CellRunStatus::Ok { .. }))
    });

    // An approval card's statement runs as maintenance.
    app.update(&mut cx, |app, cx| {
        assert!(app.run(
            "VACUUM FULL cov_locks_nb.t".into(),
            AccessMode::Write,
            Origin::Maintenance,
            cx
        ));
    });
    question(&mut cx, app);
    click_control(&mut cx, "lock-run");
    finished(&mut cx, app);
    agree(&mut cx, app, "DROP SCHEMA cov_locks_nb CASCADE");
}

#[gpui_kit::test]
fn the_command_shows_a_forecast_and_runs_nothing(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = fresh(cx, "cov_locks_look") else {
        return;
    };
    let app = &app;
    let look = |cx: &mut VisualTestContext, sql: &str| {
        set_sql(cx, app, sql);
        app.update_in(cx, |app, window, cx| {
            app.perform_action(PaletteAction::LockForecast, window, cx);
        });
        question(cx, app);
    };
    look(&mut cx, "ALTER TABLE cov_locks_look.t ADD COLUMN x int");
    assert!(cx.debug_bounds("lock-run").is_none());
    click_control(&mut cx, "lock-cancel");
    assert!(!asked(&cx, app));
    assert_eq!(columns(&mut cx, app, "cov_locks_look.t"), "id,n");

    // What does not exist is still forecast, and said to be missing.
    look(&mut cx, "DROP TABLE cov_locks_look.never_there");
    app.read_with(&cx, |app, _| {
        let prompt = app.ws.lock_forecast.as_ref().unwrap();
        assert_eq!(prompt.entries.len(), 1);
        assert!(!prompt.facts[0].found);
    });
    click_control(&mut cx, "lock-cancel");
    look(&mut cx, "SELECT 1");
    app.read_with(&cx, |app, _| {
        assert!(app.ws.lock_forecast.as_ref().unwrap().entries.is_empty());
    });
    click_control(&mut cx, "lock-cancel");

    // A lookup that failed is said, and the run is still possible.
    start(&mut cx, app, "ALTER TABLE cov_locks_look.t ADD COLUMN x int");
    question(&mut cx, app);
    app.update(&mut cx, |app, cx| {
        let prompt = app.ws.lock_forecast.as_mut().unwrap();
        prompt.facts.clear();
        let id = prompt.id;
        app.on_lock_facts(id, Err("no answer".into()), cx);
    });
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        let prompt = app.ws.lock_forecast.as_ref().unwrap();
        assert_eq!(prompt.problem.as_deref(), Some("no answer"));
    });
    click_control(&mut cx, "lock-run");
    finished(&mut cx, app);
    assert_eq!(columns(&mut cx, app, "cov_locks_look.t"), "id,n,x");

    // The guided dialogs say it under their SQL.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_ddl_dialog(
            DialogKind::CreateRule,
            "cov_locks_look",
            "t",
            window,
            cx,
        );
        let name = app.ddl_dialog.as_ref().unwrap().name.clone();
        name.update(cx, |input, cx| input.set_value("mine", window, cx));
    });
    cx.run_until_parked();
    draw(&mut cx);
    assert!(cx.debug_bounds("ddl-lock-summary").is_some());
    app.update(&mut cx, |app, cx| app.close_ddl_dialog(cx));
    agree(&mut cx, app, "DROP SCHEMA cov_locks_look CASCADE");
}
