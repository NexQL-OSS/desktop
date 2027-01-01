//! Coverage suite: see the owner list in tests.rs. Uses the helpers in
//! `super` (open_app, draw, wait_until, run_and_wait, ...).
//!
//! The DBA tools, ERD, charts, psql and EXPLAIN views. Most controls carry no
//! test id, so [`sweep`] presses every spot of a view and the test watches
//! what the presses did.

use std::collections::BTreeSet;

#[allow(unused_imports)]
use super::*;

use super::super::ai_chat::ChatItem;
use super::super::backup_view::BackupAction;
use super::super::cron_view::CronLoad;
use super::super::dashboard_view::{PanelData, PanelReply};
use super::super::dba_view::DbaReply;
use super::super::server_log_view::ServerLogReply;
use super::super::sessions_view::SessionKey;
use super::super::toast::ToastAction;
use crate::cron_jobs::{CronJob, CronRun, Probe};
use crate::dashboard::{Kpis, Sample, Scope};
use crate::dba::{BackupFormat, MaintenanceOp};
use crate::server_log::{LogFile, Problem, Tail};

fn pg_url() -> Option<String> {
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

fn connected(cx: &mut TestAppContext, dir: &Path, url: &str) -> (App, VisualTestContext) {
    let config = format!("default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n");
    let (app, mut cx) = open_app(cx, dir, &config, true, store());
    wait_live(&mut cx, &app);
    app.update(&mut cx, |app, _| app.ws.access_mode = AccessMode::Admin);
    (app, cx)
}

/// A fresh database `name` holding what `setup` makes.
fn fresh_db(cx: &mut TestAppContext, url: &str, name: &str, setup: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut vcx) = connected(cx, dir.path(), url);
    for sql in [
        format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
        format!("CREATE DATABASE {name}"),
    ] {
        run_and_wait(&mut vcx, &app, &sql);
        app.read_with(&vcx, |app, _| {
            assert_eq!(app.ws.pane.last_error, None, "{sql}")
        });
    }
    let target = db_url(url, name);
    let dir = tempfile::tempdir().unwrap();
    let (app, mut vcx) = connected(cx, dir.path(), &target);
    run_and_wait(&mut vcx, &app, setup);
    app.read_with(&vcx, |app, _| {
        assert_eq!(app.ws.pane.last_error, None, "{setup}")
    });
    target
}

fn at(x: f32, y: f32) -> gpui_kit::Point<gpui_kit::Pixels> {
    gpui_kit::point(gpui_kit::px(x), gpui_kit::px(y))
}

fn press_at(cx: &mut VisualTestContext, x: f32, y: f32) {
    cx.simulate_click(at(x, y), gpui_kit::Modifiers::none());
}

fn scroll_by(cx: &mut VisualTestContext, x: f32, y: f32, dy: f32) {
    cx.simulate_event(gpui_kit::ScrollEvent {
        position: at(x, y),
        delta: gpui_kit::ScrollDelta::Pixels(at(0., dy)),
        ..Default::default()
    });
}

/// The next row below `y`: the middle of the next box drawn with a background
/// or a border, or a step down where rows have neither.
fn next_row(cx: &mut VisualTestContext, y: f32) -> f32 {
    let boxed = cx.update(|window, _| {
        let scale = window.scale_factor();
        window
            .painted_quads()
            .iter()
            .filter_map(|q| {
                let left = q.bounds.origin.x.0 / scale;
                let top = q.bounds.origin.y.0 / scale;
                let height = q.bounds.size.height.0 / scale;
                let middle = top + height / 2.;
                (left >= 332. && (16. ..=42.).contains(&height) && middle > y).then_some(middle)
            })
            .min_by(f32::total_cmp)
    });
    boxed.map_or(y + 18., |row| row.min(y + 18.))
}

/// Presses along every row of the view between `ys`, from `xs.0` to `xs.1` in
/// steps of `xs.2`, until `after` says stop. `after` sees what each press did
/// and can put the view back (notifying when it does).
fn sweep(
    cx: &mut VisualTestContext,
    app: &App,
    xs: (f32, f32, f32),
    ys: (f32, f32),
    mut after: impl FnMut(&mut NexqlDesktopApp, &mut gpui_kit::Context<NexqlDesktopApp>) -> bool,
) -> bool {
    draw(cx);
    let mut y = ys.0;
    // Rows closer than this are the same row.
    loop {
        y = next_row(cx, y + 9.);
        if y > ys.1 {
            break;
        }
        let mut x = xs.0;
        while x < xs.1 {
            press_at(cx, x, y);
            if app.update(cx, |app, cx| after(app, cx)) {
                draw(cx);
                return true;
            }
            x += xs.2;
        }
    }
    false
}

/// Presses the middle of every chip-sized box of the view, once each. Enough
/// where each control has a background or a border.
fn press_boxes(
    cx: &mut VisualTestContext,
    app: &App,
    mut after: impl FnMut(&mut NexqlDesktopApp, &mut gpui_kit::Context<NexqlDesktopApp>),
) {
    draw(cx);
    let spots = cx.update(|window, _| {
        let scale = window.scale_factor();
        window
            .painted_quads()
            .iter()
            .filter_map(|q| {
                let left = q.bounds.origin.x.0 / scale;
                let top = q.bounds.origin.y.0 / scale;
                let width = q.bounds.size.width.0 / scale;
                let height = q.bounds.size.height.0 / scale;
                (left >= 332.
                    && (80. ..=690.).contains(&top)
                    && (16. ..=42.).contains(&height)
                    && (14. ..=240.).contains(&width))
                .then_some(((top + height / 2.) as i32, (left + width / 2.) as i32))
            })
            .collect::<BTreeSet<_>>()
    });
    for (y, x) in spots {
        press_at(cx, x as f32, y as f32);
        app.update(cx, |app, cx| after(app, cx));
    }
}

/// [`wait_until`] for what a timer drives: the test clock moves too.
fn wait_ticking(
    cx: &mut VisualTestContext,
    app: &App,
    what: &str,
    ready: impl Fn(&NexqlDesktopApp) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !app.read_with(cx, |app, _| ready(app)) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn window_size(cx: &mut VisualTestContext) -> (f32, f32) {
    cx.update(|window, _| {
        let size = window.viewport_size();
        (f32::from(size.width), f32::from(size.height))
    })
}

fn show_dba(cx: &mut VisualTestContext, app: &App, tab: DbaTab) {
    app.update(cx, |app, cx| {
        app.active_rail = RailSection::Dashboard;
        app.open_dba_tab(tab, cx);
    });
    draw(cx);
}

fn keep_on(app: &mut NexqlDesktopApp, tab: DbaTab, cx: &mut gpui_kit::Context<NexqlDesktopApp>) {
    if app.active_rail != RailSection::Dashboard || app.ws.dba.tab != tab {
        app.active_rail = RailSection::Dashboard;
        app.ws.dba.tab = tab;
        cx.notify();
    }
}

fn stay(
    app: &mut NexqlDesktopApp,
    rail: RailSection,
    tab: ResultTab,
    cx: &mut gpui_kit::Context<NexqlDesktopApp>,
) {
    if app.active_rail != rail || app.active_result_tab != tab {
        app.active_rail = rail;
        app.active_result_tab = tab;
        cx.notify();
    }
}

fn some(values: &[&str]) -> Vec<Option<String>> {
    values.iter().map(|v| Some(v.to_string())).collect()
}

fn logged(app: &NexqlDesktopApp, needle: &str) -> bool {
    app.ws.dba.log.iter().any(|l| l.contains(needle))
}

fn clipboard(cx: &mut gpui_kit::Context<NexqlDesktopApp>) -> Option<String> {
    cx.read_from_clipboard().and_then(|c| c.text())
}

// ------------------------------------------------------------ DBA panel

#[gpui_kit::test]
fn every_dba_tab_explains_itself_offline(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    for tab in [
        DbaTab::Dashboard,
        DbaTab::Activity,
        DbaTab::Locks,
        DbaTab::Maintenance,
        DbaTab::Backup,
        DbaTab::Config,
        DbaTab::SchemaDiff,
        DbaTab::ServerLog,
        DbaTab::ScheduledJobs,
        DbaTab::DataSearch,
        DbaTab::DataCompare,
        DbaTab::Transfer,
    ] {
        show_dba(&mut cx, &app, tab);
        app.read_with(&cx, |app, _| assert_eq!(app.ws.dba.tab, tab));
    }
    app.update(&mut cx, |app, cx| {
        // Nothing is read without a connection.
        app.refresh_dashboard();
        app.refresh_sessions();
        app.refresh_vacuum_progress();
        app.refresh_server_log();
        app.refresh_cron_jobs();
        assert!(!app.ws.dba.sessions.in_flight && !app.ws.dba.cron.in_flight);
        assert!(!app.ws.dba.progress_in_flight && !app.ws.dba.server_log.in_flight);
        app.read_on_meta("SELECT 1", DbaReply::Progress);
        app.run_backup_tool(BackupAction::Backup, cx);
        assert_eq!(app.ws.dba.log, ["Not connected.", "Not connected."]);
    });
    draw(&mut cx);

    app.update(&mut cx, |app, _| {
        app.on_dba_reply(DbaReply::Progress(Err("could not read progress".into())));
        assert!(logged(app, "could not read progress"));
        app.on_dba_reply(DbaReply::Signal {
            sql: "SELECT 1".into(),
            result: Ok(()),
        });
        app.on_dba_reply(DbaReply::Signal {
            sql: "SELECT 2".into(),
            result: Err("boom".into()),
        });
        assert!(logged(app, "Done: SELECT 1") && logged(app, "Failed: SELECT 2: boom"));
        // The log keeps its newest lines only.
        for n in 0..250 {
            app.ws.dba.log(format!("line {n}"));
        }
        assert!(app.ws.dba.log.len() <= 200);
        assert_eq!(app.ws.dba.log.last().unwrap(), "line 249");
        app.ws.dba.forget_server();
        assert!(app.ws.dba.progress.is_none() && !app.ws.dba.restore_armed);
    });
    draw(&mut cx);

    // The strip switches tabs.
    let (w, _) = window_size(&mut cx);
    let mut seen = BTreeSet::new();
    show_dba(&mut cx, &app, DbaTab::Dashboard);
    sweep(&mut cx, &app, (340., w, 40.), (30., 110.), |app, cx| {
        seen.insert(format!("{:?}", app.ws.dba.tab));
        keep_on(app, app.ws.dba.tab, cx);
        seen.len() >= 12
    });
    assert!(seen.len() >= 8, "{seen:?}");
}

#[gpui_kit::test]
fn maintenance_builds_runs_and_shows_vacuum_progress(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = connected(cx, dir.path(), &url);
    run_and_wait(
        &mut cx,
        &app,
        "DROP TABLE IF EXISTS zz_cov_tools_maint; CREATE TABLE zz_cov_tools_maint (id int)",
    );
    wait_until(&mut cx, &app, "catalog", |app, _| !app.ws.catalog_loading);
    app.update(&mut cx, |app, _| app.ws.dba.dash.refresh_secs = 0);
    show_dba(&mut cx, &app, DbaTab::Maintenance);
    wait_until(&mut cx, &app, "progress", |app, _| {
        app.ws.dba.progress.is_some()
    });

    // READ cannot run maintenance, and says so.
    app.update(&mut cx, |app, cx| {
        app.ws.access_mode = AccessMode::Read;
        app.run_maintenance(cx);
        assert!(logged(app, "Switch from READ to WRITE to run maintenance."));
        assert_eq!(
            app.toasts.last().unwrap().actions,
            [ToastAction::Switch(AccessMode::Write)]
        );
        app.toasts.clear();
    });
    draw(&mut cx);

    // Without a table there is a reason instead of SQL.
    app.update(&mut cx, |app, cx| {
        app.ws.access_mode = AccessMode::Write;
        app.run_maintenance(cx);
        assert!(app.ws.running.is_none());
    });

    // Every operation and VERBOSE can be picked.
    let (w, h) = window_size(&mut cx);
    let mut ops = BTreeSet::new();
    let mut verbose = false;
    sweep(
        &mut cx,
        &app,
        (340., w * 0.6, 22.),
        (70., h * 0.45),
        |app, cx| {
            keep_on(app, DbaTab::Maintenance, cx);
            ops.insert(app.ws.dba.maint_op.label());
            verbose |= app.ws.dba.maint_verbose;
            ops.len() == 5 && verbose
        },
    );
    assert_eq!(ops.len(), 5, "{ops:?}");
    assert!(verbose);

    app.update_in(&mut cx, |app, window, cx| {
        app.ws.access_mode = AccessMode::Write;
        app.ws.dba.maint_op = MaintenanceOp::Analyze;
        app.ws.dba.maint_verbose = true;
        let input = app.ws.dba.maint_table_input.clone();
        input.update(cx, |input, cx| {
            input.set_value("public.zz_cov_tools_maint", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    });
    draw(&mut cx);
    cx.simulate_keystrokes(&on_platform("ctrl-enter"));
    wait_until(&mut cx, &app, "analyze", |app, _| app.ws.running.is_none());
    app.read_with(&cx, |app, _| {
        assert!(logged(app, "zz_cov_tools_maint"), "{:?}", app.ws.dba.log);
        assert!(logged(app, "ANALYZE"));
        assert_eq!(app.ws.pane.last_error, None);
        assert_eq!(app.active_result_tab, ResultTab::Messages);
    });

    // A running vacuum shows as a row with its share done.
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Dashboard;
        app.on_dba_reply(DbaReply::Progress(Ok(vec![some(&[
            "41",
            "postgres",
            "public.zz_cov_tools_maint",
            "scanning heap",
            "200",
            "50",
            "0",
            "1",
            "12000",
        ])])));
        cx.notify();
    });
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        let rows = app.ws.dba.progress.as_ref().unwrap();
        assert_eq!(rows[0].pid, 41);
        assert!((rows[0].fraction() - 0.25).abs() < 1e-9);
    });

    // The refresh button reads it again (nothing vacuums now).
    let mut reread = false;
    let asked = app.read_with(&cx, |app, _| app.ws.dba.progress_last);
    sweep(
        &mut cx,
        &app,
        (w - 260., w, 14.),
        (250., 360.),
        |app, cx| {
            keep_on(app, DbaTab::Maintenance, cx);
            reread |= app.ws.dba.progress_last != asked;
            reread
        },
    );
    assert!(reread, "no control asked for progress");
    wait_until(&mut cx, &app, "empty progress", |app, _| {
        !app.ws.dba.progress_in_flight && app.ws.dba.progress.as_ref().is_some_and(Vec::is_empty)
    });
    draw(&mut cx);

    // The ticker keeps it current while the tab is open.
    app.update(&mut cx, |app, _| {
        app.ws.dba.progress_last = None;
        app.maintenance_tick(1);
        assert!(app.ws.dba.progress_in_flight);
    });
    wait_until(&mut cx, &app, "tick", |app, _| {
        !app.ws.dba.progress_in_flight
    });
    run_and_wait(&mut cx, &app, "DROP TABLE zz_cov_tools_maint");
}

// ------------------------------------------------------------ dashboard

fn kpi_row(version: &str) -> Vec<Vec<Option<String>>> {
    let mut row = vec![Some("95".to_string()); 25];
    row[0] = Some(version.to_string());
    row[3] = Some("postgres".into());
    vec![row]
}

#[gpui_kit::test]
fn dashboard_reads_draws_and_changes_scope_and_rate(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = connected(cx, dir.path(), &url);
    app.update(&mut cx, |app, _| app.ws.dba.dash.refresh_secs = 0);
    show_dba(&mut cx, &app, DbaTab::Dashboard);
    wait_until(&mut cx, &app, "dashboard", |app, _| {
        app.ws.dba.dash.has_data() && app.ws.dba.dash.panels.len() == crate::dashboard::PANELS.len()
    });
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert!(app.ws.dba.dash.error.is_none());
        assert!(app.ws.dba.dash.updated.is_some());
    });

    // Each panel state has its own look: rows, empty, missing, failed.
    app.update(&mut cx, |app, cx| {
        let states = [
            PanelData::Rows(vec![
                some(&["public.a", "8 kB", "0 bytes", "1"]),
                some(&["public.b", "8 kB", "0 bytes", "2"]),
            ]),
            PanelData::Rows(Vec::new()),
            PanelData::Unavailable("Install the extension."),
            PanelData::Error("permission denied".into()),
        ];
        app.on_dashboard_panels(
            crate::dashboard::PANELS
                .iter()
                .enumerate()
                .map(|(i, panel)| PanelReply {
                    key: panel.key,
                    data: states[i % states.len()].clone(),
                })
                .collect(),
        );
        // A failed read keeps the old numbers and says why.
        app.on_dba_reply(DbaReply::Pulse {
            scope: Scope::Database,
            sample: Err("sample failed".into()),
            kpis: Box::new(Err("headline failed".into())),
        });
        assert_eq!(
            app.ws.dba.dash.error.as_deref(),
            Some("sample failed; headline failed")
        );
        cx.notify();
    });
    draw(&mut cx);

    app.update(&mut cx, |app, cx| {
        // A sample taken before a scope change is dropped.
        let before = app.ws.dba.dash.history.len();
        let row = |at: &str| {
            let mut row = vec![Some("1".to_string()); 15];
            row[0] = Some(at.into());
            Sample::parse(&[row]).unwrap()
        };
        app.on_dashboard_pulse(
            Scope::Server,
            Ok(row("5")),
            Box::new(Kpis::parse(&kpi_row("17.2"))),
        );
        assert_eq!(app.ws.dba.dash.history.len(), before);
        for at in ["1000000000", "1000000002", "1000000004"] {
            app.on_dashboard_pulse(
                Scope::Database,
                Ok(row(at)),
                Box::new(Kpis::parse(&kpi_row("17.2"))),
            );
        }
        assert!(app.ws.dba.dash.error.is_none());
        cx.notify();
    });
    draw(&mut cx);

    let (w, _) = window_size(&mut cx);
    let mut rates = BTreeSet::new();
    let mut scopes = BTreeSet::new();
    sweep(
        &mut cx,
        &app,
        (340., w * 0.75, 14.),
        (80., 180.),
        |app, cx| {
            keep_on(app, DbaTab::Dashboard, cx);
            rates.insert(app.ws.dba.dash.refresh_secs);
            scopes.insert(app.ws.dba.dash.scope.label());
            rates.len() == 6 && scopes.len() == 2
        },
    );
    assert_eq!(
        rates.into_iter().collect::<Vec<_>>(),
        [0, 1, 2, 5, 10, 30],
        "every refresh rate has a button"
    );
    assert_eq!(scopes.len(), 2);

    // The once-a-second ticker reads while the tab is on screen.
    app.update(&mut cx, |app, _| {
        app.ws.dba.dash.refresh_secs = 1;
        app.ws.dba.dash.updated = None;
    });
    wait_ticking(&mut cx, &app, "a ticked refresh", |app| {
        app.ws.dba.dash.updated.is_some()
    });
    app.update(&mut cx, |app, _| {
        app.ws.dba.dash.forget_server();
        assert_eq!(app.ws.dba.dash.refresh_secs, 1, "the choice is kept");
        assert!(!app.ws.dba.dash.has_data());
    });
    draw(&mut cx);
}

// ------------------------------------------------------------ sessions

fn session(pid: &str, state: &str, blocked_by: &str, query: &str) -> Vec<Option<String>> {
    let mut row = some(&[
        pid, "cov_user", "cov_app", "10.0.0.1", state, "Lock", "relation", "95.5", "400",
        blocked_by, "", query,
    ]);
    if !blocked_by.is_empty() {
        row[10] = Some("RowExclusiveLock on orders".into());
    }
    row
}

fn session_rows() -> Vec<Vec<Option<String>>> {
    let long = format!("SELECT '{}'", "x".repeat(4100));
    vec![
        session("101", "active", "", "UPDATE orders SET total = 1"),
        session("102", "active", "101", "DELETE FROM orders WHERE id = 2"),
        session("103", "idle", "", "SELECT 3"),
        session("104", "idle in transaction", "", &long),
        session("105", "idle in transaction (aborted)", "102", ""),
    ]
}

fn inject_sessions(app: &mut NexqlDesktopApp, cx: &mut gpui_kit::Context<NexqlDesktopApp>) {
    app.on_sessions_reply(false, Ok(session_rows()));
    app.on_sessions_reply(true, Ok(session_rows()));
    cx.notify();
}

#[gpui_kit::test]
fn session_tables_select_open_and_signal_from_keys_and_rows(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = connected(cx, dir.path(), &url);
    app.update(&mut cx, |app, _| app.ws.dba.dash.refresh_secs = 0);

    for tab in [DbaTab::Activity, DbaTab::Locks] {
        show_dba(&mut cx, &app, tab);
        wait_until(&mut cx, &app, "sessions", |app, _| {
            !app.ws.dba.sessions.in_flight && app.ws.dba.sessions.updated.is_some()
        });
        draw(&mut cx);
    }
    app.update(&mut cx, |app, cx| {
        app.ws.dba.sessions.locks.clear();
        app.ws.dba.sessions.activity.clear();
        app.ws.dba.sessions.hide_idle = true;
        app.ws.dba.tab = DbaTab::Activity;
        cx.notify();
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.ws.dba.sessions.hide_idle = false;
        app.ws.dba.sessions.error = Some("server went away".into());
        app.ws.dba.sessions.updated = None;
        cx.notify();
    });
    draw(&mut cx);

    app.update_in(&mut cx, |app, window, cx| {
        inject_sessions(app, cx);
        assert!(app.ws.dba.sessions.error.is_none());
        app.on_sessions_reply(false, Err("nope".into()));
        assert_eq!(app.ws.dba.sessions.error.as_deref(), Some("nope"));

        let shown: Vec<i32> = app.shown_sessions().iter().map(|(_, s)| s.pid).collect();
        assert_eq!(shown, [101, 102, 103, 104, 105]);
        // Keys with nothing selected have nothing to act on.
        for key in [
            SessionKey::Toggle,
            SessionKey::Close,
            SessionKey::Copy,
            SessionKey::OpenInEditor,
            SessionKey::Cancel,
        ] {
            assert!(!app.session_key(key, window, cx), "{key:?}");
        }
        assert!(app.session_key(SessionKey::Up, window, cx));
        assert_eq!(app.ws.dba.sessions.selected, Some(105));
        app.ws.dba.sessions.selected = None;
        app.session_key(SessionKey::Down, window, cx);
        app.session_key(SessionKey::Down, window, cx);
        assert_eq!(app.ws.dba.sessions.selected, Some(102));
        app.session_key(SessionKey::Toggle, window, cx);
        assert_eq!(app.ws.dba.sessions.expanded, Some(102));
        app.session_key(SessionKey::Up, window, cx);
        assert_eq!(app.ws.dba.sessions.expanded, Some(101), "it follows");
        app.session_key(SessionKey::Copy, window, cx);
        assert_eq!(
            clipboard(cx).as_deref(),
            Some("UPDATE orders SET total = 1")
        );
        app.session_key(SessionKey::Close, window, cx);
        assert_eq!(app.ws.dba.sessions.expanded, None);
        app.session_key(SessionKey::Close, window, cx);
        assert_eq!(app.ws.dba.sessions.selected, None);
        app.session_key(SessionKey::HideIdle, window, cx);
        assert_eq!(app.shown_sessions().len(), 4, "the idle one is hidden");
        app.session_key(SessionKey::HideIdle, window, cx);
        app.session_key(SessionKey::Refresh, window, cx);
        assert!(app.ws.dba.sessions.in_flight);
    });
    wait_until(&mut cx, &app, "refresh", |app, _| {
        !app.ws.dba.sessions.in_flight
    });

    // Modes decide what may be signalled.
    app.update_in(&mut cx, |app, window, cx| {
        inject_sessions(app, cx);
        app.ws.dba.sessions.selected = Some(101);
        app.ws.access_mode = AccessMode::Read;
        app.session_key(SessionKey::Cancel, window, cx);
        assert!(logged(app, "This needs WRITE or ADMIN mode."));
        app.ws.access_mode = AccessMode::Write;
        app.session_key(SessionKey::Terminate, window, cx);
        assert!(logged(app, "This needs ADMIN mode."));
        app.toasts.clear();

        // The first terminate only arms; Esc disarms.
        app.ws.access_mode = AccessMode::Admin;
        app.signal_pid(999_999, true, cx);
        assert_eq!(app.ws.dba.sessions.terminate_armed, Some(999_999));
        assert!(logged(app, "Press again to disconnect process 999999."));
        app.session_key(SessionKey::Close, window, cx);
        assert_eq!(app.ws.dba.sessions.terminate_armed, None);
        app.signal_pid(999_999, true, cx);
        app.signal_pid(999_999, true, cx);
    });
    wait_until(&mut cx, &app, "terminate", |app, _| {
        logged(app, "pg_terminate_backend")
    });
    app.read_with(&cx, |app, _| {
        let audit = app.env.state_store.list_audit(5).unwrap();
        assert!(
            audit
                .iter()
                .any(|a| a.sql_text.contains("pg_terminate_backend")),
            "{audit:?}"
        );
    });

    // The right-click menu's entries.
    app.update_in(&mut cx, |app, window, cx| {
        use super::super::object_menu::SessionCommand;
        inject_sessions(app, cx);
        app.run_session_command(102, SessionCommand::CopyQuery, window, cx);
        assert_eq!(
            clipboard(cx).as_deref(),
            Some("DELETE FROM orders WHERE id = 2")
        );
        app.run_session_command(102, SessionCommand::GoToBlocker, window, cx);
        assert_eq!(app.ws.dba.sessions.selected, Some(101));
        app.run_session_command(105, SessionCommand::OpenQuery, window, cx);
        assert!(logged(app, "Process 105 has no query."));
        app.run_session_command(104, SessionCommand::OpenQuery, window, cx);
        assert!(app.tabs.last().unwrap().sql.starts_with("-- Cut at 4000"));
        app.run_session_command(101, SessionCommand::Cancel, window, cx);
    });
    wait_until(&mut cx, &app, "cancel", |app, _| {
        logged(app, "pg_cancel_backend(101)") && !app.ws.dba.sessions.in_flight
    });

    // Press every control of both tables. A read stays "in flight" from here,
    // so no press starts one and the live server cannot replace the rows.
    let (w, _h) = window_size(&mut cx);
    for (tab, mode) in [
        (DbaTab::Activity, AccessMode::Admin),
        (DbaTab::Locks, AccessMode::Admin),
        (DbaTab::Activity, AccessMode::Write),
    ] {
        app.update(&mut cx, |app, cx| {
            keep_on(app, tab, cx);
            app.ws.access_mode = mode;
            app.ws.dba.sessions.selected = None;
            app.ws.dba.sessions.expanded = None;
            inject_sessions(app, cx);
            app.ws.dba.sessions.in_flight = true;
        });
        let mut opened = BTreeSet::new();
        for xs in [(360., 660., 40.), (w - 110., w - 10., 14.)] {
            sweep(&mut cx, &app, xs, (80., 450.), |app, cx| {
                opened.extend(app.ws.dba.sessions.expanded);
                app.ws.dba.sessions.hide_idle = false;
                keep_on(app, tab, cx);
                app.ws.access_mode = mode;
                app.toasts.clear();
                inject_sessions(app, cx);
                app.ws.dba.sessions.in_flight = true;
                false
            });
        }
        assert!(!opened.is_empty(), "{tab:?} {mode:?}: no row opened");
    }

    // Keys reach the table once it has the focus.
    show_dba(&mut cx, &app, DbaTab::Activity);
    app.update_in(&mut cx, |app, window, cx| {
        app.ws.dba.sessions.selected = None;
        app.ws.dba.sessions.expanded = None;
        app.ws.dba.sessions_focus.focus(window, cx);
        inject_sessions(app, cx);
        app.ws.dba.sessions.in_flight = true;
    });
    draw(&mut cx);
    cx.simulate_keystrokes("j enter");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.dba.sessions.selected, Some(101));
        assert_eq!(app.ws.dba.sessions.expanded, Some(101));
    });
    app.update(&mut cx, |app, _| {
        app.ws.dba.sessions.last_read = None;
        app.ws.dba.sessions.in_flight = false;
        app.sessions_tick(1);
        assert!(app.ws.dba.sessions.in_flight);
        app.ws.dba.sessions.forget_server();
        assert!(app.ws.dba.sessions.activity.is_empty());
    });
}

// ------------------------------------------------------------ server log

const LOG: &str = "\
2026-12-01 10:00:00.000 UTC [11] postgres@shop LOG:  connection authorized\n\
2026-12-01 10:00:01.000 UTC [12] WARNING:  there is no transaction in progress\n\
2026-12-01 10:00:02.000 UTC [13] app@shop ERROR:  relation \"nope\" does not exist\n\
2026-12-01 10:00:02.000 UTC [13] app@shop STATEMENT:  SELECT * FROM nope\n\
2026-12-01 10:00:03.000 UTC [14] FATAL:  terminating connection\n\
2026-12-01 10:00:04.000 UTC [15] DEBUG1:  checkpoint record\n";

fn loaded_log(request: u64) -> ServerLogReply {
    let file = LogFile {
        name: "postgresql.log".into(),
        size: LOG.len() as i64,
        modified: "2026-12-01 10:00:04".into(),
    };
    let mut tail = Tail::new("log/postgresql.log", file.size, file.size);
    tail.next = 0;
    tail.cut = false;
    tail.push(LOG.as_bytes());
    let entries = tail.entries();
    let older = LogFile {
        name: "postgresql.1.log".into(),
        size: 10,
        modified: "2026-11-30 10:00:00".into(),
    };
    ServerLogReply::Loaded {
        request,
        files: vec![file.clone(), older],
        chosen: Some(file),
        tail,
        entries,
    }
}

fn inject_log(app: &mut NexqlDesktopApp, cx: &mut gpui_kit::Context<NexqlDesktopApp>) {
    app.ws.dba.server_log.request += 1;
    let request = app.ws.dba.server_log.request;
    app.on_server_log(loaded_log(request));
    cx.notify();
}

#[gpui_kit::test]
fn server_log_explains_what_is_missing_and_shows_entries(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = connected(cx, dir.path(), &url);
    app.update(&mut cx, |app, _| app.ws.dba.dash.refresh_secs = 0);
    show_dba(&mut cx, &app, DbaTab::ServerLog);
    wait_until(&mut cx, &app, "the log probe", |app, _| {
        app.ws.dba.server_log.loaded && !app.ws.dba.server_log.in_flight
    });
    draw(&mut cx);
    let (w, _h) = window_size(&mut cx);

    // The problem card offers the fix as a script.
    app.update(&mut cx, |app, cx| {
        let request = app.ws.dba.server_log.request;
        app.ws.dba.server_log.follow = true;
        app.on_server_log(ServerLogReply::Problem {
            request,
            problem: Problem {
                title: "The logging collector is off".into(),
                help: "Turn it on.".into(),
                sql: Some("ALTER SYSTEM SET logging_collector = on;\n".into()),
            },
        });
        assert!(!app.ws.dba.server_log.follow, "a problem stops following");
        app.ws.dba.server_log.in_flight = true;
        cx.notify();
    });
    let opened = sweep(
        &mut cx,
        &app,
        (340., w * 0.6, 30.),
        (90., 500.),
        |app, cx| {
            let opened = app.tabs.iter().any(|t| t.title == "server_log_setup.sql");
            if !opened {
                keep_on(app, DbaTab::ServerLog, cx);
            }
            opened
        },
    );
    assert!(opened, "the script did not open");
    app.read_with(&cx, |app, _| {
        assert!(app.tabs.last().unwrap().sql.contains("logging_collector"));
    });

    // Loading, no files, then entries.
    app.update(&mut cx, |app, _| app.ws.dba.server_log.in_flight = false);
    show_dba(&mut cx, &app, DbaTab::ServerLog);
    wait_until(&mut cx, &app, "probe", |app, _| {
        !app.ws.dba.server_log.in_flight
    });
    app.update(&mut cx, |app, cx| {
        app.ws.dba.server_log.problem = None;
        app.ws.dba.server_log.loaded = false;
        cx.notify();
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        // An answer to an older request is ignored.
        app.on_server_log(loaded_log(app.ws.dba.server_log.request + 7));
        assert!(app.ws.dba.server_log.entries.is_empty());
        let request = app.ws.dba.server_log.request;
        app.on_server_log(ServerLogReply::Loaded {
            request,
            files: Vec::new(),
            chosen: None,
            tail: Tail::default(),
            entries: Vec::new(),
        });
        cx.notify();
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.ws.dba.server_log.expanded = Some(500);
        inject_log(app, cx);
        assert_eq!(app.ws.dba.server_log.expanded, None);
        let entries = &app.ws.dba.server_log.entries;
        assert_eq!(entries.len(), 5, "{entries:?}");
        assert!(entries.iter().any(|e| e.severity == "ERROR"));
    });
    draw(&mut cx);

    // Rows open, copy, and every control can be pressed. A read stays "in
    // flight" meanwhile, so no press starts one against the live server.
    app.update(&mut cx, |app, _| app.ws.dba.server_log.in_flight = true);
    let mut opened = BTreeSet::new();
    let mut copied = None;
    let mut followed = false;
    let mut wanted = BTreeSet::new();
    for (xs, ys) in [
        ((340., w, 26.), (80., 150.)),
        ((350., 510., 40.), (170., 560.)),
    ] {
        sweep(&mut cx, &app, xs, ys, |app, cx| {
            keep_on(app, DbaTab::ServerLog, cx);
            opened.extend(app.ws.dba.server_log.expanded);
            followed |= app.ws.dba.server_log.follow;
            wanted.extend(app.ws.dba.server_log.wanted_file.clone());
            if let Some(text) = clipboard(cx) {
                copied = Some(text);
            }
            app.ws.dba.server_log.follow = false;
            app.toasts.clear();
            // Choosing a file empties the list; put the entries back.
            let log = &app.ws.dba.server_log;
            if log.entries.is_empty() || log.problem.is_some() {
                inject_log(app, cx);
            }
            app.ws.dba.server_log.in_flight = true;
            false
        });
        // Back to every severity: the "All" filter.
        press_at(&mut cx, 670., 105.);
        draw(&mut cx);
    }
    for entry in opened.clone() {
        if copied.is_some() {
            break;
        }
        app.update(&mut cx, |app, cx| {
            app.ws.dba.server_log.problem = None;
            inject_log(app, cx);
            app.ws.dba.server_log.in_flight = true;
            app.ws.dba.server_log.expanded = Some(entry);
        });
        sweep(&mut cx, &app, (345., 500., 24.), (170., 700.), |app, cx| {
            keep_on(app, DbaTab::ServerLog, cx);
            if let Some(text) = clipboard(cx) {
                copied = Some(text);
            }
            if app.ws.dba.server_log.expanded != Some(entry) {
                app.ws.dba.server_log.expanded = Some(entry);
                cx.notify();
            }
            copied.is_some()
        });
    }
    assert!(opened.len() >= 2, "rows open: {opened:?}");
    assert!(followed, "follow was never pressed");
    assert_eq!(wanted.len(), 2, "both file buttons: {wanted:?}");
    let copied = copied.expect("Copy entry put something on the clipboard");
    assert!(copied.contains("2026-12-01"), "{copied}");

    // The filter text narrows the entries, down to none.
    app.update_in(&mut cx, |app, window, cx| {
        let search = app.ws.dba.server_log.search.clone();
        search.update(cx, |input, cx| input.focus(window, cx));
    });
    draw(&mut cx);
    cx.simulate_input("zzz-nothing");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.dba.server_log.needle, "zzz-nothing");
    });
    draw(&mut cx);

    // Follow reads again every couple of seconds, only while on screen.
    app.update(&mut cx, |app, _| {
        app.ws.dba.server_log.follow = true;
        app.ws.dba.server_log.last_read = None;
        app.ws.dba.server_log.in_flight = false;
        app.active_rail = RailSection::Sql;
        app.server_log_tick();
        assert!(!app.ws.dba.server_log.in_flight);
        app.active_rail = RailSection::Dashboard;
        app.ws.dba.tab = DbaTab::ServerLog;
        app.server_log_tick();
        assert!(app.ws.dba.server_log.in_flight);
        app.ws.dba.server_log.forget_server();
        assert!(app.ws.dba.server_log.entries.is_empty());
        assert!(!app.ws.dba.server_log.follow);
    });
}

// ------------------------------------------------------------ cron

fn jobs() -> Vec<CronJob> {
    let run = |status: &str, seconds: Option<f64>| CronRun {
        status: status.into(),
        started: "2026-12-01 03:00:00".into(),
        seconds,
        message: format!("{status} message"),
    };
    let job = |id: i64, name: &str, active: bool, runs: Vec<CronRun>| CronJob {
        id,
        name: name.into(),
        schedule: "0 3 * * *".into(),
        command: "VACUUM".into(),
        database: "zz_cov_tools_cron".into(),
        username: "postgres".into(),
        active,
        runs,
    };
    vec![
        job(
            1,
            "nightly",
            true,
            vec![
                run("succeeded", Some(1.5)),
                run("failed", None),
                run("running", Some(-1.0)),
                run("other", Some(75.0)),
            ],
        ),
        job(2, "", false, vec![run("failed", Some(2.0))]),
        job(3, "idle-one", true, Vec::new()),
    ]
}

fn cron_load(request: u64, installed: bool) -> CronLoad {
    CronLoad {
        request,
        probe: Probe {
            installed,
            database: "zz_cov_tools_cron".into(),
            has_runs: true,
            ..Probe::default()
        },
        jobs: if installed { jobs() } else { Vec::new() },
        agent_jobs: Vec::new(),
        runs_error: None,
        error: None,
    }
}

fn inject_cron(app: &mut NexqlDesktopApp, cx: &mut gpui_kit::Context<NexqlDesktopApp>) {
    app.ws.dba.cron.request += 1;
    let request = app.ws.dba.cron.request;
    app.on_cron_jobs(cron_load(request, true));
    cx.notify();
}

#[gpui_kit::test]
fn scheduled_jobs_preview_their_sql_and_run_it_only_outside_read(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    // Stand-ins for pg_cron's functions and pgAgent's tables: neither
    // extension is installed here.
    let target = fresh_db(
        cx,
        &url,
        "zz_cov_tools_cron",
        "CREATE SCHEMA cron; \
         CREATE FUNCTION cron.schedule(text, text, text) RETURNS bigint LANGUAGE sql AS 'SELECT 9::bigint'; \
         CREATE FUNCTION cron.schedule(text, text) RETURNS bigint LANGUAGE sql AS 'SELECT 9::bigint'; \
         CREATE FUNCTION cron.alter_job(job_id bigint, schedule text DEFAULT NULL, command text DEFAULT NULL, \
             database text DEFAULT NULL, username text DEFAULT NULL, active boolean DEFAULT NULL) \
             RETURNS void LANGUAGE sql AS 'SELECT'; \
         CREATE FUNCTION cron.unschedule(bigint) RETURNS boolean LANGUAGE sql AS 'SELECT true'; \
         CREATE SCHEMA pgagent; \
         CREATE TABLE pgagent.pga_job (jobid int, jobname text, jobenabled boolean, \
             jobnextrun timestamptz, joblastrun timestamptz, jobdesc text); \
         CREATE TABLE pgagent.pga_joblog (jlgid serial, jlgjobid int, jlgstatus char, jlgstart timestamptz); \
         INSERT INTO pgagent.pga_job VALUES \
             (1, 'agent-ok', true, now(), now(), 'first'), \
             (2, 'agent-bad', false, NULL, now(), 'second'), \
             (3, 'agent-run', true, now(), NULL, 'third'), \
             (4, 'agent-new', true, NULL, NULL, ''); \
         INSERT INTO pgagent.pga_joblog (jlgjobid, jlgstatus, jlgstart) VALUES \
             (1, 's', now()), (2, 'f', now()), (3, 'r', now())",
    );
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = connected(cx, dir.path(), &target);
    app.update(&mut cx, |app, _| app.ws.dba.dash.refresh_secs = 0);
    show_dba(&mut cx, &app, DbaTab::ScheduledJobs);
    wait_until(&mut cx, &app, "jobs", |app, _| {
        app.ws.dba.cron.loaded && !app.ws.dba.cron.in_flight
    });
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        let cron = &app.ws.dba.cron;
        assert_eq!(cron.error, None);
        assert!(!cron.probe.installed && cron.probe.pgagent);
        assert_eq!(cron.agent_jobs.len(), 4);
        assert!(
            cron.agent_jobs
                .iter()
                .any(|j| j.name == "agent-bad" && !j.enabled)
        );
    });

    // Without pg_cron or pgAgent the tab says how to get them.
    let (w, _h) = window_size(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.ws.dba.cron.request += 1;
        let mut load = cron_load(app.ws.dba.cron.request, false);
        load.probe.available = true;
        load.probe.home = Some("zz_cov_tools_cron".into());
        app.on_cron_jobs(load);
        cx.notify();
    });
    let opened = sweep(
        &mut cx,
        &app,
        (340., w * 0.6, 30.),
        (90., 500.),
        |app, cx| {
            let opened = app.tabs.iter().any(|t| t.title == "pg_cron_setup.sql");
            if !opened {
                keep_on(app, DbaTab::ScheduledJobs, cx);
            }
            opened
        },
    );
    assert!(opened, "the setup script did not open");
    app.read_with(&cx, |app, _| {
        let sql = &app.tabs.last().unwrap().sql;
        assert!(sql.contains("pg_cron"), "{sql}");
    });

    // Errors and stale answers.
    show_dba(&mut cx, &app, DbaTab::ScheduledJobs);
    wait_until(&mut cx, &app, "jobs", |app, _| !app.ws.dba.cron.in_flight);
    app.update(&mut cx, |app, cx| {
        app.on_cron_jobs(cron_load(app.ws.dba.cron.request + 5, true));
        assert!(app.ws.dba.cron.jobs.is_empty(), "a stale answer is ignored");
        app.ws.dba.cron.request += 1;
        let mut load = cron_load(app.ws.dba.cron.request, true);
        load.jobs.clear();
        load.error = Some("cron said no".into());
        load.runs_error = Some("no runs".into());
        app.ws.dba.cron.expanded = Some(77);
        app.on_cron_jobs(load);
        assert_eq!(app.ws.dba.cron.expanded, None, "that job is gone");
        cx.notify();
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.ws.dba.cron.loaded = false;
        cx.notify();
    });
    draw(&mut cx);

    // A row's buttons sit at its right end; each press starts from a fresh
    // table, then presses through the card it opened (above the table).
    let rows = [168., 203., 238.];
    let reset = |app: &mut NexqlDesktopApp, cx: &mut gpui_kit::Context<NexqlDesktopApp>| {
        app.ws.dba.cron.forget_server();
        app.toasts.clear();
        inject_cron(app, cx);
    };
    let buttons: Vec<f32> = (0..9).map(|i| w - 225. + i as f32 * 22.).collect();

    // READ: the preview shows, running it is refused.
    app.update(&mut cx, |app, _cx| {
        app.ws.access_mode = AccessMode::Read;
        app.ws.dba.log.clear();
    });
    let mut refused = false;
    for x in &buttons {
        app.update(&mut cx, |app, cx| reset(app, cx));
        draw(&mut cx);
        press_at(&mut cx, *x, rows[1]);
        refused = sweep(&mut cx, &app, (340., 640., 30.), (125., 330.), |app, _| {
            logged(app, "Switch from READ to WRITE to change scheduled jobs.")
        });
        if refused {
            break;
        }
    }
    assert!(refused, "no Run button was reached");
    app.update(&mut cx, |app, _| {
        assert_eq!(
            app.toasts.last().unwrap().actions,
            [ToastAction::Switch(AccessMode::Write)]
        );
        app.ws.access_mode = AccessMode::Write;
    });

    // WRITE: every button of a row, and New job, with what each one runs.
    let mut expanded = BTreeSet::new();
    let mut schedules = BTreeSet::new();
    let mut scripts = BTreeSet::new();
    // `None` presses New job instead of a row's button.
    let presses = buttons.iter().map(|x| Some(*x)).chain([None]);
    for (n, button) in presses.enumerate() {
        app.update(&mut cx, |app, cx| reset(app, cx));
        draw(&mut cx);
        match button {
            Some(x) => press_at(&mut cx, x, rows[n % rows.len()]),
            None => press_at(&mut cx, 586., 105.),
        }
        draw(&mut cx);
        app.update_in(&mut cx, |app, window, cx| {
            expanded.extend(app.ws.dba.cron.expanded);
            schedules.insert(app.ws.dba.cron.schedule_input.read(cx).value().to_string());
            // Something new to run, so a form has a preview.
            let command = app.ws.dba.cron.command_input.clone();
            command.update(cx, |i, cx| i.set_value("SELECT 1", window, cx));
            cx.notify();
        });
        let tabs = app.read_with(&cx, |app, _| app.tabs.len());
        // "Open in editor" first (it keeps the card), then everything.
        for xs in [(475., 605., 30.), (360., 440., 30.)] {
            sweep(&mut cx, &app, xs, (125., 420.), |app, cx| {
                if app.tabs.len() > tabs {
                    scripts.insert(app.tabs.last().unwrap().sql.clone());
                }
                keep_on(app, DbaTab::ScheduledJobs, cx);
                app.ws.access_mode = AccessMode::Write;
                false
            });
        }
    }
    // A press on a row itself opens it.
    app.update(&mut cx, |app, cx| reset(app, cx));
    draw(&mut cx);
    press_at(&mut cx, 700., rows[0]);
    draw(&mut cx);
    app.read_with(&cx, |app, _| expanded.extend(app.ws.dba.cron.expanded));
    wait_until(&mut cx, &app, "signals", |app, _| {
        !app.ws.dba.cron.in_flight
    });
    let audit: Vec<String> = app.read_with(&cx, |app, _| {
        app.env
            .state_store
            .list_audit(500)
            .unwrap()
            .into_iter()
            .map(|a| a.sql_text)
            .collect()
    });
    assert!(!expanded.is_empty(), "a job row opens");
    assert!(schedules.contains("0 3 * * *"), "{schedules:?}");
    for statement in ["cron.alter_job", "cron.unschedule", "cron.schedule"] {
        assert!(
            audit.iter().any(|s| s.contains(statement)),
            "{statement}: {audit:?}\n{scripts:?}"
        );
    }
    assert!(
        scripts.iter().any(|s| s.contains("cron.")),
        "Open in editor: {scripts:?}"
    );
}

// ------------------------------------------------------------ ERD

/// The diagram's table headers on screen: left, bottom edge and width.
fn card_headers(cx: &mut VisualTestContext) -> Vec<(f32, f32, f32)> {
    let mut found = cx.update(|window, _| {
        let scale = window.scale_factor();
        window
            .painted_quads()
            .iter()
            .filter_map(|q| {
                let left = q.bounds.origin.x.0 / scale;
                let top = q.bounds.origin.y.0 / scale;
                let width = q.bounds.size.width.0 / scale;
                let height = q.bounds.size.height.0 / scale;
                (left > 332.
                    && top > 80.
                    && (24. ..=40.).contains(&height)
                    && (170. ..=330.).contains(&width))
                .then_some((left, top + height, width))
            })
            .collect::<Vec<_>>()
    });
    found.sort_by(|a, b| a.partial_cmp(b).unwrap());
    found.dedup();
    found
}

#[gpui_kit::test]
fn erd_selects_links_drags_and_exports(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let wide: Vec<String> = (0..14).map(|n| format!("c{n} int")).collect();
    let target = fresh_db(
        cx,
        &url,
        "zz_cov_tools_erd",
        &format!(
            "CREATE TABLE customers (id int PRIMARY KEY, name text); \
             CREATE TABLE orders (id int PRIMARY KEY, customer_id int REFERENCES customers(id)); \
             CREATE TABLE wide ({}); \
             CREATE VIEW order_view AS SELECT * FROM orders; \
             CREATE SCHEMA other; CREATE TABLE other.thing (id int)",
            wide.join(", ")
        ),
    );
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = connected(cx, dir.path(), &target);
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Erd;
        cx.notify();
    });
    wait_until(&mut cx, &app, "schema", |app, _| {
        let index = app.ws.schema_index.borrow();
        !index.columns.is_empty() && !index.foreign_keys.is_empty()
    });
    draw(&mut cx);
    let (w, h) = window_size(&mut cx);
    let answer_picker = |cx: &mut VisualTestContext, path: Option<std::path::PathBuf>| {
        let mut asked = 0;
        while cx.did_prompt_for_new_path() {
            let path = path.clone();
            cx.simulate_new_path_selection(move |_| path.clone());
            cx.run_until_parked();
            asked += 1;
        }
        asked
    };

    // Export: each header button that offers a file writes the diagram.
    let out = dir.path().join("picked.svg");
    let mut x = w * 0.4;
    let mut exports = BTreeSet::new();
    while x < w && exports.len() < 2 {
        for y in [52., 64., 76., 88.] {
            press_at(&mut cx, x, y);
            if cx.did_prompt_for_new_path() {
                answer_picker(&mut cx, Some(out.clone()));
                exports.insert(std::fs::read_to_string(&out).unwrap());
            }
        }
        app.update(&mut cx, |app, _| {
            app.active_rail = RailSection::Erd;
            app.ws.erd_link_mode = false;
            app.ddl_dialog = None;
        });
        x += 14.;
    }
    assert_eq!(exports.len(), 2, "themed and print colours differ");
    assert!(
        exports
            .iter()
            .all(|s| s.contains("<svg") && s.contains("customers"))
    );

    // Schema filter, selection, and the selected card's buttons.
    let mut schemas = BTreeSet::new();
    let mut selected = BTreeSet::new();
    let mut dialog = false;
    let mut link_mode = false;
    let mut preview = false;
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Erd;
        app.ws.erd_schema = None;
        app.ws.erd_selected = None;
        cx.notify();
    });
    sweep(
        &mut cx,
        &app,
        (340., w * 0.8, 40.),
        (40., h * 0.8),
        |app, _cx| {
            schemas.insert(app.ws.erd_schema.clone());
            selected.extend(app.ws.erd_selected.clone());
            dialog |= app.ddl_dialog.is_some();
            app.ddl_dialog = None;
            link_mode |= app.ws.erd_link_mode;
            preview |= app.tabs.iter().any(|t| t.sql.contains("LIMIT 100"));
            app.active_rail = RailSection::Erd;
            app.ws.erd_link_mode = false;
            app.ws.erd_link_from = None;
            false
        },
    );
    for card in ["public.customers", "public.orders", "public.wide"] {
        let select = |app: &mut NexqlDesktopApp, cx: &mut gpui_kit::Context<NexqlDesktopApp>| {
            app.active_rail = RailSection::Erd;
            app.ws.erd_selected = Some(card.into());
            cx.notify();
        };
        app.update(&mut cx, |app, cx| {
            app.ws.erd_schema = Some("public".into());
            select(app, cx);
        });
        sweep(
            &mut cx,
            &app,
            (340., w * 0.8, 60.),
            (100., h * 0.8),
            |app, cx| {
                dialog |= app.ddl_dialog.take().is_some();
                preview |= app.tabs.iter().any(|t| t.sql.contains("LIMIT 100"));
                if !preview {
                    select(app, cx);
                }
                preview
            },
        );
        if preview {
            break;
        }
    }
    answer_picker(&mut cx, None);
    assert!(dialog, "New table / Edit table opens a dialog");
    assert!(selected.len() >= 2, "{selected:?}");
    assert!(schemas.len() >= 2, "{schemas:?}");
    assert!(preview, "Preview 100 rows opens a query");
    let _ = link_mode;
    wait_until(&mut cx, &app, "the preview", |app, _| {
        app.ws.running.is_none()
    });

    // Link mode: a column of one table, then one of another, asks for the
    // foreign key.
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Erd;
        app.ws.erd_schema = Some("public".into());
        app.ws.erd_selected = None;
        app.ws.erd_link_mode = true;
        cx.notify();
    });
    draw(&mut cx);
    // A table's columns are listed under its header.
    let cards = card_headers(&mut cx);
    assert!(cards.len() >= 2, "{cards:?}");
    let mut first = None;
    let mut linked = false;
    'link: for (left, bottom, width) in &cards {
        for (to_left, to_bottom, to_width) in &cards {
            if left == to_left && bottom == to_bottom {
                continue;
            }
            for row in [14., 32.] {
                press_at(&mut cx, left + width / 2., bottom + row);
                let from = app.read_with(&cx, |app, _| app.ws.erd_link_from.clone());
                first = first.or(from);
                draw(&mut cx);
                press_at(&mut cx, to_left + to_width / 2., to_bottom + row);
                linked = app.read_with(&cx, |app, _| app.ddl_dialog.is_some());
                if linked {
                    break 'link;
                }
                app.update(&mut cx, |app, cx| {
                    app.ws.erd_link_mode = true;
                    app.ws.erd_link_from = None;
                    app.ws.erd_selected = None;
                    cx.notify();
                });
                draw(&mut cx);
            }
        }
    }
    assert!(
        linked,
        "no foreign key dialog; first column {first:?} {cards:?}"
    );
    app.update(&mut cx, |app, cx| {
        assert_eq!(app.ws.erd_link_from, None);
        assert!(!app.ws.erd_link_mode);
        app.ddl_dialog = None;
        app.ws.erd_link_from = Some(("public".into(), "orders".into(), "id".into()));
        app.ws.erd_link_mode = true;
        cx.notify();
    });
    draw(&mut cx);
    // The banner's Cancel leaves the mode.
    let cancelled = sweep(
        &mut cx,
        &app,
        (w - 100., w, 12.),
        (70., 140.),
        |app, _cx| app.ws.erd_link_from.is_none(),
    );
    assert!(cancelled);
    answer_picker(&mut cx, None);

    // Dragging a card header moves it; Reset layout forgets that.
    app.update(&mut cx, |app, cx| {
        app.ws.erd_link_mode = false;
        app.ws.erd_link_from = None;
        app.ws.erd_schema = None;
        app.ws.erd_positions.clear();
        app.active_rail = RailSection::Erd;
        cx.notify();
    });
    draw(&mut cx);
    let mut grabbed = None;
    'find: for row in 0..30 {
        for col in 0..12 {
            let spot = at(300. + col as f32 * 60., 90. + row as f32 * 10.);
            cx.simulate_mouse_down(
                spot,
                gpui_kit::MouseButton::Left,
                gpui_kit::Modifiers::none(),
            );
            if app.read_with(&cx, |app, _| app.ws.erd_drag.is_some()) {
                grabbed = Some(spot);
                break 'find;
            }
            cx.simulate_mouse_up(
                spot,
                gpui_kit::MouseButton::Left,
                gpui_kit::Modifiers::none(),
            );
            app.update(&mut cx, |app, _| {
                app.active_rail = RailSection::Erd;
                app.ws.erd_selected = None;
                app.ws.erd_link_from = None;
                app.ddl_dialog = None;
            });
        }
    }
    let from = grabbed.expect("a card header can be grabbed");
    draw(&mut cx);
    let to = at(f32::from(from.x) + 60., f32::from(from.y) + 40.);
    cx.simulate_mouse_move(to, gpui_kit::MouseButton::Left, gpui_kit::Modifiers::none());
    cx.simulate_mouse_up(to, gpui_kit::MouseButton::Left, gpui_kit::Modifiers::none());
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.erd_positions.len(), 1);
        assert!(app.ws.erd_drag.is_none());
    });
    draw(&mut cx);
    let reset = sweep(&mut cx, &app, (w * 0.4, w, 16.), (52., 90.), |app, _cx| {
        app.ws.erd_positions.is_empty()
    });
    assert!(reset);
    answer_picker(&mut cx, None);
}

// ------------------------------------------------------------ charts

fn answer(app: &mut NexqlDesktopApp, text: String, streaming: bool) {
    app.ai_drawer_open = true;
    app.ai.items.clear();
    app.ai.items.push(ChatItem::Assistant {
        text,
        streaming,
        meta: None,
        candidate_index: None,
        conn: None,
        links: Vec::new(),
        actions: Vec::new(),
    });
}

fn painted(cx: &mut VisualTestContext) -> usize {
    draw(cx);
    cx.executor()
        .advance_clock(Duration::from_millis(crate::kit::TRANSITION_MS * 4));
    cx.run_until_parked();
    draw(cx);
    cx.update(|window, _| window.painted_quads().len())
}

#[gpui_kit::test]
fn every_kind_of_chart_in_an_answer_is_drawn(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let draw_answer = |cx: &mut VisualTestContext, spec: &str, streaming: bool| {
        app.update(cx, |app, cx| {
            answer(app, format!("Here:\n\n```viz\n{spec}\n```\n"), streaming);
            cx.notify();
        });
        painted(cx)
    };
    app.update(&mut cx, |app, _| {
        app.ai.tables.push((
            "run_select".into(),
            nexql_viz::Table {
                columns: vec!["day".into(), "orders".into(), "refunds".into()],
                rows: (1..=30)
                    .map(|d| {
                        vec![
                            serde_json::json!(format!("day {d}")),
                            serde_json::json!(d * 10),
                            serde_json::json!(d),
                        ]
                    })
                    .collect(),
            },
        ));
    });

    // More values mean more bars on screen.
    let two = draw_answer(&mut cx, r#"{"type":"bar","x":["a","b"],"y":[3,5]}"#, false);
    let six = draw_answer(
        &mut cx,
        r#"{"type":"bar","x":["a","b","c","d","e","f"],"y":[3,5,4,6,2,7]}"#,
        false,
    );
    assert!(six >= two + 4, "{two} then {six}");

    let specs = [
        r#"{"type":"bar","title":"Errors","unit":"s","x":[10,11,12,13],"y":[4,3,1180,1225],"labels":true,"mark":[{"from":12,"to":13,"label":"spike"}],"rule":[{"y":600,"label":"limit"},{"x":11,"label":"deploy"}]}"#,
        r#"{"type":"bar","stack":true,"legend":true,"x":["a","b","c"],"y":{"ok":[1,2,3],"bad":[3,null,1]},"labels":true,"tones":["good","bad"]}"#,
        r#"{"type":"bar","x":["a","b"],"y":{"one":[1,-2],"two":[2,3]},"text":["x","y"],"labels":true}"#,
        r#"{"type":"line","title":"Orders","x":"day","y":["orders","refunds"],"y2":["refunds"],"mark":[{"from":"day 3","to":"day 5"}]}"#,
        r#"{"type":"line","x":["00:00","06:00","12:00"],"y":[100,null,101],"rule":[{"x":"06:10","label":"restart"},{"y":100}]}"#,
        r#"{"type":"line","x":[5],"y":[7],"unit":"%"}"#,
        r#"{"type":"area","x":[1,2,3,4],"y":[1,4,2,8],"tone":"teal","rule":[{"y":5,"label":"limit"}]}"#,
        r#"{"type":"hbar","title":"Slowest","x":["q1","a very long query name that has to be cut off somewhere"],"y":[7.9,2.1],"text":["7.9 s","2.1 s"],"tone":"purple"}"#,
        r#"{"type":"hbar","x":["a","b"],"y":{"r":[1,2],"w":[3,4]},"unit":"ms"}"#,
        r#"{"type":"pie","title":"Share","x":["a","b","c"],"y":[5,0,3]}"#,
        r#"{"type":"donut","x":["a","b"],"y":[2,3],"unit":"GB","h":120}"#,
        r#"{"type":"stats","items":[["12","errors","bad"],{"value":"3","label":"warnings","note":"since 10:00","tone":"warn"},["9","ok"]]}"#,
        r#"{"type":"table","title":"Top","cols":["name","count"],"rows":[["alpha","10"],["beta",null],["a much longer value than the column can hold","1"]],"tone":{"count":"good"}}"#,
        r##"[{"type":"stats","items":[["1","one","accent"],["2","two","muted"],["3","three","blue"]]},{"type":"bar","from":"#1","x":"day","y":["orders"]}]"##,
    ];
    for spec in specs {
        app.read_with(&cx, |app, _| {
            if let Err(e) = nexql_viz::parse(spec, &app.ai.tables) {
                panic!("{spec}: {e}");
            }
        });
        assert!(draw_answer(&mut cx, spec, false) > 0, "{spec}");
    }

    // A bad spec: a placeholder while it streams, then the reason, with a
    // long source cut short.
    let bad = format!(r#"{{"type":"nope","x":"{}"}}"#, "y".repeat(700));
    draw_answer(&mut cx, &bad, true);
    draw_answer(&mut cx, &bad, false);
    draw_answer(&mut cx, "not json", false);
    app.read_with(&cx, |app, _| assert!(app.ai_drawer_open));
}

// ------------------------------------------------------------ psql

/// A folder with shell stand-ins for the client tools.
#[cfg(unix)]
fn fake_tools(dir: &Path, version: &str, scripts: &[(&str, &str)]) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(dir).unwrap();
    for (name, body) in scripts {
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '{name} (PostgreSQL) {version}'; exit 0; fi\n{body}\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[cfg(unix)]
fn psql_has(app: &NexqlDesktopApp, needle: &str) -> bool {
    app.ws
        .psql
        .as_ref()
        .is_some_and(|t| t.lines().join("\n").contains(needle))
}

#[cfg(unix)]
#[gpui_kit::test]
fn psql_pane_starts_takes_keys_and_stops(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    {
        let (app, mut vcx) = open_app(cx, dir.path(), "", true, store());
        app.update_in(&mut vcx, |app, window, cx| {
            app.open_psql(window, cx);
            assert_eq!(app.ws.psql_error.as_deref(), Some("Connect first."));
            assert_eq!(app.active_result_tab, ResultTab::Psql);
        });
        draw(&mut vcx);
    }
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let tools = dir.path().join("tools");
    fake_tools(
        &tools,
        "17.0",
        &[(
            "psql",
            "echo \"ready $PGOPTIONS\"\nwhile read line; do echo \"got:$line\"; [ \"$line\" = quit ] && exit 0; done",
        )],
    );
    let (app, mut cx) = connected(cx, dir.path(), &url);

    // No psql anywhere: the pane says so and offers the download. The machine
    // running the tests may well have one on its PATH.
    crate::pg_tools::TEST_PATH.set(Some(Default::default()));
    app.update_in(&mut cx, |app, window, cx| {
        app.env.settings.pg_tools_dir = Some(dir.path().join("none").display().to_string());
        app.ws.access_mode = AccessMode::Read;
        app.open_psql(window, cx);
        assert!(
            app.ws.psql_error.as_deref().unwrap().contains("psql"),
            "{:?}",
            app.ws.psql_error
        );
    });
    draw(&mut cx);

    app.update_in(&mut cx, |app, window, cx| {
        app.env.settings.pg_tools_dir = Some(tools.display().to_string());
        app.open_psql(window, cx);
        assert_eq!(app.ws.psql_error, None);
    });
    wait_ticking(&mut cx, &app, "psql output", |app| psql_has(app, "ready"));
    app.read_with(&cx, |app, _| {
        assert!(psql_has(app, "read_only"), "READ mode starts read-only");
    });
    draw(&mut cx);
    cx.simulate_keystrokes("h i enter");
    wait_ticking(&mut cx, &app, "echo", |app| psql_has(app, "got:hi"));
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("pasted\n".into()));
    cx.simulate_keystrokes("ctrl-shift-v");
    wait_ticking(&mut cx, &app, "paste", |app| psql_has(app, "got:pasted"));
    app.update_in(&mut cx, |app, window, cx| {
        app.fit_psql(window);
        // Opening it again only gives it the keyboard.
        app.open_psql(window, cx);
        assert!(app.ws.psql.as_ref().unwrap().is_running());
        cx.notify();
    });
    draw(&mut cx);
    let (w, h) = window_size(&mut cx);
    scroll_by(&mut cx, w * 0.5, h - 80., 45.);
    cx.simulate_keystrokes("q u i t enter");
    wait_ticking(&mut cx, &app, "psql exit", |app| {
        app.ws.psql.as_ref().is_some_and(|t| !t.is_running())
    });
    draw(&mut cx);

    // The header button starts it again and stops it.
    let started = sweep(
        &mut cx,
        &app,
        (340., 600., 30.),
        (760., h - 20.),
        |app, cx| {
            stay(app, RailSection::Sql, ResultTab::Psql, cx);
            app.ws.psql.as_ref().is_some_and(|t| t.is_running())
        },
    );
    assert!(started, "Start psql");
    let stopped = sweep(
        &mut cx,
        &app,
        (340., 600., 30.),
        (760., h - 20.),
        |app, cx| {
            stay(app, RailSection::Sql, ResultTab::Psql, cx);
            app.ws.psql.is_none()
        },
    );
    assert!(stopped, "Stop psql");

    // A program that cannot run reports why.
    std::fs::write(tools.join("psql"), "#!/nonexistent/sh\n").unwrap();
    app.update_in(&mut cx, |app, window, cx| {
        app.start_psql(window, cx);
        assert!(app.ws.psql.is_some() || app.ws.psql_error.is_some());
    });
    wait_ticking(&mut cx, &app, "the broken psql to fail", |app| {
        app.ws.psql_error.is_some() || app.ws.psql.as_ref().is_some_and(|t| !t.is_running())
    });
}

// ------------------------------------------------------------ backup

#[cfg(unix)]
#[gpui_kit::test]
fn backup_and_restore_call_the_client_tools_with_the_picked_options(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let target = fresh_db(
        cx,
        &url,
        "zz_cov_tools_bak",
        "CREATE SCHEMA sales; CREATE TABLE sales.orders (id int); CREATE TABLE public.items (id int)",
    );
    let dir = tempfile::tempdir().unwrap();
    let tools = dir.path().join("tools");
    // Each stand-in prints its arguments; `fail` in a path makes it fail.
    let body = "echo \"args: $*\"\necho warn >&2\ncase \"$*\" in *fail*) exit 3;; esac";
    fake_tools(
        &tools,
        "17.0",
        &[
            ("pg_dump", body),
            ("pg_restore", body),
            ("pg_dumpall", body),
            ("psql", body),
        ],
    );
    let (app, mut cx) = connected(cx, dir.path(), &target);
    app.update(&mut cx, |app, _| {
        app.env.settings.pg_tools_dir = Some(tools.display().to_string());
    });
    app.update(&mut cx, |app, _| app.load_catalog());
    show_dba(&mut cx, &app, DbaTab::Backup);
    wait_until(&mut cx, &app, "catalog", |app, _| {
        app.ws
            .schema_index
            .borrow()
            .objects
            .iter()
            .any(|o| o.name == "orders")
    });
    draw(&mut cx);
    let (w, h) = window_size(&mut cx);

    let set_path = |cx: &mut VisualTestContext, path: &Path, roles: bool| {
        app.update_in(cx, |app, window, cx| {
            let input = if roles {
                app.ws.dba.backup.roles_path_input.clone()
            } else {
                app.ws.dba.backup_path_input.clone()
            };
            let text = path.display().to_string();
            input.update(cx, |i, cx| i.set_value(text, window, cx));
        });
    };
    let done = |cx: &mut VisualTestContext, line: &str| {
        wait_until(cx, &app, line, |app, _| {
            !app.ws.dba.tool_running && logged(app, line)
        });
    };

    // A dump with options.
    let dump = dir.path().join("out/a.dump");
    set_path(&mut cx, &dump, false);
    app.update(&mut cx, |app, cx| {
        app.ws.dba.backup.pick("sales", Some("orders"));
        app.ws.dba.backup.no_owner = true;
        app.run_backup_tool(BackupAction::Backup, cx);
        assert!(app.ws.dba.tool_running);
        app.run_backup_tool(BackupAction::Backup, cx);
        assert!(logged(app, "A backup or restore is already running."));
    });
    draw(&mut cx);
    done(&mut cx, "pg_dump finished.");
    app.read_with(&cx, |app, _| {
        assert!(logged(app, "--no-owner"), "{:?}", app.ws.dba.log);
        assert!(logged(app, "[pg_dump] args:") && logged(app, "[pg_dump] warn"));
        assert!(dump.exists());
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.run_backup_tool(BackupAction::Backup, cx);
        assert!(logged(app, "already exists. Choose a new file name."));
    });

    // A failed run removes what it half wrote.
    let failed = dir.path().join("fail.dump");
    set_path(&mut cx, &failed, false);
    app.update(&mut cx, |app, cx| {
        app.run_backup_tool(BackupAction::Backup, cx)
    });
    done(&mut cx, "pg_dump failed:");
    assert!(!failed.exists());

    // Where no folder can be made.
    std::fs::write(dir.path().join("plain"), "").unwrap();
    set_path(&mut cx, &dir.path().join("plain/x.dump"), false);
    app.update(&mut cx, |app, cx| {
        app.run_backup_tool(BackupAction::Backup, cx);
        assert!(logged(app, "Cannot create"));
    });

    // A directory backup is left to pg_dump.
    let folder = dir.path().join("as-dir");
    set_path(&mut cx, &folder, false);
    app.update(&mut cx, |app, cx| {
        app.ws.dba.log.clear();
        app.ws.dba.backup_format = BackupFormat::Directory;
        app.run_backup_tool(BackupAction::Backup, cx);
    });
    done(&mut cx, "pg_dump finished.");
    assert!(!folder.exists());

    // Roles.
    let roles = dir.path().join("roles.sql");
    set_path(&mut cx, &roles, true);
    app.update(&mut cx, |app, cx| {
        app.run_backup_tool(BackupAction::Roles, cx)
    });
    done(&mut cx, "pg_dumpall finished.");
    app.read_with(&cx, |app, _| assert!(logged(app, "--globals-only")));

    // Restore: ADMIN only, an existing file, and a second press.
    set_path(&mut cx, &dir.path().join("absent.dump"), false);
    app.update(&mut cx, |app, cx| {
        app.ws.access_mode = AccessMode::Write;
        app.run_backup_tool(BackupAction::Restore, cx);
        assert!(logged(app, "Restore needs ADMIN mode."));
        app.ws.access_mode = AccessMode::Admin;
        app.run_backup_tool(BackupAction::Restore, cx);
        assert!(logged(app, "does not exist."));
    });
    set_path(&mut cx, &dump, false);
    app.update(&mut cx, |app, cx| {
        app.ws.dba.log.clear();
        app.run_backup_tool(BackupAction::Restore, cx);
        assert!(app.ws.dba.restore_armed);
        assert!(logged(app, "Press Restore again"));
        cx.notify();
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.run_backup_tool(BackupAction::Restore, cx)
    });
    done(&mut cx, "pg_restore finished.");

    // A SQL script goes to psql, which ignores the other options.
    let script = dir.path().join("a.sql");
    std::fs::write(&script, "SELECT 1;").unwrap();
    set_path(&mut cx, &script, false);
    app.update(&mut cx, |app, cx| {
        app.ws.dba.log.clear();
        app.ws.dba.backup.restore_no_owner = true;
        app.run_backup_tool(BackupAction::Restore, cx);
        app.run_backup_tool(BackupAction::Restore, cx);
        assert!(logged(app, "the other restore options are ignored"));
    });
    done(&mut cx, "psql finished.");
    draw(&mut cx);

    // A tool older than the server is refused and its file removed.
    let old = dir.path().join("old-tools");
    fake_tools(&old, "12.1", &[("pg_dump", body)]);
    let stale = dir.path().join("stale.dump");
    set_path(&mut cx, &stale, false);
    app.update(&mut cx, |app, cx| {
        app.ws.dba.backup_format = BackupFormat::Custom;
        app.on_dashboard_pulse(
            Scope::Database,
            Err("x".into()),
            Box::new(Kpis::parse(&kpi_row("17.2"))),
        );
        app.env.settings.pg_tools_dir = Some(old.display().to_string());
        app.ws.dba.log.clear();
        app.run_backup_tool(BackupAction::Backup, cx);
        assert!(!app.ws.dba.tool_running);
        assert!(!stale.exists(), "{:?}", app.ws.dba.log);
        cx.notify();
    });
    draw(&mut cx);

    // Every chip of the form changes it.
    app.update(&mut cx, |app, cx| {
        app.env.settings.pg_tools_dir = Some("/nonexistent".into());
        app.ws.access_mode = AccessMode::Read;
        app.ws.dba.backup.clear_selection();
        app.ws.dba.backup_format = BackupFormat::Custom;
        app.ws.dba.log.clear();
        cx.notify();
    });
    let mut seen = BTreeSet::new();
    for format in [BackupFormat::Directory, BackupFormat::PlainSql] {
        app.update(&mut cx, |app, cx| {
            app.ws.dba.backup_format = format;
            cx.notify();
        });
        // The page is taller than the window: scroll as we go.
        scroll_by(&mut cx, w * 0.5, h * 0.5, h * 4.);
        for scrolled in 0..3 {
            press_boxes(&mut cx, &app, |app, cx| {
                keep_on(app, DbaTab::Backup, cx);
                seen.insert(format!("format {}", app.ws.dba.backup_format.label()));
                if app.ws.dba.backup_format != format {
                    app.ws.dba.backup_format = format;
                    cx.notify();
                }
                let f = &app.ws.dba.backup;
                seen.insert(format!("format {}", app.ws.dba.backup_format.label()));
                seen.insert(format!("compress {:?}", f.compress));
                seen.insert(format!("jobs {}", f.jobs));
                seen.insert(format!("rjobs {}", f.restore_jobs));
                for (name, on) in [
                    ("schema_only", f.schema_only),
                    ("data_only", f.data_only),
                    ("no_owner", f.no_owner),
                    ("no_priv", f.no_privileges),
                    ("clean", f.clean),
                    ("create", f.create),
                    ("inserts", f.inserts),
                    ("r_schema", f.restore_schema_only),
                    ("r_data", f.restore_data_only),
                    ("r_owner", f.restore_no_owner),
                    ("r_priv", f.restore_no_privileges),
                    ("r_tx", f.restore_single_tx),
                    ("role_pw", !f.roles_no_passwords),
                    ("schema", !f.schemas.is_empty()),
                    ("only", !f.tables.is_empty()),
                    ("skip", !f.exclude.is_empty()),
                ] {
                    if on {
                        seen.insert(name.into());
                    }
                }
            });
            if scrolled < 2 {
                scroll_by(&mut cx, w * 0.5, h * 0.5, -450.);
            }
        }
    }
    for wanted in [
        "compress Some(9)",
        "jobs 8",
        "rjobs 8",
        "no_owner",
        "r_tx",
        "schema",
        "only",
        "skip",
    ] {
        assert!(seen.contains(wanted), "{wanted} not reached: {seen:#?}");
    }
    app.update(&mut cx, |app, _| {
        app.ws.dba.backup.pick("sales", None);
        assert_eq!(app.ws.dba.backup.restore_options().schemas, ["sales"]);
        app.ws.dba.forget_server();
        assert!(app.ws.dba.backup.schemas.is_empty());
    });
}

// ------------------------------------------------------------ EXPLAIN

#[gpui_kit::test]
fn explain_shows_the_plan_as_tree_text_and_comparison(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let plan = |cost: f64, ms: f64, node: &str| {
        format!(
            r#"[{{"Plan":{{"Node Type":"Hash Join","Total Cost":{cost},"Plan Rows":10,"Actual Rows":90000,"Actual Total Time":{ms},"Actual Loops":1,"Shared Hit Blocks":5,"Shared Read Blocks":9000,"Temp Written Blocks":400,
            "Plans":[{{"Node Type":"{node}","Relation Name":"orders","Alias":"o","Total Cost":2400.0,"Plan Rows":10,"Actual Rows":25000,"Actual Total Time":65.0,"Actual Loops":1,"Filter":"(customer_id = 42)","Rows Removed by Filter":900000}},
                     {{"Node Type":"Index Scan","Relation Name":"customers","Index Name":"customers_pkey","Total Cost":8.0,"Plan Rows":1}}]}},
            "Planning Time":0.3,"Execution Time":{ms}}}]"#
        )
    };
    app.update(&mut cx, |app, cx| {
        app.active_result_tab = ResultTab::Explain;
        app.ws.explain_text = "Seq Scan on orders\n  Filter: (id = 1)".into();
        app.refresh_parsed_explain();
        assert!(
            app.ws.explain_plan.is_none(),
            "plain text is shown as it is"
        );
        cx.notify();
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.ws.explain_text = plan(9000.0, 800.0, "Seq Scan");
        app.refresh_parsed_explain();
        assert!(app.ws.explain_plan.is_some());
        cx.notify();
    });
    draw(&mut cx);
    let (_w, h) = window_size(&mut cx);
    let mut raw = false;
    let mut pinned = false;
    sweep(
        &mut cx,
        &app,
        (340., 700., 30.),
        (760., h - 20.),
        |app, _cx| {
            app.active_rail = RailSection::Sql;
            app.active_result_tab = ResultTab::Explain;
            raw |= app.explain_raw_mode;
            pinned |= app.ws.baseline_plan.is_some();
            false
        },
    );
    assert!(raw, "the raw JSON toggle");
    assert!(pinned, "pinning a baseline");

    // Against a baseline: better, worse, and in raw form.
    for (cost, ms, node) in [(120.0, 4.0, "Index Scan"), (19000.0, 2000.0, "Seq Scan")] {
        for raw in [false, true] {
            app.update(&mut cx, |app, cx| {
                app.ws.explain_text = plan(9000.0, 800.0, "Seq Scan");
                app.refresh_parsed_explain();
                app.ws.baseline_plan = app.ws.explain_plan.clone();
                app.ws.explain_text = plan(cost, ms, node);
                app.refresh_parsed_explain();
                app.explain_raw_mode = raw;
                app.active_rail = RailSection::Sql;
                app.active_result_tab = ResultTab::Explain;
                cx.notify();
            });
            draw(&mut cx);
        }
    }
}
