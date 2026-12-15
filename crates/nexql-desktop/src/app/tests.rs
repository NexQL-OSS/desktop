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

use super::connect::ConnState;
use super::dba_view::DbaTab;
use super::ddl_dialog::DialogKind;
use super::{AppEnv, NexqlDesktopApp, RailSection, ResultTab};
use crate::notebook::CellRunStatus;
use crate::settings::Settings;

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

#[gpui_kit::test]
fn working_against_a_live_server(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = format!(
        "default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n\n[profiles.locked]\nurl = \"{url}\"\naccess_mode = \"read\"\n"
    );
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    wait_until(&mut cx, &app, "connection", |app, _| {
        app.live().is_some() && !app.catalog_loading
    });

    // READ is the default and cannot change anything.
    run_and_wait(&mut cx, &app, "CREATE TABLE ui_blocked (id int)");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.access_mode, AccessMode::Read);
        assert!(app.last_error.as_deref().unwrap().contains("READ mode"));
    });

    app.update(&mut cx, |app, cx| app.cycle_access_mode(cx));
    run_and_wait(
        &mut cx,
        &app,
        "DROP TABLE IF EXISTS ui_t; CREATE TABLE ui_t (id int PRIMARY KEY, name text); INSERT INTO ui_t VALUES (1, 'alpha'), (2, 'beta')",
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
        app.export_table(&table, exported.clone(), cx)
    });
    wait_until(&mut cx, &app, "table export", |app, _| {
        app.messages.iter().any(|m| m.starts_with("Exported "))
    });
    let csv = std::fs::read_to_string(&exported).unwrap();
    assert!(csv.starts_with("id,name\n"), "{csv}");
    assert!(csv.contains("1,changed-by-test"), "{csv}");
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(&exported).unwrap().permissions(),
    );
    assert_eq!(mode & 0o777, 0o600);
    let incoming = dir.path().join("in.csv");
    std::fs::write(&incoming, "name,id\ngamma,3\n").unwrap();
    app.update(&mut cx, |app, cx| {
        let mode = std::mem::replace(&mut app.access_mode, AccessMode::Read);
        app.import_table(&table, incoming.clone(), cx);
        assert!(app.messages.last().unwrap().contains("READ to WRITE"));
        app.access_mode = mode;
        app.import_table(&table, incoming.clone(), cx);
    });
    wait_until(&mut cx, &app, "table import", |app, _| {
        app.messages.iter().any(|m| m.contains("Imported 1 row(s)"))
    });
    run_and_wait(&mut cx, &app, "SELECT name FROM ui_t WHERE id = 3");
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("gamma"));

    // Dashboard and activity come from the second connection.
    app.update(&mut cx, |app, cx| app.open_dba_tab(DbaTab::Dashboard, cx));
    wait_until(&mut cx, &app, "dashboard", |app, _| {
        !app.dba.dashboard.is_empty()
    });
    app.update(&mut cx, |app, cx| app.open_dba_tab(DbaTab::Activity, cx));
    wait_until(&mut cx, &app, "activity", |app, _| {
        !app.dba.activity.is_empty()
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
        for cell in app.notebook.cells.iter().filter(|c| c.is_sql()) {
            assert!(
                matches!(cell.status, CellRunStatus::Ok { .. }),
                "{:?}",
                cell.status
            );
        }
    });
    visit_every_screen(&mut cx, &app);
    run_and_wait(&mut cx, &app, "DROP TABLE ui_t");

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
    ] {
        app.update_in(&mut cx, |app, window, cx| {
            app.open_ddl_dialog(kind, "public", "orders", window, cx);
        });
        draw(&mut cx);
        app.read_with(&cx, |app, _| {
            assert_eq!(app.ddl_dialog.as_ref().map(|d| d.kind()), Some(kind));
        });
    }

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
