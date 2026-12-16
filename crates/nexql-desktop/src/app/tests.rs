//! Drives the real window headlessly. The live test needs a disposable
//! PostgreSQL: `NEXQL_TEST_PG_URL=postgres://... cargo test`.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use nexql_account::{AccountTier, UpdateChannel};
use nexql_hub::{ClientAllowlist, ImportSource};
use nexql_policy::AccessMode;
use nexql_state::{PrivacyMode, StateStore};

use super::connect::{ConnState, DatabaseTool};
use super::dba_view::DbaTab;
use super::ddl_dialog::DialogKind;
use super::object_menu::MenuCommand;
use super::server_tree::ServerGroup;
use super::{AppEnv, NexqlDesktopApp, RailSection, ResultTab};
use crate::notebook::CellRunStatus;
use crate::server_config::{ConfigScript, SettingsFilter, config_script};
use crate::server_objects::ServerObjectScript;
use crate::settings::Settings;
use nexql_desktop_engine::catalog::ServerObjectKind;

type App = Entity<NexqlDesktopApp>;

fn store() -> Arc<StateStore> {
    Arc::new(StateStore::open_in_memory(PrivacyMode::HipaaStrict).unwrap())
}

fn open_app(
    cx: &mut TestAppContext,
    dir: &Path,
    config: &str,
    onboarding_done: bool,
    state_store: Arc<StateStore>,
) -> (App, VisualTestContext) {
    // Database work happens on real threads.
    cx.executor().allow_parking();
    let config_dir = dir.join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let config_path = config_dir.join("config.toml");
    if !config.is_empty() {
        std::fs::write(&config_path, config).unwrap();
    }
    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    let env = AppEnv {
        config_path,
        config_dir,
        data_dir: dir.join("data"),
        runtime,
        state_store,
        hub: None,
        hub_note: "MCP is off in tests.".into(),
        allowlist: ClientAllowlist::new(),
        settings: Settings {
            onboarding_done,
            ..Default::default()
        },
        startup_messages: Vec::new(),
        smoke_mode: false,
        startup_at: Instant::now(),
        extensions: Default::default(),
    };

    cx.update(gpui_kit::init);
    let mut app = None;
    // The same Base Root the real window mounts.
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| NexqlDesktopApp::new(window, cx, env));
        app = Some(view.clone());
        Root::new(view, window, cx)
    });
    let cx = VisualTestContext::from_window(window.into(), cx);
    (app.unwrap(), cx)
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.render_frame(cx));
}

fn wait_until(
    cx: &mut VisualTestContext,
    app: &App,
    what: &str,
    ready: impl Fn(&NexqlDesktopApp, &gpui_kit::App) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if app.read_with(cx, |app, cx| ready(app, cx)) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}. Messages: {:#?}",
            app.read_with(cx, |app, _| app.messages.clone())
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Draws every screen so that a layout panic fails the test.
fn visit_every_screen(cx: &mut VisualTestContext, app: &App) {
    for rail in [
        RailSection::Settings,
        RailSection::Notebooks,
        RailSection::Dashboard,
        RailSection::Erd,
        RailSection::Sql,
    ] {
        app.update(cx, |app, cx| {
            app.active_rail = rail;
            cx.notify();
        });
        draw(cx);
    }
    for tab in [
        ResultTab::Explain,
        ResultTab::Object,
        ResultTab::History,
        ResultTab::Messages,
        ResultTab::Psql,
        ResultTab::Results,
    ] {
        app.update(cx, |app, cx| {
            app.active_result_tab = tab;
            cx.notify();
        });
        draw(cx);
    }
    for tab in [
        DbaTab::Dashboard,
        DbaTab::Activity,
        DbaTab::Locks,
        DbaTab::Maintenance,
        DbaTab::Backup,
    ] {
        app.update(cx, |app, cx| {
            app.active_rail = RailSection::Dashboard;
            app.open_dba_tab(tab, cx);
        });
        draw(cx);
    }
    app.update_in(cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.edit_mode = true;
        app.ai_drawer_open = true;
        app.toggle_palette(window, cx);
    });
    draw(cx);
    app.update_in(cx, |app, window, cx| {
        app.toggle_palette(window, cx);
        app.edit_mode = false;
        app.ai_drawer_open = false;
    });
    draw(cx);
}

#[gpui_kit::test]
fn first_run_starts_offline_in_read_mode_with_the_welcome_page(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", false, store());
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.active_rail, RailSection::Settings);
        assert_eq!(app.access_mode, AccessMode::Read);
        assert!(matches!(app.conn, ConnState::Offline));
    });
    visit_every_screen(&mut cx, &app);

    // Running with no connection explains itself instead of failing silently.
    app.update(&mut cx, |app, cx| app.run_active_sql(cx));
    app.read_with(&cx, |app, _| {
        assert!(app.messages.last().unwrap().contains("Not connected"));
    });
}

#[gpui_kit::test]
fn open_tabs_come_back_after_a_restart(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let state = store();
    let (app, mut first) = open_app(cx, dir.path(), "", true, Arc::clone(&state));
    app.update_in(&mut first, |app, window, cx| {
        app.open_tab(
            Some("report.sql".into()),
            "SELECT 'draft';".into(),
            window,
            cx,
        );
        app.save_active_query(cx);
        app.save_workspace_now();
    });

    let (app, second) = open_app(cx, dir.path(), "", true, state);
    app.read_with(&second, |app, cx| {
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.tabs[app.active_tab].title, "report.sql");
        assert_eq!(app.editor.read(cx).value().to_string(), "SELECT 'draft';");
        assert_eq!(app.saved_queries.len(), 1);
    });
}

#[gpui_kit::test]
fn ai_drawer_and_visual_explain_enforce_privacy_and_approval(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());

    let sample_plan = r#"[{
      "Plan": {
        "Node Type": "Seq Scan",
        "Relation Name": "orders",
        "Total Cost": 2400.0,
        "Plan Rows": 10,
        "Actual Rows": 25000,
        "Actual Total Time": 65.0,
        "Filter": "(customer_id = 42)"
      },
      "Planning Time": 0.3,
      "Execution Time": 65.4
    }]"#;

    app.update_in(&mut cx, |app, window, cx| {
        app.editor.update(cx, |ed, cx| {
            ed.set_value("SELECT * FROM orders WHERE customer_id = 42;", window, cx);
        });
        app.explain_text = sample_plan.into();
        app.refresh_parsed_explain();
        app.baseline_plan = app.explain_plan.clone();
        app.ai_drawer_open = true;
        app.active_result_tab = ResultTab::Explain;
        app.send_ai_prompt("Why is orders query slow for 123-45-6789?".into(), cx);
    });
    draw(&mut cx);

    app.update(&mut cx, |app, cx| {
        assert!(app.explain_plan.is_some());
        assert!(app.ai.pending_approval.is_some());
        // Must refuse executing pending DDL in READ mode.
        app.approve_and_run_ai_card(cx);
        assert!(app.ai.pending_approval.is_some());
        assert!(app.messages.last().unwrap().contains("requires Write"));
    });
    draw(&mut cx);
}

#[gpui_kit::test]
fn importing_connections_adds_profiles_once(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let service = dir.path().join("pg_service.conf");
    std::fs::write(
        &service,
        "[reporting]\nhost=db.internal\nport=5432\ndbname=reports\nuser=reader\n",
    )
    .unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    for expected in ["Imported 1 connection(s)", "Imported 0 connection(s)"] {
        app.update(&mut cx, |app, cx| {
            app.import_file(ImportSource::PgServiceConf, &service, cx);
        });
        app.read_with(&cx, |app, _| {
            assert!(
                app.settings_note.starts_with(expected),
                "{}",
                app.settings_note
            );
            assert_eq!(app.profile_names, ["reporting"]);
        });
    }
    draw(&mut cx);
}

fn set_sql(cx: &mut VisualTestContext, app: &App, sql: &str) {
    app.update_in(cx, |app, window, cx| {
        app.editor.update(cx, |editor, cx| {
            editor.set_value(sql.to_string(), window, cx)
        });
    });
}

fn run_and_wait(cx: &mut VisualTestContext, app: &App, sql: &str) {
    set_sql(cx, app, sql);
    app.update(cx, |app, cx| app.run_active_sql(cx));
    wait_until(cx, app, sql, |app, _| app.running.is_none());
}

fn cell(cx: &VisualTestContext, app: &App, row: usize, col: usize) -> Option<String> {
    app.read_with(cx, |app, cx| {
        app.table.read(cx).delegate().value(row, col).flatten()
    })
}

/// After READ mode refused `CREATE TABLE ui_blocked`.
fn read_mode_offers_a_way_to_run_the_statement(cx: &mut VisualTestContext, app: &App) {
    use super::toast::ToastAction;
    let exists = |cx: &mut VisualTestContext| {
        run_and_wait(cx, app, "SELECT to_regclass('ui_blocked') IS NOT NULL");
        cell(cx, app, 0, 0)
    };
    app.read_with(cx, |app, _| {
        assert_eq!(app.active_result_tab, ResultTab::Messages);
        assert_eq!(
            app.toasts[0].actions,
            [
                ToastAction::RunOnce(AccessMode::Write),
                ToastAction::SwitchAndRun(AccessMode::Write)
            ]
        );
    });
    draw(cx);

    // Editing the tab afterwards does not change what the button runs.
    set_sql(cx, app, "SELECT 'something else'");
    app.update_in(cx, |app, window, cx| {
        assert!(app.press_toast_key(0, window, cx));
    });
    wait_until(cx, app, "run once", |app, _| app.running.is_none());
    app.read_with(cx, |app, _| {
        assert_eq!(app.last_error, None);
        assert_eq!(app.access_mode, AccessMode::Read, "the mode stays");
        assert!(app.toasts.is_empty() && app.blocked_run.is_none());
        let audit = app.env.state_store.list_audit(5).unwrap();
        assert!(audit.iter().any(|a| a.access_mode == "WRITE"));
    });
    assert_eq!(exists(cx).as_deref(), Some("t"));

    run_and_wait(cx, app, "SELECT no_such_column");
    app.read_with(cx, |app, _| {
        assert!(app.last_error.is_some());
        assert!(app.toasts.is_empty(), "an ordinary error offers no mode");
    });

    run_and_wait(cx, app, "DROP TABLE ui_blocked");
    app.update_in(cx, |app, window, cx| {
        app.run_toast_action(ToastAction::SwitchAndRun(AccessMode::Write), window, cx);
        assert_eq!(app.access_mode, AccessMode::Write);
    });
    wait_until(cx, app, "switch and run", |app, _| app.running.is_none());
    assert_eq!(exists(cx).as_deref(), Some("f"));

    // A plain SELECT whose function writes is only caught by the server.
    run_and_wait(
        cx,
        app,
        "CREATE FUNCTION ui_writes() RETURNS int LANGUAGE plpgsql AS \
         $$ BEGIN CREATE TABLE ui_blocked (id int); RETURN 1; END $$",
    );
    app.update(cx, |app, cx| app.set_access_mode(AccessMode::Read, cx));
    run_and_wait(cx, app, "SELECT ui_writes()");
    app.read_with(cx, |app, _| {
        let error = app.last_error.as_deref().unwrap();
        assert!(error.contains("read-only transaction"), "{error}");
        assert_eq!(app.toasts.len(), 1);
    });
    app.update_in(cx, |app, window, cx| {
        app.run_toast_action(ToastAction::SwitchAndRun(AccessMode::Write), window, cx);
    });
    wait_until(cx, app, "the function", |app, _| app.running.is_none());
    assert_eq!(exists(cx).as_deref(), Some("t"));
    run_and_wait(cx, app, "DROP TABLE ui_blocked; DROP FUNCTION ui_writes()");

    // Back to READ for the rest of the test.
    app.update(cx, |app, cx| app.set_access_mode(AccessMode::Read, cx));
}

#[gpui_kit::test]
fn a_read_only_profile_offers_its_settings(cx: &mut TestAppContext) {
    use super::toast::ToastAction;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        // Offline, the ceiling is READ: switching modes cannot help.
        app.cycle_access_mode(cx);
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].actions, [ToastAction::EditConnection]);
        assert!(!app.press_toast_key(1, window, cx), "there is one button");
        app.set_access_mode(AccessMode::Admin, cx);
        assert_eq!(app.access_mode, AccessMode::Read, "the ceiling holds");
        assert!(app.toasts.is_empty());

        app.access_ceiling = AccessMode::Write;
        app.offer_mode(AccessMode::Write, "Needs WRITE.", None, cx);
    });
    draw(&mut cx);
    // Escape closes a toast that nothing else covers.
    app.update(&mut cx, |app, cx| {
        assert_eq!(
            app.toasts[0].actions,
            [ToastAction::Switch(AccessMode::Write)]
        );
        app.close_newest_toast(cx);
        assert!(app.toasts.is_empty());
    });
}

#[gpui_kit::test]
fn the_panel_layout_is_remembered(cx: &mut TestAppContext) {
    use super::PanelAlign;
    let dir = tempfile::tempdir().unwrap();
    let state = store();
    let (app, mut vcx) = open_app(cx, dir.path(), "", true, Arc::clone(&state));
    for align in PanelAlign::ALL {
        app.update(&mut vcx, |app, cx| app.set_panel_align(align, cx));
        for (sidebar, drawer) in [(true, true), (false, true), (true, false), (false, false)] {
            app.update(&mut vcx, |app, cx| {
                app.sidebar_open = sidebar;
                app.ai_drawer_open = drawer;
                cx.notify();
            });
            draw(&mut vcx);
        }
        visit_every_screen(&mut vcx, &app);
    }
    app.update(&mut vcx, |app, _| {
        assert_eq!(app.panel_align, PanelAlign::Full);
        app.save_workspace_now();
    });
    let (app, vcx) = open_app(cx, dir.path(), "", true, state);
    app.read_with(&vcx, |app, _| assert_eq!(app.panel_align, PanelAlign::Full));
}

#[gpui_kit::test]
fn working_against_a_live_server(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    // The database the URL names: CI uses `postgres`, a workstation its own.
    let database = url
        .split('?')
        .next()
        .and_then(|u| u.rsplit('/').next())
        .unwrap_or("postgres")
        .to_string();
    let dir = tempfile::tempdir().unwrap();
    let config = format!(
        "default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n\n[profiles.locked]\nurl = \"{url}\"\naccess_mode = \"read\"\n"
    );
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    // The connecting tree draws, and the databases are there before the
    // schema is.
    draw(&mut cx);
    wait_until(&mut cx, &app, "connection", |app, _| {
        assert!(app.live().is_none() || app.catalog_loading || app.server_tree.databases.is_some());
        app.live().is_some() && !app.catalog_loading
    });

    // READ is the default and cannot change anything.
    run_and_wait(&mut cx, &app, "CREATE TABLE ui_blocked (id int)");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.access_mode, AccessMode::Read);
        assert!(app.last_error.as_deref().unwrap().contains("READ mode"));
    });
    read_mode_offers_a_way_to_run_the_statement(&mut cx, &app);

    app.update(&mut cx, |app, cx| app.cycle_access_mode(cx));
    run_and_wait(
        &mut cx,
        &app,
        "DROP TABLE IF EXISTS ui_t; DROP TYPE IF EXISTS ui_mood; CREATE TYPE ui_mood AS ENUM ('low', 'high'); CREATE TABLE ui_t (id int PRIMARY KEY, name text); INSERT INTO ui_t VALUES (1, 'alpha'), (2, 'beta')",
    );
    app.read_with(&cx, |app, _| assert_eq!(app.last_error, None));

    // Two statements give two result sets, and the table one is editable.
    run_and_wait(
        &mut cx,
        &app,
        "SELECT id, name FROM ui_t ORDER BY id; SELECT 42 AS answer",
    );
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.table.read(cx).delegate().results().len(), 2);
    });
    app.update(&mut cx, |app, cx| app.show_result(1, cx));
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("42"));
    app.update(&mut cx, |app, cx| app.show_result(0, cx));
    wait_until(&mut cx, &app, "edit target", |app, _| {
        app.edit_target.is_some()
    });
    draw(&mut cx);

    // The cell menu copies the row, writes filtered queries and stages edits.
    app.update_in(&mut cx, |app, window, cx| {
        use super::object_menu::CellCommand;
        app.run_cell_command(0, 1, CellCommand::CopyInsert, window, cx);
        let copied = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
        assert!(copied.starts_with("INSERT INTO"), "{copied}");
        app.run_cell_command(0, 1, CellCommand::FilterEqual, window, cx);
        let tab = app.tabs.last().unwrap();
        assert_eq!(tab.title, "name_filter.sql");
        assert!(tab.sql.contains("WHERE q.name = "), "{}", tab.sql);
        app.close_tab(app.tabs.len() - 1, window, cx);
        app.run_cell_command(0, 1, CellCommand::SetNull, window, cx);
        assert!(app.staging_preview.as_deref().unwrap().contains("NULL"));
        app.discard_staging(cx);
    });

    // Edit a cell and commit it.
    app.update_in(&mut cx, |app, window, cx| {
        app.select_cell(0, 1, true, window, cx);
        app.cell_edit_input.update(cx, |input, cx| {
            input.set_value("changed-by-test", window, cx);
        });
        app.stage_selected_cell(false, cx);
    });
    app.read_with(&cx, |app, _| {
        assert!(app.staging_preview.as_deref().unwrap().contains("UPDATE"));
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| app.commit_staging(cx));
    wait_until(&mut cx, &app, "commit and reload", |app, cx| {
        !app.committing
            && app.running.is_none()
            && app
                .table
                .read(cx)
                .delegate()
                .value(0, 1)
                .flatten()
                .as_deref()
                == Some("changed-by-test")
    });

    // History never holds the literal, and the write was audited.
    app.read_with(&cx, |app, _| {
        let history = app.env.state_store.list_history(50).unwrap();
        assert!(history.iter().all(|h| !h.sql_text.contains("alpha")));
        let audit = app.env.state_store.list_audit(50).unwrap();
        assert!(audit.iter().any(|a| a.action == "grid_edit"));
        assert!(
            audit
                .iter()
                .all(|a| !a.sql_text.contains("changed-by-test"))
        );
    });

    // Explain shows a plan without running the statement, even in WRITE mode.
    set_sql(&mut cx, &app, "DELETE FROM ui_t");
    app.update(&mut cx, |app, cx| app.explain_active_sql(false, cx));
    wait_until(&mut cx, &app, "plan", |app, _| app.running.is_none());
    app.read_with(&cx, |app, _| {
        assert!(
            app.explain_text.contains("ModifyTable"),
            "{}",
            app.explain_text
        );
    });
    run_and_wait(&mut cx, &app, "SELECT count(*) FROM ui_t");
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("2"));

    // A server error reaches the user with its message.
    run_and_wait(&mut cx, &app, "SELECT * FROM ui_missing");
    app.read_with(&cx, |app, _| {
        assert!(app.last_error.as_deref().unwrap().contains("ui_missing"));
    });

    // History: rows are picked, opened and filtered with keys, and a past
    // query reopens in a new tab.
    app.update_in(&mut cx, |app, window, cx| {
        use super::history_view::HistoryKey;
        app.show_result_tab(ResultTab::History);
        let newest = app.history_rows[0].clone();
        assert!(newest.sql_text.contains("ui_missing") && !newest.succeeded);
        assert!(app.history_key(HistoryKey::Down, window, cx));
        assert_eq!(app.history_ui.selected.as_ref(), Some(&newest.id));
        assert!(app.history_key(HistoryKey::Toggle, window, cx));
        assert_eq!(app.history_ui.expanded.as_ref(), Some(&newest.id));
        assert!(app.history_key(HistoryKey::FailedOnly, window, cx));
        assert!(app.shown_history().iter().all(|e| !e.succeeded));
        assert!(app.history_key(HistoryKey::FailedOnly, window, cx));
        assert!(app.history_key(HistoryKey::Close, window, cx));
        assert_eq!(app.history_ui.expanded, None);
        {
            use super::object_menu::{HistoryCommand, MenuCommand};
            let tabs = app.tabs.len();
            let sql = newest.sql_text.clone();
            app.run_menu_command(
                MenuCommand::History(sql.clone(), HistoryCommand::Copy),
                window,
                cx,
            );
            assert_eq!(
                cx.read_from_clipboard().and_then(|c| c.text()),
                Some(sql.clone())
            );
            app.run_menu_command(
                MenuCommand::History(sql.clone(), HistoryCommand::Open),
                window,
                cx,
            );
            assert_eq!(app.tabs.len(), tabs + 1);
            assert_eq!(app.tabs.last().unwrap().sql, sql);
            app.close_tab(app.tabs.len() - 1, window, cx);
            app.show_result_tab(ResultTab::History);
        }
        let tabs = app.tabs.len();
        assert!(app.history_key(HistoryKey::Open, window, cx));
        assert_eq!(app.tabs.len(), tabs + 1);
        assert_eq!(app.tabs.last().unwrap().sql, newest.sql_text);
    });
    draw(&mut cx);

    // Explorer, object properties, export.
    app.update(&mut cx, |app, _| app.load_catalog());
    wait_until(&mut cx, &app, "catalog", |app, _| !app.catalog_loading);
    let table = app.read_with(&cx, |app, _| {
        app.schema_index
            .borrow()
            .objects
            .iter()
            .find(|o| o.name == "ui_t")
            .cloned()
            .expect("the new table is listed")
    });
    let selected = table.clone();
    app.update_in(&mut cx, |app, window, cx| {
        app.select_object(selected, window, cx)
    });
    wait_until(&mut cx, &app, "object detail", |app, _| {
        app.object_detail.is_some()
    });
    app.read_with(&cx, |app, _| {
        let info = app.object_detail.as_ref().unwrap().info.as_ref().unwrap();
        assert_eq!(info.columns.len(), 2);
    });
    draw(&mut cx);
    // The right-click scripts read the key from the server and open a tab;
    // the CREATE script comes from the server too.
    for (script, title) in [
        (crate::scripts::Script::Update, "ui_t_update.sql"),
        (crate::scripts::Script::Delete, "ui_t_delete.sql"),
    ] {
        let object = table.clone();
        app.update_in(&mut cx, |app, window, cx| {
            app.run_menu_command(
                super::object_menu::MenuCommand::Script(object, script),
                window,
                cx,
            );
        });
        wait_until(&mut cx, &app, title, |app, _| {
            app.tabs.iter().any(|t| t.title == title)
        });
        app.read_with(&cx, |app, _| {
            let tab = app.tabs.iter().find(|t| t.title == title).unwrap();
            assert!(tab.sql.contains("WHERE id = 0"), "{}", tab.sql);
            assert_eq!(app.active_rail, RailSection::Sql);
        });
    }
    // Opening the table in the tree lists its columns, key and indexes.
    let opened = table.clone();
    app.update(&mut cx, |app, cx| app.toggle_table(&opened, cx));
    wait_until(&mut cx, &app, "table parts", |app, _| {
        matches!(app.table_tree.parts.get(&table.oid), Some(Ok(_)))
    });
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        let Some(Ok(info)) = app.table_tree.parts.get(&table.oid) else {
            unreachable!()
        };
        assert_eq!(info.columns.len(), 2);
        assert!(info.indexes.iter().any(|(n, _)| n == "ui_t_pkey"));
    });
    let object = table.clone();
    app.update_in(&mut cx, |app, window, cx| {
        app.run_menu_command(
            super::object_menu::MenuCommand::Child(
                object,
                crate::scripts::ChildKind::Column,
                "name".into(),
                "text".into(),
                crate::scripts::ChildScript::DistinctValues,
            ),
            window,
            cx,
        );
    });
    app.read_with(&cx, |app, _| {
        let tab = app.tabs.last().unwrap();
        assert_eq!(tab.title, "name_distinct_values.sql");
        assert!(tab.sql.contains("GROUP BY name"));
    });
    // The alter column dialog starts from the column as it is, writes only
    // what changed, and the table reads back with the change.
    let object = table.clone();
    app.update_in(&mut cx, |app, window, cx| {
        app.run_menu_command(
            super::object_menu::MenuCommand::AlterColumn(object, "name".into()),
            window,
            cx,
        );
        let dialog = app.ddl_dialog.as_ref().expect("the dialog");
        assert_eq!(dialog.kind(), super::ddl_dialog::DialogKind::AlterColumn);
        assert_eq!(dialog.sql_for_test(cx).unwrap_err(), "Nothing changed.");
        dialog.set_column_change("varchar(40)", "shown in reports", window, cx);
        let sql = dialog.sql_for_test(cx).unwrap();
        assert!(sql.contains("ALTER COLUMN name TYPE varchar(40)"), "{sql}");
        assert!(sql.contains("COMMENT ON COLUMN public.ui_t.name"), "{sql}");
        app.finish_ddl_dialog(true, window, cx);
    });
    wait_until(&mut cx, &app, "the column change", |app, _| {
        app.running.is_none()
    });
    app.read_with(&cx, |app, _| assert_eq!(app.last_error, None));
    let oid = table.oid;
    app.update(&mut cx, |app, _| app.load_table_parts(oid));
    wait_until(&mut cx, &app, "the changed column", |app, _| {
        matches!(app.table_tree.parts.get(&oid), Some(Ok(info))
            if info.columns[1].type_name == "character varying(40)")
    });
    app.read_with(&cx, |app, _| {
        let Some(Ok(info)) = app.table_tree.parts.get(&oid) else {
            unreachable!()
        };
        assert_eq!(info.columns[1].comment, "shown in reports");
    });
    let object = table.clone();
    app.update_in(&mut cx, |app, window, cx| {
        app.run_menu_command(
            super::object_menu::MenuCommand::Definition(object),
            window,
            cx,
        );
    });
    wait_until(&mut cx, &app, "the CREATE script", |app, _| {
        app.tabs.iter().any(|t| t.title == "ui_t_create.sql")
    });
    app.read_with(&cx, |app, _| {
        let tab = app
            .tabs
            .iter()
            .find(|t| t.title == "ui_t_create.sql")
            .unwrap();
        assert!(
            tab.sql.to_ascii_uppercase().contains("CREATE TABLE"),
            "{}",
            tab.sql
        );
    });
    draw(&mut cx);
    run_and_wait(&mut cx, &app, "SELECT * FROM ui_t");
    app.update(&mut cx, |app, cx| app.export_results(false, cx));
    assert_eq!(
        std::fs::read_dir(dir.path().join("data/exports"))
            .unwrap()
            .count(),
        1
    );

    // A whole table goes out as CSV, and a file with reordered columns comes
    // back into the right ones.
    let exported = dir.path().join("ui_t.csv");
    app.update(&mut cx, |app, cx| {
        app.export_table(&table, exported.clone(), &Default::default(), cx)
    });
    wait_until(&mut cx, &app, "table export", |app, _| {
        app.messages.iter().any(|m| m.starts_with("Exported "))
    });
    let csv = std::fs::read_to_string(&exported).unwrap();
    assert!(csv.starts_with("id,name\n"), "{csv}");
    assert!(csv.contains("1,changed-by-test"), "{csv}");
    #[cfg(unix)]
    {
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(&exported).unwrap().permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);
    }
    let incoming = dir.path().join("in.csv");
    std::fs::write(&incoming, "name,id\ngamma,3\n").unwrap();
    app.update(&mut cx, |app, cx| {
        let mode = std::mem::replace(&mut app.access_mode, AccessMode::Read);
        app.import_table(&table, incoming.clone(), &Default::default(), cx);
        assert!(app.messages.last().unwrap().contains("READ to WRITE"));
        app.access_mode = mode;
        app.import_table(&table, incoming.clone(), &Default::default(), cx);
    });
    wait_until(&mut cx, &app, "table import", |app, _| {
        app.messages.iter().any(|m| m.contains("Imported 1 row(s)"))
    });
    run_and_wait(&mut cx, &app, "SELECT name FROM ui_t WHERE id = 3");
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("gamma"));

    // The import and export dialog previews its COPY statement; its options
    // pick columns, filter rows and change the format both ways.
    let object = table.clone();
    app.update_in(&mut cx, |app, window, cx| {
        app.run_menu_command(super::object_menu::MenuCommand::Export(object), window, cx);
        let dialog = app.ddl_dialog.as_ref().expect("the export dialog");
        assert_eq!(dialog.kind(), super::ddl_dialog::DialogKind::ExportData);
        assert_eq!(
            dialog.sql_for_test(cx).unwrap(),
            "COPY (SELECT * FROM \"public\".\"ui_t\") TO STDOUT WITH (FORMAT csv, HEADER true)"
        );
        app.close_ddl_dialog(cx);
    });
    let some = dir.path().join("some.csv");
    let options = crate::copy_options::CopyOptions {
        delimiter: ";".into(),
        columns: vec!["name".into(), "id".into()],
        filter: "id = 3".into(),
        ..Default::default()
    };
    app.update(&mut cx, |app, cx| {
        app.export_table(&table, some.clone(), &options, cx)
    });
    wait_until(&mut cx, &app, "filtered export", |app, _| {
        app.messages.iter().any(|m| m.ends_with("some.csv"))
    });
    assert_eq!(
        std::fs::read_to_string(&some).unwrap(),
        "name;id\ngamma;3\n"
    );
    let tabbed = dir.path().join("in.txt");
    std::fs::write(&tabbed, "4\tdelta\n5\t\\N\n").unwrap();
    let options = crate::copy_options::CopyOptions {
        format: crate::copy_options::CopyFormat::Text,
        header: false,
        columns: vec!["id".into(), "name".into()],
        ..Default::default()
    };
    app.update(&mut cx, |app, cx| {
        app.import_table(&table, tabbed.clone(), &options, cx)
    });
    wait_until(&mut cx, &app, "text import", |app, _| {
        app.messages.iter().any(|m| m.contains("Imported 2 row(s)"))
    });
    run_and_wait(
        &mut cx,
        &app,
        "SELECT name, name IS NULL FROM ui_t WHERE id IN (4, 5) ORDER BY id",
    );
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("delta"));
    assert_eq!(cell(&cx, &app, 1, 1).as_deref(), Some("t"));

    // Filtered rows: a checked SELECT that opens in a tab and runs, even in
    // READ mode; a second statement in the filter is refused.
    let object = table.clone();
    let mode = app.update_in(&mut cx, |app, window, cx| {
        app.run_menu_command(super::object_menu::MenuCommand::Filter(object), window, cx);
        let dialog = app.ddl_dialog.as_mut().expect("the filter dialog");
        assert_eq!(dialog.kind(), super::ddl_dialog::DialogKind::FilterRows);
        assert_eq!(
            dialog.sql_for_test(cx).unwrap(),
            "SELECT *\nFROM \"public\".\"ui_t\"\nLIMIT 1000;\n"
        );
        dialog.set_filter("true; DROP TABLE ui_t", &[], "", window, cx);
        assert!(dialog.sql_for_test(cx).is_err());
        dialog.set_filter("id >= 3", &["id", "id"], "2", window, cx);
        assert_eq!(
            dialog.sql_for_test(cx).unwrap(),
            "SELECT *\nFROM \"public\".\"ui_t\"\nWHERE id >= 3\nORDER BY id DESC\nLIMIT 2;\n"
        );
        let mode = std::mem::replace(&mut app.access_mode, AccessMode::Read);
        app.finish_ddl_dialog(true, window, cx);
        assert!(app.ddl_dialog.is_none());
        mode
    });
    wait_until(&mut cx, &app, "filtered rows", |app, _| {
        app.running.is_none()
    });
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("5"));
    assert_eq!(cell(&cx, &app, 1, 0).as_deref(), Some("4"));
    app.update(&mut cx, |app, _| app.access_mode = mode);

    // Roles and extensions open under the schemas, with scripts on each.
    app.update(&mut cx, |app, cx| {
        use super::server_tree::ServerGroup;
        app.toggle_server_group(ServerGroup::Roles, cx);
        app.toggle_server_group(ServerGroup::Extensions, cx);
        app.toggle_server_group(ServerGroup::Types, cx);
    });
    wait_until(&mut cx, &app, "roles, extensions and types", |app, _| {
        matches!(app.server_tree.roles, Some(Ok(_)))
            && matches!(app.server_tree.extensions, Some(Ok(_)))
            && matches!(app.server_tree.types, Some(Ok(_)))
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        use super::object_menu::MenuCommand;
        use crate::scripts::{ExtensionScript, RoleScript};
        let Some(Ok(roles)) = &app.server_tree.roles else {
            unreachable!()
        };
        assert!(roles.iter().all(|r| !r.name.starts_with("pg_")));
        let me = roles
            .first()
            .expect("at least the connecting role")
            .name
            .clone();
        let Some(Ok(exts)) = &app.server_tree.extensions else {
            unreachable!()
        };
        let plpgsql = exts.iter().find(|e| e.name == "plpgsql").expect("plpgsql");
        assert!(plpgsql.installed.is_some());
        app.run_menu_command(
            MenuCommand::Role(me.clone(), RoleScript::Privileges),
            window,
            cx,
        );
        assert!(
            app.tabs
                .last()
                .unwrap()
                .title
                .ends_with("_table_privileges.sql")
        );
        app.run_menu_command(
            MenuCommand::Extension("plpgsql".into(), ExtensionScript::Objects),
            window,
            cx,
        );
        assert!(app.tabs.last().unwrap().sql.contains("'plpgsql'"));
        let Some(Ok(types)) = &app.server_tree.types else {
            unreachable!()
        };
        let mood = types
            .iter()
            .find(|t| t.name == "ui_mood")
            .expect("the enum")
            .clone();
        assert_eq!(mood.labels, ["low", "high"]);
        app.run_menu_command(
            MenuCommand::Type(mood, crate::scripts::TypeScript::AddValue),
            window,
            cx,
        );
        assert!(app.tabs.last().unwrap().sql.contains(
            "ALTER TYPE public.ui_mood ADD VALUE IF NOT EXISTS 'new_value' AFTER 'high'"
        ));
        for _ in 0..3 {
            app.close_tab(app.tabs.len() - 1, window, cx);
        }
    });

    // Dashboard and activity come from the second connection.
    app.update(&mut cx, |app, cx| app.open_dba_tab(DbaTab::Dashboard, cx));
    wait_until(&mut cx, &app, "dashboard", |app, _| {
        app.dba.dash.has_data() && app.dba.dash.panels.len() == crate::dashboard::PANELS.len()
    });
    // A second sample makes the first point on the graphs.
    app.update(&mut cx, |app, _| app.refresh_dashboard());
    wait_until(&mut cx, &app, "dashboard graphs", |app, _| {
        app.dba.dash.history.len() >= 1
    });
    app.read_with(&cx, |app, _| {
        let dash = &app.dba.dash;
        assert!(dash.error.is_none(), "{:?}", dash.error);
        let p = dash.history.latest().unwrap();
        assert!(p.commits >= 0.0 && p.hits >= 0.0, "{p:?}");
        for (key, data) in &dash.panels {
            assert!(
                !matches!(data, super::dashboard_view::PanelData::Error(_)),
                "panel {key}: {data:?}"
            );
        }
    });
    app.update(&mut cx, |app, cx| app.open_dba_tab(DbaTab::Activity, cx));
    wait_until(&mut cx, &app, "activity", |app, _| {
        !app.dba.sessions.activity.is_empty()
    });

    // A running statement shows on the Activity tab and is cancelled from
    // its own row.
    set_sql(&mut cx, &app, "SELECT pg_sleep(30) AS from_activity_tab");
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Dashboard;
        app.access_mode = AccessMode::Write;
        app.run_active_sql(cx);
    });
    let mut sleeper = None;
    for _ in 0..100 {
        app.update(&mut cx, |app, _| {
            app.dba.sessions.last_read = None;
            app.refresh_sessions();
        });
        wait_until(&mut cx, &app, "activity reply", |app, _| {
            !app.dba.sessions.in_flight
        });
        sleeper = app.read_with(&cx, |app, _| {
            app.dba
                .sessions
                .activity
                .iter()
                .find(|s| s.state == "active" && s.query.contains("from_activity_tab"))
                .map(|s| s.pid)
        });
        if sleeper.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let pid = sleeper.expect("the running statement is listed");
    draw(&mut cx);
    // Its right-click menu copies the process id and opens the query.
    app.update_in(&mut cx, |app, window, cx| {
        use super::object_menu::SessionCommand;
        app.run_session_command(pid, SessionCommand::CopyPid, window, cx);
        let copied = cx.read_from_clipboard().and_then(|c| c.text());
        assert_eq!(copied, Some(pid.to_string()));
        let tabs = app.tabs.len();
        app.run_session_command(pid, SessionCommand::OpenQuery, window, cx);
        assert_eq!(app.tabs.len(), tabs + 1);
        assert!(app.tabs.last().unwrap().sql.contains("from_activity_tab"));
        app.close_tab(app.tabs.len() - 1, window, cx);
        app.active_rail = RailSection::Dashboard;
    });
    let row = cx
        .debug_bounds(Box::leak(format!("activity-row-{pid}").into_boxed_str()))
        .expect("the session has a row");
    cx.simulate_click(row.center(), gpui_kit::Modifiers::none());
    draw(&mut cx);
    assert_eq!(
        app.read_with(&cx, |a, _| a.dba.sessions.expanded),
        Some(pid),
        "clicking a row opens its details"
    );
    // WRITE can cancel but not terminate.
    assert!(
        cx.debug_bounds(Box::leak(
            format!("activity-terminate-{pid}").into_boxed_str()
        ))
        .is_none()
    );
    let cancel = cx
        .debug_bounds(Box::leak(format!("activity-cancel-{pid}").into_boxed_str()))
        .expect("an active session can be cancelled");
    cx.simulate_click(cancel.center(), gpui_kit::Modifiers::none());
    wait_until(&mut cx, &app, "cancel from the row", |app, _| {
        app.running.is_none()
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(
            app.dba.sessions.expanded,
            Some(pid),
            "the button is not a row click"
        );
        assert!(
            app.dba
                .log
                .iter()
                .any(|l| l.contains(&format!("pg_cancel_backend({pid})"))),
            "{:?}",
            app.dba.log
        );
    });
    // The row click focused the table, so its keys work: Esc hides the
    // query, Enter shows it again, E opens it in the editor, laid out.
    cx.simulate_keystrokes("escape");
    assert_eq!(app.read_with(&cx, |a, _| a.dba.sessions.expanded), None);
    cx.simulate_keystrokes("enter");
    assert_eq!(
        app.read_with(&cx, |a, _| a.dba.sessions.expanded),
        Some(pid)
    );
    let tabs = app.read_with(&cx, |a, _| a.tabs.len());
    cx.simulate_keystrokes("e");
    app.update(&mut cx, |app, _| {
        assert_eq!(app.tabs.len(), tabs + 1);
        let tab = app.tabs.last().unwrap();
        assert_eq!(tab.title, format!("pid_{pid}.sql"));
        assert_eq!(tab.sql, "SELECT pg_sleep(30) AS from_activity_tab");
        assert_eq!(app.active_rail, RailSection::Sql);
        app.active_rail = RailSection::Dashboard;
    });

    // A running query can be cancelled.
    set_sql(&mut cx, &app, "SELECT pg_sleep(30)");
    app.update(&mut cx, |app, cx| app.run_active_sql(cx));
    std::thread::sleep(Duration::from_millis(300));
    app.update(&mut cx, |app, cx| app.cancel_running(cx));
    wait_until(&mut cx, &app, "cancel", |app, _| app.running.is_none());

    // The notebook runs its cells in order.
    app.update(&mut cx, |app, cx| app.run_all_notebook_cells(cx));
    wait_until(&mut cx, &app, "notebook", |app, _| {
        app.running.is_none() && app.notebook_queue.is_empty()
    });
    app.read_with(&cx, |app, _| {
        let sql: Vec<_> = app.notebook.cells.iter().filter(|c| c.is_sql()).collect();
        for (n, cell) in sql.iter().enumerate() {
            assert!(
                matches!(cell.status, CellRunStatus::Ok { .. }),
                "{:?}",
                cell.status
            );
            // Each cell keeps its own rows and run number, like VS Code.
            let out = cell.output.as_ref().expect("an output");
            assert!(!out.columns.is_empty() && out.rows.len() <= crate::notebook::OUTPUT_ROWS);
            assert_eq!(cell.exec.map(|e| e as usize), Some(n + 1));
        }
        assert_eq!(sql[0].output.as_ref().unwrap().columns[0], "db");
        // Outputs never reach the saved file.
        let saved = app.notebook.to_pgsql_string_sanitized().unwrap();
        assert!(!saved.contains("started_at\":") && !saved.contains("\"output"));
    });
    // The results panel charts, transposes, sums and pivots its rows too.
    for mode in super::result_view::ResultMode::ALL {
        app.update(&mut cx, |app, _| {
            app.result_views.entry(None).or_default().mode = mode;
            app.active_result_tab = ResultTab::Results;
            app.panel_open = true;
        });
        draw(&mut cx);
    }
    app.update(&mut cx, |app, cx| {
        let out = app
            .active_snapshot(cx)
            .expect("a snapshot of the panel's rows");
        assert!(!out.columns.is_empty());
        // The snapshot is cached until the results change.
        assert!(std::rc::Rc::ptr_eq(&out, &app.active_snapshot(cx).unwrap()));
        app.result_views.entry(None).or_default().mode = super::result_view::ResultMode::Table;
    });
    // A failing cell shows its error and stops the rest.
    app.update_in(&mut cx, |app, window, cx| {
        app.notebook.cells[1].cell.value = "SELECT * FROM ui_missing_nb".into();
        app.select_notebook_cell(1, window, cx);
        app.run_all_notebook_cells(cx);
    });
    wait_until(&mut cx, &app, "failing notebook", |app, _| {
        app.running.is_none() && app.notebook_queue.is_empty()
    });
    app.read_with(&cx, |app, _| {
        assert!(matches!(&app.notebook.cells[1].status, CellRunStatus::Error(m) if m.contains("ui_missing_nb")));
        assert!(app.notebook.cells[1].output.is_none());
        assert_eq!(app.notebook.cells[2].status, CellRunStatus::Idle);
    });
    visit_every_screen(&mut cx, &app);
    run_and_wait(&mut cx, &app, "DROP TABLE ui_t; DROP TYPE ui_mood");

    // Databases: the dialogs' SQL creates and alters one, the explorer lists
    // it and switches to it and back, and its Drop script removes it.
    use crate::ddl_access::{AlterDatabase, CreateDatabase, alter_database, create_database};
    use crate::scripts::{ServerDatabaseScript, server_database_script};
    let home = app.read_with(&cx, |app, _| app.database_name());
    run_and_wait(
        &mut cx,
        &app,
        "DROP DATABASE IF EXISTS ui_db_tmp; DROP DATABASE IF EXISTS ui_db_tmp2",
    );
    let create = create_database(&CreateDatabase {
        name: "ui_db_tmp".into(),
        encoding: "UTF8".into(),
        locale: "C".into(),
        connection_limit: "3".into(),
        comment: "made by the ui test".into(),
        ..Default::default()
    })
    .unwrap();
    run_and_wait(&mut cx, &app, &create);
    app.read_with(&cx, |app, _| assert_eq!(app.last_error, None));
    // The databases are open under the connection from the start.
    app.read_with(&cx, |app, _| assert!(app.server_tree.databases_open));
    app.update(&mut cx, |app, _| {
        app.load_server_group(ServerGroup::Databases)
    });
    // The list refreshes in place, so wait for the new database to show up.
    wait_until(
        &mut cx,
        &app,
        "databases",
        |app, _| matches!(&app.server_tree.databases, Some(Ok(l)) if l.iter().any(|d| d.name == "ui_db_tmp")),
    );
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        let Some(Ok(list)) = &app.server_tree.databases else {
            unreachable!()
        };
        let made = list.iter().find(|d| d.name == "ui_db_tmp").expect("listed");
        assert_eq!(made.connection_limit, 3);
        assert_eq!(made.encoding, "UTF8");
        assert_eq!(made.collate, "C");
        assert_eq!(made.comment, "made by the ui test");
        assert!(
            list.iter()
                .any(|d| d.name == home && d.size_bytes.is_some())
        );
        // Templates come last.
        let first_template = list.iter().position(|d| d.is_template).unwrap();
        assert!(list[first_template..].iter().all(|d| d.is_template));
    });
    let alter = alter_database(&AlterDatabase {
        name: "ui_db_tmp".into(),
        rename_to: "ui_db_tmp2".into(),
        connection_limit: "-1".into(),
        ..Default::default()
    })
    .unwrap();
    run_and_wait(&mut cx, &app, &alter);
    app.read_with(&cx, |app, _| assert_eq!(app.last_error, None));

    app.update(&mut cx, |app, cx| app.switch_database("ui_db_tmp2", cx));
    wait_until(&mut cx, &app, "the other database", |app, _| {
        app.live().is_some()
            && !app.catalog_loading
            && matches!(app.server_tree.databases, Some(Ok(_)))
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.database_name(), "ui_db_tmp2");
        assert!(app.connection_label().starts_with("local/ui_db_tmp2"));
        assert!(app.server_tree.databases_open);
        // The mode chosen for the connection is still on.
        assert_eq!(app.access_mode, AccessMode::Write);
    });
    // A tool for the open database opens at once, one for another database
    // after switching to it.
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.open_database_tool("ui_db_tmp2", DatabaseTool::Notebook, window, cx);
        assert_eq!(app.active_rail, RailSection::Notebooks);
        assert_eq!(app.notebook.path, None);
        app.open_database_tool(&home, DatabaseTool::Psql, window, cx);
        assert!(app.live().is_none());
    });
    wait_until(&mut cx, &app, "back home", |app, _| {
        app.live().is_some() && !app.catalog_loading
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.database_name(), home);
        assert_eq!(app.database_override, None);
        assert_eq!(app.active_rail, RailSection::Sql);
        assert_eq!(app.active_result_tab, ResultTab::Psql);
        assert!(app.psql.is_some() || app.psql_error.is_some());
        assert_eq!(app.access_mode, AccessMode::Write);
    });
    app.update(&mut cx, |app, _| app.stop_psql());
    run_and_wait(
        &mut cx,
        &app,
        &server_database_script(ServerDatabaseScript::Drop, "ui_db_tmp2"),
    );
    app.read_with(&cx, |app, _| assert_eq!(app.last_error, None));

    // The Configuration tab lists pg_settings and writes ALTER SYSTEM
    // scripts that change and reset a setting.
    app.update(&mut cx, |app, cx| app.open_dba_tab(DbaTab::Config, cx));
    wait_until(&mut cx, &app, "settings", |app, _| {
        app.dba.config.data.loaded
    });
    app.read_with(&cx, |app, _| {
        let c = &app.dba.config;
        assert_eq!(c.data.error, None);
        let work_mem = c
            .data
            .settings
            .iter()
            .find(|s| s.name == "work_mem")
            .unwrap();
        assert_eq!(work_mem.unit, "kB");
        assert!(work_mem.per_session());
        assert!(c.data.settings.iter().any(|s| s.read_only()));
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.dba
            .config
            .search
            .update(cx, |input, cx| input.set_value("work_mem", window, cx));
        // set_value does not emit a change; typing does.
        app.dba.config.needle = "work_mem".into();
    });
    app.read_with(&cx, |app, _| {
        let shown = app.dba.config.shown();
        assert!(!shown.is_empty() && shown.iter().all(|s| s.matches("work_mem")));
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.open_config_script("work_mem", ConfigScript::SetSession, window, cx)
    });
    app.read_with(&cx, |app, cx| {
        let sql = app.editor.read(cx).value().to_string();
        assert!(sql.contains("SET work_mem = '4096';"), "{sql}");
    });
    let mut changed = app.read_with(&cx, |app, _| {
        app.dba
            .config
            .data
            .settings
            .iter()
            .find(|s| s.name == "work_mem")
            .cloned()
            .unwrap()
    });
    changed.value = "8MB".into();
    let set = config_script(ConfigScript::AlterSystem, &changed, "x").unwrap();
    run_and_wait(&mut cx, &app, &set);
    app.read_with(&cx, |app, _| assert_eq!(app.last_error, None));
    app.update(&mut cx, |app, _| app.refresh_settings());
    wait_until(&mut cx, &app, "the changed setting", |app, _| {
        app.dba
            .config
            .data
            .settings
            .iter()
            .any(|s| s.name == "work_mem" && s.value == "8192")
    });
    app.update(&mut cx, |app, cx| {
        app.dba.config.filter = SettingsFilter::Changed;
        cx.notify();
    });
    app.read_with(&cx, |app, _| {
        let s = app.dba.config.shown();
        assert!(s.iter().all(|s| s.changed()));
        assert_eq!(s[0].source, "configuration file");
    });
    let reset = config_script(ConfigScript::ResetSystem, &changed, "x").unwrap();
    run_and_wait(&mut cx, &app, &reset);
    app.read_with(&cx, |app, _| assert_eq!(app.last_error, None));
    app.update(&mut cx, |app, cx| {
        app.dba.config.filter = SettingsFilter::All;
        app.reload_config(cx);
    });
    wait_until(&mut cx, &app, "the reload", |app, _| {
        app.dba.log.iter().any(|l| l.contains("pg_reload_conf"))
    });
    wait_until(&mut cx, &app, "the reset setting", |app, _| {
        !app.dba.config.in_flight
            && app
                .dba
                .config
                .data
                .settings
                .iter()
                .any(|s| s.name == "work_mem" && s.value == "4096")
    });
    app.read_with(&cx, |app, _| {
        assert!(
            app.dba
                .log
                .iter()
                .any(|l| l.starts_with("Done: SELECT pg_reload_conf"))
        );
    });
    app.update(&mut cx, |app, cx| app.open_dba_tab(DbaTab::Dashboard, cx));

    // Publications list in the explorer, and their CREATE script rebuilds
    // one after a drop.
    run_and_wait(
        &mut cx,
        &app,
        "DROP PUBLICATION IF EXISTS ui_pub; CREATE TABLE IF NOT EXISTS ui_pub_t (id int PRIMARY KEY); \
         CREATE PUBLICATION ui_pub FOR TABLE public.ui_pub_t WITH (publish = 'insert')",
    );
    app.read_with(&cx, |app, _| assert_eq!(app.last_error, None));
    app.update(&mut cx, |app, cx| {
        app.toggle_server_group(ServerGroup::Publications, cx)
    });
    let find_pub =
        |app: &NexqlDesktopApp| match app.server_tree.objects.get(&ServerObjectKind::Publication) {
            Some(Ok(list)) => list.iter().find(|p| p.name == "ui_pub").cloned(),
            _ => None,
        };
    wait_until(&mut cx, &app, "the publication", |app, _| {
        find_pub(app).is_some()
    });
    let publication = app.read_with(&cx, |app, _| find_pub(app).unwrap());
    assert_eq!(publication.items, ["public.ui_pub_t"]);
    for s in [ServerObjectScript::Drop, ServerObjectScript::Create] {
        app.update_in(&mut cx, |app, window, cx| {
            app.run_menu_command(
                MenuCommand::ServerObject(publication.clone(), s),
                window,
                cx,
            )
        });
        let sql = app.read_with(&cx, |app, cx| app.editor.read(cx).value().to_string());
        run_and_wait(&mut cx, &app, &sql);
        app.read_with(&cx, |app, _| assert_eq!(app.last_error, None, "{sql}"));
    }
    app.update(&mut cx, |app, _| {
        app.load_server_group(ServerGroup::Publications)
    });
    wait_until(&mut cx, &app, "the rebuilt publication", |app, _| {
        find_pub(app).is_some_and(|p| p == publication)
    });
    run_and_wait(
        &mut cx,
        &app,
        "DROP PUBLICATION ui_pub; DROP TABLE ui_pub_t",
    );
    app.update(&mut cx, |app, cx| {
        app.toggle_server_group(ServerGroup::Publications, cx)
    });

    // The Object panel lists dependencies both ways and opens a view from
    // its table's list.
    run_and_wait(
        &mut cx,
        &app,
        "CREATE TABLE ui_dep_t (id int PRIMARY KEY); CREATE VIEW ui_dep_v AS SELECT id FROM ui_dep_t",
    );
    app.update(&mut cx, |app, _| app.load_catalog());
    let find_obj = |app: &NexqlDesktopApp, name: &str| {
        app.schema_index
            .borrow()
            .objects
            .iter()
            .find(|o| o.name == name)
            .cloned()
    };
    wait_until(&mut cx, &app, "the new view", |app, _| {
        find_obj(app, "ui_dep_v").is_some()
    });
    let table = app.read_with(&cx, |app, _| find_obj(app, "ui_dep_t").unwrap());
    app.update_in(&mut cx, |app, window, cx| {
        app.select_object(table, window, cx)
    });
    wait_until(&mut cx, &app, "the dependencies", |app, _| {
        app.object_detail
            .as_ref()
            .is_some_and(|d| !d.dependencies.is_empty())
    });
    let view_oid = app.read_with(&cx, |app, _| find_obj(app, "ui_dep_v").unwrap().oid);
    app.read_with(&cx, |app, _| {
        let deps = &app.object_detail.as_ref().unwrap().dependencies;
        let view = deps
            .iter()
            .find(|d| !d.depends_on && d.kind == "view")
            .expect("the view is listed");
        assert_eq!(view.identity, "public.ui_dep_v");
        assert_eq!(view.relation, Some(view_oid));
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.perform_action(
            crate::palette::PaletteAction::OpenObject(view_oid),
            window,
            cx,
        )
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.selected_object.as_ref().map(|o| o.oid), Some(view_oid))
    });
    run_and_wait(&mut cx, &app, "DROP TABLE ui_dep_t CASCADE");

    // Schema diff compares two schemas, scripts the target toward the
    // source, and after the script runs only the commented-out drops are
    // left. The second compare reads the source over another saved
    // connection.
    run_and_wait(
        &mut cx,
        &app,
        "CREATE SCHEMA ui_diff_src; CREATE SCHEMA ui_diff_tgt; \
         CREATE TABLE ui_diff_src.items (id bigint PRIMARY KEY, name text NOT NULL, price numeric(12,2) DEFAULT 0); \
         CREATE TABLE ui_diff_src.tags (tag text, item_id bigint); \
         CREATE TABLE ui_diff_tgt.items (id bigint, name text, legacy int); \
         CREATE TABLE ui_diff_tgt.old (x int)",
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.open_dba_tab(DbaTab::SchemaDiff, cx);
        let d = &app.dba.diff;
        d.source_schema
            .update(cx, |i, cx| i.set_value("ui_diff_src", window, cx));
        d.target_schema
            .update(cx, |i, cx| i.set_value("ui_diff_tgt", window, cx));
        app.run_schema_diff(cx);
        assert!(app.dba.diff.running);
    });
    wait_until(&mut cx, &app, "schema diff", |app, _| !app.dba.diff.running);
    app.read_with(&cx, |app, _| {
        let Some(Ok(c)) = &app.dba.diff.result else {
            panic!(
                "{:?}",
                app.dba.diff.result.as_ref().map(|r| r.as_ref().err())
            )
        };
        // items differs, tags is only in the source, old only in the target.
        assert_eq!(c.counts(), [1, 1, 1, 0]);
        assert!(app.dba.diff.open.contains("items"));
        assert_eq!(c.target.place, format!("local / {database}"));
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.open_schema_diff_script(window, cx)
    });
    app.read_with(&cx, |app, cx| {
        let sql = app.editor.read(cx).value().to_string();
        assert!(
            sql.contains("CREATE TABLE \"ui_diff_tgt\".\"tags\""),
            "{sql}"
        );
        assert!(
            sql.contains("ADD COLUMN \"price\" numeric(12,2) DEFAULT 0;"),
            "{sql}"
        );
        assert!(sql.contains("--   DROP COLUMN \"legacy\";"), "{sql}");
        assert!(!sql.contains("does not parse"), "{sql}");
    });
    app.update(&mut cx, |app, cx| app.run_active_sql(cx));
    wait_until(&mut cx, &app, "the diff script", |app, _| {
        app.running.is_none()
    });
    app.update(&mut cx, |app, cx| {
        app.dba.diff.source_profile = Some("locked".into());
        app.run_schema_diff(cx);
    });
    wait_until(&mut cx, &app, "schema diff again", |app, _| {
        !app.dba.diff.running
    });
    app.read_with(&cx, |app, _| {
        let Some(Ok(c)) = &app.dba.diff.result else {
            panic!(
                "{:?}",
                app.dba.diff.result.as_ref().map(|r| r.as_ref().err())
            )
        };
        assert_eq!(c.source.place, format!("locked / {database}"));
        // tags now matches; items differs only by the column left to drop.
        assert_eq!(c.counts(), [1, 0, 1, 1]);
        let items = c.tables.iter().find(|t| t.name == "items").unwrap();
        let left: Vec<_> = crate::schema_compare::parts(items)
            .into_iter()
            .filter(|p| p.presence != crate::schema_compare::Presence::Identical)
            .map(|p| p.name)
            .collect();
        assert_eq!(left, ["legacy"]);
    });
    run_and_wait(
        &mut cx,
        &app,
        "DROP SCHEMA ui_diff_src, ui_diff_tgt CASCADE",
    );

    // Switching connection drops results and returns to READ, and a read-only
    // profile cannot be switched.
    app.update(&mut cx, |app, cx| app.connect_profile("locked", cx));
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.access_mode, AccessMode::Read);
        assert!(app.table.read(cx).delegate().results().is_empty());
        assert!(app.live().is_none());
    });
    wait_until(&mut cx, &app, "second connection", |app, _| {
        app.live().is_some()
    });
    app.update(&mut cx, |app, cx| app.cycle_access_mode(cx));
    app.read_with(&cx, |app, _| assert_eq!(app.access_mode, AccessMode::Read));
}

#[gpui_kit::test]
fn account_settings_and_device_id_initialize_safely(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let settings_path = dir.path().join("settings.json");

    let saved = Settings {
        keymap_preset: "vim".to_string(),
        update_channel: UpdateChannel::Beta,
        ..Default::default()
    };
    saved.save(&settings_path).unwrap();

    let (reloaded, warn) = Settings::load(&settings_path);
    assert!(warn.is_none(), "{warn:?}");
    assert_eq!(reloaded.keymap_preset, "vim");
    assert_eq!(reloaded.update_channel, UpdateChannel::Beta);

    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.read_with(&cx, |app, _| {
        assert_eq!(app.account_tier, AccountTier::Free);
        assert!(uuid::Uuid::parse_str(&app.device_id).is_ok());
    });

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(dir.path().join("data").join("device_id"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    draw(&mut cx);
}

#[gpui_kit::test]
fn connection_groups_load_and_render_in_sidebar(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = r#"
[profiles.prod]
host = "prod.internal"
port = 5432
dbname = "app"
user = "reader"

[profiles.prod.desktop]
group = "Production"

[profiles.local]
host = "localhost"
port = 5432
dbname = "dev"
user = "postgres"
"#;
    let (app, mut cx) = open_app(cx, dir.path(), config, true, store());
    app.read_with(&cx, |app, _| {
        assert_eq!(
            app.profile_groups.get("prod").map(String::as_str),
            Some("Production")
        );
        assert_eq!(app.profile_groups.get("local"), None);
    });
    draw(&mut cx);
}

#[gpui_kit::test]
fn ddl_dialogs_hand_their_sql_to_the_editor(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());

    // Every dialog lays out, prefilled or not.
    for kind in [
        DialogKind::CreateTable,
        DialogKind::AlterTable,
        DialogKind::CreateIndex,
        DialogKind::CreateView,
        DialogKind::CreateSchema,
        DialogKind::AlterSchema,
        DialogKind::CreateSequence,
        DialogKind::AlterSequence,
        DialogKind::CreateFunction,
        DialogKind::CreateProcedure,
        DialogKind::CreateType,
        DialogKind::CreateRole,
        DialogKind::CreateTrigger,
        DialogKind::Grant,
        DialogKind::CreatePolicy,
    ] {
        app.update_in(&mut cx, |app, window, cx| {
            app.open_ddl_dialog(kind, "public", "orders", window, cx);
        });
        draw(&mut cx);
        app.read_with(&cx, |app, _| {
            assert_eq!(app.ddl_dialog.as_ref().map(|d| d.kind()), Some(kind));
        });
    }

    // The role, trigger, grant and policy dialogs start from what the menu
    // knew and build their statements.
    app.update_in(&mut cx, |app, window, cx| {
        use super::object_menu::MenuCommand;
        use crate::ddl_access::GrantObject;
        app.run_menu_command(
            MenuCommand::Dialog(DialogKind::CreateTrigger, "public".into(), "orders".into()),
            window,
            cx,
        );
        let dialog = app.ddl_dialog.as_ref().unwrap();
        let err = dialog.sql(cx).unwrap_err();
        assert!(err.contains("Trigger function"), "{err}");
        app.run_menu_command(
            MenuCommand::Grant(
                GrantObject::Function,
                "public".into(),
                "total".into(),
                "amount numeric".into(),
            ),
            window,
            cx,
        );
        let dialog = app.ddl_dialog.as_ref().unwrap();
        assert!(dialog.sql(cx).unwrap_err().contains("PUBLIC"));
        app.open_ddl_dialog(DialogKind::CreateRole, "", "", window, cx);
        let dialog = app.ddl_dialog.as_ref().unwrap();
        dialog.set_name("reporter", window, cx);
        let sql = app.ddl_dialog.as_ref().unwrap().sql(cx).unwrap();
        assert!(
            sql.contains("CREATE ROLE reporter WITH\n    LOGIN"),
            "{sql}"
        );
        // The view dialog writes a materialized view with its options.
        app.open_ddl_dialog(DialogKind::CreateView, "public", "order_totals", window, cx);
        app.ddl_dialog.as_mut().unwrap().set_materialized(
            true,
            "SELECT customer_id, sum(total) FROM orders GROUP BY 1",
            "",
            window,
            cx,
        );
        let sql = app.ddl_dialog.as_ref().unwrap().sql(cx).unwrap();
        assert_eq!(
            sql,
            "CREATE MATERIALIZED VIEW public.order_totals AS\nSELECT customer_id, sum(total) FROM orders GROUP BY 1\nWITH NO DATA;\n"
        );
        app.open_ddl_dialog(DialogKind::CreatePolicy, "public", "orders", window, cx);
        let err = app.ddl_dialog.as_ref().unwrap().sql(cx).unwrap_err();
        assert!(err.contains("Policy name"), "{err}");
        app.close_ddl_dialog(cx);
    });

    // Create table starts with an identity key and a text column.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_ddl_dialog(DialogKind::CreateTable, "public", "", window, cx);
        let dialog = app.ddl_dialog.as_ref().unwrap();
        assert!(dialog.sql(cx).unwrap_err().contains("Table name"));
        dialog.set_name("Order Lines", window, cx);
    });
    draw(&mut cx);
    let tabs_before = app.read_with(&cx, |app, _| app.tabs.len());
    app.update_in(&mut cx, |app, window, cx| {
        assert_eq!(app.access_mode, AccessMode::Read);
        // Run in READ mode only opens the tab: nothing is sent to a server.
        app.finish_ddl_dialog(true, window, cx);
    });
    app.read_with(&cx, |app, cx| {
        assert!(app.ddl_dialog.is_none());
        assert!(app.running.is_none());
        assert_eq!(app.tabs.len(), tabs_before + 1);
        assert_eq!(app.tabs[app.active_tab].title, "create_table.sql");
        let sql = app.editor.read(cx).value().to_string();
        assert!(sql.starts_with("CREATE TABLE public.\"Order Lines\" (\n"));
        assert!(sql.contains("id bigint GENERATED ALWAYS AS IDENTITY NOT NULL PRIMARY KEY"));
        assert!(
            app.messages
                .last()
                .unwrap()
                .contains("Switch from READ to WRITE")
        );
    });

    // Invalid input keeps the dialog open and says why.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_ddl_dialog(DialogKind::AlterTable, "public", "orders", window, cx);
        app.finish_ddl_dialog(false, window, cx);
    });
    app.read_with(&cx, |app, _| {
        assert!(app.ddl_dialog.is_some());
        assert!(app.messages.last().unwrap().contains("at least one change"));
    });
    app.update(&mut cx, |app, cx| app.close_ddl_dialog(cx));
    draw(&mut cx);

    // Create function and create sequence start valid; alter sequence needs
    // a change.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_ddl_dialog(DialogKind::CreateFunction, "public", "", window, cx);
        let sql = app.ddl_dialog.as_ref().unwrap().sql(cx).unwrap();
        assert_eq!(
            sql,
            "CREATE FUNCTION public.new_function(arg integer)\nRETURNS integer\nLANGUAGE sql\nAS $$\nSELECT arg + 1;\n$$;\n"
        );
        app.finish_ddl_dialog(false, window, cx);
    });
    app.read_with(&cx, |app, cx| {
        assert!(app.ddl_dialog.is_none());
        assert_eq!(app.tabs[app.active_tab].title, "create_function.sql");
        assert!(
            app.editor
                .read(cx)
                .value()
                .starts_with("CREATE FUNCTION public.new_function")
        );
    });
    // Procedures start valid too; a type needs its labels first.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_ddl_dialog(DialogKind::CreateProcedure, "public", "", window, cx);
        assert_eq!(
            app.ddl_dialog.as_ref().unwrap().sql(cx).unwrap(),
            "CREATE PROCEDURE public.new_procedure(arg integer)\nLANGUAGE sql\nAS $$\nSELECT arg + 1;\n$$;\n"
        );
        app.open_ddl_dialog(DialogKind::CreateType, "public", "", window, cx);
        assert!(
            app.ddl_dialog
                .as_ref()
                .unwrap()
                .sql(cx)
                .unwrap_err()
                .contains("at least one label")
        );
        app.finish_ddl_dialog(false, window, cx);
        assert!(app.ddl_dialog.is_some(), "an invalid type stays open");
        app.close_ddl_dialog(cx);
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.open_ddl_dialog(DialogKind::CreateSequence, "public", "", window, cx);
        app.ddl_dialog
            .as_ref()
            .unwrap()
            .set_name("order_seq", window, cx);
        assert_eq!(
            app.ddl_dialog.as_ref().unwrap().sql(cx).unwrap(),
            "CREATE SEQUENCE public.order_seq\n    AS bigint;\n"
        );
        app.open_ddl_dialog(DialogKind::AlterSequence, "public", "order_seq", window, cx);
        assert!(
            app.ddl_dialog
                .as_ref()
                .unwrap()
                .sql(cx)
                .unwrap_err()
                .contains("Choose a change")
        );
    });
    app.update(&mut cx, |app, cx| app.close_ddl_dialog(cx));
    draw(&mut cx);
}

#[gpui_kit::test]
fn vim_preset_edits_the_query_editor_modally(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let value = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, cx| app.editor.read(cx).value().to_string())
    };
    let status = |cx: &mut VisualTestContext| app.read_with(cx, |app, _| app.vim.query.status());
    let focus = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.editor.update(cx, |editor, cx| editor.focus(window, cx));
            });
        });
        draw(cx);
    };

    // The Standard preset types straight into the editor.
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.editor
                .update(cx, |editor, cx| editor.set_value("", window, cx));
        });
    });
    focus(&mut cx);
    cx.simulate_keystrokes("x");
    assert_eq!(value(&mut cx), "x");

    // With Vim, the editor starts in Normal mode.
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.env.settings.keymap_preset = "vim".into();
            app.vim.reset();
            app.editor
                .update(cx, |editor, cx| editor.set_value("", window, cx));
            cx.notify();
        });
    });
    focus(&mut cx);
    cx.simulate_keystrokes("x j");
    assert_eq!(value(&mut cx), "", "Normal mode does not insert text");
    assert_eq!(status(&mut cx), "-- NORMAL --");

    cx.simulate_keystrokes("i s e l e c t space 1");
    assert_eq!(status(&mut cx), "-- INSERT --");
    assert_eq!(value(&mut cx), "select 1");
    cx.simulate_keystrokes("escape");
    assert_eq!(status(&mut cx), "-- NORMAL --");

    // Operators, counts and paste.
    cx.simulate_keystrokes("0 d w");
    assert_eq!(value(&mut cx), "1");
    cx.simulate_keystrokes("y y p");
    assert_eq!(value(&mut cx), "1\n1");
    cx.simulate_keystrokes("g g c c 4 2 escape");
    assert_eq!(value(&mut cx), "42\n1");
    cx.simulate_keystrokes("shift-a , escape x");
    assert_eq!(value(&mut cx), "42\n1");

    // Undo goes back through the editor's history.
    cx.simulate_keystrokes("u");
    assert_ne!(value(&mut cx), "42\n1");
    cx.simulate_keystrokes("ctrl-r");
    assert_eq!(value(&mut cx), "42\n1");

    // Visual mode selects through the editor.
    cx.simulate_keystrokes("g g v l");
    assert_eq!(status(&mut cx), "-- VISUAL --");
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.editor.read(cx).selected_range(), 0..2);
    });
    cx.simulate_keystrokes("d");
    assert_eq!(value(&mut cx), "\n1");

    // The tab's SQL follows the edits.
    app.read_with(&cx, |app, _| {
        assert_eq!(app.tabs[app.active_tab].sql, "\n1")
    });

    // Ex commands: `:q` closes the tab, unknown commands report an error.
    let tabs_before = app.read_with(&cx, |app, _| app.tabs.len());
    cx.update(|window, cx| {
        app.update(cx, |app, cx| app.open_tab(None, String::new(), window, cx));
    });
    assert_eq!(app.read_with(&cx, |app, _| app.tabs.len()), tabs_before + 1);
    focus(&mut cx);
    cx.simulate_keystrokes(": f o o");
    assert_eq!(status(&mut cx), ":foo");
    cx.simulate_keystrokes("enter");
    assert_eq!(status(&mut cx), "Not an editor command: foo");
    cx.simulate_keystrokes(": q enter");
    assert_eq!(app.read_with(&cx, |app, _| app.tabs.len()), tabs_before);
    draw(&mut cx);
}

fn ask_app(
    app: &mut NexqlDesktopApp,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<NexqlDesktopApp>,
    name: &str,
    args: serde_json::Value,
) -> nexql_ai::agent::ToolResult {
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    app.run_app_command(
        nexql_ai::agent::AppRequest {
            name: name.into(),
            args,
            reply,
        },
        window,
        cx,
    );
    answer.try_recv().expect("the window answered at once")
}

#[gpui_kit::test]
fn assistant_drives_the_window_but_not_secrets(cx: &mut TestAppContext) {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());

    app.update_in(&mut cx, |app, window, cx| {
        // Pages open for the person, and the state reports where they are.
        let r = ask_app(app, window, cx, "open_settings_page", json!({"page": "ai"}));
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(app.active_rail, RailSection::Settings);
        let state = ask_app(app, window, cx, "app_state", json!({}));
        assert!(
            state.content.contains("\"page\":\"settings\""),
            "{}",
            state.content
        );
        assert!(state.content.contains("\"settings_page\":\"ai\""));

        // The free navigation tool cannot reach an action that asks first.
        let r = ask_app(app, window, cx, "app_navigate", json!({"id": "run_query"}));
        assert!(r.is_error);
        let r = ask_app(
            app,
            window,
            cx,
            "app_navigate",
            json!({"id": "close_everything"}),
        );
        assert!(r.is_error);

        // A connection form opens filled in, with the password left empty.
        let r = ask_app(
            app,
            window,
            cx,
            "open_connection_form",
            json!({"name": "reports", "host": "db.internal", "port": 5433,
                   "database": "reports", "user": "reader", "access_mode": "read"}),
        );
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("password"));
        assert!(app.conn_form.open);
        assert_eq!(
            app.conn_form.host_input.read(cx).value().as_ref(),
            "db.internal"
        );
        assert_eq!(app.conn_form.port_input.read(cx).value().as_ref(), "5433");
        assert_eq!(app.conn_form.password_input.read(cx).value().as_ref(), "");
        // Admin is the person's choice; asking for it leaves the form alone.
        ask_app(
            app,
            window,
            cx,
            "open_connection_form",
            json!({"access_mode": "admin"}),
        );
        assert_eq!(app.conn_form.access_mode, "write");
        let r = ask_app(app, window, cx, "close_overlays", json!({}));
        assert!(!r.is_error);
        assert!(!app.conn_form.open);

        // The access mode can be lowered but never raised.
        app.access_mode = AccessMode::Write;
        let r = ask_app(app, window, cx, "set_access_mode", json!({"mode": "read"}));
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(app.access_mode, AccessMode::Read);
        let r = ask_app(app, window, cx, "set_access_mode", json!({"mode": "write"}));
        assert!(r.is_error);
        assert_eq!(app.access_mode, AccessMode::Read);

        // Only harmless preferences can be set.
        let r = ask_app(
            app,
            window,
            cx,
            "set_setting",
            json!({"key": "telemetry_opt_in", "value": true}),
        );
        assert!(r.is_error);
        assert!(!app.env.settings.telemetry_opt_in);

        // Writes are refused as read-only SQL; nothing runs without a connection.
        let r = ask_app(
            app,
            window,
            cx,
            "run_readonly_sql",
            json!({"sql": "DELETE FROM orders"}),
        );
        assert!(r.is_error);
        let r = ask_app(app, window, cx, "run_sql", json!({"sql": "SELECT 1"}));
        assert!(r.is_error && r.content.contains("not connected"));
        let r = ask_app(
            app,
            window,
            cx,
            "delete_connection",
            json!({"name": "nope"}),
        );
        assert!(r.is_error);

        // The summary has columns and counts, never rows.
        let r = ask_app(app, window, cx, "result_summary", json!({}));
        assert!(!r.is_error);
        assert!(r.content.contains("row_count"));
        assert!(!r.content.contains("\"rows\""));

        // Everything the assistant did that changes something is in the audit log.
        let log = app.env.state_store.list_audit(50).unwrap_or_default();
        assert!(
            log.iter()
                .any(|e| e.action.starts_with("agent_ui:set_access_mode")),
            "{:?}",
            log.iter().map(|e| &e.action).collect::<Vec<_>>()
        );
    });
    draw(&mut cx);
}

#[gpui_kit::test]
fn middle_click_closes_a_tab(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        app.open_tab(Some("keep.sql".into()), "SELECT 1".into(), window, cx);
        app.open_tab(Some("drop.sql".into()), "SELECT 2".into(), window, cx);
    });
    draw(&mut cx);
    let before = app.read_with(&cx, |a, _| a.tabs.len());
    let bounds = cx
        .debug_bounds(Box::leak(
            format!("tab-item-{}", before - 1).into_boxed_str(),
        ))
        .expect("the last tab is drawn");
    // A left click only selects; the middle button closes.
    let (position, modifiers) = (bounds.center(), gpui_kit::Modifiers::none());
    cx.simulate_event(gpui_kit::MouseDownEvent {
        button: gpui_kit::MouseButton::Middle,
        position,
        modifiers,
        click_count: 1,
        first_mouse: false,
    });
    cx.simulate_event(gpui_kit::MouseUpEvent {
        button: gpui_kit::MouseButton::Middle,
        position,
        modifiers,
        click_count: 1,
    });
    draw(&mut cx);
    app.read_with(&cx, |a, _| {
        assert_eq!(a.tabs.len(), before - 1);
        assert!(a.tabs.iter().all(|t| t.title != "drop.sql"));
    });
}

#[gpui_kit::test]
fn closing_every_tab_shows_the_welcome_page(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        app.open_tab(None, "SELECT 1".into(), window, cx);
        assert!(app.tabs.len() >= 2);
        while !app.tabs.is_empty() {
            app.close_tab(0, window, cx);
        }
        assert!(app.tabs.is_empty());
        assert_eq!(app.editor.read(cx).value().as_ref(), "");
        // Ctrl+W on a page returns to the editor area; a new query reopens a tab.
        app.active_rail = RailSection::Settings;
        app.close_current(window, cx);
        assert_eq!(app.active_rail, RailSection::Sql);
        app.open_tab(None, String::new(), window, cx);
        assert_eq!(app.tabs.len(), 1);
    });
    draw(&mut cx);
}

#[gpui_kit::test]
fn privacy_can_be_switched_from_hipaa_to_standard_by_clicking(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    cx.update(|_, cx| {
        app.update(cx, |app, cx| {
            // Standard is the default; the person has chosen HIPAA strict.
            app.env.settings.privacy = PrivacyMode::HipaaStrict;
            app.env.settings.privacy_chosen = true;
            app.active_rail = RailSection::Settings;
            app.settings_page = super::settings_view::SettingsPage::Privacy;
            cx.notify();
        })
    });
    draw(&mut cx);
    assert_eq!(
        app.read_with(&cx, |a, _| a.env.settings.privacy),
        PrivacyMode::HipaaStrict
    );
    let card = cx
        .debug_bounds("privacy-standard-btn")
        .expect("Standard card is drawn");
    cx.simulate_click(card.center(), gpui_kit::Modifiers::none());
    draw(&mut cx);
    cx.run_until_parked();
    let confirm = cx
        .debug_bounds("privacy-downgrade-confirm")
        .expect("clicking Standard asks to confirm");
    let window = cx.update(|window, _| window.bounds().size);
    assert!(
        confirm.right() <= window.width,
        "the confirm button is inside the window: {confirm:?} in {window:?}"
    );
    cx.simulate_click(confirm.center(), gpui_kit::Modifiers::none());
    draw(&mut cx);
    cx.run_until_parked();
    assert_eq!(
        app.read_with(&cx, |a, _| a.env.settings.privacy),
        PrivacyMode::Standard
    );
}

#[gpui_kit::test]
fn notebook_cells_work_like_vscode(cx: &mut TestAppContext) {
    use super::notebook_view::CellKey;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Notebooks;
        app.select_notebook_cell(0, window, cx);
        app.leave_notebook_cell(window, cx);
    });
    draw(&mut cx);
    let cells = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, _| {
            app.notebook
                .cells
                .iter()
                .map(|c| (c.cell.kind.clone(), c.cell.value.clone()))
                .collect::<Vec<_>>()
        })
    };
    let active = |cx: &mut VisualTestContext| app.read_with(cx, |app, _| app.notebook.active_cell);
    let editing = |cx: &mut VisualTestContext| app.read_with(cx, |app, _| app.notebook_ui.editing);
    assert_eq!(cells(&mut cx).len(), 3);

    // Command mode: J/K move, B adds a SQL cell below and starts editing it.
    cx.simulate_keystrokes("j j k");
    assert_eq!(active(&mut cx), 1);
    cx.simulate_keystrokes("b");
    assert_eq!((active(&mut cx), editing(&mut cx)), (2, true));
    assert_eq!(cells(&mut cx).len(), 4);
    draw(&mut cx);
    cx.simulate_keystrokes("s e l e c t space 4 2");
    assert_eq!(cells(&mut cx)[2], ("sql".into(), "select 42".into()));
    // Esc leaves the editor; the text stays.
    cx.simulate_keystrokes("escape");
    assert!(!editing(&mut cx));
    assert_eq!(cells(&mut cx)[2].1, "select 42");

    // M makes it a note, Y back to SQL; Alt+Up moves it.
    cx.simulate_keystrokes("m");
    assert_eq!(cells(&mut cx)[2].0, "markdown");
    cx.simulate_keystrokes("y alt-up");
    assert_eq!(cells(&mut cx)[1], ("sql".into(), "select 42".into()));
    assert_eq!(active(&mut cx), 1);

    // One D only arms the delete; D D deletes.
    cx.simulate_keystrokes("d");
    assert_eq!(cells(&mut cx).len(), 4);
    cx.simulate_keystrokes("j");
    cx.simulate_keystrokes("d");
    assert_eq!(cells(&mut cx).len(), 4, "another key disarms it");
    cx.simulate_keystrokes("d d");
    assert_eq!(cells(&mut cx).len(), 3);

    // Clicking a SQL cell edits it; clicking a note only selects it.
    draw(&mut cx);
    let sql = cx.debug_bounds("nb-content-1").expect("cell 1 is drawn");
    cx.simulate_click(sql.center(), gpui_kit::Modifiers::none());
    assert_eq!((active(&mut cx), editing(&mut cx)), (1, true));
    draw(&mut cx);
    let note = cx.debug_bounds("nb-content-0").expect("cell 0 is drawn");
    cx.simulate_click(note.center(), gpui_kit::Modifiers::none());
    assert_eq!((active(&mut cx), editing(&mut cx)), (0, false));

    // The plain-SQL view shows every cell and its edits come back.
    app.update_in(&mut cx, |app, window, cx| {
        app.toggle_notebook_view(window, cx)
    });
    draw(&mut cx);
    let text = app.read_with(&cx, |app, cx| {
        app.notebook_text_editor.read(cx).value().to_string()
    });
    assert!(
        text.starts_with("-- %% md\n-- # NexQL Scratch Notebook"),
        "{text}"
    );
    assert!(text.contains("-- %%\nselect 42\n"), "{text}");
    app.update_in(&mut cx, |app, window, cx| {
        let edited = text.replace("select 42", "select 43") + "-- %%\nSELECT 'new cell';\n";
        app.notebook_text_editor
            .update(cx, |editor, cx| editor.set_value(edited, window, cx));
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.toggle_notebook_view(window, cx)
    });
    draw(&mut cx);
    let now = cells(&mut cx);
    assert_eq!(now.len(), 4);
    assert_eq!(now[1].1, "select 43");
    assert_eq!(now[3], ("sql".into(), "SELECT 'new cell';".into()));

    // Shift+Enter on the last cell adds a new one, like VS Code.
    app.update_in(&mut cx, |app, window, cx| {
        app.select_notebook_cell(3, window, cx);
        app.notebook_cell_key(CellKey::Edit, window, cx);
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, _, _| {
        app.notebook.cells[3].cell.kind = "markdown".into()
    });
    cx.simulate_keystrokes("shift-enter");
    assert_eq!(cells(&mut cx).len(), 5);
    assert_eq!((active(&mut cx), editing(&mut cx)), (4, true));
    draw(&mut cx);
}

#[gpui_kit::test]
fn cell_outputs_chart_transpose_sum_and_copy(cx: &mut TestAppContext) {
    use super::result_view::{ResultMode, Strip};
    use crate::notebook::CellOutput;
    use crate::result_analysis::{ChartKind, CopyFormat};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let rows: Vec<Vec<Option<String>>> = (0..30)
        .map(|i| {
            vec![
                Some(["paid", "open", "void"][i % 3].to_string()),
                Some(format!("2026-0{}-01", 1 + i % 4)),
                Some(format!("{}.50", i * 10)),
                (i % 5 != 0).then(|| i.to_string()),
            ]
        })
        .collect();
    let id = app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Notebooks;
        let cell = &mut app.notebook.cells[1];
        cell.status = CellRunStatus::Ok {
            rows: 30,
            duration_ms: 3,
        };
        cell.output = Some(CellOutput::new(
            vec!["status".into(), "day".into(), "total".into(), "qty".into()],
            vec![
                "text".into(),
                "date".into(),
                "numeric".into(),
                "int4".into(),
            ],
            rows,
            30,
            "SELECT status, day, total, qty FROM public.orders".into(),
        ));
        app.select_notebook_cell(1, window, cx);
        app.leave_notebook_cell(window, cx);
        cell_id(app)
    });
    fn cell_id(app: &NexqlDesktopApp) -> uuid::Uuid {
        app.notebook.cells[1].id
    }

    // Every view draws, and each keeps its own settings per cell.
    for mode in super::result_view::ResultMode::ALL {
        app.update(&mut cx, |app, _| {
            app.result_views.entry(Some(id)).or_default().mode = mode;
        });
        draw(&mut cx);
    }
    for kind in ChartKind::ALL {
        app.update(&mut cx, |app, _| {
            let view = app.result_views.entry(Some(id)).or_default();
            view.mode = ResultMode::Chart;
            view.chart = Some(crate::result_analysis::ChartSpec {
                kind,
                x: 1,
                ys: vec![2, 3],
                agg: crate::result_analysis::Agg::Sum,
            });
        });
        draw(&mut cx);
    }

    // Filtering and sorting decide which rows are copied.
    app.update(&mut cx, |app, cx| {
        let view = app.result_views.entry(Some(id)).or_default();
        view.mode = ResultMode::Table;
        view.filter = "void".into();
        view.sort = Some((2, false));
        app.export_view_rows(Some(id), CopyFormat::Csv, Strip::Copy, cx);
    });
    draw(&mut cx);
    let copied = cx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .expect("copied text");
    let lines: Vec<&str> = copied.lines().collect();
    assert_eq!(lines[0], "status,day,total,qty");
    assert_eq!(lines.len(), 11, "{copied}");
    assert!(lines[1].starts_with("void,") && lines[1].contains("290.50"));
    assert!(lines[1..].iter().all(|l| l.starts_with("void,")));

    // SQL INSERT targets the table the cell read.
    app.update(&mut cx, |app, cx| {
        app.export_view_rows(Some(id), CopyFormat::SqlInsert, Strip::Copy, cx);
    });
    let insert = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
    assert!(insert.starts_with("INSERT INTO public.orders"), "{insert}");

    // Saving writes a private file under the exports folder.
    app.update(&mut cx, |app, cx| {
        app.export_view_rows(Some(id), CopyFormat::Json, Strip::Save, cx);
    });
    let exports = dir.path().join("data").join("exports");
    let saved: Vec<_> = std::fs::read_dir(&exports).unwrap().flatten().collect();
    assert_eq!(saved.len(), 1);
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(saved[0].path()).unwrap()).unwrap();
    assert_eq!(json.as_array().unwrap().len(), 10);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = saved[0].metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Clicking a mode button switches the view.
    app.update(&mut cx, |app, _| {
        app.result_views.entry(Some(id)).or_default().filter.clear();
    });
    draw(&mut cx);
    let selector: &'static str =
        Box::leak(format!("rv-mode-stats-{}", id.as_u128() as usize).into_boxed_str());
    let stats = cx.debug_bounds(selector).expect("the stats button");
    cx.simulate_click(stats.center(), gpui_kit::Modifiers::none());
    app.read_with(&cx, |app, _| {
        assert_eq!(app.result_view_state(Some(id)).mode, ResultMode::Stats);
    });
}

#[gpui_kit::test]
fn explorer_menus_write_scripts_for_every_object(cx: &mut TestAppContext) {
    use super::object_menu::MenuCommand;
    use crate::scripts::{DatabaseScript, SchemaScript, Script};
    use nexql_desktop_engine::{CatalogColumn, DbObject, ObjectKind};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let object = |name: &str, kind: ObjectKind| DbObject {
        oid: 1,
        schema: "sales".into(),
        name: name.into(),
        kind,
        row_estimate: None,
        arguments: (kind == ObjectKind::Function).then(|| "amount numeric".into()),
        from_extension: false,
    };
    app.update(&mut cx, |app, _| {
        let mut index = app.schema_index.borrow_mut();
        index.objects.push(object("orders", ObjectKind::Table));
        for (name, ty) in [("id", "bigint"), ("total", "numeric")] {
            index.columns.push(CatalogColumn {
                schema: "sales".into(),
                table: "orders".into(),
                name: name.into(),
                type_name: ty.into(),
            });
        }
    });
    let tabs = |cx: &mut VisualTestContext| app.read_with(cx, |app, _| app.tabs.clone());
    let before = tabs(&mut cx).len();
    let run = |cx: &mut VisualTestContext, command: MenuCommand| {
        app.update_in(cx, |app, window, cx| {
            app.run_menu_command(command, window, cx)
        });
    };

    // Offline, scripts come from the explorer's own columns.
    run(
        &mut cx,
        MenuCommand::Script(object("orders", ObjectKind::Table), Script::SelectColumns),
    );
    let tab = tabs(&mut cx).last().cloned().unwrap();
    assert_eq!(tab.title, "orders_select_columns.sql");
    assert_eq!(
        tab.sql,
        "SELECT\n  id,\n  total\nFROM sales.orders\nLIMIT 100;\n"
    );
    run(
        &mut cx,
        MenuCommand::Script(object("orders", ObjectKind::Table), Script::Insert),
    );
    assert!(
        tabs(&mut cx)
            .last()
            .unwrap()
            .sql
            .starts_with("INSERT INTO sales.orders (")
    );
    run(
        &mut cx,
        MenuCommand::Script(object("orders", ObjectKind::Table), Script::DropCascade),
    );
    let drop = tabs(&mut cx).last().cloned().unwrap();
    assert!(drop.sql.starts_with("-- Drops table"), "{}", drop.sql);
    assert!(
        drop.sql
            .ends_with("DROP TABLE IF EXISTS sales.orders CASCADE;\n")
    );
    run(
        &mut cx,
        MenuCommand::Script(object("add_tax", ObjectKind::Function), Script::Call),
    );
    assert!(
        tabs(&mut cx)
            .last()
            .unwrap()
            .sql
            .starts_with("SELECT *\nFROM sales.add_tax(")
    );
    run(
        &mut cx,
        MenuCommand::Schema("sales".into(), SchemaScript::GrantUsage),
    );
    assert_eq!(tabs(&mut cx).last().unwrap().title, "sales_grant_usage.sql");
    run(&mut cx, MenuCommand::Database(DatabaseScript::Roles));
    assert!(tabs(&mut cx).last().unwrap().sql.contains("pg_roles"));
    assert_eq!(tabs(&mut cx).len(), before + 6);

    // A script that does not fit says so instead of opening a tab.
    run(
        &mut cx,
        MenuCommand::Script(object("v", ObjectKind::View), Script::Truncate),
    );
    assert_eq!(tabs(&mut cx).len(), before + 6);

    // Copy, ERD and dialogs.
    run(&mut cx, MenuCommand::Copy("sales.orders".into()));
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("sales.orders")
    );
    run(&mut cx, MenuCommand::Erd("sales".into()));
    app.read_with(&cx, |app, _| {
        assert_eq!(app.active_rail, RailSection::Erd);
        assert_eq!(app.erd_schema.as_deref(), Some("sales"));
    });
    run(
        &mut cx,
        MenuCommand::Dialog(
            super::ddl_dialog::DialogKind::CreateTable,
            "sales".into(),
            String::new(),
        ),
    );
    app.read_with(&cx, |app, _| assert!(app.ddl_dialog.is_some()));
    draw(&mut cx);

    // The editor tab menu duplicates and closes tabs.
    app.update_in(&mut cx, |app, window, cx| {
        use super::object_menu::TabCommand;
        let n = app.tabs.len();
        app.run_tab_command(0, TabCommand::Duplicate, window, cx);
        assert_eq!(app.tabs.len(), n + 1);
        assert_eq!(app.tabs[1].sql, app.tabs[0].sql);
        assert!(
            app.tabs[1].title.ends_with("_copy.sql"),
            "{}",
            app.tabs[1].title
        );
        assert_eq!(app.active_tab, 1);
        app.run_tab_command(1, TabCommand::CloseRight, window, cx);
        assert_eq!(app.tabs.len(), 2);
        app.run_tab_command(1, TabCommand::CloseOthers, window, cx);
        assert_eq!(app.tabs.len(), 1);
        app.run_tab_command(0, TabCommand::CloseAll, window, cx);
        assert_eq!(app.tabs.len(), 1);
        assert!(app.tabs[0].sql.is_empty());
    });
}

#[gpui_kit::test]
fn a_new_notebook_keeps_a_copy_of_unsaved_changes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        let folder = app.env.data_dir.join("notebooks");
        let copies = || {
            std::fs::read_dir(&folder)
                .map(|d| d.flatten().count())
                .unwrap_or(0)
        };
        app.new_notebook(window, cx);
        assert_eq!(app.active_rail, RailSection::Notebooks);
        assert_eq!(copies(), 0, "an untouched notebook needs no copy");

        // A saved file without changes needs none either; a changed one does.
        let file = dir.path().join("mine.pgsql");
        let saved = app.notebook.to_pgsql_string_sanitized().unwrap();
        std::fs::write(&file, &saved).unwrap();
        app.open_notebook_file(&file, window, cx);
        app.new_notebook(window, cx);
        assert_eq!(copies(), 0);
        app.open_notebook_file(&file, window, cx);
        app.notebook.cells[0].cell.value = "changed".into();
        app.new_notebook(window, cx);
        assert_eq!(copies(), 1);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);
    });
}

/// Opens the app with its shortcuts bound, as `run` does.
fn open_bound_app(cx: &mut TestAppContext, dir: &Path) -> (App, VisualTestContext) {
    let (app, mut cx) = open_app(cx, dir, "", true, store());
    cx.update(|window, cx| {
        let keymap = app.read(cx).keymap.clone();
        assert!(crate::commands::apply_keymap(&keymap, cx).is_empty());
        app.update(cx, |app, cx| {
            app.active_rail = RailSection::Sql;
            app.editor.update(cx, |editor, cx| {
                editor.set_value("", window, cx);
                editor.focus(window, cx);
            });
            cx.notify();
        });
    });
    draw(&mut cx);
    (app, cx)
}

#[gpui_kit::test]
fn every_default_shortcut_reaches_its_command_from_the_editor(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (_app, mut cx) = open_bound_app(cx, dir.path());
    let mut shadowed = Vec::new();
    cx.update(|window, cx| {
        let stack = window.context_stack();
        assert!(stack.len() > 1, "the editor has focus");
        for command in crate::commands::COMMANDS {
            let strokes: Vec<_> = command
                .keys
                .split_whitespace()
                .map(|k| gpui_kit::Keystroke::parse(k).unwrap())
                .collect();
            // No prefix may run something on its own either.
            for n in 1..=strokes.len() {
                let (found, pending) = cx
                    .key_bindings()
                    .borrow()
                    .bindings_for_input(&strokes[..n], &stack);
                // The editor hears these two first and passes them on; the
                // tests around this one press them.
                let passed_on = ["close_overlay", "run"].contains(&command.id);
                let found = &found[usize::from(passed_on)..];
                let ok = if n < strokes.len() {
                    pending
                } else {
                    found.first().is_some_and(|b| {
                        b.action()
                            .as_any()
                            .downcast_ref::<crate::commands::RunCommand>()
                            .is_some_and(|run| run.id == command.id)
                    })
                };
                if !ok {
                    let by: Vec<_> = found.iter().map(|b| b.action().name()).collect();
                    shadowed.push(format!("{} ({}): {by:?}", command.id, command.keys));
                }
            }
        }
    });
    assert!(shadowed.is_empty(), "{shadowed:#?}");
}

#[gpui_kit::test]
fn shortcuts_and_chords_work_in_both_editor_modes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    for preset in ["standard", "vim"] {
        app.update_in(&mut cx, |app, window, cx| {
            app.env.settings.keymap_preset = preset.into();
            app.vim.reset();
            app.active_rail = RailSection::Sql;
            app.editor.update(cx, |editor, cx| editor.focus(window, cx));
            cx.notify();
        });
        draw(&mut cx);
        let tabs = app.read_with(&cx, |app, _| app.tabs.len());
        cx.simulate_keystrokes("ctrl-t");
        draw(&mut cx);
        app.read_with(&cx, |app, _| {
            assert_eq!(app.tabs.len(), tabs + 1, "{preset}")
        });
        let here = app.read_with(&cx, |app, _| app.active_tab);
        cx.simulate_keystrokes("ctrl-tab");
        draw(&mut cx);
        app.read_with(&cx, |app, _| assert_ne!(app.active_tab, here, "{preset}"));

        let sql = |app: &NexqlDesktopApp, cx: &gpui_kit::App| app.editor.read(cx).value();
        let before = app.read_with(&cx, sql);
        cx.simulate_keystrokes("ctrl-l r");
        draw(&mut cx);
        app.read_with(&cx, |app, cx| {
            assert_eq!(app.panel_align, super::PanelAlign::Right, "{preset}");
            assert_eq!(sql(app, cx), before, "{preset}: the chord typed something");
        });
        app.update(&mut cx, |app, _| app.messages.clear());
        cx.simulate_keystrokes("ctrl-enter");
        draw(&mut cx);
        app.read_with(&cx, |app, cx| {
            assert!(
                app.last_error.is_some() || !app.messages.is_empty(),
                "{preset}: Ctrl+Enter ran nothing"
            );
            assert_eq!(sql(app, cx), before, "{preset}: Ctrl+Enter typed something");
        });
        cx.simulate_keystrokes("ctrl-l c ctrl-g h");
        draw(&mut cx);
        app.read_with(&cx, |app, _| {
            assert_eq!(app.panel_align, super::PanelAlign::Center, "{preset}");
            assert_eq!(app.active_result_tab, ResultTab::History, "{preset}");
        });
        cx.simulate_keystrokes("ctrl-k");
        draw(&mut cx);
        app.read_with(&cx, |app, _| assert!(app.palette_open, "{preset}"));
        cx.simulate_keystrokes("escape");
        draw(&mut cx);
        app.read_with(&cx, |app, _| assert!(!app.palette_open, "{preset}"));
    }
}

#[gpui_kit::test]
fn a_recorded_shortcut_works_at_once_and_is_kept(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let path = dir.path().join("config/keymap.json");
    let saved = || crate::settings::load_keymap(&path, |_| true).0;

    // Find the sidebar command by name, and give it F9.
    cx.simulate_keystrokes("ctrl-/");
    draw(&mut cx);
    app.read_with(&cx, |app, _| assert!(app.shortcuts.open));
    cx.simulate_input("toggle sidebar");
    draw(&mut cx);
    cx.simulate_keystrokes("enter f9 enter");
    draw(&mut cx);
    app.read_with(&cx, |app, _| assert_eq!(app.keymap["toggle_sidebar"], "f9"));
    assert_eq!(saved()["toggle_sidebar"], "f9");

    // A shortcut pressed here does not act on the window behind.
    let sidebar = app.read_with(&cx, |app, _| app.sidebar_open);
    cx.simulate_keystrokes("f9");
    app.read_with(&cx, |app, _| assert_eq!(app.sidebar_open, sidebar));

    cx.simulate_keystrokes("escape");
    draw(&mut cx);
    app.read_with(&cx, |app, _| assert!(!app.shortcuts.open));
    cx.simulate_keystrokes("ctrl-b");
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.sidebar_open, sidebar, "the old key is free")
    });
    cx.simulate_keystrokes("f9");
    draw(&mut cx);
    app.read_with(&cx, |app, _| assert_ne!(app.sidebar_open, sidebar));

    // Editing keys still belong to the editor after a rebind.
    cx.simulate_input("select 1");
    cx.simulate_keystrokes("backspace");
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.editor.read(cx).value().as_str(), "select ")
    });

    // A typing key is refused; a taken one moves; everything can go back.
    app.update(&mut cx, |app, cx| {
        app.set_shortcut("run", "ctrl-s", cx);
        assert_eq!(app.keymap["run"], "ctrl-s");
        assert_eq!(app.keymap["save_query"], "");
        assert_eq!(app.keys_for("save_query"), None);
    });
    assert_eq!(saved()["save_query"], "");
    cx.simulate_keystrokes("ctrl-/");
    draw(&mut cx);
    cx.simulate_keystrokes("enter a enter");
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        assert!(!app.keymap.values().any(|keys| keys == "a"));
        app.reset_all_shortcuts(cx);
        assert_eq!(app.keymap, crate::commands::default_keymap());
    });
    assert_eq!(saved(), crate::commands::default_keymap());
}

#[gpui_kit::test]
fn shortcuts_can_be_found_by_their_keys(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    app.update_in(&mut cx, |app, window, cx| {
        app.open_shortcuts(window, cx);
        app.search_shortcuts_by_keys(window, cx);
    });
    draw(&mut cx);
    cx.simulate_keystrokes("ctrl-g d");
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        let found: Vec<_> = app.shortcut_matches(cx).iter().map(|c| c.id).collect();
        assert_eq!(found, ["dashboard"]);
        assert_ne!(app.active_rail, RailSection::Dashboard, "only looked up");
    });
    // Escape leaves key search first, then the window.
    cx.simulate_keystrokes("escape");
    app.read_with(&cx, |app, _| assert!(app.shortcuts.open));
    cx.simulate_keystrokes("escape");
    app.read_with(&cx, |app, _| assert!(!app.shortcuts.open));
}

#[gpui_kit::test]
fn a_dialog_from_the_bot_leaves_the_chat_usable(cx: &mut TestAppContext) {
    use super::bot_marks::BotSurface;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let backdrop_right = |cx: &mut VisualTestContext, app: &App| {
        draw(cx);
        draw(cx);
        app.read_with(cx, |app, _| f32::from(app.chat_inset.get()))
    };

    app.update_in(&mut cx, |app, window, cx| {
        app.ai_drawer_open = true;
        ask_app(
            app,
            window,
            cx,
            "open_connection_form",
            json!({"name": "a"}),
        );
        assert!(app.bot_marks.has(BotSurface::ConnectionForm));
    });
    assert!(
        backdrop_right(&mut cx, &app) > 300.,
        "the chat has its width"
    );

    // Typing in the chat works, and Escape there keeps the dialog.
    app.update_in(&mut cx, |app, window, cx| {
        app.ai
            .prompt_input
            .update(cx, |input, cx| input.focus(window, cx));
    });
    draw(&mut cx);
    cx.simulate_input("which host?");
    cx.simulate_keystrokes("escape");
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.ai.prompt_input.read(cx).value().as_str(), "which host?");
        assert!(app.conn_form.open);
    });

    // First use rests the ring, but the dialog is still the bot's.
    app.update(&mut cx, |app, cx| {
        app.use_bot_surface(BotSurface::ConnectionForm, cx);
        assert!(app.bot_tag(BotSurface::ConnectionForm).is_some());
        app.close_connection_form(cx);
    });
    draw(&mut cx);

    // The same dialog opened by hand is not.
    app.update_in(&mut cx, |app, window, cx| {
        assert!(!app.bot_marks.has(BotSurface::ConnectionForm));
        app.open_new_connection_form(window, cx);
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        assert!(app.bot_ring(BotSurface::ConnectionForm, 8.).is_none());
        app.close_connection_form(cx);
    });
    draw(&mut cx);
}

#[gpui_kit::test]
fn pages_and_tabs_from_the_bot_are_marked_until_used(cx: &mut TestAppContext) {
    use super::bot_marks::BotSurface;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());

    // Settings opened by hand hides the chat; opened by the bot it does not.
    app.update(&mut cx, |app, _| {
        app.ai_drawer_open = true;
        app.active_rail = RailSection::Settings;
        assert!(!app.chat_visible());
        app.active_rail = RailSection::Sql;
    });
    let settings = BotSurface::Page(RailSection::Settings);
    app.update_in(&mut cx, |app, window, cx| {
        ask_app(app, window, cx, "open_settings_page", json!({"page": "ai"}));
        assert!(app.chat_visible());
        assert!(app.bot_ring(settings, 8.).is_some());
        app.use_bot_surface(settings, cx);
        assert!(app.bot_ring(settings, 8.).is_none());
        assert!(app.chat_visible(), "the chat stays after the first click");
        app.active_rail = RailSection::Sql;
    });
    draw(&mut cx);

    app.update_in(&mut cx, |app, window, cx| {
        ask_app(
            app,
            window,
            cx,
            "editor_set_sql",
            json!({"sql": "select 1"}),
        );
        let id = app.tabs[app.active_tab].id;
        assert!(app.bot_marks.has(BotSurface::Tab(id)));
        app.editor.update(cx, |editor, cx| editor.focus(window, cx));
    });
    draw(&mut cx);
    cx.simulate_keystrokes("space");
    app.read_with(&cx, |app, _| {
        let id = app.tabs[app.active_tab].id;
        assert!(!app.bot_marks.has(BotSurface::Tab(id)));
    });
}

#[gpui_kit::test]
fn a_turn_shows_its_thoughts_steps_and_results(cx: &mut TestAppContext) {
    use super::ai_chat::{ChatEvent, ChatItem, ToolStatus};
    use nexql_ai::agent::{AgentEvent, ToolCall};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let mut send = |event: AgentEvent| {
        app.update(&mut cx, |app, cx| {
            app.ai_drawer_open = true;
            app.ai.busy = true;
            let turn = app.ai.turn;
            app.on_chat_event(turn, ChatEvent::Agent(event), cx);
        });
        draw(&mut cx);
    };
    send(AgentEvent::ReasoningDelta("Look at ".into()));
    send(AgentEvent::ReasoningDelta("the table.".into()));
    send(AgentEvent::ToolStarted(ToolCall {
        id: "c1".into(),
        name: "run_select".into(),
        input: serde_json::json!({"sql": "select 1 as one"}),
        signature: None,
    }));
    send(AgentEvent::ToolFinished {
        call_id: "c1".into(),
        name: "run_select".into(),
        content: r#"{"columns": ["one", "note"], "rows": [[1, null], [2, "b"]]}"#.into(),
        is_error: false,
        redacted: 0,
        summary: String::new(),
    });
    send(AgentEvent::TextDelta("There are ".into()));
    send(AgentEvent::TextDelta("two.".into()));

    app.read_with(&cx, |app, _| {
        let [
            ChatItem::Reasoning {
                text,
                streaming: false,
                ms: Some(_),
            },
            ChatItem::Tool {
                status: ToolStatus::Done,
                ms: Some(_),
                ..
            },
            ChatItem::Assistant {
                text: answer,
                streaming: true,
                ..
            },
        ] = app.ai.items.as_slice()
        else {
            panic!("{:#?}", app.ai.items);
        };
        assert_eq!(text, "Look at the table.");
        assert_eq!(answer, "There are two.");
        let preview = &app.ai.previews["c1"];
        assert_eq!(preview.total, 2);
        assert_eq!(preview.rows[0], ["1", "NULL"]);
    });
}

#[gpui_kit::test]
fn the_chat_follows_new_text_until_scrolled_up(cx: &mut TestAppContext) {
    use super::ai_chat::ChatItem;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    app.update(&mut cx, |app, cx| {
        app.ai_drawer_open = true;
        app.ai.items = (0..60)
            .map(|i| ChatItem::User {
                text: format!("question {i}"),
                refs: vec!["plan".into()],
            })
            .collect();
        app.jump_to_latest(cx);
    });
    let settle = |cx: &mut VisualTestContext| {
        for _ in 0..80 {
            draw(cx);
        }
        app.read_with(cx, |app, _| app.chat_distance_to_end())
    };
    assert!(settle(&mut cx) < 2., "it glides to the end");
    app.update(&mut cx, |app, cx| {
        let mut up = app.ai.scroll.offset();
        up.y += gpui_kit::px(300.);
        app.ai.scroll.set_offset(up);
        app.chat_scrolled(300., cx);
        app.ai.items.push(ChatItem::Notice("new".into()));
    });
    assert!(settle(&mut cx) > 200., "it stays where the person reads");
    app.update(&mut cx, |app, cx| app.jump_to_latest(cx));
    assert!(settle(&mut cx) < 2.);
}

#[gpui_kit::test]
fn links_in_answers_open_objects_only(cx: &mut TestAppContext) {
    use nexql_desktop_engine::{DbObject, catalog::ObjectKind};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    app.update_in(&mut cx, |app, window, cx| {
        app.schema_index.borrow_mut().objects.push(DbObject {
            oid: 77,
            schema: "public".into(),
            name: "orders".into(),
            kind: ObjectKind::Table,
            row_estimate: None,
            arguments: None,
            from_extension: false,
        });
        for url in ["nexql://object/5", "nexql://object/x", "file:///etc/passwd"] {
            app.open_chat_link(url, window, cx);
            assert!(app.selected_object.is_none(), "{url}");
        }
        app.open_chat_link("nexql://object/77", window, cx);
        assert_eq!(app.selected_object.as_ref().unwrap().name, "orders");
        assert_eq!(app.active_result_tab, ResultTab::Object);
    });
    assert_eq!(cx.opened_url(), None);
}
