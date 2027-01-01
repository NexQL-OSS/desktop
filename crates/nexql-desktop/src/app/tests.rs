//! Drives the real window headlessly. The live test needs a disposable
//! PostgreSQL: `NEXQL_TEST_PG_URL=postgres://... cargo test`.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use nexql_account::UpdateChannel;
use nexql_ai::agent::Decision;
use nexql_hub::{ClientAllowlist, ImportSource};
use nexql_policy::AccessMode;
use nexql_state::{PrivacyMode, StateStore};

use super::conn_workspace::WorkspaceKey;
use super::connect::{ConnState, DatabaseTool};
use super::dba_view::DbaTab;
use super::ddl_dialog::DialogKind;
use super::object_menu::MenuCommand;
use super::server_tree::ServerGroup;
use super::{AppEnv, NexqlDesktopApp, RailSection, ResultTab, UiEvent};
use crate::commands::KeySet;
use crate::notebook::CellRunStatus;
use crate::server_config::{ConfigScript, SettingsFilter, config_script};
use crate::server_objects::ServerObjectScript;
use crate::settings::Settings;
use nexql_desktop_engine::catalog::ServerObjectKind;

type App = Entity<NexqlDesktopApp>;

/// The lock forecast is switched off on the `local` connection: the suites
/// change their own tables all the time. `cov_locks` switches it on again.
fn store() -> Arc<StateStore> {
    let store =
        crate::first_run::tips_seen(StateStore::open_in_memory(PrivacyMode::HipaaStrict).unwrap());
    use crate::connection_marks::{Mark, set};
    set(&store, Mark::LockForecastQuiet, "local").unwrap();
    Arc::new(store)
}

fn open_app(
    cx: &mut TestAppContext,
    dir: &Path,
    config: &str,
    onboarding_done: bool,
    state_store: Arc<StateStore>,
) -> (App, VisualTestContext) {
    open_app_with_settings(
        cx,
        dir,
        config,
        state_store,
        Settings {
            onboarding_done,
            connect_at_startup: true,
            // No test reaches GitHub: its answer would add a message.
            auto_update_check: false,
            ..Default::default()
        },
    )
}

fn open_app_with_settings(
    cx: &mut TestAppContext,
    dir: &Path,
    config: &str,
    state_store: Arc<StateStore>,
    settings: Settings,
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
        settings,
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
        ResultTab::Exports,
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
        app.ws.pane.edit_mode = true;
        app.ai_drawer_open = true;
        app.toggle_palette(window, cx);
    });
    draw(cx);
    app.update_in(cx, |app, window, cx| {
        app.toggle_palette(window, cx);
        app.ws.pane.edit_mode = false;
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
        assert_eq!(app.ws.access_mode, AccessMode::Read);
        assert!(matches!(app.ws.conn, ConnState::Offline));
    });
    visit_every_screen(&mut cx, &app);

    // Running with no connection explains itself instead of failing silently.
    app.update(&mut cx, |app, cx| app.run_active_sql(cx));
    app.read_with(&cx, |app, _| {
        assert!(app.messages.last().unwrap().contains("Not connected"));
    });
}

#[gpui_kit::test]
fn launch_without_connect_at_startup_stays_offline_and_makes_no_attempt(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings {
        onboarding_done: true,
        ..Default::default()
    };
    assert!(!settings.connect_at_startup);
    let (app, mut cx) = open_app_with_settings(cx, dir.path(), TWO_PROFILES, store(), settings);
    draw(&mut cx);
    cx.run_until_parked();
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.profile.as_deref(), Some("a"));
        assert!(matches!(app.ws.conn, ConnState::Offline));
        assert!(app.ws.settings.is_none(), "a connect attempt would set it");
        assert!(app.messages.iter().all(|m| !m.contains("Connect error")));
    });
}

#[gpui_kit::test]
fn launch_with_connect_at_startup_on_connects(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings {
        onboarding_done: true,
        connect_at_startup: true,
        ..Default::default()
    };
    let (app, cx) = open_app_with_settings(cx, dir.path(), TWO_PROFILES, store(), settings);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.profile.as_deref(), Some("a"));
        assert!(app.ws.settings.is_some(), "the connection was attempted");
        assert!(!matches!(app.ws.conn, ConnState::Offline));
    });
}

#[gpui_kit::test]
fn a_new_window_connects_even_with_connect_at_startup_off(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings {
        onboarding_done: true,
        ..Default::default()
    };
    let (first, mut cx1) = open_app_with_settings(cx, dir.path(), TWO_PROFILES, store(), settings);
    first.read_with(&cx1, |app, _| {
        assert!(matches!(app.ws.conn, ConnState::Offline));
    });
    let (second, cx2) = open_second(&mut cx1, &first);
    second.read_with(&cx2, |app, _| {
        assert!(!app.env.settings.connect_at_startup);
        assert_eq!(app.ws.profile.as_deref(), Some("a"));
        assert!(app.ws.settings.is_some(), "the new window connected");
        assert!(!matches!(app.ws.conn, ConnState::Offline));
    });
}

#[gpui_kit::test]
fn old_settings_file_loads_connect_at_startup_off(_cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(
        &path,
        "{\n  // From before the setting existed.\n  \"theme\": \"dracula\",\n  \"notify_long_queries\": false,\n}\n",
    )
    .unwrap();
    let (settings, warning) = Settings::load(&path);
    assert_eq!(warning, None);
    assert_eq!(settings.theme, "dracula");
    assert!(!settings.connect_at_startup);
    assert!(!Settings::default().connect_at_startup);
}

#[gpui_kit::test]
fn running_while_offline_connects_first_and_runs_the_statement(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings {
        onboarding_done: true,
        ..Default::default()
    };
    let (app, mut cx) = open_app_with_settings(cx, dir.path(), TWO_PROFILES, store(), settings);
    write_tab(&mut cx, &app, "SELECT 1");
    let (connecting, pending) = app.update(&mut cx, |app, cx| {
        assert!(matches!(app.ws.conn, ConnState::Offline));
        app.run_active_sql(cx);
        (
            matches!(app.ws.conn, ConnState::Connecting),
            app.ws.pending_run.as_ref().map(|r| r.sql.clone()),
        )
    });
    assert!(connecting, "Run connects an offline connection first");
    assert_eq!(pending.as_deref(), Some("SELECT 1"));
    app.read_with(&cx, |app, _| {
        assert!(
            app.messages.iter().all(|m| !m.contains("Not connected")),
            "Run must not refuse the statement: {:?}",
            app.messages
        );
    });
    wait_until(&mut cx, &app, "the failed connect", |app, _| {
        matches!(app.ws.conn, ConnState::Failed(_))
    });
}

#[gpui_kit::test]
fn offline_picker_and_explorer_paths_connect(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings {
        onboarding_done: true,
        ..Default::default()
    };
    let (app, mut cx) = open_app_with_settings(cx, dir.path(), TWO_PROFILES, store(), settings);
    let picker = app.update_in(&mut cx, |app, window, cx| {
        app.move_to_connection(false, key("a", None), window, cx);
        matches!(app.ws.conn, ConnState::Connecting)
    });
    assert!(
        picker,
        "picking the selected offline connection connects it"
    );
    wait_until(&mut cx, &app, "the failed picker connect", |app, _| {
        matches!(app.ws.conn, ConnState::Failed(_))
    });
    let explorer = app.update_in(&mut cx, |app, window, cx| {
        app.drop_connection(false, cx);
        app.open_profile("a", window, cx);
        matches!(app.ws.conn, ConnState::Connecting)
    });
    assert!(explorer, "clicking the connection in the explorer connects");
}

#[gpui_kit::test]
fn first_connect_tip_and_found_servers_fill_the_form(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    // No tips seen yet, unlike `store()`.
    let state = Arc::new(StateStore::open_in_memory(PrivacyMode::Standard).unwrap());
    let (app, mut cx) = open_app(cx, dir.path(), "", true, Arc::clone(&state));
    app.update(&mut cx, |app, cx| {
        assert_eq!(app.ws.access_mode, AccessMode::Read);
        // As on_connected leaves it for a profile with no access_mode cap.
        app.ws.access_ceiling = AccessMode::Admin;
        app.explain_read_mode_once(cx);
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(
            app.toasts[0].actions,
            [super::toast::ToastAction::Switch(AccessMode::Write)]
        );
        app.toasts.clear();
        // Once ever, kept in the state database.
        app.explain_read_mode_once(cx);
        assert!(app.toasts.is_empty());
    });
    assert!(crate::first_run::read_mode_explained(&state));

    // A found server opens the form filled in; nothing is saved.
    let found = crate::local_discovery::Found {
        source: crate::local_discovery::Source::Container {
            runtime: "Docker".into(),
            name: "pg16".into(),
        },
        host: "localhost".into(),
        port: 5433,
        database: None,
        user: None,
        name: "pg16".into(),
    };
    app.update(&mut cx, |app, _| app.onboarding.found = vec![found.clone()]);
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.connect_found(&found, window, cx);
        assert!(app.conn_form.open && app.conn_form.editing_profile.is_none());
        let value = |input: &Entity<gpui_kit::component::input::InputState>| {
            input.read(cx).value().to_string()
        };
        assert_eq!(value(&app.conn_form.host_input), "localhost");
        assert_eq!(value(&app.conn_form.port_input), "5433");
        assert_eq!(value(&app.conn_form.name_input), "pg16");
        assert!(value(&app.conn_form.password_input).is_empty());
        assert!(app.profile_names.is_empty());
    });
}

#[gpui_kit::test]
fn a_sql_file_opens_once_and_saves_back(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.sql");
    std::fs::write(&path, "SELECT 1;").unwrap();
    let state = store();
    let (app, mut first) = open_app(cx, dir.path(), "", true, Arc::clone(&state));
    app.update_in(&mut first, |app, window, cx| {
        app.open_file(&path, window, cx);
        let tabs = app.tabs.len();
        // Unedited, so it follows the file on disk.
        std::fs::write(&path, "SELECT 2;").unwrap();
        app.open_file(&path, window, cx);
        assert_eq!(app.tabs.len(), tabs);
        assert_eq!(app.tabs[app.active_tab].title, "report.sql");
        assert_eq!(app.tabs[app.active_tab].sql, "SELECT 2;");
        app.save_workspace_now();
    });

    let (app, mut second) = open_app(cx, dir.path(), "", true, state);
    app.update_in(&mut second, |app, _, cx| {
        let active = app.active_tab;
        app.tabs[active].sql = "SELECT 3;".into();
        app.save_active_query(cx);
        assert!(app.saved_queries.is_empty());
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "SELECT 3;");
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
        app.ws.explain_text = sample_plan.into();
        app.refresh_parsed_explain();
        app.ws.baseline_plan = app.ws.explain_plan.clone();
        app.ai_drawer_open = true;
        app.active_result_tab = ResultTab::Explain;
        app.send_ai_prompt("Why is orders query slow for 123-45-6789?".into(), cx);
    });
    draw(&mut cx);

    app.update(&mut cx, |app, cx| {
        assert!(app.ws.explain_plan.is_some());
        assert!(app.ai.pending_approval.is_some());
        // Must refuse executing pending DDL in READ mode.
        app.approve_and_run_ai_card(cx);
        assert!(app.ai.pending_approval.is_some());
        assert!(app.messages.last().unwrap().contains("requires Write"));
    });
    draw(&mut cx);
}

#[gpui_kit::test]
fn importing_saved_queries_lists_them_and_bad_files_change_nothing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = "default_profile = \"a\"\n\n[profiles.a]\nurl = \"postgres://u@127.0.0.1:1/db\"\n";
    let (app, mut cx) = open_app(cx, dir.path(), config, true, store());
    let good = dir.path().join("saved-queries.json");
    std::fs::write(
        &good,
        r#"[
            {"id": "ext-1", "title": "Daily report", "query": "SELECT 1;", "tags": ["report"], "createdAt": 1700000000000, "usageCount": 0},
            {"id": "ext-2", "title": "Top customers", "query": "SELECT * FROM customers;", "profile": "a", "createdAt": 1700000005000, "usageCount": 0}
        ]"#,
    )
    .unwrap();

    app.update(&mut cx, |app, cx| app.import_saved_queries(&good, cx));
    app.read_with(&cx, |app, _| {
        assert_eq!(app.settings_note, "Imported 2, updated 0, skipped 0.");
        assert_eq!(app.saved_queries.len(), 2);
        assert!(
            app.messages
                .iter()
                .any(|m| m == "Imported 2, updated 0, skipped 0.")
        );
        let titles: Vec<&str> = app.saved_queries.iter().map(|q| q.title.as_str()).collect();
        assert!(titles.contains(&"Daily report") && titles.contains(&"Top customers"));
    });
    draw(&mut cx);
    cx.simulate_accessibility_activation();
    draw(&mut cx);
    let tree = cx.update(|window, _| window.debug_a11y_tree_json().expect("a tree"));
    assert!(tree.contains("Saved query Daily report"), "{tree}");
    assert!(tree.contains("Saved query Top customers"), "{tree}");

    // A bad file changes nothing and says what is wrong.
    let bad = dir.path().join("bad.json");
    std::fs::write(&bad, "{not json").unwrap();
    app.update(&mut cx, |app, cx| app.import_saved_queries(&bad, cx));
    app.read_with(&cx, |app, _| {
        assert!(
            app.settings_note.contains("not valid JSON"),
            "{}",
            app.settings_note
        );
        assert_eq!(app.saved_queries.len(), 2);
    });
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
    app.update(cx, |app, cx| app.run_whole_tab(cx));
    wait_until(cx, app, sql, |app, _| app.ws.running.is_none());
}

/// [`run_and_wait`] for SQL that changes a whole table on purpose: says yes.
fn run_and_agree(cx: &mut VisualTestContext, app: &App, sql: &str) {
    run_and_wait(cx, app, sql);
    app.update(cx, |app, cx| {
        assert!(app.ws.whole_table.is_some(), "not asked about {sql}");
        app.confirm_whole_table(false, cx);
    });
    wait_until(cx, app, sql, |app, _| app.ws.running.is_none());
}

fn cell(cx: &VisualTestContext, app: &App, row: usize, col: usize) -> Option<String> {
    app.read_with(cx, |app, cx| {
        app.ws
            .pane
            .table
            .read(cx)
            .delegate()
            .value(row, col)
            .flatten()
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
    wait_until(cx, app, "run once", |app, _| app.ws.running.is_none());
    app.read_with(cx, |app, _| {
        assert_eq!(app.ws.pane.last_error, None);
        assert_eq!(app.ws.access_mode, AccessMode::Read, "the mode stays");
        assert!(app.toasts.is_empty() && app.ws.blocked_run.is_none());
        let audit = app.env.state_store.list_audit(5).unwrap();
        assert!(audit.iter().any(|a| a.access_mode == "WRITE"));
    });
    assert_eq!(exists(cx).as_deref(), Some("t"));

    run_and_wait(cx, app, "SELECT no_such_column");
    app.read_with(cx, |app, _| {
        assert!(app.ws.pane.last_error.is_some());
        assert!(app.toasts.is_empty(), "an ordinary error offers no mode");
    });

    // A function READ mode does not allow offers WRITE as well.
    run_and_wait(cx, app, "SELECT pg_sleep(0)");
    app.read_with(cx, |app, _| {
        let error = app.ws.pane.last_error.as_deref().unwrap();
        assert!(error.contains("switch to WRITE"), "{error}");
        assert_eq!(
            app.toasts[0].actions[0],
            ToastAction::RunOnce(AccessMode::Write)
        );
    });

    run_and_wait(cx, app, "DROP TABLE ui_blocked");
    app.update_in(cx, |app, window, cx| {
        app.run_toast_action(ToastAction::SwitchAndRun(AccessMode::Write), window, cx);
        assert_eq!(app.ws.access_mode, AccessMode::Write);
    });
    wait_until(cx, app, "switch and run", |app, _| app.ws.running.is_none());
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
        let error = app.ws.pane.last_error.as_deref().unwrap();
        assert!(error.contains("read-only transaction"), "{error}");
        assert_eq!(app.toasts.len(), 1);
    });
    app.update_in(cx, |app, window, cx| {
        app.run_toast_action(ToastAction::SwitchAndRun(AccessMode::Write), window, cx);
    });
    wait_until(cx, app, "the function", |app, _| app.ws.running.is_none());
    assert_eq!(exists(cx).as_deref(), Some("t"));
    run_and_wait(cx, app, "DROP TABLE ui_blocked; DROP FUNCTION ui_writes()");

    // Back to READ for the rest of the test.
    app.update(cx, |app, cx| app.set_access_mode(AccessMode::Read, cx));
}

/// Needs WRITE mode and `ui_t` with two rows, which it leaves as they were.
fn running_takes_the_selection_or_the_statement_at_the_caret(
    cx: &mut VisualTestContext,
    app: &App,
) {
    let script =
        "SELECT id FROM ui_t;\n\nUPDATE ui_t SET name = name WHERE id = 1;\nDELETE FROM ui_t";
    let mut run_at = |range: std::ops::Range<usize>| {
        set_sql(cx, app, script);
        app.update(cx, |app, cx| {
            app.active_result_tab = ResultTab::Messages;
            app.editor
                .update(cx, |editor, cx| editor.set_selected_range(range, cx));
            app.run_active_sql(cx);
        });
        wait_until(cx, app, "the statement", |app, _| app.ws.running.is_none());
        draw(cx);
        app.read_with(cx, |app, cx| {
            assert_eq!(app.ws.pane.last_error, None);
            assert_eq!(app.active_result_tab, ResultTab::Results);
            let sets = app.ws.pane.table.read(cx).delegate().results().len();
            let did: Vec<String> = app
                .ws
                .pane
                .outcomes
                .iter()
                .map(|o| o.summary.clone())
                .collect();
            (app.ws.pane.last_sql.clone(), sets, did)
        })
    };
    let update = script.find("UPDATE").unwrap();
    let delete = script.find("DELETE").unwrap();
    let only_update = "UPDATE ui_t SET name = name WHERE id = 1";

    // The caret's statement, and only that one.
    let caret = update + 10;
    assert_eq!(
        run_at(caret..caret),
        (only_update.into(), 0, vec!["1 row updated".into()])
    );
    assert_eq!(run_at(0..0), ("SELECT id FROM ui_t".into(), 1, vec![]));
    // A selection runs as it is, here over two statements.
    let (sql, sets, did) = run_at(0..delete);
    assert_eq!(sql, script[..delete]);
    assert_eq!((sets, did), (1, vec!["1 row updated".to_string()]));

    run_and_wait(cx, app, "SELECT count(*) FROM ui_t");
    assert_eq!(cell(cx, app, 0, 0).as_deref(), Some("2"), "no DELETE ran");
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
        assert_eq!(app.ws.access_mode, AccessMode::Read, "the ceiling holds");
        assert!(app.toasts.is_empty());

        app.ws.access_ceiling = AccessMode::Write;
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
    // The schema is read lazily, so right after connecting the databases
    // may still be on their way: wait for them as well.
    wait_until(&mut cx, &app, "connection", |app, _| {
        app.live().is_some() && !app.ws.catalog_loading && app.ws.server_tree.databases.is_some()
    });

    // READ is the default and cannot change anything.
    run_and_wait(&mut cx, &app, "CREATE TABLE ui_blocked (id int)");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.access_mode, AccessMode::Read);
        assert!(
            app.ws
                .pane
                .last_error
                .as_deref()
                .unwrap()
                .contains("READ mode")
        );
    });
    read_mode_offers_a_way_to_run_the_statement(&mut cx, &app);

    app.update(&mut cx, |app, cx| app.cycle_access_mode(cx));
    run_and_wait(
        &mut cx,
        &app,
        "DROP TABLE IF EXISTS ui_t; DROP TYPE IF EXISTS ui_mood; CREATE TYPE ui_mood AS ENUM ('low', 'high'); CREATE TABLE ui_t (id int PRIMARY KEY, name text); INSERT INTO ui_t VALUES (1, 'alpha'), (2, 'beta')",
    );
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));

    running_takes_the_selection_or_the_statement_at_the_caret(&mut cx, &app);

    // Two statements give two result sets, and the table one is editable.
    run_and_wait(
        &mut cx,
        &app,
        "SELECT id, name FROM ui_t ORDER BY id; SELECT 42 AS answer",
    );
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.ws.pane.table.read(cx).delegate().results().len(), 2);
    });
    app.update(&mut cx, |app, cx| app.show_result(1, cx));
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("42"));
    app.update(&mut cx, |app, cx| app.show_result(0, cx));
    wait_until(&mut cx, &app, "edit target", |app, _| {
        app.ws.pane.edit_target.is_some()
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
        assert!(
            app.ws
                .pane
                .staging_preview
                .as_deref()
                .unwrap()
                .contains("NULL")
        );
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
        assert!(
            app.ws
                .pane
                .staging_preview
                .as_deref()
                .unwrap()
                .contains("UPDATE")
        );
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| app.commit_staging(cx));
    wait_until(&mut cx, &app, "commit and reload", |app, cx| {
        !app.ws.pane.committing
            && app.ws.running.is_none()
            && app
                .ws
                .pane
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
    wait_until(&mut cx, &app, "plan", |app, _| app.ws.running.is_none());
    app.read_with(&cx, |app, _| {
        assert!(
            app.ws.explain_text.contains("ModifyTable"),
            "{}",
            app.ws.explain_text
        );
    });
    run_and_wait(&mut cx, &app, "SELECT count(*) FROM ui_t");
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("2"));

    // A server error reaches the user with its message.
    run_and_wait(&mut cx, &app, "SELECT * FROM ui_missing");
    app.read_with(&cx, |app, _| {
        assert!(
            app.ws
                .pane
                .last_error
                .as_deref()
                .unwrap()
                .contains("ui_missing")
        );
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
    wait_until(&mut cx, &app, "catalog", |app, _| !app.ws.catalog_loading);
    let table = app.read_with(&cx, |app, _| {
        app.ws
            .schema_index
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
        app.ws.object_detail.is_some()
    });
    app.read_with(&cx, |app, _| {
        let info = app
            .ws
            .object_detail
            .as_ref()
            .unwrap()
            .info
            .as_ref()
            .unwrap();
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
        matches!(app.ws.table_tree.parts.get(&table.oid), Some(Ok(_)))
    });
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        let Some(Ok(info)) = app.ws.table_tree.parts.get(&table.oid) else {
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
        app.ws.running.is_none()
    });
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));
    let oid = table.oid;
    app.update(&mut cx, |app, _| app.load_table_parts(oid));
    wait_until(&mut cx, &app, "the changed column", |app, _| {
        matches!(app.ws.table_tree.parts.get(&oid), Some(Ok(info))
            if info.columns[1].type_name == "character varying(40)")
    });
    app.read_with(&cx, |app, _| {
        let Some(Ok(info)) = app.ws.table_tree.parts.get(&oid) else {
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
        // The export of the result above says "Exported" too.
        app.messages
            .iter()
            .any(|m| m.starts_with("Exported ") && m.ends_with("ui_t.csv"))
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
        let mode = std::mem::replace(&mut app.ws.access_mode, AccessMode::Read);
        app.import_table(&table, incoming.clone(), &Default::default(), cx);
        assert!(app.messages.last().unwrap().contains("READ to WRITE"));
        app.ws.access_mode = mode;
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
        let mode = std::mem::replace(&mut app.ws.access_mode, AccessMode::Read);
        app.finish_ddl_dialog(true, window, cx);
        assert!(app.ddl_dialog.is_none());
        mode
    });
    wait_until(&mut cx, &app, "filtered rows", |app, _| {
        app.ws.running.is_none()
    });
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("5"));
    assert_eq!(cell(&cx, &app, 1, 0).as_deref(), Some("4"));
    app.update(&mut cx, |app, _| app.ws.access_mode = mode);

    // Roles and extensions open under the schemas, with scripts on each.
    app.update(&mut cx, |app, cx| {
        use super::server_tree::ServerGroup;
        app.toggle_server_group(ServerGroup::Roles, cx);
        app.toggle_server_group(ServerGroup::Extensions, cx);
        app.toggle_server_group(ServerGroup::Types, cx);
    });
    wait_until(&mut cx, &app, "roles, extensions and types", |app, _| {
        matches!(app.ws.server_tree.roles, Some(Ok(_)))
            && matches!(app.ws.server_tree.extensions, Some(Ok(_)))
            && matches!(app.ws.server_tree.types, Some(Ok(_)))
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        use super::object_menu::MenuCommand;
        use crate::scripts::{ExtensionScript, RoleScript};
        let Some(Ok(roles)) = &app.ws.server_tree.roles else {
            unreachable!()
        };
        assert!(roles.iter().all(|r| !r.name.starts_with("pg_")));
        let me = roles
            .first()
            .expect("at least the connecting role")
            .name
            .clone();
        let Some(Ok(exts)) = &app.ws.server_tree.extensions else {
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
        let Some(Ok(types)) = &app.ws.server_tree.types else {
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
        app.ws.dba.dash.has_data() && app.ws.dba.dash.panels.len() == crate::dashboard::PANELS.len()
    });
    // A second sample makes the first point on the graphs.
    app.update(&mut cx, |app, _| app.refresh_dashboard());
    wait_until(&mut cx, &app, "dashboard graphs", |app, _| {
        app.ws.dba.dash.history.len() >= 1
    });
    app.read_with(&cx, |app, _| {
        let dash = &app.ws.dba.dash;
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
        !app.ws.dba.sessions.activity.is_empty()
    });

    // A running statement shows on the Activity tab and is cancelled from
    // its own row.
    set_sql(&mut cx, &app, "SELECT pg_sleep(30) AS from_activity_tab");
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Dashboard;
        app.ws.access_mode = AccessMode::Write;
        app.run_active_sql(cx);
    });
    let mut sleeper = None;
    for _ in 0..100 {
        app.update(&mut cx, |app, _| {
            app.ws.dba.sessions.last_read = None;
            app.refresh_sessions();
        });
        wait_until(&mut cx, &app, "activity reply", |app, _| {
            !app.ws.dba.sessions.in_flight
        });
        sleeper = app.read_with(&cx, |app, _| {
            app.ws
                .dba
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
        app.read_with(&cx, |a, _| a.ws.dba.sessions.expanded),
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
        app.ws.running.is_none()
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(
            app.ws.dba.sessions.expanded,
            Some(pid),
            "the button is not a row click"
        );
        assert!(
            app.ws
                .dba
                .log
                .iter()
                .any(|l| l.contains(&format!("pg_cancel_backend({pid})"))),
            "{:?}",
            app.ws.dba.log
        );
    });
    // The row click focused the table, so its keys work: Esc hides the
    // query, Enter shows it again, E opens it in the editor, laid out.
    cx.simulate_keystrokes("escape");
    assert_eq!(app.read_with(&cx, |a, _| a.ws.dba.sessions.expanded), None);
    cx.simulate_keystrokes("enter");
    assert_eq!(
        app.read_with(&cx, |a, _| a.ws.dba.sessions.expanded),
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
    wait_until(&mut cx, &app, "cancel", |app, _| app.ws.running.is_none());

    // The notebook runs its cells in order.
    app.update(&mut cx, |app, cx| app.run_all_notebook_cells(cx));
    wait_until(&mut cx, &app, "notebook", |app, _| {
        app.ws.running.is_none() && app.ws.notebook_queue.is_empty()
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
            app.ws.pane.result_view.mode = mode;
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
        app.ws.pane.result_view.mode = super::result_view::ResultMode::Table;
    });
    // A failing cell shows its error and stops the rest.
    app.update_in(&mut cx, |app, window, cx| {
        app.notebook.cells[1].cell.value = "SELECT * FROM ui_missing_nb".into();
        app.select_notebook_cell(1, window, cx);
        app.run_all_notebook_cells(cx);
    });
    wait_until(&mut cx, &app, "failing notebook", |app, _| {
        app.ws.running.is_none() && app.ws.notebook_queue.is_empty()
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
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));
    // The databases are open under the connection from the start.
    app.read_with(&cx, |app, _| assert!(app.ws.server_tree.databases_open));
    app.update(&mut cx, |app, _| {
        app.load_server_group(ServerGroup::Databases)
    });
    // The list refreshes in place, so wait for the new database to show up.
    wait_until(
        &mut cx,
        &app,
        "databases",
        |app, _| matches!(&app.ws.server_tree.databases, Some(Ok(l)) if l.iter().any(|d| d.name == "ui_db_tmp")),
    );
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        let Some(Ok(list)) = &app.ws.server_tree.databases else {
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
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));

    app.update_in(&mut cx, |app, window, cx| {
        app.switch_database("ui_db_tmp2", window, cx)
    });
    wait_until(&mut cx, &app, "the other database", |app, _| {
        app.live().is_some()
            && !app.ws.catalog_loading
            && matches!(
                &app.ws.server_tree.databases,
                Some(Ok(l)) if l.iter().any(|d| d.name == "ui_db_tmp2")
            )
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.database_name(), "ui_db_tmp2");
        assert!(app.connection_label().starts_with("local/ui_db_tmp2"));
        assert!(app.ws.server_tree.databases_open);
        // The mode chosen for the connection is still on.
        assert_eq!(app.ws.access_mode, AccessMode::Write);
    });
    // A tool for the open database opens at once, one for another database
    // after switching to it.
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.open_database_tool("ui_db_tmp2", DatabaseTool::Notebook, window, cx);
        assert_eq!(app.active_rail, RailSection::Notebooks);
        assert_eq!(app.notebook.path, None);
        // A new file belongs to the database it was asked for on.
        app.open_database_tool("ui_db_tmp2", DatabaseTool::SqlFile, window, cx);
        assert_eq!(app.active_rail, RailSection::Sql);
        let tab = &app.tabs[app.active_tab];
        assert!(tab.sql.is_empty());
        let on = tab.conn.clone().unwrap();
        assert_eq!(app.target_name(&on), "local/ui_db_tmp2");
        // The assistant opens databases the same way.
        let mut ask = |app: &mut NexqlDesktopApp, name: &str, args: serde_json::Value| {
            ask_app(app, window, cx, name, args)
        };
        let listed = ask(app, "list_databases", serde_json::json!({}));
        assert!(listed.content.contains("ui_db_tmp2"), "{}", listed.content);
        let open = |database: &str| serde_json::json!({"name": "local", "database": database});
        assert!(ask(app, "connect_connection", open("no_such_db")).is_error);
        assert_eq!(app.ws.key(), key("local", Some("ui_db_tmp2")));
        assert!(!ask(app, "connect_connection", open(&home)).is_error);
        assert_eq!(app.ws.key(), key("local", None));
        let back = ask(app, "connect_connection", open("UI_DB_TMP2"));
        assert!(!back.is_error, "{}", back.content);
        assert_eq!(app.ws.key(), key("local", Some("ui_db_tmp2")));
        app.open_database_tool(&home, DatabaseTool::Psql, window, cx);
        // It was left open, so there is nothing to wait for.
        assert!(app.live().is_some());
    });
    wait_until(&mut cx, &app, "back home", |app, _| {
        app.live().is_some() && !app.ws.catalog_loading
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.database_name(), home);
        assert_eq!(app.ws.database_override, None);
        assert_eq!(app.active_rail, RailSection::Sql);
        assert_eq!(app.active_result_tab, ResultTab::Psql);
        assert!(app.ws.psql.is_some() || app.ws.psql_error.is_some());
        assert_eq!(app.ws.access_mode, AccessMode::Write);
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.stop_psql();
        // A database that is open elsewhere cannot be dropped.
        let other = WorkspaceKey {
            profile: Some("local".into()),
            database: Some("ui_db_tmp2".into()),
        };
        app.close_connection(other, window, cx);
    });
    run_and_wait(
        &mut cx,
        &app,
        &server_database_script(ServerDatabaseScript::Drop, "ui_db_tmp2"),
    );
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));

    // The Configuration tab lists pg_settings and writes ALTER SYSTEM
    // scripts that change and reset a setting.
    app.update(&mut cx, |app, cx| app.open_dba_tab(DbaTab::Config, cx));
    wait_until(&mut cx, &app, "settings", |app, _| {
        app.ws.dba.config.data.loaded
    });
    app.read_with(&cx, |app, _| {
        let c = &app.ws.dba.config;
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
        app.ws
            .dba
            .config
            .search
            .update(cx, |input, cx| input.set_value("work_mem", window, cx));
        // set_value does not emit a change; typing does.
        app.ws.dba.config.needle = "work_mem".into();
    });
    app.read_with(&cx, |app, _| {
        let shown = app.ws.dba.config.shown();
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
        app.ws
            .dba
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
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));
    app.update(&mut cx, |app, _| app.refresh_settings());
    wait_until(&mut cx, &app, "the changed setting", |app, _| {
        app.ws
            .dba
            .config
            .data
            .settings
            .iter()
            .any(|s| s.name == "work_mem" && s.value == "8192")
    });
    app.update(&mut cx, |app, cx| {
        app.ws.dba.config.filter = SettingsFilter::Changed;
        cx.notify();
    });
    app.read_with(&cx, |app, _| {
        let s = app.ws.dba.config.shown();
        assert!(s.iter().all(|s| s.changed()));
        assert_eq!(s[0].source, "configuration file");
    });
    let reset = config_script(ConfigScript::ResetSystem, &changed, "x").unwrap();
    run_and_wait(&mut cx, &app, &reset);
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));
    app.update(&mut cx, |app, cx| {
        app.ws.dba.config.filter = SettingsFilter::All;
        app.reload_config(cx);
    });
    wait_until(&mut cx, &app, "the reload", |app, _| {
        app.ws.dba.log.iter().any(|l| l.contains("pg_reload_conf"))
    });
    wait_until(&mut cx, &app, "the reset setting", |app, _| {
        !app.ws.dba.config.in_flight
            && app
                .ws
                .dba
                .config
                .data
                .settings
                .iter()
                .any(|s| s.name == "work_mem" && s.value == "4096")
    });
    app.read_with(&cx, |app, _| {
        assert!(
            app.ws
                .dba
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
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));
    app.update(&mut cx, |app, cx| {
        app.toggle_server_group(ServerGroup::Publications, cx)
    });
    let find_pub = |app: &NexqlDesktopApp| match app
        .ws
        .server_tree
        .objects
        .get(&ServerObjectKind::Publication)
    {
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
        app.read_with(&cx, |app, _| {
            assert_eq!(app.ws.pane.last_error, None, "{sql}")
        });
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
        app.ws
            .schema_index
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
        app.ws
            .object_detail
            .as_ref()
            .is_some_and(|d| !d.dependencies.is_empty())
    });
    let view_oid = app.read_with(&cx, |app, _| find_obj(app, "ui_dep_v").unwrap().oid);
    app.read_with(&cx, |app, _| {
        let deps = &app.ws.object_detail.as_ref().unwrap().dependencies;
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
        assert_eq!(
            app.ws.selected_object.as_ref().map(|o| o.oid),
            Some(view_oid)
        )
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
        let d = &app.ws.dba.diff;
        d.source_schema
            .update(cx, |i, cx| i.set_value("ui_diff_src", window, cx));
        d.target_schema
            .update(cx, |i, cx| i.set_value("ui_diff_tgt", window, cx));
        app.run_schema_diff(cx);
        assert!(app.ws.dba.diff.running);
    });
    wait_until(&mut cx, &app, "schema diff", |app, _| {
        !app.ws.dba.diff.running
    });
    app.read_with(&cx, |app, _| {
        let Some(Ok(c)) = &app.ws.dba.diff.result else {
            panic!(
                "{:?}",
                app.ws.dba.diff.result.as_ref().map(|r| r.as_ref().err())
            )
        };
        // items differs, tags is only in the source, old only in the target.
        assert_eq!(c.counts(), [1, 1, 1, 0]);
        assert!(app.ws.dba.diff.open.contains("items"));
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
    app.update(&mut cx, |app, cx| app.run_whole_tab(cx));
    wait_until(&mut cx, &app, "the diff script", |app, _| {
        app.ws.running.is_none()
    });
    app.update(&mut cx, |app, cx| {
        app.ws.dba.diff.source_profile = Some("locked".into());
        app.run_schema_diff(cx);
    });
    wait_until(&mut cx, &app, "schema diff again", |app, _| {
        !app.ws.dba.diff.running
    });
    app.read_with(&cx, |app, _| {
        let Some(Ok(c)) = &app.ws.dba.diff.result else {
            panic!(
                "{:?}",
                app.ws.dba.diff.result.as_ref().map(|r| r.as_ref().err())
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
    app.update_in(&mut cx, |app, window, cx| {
        app.connect_profile("locked", window, cx)
    });
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.ws.access_mode, AccessMode::Read);
        assert!(app.ws.pane.table.read(cx).delegate().results().is_empty());
        assert!(app.live().is_none());
    });
    wait_until(&mut cx, &app, "second connection", |app, _| {
        app.live().is_some()
    });
    app.update(&mut cx, |app, cx| app.cycle_access_mode(cx));
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.access_mode, AccessMode::Read)
    });
}

#[gpui_kit::test]
fn saved_settings_load_again_and_nothing_identifies_the_device(cx: &mut TestAppContext) {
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
        assert_eq!(app.env.settings.keymap_preset, "standard");
    });
    assert!(!dir.path().join("data").join("device_id").exists());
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
fn connection_folders_nest_fold_and_filter_by_tag(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = r#"
[profiles.eu]
host = "eu.internal"
folder = "prod/eu"
tags = ["prod", "billing"]

[profiles.us]
host = "us.internal"
folder = "prod"
tags = ["prod"]

[profiles.old]
host = "old.internal"

[profiles.old.desktop]
group = "Legacy"

[profiles.local]
host = "localhost"
"#;
    let (app, mut cx) = open_app(cx, dir.path(), config, true, store());
    app.read_with(&cx, |app, _| {
        assert_eq!(
            app.profile_groups.get("eu").map(String::as_str),
            Some("prod/eu")
        );
        assert_eq!(
            app.profile_groups.get("old").map(String::as_str),
            Some("Legacy")
        );
        assert_eq!(app.profile_groups.get("local"), None);
    });
    draw(&mut cx);
    for selector in [
        "conn-folder-prod",
        "conn-folder-prod/eu",
        "conn-eu",
        "conn-local",
    ] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector} not drawn");
    }

    app.update(&mut cx, |app, _| app.table_filter = "tag:billing".into());
    draw(&mut cx);
    assert!(cx.debug_bounds("conn-eu").is_some());
    assert!(cx.debug_bounds("conn-us").is_none());
    assert!(cx.debug_bounds("conn-local").is_none());

    app.update(&mut cx, |app, _| {
        app.table_filter.clear();
        app.folded_folders.insert("prod".into());
    });
    draw(&mut cx);
    assert!(cx.debug_bounds("conn-folder-prod").is_some());
    assert!(cx.debug_bounds("conn-eu").is_none());
    assert!(cx.debug_bounds("conn-local").is_some());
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
        assert_eq!(app.ws.access_mode, AccessMode::Read);
        // Run in READ mode only opens the tab: nothing is sent to a server.
        app.finish_ddl_dialog(true, window, cx);
    });
    app.read_with(&cx, |app, cx| {
        assert!(app.ddl_dialog.is_none());
        assert!(app.ws.running.is_none());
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
        app.ws.access_mode = AccessMode::Write;
        let r = ask_app(app, window, cx, "set_access_mode", json!({"mode": "read"}));
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(app.ws.access_mode, AccessMode::Read);
        let r = ask_app(app, window, cx, "set_access_mode", json!({"mode": "write"}));
        assert!(r.is_error);
        assert_eq!(app.ws.access_mode, AccessMode::Read);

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

        // Notebooks open by name, and only from the app's own folder.
        let folder = app.env.data_dir.join("notebooks");
        std::fs::create_dir_all(&folder).unwrap();
        let saved = crate::notebook::NotebookDocument::new_scratch()
            .to_pgsql_string_sanitized()
            .unwrap();
        std::fs::write(folder.join("Monthly claims.pgsql"), &saved).unwrap();
        std::fs::write(app.env.data_dir.join("outside.pgsql"), &saved).unwrap();
        let r = ask_app(app, window, cx, "list_notebooks", json!({}));
        assert!(r.content.contains("Monthly claims.pgsql"), "{}", r.content);
        let name = json!({"name": "monthly claims"});
        let r = ask_app(app, window, cx, "open_notebook", name);
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(app.active_rail, RailSection::Notebooks);
        assert!(app.notebook.path.is_some());
        let name = json!({"name": "../outside.pgsql"});
        assert!(ask_app(app, window, cx, "open_notebook", name).is_error);
        app.active_rail = RailSection::Sql;
        let r = ask_app(
            app,
            window,
            cx,
            "app_navigate",
            json!({"id": "new_notebook"}),
        );
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(app.active_rail, RailSection::Notebooks);
        assert_eq!(app.notebook.path, None);
        assert!(ask_app(app, window, cx, "list_databases", json!({})).is_error);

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
fn hipaa_strict_masks_values_in_what_goes_with_a_chat_message(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let sql = "SELECT * FROM visits WHERE chart_no = 48213 AND name = 'Maya Smith'";
    let sent = |app: &super::NexqlDesktopApp| {
        let (items, _) = app.chat_context("Why is this slow?", sql);
        assert_eq!(items.len(), 1, "the editor's SQL goes along");
        items[0].content.clone()
    };
    app.read_with(&cx, |app, _| assert_eq!(sent(app), sql));
    app.update_in(&mut cx, |app, window, cx| {
        app.env.settings.privacy = PrivacyMode::HipaaStrict;
        let sent = sent(app);
        assert!(!sent.contains("48213") && !sent.contains("Maya"), "{sent}");
        assert!(sent.contains("chart_no"), "{sent}");
        app.open_assistant(
            crate::ext::AgentIntent::ExplainError {
                sql: String::new(),
                error: "ERROR 23505: duplicate key\nKey (name)=(Maya) already exists.".into(),
            },
            window,
            cx,
        );
        let chat = format!("{:?}", app.ai.items);
        assert!(chat.contains("23505") && !chat.contains("Maya"), "{chat}");
    });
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
            app.ws.result_views.entry(Some(id)).or_default().mode = mode;
        });
        draw(&mut cx);
    }
    for kind in ChartKind::ALL {
        app.update(&mut cx, |app, _| {
            let view = app.ws.result_views.entry(Some(id)).or_default();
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
        let view = app.ws.result_views.entry(Some(id)).or_default();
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

    // One INSERT per row, and HTML as a whole document, from the strip options.
    app.update(&mut cx, |app, cx| {
        let view = app.ws.result_views.entry(Some(id)).or_default();
        view.export.insert_per_row = true;
        view.export.html_document = true;
        app.export_view_rows(Some(id), CopyFormat::SqlInsert, Strip::Copy, cx);
    });
    let per_row = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
    assert_eq!(per_row.matches("INSERT INTO").count(), 10, "{per_row}");
    app.update(&mut cx, |app, cx| {
        app.export_view_rows(Some(id), CopyFormat::Html, Strip::Copy, cx);
    });
    let html = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
    assert!(
        html.starts_with("<!DOCTYPE html>") && html.contains("<th>status</th>"),
        "{html}"
    );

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
        app.ws
            .result_views
            .entry(Some(id))
            .or_default()
            .filter
            .clear();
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
fn dependencies_menu_opens_a_read_only_query_for_named_objects(cx: &mut TestAppContext) {
    use super::object_menu::MenuCommand;
    use nexql_desktop_engine::catalog::DependencyTarget;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        app.run_menu_command(
            MenuCommand::Dependencies(
                DependencyTarget::Type {
                    schema: "sales".into(),
                    name: "money_t".into(),
                },
                "sales.money_t".into(),
            ),
            window,
            cx,
        )
    });
    let tab = app.read_with(&cx, |app, _| app.tabs.last().cloned().unwrap());
    assert_eq!(tab.title, "sales_money_t_dependencies.sql");
    assert!(tab.sql.starts_with("-- Dependencies of sales.money_t"));
    assert!(tab.sql.contains("WITH RECURSIVE me(c, o)"));
    assert!(
        tab.sql
            .contains("n.nspname = 'sales' AND t.typname = 'money_t'")
    );
}

#[gpui_kit::test]
fn breadcrumb_follows_dependency_rows_and_resets_from_the_explorer(cx: &mut TestAppContext) {
    use super::explorer::ObjectDetail;
    use nexql_desktop_engine::catalog::{Dependency, DependencyType};
    use nexql_desktop_engine::{DbObject, ObjectKind};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let object = |oid: u32, name: &str, kind: ObjectKind| DbObject {
        oid,
        schema: "public".into(),
        name: name.into(),
        kind,
        row_estimate: None,
        arguments: None,
        from_extension: false,
    };
    let a = object(1, "orders", ObjectKind::Table);
    let b = object(2, "v_orders", ObjectKind::View);
    let c = object(3, "v_report", ObjectKind::View);
    let other = object(4, "other", ObjectKind::Sequence);
    let dep = |target: &DbObject| Dependency {
        depends_on: false,
        kind: target.kind.label().to_string(),
        identity: format!("public.{}", target.name),
        deptype: DependencyType::Normal,
        automatic: false,
        columns: vec!["customer_id".into()],
        depth: 1,
        via: None,
        relation: Some(target.oid),
        routine: None,
        path: Vec::new(),
    };
    app.update_in(&mut cx, |app, window, cx| {
        app.ws.schema_index.borrow_mut().objects.extend([
            a.clone(),
            b.clone(),
            c.clone(),
            other.clone(),
        ]);
        app.select_object(a.clone(), window, cx);
        app.ws.object_detail = Some(ObjectDetail {
            dependencies: vec![dep(&b)],
            ..Default::default()
        });
        let trail: Vec<_> = app
            .ws
            .dep_trail
            .crumbs()
            .iter()
            .map(|c| c.name.clone())
            .collect();
        assert_eq!(trail, ["orders"]);
    });
    let click = |cx: &mut VisualTestContext, selector: &'static str| {
        draw(cx);
        let at = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"))
            .center();
        cx.simulate_click(at, gpui_kit::Modifiers::none());
        draw(cx);
    };
    let trail = |cx: &VisualTestContext, app: &App| -> Vec<String> {
        app.read_with(cx, |app, _| {
            app.ws
                .dep_trail
                .crumbs()
                .iter()
                .map(|c| c.name.clone())
                .collect()
        })
    };

    // A row click opens B and appends it.
    click(&mut cx, "dep-false-0");
    assert_eq!(trail(&cx, &app), ["orders", "v_orders"]);
    assert_eq!(
        app.read_with(&cx, |app, _| app.ws.selected_object.as_ref().map(|o| o.oid)),
        Some(2)
    );

    // B's row opens C: the trail keeps the path.
    app.update(&mut cx, |app, _| {
        app.ws.object_detail = Some(ObjectDetail {
            dependencies: vec![dep(&c)],
            ..Default::default()
        });
    });
    click(&mut cx, "dep-false-0");
    assert_eq!(trail(&cx, &app), ["orders", "v_orders", "v_report"]);
    assert_eq!(
        app.read_with(&cx, |app, _| app.ws.selected_object.as_ref().map(|o| o.oid)),
        Some(3)
    );
    app.update(&mut cx, |app, _| {
        app.ws.object_detail = Some(ObjectDetail {
            transitive: true,
            ..Default::default()
        });
    });

    // Clicking crumb A goes back to A and drops B and C.
    click(&mut cx, "dep-crumb-0");
    assert_eq!(trail(&cx, &app), ["orders"]);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.selected_object.as_ref().map(|o| o.oid), Some(1));
        assert_eq!(app.active_result_tab, ResultTab::Object);
    });
    draw(&mut cx);
    assert!(
        cx.debug_bounds("object-preview-btn").is_some(),
        "the view shows the object again"
    );

    // Selecting another object in the explorer starts a new trail.
    app.update_in(&mut cx, |app, window, cx| {
        app.click_object(&other, 1, window, cx);
    });
    assert_eq!(trail(&cx, &app), ["other"]);
    assert_eq!(
        app.read_with(&cx, |app, _| app.ws.selected_object.as_ref().map(|o| o.oid)),
        Some(4)
    );
}

#[gpui_kit::test]
fn breadcrumb_extends_with_a_transitive_rows_full_path(cx: &mut TestAppContext) {
    use super::explorer::ObjectDetail;
    use super::object_view::dependency_path_text;
    use nexql_desktop_engine::catalog::{Dependency, DependencyPathStep, DependencyType};
    use nexql_desktop_engine::{DbObject, ObjectKind};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let object = |oid: u32, name: &str, kind: ObjectKind| DbObject {
        oid,
        schema: "public".into(),
        name: name.into(),
        kind,
        row_estimate: None,
        arguments: None,
        from_extension: false,
    };
    let a = object(1, "orders", ObjectKind::Table);
    let b = object(2, "v_orders", ObjectKind::View);
    let c = object(3, "v_report", ObjectKind::View);
    let step = |name: &str, columns: &[&str]| DependencyPathStep {
        identity: format!("public.{name}"),
        columns: columns.iter().map(|c| c.to_string()).collect(),
    };
    let row = |target: &DbObject, path: Vec<DependencyPathStep>| Dependency {
        depends_on: false,
        kind: target.kind.label().to_string(),
        identity: format!("public.{}", target.name),
        deptype: DependencyType::Normal,
        automatic: false,
        columns: Vec::new(),
        depth: 2,
        via: Some("public.v_orders".into()),
        relation: Some(target.oid),
        routine: None,
        path,
    };
    let trail = |cx: &VisualTestContext, app: &App| -> Vec<String> {
        app.read_with(cx, |app, _| {
            app.ws
                .dep_trail
                .crumbs()
                .iter()
                .map(|c| c.name.clone())
                .collect()
        })
    };
    let selected = |cx: &VisualTestContext, app: &App| -> Option<u32> {
        app.read_with(cx, |app, _| app.ws.selected_object.as_ref().map(|o| o.oid))
    };
    let click = |cx: &mut VisualTestContext, selector: &'static str| {
        draw(cx);
        let at = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"))
            .center();
        cx.simulate_click(at, gpui_kit::Modifiers::none());
        draw(cx);
    };

    // orders -> (v_orders, through customer_id) -> v_report, two steps away.
    let far = row(
        &c,
        vec![
            step("orders", &[]),
            step("v_orders", &["customer_id"]),
            step("v_report", &[]),
        ],
    );
    let text = dependency_path_text(&far).expect("a path text");
    assert!(text.contains("v_orders (customer_id)"), "{text}");
    assert_eq!(text, "orders › v_orders (customer_id) › v_report");
    app.update_in(&mut cx, |app, window, cx| {
        app.ws
            .schema_index
            .borrow_mut()
            .objects
            .extend([a.clone(), b.clone(), c.clone()]);
        app.select_object(a.clone(), window, cx);
        app.ws.object_detail = Some(ObjectDetail {
            transitive: true,
            dependencies: vec![far.clone()],
            ..Default::default()
        });
    });
    draw(&mut cx);
    assert!(
        cx.debug_bounds("dep-path-false-0").is_some(),
        "the path line is drawn in Transitive mode"
    );

    // One click adds the whole path, ending at the object that opened.
    click(&mut cx, "dep-false-0");
    assert_eq!(trail(&cx, &app), ["orders", "v_orders", "v_report"]);
    assert_eq!(selected(&cx, &app), Some(3));

    // A row that leads back to an object already on the trail: the trail
    // goes back to it and ends there, so "current" is the open object.
    let back = row(&a, vec![step("v_report", &[]), step("orders", &[])]);
    app.update(&mut cx, |app, _| {
        app.ws.object_detail = Some(ObjectDetail {
            transitive: true,
            dependencies: vec![back],
            ..Default::default()
        });
    });
    click(&mut cx, "dep-false-0");
    assert_eq!(trail(&cx, &app), ["orders"]);
    assert_eq!(selected(&cx, &app), Some(1));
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
        let mut index = app.ws.schema_index.borrow_mut();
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
        assert_eq!(app.ws.erd_schema.as_deref(), Some("sales"));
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

/// The default shortcuts of the machine the tests run on.
fn key_set() -> KeySet {
    Settings::default().key_set()
}

/// What this platform presses where Linux presses `keys`: the command's own
/// default for a table shortcut, else (a key of the text input) `cmd` for
/// `ctrl` on macOS.
fn on_platform(keys: &str) -> String {
    if !cfg!(target_os = "macos") {
        return keys.to_string();
    }
    match crate::commands::COMMANDS.iter().find(|c| c.keys == keys) {
        Some(command) => crate::commands::default_keys(command, key_set()),
        None => keys.replace("ctrl-", "cmd-"),
    }
}

/// Opens the app with its shortcuts bound, as `run` does.
fn open_bound_app(cx: &mut TestAppContext, dir: &Path) -> (App, VisualTestContext) {
    let (app, mut cx) = open_app(cx, dir, "", true, store());
    cx.update(|window, cx| {
        let keymap = app.read(cx).keymap.clone();
        let problems =
            crate::commands::apply_keymap(&keymap, key_set(), cfg!(target_os = "macos"), cx);
        assert!(problems.is_empty(), "{problems:?}");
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
            let keys = crate::commands::default_keys(command, key_set());
            let strokes: Vec<_> = keys
                .split_whitespace()
                .map(|k| gpui_kit::Keystroke::parse(Box::leak(k.into())).unwrap())
                .collect();
            // No prefix may run something on its own either.
            for n in 1..=strokes.len() {
                let (found, pending) = cx
                    .key_bindings()
                    .borrow()
                    .bindings_for_input(&strokes[..n], &stack);
                // The editor hears these first and passes them on; the
                // tests around this one press them. Its own Replace is
                // Ctrl+H, or Cmd+Shift+F on macOS.
                let replaces = if cfg!(target_os = "macos") {
                    "format_sql"
                } else {
                    "replace"
                };
                let passed_on = ["close_overlay", "run", "find", replaces].contains(&command.id);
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
                    shadowed.push(format!("{} ({keys}): {by:?}", command.id));
                }
            }
        }
    });
    assert!(shadowed.is_empty(), "{shadowed:#?}");
}

#[gpui_kit::test]
fn find_and_replace_open_in_the_sql_and_notebook_editors(cx: &mut TestAppContext) {
    use super::find_bar::FindTarget;
    use super::notebook_view::CellKey;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    app.update_in(&mut cx, |app, window, cx| {
        app.editor.update(cx, |editor, cx| {
            editor.set_value("select 1;\nselect 2;\nSELECT 3;", window, cx)
        });
    });
    let bar = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, cx| {
            let bar = app.find.as_ref().expect("find bar");
            let selected = app.editor.read(cx).selected_range();
            (
                bar.open,
                bar.replace_open,
                bar.target,
                bar.label(),
                selected,
            )
        })
    };
    let value = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, cx| app.editor.read(cx).value().to_string())
    };

    // Ctrl+F opens find; typing finds every match, case ignored.
    cx.simulate_keystrokes(&on_platform("ctrl-f"));
    draw(&mut cx);
    cx.simulate_input("select");
    draw(&mut cx);
    let (open, replace, target, label, selected) = bar(&mut cx);
    assert!(open && !replace);
    assert_eq!(target, FindTarget::Query);
    assert_eq!(label, "1 of 3");
    assert_eq!(selected, 0..6);
    // Enter, Shift+Enter and F3 move between them.
    cx.simulate_keystrokes("enter");
    assert_eq!(bar(&mut cx).3, "2 of 3");
    cx.simulate_keystrokes("f3");
    assert_eq!(bar(&mut cx).3, "3 of 3");
    cx.simulate_keystrokes("shift-enter");
    assert_eq!(bar(&mut cx).3, "2 of 3");

    // Match case and an invalid regex.
    app.update(&mut cx, |app, cx| {
        app.find.as_mut().unwrap().options.match_case = true;
        app.refresh_find_from_query(cx);
    });
    assert_eq!(
        bar(&mut cx).3,
        "2 of 2",
        "only `select 2` from the caret on"
    );
    app.update_in(&mut cx, |app, window, cx| {
        let bar = app.find.as_mut().unwrap();
        bar.options.regex = true;
        bar.query.update(cx, |q, cx| q.set_value("(", window, cx));
        app.refresh_find_from_query(cx);
    });
    assert!(bar(&mut cx).3.starts_with("Invalid regular expression"));
    app.update_in(&mut cx, |app, window, cx| {
        let bar = app.find.as_mut().unwrap();
        bar.options.match_case = false;
        bar.query
            .update(cx, |q, cx| q.set_value(r"select (\d)", window, cx));
        bar.replacement
            .update(cx, |q, cx| q.set_value("pick $1", window, cx));
        app.refresh_find_from_query(cx);
    });
    assert_eq!(bar(&mut cx).3, "2 of 3");

    // Replace one, then replace all as one undo step.
    app.update_in(&mut cx, |app, window, cx| app.replace_one(window, cx));
    assert_eq!(value(&mut cx), "select 1;\npick 2;\nSELECT 3;");
    assert_eq!(bar(&mut cx).3, "2 of 2");
    app.update_in(&mut cx, |app, window, cx| {
        app.replace_all_matches(window, cx)
    });
    assert_eq!(value(&mut cx), "pick 1;\npick 2;\npick 3;");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.tabs[app.active_tab].sql, "pick 1;\npick 2;\npick 3;")
    });
    assert_eq!(bar(&mut cx).3, "No results");
    app.update_in(&mut cx, |app, window, cx| {
        app.editor.update(cx, |e, cx| e.focus(window, cx))
    });
    cx.simulate_keystrokes(&on_platform("ctrl-z"));
    assert_eq!(value(&mut cx), "select 1;\npick 2;\nSELECT 3;");

    // Escape closes the bar and gives the keys back to the editor.
    cx.simulate_keystrokes(&on_platform("ctrl-f"));
    draw(&mut cx);
    cx.simulate_keystrokes("escape");
    assert!(!bar(&mut cx).0);
    cx.update(|window, cx| {
        assert!(
            gpui_kit::Focusable::focus_handle(app.read(cx).editor.read(cx), cx).is_focused(window)
        )
    });

    // Ctrl+H opens replace, seeded with the selection.
    app.update(&mut cx, |app, cx| {
        app.editor
            .update(cx, |e, cx| e.set_selected_range(0..4, cx))
    });
    cx.simulate_keystrokes(&on_platform("ctrl-h"));
    draw(&mut cx);
    let (open, replace, ..) = bar(&mut cx);
    assert!(open && replace);
    app.read_with(&cx, |app, cx| {
        assert_eq!(
            app.find.as_ref().unwrap().query.read(cx).value().as_str(),
            "sele"
        )
    });
    cx.simulate_keystrokes("escape");

    // Notebook SQL cells, notes and the plain-SQL view are searchable too.
    let target =
        |cx: &mut VisualTestContext| app.read_with(cx, |app, _| app.find.as_ref().unwrap().target);
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Notebooks;
        app.select_notebook_cell(1, window, cx);
        app.notebook_cell_key(CellKey::Edit, window, cx);
    });
    draw(&mut cx);
    cx.simulate_keystrokes(&on_platform("ctrl-f"));
    draw(&mut cx);
    assert_eq!(target(&mut cx), FindTarget::NotebookSql);
    cx.simulate_keystrokes("escape");

    app.update_in(&mut cx, |app, window, cx| {
        app.select_notebook_cell(0, window, cx);
        app.notebook_cell_key(CellKey::Edit, window, cx);
    });
    draw(&mut cx);
    cx.simulate_keystrokes(&on_platform("ctrl-f"));
    draw(&mut cx);
    assert_eq!(target(&mut cx), FindTarget::NotebookNote);
    cx.simulate_keystrokes("escape");

    app.update_in(&mut cx, |app, window, cx| {
        app.toggle_notebook_view(window, cx)
    });
    draw(&mut cx);
    cx.simulate_keystrokes(&on_platform("ctrl-f"));
    draw(&mut cx);
    assert_eq!(target(&mut cx), FindTarget::NotebookText);
    assert!(app.read_with(&cx, |app, _| app.find.as_ref().unwrap().open));
    cx.simulate_keystrokes("escape");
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
        cx.simulate_keystrokes(&on_platform("ctrl-t"));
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
        cx.simulate_keystrokes(&on_platform("ctrl-enter"));
        draw(&mut cx);
        app.read_with(&cx, |app, cx| {
            assert!(
                app.ws.pane.last_error.is_some() || !app.messages.is_empty(),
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
        cx.simulate_keystrokes(&on_platform("ctrl-k"));
        draw(&mut cx);
        app.read_with(&cx, |app, _| assert!(app.palette_open, "{preset}"));
        cx.simulate_keystrokes("escape");
        draw(&mut cx);
        app.read_with(&cx, |app, _| assert!(!app.palette_open, "{preset}"));
    }
}

#[gpui_kit::test]
fn shortcuts_work_with_nothing_open(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            while !app.tabs.is_empty() {
                app.close_tab(0, window, cx);
            }
        });
        window.blur(cx);
    });
    draw(&mut cx);
    // Twice: closing the palette focuses the editor, which is not on screen.
    for _ in 0..2 {
        cx.simulate_keystrokes(&on_platform("ctrl-k"));
        draw(&mut cx);
        app.read_with(&cx, |app, _| assert!(app.palette_open));
        cx.simulate_keystrokes("escape");
        draw(&mut cx);
        app.read_with(&cx, |app, _| assert!(!app.palette_open));
    }
    // What the palette opened keeps its own focus.
    cx.simulate_keystrokes(&on_platform("ctrl-k"));
    draw(&mut cx);
    cx.simulate_input("theme");
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.palette_input.read(cx).value().as_ref(), "theme");
    });
}

#[gpui_kit::test]
fn a_recorded_shortcut_works_at_once_and_is_kept(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let path = dir.path().join("config/keymap.json");
    let saved = || crate::settings::load_keymap(&path, key_set(), |_| true).0;

    // Find the sidebar command by name, and give it F9.
    cx.simulate_keystrokes("f1");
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
    cx.simulate_keystrokes(&on_platform("ctrl-b"));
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
        let taken = on_platform("ctrl-s");
        app.set_shortcut("run", &taken, cx);
        assert_eq!(app.keymap["run"], taken);
        assert_eq!(app.keymap["save_query"], "");
        assert_eq!(app.keys_for("save_query"), None);
    });
    assert_eq!(saved()["save_query"], "");
    cx.simulate_keystrokes("f1");
    draw(&mut cx);
    cx.simulate_keystrokes("enter a enter");
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        assert!(!app.keymap.values().any(|keys| keys == "a"));
        app.reset_all_shortcuts(cx);
        assert_eq!(app.keymap, crate::commands::default_keymap(key_set()));
    });
    assert_eq!(saved(), crate::commands::default_keymap(key_set()));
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
                conn: None,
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

fn object(oid: u32, schema: &str, name: &str) -> nexql_desktop_engine::DbObject {
    nexql_desktop_engine::DbObject {
        oid,
        schema: schema.into(),
        name: name.into(),
        kind: nexql_desktop_engine::ObjectKind::Table,
        row_estimate: None,
        arguments: None,
        from_extension: false,
    }
}

fn catalog_of(
    workspace: super::conn_workspace::WorkspaceId,
    objects: Vec<nexql_desktop_engine::DbObject>,
) -> UiEvent {
    UiEvent::Catalog {
        workspace,
        result: Ok((objects, Vec::new(), Vec::new())),
    }
}

#[gpui_kit::test]
fn a_link_opens_only_on_the_connection_of_its_answer(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = "[profiles.here]\nurl = \"postgres://x@127.0.0.1:1/x\"\n\n\
                  [profiles.there]\nurl = \"postgres://x@127.0.0.1:1/y\"\n";
    let (app, mut cx) = open_app(cx, dir.path(), config, true, store());
    let here = key("here", None);
    let there = key("there", None);
    let link = "nexql://object/7/public/orders";

    app.update_in(&mut cx, |app, window, cx| {
        // Both databases have a `public.orders`, under different oids.
        app.show_workspace(there.clone(), window, cx);
        app.ws.conn = ConnState::Connecting;
        app.ws.schema_index.borrow_mut().objects = vec![object(7, "public", "orders")];
        app.show_workspace(here.clone(), window, cx);
        app.ws.conn = ConnState::Connecting;
        app.ws.schema_index.borrow_mut().objects = vec![object(99, "public", "orders")];

        // Not a link to an object, or none that says where it came from.
        for url in ["nexql://object/7", "file:///etc/passwd"] {
            app.open_chat_link(Some(&there), url, window, cx);
        }
        app.open_chat_link(None, link, window, cx);
        app.open_chat_link(Some(&key("removed", None)), link, window, cx);
        assert_eq!(app.ws.key(), here);
        assert!(app.ws.selected_object.is_none());
        assert!(
            app.messages
                .iter()
                .any(|m| m.contains("removed no longer exists"))
        );

        // An answer is linked against its own schema, not the one on screen.
        let index = app.link_index(&there).unwrap();
        assert_eq!(index.target("public.orders").as_deref(), Some(link));

        app.table_filter = "nothing".into();
        app.sidebar_open = false;
        app.unfolded_dbs.remove(&there.label());
        app.open_chat_link(Some(&there), link, window, cx);
        assert_eq!(app.ws.key(), there);
        // Still connecting: nothing is chosen until its schema is here.
        assert!(app.ws.selected_object.is_none());
        let id = app.ws.id;
        app.handle_event(
            catalog_of(id, vec![object(7, "public", "orders")]),
            window,
            cx,
        );
        assert_eq!(app.ws.selected_object.as_ref().unwrap().oid, 7);
        assert!(app.ws.expanded_schemas.contains("public"));
        assert!(
            app.ws
                .table_tree
                .open_groups
                .contains(&("public".into(), "Tables"))
        );
        assert!(app.sidebar_open && app.table_filter.is_empty());
        assert!(app.unfolded_dbs.contains(&there.label()));
        assert_eq!(app.active_result_tab, ResultTab::Object);
        assert!(app.parked[&here].selected_object.is_none());

        // A link that was waiting is forgotten when the person moves away.
        app.ws.catalog_loading = true;
        app.ws.selected_object = None;
        app.open_chat_link(Some(&there), link, window, cx);
        app.show_workspace(here.clone(), window, cx);
        app.handle_event(
            catalog_of(id, vec![object(7, "public", "orders")]),
            window,
            cx,
        );
        assert!(app.ws.selected_object.is_none());
        assert!(app.parked[&there].selected_object.is_none());

        // Dropped since the answer.
        app.open_chat_link(Some(&there), link, window, cx);
        app.handle_event(
            catalog_of(id, vec![object(8, "public", "other")]),
            window,
            cx,
        );
        assert!(app.ws.selected_object.is_none());
        assert!(
            app.messages
                .iter()
                .any(|m| m.contains("public.orders no longer exists in there"))
        );
    });
    assert_eq!(cx.opened_url(), None);
}

#[gpui_kit::test]
fn a_chat_keeps_where_its_links_go(cx: &mut TestAppContext) {
    use super::ai_chat::ChatItem;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        let there = key("there", None);
        app.show_workspace(there.clone(), window, cx);
        app.ws.conn = ConnState::Connecting;
        app.ws.schema_index.borrow_mut().objects = vec![object(7, "public", "orders")];
        app.ai.items = vec![
            ChatItem::User {
                text: "which table?".into(),
                refs: vec![],
                conn: Some(there.clone()),
            },
            ChatItem::Assistant {
                text: "`orders`".into(),
                streaming: false,
                meta: None,
                candidate_index: None,
                conn: Some(there.clone()),
                links: Vec::new(),
                actions: Vec::new(),
            },
        ];
        app.save_chat();
        let id = app.ai.chat_id.clone();
        app.show_workspace(key("here", None), window, cx);
        app.ai.links.borrow_mut().clear();
        app.load_chat(&id, cx);
        let ChatItem::Assistant { conn, links, .. } = &app.ai.items[1] else {
            panic!("{:#?}", app.ai.items);
        };
        assert_eq!(conn.as_ref(), Some(&there));
        assert_eq!(
            links[..],
            [("`orders`".into(), "nexql://object/7/public/orders".into())]
        );
    });
}

#[gpui_kit::test]
fn events_reach_their_own_workspace_and_stale_ones_are_dropped(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let schema_failed = |workspace, why: &str| UiEvent::Catalog {
        workspace,
        result: Err(why.into()),
    };

    app.update_in(&mut cx, |app, window, cx| {
        let other = WorkspaceKey {
            profile: Some("other".into()),
            database: None,
        };
        let mut parked = app.new_workspace(&other, window, cx);
        let parked_id = parked.id;
        parked.catalog_loading = true;
        app.parked.insert(parked.key(), parked);
        let active_id = app.ws.id;
        app.ws.catalog_loading = true;

        app.handle_event(schema_failed(parked_id, "from the parked one"), window, cx);
        assert!(app.ws.catalog_loading, "the active workspace is untouched");
        assert_eq!(app.ws.id, active_id, "and stays the active one");
        assert!(app.parked.values().all(|ws| !ws.catalog_loading));

        // Replacing the connection makes its pending work stale.
        app.disconnect(cx);
        app.ws.catalog_loading = true;
        let messages = app.messages.len();
        app.handle_event(schema_failed(active_id, "stale"), window, cx);
        assert!(app.ws.catalog_loading);
        assert_eq!(app.messages.len(), messages);

        // A tool that outlives its connection still reports its end.
        app.ws.dba.tool_running = true;
        app.ws.tool_id = Some(active_id);
        app.handle_event(
            UiEvent::ToolFinished {
                workspace: active_id,
                done: super::notify::Finished {
                    job: super::notify::Job::Backup,
                    connection: "a".into(),
                    ok: true,
                    took: Duration::ZERO,
                },
            },
            window,
            cx,
        );
        assert!(!app.ws.dba.tool_running);

        // One whose workspace is gone never ends another one's.
        app.ws.dba.tool_running = true;
        let gone = app.new_workspace_id();
        app.handle_event(
            UiEvent::ToolFinished {
                workspace: gone,
                done: super::notify::Finished {
                    job: super::notify::Job::Backup,
                    connection: "a".into(),
                    ok: true,
                    took: Duration::ZERO,
                },
            },
            window,
            cx,
        );
        assert!(app.ws.dba.tool_running);
    });
}

fn key(profile: &str, database: Option<&str>) -> WorkspaceKey {
    WorkspaceKey {
        profile: Some(profile.into()),
        database: database.map(str::to_string),
    }
}

#[gpui_kit::test]
fn files_belong_to_a_database_not_to_a_connection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = |db: &str| {
        format!(
            "default_profile = \"Falcon DB\"\n\n[profiles.\"Falcon DB\"]\nhost = \"127.0.0.1\"\nport = 1\ndbname = \"{db}\"\n"
        )
    };
    let (app, mut cx) = open_app(cx, dir.path(), &config("main"), false, store());
    app.update_in(&mut cx, |app, window, cx| {
        // The connection's own database is named like any other.
        assert_eq!(app.target_name(&key("Falcon DB", None)), "Falcon DB/main");
        assert_eq!(
            app.target_name(&key("Falcon DB", Some("dev"))),
            "Falcon DB/dev"
        );
        app.open_tab(None, "SELECT 1".into(), window, cx);
        app.tabs[app.active_tab].conn = Some(key("Falcon DB", None));
        app.open_tab(None, "SELECT 2".into(), window, cx);
        app.tabs[app.active_tab].conn = Some(key("Falcon DB", Some("dev")));

        // Pointing the connection at another database moves no file.
        std::fs::write(&app.env.config_path, config("dev")).unwrap();
        app.reload_profiles();
        let on: Vec<String> = app
            .tabs
            .iter()
            .filter(|t| t.sql.starts_with("SELECT ") && t.sql.len() == 8)
            .map(|t| app.target_name(t.conn.as_ref().unwrap()))
            .collect();
        assert_eq!(on, ["Falcon DB/main", "Falcon DB/dev"]);
        assert_eq!(app.tabs[app.active_tab].conn, Some(key("Falcon DB", None)));
    });
}

fn wait_live(cx: &mut VisualTestContext, app: &App) {
    wait_until(cx, app, "connection", |app, _| {
        app.live().is_some() && !app.ws.catalog_loading
    });
}

/// A link reopens a closed connection, scrolls to its row and notices a
/// drop made behind the window's back.
#[gpui_kit::test]
fn a_link_reopens_its_connection_and_reveals_the_row(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = format!(
        "default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n\n\
         [profiles.again]\nurl = \"{url}\"\n"
    );
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    // The table is dropped on `again`, which `store` leaves asking.
    app.update(&mut cx, |app, _| {
        use crate::connection_marks::{Mark, set};
        set(&app.env.state_store, Mark::LockForecastQuiet, "again").unwrap();
    });
    wait_live(&mut cx, &app);
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    run_and_wait(&mut cx, &app, "DROP SCHEMA IF EXISTS ui_links CASCADE");
    run_and_wait(&mut cx, &app, "CREATE SCHEMA ui_links");
    run_and_wait(
        &mut cx,
        &app,
        "DO $$ BEGIN FOR i IN 100..159 LOOP \
         EXECUTE format('CREATE TABLE ui_links.t%s (id int)', i); END LOOP; END $$",
    );
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));
    let again = key("again", None);
    let link = |cx: &mut VisualTestContext, name: &str| {
        // The oid is not known here; the name alone finds the only one.
        let url = format!("nexql://object/0/ui_links/{name}");
        let again = again.clone();
        app.update_in(cx, |app, window, cx| {
            app.open_chat_link(Some(&again), &url, window, cx)
        });
    };
    let selected = |app: &NexqlDesktopApp| {
        app.ws
            .selected_object
            .as_ref()
            .map(|o| format!("{}.{}", o.schema, o.name))
    };

    // `again` is closed: the link opens it and waits for its schema.
    link(&mut cx, "t159");
    wait_until(&mut cx, &app, "the revealed table", |app, _| {
        app.ws.key() == again && selected(app).as_deref() == Some("ui_links.t159")
    });
    for _ in 0..3 {
        draw(&mut cx);
        cx.run_until_parked();
    }
    app.read_with(&cx, |app, _| {
        assert_eq!(app.reveal_row.get(), None, "the row was drawn");
        assert!(app.sidebar_scroll.offset().y < gpui_kit::px(0.), "scrolled");
    });

    // Dropped after the schema was read.
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    wait_live(&mut cx, &app);
    run_and_wait(&mut cx, &app, "DROP TABLE ui_links.t100");
    link(&mut cx, "t100");
    wait_until(&mut cx, &app, "the drop to be noticed", |app, _| {
        app.messages
            .iter()
            .any(|m| m.contains("ui_links.t100 no longer exists"))
    });
    // The schema reloads after the DDL, so the earlier selection may stay;
    // the dropped table must not be the selected object.
    app.read_with(&cx, |app, _| {
        assert!(
            app.ws
                .selected_object
                .as_ref()
                .is_none_or(|o| o.name != "t100")
        );
    });
    run_and_wait(&mut cx, &app, "DROP SCHEMA ui_links CASCADE");
}

/// Two databases of one server stay open side by side.
#[gpui_kit::test]
fn switching_connections_keeps_each_one_as_it_was(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    const OTHER: &str = "ui_ws_other";
    let dir = tempfile::tempdir().unwrap();
    let config = format!("default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n");
    let state = store();
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, Arc::clone(&state));
    wait_live(&mut cx, &app);
    let home = app.read_with(&cx, |app, _| app.database_name());
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    run_and_wait(&mut cx, &app, &format!("DROP DATABASE IF EXISTS {OTHER}"));
    run_and_wait(&mut cx, &app, &format!("CREATE DATABASE {OTHER}"));
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));
    run_and_wait(&mut cx, &app, "SELECT 'home' AS place");
    // Typed text reaches the tab; a value set by a test does not.
    app.update(&mut cx, |app, _| {
        app.tabs[0].sql = "SELECT 'home' AS place".into();
    });
    let first = key("local", None);
    let second = key("local", Some(OTHER));

    // Another database opens beside this one, with a tab of its own.
    app.update_in(&mut cx, |app, window, cx| {
        app.switch_database(OTHER, window, cx);
        assert_eq!(app.ws.key(), second);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.tabs[0].conn, Some(first.clone()));
        assert_eq!(app.tabs[app.active_tab].conn, Some(second.clone()));
        assert_eq!(app.editor.read(cx).value(), "");
        assert!(app.ws.pane.table.read(cx).delegate().results().is_empty());
        assert!(app.parked[&first].connecting_or_live());
    });
    wait_live(&mut cx, &app);
    run_and_wait(&mut cx, &app, "SELECT current_database()");
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some(OTHER));

    // Choosing a tab brings its connection, at once and as it was left.
    app.update_in(&mut cx, |app, window, cx| {
        app.select_tab(0, window, cx);
        assert_eq!(app.ws.key(), first);
        assert!(app.live().is_some(), "no reconnect");
        assert_eq!(app.database_name(), home);
        assert_eq!(app.editor.read(cx).value(), "SELECT 'home' AS place");
        assert_eq!(app.ws.access_mode, AccessMode::Write);
    });
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("home"));
    draw(&mut cx);

    // A tab never runs on a connection that is not its own.
    app.update(&mut cx, |app, cx| {
        app.active_tab = 1;
        app.run_active_sql(cx);
        assert!(app.ws.running.is_none());
        app.explain_active_sql(false, cx);
        assert!(app.ws.running.is_none());
        assert!(app.messages.iter().any(|m| m.contains("runs on local/")));
        app.active_tab = 0;
    });

    // A query left running finishes into its own results.
    set_sql(&mut cx, &app, "SELECT 'late' AS place FROM pg_sleep(0.5)");
    app.update_in(&mut cx, |app, window, cx| {
        app.run_active_sql(cx);
        app.select_tab(1, window, cx);
        assert!(app.ws.running.is_none());
        assert!(app.parked[&first].running.is_some());
    });
    wait_until(&mut cx, &app, "the parked query", |app, _| {
        app.parked[&first].running.is_none()
    });
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some(OTHER), "untouched");
    app.update_in(&mut cx, |app, window, cx| app.select_tab(0, window, cx));
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("late"));

    // What READ mode refuses in the background is offered on return.
    app.update(&mut cx, |app, cx| app.set_access_mode(AccessMode::Read, cx));
    set_sql(&mut cx, &app, "CREATE TABLE ui_ws_blocked (id int)");
    app.update_in(&mut cx, |app, window, cx| {
        app.run_active_sql(cx);
        app.select_tab(1, window, cx);
        app.active_result_tab = ResultTab::Results;
    });
    wait_until(&mut cx, &app, "the refusal", |app, _| {
        app.parked[&first].running.is_none()
    });
    app.update_in(&mut cx, |app, window, cx| {
        assert!(app.toasts.is_empty());
        assert_eq!(app.active_result_tab, ResultTab::Results);
        assert!(app.ws.blocked_run.is_none());
        app.select_tab(0, window, cx);
        assert_eq!(app.ws.access_mode, AccessMode::Read);
        assert!(app.ws.blocked_run.is_some());
        assert_eq!(app.toasts.len(), 1);
        app.select_tab(1, window, cx);
        assert!(app.toasts.is_empty(), "its buttons stay with it");
    });

    // The assistant cannot act on a connection it did not mean.
    app.update_in(&mut cx, |app, window, cx| {
        app.select_tab(0, window, cx);
        app.agent_target.replace(Some(first.clone()));
        app.select_tab(1, window, cx);
    });
    let answer = app.update_in(&mut cx, |app, window, cx| {
        ask_app(
            app,
            window,
            cx,
            "run_sql",
            serde_json::json!({"sql": "SELECT 1"}),
        )
    });
    assert!(answer.is_error, "{answer:?}");
    app.read_with(&cx, |app, _| assert!(app.ws.running.is_none()));

    // The notebook runs on its own connection, and follows only by choice.
    app.update_in(&mut cx, |app, window, cx| {
        app.select_tab(0, window, cx);
        app.new_notebook(window, cx);
        app.notebook.update_cell_value(1, "SELECT 1".into());
        app.switch_database(OTHER, window, cx);
        assert_eq!(app.active_rail, RailSection::Sql, "it steps aside");
        app.run_notebook_cell(1, cx);
        assert!(app.ws.running.is_none());
        app.active_rail = RailSection::Notebooks;
        app.on_rail_changed(window, cx);
        assert_eq!(app.ws.key(), first);
        app.move_to_connection(true, second.clone(), window, cx);
        assert_eq!(app.ws.key(), second);
        app.run_notebook_cell(1, cx);
        assert!(app.ws.running.is_some());
    });
    wait_until(&mut cx, &app, "the cell", |app, _| app.ws.running.is_none());

    // The bindings come back after a restart, and never enter the SQL.
    app.update(&mut cx, |app, _| {
        app.save_workspace_now();
        let saved = super::persist::restore(&app.env.state_store).unwrap();
        let tabs = super::persist::tabs_from(Some(&saved));
        assert_eq!(tabs[0].conn, Some(first.clone()));
        assert_eq!(tabs[1].conn, Some(second.clone()));
        assert_eq!(saved.notebook_conn, Some(second.clone()));
        assert!(
            !app.notebook
                .to_pgsql_string_sanitized()
                .unwrap()
                .contains(OTHER)
        );
    });

    // Quitting cancels what runs anywhere.
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.select_tab(0, window, cx);
        app.editor.update(cx, |editor, cx| {
            editor.set_value("SELECT pg_sleep(30)", window, cx)
        });
        app.run_active_sql(cx);
        app.select_tab(1, window, cx);
    });
    std::thread::sleep(Duration::from_millis(200));
    app.update(&mut cx, |app, _| app.cancel_all_running());
    wait_until(&mut cx, &app, "the cancel", |app, _| {
        app.parked[&first].running.is_none()
    });

    // Idle ones close after the setting; a tab opens them again.
    app.update_in(&mut cx, |app, window, cx| {
        app.close_idle_connections(Instant::now(), cx);
        assert_eq!(app.parked.len(), 1);
        let later = Instant::now() + Duration::from_secs(31 * 60);
        app.close_idle_connections(later, cx);
        assert!(app.parked.is_empty());
        app.select_tab(0, window, cx);
        assert_eq!(app.ws.key(), first);
        assert!(app.ws.connecting_or_live());
    });
    wait_live(&mut cx, &app);

    // Disconnect closes every database of the profile.
    app.update_in(&mut cx, |app, window, cx| {
        app.switch_database(OTHER, window, cx);
        app.disconnect(cx);
        assert!(app.parked.is_empty());
        assert!(app.live().is_none());
        app.connect_profile("local", window, cx);
    });
    wait_live(&mut cx, &app);
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    // Server connections take a moment to end.
    std::thread::sleep(Duration::from_millis(500));
    run_and_wait(
        &mut cx,
        &app,
        &format!("DROP DATABASE IF EXISTS {OTHER} WITH (FORCE)"),
    );
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));
}

#[gpui_kit::test]
fn closing_never_drops_unsaved_work(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());

    app.update_in(&mut cx, |app, window, cx| {
        let here = key("other", None);
        let behind = key("other", Some("behind"));
        app.ws.profile = here.profile.clone();
        let mut parked = app.new_workspace(&behind, window, cx);
        parked
            .pane
            .staging
            .stage_cell(0, 0, &Some("a".into()), Some("b".into()));
        app.parked.insert(parked.key(), parked);

        app.close_connection(behind.clone(), window, cx);
        assert!(app.parked.contains_key(&behind), "the close button");
        app.disconnect(cx);
        assert!(app.parked.contains_key(&behind), "disconnect");
        app.delete_connection_profile("other", cx);
        assert!(app.parked.contains_key(&behind), "deleting the profile");
        assert_eq!(app.ws.profile, here.profile);
        assert!(app.messages.iter().any(|m| m.contains("staged edits")));

        // The same for the one on screen.
        app.show_workspace(behind.clone(), window, cx);
        app.close_connection(behind.clone(), window, cx);
        assert_eq!(app.ws.key(), behind);
        assert!(app.ws.unsaved().is_some());

        // A backup or restore is stopped only by waiting for it.
        app.in_pane(super::result_pane::PaneKey::Shared, |app| {
            app.ws.pane.staging.clear();
        });
        app.ws.dba.tool_running = true;
        app.close_connection(behind.clone(), window, cx);
        assert_eq!(app.ws.key(), behind);
        app.ws.dba.tool_running = false;
        let before = app.ws.id;
        app.close_connection(behind.clone(), window, cx);
        assert_ne!(app.ws.id, before, "with nothing held, it closes");
    });
}

#[gpui_kit::test]
fn an_approval_stays_with_the_connection_it_was_asked_on(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());

    app.update_in(&mut cx, |app, _, cx| {
        app.ws.profile = Some("here".into());
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        let asked_on = Some(key("there", None));
        app.ai.approvals.insert("call".into(), (reply, asked_on));

        app.answer_tool("call", Decision::Allow, cx);
        app.answer_tool("call", Decision::AllowSession, cx);
        assert!(answer.try_recv().is_err(), "not allowed from elsewhere");
        app.answer_tool("call", Decision::Deny, cx);
        assert_eq!(answer.try_recv(), Ok(Decision::Deny));
    });
}

#[gpui_kit::test]
fn leaving_agent_mode_declines_what_the_bot_waits_to_change(cx: &mut TestAppContext) {
    use super::control::ControlClient;
    use nexql_ai::agent::{AgentMode, ReadOnlyLock};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());

    let mut answer = app.update(&mut cx, |app, cx| {
        app.set_ai_mode(AgentMode::Agent, cx);
        let (reply, answer) = tokio::sync::oneshot::channel();
        app.ai.approvals.insert("call".into(), (reply, None));
        answer
    });
    assert!(answer.try_recv().is_err(), "still waiting in Agent mode");
    app.update(&mut cx, |app, cx| app.set_ai_mode(AgentMode::Plan, cx));
    assert_eq!(answer.try_recv(), Ok(Decision::Deny));

    // The same for a card an agent CLI put up, and for what it asks next.
    let lock = ReadOnlyLock::for_mode(AgentMode::Agent);
    let client = Arc::new(ControlClient::new("cli", || true).locked_by(lock.clone()));
    let sql = || serde_json::json!({"sql": "delete from t"});
    let mut card = ask_outside(&mut cx, &app, &client, "run_sql", sql());
    app.read_with(&cx, |app, _| assert!(app.control_ask.is_some()));
    lock.engage();
    app.update_in(&mut cx, |app, window, cx| {
        app.answer_control(true, window, cx);
        assert!(app.control_ask.is_none());
    });
    assert!(card.try_recv().unwrap().is_error);
    let mut next = ask_outside(&mut cx, &app, &client, "run_sql", sql());
    assert!(next.try_recv().unwrap().is_error);
}

#[gpui_kit::test]
fn background_work_is_not_lost_to_the_connection_on_screen(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = format!(
        "default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n\n[profiles.second]\nurl = \"{url}\"\n"
    );
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    wait_live(&mut cx, &app);
    let first = key("local", None);
    let second = key("second", None);

    // A notebook cell that fails after the notebook moved away says nothing
    // about the connection it moved to.
    app.update_in(&mut cx, |app, window, cx| {
        app.new_notebook(window, cx);
        app.notebook
            .update_cell_value(1, "SELECT 1/0 FROM pg_sleep(0.3)".into());
        app.run_notebook_cell(1, cx);
        assert!(app.ws.running.is_some());
        app.move_to_connection(true, second.clone(), window, cx);
        app.panel_open = false;
    });
    let later = Instant::now();
    wait_until(&mut cx, &app, "the failing cell", |app, _| {
        app.parked[&first].running.is_none()
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.notebook.cells[1].status, CellRunStatus::Idle);
        assert!(!app.panel_open);
        assert!(
            app.parked[&first].last_used >= later,
            "what just finished is not idle"
        );
    });
    wait_live(&mut cx, &app);

    // An open transaction is neither closed when idle nor by hand.
    app.update_in(&mut cx, |app, window, cx| {
        app.select_tab(0, window, cx);
        app.open_connection(first.clone(), window, cx);
        app.set_access_mode(AccessMode::Write, cx);
    });
    run_and_wait(&mut cx, &app, "BEGIN");
    app.update_in(&mut cx, |app, window, cx| {
        app.open_connection(second.clone(), window, cx);
        app.close_idle_connections(Instant::now() + Duration::from_secs(3600), cx);
        assert!(app.parked.contains_key(&first), "idle close");
        app.close_connection(first.clone(), window, cx);
        assert!(app.parked.contains_key(&first), "close");
        app.open_connection(first.clone(), window, cx);
    });
    run_and_wait(&mut cx, &app, "ROLLBACK");
    app.update_in(&mut cx, |app, window, cx| {
        app.close_connection(first.clone(), window, cx);
        assert_eq!(app.ws.key(), second);
    });
}

#[gpui_kit::test]
fn quitting_asks_before_losing_unfinished_work(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());

    app.update_in(&mut cx, |app, window, cx| {
        use super::quit_guard::QuitKind;
        assert!(app.may_quit(QuitKind::CloseWindow, cx));

        // Work on a connection that is not on screen counts too.
        let behind = key("other", Some("behind"));
        let mut parked = app.new_workspace(&behind, window, cx);
        parked
            .pane
            .staging
            .stage_cell(0, 0, &Some("a".into()), Some("b".into()));
        app.parked.insert(parked.key(), parked);

        assert!(!app.may_quit(QuitKind::CloseWindow, cx));
        assert_eq!(app.quit_prompt, Some(QuitKind::CloseWindow));
        app.keep_working(cx);
        assert_eq!(app.quit_prompt, None);
        assert!(app.parked.contains_key(&behind));
    });
}

#[gpui_kit::test]
fn zoom_keys_apply_at_once_and_are_remembered(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    draw(&mut cx);
    let rem = |cx: &mut VisualTestContext| cx.update(|window, _| f32::from(window.rem_size()));
    assert_eq!(rem(&mut cx), 14.);
    cx.simulate_keystrokes(&on_platform("ctrl-="));
    draw(&mut cx);
    assert_eq!(app.read_with(&cx, |app, _| app.env.settings.zoom), 110);
    assert!((rem(&mut cx) - 15.4).abs() < 0.01);
    assert_eq!(crate::kit::zpx(10.), gpui_kit::px(11.));
    let path = dir.path().join("config").join("settings.json");
    assert_eq!(Settings::load(&path).0.zoom, 110);
    cx.simulate_keystrokes(&on_platform("ctrl--"));
    cx.simulate_keystrokes(&on_platform("ctrl--"));
    assert_eq!(app.read_with(&cx, |app, _| app.env.settings.zoom), 90);
    cx.simulate_keystrokes(&on_platform("ctrl-0"));
    draw(&mut cx);
    assert_eq!(app.read_with(&cx, |app, _| app.env.settings.zoom), 100);
    assert_eq!(rem(&mut cx), 14.);
}

#[gpui_kit::test]
fn fonts_and_editor_settings_apply_from_the_settings_page(cx: &mut TestAppContext) {
    use gpui_kit::component::Theme;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let mono = cx.update(|_, cx| Theme::global(cx).mono_font_family.clone());
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Settings;
        app.settings_page = super::settings_view::SettingsPage::Appearance;
        cx.notify();
    });
    draw(&mut cx);
    let click = |cx: &mut VisualTestContext, id: &'static str| {
        draw(cx);
        let at = cx.debug_bounds(id).expect(id).center();
        cx.simulate_click(at, Default::default());
        draw(cx);
    };
    click(&mut cx, "editor-size-up");
    click(&mut cx, "ui-size-up");
    let (size, saved) = cx.update(|_, cx| {
        (
            f32::from(Theme::global(cx).mono_font_size),
            f32::from(Theme::global(cx).font_size),
        )
    });
    assert_eq!(size, 14.);
    assert!((saved - 14. * 14. / 13.).abs() < 0.01, "{saved}");

    // A font that is not installed falls back to the theme's.
    app.update_in(&mut cx, |app, _, cx| {
        app.env.settings.editor_font = "No Such Font".into();
        app.apply_fonts(cx);
    });
    cx.update(|_, cx| assert_eq!(Theme::global(cx).mono_font_family, mono));

    // A theme change brings its own sizes; ours stay.
    app.update(&mut cx, |app, cx| {
        app.switch_theme("nexql-sentinel-prod", cx)
    });
    cx.update(|_, cx| assert_eq!(f32::from(Theme::global(cx).mono_font_size), 14.));

    app.update(&mut cx, |app, cx| {
        app.settings_page = super::settings_view::SettingsPage::Editor;
        cx.notify();
    });
    // The larger text, and one row more on macOS, must not push the last
    // button off the screen.
    cx.simulate_resize(gpui_kit::size(gpui_kit::px(1300.), gpui_kit::px(1800.)));
    click(&mut cx, "indent-width-up");
    assert_eq!(
        app.read_with(&cx, |app, _| app.env.settings.indent_width),
        3
    );
    click(&mut cx, "reset-editor");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.indent_width, 2);
        // Resetting the editor leaves the fonts alone.
        assert_eq!(app.env.settings.editor_font_size, 14.);
    });
}

#[gpui_kit::test]
fn format_sql_lays_out_the_selection_or_the_tab_and_on_save(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let editor_text =
        |cx: &VisualTestContext, app: &App| app.read_with(cx, |a, cx| a.editor.read(cx).value());
    app.update_in(&mut cx, |app, window, cx| {
        app.open_tab(None, String::new(), window, cx);
        app.editor.update(cx, |editor, cx| {
            editor.set_value("select 1;\nselect a from t", window, cx);
            editor.focus(window, cx);
            editor.set_selected_range(10..25, cx);
        });
    });
    draw(&mut cx);
    cx.simulate_keystrokes(&on_platform("ctrl-shift-f"));
    draw(&mut cx);
    assert_eq!(editor_text(&cx, &app), "select 1;\nSELECT a\nFROM t");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.tabs[app.active_tab].sql, "select 1;\nSELECT a\nFROM t");
    });

    // Nothing selected: the whole tab. Saving formats only when asked to.
    app.update_in(&mut cx, |app, window, cx| {
        app.editor
            .update(cx, |editor, cx| editor.set_selected_range(0..0, cx));
        app.run_command("save_query", window, cx);
    });
    assert_eq!(editor_text(&cx, &app), "select 1;\nSELECT a\nFROM t");
    app.update_in(&mut cx, |app, window, cx| {
        app.env.settings.format_on_save = true;
        app.run_command("save_query", window, cx);
    });
    let formatted = "SELECT 1;\n\nSELECT a\nFROM t";
    assert_eq!(editor_text(&cx, &app), formatted);
    app.read_with(&cx, |app, _| {
        assert!(app.saved_queries.iter().any(|q| q.sql_text == formatted));
    });
}

#[gpui_kit::test]
fn formatting_a_notebook_keeps_its_notes_and_still_round_trips(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let path = dir.path().join("n.pgsql");
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Notebooks;
        app.notebook.cells = vec![
            crate::notebook::NotebookCellRuntime::new(nexql_hub::PgsqlCell::markdown(
                "keep   this",
            )),
            crate::notebook::NotebookCellRuntime::new(nexql_hub::PgsqlCell::sql(
                "select a from t -- why",
            )),
        ];
        app.notebook.path = Some(path.clone());
        app.env.settings.format_on_save = true;
        app.save_notebook(window, cx);
    });
    let reopened = crate::notebook::NotebookDocument::open(&path).unwrap();
    assert_eq!(reopened.cells[0].cell.value, "keep   this");
    assert_eq!(reopened.cells[1].cell.value, "SELECT a\nFROM t -- why");
}

// ----- More than one window ---------------------------------------------------

/// Runs the New window command and returns the window it opened.
fn open_second(cx: &mut VisualTestContext, app: &App) -> (App, VisualTestContext) {
    app.update_in(cx, |app, window, cx| {
        app.run_command("new_window", window, cx)
    });
    cx.run_until_parked();
    let seq = app.read_with(cx, |app, _| app.seq);
    let (handle, other) = cx
        .update(|_, cx| super::windows::others(seq, cx))
        .pop()
        .expect("a second window");
    let cx = VisualTestContext::from_window(handle, cx);
    (other, cx)
}

/// What the compositor's close does: ask, then take the window away.
fn close_from_outside(cx: &mut VisualTestContext) -> bool {
    let closed = cx.simulate_close();
    if closed {
        cx.update(|window, _| window.remove_window());
    }
    cx.run_until_parked();
    closed
}

fn saved_titles(store: &StateStore) -> Vec<String> {
    let mut titles: Vec<String> = store
        .list_saved_queries()
        .unwrap()
        .into_iter()
        .map(|q| q.title)
        .collect();
    titles.sort();
    titles
}

/// Editor text as typing leaves it: in the tab too.
fn write_tab(cx: &mut VisualTestContext, app: &App, sql: &str) {
    set_sql(cx, app, sql);
    app.update(cx, |app, _| app.tabs[app.active_tab].sql = sql.into());
}

const TWO_PROFILES: &str = "default_profile = \"a\"\n\n[profiles.a]\nurl = \"postgres://u@127.0.0.1:1/x\"\n\n[profiles.b]\nurl = \"postgres://u@127.0.0.1:1/y\"\n";

fn stage_an_edit(cx: &mut VisualTestContext, app: &App) {
    app.update(cx, |app, _| {
        app.ws
            .pane
            .staging
            .stage_cell(0, 0, &Some("a".into()), Some("b".into()));
    });
}

#[gpui_kit::test]
fn a_new_window_has_its_own_tabs_and_never_overwrites_the_saved_ones(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let state = store();
    let (first, mut cx1) = open_app(cx, dir.path(), TWO_PROFILES, true, Arc::clone(&state));
    write_tab(&mut cx1, &first, "SELECT 'first'");
    first.update(&mut cx1, |app, _| app.save_workspace_now());

    let (second, mut cx2) = open_second(&mut cx1, &first);
    draw(&mut cx2);
    second.read_with(&cx2, |app, _| {
        assert!(!app.primary);
        assert_eq!(app.ws.profile.as_deref(), Some("a"));
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].sql, "");
    });
    first.read_with(&cx1, |app, _| assert_eq!(app.tabs[0].sql, "SELECT 'first'"));

    write_tab(&mut cx2, &second, "SELECT 'second'");
    second.update(&mut cx2, |app, _| {
        app.sidebar_w = 500.;
        app.note_ui_changes();
        app.save_workspace_now();
    });
    let saved = state
        .load_workspace("default")
        .unwrap()
        .unwrap()
        .layout_json;
    assert!(saved.contains("'first'") && !saved.contains("'second'"));

    // Closing it keeps what was only in it, once.
    second.update_in(&mut cx2, |app, window, cx| {
        app.open_tab(
            Some("same.sql".into()),
            "SELECT 'second'".into(),
            window,
            cx,
        );
        app.open_tab(Some("blank.sql".into()), "  ".into(), window, cx);
        app.new_notebook(window, cx);
        app.notebook.update_cell_value(1, "SELECT 'cell'".into());
    });
    assert!(close_from_outside(&mut cx2));
    let titles = saved_titles(&state);
    assert_eq!(titles.len(), 2, "{titles:?}");
    assert!(titles.iter().all(|t| t.ends_with("(closed window)")));
    let weak = second.downgrade();
    drop(second);
    cx1.run_until_parked();
    assert!(weak.upgrade().is_none(), "a closed window is released");
    first.read_with(&cx1, |app, cx| {
        assert_eq!(app.saved_queries.len(), 2);
        assert!(super::windows::others(app.seq, cx).is_empty());
    });

    // The first window's tabs are what comes back.
    assert!(close_from_outside(&mut cx1));
    let (again, cx3) = open_app(cx, dir.path(), TWO_PROFILES, true, state);
    again.read_with(&cx3, |app, _| assert_eq!(app.tabs[0].sql, "SELECT 'first'"));
}

#[gpui_kit::test]
fn what_is_shared_changes_in_every_window(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let state = store();
    let (first, mut cx1) = open_app(cx, dir.path(), TWO_PROFILES, true, Arc::clone(&state));
    let (second, mut cx2) = open_second(&mut cx1, &first);

    // Settings, theme and zoom, both ways.
    second.update_in(&mut cx2, |app, window, cx| {
        app.switch_theme("nexql-sentinel-prod", cx);
        app.zoom_app(Some(true), window, cx);
    });
    cx2.run_until_parked();
    first.read_with(&cx1, |app, _| {
        assert_eq!(app.env.settings.theme, "nexql-sentinel-prod");
        assert_eq!(app.env.settings.zoom, 110);
    });
    let theme = second.read_with(&cx2, |app, _| app.palette.bg0);
    assert_eq!(first.read_with(&cx1, |app, _| app.palette.bg0), theme);
    first.update(&mut cx1, |app, cx| app.toggle_autocomplete(cx));
    cx1.run_until_parked();
    second.read_with(&cx2, |app, _| {
        assert!(!app.env.settings.autocomplete);
        assert_eq!(app.env.settings.zoom, 110, "nothing was put back");
    });
    let on_disk = Settings::load(&dir.path().join("config").join("settings.json")).0;
    assert!(!on_disk.autocomplete && on_disk.zoom == 110);
    crate::kit::set_scale(1., 1.);

    // Keymap.
    first.update(&mut cx1, |app, cx| app.set_shortcut("new_tab", "f9", cx));
    cx1.run_until_parked();
    second.read_with(&cx2, |app, _| assert_eq!(app.keymap["new_tab"], "f9"));
    let tabs = second.read_with(&cx2, |app, _| app.tabs.len());
    cx2.update(|window, cx| {
        second.update(cx, |app, cx| {
            app.editor.update(cx, |editor, cx| editor.focus(window, cx));
        })
    });
    draw(&mut cx2);
    cx2.simulate_keystrokes("f9");
    assert_eq!(second.read_with(&cx2, |app, _| app.tabs.len()), tabs + 1);
    assert_eq!(first.read_with(&cx1, |app, _| app.tabs.len()), 1);

    // Saved queries and history.
    write_tab(&mut cx1, &first, "SELECT 'keep'");
    first.update(&mut cx1, |app, cx| app.save_active_query(cx));
    cx1.run_until_parked();
    second.read_with(&cx2, |app, _| assert_eq!(app.saved_queries.len(), 1));

    // Saved connections.
    second.update(&mut cx2, |app, cx| {
        assert!(app.delete_connection_profile("b", cx));
    });
    cx2.run_until_parked();
    first.read_with(&cx1, |app, _| assert_eq!(app.profile_names, ["a"]));

    // The updater: one card everywhere, dismissed everywhere.
    second.update(&mut cx2, |app, cx| {
        let info = crate::updater::UpdateInfo {
            version: "9.9.9".into(),
            page_url: "https://example.invalid/releases".into(),
            asset: None,
            notes: String::new(),
            signed_list: None,
            sums_url: None,
            channel: UpdateChannel::Stable,
        };
        app.on_update_event(
            super::update_ui::UpdateEvent::Checked {
                manual: false,
                result: Ok(Some(info)),
            },
            cx,
        );
    });
    cx2.run_until_parked();
    first.read_with(&cx1, |app, _| {
        assert!(app.update_status_line().contains("9.9.9"));
    });

    // A later check that fails leaves the card up.
    second.update(&mut cx2, |app, cx| {
        app.on_update_event(
            super::update_ui::UpdateEvent::Checked {
                manual: false,
                result: Err("offline".into()),
            },
            cx,
        );
        assert!(app.update_status_line().contains("9.9.9"));
    });

    // A chat cannot be written from two windows.
    let chat = first.read_with(&cx1, |app, _| app.ai.chat_id.clone());
    second.update(&mut cx2, |app, cx| {
        assert!(app.chat_open_elsewhere(&chat, cx));
        assert!(!app.chat_open_elsewhere("some-other", cx));
    });
}

#[gpui_kit::test]
fn a_connection_changed_elsewhere_keeps_work_but_not_more_access(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (first, mut cx1) = open_app(cx, dir.path(), TWO_PROFILES, true, store());
    let (second, mut cx2) = open_second(&mut cx1, &first);
    second.update(&mut cx2, |app, _| {
        app.ws.access_ceiling = AccessMode::Admin;
        app.ws.access_mode = AccessMode::Admin;
    });
    stage_an_edit(&mut cx2, &second);
    std::fs::write(
        dir.path().join("config").join("config.toml"),
        TWO_PROFILES.replace("/x\"", "/x\"\naccess_mode = \"read\""),
    )
    .unwrap();
    first.update(&mut cx1, |app, _| {
        app.publish(super::windows::Change::Profiles(Some("a".into())));
    });
    cx1.run_until_parked();
    second.read_with(&cx2, |app, _| {
        assert_eq!(app.ws.access_mode, AccessMode::Read);
        assert_eq!(app.ws.profile.as_deref(), Some("a"));
        assert!(!app.ws.pane.staging.is_empty());
    });
}

#[gpui_kit::test]
fn a_connection_changed_elsewhere_does_not_cancel_a_parked_run(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (first, mut cx1) = open_app(cx, dir.path(), TWO_PROFILES, true, store());
    let (second, mut cx2) = open_second(&mut cx1, &first);
    second.update_in(&mut cx2, |app, window, cx| {
        app.show_workspace(key("a", None), window, cx);
        // Between two cells of a Run all: busy, with nothing unsaved.
        app.ws.conn = ConnState::Connecting;
        app.ws.notebook_queue.push_back(uuid::Uuid::new_v4());
        app.show_workspace(key("b", None), window, cx);
        assert!(app.parked.contains_key(&key("a", None)));
    });
    std::fs::write(
        dir.path().join("config").join("config.toml"),
        TWO_PROFILES.replace("/x\"", "/x\"\naccess_mode = \"read\""),
    )
    .unwrap();
    first.update(&mut cx1, |app, _| {
        app.publish(super::windows::Change::Profiles(Some("a".into())));
    });
    cx1.run_until_parked();
    second.read_with(&cx2, |app, _| {
        assert!(app.parked.contains_key(&key("a", None)));
    });
}

#[gpui_kit::test]
fn closing_and_restarting_ask_about_the_right_windows(cx: &mut TestAppContext) {
    use super::quit_guard::QuitKind;
    let dir = tempfile::tempdir().unwrap();
    let (first, mut cx1) = open_app(cx, dir.path(), TWO_PROFILES, true, store());
    let (second, mut cx2) = open_second(&mut cx1, &first);
    stage_an_edit(&mut cx2, &second);

    // Only the window being closed counts.
    first.update(&mut cx1, |app, cx| {
        assert!(app.may_quit(QuitKind::CloseWindow, cx));
        // A restart ends every window.
        assert!(!app.may_quit(QuitKind::RestartForUpdate, cx));
    });
    draw(&mut cx1);
    first.update(&mut cx1, |app, cx| app.keep_working(cx));

    assert!(!close_from_outside(&mut cx2));
    second.read_with(&cx2, |app, _| {
        assert_eq!(app.quit_prompt, Some(QuitKind::CloseWindow));
    });
    draw(&mut cx2);
    first.read_with(&cx1, |app, _| assert_eq!(app.quit_prompt, None));

    // Discarding the work lets it close.
    second.update(&mut cx2, |app, cx| {
        app.keep_working(cx);
        app.discard_staging(cx);
    });
    assert!(close_from_outside(&mut cx2));
    first.read_with(&cx1, |app, cx| {
        assert!(super::windows::others(app.seq, cx).is_empty());
    });
}

/// Another window that shows the app, or did something in it, may close at any
/// time.
#[gpui_kit::test]
fn results_still_arrive_after_another_window_closes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let shared = app.clone();
    let other = cx.add_window(|window, cx| Root::new(shared, window, cx));
    let mut second = VisualTestContext::from_window(other.into(), &cx);
    draw(&mut second);
    second.update(|window, _| window.remove_window());

    app.update(&mut cx, |app, _| {
        let failed = UiEvent::ConnectFailed {
            workspace: app.ws.id,
            error: crate::profiles::ConnectError::Failed("no such host".into()),
        };
        app.events.send(failed).unwrap();
    });
    cx.run_until_parked();
    app.read_with(&cx, |app, _| {
        assert!(matches!(
            &app.ws.conn,
            crate::app::connect::ConnState::Failed(_)
        ));
    });
}

#[gpui_kit::test]
fn keys_pressed_in_one_window_stay_in_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (first, mut cx1) = open_app(cx, dir.path(), "", true, store());
    let (second, mut cx2) = open_second(&mut cx1, &first);
    let before = first.read_with(&cx1, |app, _| app.keymap["new_tab"].clone());
    // The first window is recording a shortcut while the second is typed in.
    first.update_in(&mut cx1, |app, window, cx| {
        app.open_shortcuts(window, cx);
        app.start_recording("new_tab");
    });
    cx2.update(|window, cx| {
        second.update(cx, |app, cx| {
            app.editor.update(cx, |editor, cx| editor.focus(window, cx));
        })
    });
    draw(&mut cx2);
    cx2.simulate_keystrokes("f9 enter");
    cx2.run_until_parked();
    assert_eq!(
        first.read_with(&cx1, |app, _| app.keymap["new_tab"].clone()),
        before
    );
}

/// The server process behind the window's connection.
fn backend(cx: &mut VisualTestContext, app: &App) -> String {
    run_and_wait(cx, app, "SELECT pg_backend_pid()");
    cell(cx, app, 0, 0).expect("a pid")
}

#[gpui_kit::test]
fn two_windows_on_one_server_have_their_own_sessions(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = format!("default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n");
    let (first, mut cx1) = open_app(cx, dir.path(), &config, true, store());
    wait_live(&mut cx1, &first);
    let (second, mut cx2) = open_second(&mut cx1, &first);
    wait_live(&mut cx2, &second);
    let (a, b) = (backend(&mut cx1, &first), backend(&mut cx2, &second));
    assert_ne!(a, b);
    // History is one list.
    cx1.run_until_parked();
    first.read_with(&cx1, |app, _| assert_eq!(app.history_rows.len(), 2));

    // Closing a window cancels what it runs and leaves the other alone.
    set_sql(
        &mut cx2,
        &second,
        "SELECT sum(a) AS closing_window FROM generate_series(1, 100000) a, generate_series(1, 100000) b",
    );
    second.update(&mut cx2, |app, cx| app.run_active_sql(cx));
    let running = "SELECT count(*) FROM pg_stat_activity WHERE state = 'active' AND query LIKE '%closing_window%' AND query NOT LIKE '%count(%'";
    let count = |cx: &mut VisualTestContext| {
        run_and_wait(cx, &first, running);
        cell(cx, &first, 0, 0).unwrap()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&mut cx1) != "1" {
        assert!(Instant::now() < deadline, "never started");
    }
    assert!(close_from_outside(&mut cx2));
    drop(second);
    while count(&mut cx1) != "0" {
        assert!(Instant::now() < deadline, "not cancelled");
    }

    // An open transaction is asked about before its window goes.
    let (third, mut cx3) = open_second(&mut cx1, &first);
    wait_live(&mut cx3, &third);
    third.update(&mut cx3, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    run_and_wait(&mut cx3, &third, "BEGIN");
    assert!(!close_from_outside(&mut cx3));
    third.update(&mut cx3, |app, cx| app.keep_working(cx));
    run_and_wait(&mut cx3, &third, "ROLLBACK");
    assert!(close_from_outside(&mut cx3));
}

// ----- Notifications for long queries ----------------------------------------

/// Titles and bodies of the notifications raised so far. The test platform only
/// records them; nothing reaches the desktop.
fn notices(cx: &mut VisualTestContext) -> Vec<(String, String)> {
    cx.shown_system_notifications()
        .into_iter()
        .map(|n| (n.title.to_string(), n.body.to_string()))
        .collect()
}

fn focus(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
}

fn named(title: &str) -> (String, String) {
    (title.into(), "local · 0 s".into())
}

#[gpui_kit::test]
fn long_work_is_notified_only_while_no_window_has_focus(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_app_identity("test", "test"));
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), TWO_PROFILES, true, store());
    let send = |cx: &mut VisualTestContext, ok: bool, secs: u64| {
        app.update_in(cx, |app, window, cx| {
            let done = super::notify::Finished {
                job: super::notify::Job::Backup,
                connection: "a".into(),
                ok,
                took: Duration::from_secs(secs),
            };
            // A tab that has gone still gets its ending reported.
            let workspace = app.ws.id;
            app.handle_event(UiEvent::ToolFinished { workspace, done }, window, cx);
        });
    };

    focus(&mut cx);
    send(&mut cx, true, 11);
    assert_eq!(notices(&mut cx), []);

    cx.deactivate_window();
    send(&mut cx, true, 10);
    assert_eq!(notices(&mut cx), [], "not longer than the setting");
    send(&mut cx, false, 11);
    assert_eq!(
        notices(&mut cx),
        [("Backup failed".to_string(), "a · 11 s".to_string())]
    );

    app.update(&mut cx, |app, _| {
        app.env.settings.notify_long_queries = false
    });
    send(&mut cx, true, 11);
    assert_eq!(notices(&mut cx).len(), 1);
    app.update(&mut cx, |app, _| {
        app.env.settings.notify_long_queries = true
    });

    // Another NexQL window having focus counts as NexQL having it.
    let (_second, mut cx2) = open_second(&mut cx, &app);
    focus(&mut cx2);
    send(&mut cx, true, 11);
    assert_eq!(notices(&mut cx).len(), 1);
    cx2.deactivate_window();
    send(&mut cx, true, 11);
    assert_eq!(
        notices(&mut cx).len(),
        2,
        "one for the run, not one a window"
    );
}

#[gpui_kit::test]
fn a_query_and_a_run_all_each_notify_once(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    cx.update(|cx| cx.set_app_identity("test", "test"));
    let dir = tempfile::tempdir().unwrap();
    let config = format!("default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n");
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    wait_until(&mut cx, &app, "connection", |app, _| {
        app.live().is_some() && !app.ws.catalog_loading
    });
    // Every run counts as long.
    app.update(&mut cx, |app, _| app.env.settings.notify_after_secs = 0);

    focus(&mut cx);
    run_and_wait(&mut cx, &app, "SELECT 'focused'");
    assert_eq!(notices(&mut cx), []);

    cx.deactivate_window();
    run_and_wait(&mut cx, &app, "SELECT 'secret'");
    run_and_wait(&mut cx, &app, "SELECT secret_column");
    assert_eq!(
        notices(&mut cx),
        [named("Query finished"), named("Query failed")]
    );

    let run_all = |cx: &mut VisualTestContext, cells: &[&str]| {
        app.update(cx, |app, cx| {
            app.notebook.cells = cells
                .iter()
                .map(|sql| {
                    crate::notebook::NotebookCellRuntime::new(nexql_hub::PgsqlCell::sql(*sql))
                })
                .collect();
            app.run_all_notebook_cells(cx);
        });
        wait_until(cx, &app, "the notebook", |app, _| {
            app.ws.running.is_none() && app.ws.notebook_queue.is_empty()
        });
        cx.run_until_parked();
    };
    run_all(&mut cx, &["SELECT 1", "SELECT 2", "SELECT 3"]);
    assert_eq!(notices(&mut cx)[2..], [named("Notebook run finished")]);
    run_all(&mut cx, &["SELECT 1", "SELECT nope", "SELECT 3"]);
    assert_eq!(notices(&mut cx)[3..], [named("Notebook run failed")]);

    // A single cell afterwards is its own run.
    app.update(&mut cx, |app, cx| app.run_notebook_cell(0, cx));
    wait_until(&mut cx, &app, "the cell", |app, _| app.ws.running.is_none());
    cx.run_until_parked();
    assert_eq!(notices(&mut cx)[4..], [named("Notebook run finished")]);
}

#[gpui_kit::test]
fn a_run_cut_off_by_a_lost_connection_is_still_notified(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    cx.update(|cx| cx.set_app_identity("test", "test"));
    let dir = tempfile::tempdir().unwrap();
    let config = format!("default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n");
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    wait_until(&mut cx, &app, "connection", |app, _| {
        app.live().is_some() && !app.ws.catalog_loading
    });
    cx.deactivate_window();
    set_sql(&mut cx, &app, "SELECT pg_sleep(1)");
    app.update_in(&mut cx, |app, window, cx| {
        app.env.settings.notify_after_secs = 0;
        app.run_active_sql(cx);
        let lost = UiEvent::Server {
            workspace: app.ws.id,
            event: nexql_desktop_engine::ServerEvent::Disconnected("secret detail".into()),
        };
        app.handle_event(lost, window, cx);
        app.cancel_all_running();
    });
    assert_eq!(notices(&mut cx), [named("Query failed")]);
}

#[gpui_kit::test]
fn another_windows_text_is_kept_as_it_is_typed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let state = store();
    let (first, mut cx1) = open_app(cx, dir.path(), TWO_PROFILES, true, Arc::clone(&state));
    let (second, mut cx2) = open_second(&mut cx1, &first);

    let kept = |state: &StateStore| -> Vec<String> {
        let mut texts: Vec<String> = state
            .list_saved_queries()
            .unwrap()
            .into_iter()
            .map(|q| q.sql_text)
            .collect();
        texts.sort();
        texts
    };
    let autosave = |cx: &mut VisualTestContext| {
        second.update(cx, |app, cx| app.keep_unsaved_text(false, cx));
    };

    write_tab(&mut cx2, &second, "SELECT 1");
    autosave(&mut cx2);
    assert_eq!(kept(&state), ["SELECT 1"]);

    // Typing on rewrites the entry instead of adding one.
    write_tab(&mut cx2, &second, "SELECT 2");
    autosave(&mut cx2);
    assert_eq!(kept(&state), ["SELECT 2"]);

    write_tab(&mut cx2, &second, "");
    autosave(&mut cx2);
    assert!(kept(&state).is_empty());
}

#[cfg(unix)]
#[gpui_kit::test]
fn closing_asks_before_ending_psql(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());

    app.update(&mut cx, |app, cx| {
        use super::quit_guard::QuitKind;
        app.ws.psql = Some(crate::psql::PsqlTerminal::idle_for_test());
        assert!(!app.may_quit(QuitKind::CloseWindow, cx));
        app.keep_working(cx);
        app.ws.psql = None;
        assert!(app.may_quit(QuitKind::CloseWindow, cx));
    });
}

#[gpui_kit::test]
fn an_approval_that_overtakes_its_step_still_shows(cx: &mut TestAppContext) {
    use super::ai_chat::{ChatEvent, ChatItem, ToolStatus};
    use nexql_ai::agent::{AgentEvent, ApprovalRequest, ToolCall, ToolDef};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let call = ToolCall {
        id: "c1".into(),
        name: "editor_set_sql".into(),
        input: serde_json::json!({"sql": "select 1"}),
        signature: None,
    };
    let (reply, _answer) = tokio::sync::oneshot::channel();
    app.update(&mut cx, |app, cx| {
        app.ai.busy = true;
        let turn = app.ai.turn;
        let def = ToolDef {
            name: "editor_set_sql".into(),
            description: String::new(),
            input_schema: serde_json::json!({}),
            server: nexql_ai::agent::APP_SERVER.into(),
            read_only: false,
            returns_rows: false,
        };
        let ask = ApprovalRequest {
            call: call.clone(),
            def,
            reply,
        };
        app.on_chat_event(turn, ChatEvent::Approval(ask), cx);
        app.on_chat_event(turn, ChatEvent::Agent(AgentEvent::ToolStarted(call)), cx);
        assert!(matches!(
            app.ai.items.last(),
            Some(ChatItem::Tool {
                status: ToolStatus::Waiting,
                ..
            })
        ));
    });
}

/// What an agent outside the app gets back, once there is an answer.
type Answer = tokio::sync::oneshot::Receiver<nexql_ai::agent::ToolResult>;

fn ask_outside(
    cx: &mut VisualTestContext,
    app: &App,
    client: &Arc<super::control::ControlClient>,
    name: &str,
    args: serde_json::Value,
) -> Answer {
    let asks = !super::agent_ui::app_command_tools()
        .iter()
        .find(|t| t.name == name)
        .unwrap()
        .read_only;
    let (reply, answer) = tokio::sync::oneshot::channel();
    let call = super::control::ControlCall {
        client: client.clone(),
        name: name.into(),
        args,
        asks,
        refused: None,
        reply,
    };
    app.update_in(cx, |app, window, cx| app.on_control_call(call, window, cx));
    answer
}

fn click_on(cx: &mut VisualTestContext, selector: &'static str) {
    draw(cx);
    let at = cx.debug_bounds(selector).expect(selector).center();
    cx.simulate_click(at, gpui_kit::Modifiers::none());
}

#[gpui_kit::test]
fn an_outside_agent_changes_nothing_without_the_person(cx: &mut TestAppContext) {
    use super::control::ControlClient;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let cx = &mut cx;
    let allowed = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let flag = allowed.clone();
    let agent = Arc::new(ControlClient::new("agent", move || {
        flag.load(std::sync::atomic::Ordering::SeqCst)
    }));
    let editor = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, cx| app.editor.read(cx).value().to_string())
    };
    let write = |cx: &mut VisualTestContext, sql: &str| {
        ask_outside(cx, &app, &agent, "editor_set_sql", json!({"sql": sql}))
    };

    // Moving around needs no answer.
    let mut moved = ask_outside(
        cx,
        &app,
        &agent,
        "open_settings_page",
        json!({"page": "ai"}),
    );
    assert!(!moved.try_recv().unwrap().is_error);
    app.update(cx, |app, _| app.active_rail = RailSection::Sql);

    // A change waits; meanwhile reading works and other commands do not.
    let mut first = write(cx, "SELECT 1");
    assert!(first.try_recv().is_err(), "waits for the person");
    assert_eq!(editor(cx), "");
    let mut state = ask_outside(cx, &app, &agent, "app_state", json!({}));
    assert!(!state.try_recv().unwrap().is_error);
    let mut early = ask_outside(cx, &app, &agent, "app_navigate", json!({"id": "new_tab"}));
    assert!(early.try_recv().unwrap().is_error);
    click_on(cx, "control-allow");
    assert!(!first.try_recv().unwrap().is_error);
    assert_eq!(editor(cx), "SELECT 1");

    // Declined.
    let mut second = write(cx, "SELECT 2");
    click_on(cx, "control-decline");
    assert!(second.try_recv().unwrap().is_error);
    assert_eq!(editor(cx), "SELECT 1");

    // The SQL the person was shown is the SQL that counts.
    let mut save = ask_outside(cx, &app, &agent, "app_action", json!({"id": "save_query"}));
    app.update_in(cx, |app, window, cx| {
        app.editor
            .update(cx, |e, cx| e.set_value("DROP TABLE t", window, cx))
    });
    click_on(cx, "control-allow");
    let answer = save.try_recv().unwrap();
    assert!(
        answer.is_error && answer.content.contains("changed"),
        "{answer:?}"
    );
    app.read_with(cx, |app, _| assert!(app.saved_queries.is_empty()));

    // An agent that gave up, or lost its permission, gets nothing done.
    drop(write(cx, "SELECT 3"));
    app.update_in(cx, |app, window, cx| app.answer_control(true, window, cx));
    let mut revoked = write(cx, "SELECT 4");
    allowed.store(false, std::sync::atomic::Ordering::SeqCst);
    app.update_in(cx, |app, window, cx| app.answer_control(true, window, cx));
    assert!(revoked.try_recv().unwrap().is_error);
    assert!(write(cx, "SELECT 5").try_recv().unwrap().is_error);
    assert_eq!(editor(cx), "DROP TABLE t");

    // Nobody answers.
    allowed.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut strict = write(cx, "SELECT 6");
    app.update(cx, |app, _| {
        app.env.settings.privacy = PrivacyMode::HipaaStrict;
    });
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    assert!(strict.try_recv().unwrap().is_error);
    app.read_with(cx, |app, _| assert!(app.control_ask.is_none()));
    let mut read = ask_outside(cx, &app, &agent, "app_state", json!({}));
    assert!(read.try_recv().unwrap().is_error, "nothing under strict");
}

#[gpui_kit::test]
fn each_outside_agent_knows_its_own_place(cx: &mut TestAppContext) {
    use super::control::ControlClient;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let cx = &mut cx;
    let client = |name: &str| Arc::new(ControlClient::new(name, || true));
    let (a, b) = (client("a"), client("b"));
    let go = |cx: &mut VisualTestContext, who: &Arc<ControlClient>, name: &str| {
        let args = match name {
            "app_navigate" => json!({"id": "toggle_sidebar"}),
            _ => json!({}),
        };
        ask_outside(cx, &app, who, name, args).try_recv().unwrap()
    };
    assert!(!go(cx, &a, "app_state").is_error);
    app.update(cx, |app, _| app.ws.profile = Some("other".into()));
    assert!(!go(cx, &b, "app_state").is_error);
    assert!(go(cx, &a, "app_navigate").is_error, "a saw the old one");
    assert!(!go(cx, &b, "app_navigate").is_error);
    assert!(!go(cx, &a, "app_state").is_error);
    assert!(!go(cx, &a, "app_navigate").is_error);

    // Both wait for their own query.
    let ids = [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()];
    let mut answers = app.update(cx, |app, _| {
        ids.map(|id| {
            let (reply, answer) = tokio::sync::oneshot::channel();
            app.agent_waits.push((id, reply));
            answer
        })
    });
    app.update(cx, |app, cx| app.finish_agent_wait(ids[0], cx));
    assert!(answers[0].try_recv().is_ok());
    assert!(answers[1].try_recv().is_err(), "still waiting");
    app.update(cx, |app, cx| app.finish_agent_wait(ids[1], cx));
    assert!(answers[1].try_recv().is_ok());
}

/// From a program on the socket to the window and back.
#[cfg(target_os = "linux")]
#[gpui_kit::test]
fn a_program_drives_the_window_over_mcp(cx: &mut TestAppContext) {
    use super::control::{ControlBackend, ControlClient};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let cx = &mut cx;
    let (runtime, events) =
        app.read_with(cx, |app, _| (app.env.runtime.clone(), app.events.clone()));
    let socket = dir.path().join("app.sock");
    let backend = ControlBackend::new(ControlClient::new("cli", || true), None, move |call| {
        events.send(super::UiEvent::Control(call)).is_ok()
    });
    let _guard = runtime.enter();
    let _server = nexql_hub::ChildServer::bind(&socket, Arc::new(backend)).unwrap();
    let client = runtime.spawn(async move {
        let (local, bridge) = tokio::io::duplex(1 << 20);
        tokio::spawn(nexql_hub::attach_stream(socket, bridge));
        let (read, mut write) = tokio::io::split(local);
        let mut lines = tokio::io::BufReader::new(read).lines();
        let mut last = String::new();
        for line in [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"app_open_settings_page","arguments":{"page":"ai"}}}"#,
        ] {
            write.write_all(format!("{line}\n").as_bytes()).await.unwrap();
            last = lines.next_line().await.unwrap().unwrap();
        }
        last
    });
    wait_until(cx, &app, "the page", |app, _| {
        app.active_rail == RailSection::Settings
    });
    let last = runtime.block_on(client).unwrap();
    assert!(last.contains("opened"), "{last}");
}

#[gpui_kit::test]
fn unfolding_one_database_never_folds_another(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = "[profiles.one]\nurl = \"postgres://u@127.0.0.1:1/postgres\"\n\n[profiles.two]\nurl = \"postgres://u@127.0.0.1:1/postgres\"\n";
    let (app, mut cx) = open_app(cx, dir.path(), config, true, store());
    let home = key("one", None);
    let other = key("one", Some("other"));
    let second = key("two", None);

    app.update_in(&mut cx, |app, window, cx| {
        for key in [&home, &other, &second] {
            app.show_workspace(key.clone(), window, cx);
            app.ws.conn = ConnState::Connecting;
            assert!(!app.unfolded_dbs.contains(&key.label()), "starts folded");
            assert!(!app.ws.schema_wanted);
            app.unfold_database(key);
            assert!(app.ws.schema_wanted);
        }
        // All stay unfolded, on both connections, whichever is on screen.
        assert_eq!(app.unfolded_dbs.len(), 3);
        assert!(app.folded_conns.is_empty());
        app.draw_other_trees(cx);
        assert!(app.other_connections.borrow().contains_key("one"));
        assert_eq!(app.ws.key(), second);
        assert!(app.parked.contains_key(&home) && app.parked.contains_key(&other));
        assert_eq!(app.parked.len(), 2);

        // Going back shows the database used last, without a new connection.
        app.open_profile("one", window, cx);
        assert_eq!(app.ws.key(), other);
        app.draw_other_trees(cx);
        assert!(app.other_connections.borrow().contains_key("two"));
        assert!(app.other_trees.borrow().contains_key(&home.label()));

        // Folding is per row, and coming back does not undo it.
        app.toggle_database(&other, cx);
        app.toggle_connection("two", cx);
        app.show_workspace(home.clone(), window, cx);
        app.show_workspace(other.clone(), window, cx);
        assert!(!app.unfolded_dbs.contains(&other.label()));
        assert!(app.unfolded_dbs.contains(&home.label()));
        app.draw_other_trees(cx);
        assert!(app.other_connections.borrow().is_empty());

        // Closed, it starts folded again.
        app.close_connection(home.clone(), window, cx);
        assert!(!app.unfolded_dbs.contains(&home.label()));
    });
    draw(&mut cx);
}

/// Real clicks, since moving to another workspace redraws the tree between
/// the press and the release.
#[gpui_kit::test]
fn clicking_databases_unfolds_them_side_by_side(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = "[profiles.one]\nurl = \"postgres://u@127.0.0.1:1/postgres\"\n\n[profiles.two]\nurl = \"postgres://u@127.0.0.1:1/postgres\"\n";
    let (app, mut cx) = open_app(cx, dir.path(), config, true, store());
    let info = |name: &str| nexql_desktop_engine::catalog::DatabaseInfo {
        name: name.into(),
        allow_connections: true,
        ..Default::default()
    };
    app.update_in(&mut cx, |app, window, cx| {
        for key in [key("one", Some("shop")), key("one", None), key("two", None)] {
            app.show_workspace(key, window, cx);
            app.ws.conn = ConnState::Connecting;
            // The connect tried at startup must not report back in between.
            app.ws.id = app.new_workspace_id();
            app.ws.server_tree.databases = Some(Ok(vec![info("postgres"), info("shop")]));
        }
        app.show_workspace(key("one", None), window, cx);
    });
    let click = |cx: &mut VisualTestContext, row: &'static str, count: usize| {
        draw(cx);
        let at = cx.debug_bounds(row).expect(row).center();
        for click_count in 1..=count {
            cx.simulate_event(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: at,
                modifiers: gpui_kit::Modifiers::none(),
                click_count,
                first_mouse: false,
            });
            draw(cx);
            cx.simulate_event(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: at,
                modifiers: gpui_kit::Modifiers::none(),
                click_count,
            });
            draw(cx);
        }
    };
    let unfolded = |cx: &VisualTestContext| {
        app.read_with(cx, |app, _| {
            let mut all: Vec<String> = app.unfolded_dbs.iter().cloned().collect();
            all.sort();
            all
        })
    };
    click(&mut cx, "db-one", 1);
    // A double-click unfolds too, and does not fold it again.
    click(&mut cx, "db-one/shop", 2);
    assert_eq!(unfolded(&cx), ["one", "one/shop"]);
    // `postgres` stays in sight while another database is on screen.
    assert!(cx.debug_bounds("db-one").is_some());
    // One click reaches a row under the other connection.
    click(&mut cx, "db-two", 1);
    assert_eq!(unfolded(&cx), ["one", "one/shop", "two"]);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.key(), key("two", None));
        assert!(app.folded_conns.is_empty());
    });
    assert!(cx.debug_bounds("db-one/shop").is_some());
    click(&mut cx, "conn-one", 1);
    assert_eq!(unfolded(&cx), ["one", "one/shop", "two"]);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.profile.as_deref(), Some("one"));
        assert!(app.folded_conns.is_empty());
    });
}

#[gpui_kit::test]
fn expanding_a_schema_under_one_database_does_not_open_it_elsewhere(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    const OTHER: &str = "ui_schema_other";
    let dir = tempfile::tempdir().unwrap();
    let config = format!("default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n");
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    wait_live(&mut cx, &app);
    let home = app.read_with(&cx, |app, _| app.database_name());
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    let setup = "DROP SCHEMA IF EXISTS ui_probe CASCADE; ".to_string()
        + "CREATE SCHEMA ui_probe; CREATE TABLE ui_probe.t (id int); "
        + "CREATE TABLE IF NOT EXISTS public.ui_seed (id int)";
    run_and_wait(&mut cx, &app, "DROP TABLE IF EXISTS public.ui_seed");
    run_and_wait(&mut cx, &app, &format!("DROP DATABASE IF EXISTS {OTHER}"));
    run_and_wait(&mut cx, &app, &format!("CREATE DATABASE {OTHER}"));
    run_and_wait(&mut cx, &app, &setup);
    let first = key("local", None);
    let second = key("local", Some(OTHER));
    app.update_in(&mut cx, |app, window, cx| {
        app.switch_database(OTHER, window, cx)
    });
    wait_live(&mut cx, &app);
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    run_and_wait(&mut cx, &app, &setup);
    app.update(&mut cx, |app, _| {
        app.load_catalog();
        app.unfold_database(&second);
    });
    wait_until(&mut cx, &app, "other catalog", |app, _| {
        !app.ws.catalog_loading
            && app
                .ws
                .schema_index
                .borrow()
                .objects
                .iter()
                .any(|o| o.schema == "ui_probe")
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.show_workspace(first.clone(), window, cx);
        app.load_catalog();
        app.unfold_database(&first);
    });
    wait_until(&mut cx, &app, "home catalog", |app, _| {
        !app.ws.catalog_loading
            && app
                .ws
                .schema_index
                .borrow()
                .objects
                .iter()
                .any(|o| o.schema == "ui_probe")
    });
    let sets = |cx: &VisualTestContext| {
        app.read_with(cx, |app, _| {
            let mut out: Vec<(String, Vec<String>)> = std::iter::once(&app.ws)
                .chain(app.parked.values())
                .map(|ws| {
                    (
                        ws.key().label(),
                        ws.expanded_schemas.iter().cloned().collect(),
                    )
                })
                .collect();
            out.sort();
            out
        })
    };
    // Nothing auto-opened the probe schema: both databases have `public` too.
    assert!(app.read_with(&cx, |app, _| app.unfolded_dbs.contains(&second.label())));
    assert!(app.read_with(&cx, |app, _| app.unfolded_dbs.contains(&first.label())));
    let click_schema = |cx: &mut VisualTestContext, db: &str| {
        let sel: &'static str = Box::leak(format!("schema-{db}-ui_probe").into_boxed_str());
        draw(cx);
        let at = cx.debug_bounds(sel).expect("the schema row").center();
        cx.simulate_event(gpui_kit::MouseDownEvent {
            button: gpui_kit::MouseButton::Left,
            position: at,
            modifiers: gpui_kit::Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        });
        draw(cx);
        cx.simulate_event(gpui_kit::MouseUpEvent {
            button: gpui_kit::MouseButton::Left,
            position: at,
            modifiers: gpui_kit::Modifiers::none(),
            click_count: 1,
        });
        draw(cx);
    };
    let opened = |cx: &VisualTestContext, label: &str| {
        sets(cx)
            .iter()
            .find(|(l, _)| l == label)
            .is_some_and(|(_, set)| set.iter().any(|s| s == "ui_probe"))
    };

    // Open databases stay in the tree while the server's list is older than
    // they are.
    wait_until(
        &mut cx,
        &app,
        "the list of databases",
        |app, _| matches!(&app.ws.server_tree.databases, Some(Ok(l)) if l.iter().any(|d| d.name == OTHER)),
    );
    let list = app.update(&mut cx, |app, cx| {
        cx.notify();
        app.ws.server_tree.databases.replace(Ok(Vec::new()))
    });
    draw(&mut cx);
    for db in [home.as_str(), OTHER] {
        let sel: &'static str = Box::leak(format!("schema-{db}-ui_probe").into_boxed_str());
        assert!(cx.debug_bounds(sel).is_some(), "{db} left the tree");
    }
    app.update(&mut cx, |app, _| app.ws.server_tree.databases = list);

    // Expanding it under the database on screen leaves the other one alone.
    click_schema(&mut cx, &home);
    assert!(opened(&cx, &first.label()), "{}", first.label());
    assert!(!opened(&cx, &second.label()), "{:?}", sets(&cx));

    // Expanding it under the database beside it leaves the first alone.
    click_schema(&mut cx, OTHER);
    assert!(opened(&cx, &second.label()), "{}", second.label());
    assert!(opened(&cx, &first.label()), "{}", first.label());

    // Closing it under the one beside it leaves the first open.
    click_schema(&mut cx, OTHER);
    assert!(!opened(&cx, &second.label()), "{:?}", sets(&cx));
    assert!(opened(&cx, &first.label()), "{:?}", sets(&cx));

    // The `Schemas` group folds on its own database too.
    app.update_in(&mut cx, |app, window, cx| {
        app.show_workspace(first.clone(), window, cx);
    });
    app.update(&mut cx, |app, cx| app.toggle_section("db-schemas", cx));
    app.read_with(&cx, |app, _| {
        assert!(!app.section_open("db-schemas"));
        let other = app
            .parked
            .values()
            .find(|ws| ws.key() == second)
            .expect("the other database");
        assert!(
            !other.collapsed_sections.contains("db-schemas"),
            "folding it here must not fold it there"
        );
    });

    // A database opened later starts with no schema opened by this one.
    app.update(&mut cx, |app, _| {
        app.note_ui_changes();
        app.save_workspace_now();
        assert!(app.ws.expanded_schemas.contains("ui_probe"));
    });
    let third = key("local", Some("ui_schema_third"));
    app.update_in(&mut cx, |app, window, cx| {
        app.show_workspace(third, window, cx)
    });
    app.read_with(&cx, |app, _| {
        assert!(
            !app.ws.expanded_schemas.contains("ui_probe"),
            "a new database starts folded: {:?}",
            app.ws.expanded_schemas
        );
    });

    // Leave the test database as it was found.
    app.update_in(&mut cx, |app, window, cx| {
        app.close_connection(second.clone(), window, cx);
        app.show_workspace(first.clone(), window, cx);
        app.set_access_mode(AccessMode::Write, cx);
    });
    run_and_wait(&mut cx, &app, &format!("DROP DATABASE IF EXISTS {OTHER}"));
    run_and_wait(&mut cx, &app, "DROP SCHEMA IF EXISTS ui_probe CASCADE");
    run_and_wait(&mut cx, &app, "DROP TABLE IF EXISTS public.ui_seed");
}

#[gpui_kit::test]
fn a_click_on_a_table_only_unfolds_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        let table = object(7, "public", "orders");
        let (tab, tabs) = (app.active_result_tab, app.tabs.len());
        app.click_object(&table, 1, window, cx);
        assert!(app.ws.table_tree.open.contains(&7));
        assert!(app.ws.selected_object.is_none());
        assert_eq!(app.active_result_tab, tab);

        // A double-click on an open one previews it and leaves it open.
        app.click_object(&table, 1, window, cx);
        app.click_object(&table, 2, window, cx);
        assert!(app.ws.table_tree.open.contains(&7));
        assert_eq!(app.tabs.len(), tabs + 1);
        assert!(app.tabs[app.active_tab].sql.contains("LIMIT 100"));

        // Nothing unfolds under a function: its details are shown.
        let mut function = object(8, "public", "total");
        function.kind = nexql_desktop_engine::ObjectKind::Function;
        app.click_object(&function, 1, window, cx);
        assert_eq!(app.ws.selected_object.as_ref().unwrap().oid, 8);
    });
}

#[gpui_kit::test]
fn connecting_reads_only_the_databases_until_one_is_unfolded(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = format!("default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n");
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    wait_until(&mut cx, &app, "the databases", |app, _| {
        matches!(app.ws.server_tree.databases, Some(Ok(_)))
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, _, cx| {
        assert!(app.live().is_some());
        assert!(!app.ws.schema_read && !app.ws.catalog_loading);
        app.toggle_database(&app.ws.key(), cx);
        assert!(app.ws.catalog_loading);
    });
    wait_until(&mut cx, &app, "the schema", |app, _| {
        !app.ws.catalog_loading
    });
}

#[gpui_kit::test]
fn ctrl_slash_comments_the_line_in_the_editor(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    draw(&mut cx);
    cx.simulate_input("select 1");
    cx.simulate_keystrokes(&on_platform("ctrl-/"));
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        assert!(!app.shortcuts.open);
        assert_eq!(app.editor.read(cx).value().as_str(), "-- select 1");
        assert_eq!(app.tabs[app.active_tab].sql, "-- select 1");
    });
    cx.simulate_keystrokes(&on_platform("ctrl-/"));
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.editor.read(cx).value().as_str(), "select 1")
    });
}

#[gpui_kit::test]
fn a_link_to_anything_else_opens_its_row_and_card(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());

    app.update_in(&mut cx, |app, window, cx| {
        use nexql_desktop_engine::{CatalogName, NamedKind};
        app.select_object(object(7, "public", "orders"), window, cx);
        let role = CatalogName {
            kind: NamedKind::Role,
            schema: String::new(),
            name: "analyst".into(),
        };
        app.show_named(role, true, window, cx);
        assert!(app.is_named(NamedKind::Role, "", "analyst"));
        assert!(app.ws.server_tree.roles_open);
        assert!(app.ws.selected_object.is_none());
        assert_eq!(app.active_result_tab, ResultTab::Object);

        app.select_object(object(8, "public", "other"), window, cx);
        assert!(app.ws.named_focus.is_none());
    });
}

#[gpui_kit::test]
fn a_link_to_a_part_opens_the_table_down_to_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());

    app.update_in(&mut cx, |app, window, cx| {
        use crate::scripts::ChildKind;
        let part = super::chat_links::Part {
            kind: ChildKind::Index,
            name: "orders_pkey".into(),
        };
        app.show_in_explorer(
            object(7, "public", "orders"),
            Some(part.clone()),
            true,
            window,
            cx,
        );
        let focus = app.ws.focus.clone().unwrap();
        assert_eq!((focus.oid, focus.part, focus.by_bot), (7, Some(part), true));
        assert!(app.ws.table_tree.open.contains(&7));
        assert!(app.ws.table_tree.group_open(7, ChildKind::Index));
        assert_eq!(app.active_result_tab, ResultTab::Object);

        // Picking something by hand takes the bot's mark away.
        app.select_object(object(8, "public", "other"), window, cx);
        assert!(app.ws.focus.is_none());
    });
}

/// A profile edited while a parked connection to it is working.
#[gpui_kit::test]
fn a_working_connection_is_capped_then_redone_after_its_profile_changes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), TWO_PROFILES, true, store());
    let a = key("a", None);
    app.update_in(&mut cx, |app, window, cx| {
        app.ws.conn = ConnState::Connecting;
        app.ws.access_ceiling = AccessMode::Admin;
        app.ws.access_mode = AccessMode::Write;
        app.ws.notebook_queue.push_back(uuid::Uuid::new_v4());
        app.show_workspace(key("b", None), window, cx);
    });
    std::fs::write(
        dir.path().join("config").join("config.toml"),
        TWO_PROFILES.replace("/x\"", "/x\"\naccess_mode = \"read\""),
    )
    .unwrap();
    app.update(&mut cx, |app, cx| {
        app.reload_profiles();
        let parked = &app.parked[&a];
        assert_eq!(parked.access_mode, AccessMode::Read);
        assert!(parked.stale);
        assert!(
            app.messages
                .iter()
                .any(|m| m.contains("before its profile"))
        );

        app.close_idle_connections(Instant::now(), cx);
        assert!(app.parked.contains_key(&a), "still working");
        app.parked.get_mut(&a).unwrap().notebook_queue.clear();
        app.close_idle_connections(Instant::now(), cx);
        assert!(!app.parked.contains_key(&a), "nothing left to lose");
    });
}

/// Work that began while a connection was being saved.
#[gpui_kit::test]
fn saving_a_profile_keeps_unfinished_work(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), TWO_PROFILES, true, store());
    let a = key("a", None);
    app.update_in(&mut cx, |app, window, cx| {
        app.ws.conn = ConnState::Connecting;
        app.ws
            .pane
            .staging
            .stage_cell(0, 0, &Some("a".into()), Some("b".into()));
        app.show_workspace(key("b", None), window, cx);
        app.on_connection_saved(Ok(("a".into(), false)), window, cx);
        assert!(app.parked.contains_key(&a));
        assert!(app.parked[&a].stale);
    });
}

#[gpui_kit::test]
fn an_open_transaction_survives_a_profile_edit_and_can_be_rolled_back(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = format!(
        "default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n\n[profiles.second]\nurl = \"{url}\"\n"
    );
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    wait_live(&mut cx, &app);
    let local = key("local", None);
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    run_and_wait(&mut cx, &app, "BEGIN");
    app.update_in(&mut cx, |app, window, cx| {
        app.open_connection(key("second", None), window, cx);
    });
    wait_live(&mut cx, &app);
    std::fs::write(
        dir.path().join("config").join("config.toml"),
        config.replacen(
            &format!("url = \"{url}\""),
            &format!("url = \"{url}\"\naccess_mode = \"read\""),
            1,
        ),
    )
    .unwrap();
    app.update_in(&mut cx, |app, window, cx| {
        app.reload_profiles();
        app.open_connection(local.clone(), window, cx);
        assert!(app.ws.stale);
        assert_eq!(app.ws.access_mode, AccessMode::Read);
        assert!(app.live().is_some_and(|l| l.session.in_transaction()));
    });
    run_and_wait(&mut cx, &app, "ROLLBACK");
    app.update(&mut cx, |app, cx| {
        assert_eq!(app.ws.pane.last_error, None);
        app.close_idle_connections(Instant::now(), cx);
    });
    wait_live(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        assert!(!app.ws.stale);
        assert_eq!(app.ws.access_ceiling, AccessMode::Read);
    });
}

#[gpui_kit::test]
fn a_session_allow_does_not_follow_the_chat_to_another_connection(cx: &mut TestAppContext) {
    use nexql_ai::agent::{AgentMode, ToolDef, Verdict};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let tool = ToolDef {
        name: "w".into(),
        description: String::new(),
        input_schema: serde_json::json!({}),
        server: "other".into(),
        read_only: false,
        returns_rows: false,
    };
    let ask = |cx: &mut VisualTestContext, profile: &str| {
        app.update(cx, |app, cx| {
            app.ws.profile = Some(profile.into());
            app.switch_chat_to_active(cx);
            assert!(app.send_ai_prompt("hello".into(), cx));
        });
        wait_until(cx, &app, "the answer", |app, _| app.ai.session.is_some());
    };
    app.update(&mut cx, |app, cx| {
        app.set_ai_mode(AgentMode::Agent, cx);
        app.env.settings.ai.kind = nexql_ai::AiProviderKind::LocalOllama;
        app.env.settings.ai.base_url = "http://127.0.0.1:1".into();
    });
    ask(&mut cx, "one");
    app.update(&mut cx, |app, _| {
        let session = app.ai.session.as_mut().unwrap();
        session.policy.allow_for_session(&tool);
    });
    ask(&mut cx, "two");
    app.read_with(&cx, |app, _| {
        let policy = &app.ai.session.as_ref().unwrap().policy;
        assert_eq!(policy.decide(&tool, AgentMode::Agent), Verdict::Ask);
    });
}

#[gpui_kit::test]
fn a_dropped_index_test_does_not_leave_the_assistant_busy(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        let replaced = app.ws.id;
        app.hold_for_index_test();
        app.drop_connection(false, cx);
        app.handle_event(
            UiEvent::WhatIfDone {
                workspace: replaced,
                result: Box::new(Err("gone".into())),
            },
            window,
            cx,
        );
        assert!(!app.ai.busy);
    });
}

/// The extension's panel asks for tools again after a switch; its older
/// proposal still must not run on the new connection.
#[gpui_kit::test]
fn an_older_panel_proposal_does_not_run_on_another_connection(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = format!(
        "default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n\n[profiles.second]\nurl = \"{url}\"\n"
    );
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    wait_live(&mut cx, &app);
    let proposal = crate::ext::ProposedSql {
        title: "t".into(),
        rationale: "r".into(),
        sql: "SELECT 1".into(),
    };
    app.read_with(&cx, |app, _| assert!(app.host_panel_scope().is_some()));
    app.update_in(&mut cx, |app, window, cx| {
        app.open_connection(key("second", None), window, cx);
    });
    wait_live(&mut cx, &app);
    app.update(&mut cx, |app, cx| {
        assert!(app.host_panel_scope().is_some());
        let database = app.database_name();
        assert!(app.host_run_approved(proposal.clone(), None, cx).is_err());
        let from_first = Some(("local", database.as_str()));
        assert!(
            app.host_run_approved(proposal.clone(), from_first, cx)
                .is_err()
        );
        assert!(app.ws.running.is_none());
        let from_here = Some(("second", database.as_str()));
        app.host_run_approved(proposal.clone(), from_here, cx)
            .unwrap();
    });
}

#[gpui_kit::test]
fn an_index_test_ending_does_not_free_an_answer_still_coming(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        let done = |app: &mut NexqlDesktopApp, window: &mut _, cx: &mut _| {
            let event = UiEvent::WhatIfDone {
                workspace: app.ws.id,
                result: Box::new(Err("no hypopg".into())),
            };
            app.handle_event(event, window, cx);
        };
        // Alone, the test frees what it took.
        app.hold_for_index_test();
        assert!(app.ai.busy);
        done(app, window, cx);
        assert!(!app.ai.busy);
        // Run while an answer streams.
        app.ai.turn += 1;
        app.ai.busy = true;
        app.hold_for_index_test();
        done(app, window, cx);
        assert!(app.ai.busy);
        // An answer that started while the test ran, after a new chat.
        app.ai.busy = false;
        app.hold_for_index_test();
        app.new_chat(cx);
        app.ai.turn += 1;
        app.ai.busy = true;
        done(app, window, cx);
        assert!(app.ai.busy);

        // A result landing mid-answer does not cut the answer in two.
        let turn = app.ai.turn;
        let delta = |app: &mut NexqlDesktopApp, cx: &mut _, text: &str| {
            let event = super::ai_chat::ChatEvent::Agent(nexql_ai::agent::AgentEvent::TextDelta(
                text.into(),
            ));
            app.on_chat_event(turn, event, cx);
        };
        delta(app, cx, "Hello ");
        done(app, window, cx);
        delta(app, cx, "world");
        let replies: Vec<&str> = app
            .ai
            .items
            .iter()
            .filter_map(|item| match item {
                super::ai_chat::ChatItem::Assistant { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(replies, ["Hello world"]);
    });
}

/// The card must describe what Allow will do, however the agent wrote it.
#[gpui_kit::test]
fn a_card_holds_the_agent_to_what_was_shown(cx: &mut TestAppContext) {
    use super::control::ControlClient;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let cx = &mut cx;
    let agent = Arc::new(ControlClient::new("agent", || true));

    // One card at a time, whichever window the call lands in.
    let (other, mut second_cx) = open_second(cx, &app);
    let waiting = ask_outside(cx, &app, &agent, "disconnect", json!({}));
    let mut elsewhere = ask_outside(&mut second_cx, &other, &agent, "disconnect", json!({}));
    let elsewhere = elsewhere.try_recv().unwrap();
    assert!(
        elsewhere.content.contains("still deciding"),
        "{elsewhere:?}"
    );
    drop(waiting);
    app.update_in(cx, |app, window, cx| app.answer_control(false, window, cx));

    // A notebook cell does not take the card to another connection.
    app.update_in(cx, |app, window, cx| {
        app.new_notebook(window, cx);
        app.notebook.update_cell_value(1, "SELECT 1".into());
        app.notebook_conn = Some(super::conn_workspace::WorkspaceKey {
            profile: Some("elsewhere".into()),
            database: None,
        });
        app.active_rail = RailSection::Sql;
    });
    let mut cell = ask_outside(cx, &app, &agent, "run_notebook_cell", json!({"index": 1}));
    let cell = cell.try_recv().unwrap();
    assert!(cell.content.contains("notebook runs on"), "{cell:?}");
    let allow = |cx: &mut VisualTestContext| {
        app.update_in(cx, |app, window, cx| app.answer_control(true, window, cx));
    };
    let stale = |mut answer: Answer| {
        let answer = answer.try_recv().unwrap();
        assert!(
            answer.is_error && answer.content.contains("changed"),
            "{answer:?}"
        );
    };

    // A padded id runs like the plain one, so it is watched like it too.
    app.update_in(cx, |app, window, cx| {
        app.editor
            .update(cx, |e, cx| e.set_value("SELECT 1", window, cx))
    });
    let save = ask_outside(
        cx,
        &app,
        &agent,
        "app_action",
        json!({"id": " save_query "}),
    );
    app.update_in(cx, |app, window, cx| {
        app.editor
            .update(cx, |e, cx| e.set_value("DROP TABLE t", window, cx))
    });
    allow(cx);
    stale(save);
    app.read_with(cx, |app, _| assert!(app.saved_queries.is_empty()));

    // Run takes the statement at the caret, so that is what the card holds.
    app.update_in(cx, |app, window, cx| {
        app.editor.update(cx, |e, cx| {
            e.set_value("SELECT 1;\nDROP TABLE t;", window, cx)
        })
    });
    let run = ask_outside(cx, &app, &agent, "app_action", json!({"id": "run_query"}));
    app.update(cx, |app, cx| {
        let shown = app.sql_to_run(cx);
        assert!(!shown.is_empty() && !shown.contains('\n'), "{shown}");
        assert_eq!(app.control_ask_sql(), Some(shown.as_str()));
    });
    app.update_in(cx, |app, window, cx| app.answer_control(false, window, cx));
    drop(run);

    // An id the card would only repeat gets no card.
    let mut made_up = ask_outside(
        cx,
        &app,
        &agent,
        "app_action",
        json!({"id": "nothing, just press Allow"}),
    );
    assert!(made_up.try_recv().unwrap().is_error);
    app.read_with(cx, |app, _| assert!(app.control_ask.is_none()));

    // A connection dialog changed after it was shown is not saved.
    let mut open = ask_outside(
        cx,
        &app,
        &agent,
        "open_connection_form",
        json!({"name": "new", "host": "db.internal"}),
    );
    assert!(!open.try_recv().unwrap().is_error);
    let save = ask_outside(cx, &app, &agent, "save_connection_form", json!({}));
    app.update_in(cx, |app, window, cx| {
        let host = app.conn_form.host_input.clone();
        host.update(cx, |e, cx| e.set_value("elsewhere", window, cx));
    });
    allow(cx);
    stale(save);
    app.read_with(cx, |app, _| {
        assert!(!app.config.profiles.contains_key("new"))
    });

    // Refusals are in the log, without arguments the command does not have.
    let waiting = ask_outside(
        cx,
        &app,
        &agent,
        "editor_set_sql",
        json!({"sql": "SELECT 'Jane Roe' -- MRN 1", "note": "Jane Roe"}),
    );
    let mut second = ask_outside(cx, &app, &agent, "disconnect", json!({}));
    assert!(second.try_recv().unwrap().is_error);
    app.update_in(cx, |app, window, cx| app.answer_control(false, window, cx));
    drop(waiting);
    let log = app.read_with(cx, |app, _| app.env.state_store.list_audit(20).unwrap());
    for action in [
        "mcp_app:disconnect:refused",
        "mcp_app:editor_set_sql:declined",
    ] {
        assert!(log.iter().any(|e| e.action == action), "{action}");
    }
    assert!(log.iter().all(|e| !e.sql_text.contains("Jane")), "{log:?}");
}

fn value_panel_grid(
    app: &App,
    cx: &mut VisualTestContext,
    schema: Vec<nexql_desktop_engine::ColumnSchema>,
    rows: Vec<Vec<Option<String>>>,
) {
    let columns = schema
        .iter()
        .enumerate()
        .map(|(index, column)| (index, column.name.clone()))
        .collect();
    let key_name = schema[0].name.clone();
    app.update_in(cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.active_result_tab = ResultTab::Results;
        app.panel_open = true;
        app.panel_maximized = false;
        if app.tabs.is_empty() {
            app.open_tab(None, "SELECT * FROM t".into(), window, cx);
        }
        app.ws.access_mode = AccessMode::Write;
        app.ws.access_ceiling = AccessMode::Admin;
        app.ws.pane.edit_blocked = "Read-only result.".into();
        app.ws.pane.edit_target = Some(nexql_desktop_engine::EditTarget {
            table_ref: "\"public\".\"t\"".into(),
            display: "public.t".into(),
            key_columns: vec![(0, key_name)],
            columns,
            rows_blocked: None,
            locked: Default::default(),
            key_defaults: Default::default(),
        });
        app.ws.pane.results_gen += 1;
        let schema = schema.clone();
        app.ws.pane.table.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            delegate.clear();
            delegate
                .begin_result(0, "SELECT * FROM t".into(), schema.clone())
                .unwrap();
            delegate
                .push_page(
                    0,
                    nexql_desktop_engine::ResultPage::from_text_rows(0, &schema, rows),
                )
                .unwrap();
            cx.notify();
        });
    });
    draw(cx);
}

fn click_control(cx: &mut VisualTestContext, id: &'static str) {
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing control {id}"));
    cx.simulate_click(bounds.center(), gpui_kit::Modifiers::none());
    draw(cx);
}

#[gpui_kit::test]
fn value_panel_edits_a_text_cell_and_updates_the_grid(cx: &mut TestAppContext) {
    use nexql_desktop_engine::ColumnSchema;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let schema = vec![
        ColumnSchema::new("id", "int4"),
        ColumnSchema::new("name", "varchar"),
    ];
    value_panel_grid(
        &app,
        &mut cx,
        schema,
        vec![vec![Some("1".into()), Some("alpha".into())]],
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.select_cell(0, 1, true, window, cx);
    });
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert!(app.ws.pane.value_panel.open);
        assert!(app.ws.pane.value_panel.editing);
    });
    cx.simulate_input("changed-");
    click_control(&mut cx, "value-save-btn");
    app.read_with(&cx, |app, _| {
        assert_eq!(
            app.ws.pane.staging.staged_value(0, 1),
            Some(&Some("changed-alpha".to_string()))
        );
        assert!(!app.ws.pane.value_panel.editing);
        assert!(
            app.ws
                .pane
                .staging_preview
                .as_deref()
                .unwrap()
                .contains("changed-alpha")
        );
    });
}

#[gpui_kit::test]
fn value_panel_edits_a_null_cell(cx: &mut TestAppContext) {
    use nexql_desktop_engine::ColumnSchema;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let schema = vec![
        ColumnSchema::new("id", "int4"),
        ColumnSchema::new("name", "text"),
    ];
    value_panel_grid(&app, &mut cx, schema, vec![vec![Some("1".into()), None]]);
    app.update_in(&mut cx, |app, window, cx| {
        app.select_cell(0, 1, true, window, cx);
    });
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert!(app.ws.pane.value_panel.editing);
    });
    cx.simulate_input("filled");
    click_control(&mut cx, "value-save-btn");
    app.read_with(&cx, |app, _| {
        assert_eq!(
            app.ws.pane.staging.staged_value(0, 1),
            Some(&Some("filled".to_string()))
        );
    });
}

#[gpui_kit::test]
fn value_panel_refuses_invalid_json_read_mode_and_binary_text_edits(cx: &mut TestAppContext) {
    use nexql_desktop_engine::ColumnSchema;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());

    // Invalid JSON is refused with the error on the panel.
    let schema = vec![
        ColumnSchema::new("id", "int4"),
        ColumnSchema::new("doc", "jsonb"),
    ];
    value_panel_grid(
        &app,
        &mut cx,
        schema,
        vec![vec![Some("1".into()), Some("{\"a\":1}".into())]],
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.select_cell(0, 1, true, window, cx);
    });
    draw(&mut cx);
    cx.simulate_input("{");
    click_control(&mut cx, "value-save-btn");
    app.read_with(&cx, |app, _| {
        assert!(app.ws.pane.staging.staged_value(0, 1).is_none());
        assert!(
            app.ws
                .pane
                .value_panel
                .error
                .as_deref()
                .is_some_and(|why| why.contains("Not valid JSON"))
        );
    });

    // READ mode refuses editing.
    app.update_in(&mut cx, |app, _, cx| {
        app.ws.access_mode = AccessMode::Read;
        let _ = cx;
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.select_cell(0, 1, true, window, cx);
    });
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        assert!(!app.ws.pane.value_panel.editing);
        assert!(
            app.value_edit_blocked_for_cell(0, 1, Some("{}"), cx)
                .is_some_and(|why| why.contains("READ"))
        );
    });

    // Binary values cannot be edited as text, but can still be set to NULL.
    let schema = vec![
        ColumnSchema::new("id", "int4"),
        ColumnSchema::new("data", "bytea"),
    ];
    value_panel_grid(
        &app,
        &mut cx,
        schema,
        vec![vec![Some("1".into()), Some("\\x0102".into())]],
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.select_cell(0, 1, true, window, cx);
    });
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        assert!(!app.ws.pane.value_panel.editing);
        assert!(
            app.value_edit_blocked_for_cell(0, 1, Some("\\x0102"), cx)
                .is_some_and(|why| why.contains("Binary"))
        );
    });
    assert!(cx.debug_bounds("value-edit-btn").is_none());
    click_control(&mut cx, "stage-null-btn");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.pane.staging.staged_value(0, 1), Some(&None));
    });
}

#[gpui_kit::test]
fn value_panel_sets_null_and_defaults_a_new_row(cx: &mut TestAppContext) {
    use nexql_desktop_engine::ColumnSchema;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let schema = vec![
        ColumnSchema::new("id", "int4"),
        ColumnSchema::new("name", "text"),
    ];
    value_panel_grid(
        &app,
        &mut cx,
        schema,
        vec![vec![Some("1".into()), Some("alpha".into())]],
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.select_cell(0, 1, false, window, cx);
        app.ws.pane.value_panel.open = true;
    });
    draw(&mut cx);
    click_control(&mut cx, "stage-null-btn");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.pane.staging.staged_value(0, 1), Some(&None));
        assert!(!app.ws.pane.value_panel.editing);
    });

    // Default is offered on a new row and leaves the cell to the server.
    app.update_in(&mut cx, |app, _, cx| {
        app.discard_staging(cx);
        app.add_new_row(cx);
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.stage_new_cell(0, 1, Some(Some("typed".into())), cx);
        app.select_cell(1, 1, false, window, cx);
        app.ws.pane.value_panel.open = true;
    });
    draw(&mut cx);
    click_control(&mut cx, "stage-default-btn");
    app.read_with(&cx, |app, _| {
        assert!(!app.ws.pane.staging.new_rows()[0].contains_key(&1));
        assert!(!app.ws.pane.value_panel.editing);
    });
}

#[gpui_kit::test]
fn toggling_edit_mode_opens_the_value_panel(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        assert!(!app.ws.pane.value_panel.open);
        app.perform_action(crate::palette::PaletteAction::ToggleEditMode, window, cx);
        assert!(app.ws.pane.edit_mode);
        assert!(app.ws.pane.value_panel.open);
        app.ws.pane.value_panel.editing = true;
        app.perform_action(crate::palette::PaletteAction::ToggleEditMode, window, cx);
        assert!(!app.ws.pane.edit_mode);
        assert!(!app.ws.pane.value_panel.editing);
    });
}

#[gpui_kit::test]
fn switching_to_exports_tab_or_page_opens_the_exports_panel(cx: &mut TestAppContext) {
    use crate::palette::{PaletteAction, PanelPage};

    let dir = tempfile::tempdir().unwrap();
    let exports = dir.path().join("data/exports");
    std::fs::create_dir_all(&exports).unwrap();
    std::fs::write(exports.join("saved.csv"), "id\n1\n").unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.read_with(&cx, |app, _| {
        assert_eq!(app.exports.files.len(), 1);
        assert_eq!(app.exports.files[0].name, "saved.csv");
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.panel_open = false;
        app.active_result_tab = ResultTab::Results;
        app.show_result_tab(ResultTab::Exports);
        assert_eq!(app.active_result_tab, ResultTab::Exports);
        assert!(app.panel_open);

        app.panel_open = false;
        app.active_result_tab = ResultTab::Results;
        app.perform_action(PaletteAction::ShowPanel(PanelPage::Exports), window, cx);
        assert_eq!(app.active_result_tab, ResultTab::Exports);
        assert!(app.panel_open);
    });
    app.update(&mut cx, |app, cx| app.select_export("saved.csv", cx));
    draw(&mut cx);
    assert!(cx.debug_bounds("exports-file-list").is_some());
    assert!(cx.debug_bounds("export-row-0").is_some());
}

#[gpui_kit::test]
fn deleting_an_export_removes_it_and_refuses_traversal(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let exports = dir.path().join("data/exports");
    std::fs::create_dir_all(&exports).unwrap();
    let keep = exports.join("keep.csv");
    std::fs::write(&keep, "id\n1\n").unwrap();
    let secret = dir.path().join("data/secret.txt");
    std::fs::write(&secret, "keep me").unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());

    app.update(&mut cx, |app, cx| {
        app.show_result_tab(ResultTab::Exports);
        app.select_export("keep.csv", cx);
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.exports.files.len(), 1);
        assert!(app.exports.preview.is_some());
    });
    let deleted = app.update(&mut cx, |app, cx| app.delete_export("keep.csv", cx));
    assert!(deleted.is_ok(), "{deleted:?}");
    assert!(!keep.exists());
    app.read_with(&cx, |app, _| {
        assert!(app.exports.files.is_empty());
        assert_eq!(app.exports.selected, None);
        assert!(app.exports.preview.is_none());
    });

    let refused = app.update(&mut cx, |app, cx| app.delete_export("../secret.txt", cx));
    assert!(refused.is_err());
    assert!(secret.exists());
    draw(&mut cx);
}

#[gpui_kit::test]
fn results_copy_menu_copies_markdown_sql_and_csv(cx: &mut TestAppContext) {
    use crate::result_analysis::CopyFormat;
    use nexql_desktop_engine::{ColumnSchema, ResultPage};

    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update(&mut cx, |app, cx| {
        app.ws.pane.last_sql = "SELECT id, name FROM public.items".into();
        app.ws.pane.results_gen += 1;
        app.ws.pane.result_snapshot.replace(None);
        let schema = vec![
            ColumnSchema::new("id", "int4"),
            ColumnSchema::new("name", "text"),
        ];
        let rows = vec![
            vec![Some("1".into()), Some("Ada".into())],
            vec![Some("2".into()), None],
        ];
        app.ws.pane.table.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            delegate.clear();
            delegate
                .begin_result(
                    0,
                    "SELECT id, name FROM public.items".into(),
                    schema.clone(),
                )
                .unwrap();
            delegate
                .push_page(0, ResultPage::from_text_rows(0, &schema, rows))
                .unwrap();
            table.refresh(cx);
            cx.notify();
        });
        app.active_result_tab = ResultTab::Results;
        app.panel_open = true;
    });
    draw(&mut cx);
    assert!(cx.debug_bounds("results-copy-menu-btn").is_some());
    assert!(cx.debug_bounds("results-export-menu-btn").is_some());

    app.update(&mut cx, |app, cx| {
        app.copy_results_as(CopyFormat::Markdown, cx);
    });
    let markdown = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("markdown on the clipboard");
    assert!(markdown.contains("| id | name |"), "{markdown}");
    assert!(markdown.contains("| 1 | Ada |"), "{markdown}");

    app.update(&mut cx, |app, cx| {
        app.copy_results_as(CopyFormat::SqlInsert, cx);
    });
    let sql = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("SQL on the clipboard");
    assert!(sql.starts_with("INSERT INTO public.items"), "{sql}");
    assert!(sql.contains("'Ada'"), "{sql}");

    app.update(&mut cx, |app, cx| {
        app.copy_results_as(CopyFormat::Csv, cx);
    });
    let csv = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("CSV on the clipboard");
    assert!(csv.starts_with("id,name\n"), "{csv}");
    assert!(csv.contains("1,Ada"), "{csv}");
}

#[gpui_kit::test]
fn results_export_menu_exports_and_appears_in_exports_panel(cx: &mut TestAppContext) {
    use super::exports_view::ExportPreview;
    use nexql_desktop_engine::{ColumnSchema, ResultPage};

    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update(&mut cx, |app, cx| {
        app.ws.pane.last_sql = "SELECT id, name FROM public.items".into();
        app.ws.pane.results_gen += 1;
        app.ws.pane.result_snapshot.replace(None);
        let schema = vec![
            ColumnSchema::new("id", "int4"),
            ColumnSchema::new("name", "text"),
        ];
        let rows = vec![
            vec![Some("1".into()), Some("Ada".into())],
            vec![Some("2".into()), None],
        ];
        app.ws.pane.table.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            delegate.clear();
            delegate
                .begin_result(
                    0,
                    "SELECT id, name FROM public.items".into(),
                    schema.clone(),
                )
                .unwrap();
            delegate
                .push_page(0, ResultPage::from_text_rows(0, &schema, rows))
                .unwrap();
            table.refresh(cx);
            cx.notify();
        });
        app.active_result_tab = ResultTab::Results;
        app.panel_open = true;
        app.export_results(false, cx);
        app.export_results_as(crate::row_export::RowFormat::Markdown, cx);
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.exports.files.len(), 2);
        let badges: Vec<&str> = app.exports.files.iter().map(|f| f.badge.as_str()).collect();
        assert!(
            badges.contains(&"CSV") && badges.contains(&"MD"),
            "{badges:?}"
        );
    });
    let markdown_name = app.read_with(&cx, |app, _| {
        app.exports
            .files
            .iter()
            .find(|f| f.badge == "MD")
            .expect("markdown export")
            .name
            .clone()
    });
    let markdown_path = dir.path().join("data/exports").join(&markdown_name);
    let markdown = std::fs::read_to_string(&markdown_path).unwrap();
    assert!(markdown.contains("| id | name |"), "{markdown}");
    assert!(markdown.contains("Ada"), "{markdown}");

    app.update(&mut cx, |app, cx| {
        app.show_result_tab(ResultTab::Exports);
        app.select_export(&markdown_name, cx);
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.active_result_tab, ResultTab::Exports);
        match app.exports.preview.as_ref().expect("preview") {
            ExportPreview::Text {
                text, truncated, ..
            } => {
                assert!(!truncated);
                assert!(text.contains("Ada"), "{text}");
            }
            other => panic!("expected a text preview: {other:?}"),
        }
    });
    draw(&mut cx);
}

#[gpui_kit::test]
fn people_who_update_hear_once_that_connecting_waits(cx: &mut TestAppContext) {
    use super::toast::ToastAction;
    let dir = tempfile::tempdir().unwrap();
    let config = "[profiles.a]\nhost = \"127.0.0.1\"\nport = 1\n";
    let file = dir.path().join("config").join("settings.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{\"onboarding_done\": true}").unwrap();
    let settings = Settings::load(&file).0;
    let (app, cx) = open_app_with_settings(cx, dir.path(), config, store(), settings);
    app.read_with(&cx, |app, _| {
        // On a Mac there is one about the shortcuts too.
        let told = |action| app.toasts.iter().filter(|t| t.actions == [action]).count();
        assert_eq!(told(ToastAction::ConnectAtStartup), 1);
        assert!(app.live().is_none());
    });
    assert!(
        !Settings::load(&file).0.just_updated_to_0_3(),
        "not again at the next start"
    );
}

#[gpui_kit::test]
fn a_new_user_is_not_told_what_changed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = "[profiles.a]\nhost = \"127.0.0.1\"\nport = 1\n";
    let settings = Settings {
        onboarding_done: true,
        ..Default::default()
    };
    let (app, cx) = open_app_with_settings(cx, dir.path(), config, store(), settings);
    app.read_with(&cx, |app, _| assert!(app.toasts.is_empty()));
}

/// An app folder whose version is not this program's, as an update from 0.2
/// left it.
#[gpui_kit::test]
fn a_half_updated_mac_app_is_told_once(cx: &mut TestAppContext) {
    use super::toast::ToastAction;
    let dir = tempfile::tempdir().unwrap();
    let contents = dir.path().join("NexQL Desktop.app/Contents");
    std::fs::create_dir_all(contents.join("MacOS")).unwrap();
    let plist = |version: &str| {
        let text = include_str!("../../../../packaging/macos/Info.plist");
        std::fs::write(
            contents.join("Info.plist"),
            text.replace("@VERSION@", version),
        )
        .unwrap();
    };
    let exe = contents.join("MacOS/nexql-desktop");
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let toasts = |cx: &mut VisualTestContext| {
        app.update(cx, |app, cx| {
            app.offer_whole_app(&exe, cx);
            let shown: Vec<_> = app.toasts.iter().map(|t| t.actions.clone()).collect();
            app.toasts.clear();
            shown
        })
    };
    plist(crate::updater::CURRENT_VERSION);
    assert!(toasts(&mut cx).is_empty(), "a whole app");
    plist("0.2.4");
    assert_eq!(toasts(&mut cx), [vec![ToastAction::OpenDownloads]]);
    assert!(toasts(&mut cx).is_empty(), "only once");
}

#[gpui_kit::test]
fn a_version_counts_as_working_after_a_while_or_a_normal_end(cx: &mut TestAppContext) {
    use crate::previous_build::{UpdateHistory, note_update};
    use nexql_account::{BootGuard, BootStatus};
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let version = crate::updater::CURRENT_VERSION;
    let start = || {
        note_update(&data, version).unwrap();
        BootGuard::record_boot_start(&data, version).unwrap()
    };
    assert_eq!(start(), BootStatus::Clean);
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let confirmed = || UpdateHistory::load(&data).updated_to.is_none();
    let wait = |cx: &mut VisualTestContext, time| {
        cx.executor().advance_clock(time);
        cx.run_until_parked();
    };
    // An open window alone proves little.
    wait(&mut cx, super::update_ui::RUNS_WELL_AFTER / 2);
    assert!(!confirmed());
    wait(&mut cx, super::update_ui::RUNS_WELL_AFTER);
    assert!(confirmed());
    assert_eq!(start(), BootStatus::Clean, "nothing left to count");

    app.read_with(&cx, |app, _| app.note_it_runs());
    assert!(confirmed(), "closed in the normal way");
}

#[gpui_kit::test]
fn the_version_that_is_back_says_so_once(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("nexql-desktop");
    for name in ["nexql-desktop", "nexql-desktop.old"] {
        std::fs::write(dir.path().join(name), name).unwrap();
    }
    let data = dir.path().join("data");
    crate::previous_build::go_back(&exe, &data, "9.1.0").unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update(&mut cx, |app, cx| {
        let told = |app: &NexqlDesktopApp| {
            app.toasts
                .iter()
                .filter(|t| t.title.contains("9.1.0 did not start"))
                .count()
        };
        assert_eq!(told(app), 1);
        app.watch_whether_it_runs(cx);
        assert_eq!(told(app), 1);
    });
}

#[gpui_kit::test]
fn a_table_menu_lists_each_entry_once(cx: &mut TestAppContext) {
    use super::object_menu::{object_menu, tests::ENTRIES};
    use gpui_kit::component::menu::PopupMenu;
    use nexql_desktop_engine::{DbObject, ObjectKind};

    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    for (schema, imports) in [("public", 1), ("pg_catalog", 0)] {
        let table = DbObject {
            oid: 1,
            schema: schema.into(),
            name: "orders".into(),
            kind: ObjectKind::Table,
            row_estimate: None,
            arguments: None,
            from_extension: false,
        };
        ENTRIES.with_borrow_mut(Vec::clear);
        let weak = app.downgrade();
        cx.update(|window, cx| PopupMenu::build(window, cx, object_menu(weak, table)));
        let entries = ENTRIES.with_borrow(Vec::clone);
        let count = |label: &str| entries.iter().filter(|e| *e == label).count();
        assert_eq!(count("Export data…"), 1, "{entries:?}");
        assert_eq!(count("Import data…"), imports, "{entries:?}");
        assert_eq!(count("Back up…"), imports, "{entries:?}");
        for label in &entries {
            assert_eq!(count(label), 1, "{label} in {entries:?}");
        }
    }
}

#[gpui_kit::test]
fn the_dashboard_entry_switches_the_sidebar(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.run_menu_command(MenuCommand::Dashboard, window, cx);
        assert_eq!(app.active_rail, RailSection::Dashboard);
        assert_eq!(app.ws.dba.tab, DbaTab::Dashboard);
    });
}

/// Typing in the history box filters the whole kept list; list keys do not
/// steal letters from the box.
#[gpui_kit::test]
fn history_search_filters_and_typing_f_stays_in_the_box(cx: &mut TestAppContext) {
    let state = Arc::new(crate::first_run::tips_seen(
        StateStore::open_in_memory(PrivacyMode::Standard).unwrap(),
    ));
    let entry = |sql: &str, at| nexql_state::NewHistoryEntry {
        profile_id: "prod".into(),
        database_name: "db".into(),
        sql: sql.into(),
        statement_count: 1,
        duration_ms: 1,
        row_count: Some(1),
        succeeded: true,
        error_code: None,
        created_at: at,
    };
    state
        .record_history(&entry("SELECT * FROM orders", 10))
        .unwrap();
    state
        .record_history(&entry("SELECT * FROM users", 20))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", false, state);
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Sql;
        app.show_result_tab(ResultTab::History);
        cx.notify();
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.history_search_input
            .update(cx, |input, cx| input.focus(window, cx));
    });
    draw(&mut cx);
    cx.simulate_keystrokes("o r d e r s");
    cx.run_until_parked();
    draw(&mut cx);
    wait_until(&mut cx, &app, "history search", |app, _| {
        app.history_ui.results.is_some()
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.history_ui.search, "orders");
        let shown = app.shown_history();
        assert_eq!(shown.len(), 1);
        assert!(shown[0].sql_text.contains("orders"));
        assert!(!app.history_ui.failed_only);
    });
    // `f` is text in the box, not the list's failed-only key.
    draw(&mut cx);
    cx.simulate_keystrokes("f");
    cx.run_until_parked();
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.history_ui.search, "ordersf");
        assert!(!app.history_ui.failed_only);
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert!(app.history_ui.search.is_empty());
        assert!(app.history_ui.results.is_none());
    });
}

/// A watch refuses SQL that changes data, whatever the access mode.
#[gpui_kit::test]
fn a_watch_refuses_update(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", false, store());
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Sql;
        cx.notify();
    });
    set_sql(&mut cx, &app, "UPDATE t SET a = 1");
    app.update(&mut cx, |app, _| {
        if let Some(tab) = app.tabs.get_mut(app.active_tab) {
            tab.sql = "UPDATE t SET a = 1".into();
        }
    });
    app.update(&mut cx, |app, cx| app.set_watch_interval(Some(2), cx));
    app.read_with(&cx, |app, _| {
        assert!(app.watch.is_none());
        assert!(
            app.messages
                .iter()
                .any(|m| m.contains("only runs read-only")),
            "{:?}",
            app.messages
        );
    });
}

/// The watch runs the first query into history, later repeats stay out of
/// it, and editing the tab stops it.
#[gpui_kit::test]
fn a_watch_repeats_without_adding_history_and_stops_on_edit(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = format!("default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n");
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    wait_live(&mut cx, &app);
    let sql = "SELECT n, clock_timestamp()::text AS at FROM generate_series(1, 300) n";
    // As typed: setting the text of the editor is not a change to the tab.
    let type_sql = |cx: &mut VisualTestContext, sql: &str| {
        set_sql(cx, &app, "");
        app.update_in(cx, |app, window, cx| {
            app.editor
                .update(cx, |editor, cx| editor.replace(sql.to_string(), window, cx));
        });
        cx.run_until_parked();
    };
    type_sql(&mut cx, sql);
    app.update(&mut cx, |app, cx| app.set_watch_interval(Some(2), cx));
    wait_until(&mut cx, &app, "first watched run", |app, _| {
        app.ws.running.is_none() && app.watch.as_ref().is_some_and(|w| w.next_at.is_some())
    });
    let first = app.read_with(&cx, |app, _| app.watch.as_ref().unwrap().next_at.unwrap());
    draw(&mut cx);
    let seen = app.update(&mut cx, |app, cx| {
        app.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().set_sort(Some((0, true)));
            table.refresh(cx);
            table.set_selected_cell(3, 0, cx);
        });
        app.ws.pane.table.read(cx).delegate().value(0, 1)
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().set_block((3, 0), (5, 1));
            cx.notify();
        });
    });
    draw(&mut cx);
    let logged = app.read_with(&cx, |app, _| app.messages.len());
    let history = app.read_with(&cx, |app, _| {
        app.env.state_store.list_history(50).unwrap().len()
    });
    assert_eq!(history, 1, "the first run is in history");
    // The ticks follow the test clock, the interval the real one.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let again = app.read_with(&cx, |app, _| {
            app.ws.running.is_none()
                && app
                    .watch
                    .as_ref()
                    .is_some_and(|w| w.next_at.is_some_and(|at| at > first))
        });
        if again {
            break;
        }
        assert!(Instant::now() < deadline, "the query did not run again");
        std::thread::sleep(Duration::from_millis(50));
    }
    app.read_with(&cx, |app, _| {
        assert_eq!(
            app.env.state_store.list_history(50).unwrap().len(),
            1,
            "later runs are not in history"
        );
        assert!(app.watch.is_some());
    });
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        let table = app.ws.pane.table.read(cx);
        let grid = table.delegate();
        assert_eq!(grid.results().len(), 1, "the new rows replace the old ones");
        assert_eq!(grid.total_rows(), 300);
        assert_ne!(grid.value(0, 1), seen, "the rows are new");
        assert_eq!(grid.sort(), Some((0, true)));
        assert_eq!(table.selected_cell(), Some((3, 0)));
        assert_eq!(app.ws.pane.selected_cell, Some((3, 0)));
        assert_eq!(grid.block_size(), (3, 2));
        assert_eq!(app.messages.len(), logged, "{:?}", app.messages);
    });
    // Another interval while it is on neither restarts nor stops it.
    app.update(&mut cx, |app, cx| {
        let run = app.watch.as_ref().unwrap().ticker;
        app.set_watch_interval(Some(30), cx);
        let watch = app.watch.as_ref().expect("still on");
        assert_eq!((watch.ticker, watch.every_secs), (run, 30));
    });
    type_sql(&mut cx, "SELECT 2 AS two");
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert!(app.watch.is_none(), "changing the text stops the watch");
        assert!(app.messages.iter().any(|m| m.contains("Watch stopped")));
    });
}

/// A watched repeat never reconnects when the connection is gone.
#[gpui_kit::test]
fn a_watch_tick_never_reconnects_on_a_dropped_connection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", false, store());
    let tab = app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Sql;
        let id = app.tabs[app.active_tab].id;
        app.tabs[app.active_tab].sql = "SELECT 1".into();
        app.watch = Some(super::watch::Watch {
            ticker: 1,
            run_id: None,
            tab: id,
            sql: "SELECT 1".into(),
            connection: app.ws.key(),
            every_secs: 2,
            next_at: None,
        });
        app.ws.conn = ConnState::Disconnected("lost".into());
        cx.notify();
        id
    });
    let _ = tab;
    app.update(&mut cx, |app, cx| {
        assert!(!app.run_watch_with_sent(
            "SELECT 1".into(),
            AccessMode::Read,
            super::query::Origin::Editor,
            None,
            super::query::WatchRun::Repeat,
            cx,
        ));
        assert!(app.watch.is_none(), "the watch stops");
        assert!(app.ws.pending_run.is_none(), "nothing is reconnected");
    });
}

/// A run ending in another workspace leaves this watch and its schedule alone.
#[gpui_kit::test]
fn a_foreign_run_end_does_not_touch_the_watch(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", false, store());
    let mine = uuid::Uuid::new_v4();
    let other = uuid::Uuid::new_v4();
    let at = Instant::now() + Duration::from_secs(30);
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Sql;
        let id = app.tabs[app.active_tab].id;
        app.watch = Some(super::watch::Watch {
            ticker: 1,
            run_id: Some(mine),
            tab: id,
            sql: "SELECT 1".into(),
            connection: app.ws.key(),
            every_secs: 2,
            next_at: Some(at),
        });
        app.watch_run_ended(other, false, cx);
        app.watch_run_ended(other, true, cx);
        let watch = app.watch.as_ref().expect("watch still active");
        assert_eq!(watch.run_id, Some(mine));
        assert_eq!(watch.next_at, Some(at));
        assert!(app.messages.iter().all(|m| !m.contains("Watch stopped")));
    });
}

/// A repeat keeps the old grid until its first result set arrives.
#[gpui_kit::test]
fn a_repeat_keeps_the_old_rows_before_its_first_event(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", false, store());
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Sql;
        let generation = app.ws.pane.results_gen;
        app.ws.pane.table.update(cx, |table, cx| {
            let _ = table.delegate_mut().begin_result(
                0,
                "SELECT 1".into(),
                vec![nexql_desktop_engine::ColumnSchema::new("one", "int4")],
            );
            table.refresh(cx);
        });
        app.prepare_repeat_start();
        assert_eq!(
            app.ws.pane.results_gen, generation,
            "old results are not cleared yet"
        );
        assert!(app.ws.pane.edit_target.is_none());
        assert!(app.ws.pane.edit_blocked.contains("refresh"));
        assert!(
            app.ws.pane.table.read(cx).delegate().active().is_some(),
            "the old result set is still on screen"
        );
    });
}

/// The profile's own limit wins over the setting, and only READ stops a
/// statement early for the setting's: in WRITE it may change data.
#[gpui_kit::test]
fn the_row_limit_of_a_run_depends_on_profile_mode_and_kind(cx: &mut TestAppContext) {
    use super::query::{Origin, WatchRun};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", false, store());
    app.update(&mut cx, |app, _| {
        let limit =
            |app: &NexqlDesktopApp, origin, mode| app.row_limit_for(origin, mode, WatchRun::None);
        let (read, write) = (AccessMode::Read, AccessMode::Write);
        assert_eq!(limit(app, Origin::Editor, read), (Some(10_000), true));
        assert_eq!(limit(app, Origin::Editor, write), (Some(10_000), false));
        assert_eq!(limit(app, Origin::Explain, read), (None, false));
        assert_eq!(limit(app, Origin::Maintenance, write), (None, false));
        assert_eq!(
            app.row_limit_for(Origin::Editor, read, WatchRun::LoadMore(None)),
            (None, true)
        );
        app.ws.max_rows = Some(50);
        assert_eq!(limit(app, Origin::Editor, write), (Some(50), true));
        app.ws.max_rows = None;
        app.env.settings.default_row_limit = 0;
        assert_eq!(limit(app, Origin::Editor, read), (None, false));
    });
}

/// In WRITE a function is called for every row, though only the first ones are
/// shown. In READ the rest can be loaded.
#[gpui_kit::test]
fn a_row_limit_never_cuts_a_change_short_and_more_rows_can_be_loaded(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = format!(
        "default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\nmode = \"WRITE\"\n"
    );
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    wait_live(&mut cx, &app);
    app.update(&mut cx, |app, _| {
        app.active_rail = RailSection::Sql;
        app.ws.access_mode = AccessMode::Write;
    });
    let schema = format!("limit_{}", uuid::Uuid::new_v4().simple());
    run_and_wait(
        &mut cx,
        &app,
        &format!(
            "CREATE SCHEMA {schema}; CREATE TABLE {schema}.t (n int); \
             CREATE FUNCTION {schema}.add(i int) RETURNS int LANGUAGE sql AS \
             'INSERT INTO {schema}.t VALUES (i) RETURNING n';"
        ),
    );
    run_and_wait(
        &mut cx,
        &app,
        &format!("SELECT {schema}.add(g) FROM generate_series(1, 20000) g"),
    );
    let shown = |cx: &VisualTestContext| {
        app.read_with(cx, |app, cx| {
            let grid = app.ws.pane.table.read(cx).delegate();
            let set = grid.active().expect("a result");
            (grid.total_rows(), set.truncated_at)
        })
    };
    let messages = app.read_with(&cx, |app, _| app.messages.clone());
    assert_eq!(shown(&cx), (10_000, Some(10_000)), "{messages:?}");
    app.update(&mut cx, |app, cx| {
        assert!(app.cut_result(cx).is_none(), "not in WRITE");
    });

    app.update(&mut cx, |app, _| app.ws.access_mode = AccessMode::Read);
    run_and_wait(&mut cx, &app, &format!("SELECT count(*) FROM {schema}.t"));
    app.read_with(&cx, |app, cx| {
        let grid = app.ws.pane.table.read(cx).delegate();
        assert_eq!(grid.value(0, 0), Some(Some("20000".into())));
    });

    run_and_wait(
        &mut cx,
        &app,
        &format!("SELECT n FROM {schema}.t ORDER BY n"),
    );
    assert_eq!(shown(&cx), (10_000, Some(10_000)));
    draw(&mut cx);
    assert!(cx.debug_bounds("result-load-all").is_some());
    app.update(&mut cx, |app, cx| {
        app.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().set_sort(Some((0, true)));
            table.refresh(cx);
        });
        app.load_more_result(true, cx);
        let grid = app.ws.pane.table.read(cx).delegate();
        assert_eq!(grid.total_rows(), 10_000, "the old rows stay for now");
    });
    wait_until(&mut cx, &app, "all rows", |app, _| app.ws.running.is_none());
    assert_eq!(shown(&cx), (20_000, None));
    app.read_with(&cx, |app, cx| {
        let grid = app.ws.pane.table.read(cx).delegate();
        assert_eq!(grid.results().len(), 1);
        assert_eq!(grid.sort(), Some((0, true)));
    });

    // The other results of a script would be lost, so there is no button.
    run_and_wait(
        &mut cx,
        &app,
        &format!("SELECT 1; SELECT n FROM {schema}.t"),
    );
    app.update(&mut cx, |app, cx| assert!(app.cut_result(cx).is_none()));

    app.update(&mut cx, |app, _| app.ws.access_mode = AccessMode::Write);
    run_and_wait(&mut cx, &app, &format!("DROP SCHEMA {schema} CASCADE"));
}

// Coverage suites, one file per area so they can be written in parallel.
// Each file may use every helper above through `super::*`.
mod cov_access;
mod cov_ai;
mod cov_data;
mod cov_ddl;
mod cov_health;
mod cov_locks;
mod cov_notify;
mod cov_panes;
mod cov_query;
mod cov_settings;
mod cov_tools;
mod cov_tree;
mod cov_write_checks;

/// The text input's own bindings on macOS (gpui-base `input/base/state.rs`),
/// which a build elsewhere does not have.
fn mac_input_bindings() -> Vec<gpui_kit::KeyBinding> {
    use gpui_kit::KeyBinding;
    use gpui_kit::component::input::*;
    const INPUT: Option<&str> = Some("Input");
    vec![
        KeyBinding::new("ctrl-h", Backspace, INPUT),
        KeyBinding::new("ctrl-backspace", Backspace, INPUT),
        KeyBinding::new("cmd-backspace", DeleteToBeginningOfLine, INPUT),
        KeyBinding::new("ctrl-k", DeleteToEndOfLine, INPUT),
        KeyBinding::new("cmd-delete", DeleteToEndOfLine, INPUT),
        KeyBinding::new(
            "cmd-enter",
            Enter {
                secondary: true,
                shift: false,
            },
            INPUT,
        ),
        KeyBinding::new("ctrl-b", MoveLeft, INPUT),
        KeyBinding::new("ctrl-f", MoveRight, INPUT),
        KeyBinding::new("cmd-]", Indent, INPUT),
        KeyBinding::new("cmd-[", Outdent, INPUT),
        KeyBinding::new("ctrl-shift-a", SelectToStartOfLine, INPUT),
        KeyBinding::new("ctrl-shift-e", SelectToEndOfLine, INPUT),
        KeyBinding::new("cmd-a", SelectAll, INPUT),
        KeyBinding::new("cmd-c", Copy, INPUT),
        KeyBinding::new("cmd-x", Cut, INPUT),
        KeyBinding::new("cmd-v", Paste, INPUT),
        KeyBinding::new("ctrl-a", MoveHome, INPUT),
        KeyBinding::new("ctrl-e", MoveEnd, INPUT),
        KeyBinding::new("cmd-z", Undo, INPUT),
        KeyBinding::new("cmd-shift-z", Redo, INPUT),
        KeyBinding::new("cmd-.", ToggleCodeActions, INPUT),
        KeyBinding::new("cmd-f", Search, INPUT),
        KeyBinding::new("cmd-shift-f", Replace, INPUT),
    ]
}

#[gpui_kit::test]
fn on_a_mac_every_command_is_reached_past_the_inputs_own_keys(cx: &mut TestAppContext) {
    use crate::commands::{COMMANDS, RunCommand, apply_keymap, default_keymap, extra_keys};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    cx.update(|_, cx| cx.bind_keys(mac_input_bindings()));
    // Actions the input passes on when it has no use for them.
    let passes_on = ["Search", "Replace", "Enter", "Escape"];
    for preset in ["standard", "vim"] {
        for set in [KeySet::Cmd, KeySet::Ctrl] {
            app.update_in(&mut cx, |app, window, cx| {
                app.env.settings.keymap_preset = preset.into();
                app.vim.reset();
                app.editor.update(cx, |editor, cx| editor.focus(window, cx));
                cx.notify();
            });
            draw(&mut cx);
            let mut shadowed = Vec::new();
            cx.update(|window, cx| {
                let keymap = default_keymap(set);
                assert!(apply_keymap(&keymap, set, true, cx).is_empty());
                let stack = window.context_stack();
                assert!(stack.iter().any(|c| c.contains("Input")), "{stack:?}");
                let wanted = COMMANDS.iter().map(|c| (c.id, keymap[c.id].clone())).chain(
                    extra_keys(&keymap, set)
                        .into_iter()
                        .map(|(id, keys)| (id, keys.to_string())),
                );
                for (id, keys) in wanted {
                    let strokes: Vec<_> = keys
                        .split_whitespace()
                        .map(|k| gpui_kit::Keystroke::parse(Box::leak(k.into())).unwrap())
                        .collect();
                    for n in 1..=strokes.len() {
                        let (found, pending) = cx
                            .key_bindings()
                            .borrow()
                            .bindings_for_input(&strokes[..n], &stack);
                        let ok = if n < strokes.len() {
                            pending
                        } else {
                            found
                                .iter()
                                .find(|b| {
                                    let name = b.action().name();
                                    !passes_on.iter().any(|a| name.ends_with(&format!("::{a}")))
                                })
                                .and_then(|b| b.action().as_any().downcast_ref::<RunCommand>())
                                .is_some_and(|run| run.id == id)
                        };
                        if !ok {
                            let by: Vec<_> = found.iter().map(|b| b.action().name()).collect();
                            shadowed.push(format!("{id} ({keys}): {by:?}"));
                        }
                    }
                }
            });
            assert!(shadowed.is_empty(), "{preset} {set:?}: {shadowed:#?}");
        }
    }
}

#[gpui_kit::test]
fn a_terminal_gets_ctrl_keys_but_not_cmd_keys_on_a_mac(cx: &mut TestAppContext) {
    use crate::commands::{apply_keymap, default_keymap};
    let dir = tempfile::tempdir().unwrap();
    let (_app, mut cx) = open_bound_app(cx, dir.path());
    cx.update(|_, cx| {
        let stack = [
            gpui_kit::KeyContext::parse("NexqlWorkspace").unwrap(),
            gpui_kit::KeyContext::parse("PsqlTerminal").unwrap(),
        ];
        let runs = |cx: &gpui_kit::App, key: &'static str| {
            let stroke = gpui_kit::Keystroke::parse(key).unwrap();
            let map = cx.key_bindings();
            let (found, _) = map.borrow().bindings_for_input(&[stroke], &stack);
            !found.is_empty()
        };
        assert!(apply_keymap(&default_keymap(KeySet::Cmd), KeySet::Cmd, true, cx).is_empty());
        assert!(runs(cx, "cmd-k"), "Cmd+K opens the palette");
        assert!(!runs(cx, "ctrl-tab"), "psql's");
        assert!(apply_keymap(&default_keymap(KeySet::Ctrl), KeySet::Ctrl, true, cx).is_empty());
        assert!(!runs(cx, "ctrl-k"), "psql's");
    });
}

#[gpui_kit::test]
fn a_mac_user_from_before_is_offered_the_ctrl_keys_once(cx: &mut TestAppContext) {
    use super::toast::ToastAction;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let path = dir.path().join("config/settings.json");
    std::fs::write(&path, "{\n  // mine\n  \"onboarding_done\": true\n}\n").unwrap();
    // Act as the Mac: the defaults are the Cmd set.
    app.update(&mut cx, |app, cx| {
        app.mac = true;
        app.rebind_keys(cx);
        assert_eq!(app.keymap["run"], "super-enter");
        app.offer_ctrl_keys_once(cx);
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].actions, [ToastAction::UseCtrlKeys]);
        // Offers about connections come and go; this stays.
        app.clear_mode_offer();
        assert_eq!(app.toasts.len(), 1);
    });
    draw(&mut cx);
    cx.simulate_keystrokes("alt-1");
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        assert!(app.toasts.is_empty());
        assert_eq!(app.env.settings.mac_modifier, "ctrl");
        assert_eq!(app.keymap["run"], "ctrl-enter");
        app.offer_ctrl_keys_once(cx);
        assert!(app.toasts.is_empty(), "once");
    });
    assert_eq!(Settings::load(&path).0.mac_modifier, "ctrl");
    cx.simulate_keystrokes("ctrl-b");
    assert!(
        app.read_with(&cx, |app, _| !app.sidebar_open),
        "bound at once"
    );
}

#[gpui_kit::test]
fn the_shortcut_keys_row_is_for_macs_and_rebinds_at_once(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let show =
        |app: &mut NexqlDesktopApp, mac: bool, cx: &mut gpui_kit::Context<NexqlDesktopApp>| {
            app.mac = mac;
            app.rebind_keys(cx);
            app.active_rail = RailSection::Settings;
            app.settings_page = super::settings_view::SettingsPage::Editor;
            cx.notify();
        };
    app.update(&mut cx, |app, cx| show(app, false, cx));
    draw(&mut cx);
    assert!(cx.debug_bounds("mac-modifier-btn-1").is_none());

    app.update(&mut cx, |app, cx| show(app, true, cx));
    app.update_in(&mut cx, |app, window, cx| app.open_new_window(window, cx));
    cx.run_until_parked();
    let other = cx.update(|_, cx| super::windows::others(u64::MAX, cx))[1]
        .1
        .clone();
    cx.update(|_, cx| {
        other.update(cx, |other, cx| {
            other.mac = true;
            other.rebind_keys(cx);
            assert_eq!(other.keymap["palette"], "super-k");
        })
    });
    draw(&mut cx);
    for (button, run) in [
        ("mac-modifier-btn-1", "ctrl-enter"),
        ("mac-modifier-btn-0", "super-enter"),
    ] {
        let at = cx.debug_bounds(button).expect(button).center();
        cx.simulate_click(at, Default::default());
        cx.run_until_parked();
        draw(&mut cx);
        app.read_with(&cx, |app, _| assert_eq!(app.keymap["run"], run));
        cx.update(|_, cx| assert_eq!(other.read(cx).keymap["run"], run));
    }
}

#[gpui_kit::test]
fn explorer_drag_and_drop_into_sql_editor_and_chat(cx: &mut TestAppContext) {
    use crate::drag_drop::ExplorerDrag;
    use crate::scripts::ChildKind;
    use nexql_desktop_engine::{DbObject, ObjectKind};

    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    draw(&mut cx);

    let orders = DbObject {
        oid: 101,
        schema: "public".into(),
        name: "orders".into(),
        kind: ObjectKind::Table,
        row_estimate: Some(50),
        arguments: None,
        from_extension: false,
    };

    // Drop a table into an empty SQL workspace -> opens a new tab.
    app.update_in(&mut cx, |app, window, cx| {
        app.tabs.clear();
        app.drop_into_sql_editor(&ExplorerDrag::Object(orders.clone()), window, cx);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].sql, r#""public"."orders""#);
        assert_eq!(app.editor.read(cx).value().as_ref(), r#""public"."orders""#);
    });

    // Drop a column after an identifier -> inserts with smart leading space.
    app.update_in(&mut cx, |app, window, cx| {
        app.editor.update(cx, |e, cx| {
            e.set_value("SELECT", window, cx);
            e.set_selected_range(6..6, cx);
        });
        app.drop_into_sql_editor(
            &ExplorerDrag::Part {
                object: orders.clone(),
                kind: ChildKind::Column,
                name: "user_id".into(),
                detail: "bigint".into(),
            },
            window,
            cx,
        );
        assert_eq!(app.editor.read(cx).value().as_ref(), r#"SELECT "user_id""#);
        assert_eq!(app.tabs[0].sql, r#"SELECT "user_id""#);
    });

    // Drop a schema and saved query into SQL editor.
    app.update_in(&mut cx, |app, window, cx| {
        app.editor.update(cx, |e, cx| {
            e.set_value("SET search_path TO ", window, cx);
            let len = e.value().len();
            e.set_selected_range(len..len, cx);
        });
        app.drop_into_sql_editor(
            &ExplorerDrag::Schema {
                name: "sales".into(),
            },
            window,
            cx,
        );
        assert_eq!(
            app.editor.read(cx).value().as_ref(),
            r#"SET search_path TO "sales""#
        );
    });

    // Drop a table and column into AI chat -> attaches mention and inserts @label.
    app.update_in(&mut cx, |app, window, cx| {
        app.ai_drawer_open = true;
        app.ai.prompt_input.update(cx, |input, cx| {
            input.set_value("explain", window, cx);
            let len = input.value().len();
            input.set_selected_range(len..len, cx);
        });
        app.drop_into_chat(&ExplorerDrag::Object(orders.clone()), window, cx);
        assert!(app.ai.mentions.iter().any(|m| m.label == "public.orders"));
        let prompt = app.ai.prompt_input.read(cx).value().to_string();
        assert!(prompt.contains("@public.orders"), "prompt was: {prompt}");
        let (ctx_items, kept) = app.chat_context(&prompt, "");
        assert!(kept.contains(&"public.orders".to_string()));
        assert!(ctx_items.iter().any(|i| i.label == "public.orders"));

        // Dropping the same object again does not duplicate the mention.
        let count_before = app.ai.mentions.len();
        app.drop_into_chat(&ExplorerDrag::Object(orders), window, cx);
        assert_eq!(app.ai.mentions.len(), count_before);
    });
}

#[gpui_kit::test]
fn vscode_editor_keystrokes_in_sql_editor(cx: &mut TestAppContext) {
    use gpui_kit::{Keystroke, Modifiers};

    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    draw(&mut cx);

    // Focus SQL editor.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_tab(
            None,
            "SELECT name FROM users\nWHERE id = 1".into(),
            window,
            cx,
        );
    });
    draw(&mut cx);

    // Up on first line -> offset 0; Down on last line -> len.
    app.update_in(&mut cx, |app, window, cx| {
        app.editor
            .update(cx, |e, cx| e.set_selected_range(10..10, cx));
        let up = Keystroke {
            modifiers: Modifiers::none(),
            key: "up".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&up, window, cx));
        assert_eq!(app.editor.read(cx).cursor(), 0);

        let len = app.editor.read(cx).value().len();
        app.editor
            .update(cx, |e, cx| e.set_selected_range(len - 3..len - 3, cx));
        let down = Keystroke {
            modifiers: Modifiers::none(),
            key: "down".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&down, window, cx));
        assert_eq!(app.editor.read(cx).cursor(), len);
    });

    // Surround selection with single quotes keeps inner text selected.
    app.update_in(&mut cx, |app, window, cx| {
        app.editor
            .update(cx, |e, cx| e.set_selected_range(7..11, cx)); // `name`
        let quote = Keystroke {
            modifiers: Modifiers::none(),
            key: "'".into(),
            key_char: Some("'".into()),
        };
        assert!(app.editor_vscode_keystroke(&quote, window, cx));
        let text = app.editor.read(cx).value().to_string();
        assert_eq!(text, "SELECT 'name' FROM users\nWHERE id = 1");
        assert_eq!(app.editor.read(cx).selected_range(), 8..12);
    });

    // Surround with parentheses.
    app.update_in(&mut cx, |app, window, cx| {
        app.editor
            .update(cx, |e, cx| e.set_selected_range(7..13, cx)); // `'name'`
        let paren = Keystroke {
            modifiers: Modifiers::none(),
            key: "(".into(),
            key_char: Some("(".into()),
        };
        assert!(app.editor_vscode_keystroke(&paren, window, cx));
        let text = app.editor.read(cx).value().to_string();
        assert_eq!(text, "SELECT ('name') FROM users\nWHERE id = 1");
        assert_eq!(app.editor.read(cx).selected_range(), 8..14);
    });

    // Smart Home toggles between first non-whitespace and col 0.
    app.update_in(&mut cx, |app, window, cx| {
        app.editor.update(cx, |e, cx| {
            e.set_value("    SELECT 1", window, cx);
            e.set_selected_range(12..12, cx);
        });
        let home = Keystroke {
            modifiers: Modifiers::none(),
            key: "home".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&home, window, cx));
        assert_eq!(app.editor.read(cx).cursor(), 4);
        assert!(app.editor_vscode_keystroke(&home, window, cx));
        assert_eq!(app.editor.read(cx).cursor(), 0);
    });

    // Alt+Down moves line down, Shift+Alt+Down duplicates line, Shift+Alt+A toggles block comment.
    app.update_in(&mut cx, |app, window, cx| {
        app.editor.update(cx, |e, cx| {
            e.set_value("one\ntwo", window, cx);
            e.set_selected_range(0..3, cx);
        });
        let alt_down = Keystroke {
            modifiers: Modifiers::alt(),
            key: "down".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&alt_down, window, cx));
        assert_eq!(app.editor.read(cx).value().as_ref(), "two\none");

        let dup_down = Keystroke {
            modifiers: Modifiers {
                alt: true,
                shift: true,
                ..Default::default()
            },
            key: "down".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&dup_down, window, cx));
        assert_eq!(app.editor.read(cx).value().as_ref(), "two\none\none");

        app.editor
            .update(cx, |e, cx| e.set_selected_range(0..3, cx));
        let block = Keystroke {
            modifiers: Modifiers {
                alt: true,
                shift: true,
                ..Default::default()
            },
            key: "a".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&block, window, cx));
        assert_eq!(app.editor.read(cx).value().as_ref(), "/* two */\none\none");
    });

    // Ctrl+D adds next occurrence; Ctrl+Shift+L selects all occurrences.
    app.update_in(&mut cx, |app, window, cx| {
        app.editor.update(cx, |e, cx| {
            e.set_value("id, id, id", window, cx);
            e.set_selected_range(1..1, cx);
        });
        let ctrl_d = Keystroke {
            modifiers: if cfg!(target_os = "macos") {
                Modifiers::command()
            } else {
                Modifiers::control()
            },
            key: "d".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&ctrl_d, window, cx));
        assert_eq!(app.editor.read(cx).selections().len(), 1);
        assert_eq!(app.editor.read(cx).selected_range(), 0..2);

        assert!(app.editor_vscode_keystroke(&ctrl_d, window, cx));
        assert_eq!(app.editor.read(cx).selections().len(), 2);

        let select_all_occ = Keystroke {
            modifiers: Modifiers {
                control: !cfg!(target_os = "macos"),
                platform: cfg!(target_os = "macos"),
                shift: true,
                ..Default::default()
            },
            key: "l".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&select_all_occ, window, cx));
        assert_eq!(app.editor.read(cx).selections().len(), 3);
    });
}

#[gpui_kit::test]
fn qol_tabs_editor_shortcuts_and_theme_cycle(cx: &mut TestAppContext) {
    use gpui_kit::{ClipboardItem, Keystroke, Modifiers};

    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    draw(&mut cx);

    // Quick-jump tabs with Ctrl+1 / Ctrl+2 / Ctrl+9 and reopen closed tab.
    app.update_in(&mut cx, |app, window, cx| {
        app.tabs.clear();
        app.open_tab(Some("one.sql".into()), "SELECT 1".into(), window, cx);
        app.open_tab(Some("two.sql".into()), "SELECT 2".into(), window, cx);
        app.open_tab(Some("three.sql".into()), "SELECT 3".into(), window, cx);
        assert_eq!(app.active_tab, 2);

        let primary = if cfg!(target_os = "macos") {
            Modifiers::command()
        } else {
            Modifiers::control()
        };
        let jump_1 = Keystroke {
            modifiers: primary,
            key: "1".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&jump_1, window, cx));
        assert_eq!(app.active_tab, 0);

        let jump_9 = Keystroke {
            modifiers: primary,
            key: "9".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&jump_9, window, cx));
        assert_eq!(app.active_tab, 2);

        app.close_tab(2, window, cx);
        assert_eq!(app.tabs.len(), 2);
        app.reopen_closed_tab(window, cx);
        assert_eq!(app.tabs.len(), 3);
        assert_eq!(app.tabs[2].title, "three.sql");
    });

    // Matching bracket (Ctrl+Shift+\), Transform Case (Shift+Alt+U/L), Paste as IN list (Shift+Alt+V).
    app.update_in(&mut cx, |app, window, cx| {
        app.editor.update(cx, |e, cx| {
            e.set_value("select coalesce(a, ')') from t", window, cx);
            e.set_selected_range(15..15, cx);
        });
        let bracket = Keystroke {
            modifiers: Modifiers {
                control: !cfg!(target_os = "macos"),
                platform: cfg!(target_os = "macos"),
                shift: true,
                ..Default::default()
            },
            key: "\\".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&bracket, window, cx));
        assert_eq!(app.editor.read(cx).cursor(), 22);

        app.editor
            .update(cx, |e, cx| e.set_selected_range(0..6, cx));
        let upper = Keystroke {
            modifiers: Modifiers {
                alt: true,
                shift: true,
                ..Default::default()
            },
            key: "u".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&upper, window, cx));
        assert_eq!(
            app.editor.read(cx).value().as_ref(),
            "SELECT coalesce(a, ')') from t"
        );

        let lower = Keystroke {
            modifiers: Modifiers {
                alt: true,
                shift: true,
                ..Default::default()
            },
            key: "l".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&lower, window, cx));
        assert_eq!(
            app.editor.read(cx).value().as_ref(),
            "select coalesce(a, ')') from t"
        );

        cx.write_to_clipboard(ClipboardItem::new_string("alice\nbob\nO'Brien".into()));
        app.editor
            .update(cx, |e, cx| e.set_value("WHERE name IN ", window, cx));
        let len = app.editor.read(cx).value().len();
        app.editor
            .update(cx, |e, cx| e.set_selected_range(len..len, cx));
        let paste_in = Keystroke {
            modifiers: Modifiers {
                alt: true,
                shift: true,
                ..Default::default()
            },
            key: "v".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&paste_in, window, cx));
        assert_eq!(
            app.editor.read(cx).value().as_ref(),
            "WHERE name IN ('alice', 'bob', 'O''Brien')"
        );
    });

    // Quick theme mode cycle: Auto -> opposite fixed -> other fixed -> Auto.
    app.update(&mut cx, |app, cx| {
        app.set_follow_system_theme(true, cx);
        assert!(app.env.settings.follows_system_theme());
        let was_dark = app.palette.kind.is_dark();

        app.cycle_theme_mode(cx);
        assert!(!app.env.settings.follows_system_theme());
        assert_ne!(app.palette.kind.is_dark(), was_dark);

        // Cycle again until back in Auto (at most 2 steps).
        if !app.env.settings.follows_system_theme() {
            app.cycle_theme_mode(cx);
        }
        if !app.env.settings.follows_system_theme() {
            app.cycle_theme_mode(cx);
        }
        assert!(app.env.settings.follows_system_theme());
    });
}

#[gpui_kit::test]
fn qol_batch_two(cx: &mut TestAppContext) {
    use crate::drag_drop::ExplorerDrag;
    use crate::grid::{cell_hover_preview, column_quick_stats};
    use gpui_kit::{Keystroke, Modifiers};

    // Pure grid helpers.
    assert_eq!(
        column_quick_stats(&[Some("10".into()), Some("20".into()), None]).as_deref(),
        Some("2 vals · Sum 30 · Avg 15 · Min 10 · Max 20 · 1 nulls")
    );
    assert_eq!(
        column_quick_stats(&[Some("a".into()), Some("b".into()), Some("a".into())]).as_deref(),
        Some("3 vals · 2 unique")
    );
    assert!(
        cell_hover_preview(r#"{"a":1}"#, "jsonb")
            .unwrap()
            .contains('\n')
    );
    assert!(
        cell_hover_preview("2026-01-01T12:00:00Z", "timestamptz")
            .unwrap()
            .contains("UTC:")
    );

    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    draw(&mut cx);

    // Tab rename & reorder.
    app.update_in(&mut cx, |app, window, cx| {
        app.tabs.clear();
        app.open_tab(Some("first.sql".into()), "SELECT 1".into(), window, cx);
        app.open_tab(Some("second.sql".into()), "SELECT 2".into(), window, cx);
        app.open_tab(Some("third.sql".into()), "SELECT 3".into(), window, cx);
        assert_eq!(app.active_tab, 2);

        app.start_tab_rename(1, window, cx);
        app.tab_rename_input
            .update(cx, |input, cx| input.set_value("renamed.sql", window, cx));
        app.commit_tab_rename(cx);
        assert_eq!(app.tabs[1].title, "renamed.sql");

        app.reorder_tab(2, 0, cx);
        assert_eq!(app.tabs[0].title, "third.sql");
        assert_eq!(app.active_tab, 0);
    });

    // Sort/dedup lines & expand/shrink selection.
    app.update_in(&mut cx, |app, window, cx| {
        app.editor.update(cx, |e, cx| {
            e.set_value("c\na\nb\na", window, cx);
            e.set_selected_range(0..7, cx);
            e.focus(window, cx);
        });
        let sort_dedup = Keystroke {
            modifiers: Modifiers {
                alt: true,
                shift: true,
                ..Default::default()
            },
            key: "d".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&sort_dedup, window, cx));
        assert_eq!(app.editor.read(cx).value().as_ref(), "a\nb\nc");

        app.editor.update(cx, |e, cx| {
            e.set_value("SELECT (foo + bar) FROM t", window, cx);
            e.set_selected_range(9..9, cx);
        });
        let expand = Keystroke {
            modifiers: Modifiers {
                alt: true,
                shift: true,
                ..Default::default()
            },
            key: "right".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&expand, window, cx));
        assert_eq!(app.editor.read(cx).selected_range(), 8..11); // `foo`
        let shrink = Keystroke {
            modifiers: Modifiers {
                alt: true,
                shift: true,
                ..Default::default()
            },
            key: "left".into(),
            key_char: None,
        };
        assert!(app.editor_vscode_keystroke(&shrink, window, cx));
        assert_eq!(app.editor.read(cx).selected_range(), 9..9);
    });

    // Live theme preview reverts cleanly without modifying settings.
    app.update(&mut cx, |app, cx| {
        let original = app.palette.id.clone();
        app.preview_theme("nexql-ember-day", cx);
        assert_eq!(app.palette.id, "nexql-ember-day");
        app.clear_theme_preview(cx);
        assert_eq!(app.palette.id, original);
    });

    // QueryError drop into NexQL Bot attaches context.
    app.update_in(&mut cx, |app, window, cx| {
        app.drop_into_chat(
            &ExplorerDrag::QueryError {
                message: "relation does not exist".into(),
                sql: "SELECT * FROM nope".into(),
            },
            window,
            cx,
        );
        assert!(app.ai.mentions.iter().any(|m| m.label == "query-error"));
    });
}

#[gpui_kit::test]
fn qol_batch_three(cx: &mut TestAppContext) {
    use crate::drag_drop::ExplorerDrag;

    let dir = tempfile::tempdir().unwrap();
    let st = store();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, st.clone());
    draw(&mut cx);

    // Persisted favorites and recents round-trip via Workspace.
    app.update_in(&mut cx, |app, _, _| {
        app.ws.profile = Some("local".into());
        app.ws.favorites.insert(("public".into(), "orders".into()));
        let pk = app.ws.persist_key().unwrap();
        crate::connection_marks::save_favorites(&st, &pk, &app.ws.favorites).unwrap();
        app.ws
            .recent_objects
            .push(("public".into(), "users".into()));
        crate::connection_marks::save_recents(&st, &pk, &app.ws.recent_objects).unwrap();

        app.ws.favorites.clear();
        app.ws.recent_objects.clear();
        app.ws.load_explorer_prefs(&st);
        assert!(
            app.ws
                .favorites
                .contains(&("public".into(), "orders".into()))
        );
        assert_eq!(
            app.ws.recent_objects,
            vec![("public".into(), "users".into())]
        );
    });

    // ResultCell drop into NexQL Bot attaches row context.
    app.update_in(&mut cx, |app, window, cx| {
        app.drop_into_chat(
            &ExplorerDrag::ResultCell {
                column: "email".into(),
                value: "a@b.com".into(),
                row_json: r#"{"email":"a@b.com"}"#.into(),
                row_num: 2,
            },
            window,
            cx,
        );
        assert!(app.ai.mentions.iter().any(|m| m.label == "row-2.email"));
    });

    // Opening Shortcuts (F1) renders built-in editor shortcuts without panicking.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_shortcuts(window, cx);
    });
    draw(&mut cx);
}

#[gpui_kit::test]
fn changelog_auto_opens_on_new_version_and_opens_from_palette(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let st = Arc::new(StateStore::open_in_memory(PrivacyMode::Standard).unwrap());
    let _ = crate::first_run::mark_read_mode_explained(&st);
    crate::first_run::mark_changelog_seen(&st, "0.3.0").unwrap();

    let (app, mut cx) = open_app(cx, dir.path(), "", true, st.clone());
    app.read_with(&cx, |app, _| {
        assert!(app.changelog_open, "should auto-open after upgrade");
    });
    assert_eq!(
        crate::first_run::last_seen_version(&st).as_deref(),
        Some(crate::updater::CURRENT_VERSION)
    );
    draw(&mut cx);

    // Closing hides it.
    app.update(&mut cx, |app, cx| app.close_changelog(cx));
    app.read_with(&cx, |app, _| assert!(!app.changelog_open));

    // Reopening from palette works on demand, and CloseOverlay closes it.
    app.update_in(&mut cx, |app, window, cx| {
        app.execute_palette_action(crate::palette::PaletteAction::OpenChangelog, window, cx);
        assert!(app.changelog_open);
        app.changelog_search_input
            .update(cx, |input, cx| input.set_value("dry run", window, cx));
        app.changelog_category = crate::changelog::CategoryFilter::New;
        cx.notify();
    });
    draw(&mut cx);

    // Jumping to a linked feature closes What's New and opens the target page.
    app.update_in(&mut cx, |app, window, cx| {
        app.jump_to_changelog_link(
            crate::palette::PaletteAction::OpenSettingsPage("appearance"),
            window,
            cx,
        );
        assert!(!app.changelog_open);
        assert_eq!(app.active_rail, RailSection::Settings);
    });

    app.update_in(&mut cx, |app, window, cx| {
        app.execute_palette_action(crate::palette::PaletteAction::OpenChangelog, window, cx);
        assert!(app.changelog_open);
        app.execute_palette_action(crate::palette::PaletteAction::CloseOverlay, window, cx);
        assert!(!app.changelog_open);
    });
}

#[gpui_kit::test]
fn ctrl_click_on_a_table_name_opens_its_object_page(cx: &mut TestAppContext) {
    use nexql_desktop_engine::{CatalogColumn, DbObject, ObjectKind};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let sql = "SELECT * FROM orders";
    let orders = DbObject {
        oid: 7,
        schema: "public".into(),
        name: "orders".into(),
        kind: ObjectKind::Table,
        row_estimate: None,
        arguments: None,
        from_extension: false,
    };
    app.update_in(&mut cx, |app, window, cx| {
        {
            let mut index = app.ws.schema_index.borrow_mut();
            index.objects.push(orders);
            index.columns.push(CatalogColumn {
                schema: "public".into(),
                table: "orders".into(),
                name: "id".into(),
                type_name: "bigint".into(),
            });
        }
        app.editor.update(cx, |editor, cx| {
            editor.set_value(sql, window, cx);
        });
    });
    draw(&mut cx);
    let start = sql.find("orders").unwrap();
    let center = app.read_with(&cx, |app, cx| {
        app.editor
            .read(cx)
            .range_to_bounds(&(start..start + "orders".len()))
            .expect("the table name is laid out")
            .center()
    });
    // On macOS an inactive window's clicks take the keys held on the real
    // keyboard instead of the ones the click carries.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let secondary = cx.update(|_, cx| gpui_kit::Modifiers::secondary_key(cx));

    // A plain click only places the caret.
    cx.simulate_mouse_move(center, None, gpui_kit::Modifiers::none());
    cx.run_until_parked();
    cx.simulate_click(center, gpui_kit::Modifiers::none());
    cx.run_until_parked();
    draw(&mut cx);
    assert!(
        app.read_with(&cx, |app, _| app.ws.selected_object.is_none()),
        "a plain click does not open the object page"
    );

    // Ctrl/Cmd+click opens the table's object page.
    cx.simulate_mouse_move(center, None, secondary);
    cx.run_until_parked();
    cx.simulate_click(center, secondary);
    cx.run_until_parked();
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert_eq!(
            app.ws.selected_object.as_ref().map(|o| o.oid),
            Some(7),
            "the table was opened"
        );
        assert!(app.panel_open);
        assert_eq!(app.active_result_tab, ResultTab::Object);
    });
}

#[gpui_kit::test]
fn join_conditions_open_completion_after_a_space(cx: &mut TestAppContext) {
    use nexql_desktop_engine::{CatalogColumn, DbObject, ForeignKeyEdge, ObjectKind};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    app.update_in(&mut cx, |app, _, _| {
        let mut index = app.ws.schema_index.borrow_mut();
        index.objects.push(DbObject {
            oid: 1,
            schema: "public".into(),
            name: "orders".into(),
            kind: ObjectKind::Table,
            row_estimate: None,
            arguments: None,
            from_extension: false,
        });
        index.objects.push(DbObject {
            oid: 2,
            schema: "public".into(),
            name: "customers".into(),
            kind: ObjectKind::Table,
            row_estimate: None,
            arguments: None,
            from_extension: false,
        });
        index.columns.push(CatalogColumn {
            schema: "public".into(),
            table: "orders".into(),
            name: "customer_id".into(),
            type_name: "bigint".into(),
        });
        index.columns.push(CatalogColumn {
            schema: "public".into(),
            table: "customers".into(),
            name: "id".into(),
            type_name: "bigint".into(),
        });
        index.foreign_keys.push(ForeignKeyEdge {
            constraint_name: "orders_customer_id_fkey".into(),
            from_schema: "public".into(),
            from_table: "orders".into(),
            from_column: "customer_id".into(),
            to_schema: "public".into(),
            to_table: "customers".into(),
            to_column: "id".into(),
        });
    });

    // A space outside a JOIN gives no popup.
    cx.simulate_input("SELECT ");
    cx.run_until_parked();
    app.read_with(&cx, |app, cx| {
        assert!(
            !app.editor.read(cx).completion_menu_state().open,
            "no suggestions after SELECT "
        );
    });

    app.update_in(&mut cx, |app, window, cx| {
        app.editor.update(cx, |editor, cx| {
            editor.set_value("", window, cx);
            editor.focus(window, cx);
        });
    });
    draw(&mut cx);

    // A space after ON opens the popup with the foreign-key condition.
    cx.simulate_input("SELECT * FROM orders o JOIN customers c ON ");
    cx.run_until_parked();
    app.read_with(&cx, |app, cx| {
        let state = app.editor.read(cx).completion_menu_state();
        assert!(state.open, "join conditions open the completion menu");
        let labels: Vec<&str> = state.items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["o.customer_id = c.id"], "{labels:?}");
    });
}

#[gpui_kit::test]
fn block_selection_shift_arrows_copies_and_drops_on_sort_and_new_run(cx: &mut TestAppContext) {
    use gpui_kit::Focusable as _;
    use nexql_desktop_engine::ColumnSchema;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let schema = vec![
        ColumnSchema::new("id", "int4"),
        ColumnSchema::new("name", "text"),
    ];
    value_panel_grid(
        &app,
        &mut cx,
        schema,
        vec![
            vec![Some("1".into()), Some("Ada".into())],
            vec![Some("2".into()), Some("Bob".into())],
        ],
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.active_result_tab = ResultTab::Results;
        app.panel_open = true;
        app.ws.pane.table.update(cx, |table, cx| {
            table.focus_handle(cx).focus(window, cx);
            table.set_selected_cell(0, 0, cx);
        });
    });
    draw(&mut cx);
    cx.simulate_keystrokes("shift-down shift-right");
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.ws.pane.table.read(cx).delegate().block_size(), (2, 2));
    });
    cx.simulate_keystrokes(&on_platform("ctrl-c"));
    draw(&mut cx);
    let copied = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
    assert_eq!(copied, "1\tAda\n2\tBob");

    // Everything is selected, whichever cell was selected before.
    app.update(&mut cx, |app, cx| {
        app.ws
            .pane
            .table
            .update(cx, |table, cx| table.set_selected_cell(1, 1, cx));
    });
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        assert!(app.ws.pane.table.read(cx).delegate().block().is_none());
    });
    cx.simulate_keystrokes(&on_platform("ctrl-a"));
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        let table = app.ws.pane.table.read(cx);
        assert_eq!(table.delegate().block_size(), (2, 2));
        assert_eq!(table.selected_cell(), Some((1, 1)));
    });

    // Sorting drops the block.
    app.update(&mut cx, |app, cx| {
        app.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().set_sort(Some((0, false)));
            table.refresh(cx);
            cx.notify();
        });
    });
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        assert!(app.ws.pane.table.read(cx).delegate().block().is_none());
    });

    // A new run drops it too.
    app.update_in(&mut cx, |app, window, cx| {
        app.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().set_block((0, 0), (1, 1));
            cx.notify();
        });
        let _ = window;
        app.reset_results(cx);
    });
    app.read_with(&cx, |app, cx| {
        assert!(app.ws.pane.table.read(cx).delegate().block().is_none());
    });
}

#[gpui_kit::test]
fn find_in_results_selects_the_second_match_on_f3(cx: &mut TestAppContext) {
    use gpui_kit::Focusable as _;
    use nexql_desktop_engine::ColumnSchema;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let schema = vec![
        ColumnSchema::new("id", "int4"),
        ColumnSchema::new("name", "text"),
    ];
    value_panel_grid(
        &app,
        &mut cx,
        schema,
        vec![
            vec![Some("1".into()), Some("apple".into())],
            vec![Some("2".into()), Some("banana".into())],
            vec![Some("3".into()), Some("apricot".into())],
        ],
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.active_result_tab = ResultTab::Results;
        app.panel_open = true;
        app.ws.pane.table.update(cx, |table, cx| {
            table.focus_handle(cx).focus(window, cx);
            table.set_selected_cell(0, 0, cx);
        });
    });
    draw(&mut cx);
    cx.simulate_keystrokes(&on_platform("ctrl-f"));
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        let bar = app.find.as_ref().expect("find bar");
        assert!(bar.open);
        assert_eq!(bar.target, super::find_bar::FindTarget::Results);
        assert!(!bar.replace_open);
        assert_eq!(bar.label(), "No results");
        let _ = cx;
    });
    cx.simulate_input("ap");
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        let bar = app.find.as_ref().expect("find bar");
        assert_eq!(bar.label(), "1 of 2");
        assert_eq!(app.ws.pane.selected_cell, Some((0, 1)));
        let _ = cx;
    });
    cx.simulate_keystrokes("f3");
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        let bar = app.find.as_ref().expect("find bar");
        assert_eq!(bar.label(), "2 of 2");
        assert_eq!(app.ws.pane.selected_cell, Some((2, 1)));
        let _ = cx;
    });
    cx.simulate_keystrokes("escape");
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert!(!app.find.as_ref().expect("find bar").open);
    });
    cx.update(|window, cx| {
        app.read_with(cx, |app, cx| {
            assert!(app.ws.pane.table.focus_handle(cx).is_focused(window));
        });
    });
}

fn grid_cell_center(
    cx: &mut VisualTestContext,
    row: usize,
    col: usize,
) -> gpui_kit::Point<gpui_kit::Pixels> {
    let selector: &'static str = match (row, col) {
        (0, 0) => "cell-0-0",
        (1, 1) => "cell-1-1",
        (0, 2) => "cell-0-2",
        (1, 0) => "cell-1-0",
        _ => panic!("add the selector for cell {row},{col}"),
    };
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("cell {row},{col} is drawn"))
        .center()
}

#[gpui_kit::test]
fn grid_mouse_drag_selects_block_and_shift_click_extends(cx: &mut TestAppContext) {
    use gpui_kit::{Focusable as _, Modifiers, MouseButton};
    use nexql_desktop_engine::ColumnSchema;

    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let schema = vec![
        ColumnSchema::new("id", "int4"),
        ColumnSchema::new("name", "text"),
        ColumnSchema::new("note", "text"),
    ];
    value_panel_grid(
        &app,
        &mut cx,
        schema,
        vec![
            vec![Some("1".into()), Some("Ada".into()), Some("a".into())],
            vec![Some("2".into()), Some("Bob".into()), Some("b".into())],
        ],
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.active_result_tab = ResultTab::Results;
        app.panel_open = true;
        app.ws.pane.table.update(cx, |table, cx| {
            table.refresh(cx);
            table.focus_handle(cx).focus(window, cx);
            table.set_selected_cell(0, 0, cx);
        });
    });
    draw(&mut cx);
    cx.run_until_parked();
    draw(&mut cx);

    // Shift+click extends from the selected cell.
    let target = grid_cell_center(&mut cx, 1, 1);
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    cx.simulate_mouse_down(target, MouseButton::Left, shift);
    cx.simulate_mouse_up(target, MouseButton::Left, shift);
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        let delegate = app.ws.pane.table.read(cx).delegate();
        let block = delegate.block().expect("Shift+click extends a block");
        assert_eq!((block.anchor_row, block.anchor_col), (0, 0));
        assert_eq!((block.lead_row, block.lead_col), (1, 1));
    });

    // A drag from an unselected cell selects that cell as the anchor.
    app.update_in(&mut cx, |app, _, cx| {
        app.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().clear_block();
            table.set_selected_cell(0, 0, cx);
        });
    });
    draw(&mut cx);
    cx.run_until_parked();
    draw(&mut cx);
    let start = grid_cell_center(&mut cx, 0, 2);
    let end = grid_cell_center(&mut cx, 1, 0);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    draw(&mut cx);
    cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::none());
    draw(&mut cx);
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    draw(&mut cx);
    cx.run_until_parked();
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        let table = app.ws.pane.table.read(cx);
        let block = table.delegate().block().expect("the drag selected a block");
        assert_eq!((block.anchor_row, block.anchor_col), (0, 2));
        assert_eq!((block.lead_row, block.lead_col), (1, 0));
        assert_eq!(table.selected_cell(), Some((0, 2)));
        assert_eq!(app.ws.pane.selected_cell, Some((0, 2)));
    });

    // A plain arrow goes back to one cell.
    cx.simulate_keystrokes("left");
    draw(&mut cx);
    cx.run_until_parked();
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        assert!(app.ws.pane.table.read(cx).delegate().block().is_none());
    });
}

#[gpui_kit::test]
fn drag_from_selected_grid_cell_still_drops_into_editor(cx: &mut TestAppContext) {
    use gpui_kit::{Focusable as _, Modifiers, MouseButton};
    use nexql_desktop_engine::ColumnSchema;

    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let schema = vec![
        ColumnSchema::new("id", "int4"),
        ColumnSchema::new("name", "text"),
    ];
    value_panel_grid(
        &app,
        &mut cx,
        schema,
        vec![
            vec![Some("1".into()), Some("Ada".into())],
            vec![Some("2".into()), Some("Bob".into())],
        ],
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.active_result_tab = ResultTab::Results;
        app.panel_open = true;
        app.editor.update(cx, |editor, cx| {
            editor.set_value("", window, cx);
        });
        app.ws.pane.table.update(cx, |table, cx| {
            table.refresh(cx);
            table.focus_handle(cx).focus(window, cx);
            table.set_selected_cell(0, 0, cx);
        });
    });
    draw(&mut cx);
    cx.run_until_parked();
    draw(&mut cx);
    let start = grid_cell_center(&mut cx, 0, 0);
    let drop_at = cx.update(|window, _| {
        let size = window.bounds().size;
        gpui_kit::point(size.width * 0.5, size.height * 0.25)
    });
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    draw(&mut cx);
    cx.simulate_mouse_move(drop_at, Some(MouseButton::Left), Modifiers::none());
    draw(&mut cx);
    cx.simulate_mouse_up(drop_at, MouseButton::Left, Modifiers::none());
    draw(&mut cx);
    cx.run_until_parked();
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        assert!(app.ws.pane.table.read(cx).delegate().block().is_none());
        assert!(
            app.editor.read(cx).value().contains('1'),
            "editor was: {:?}",
            app.editor.read(cx).value()
        );
    });
}

#[gpui_kit::test]
fn escape_with_nothing_selected_reaches_close_overlay(cx: &mut TestAppContext) {
    use gpui_kit::Focusable as _;
    use nexql_desktop_engine::ColumnSchema;

    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    let schema = vec![
        ColumnSchema::new("id", "int4"),
        ColumnSchema::new("name", "text"),
    ];
    value_panel_grid(
        &app,
        &mut cx,
        schema,
        vec![vec![Some("1".into()), Some("Ada".into())]],
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.active_result_tab = ResultTab::Results;
        app.panel_open = true;
        app.changelog_open = true;
        app.ws.pane.table.update(cx, |table, cx| {
            table.clear_selection(cx);
            table.focus_handle(cx).focus(window, cx);
        });
    });
    draw(&mut cx);
    cx.run_until_parked();
    draw(&mut cx);
    cx.simulate_keystrokes("escape");
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert!(!app.changelog_open, "Escape closes the overlay");
    });
}

#[gpui_kit::test]
fn notebook_text_view_hides_the_cell_view_find_bar(cx: &mut TestAppContext) {
    use super::notebook_view::CellKey;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_bound_app(cx, dir.path());
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Notebooks;
        app.select_notebook_cell(1, window, cx);
        app.notebook_cell_key(CellKey::Edit, window, cx);
    });
    draw(&mut cx);
    cx.simulate_keystrokes(&on_platform("ctrl-f"));
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        let bar = app.find.as_ref().expect("find bar");
        assert!(bar.open);
        assert_eq!(bar.target, super::find_bar::FindTarget::NotebookSql);
        assert!(
            app.render_find_bar(false, cx).is_some(),
            "the cell bar shows"
        );
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.toggle_notebook_view(window, cx)
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        let bar = app.find.as_ref().expect("find bar");
        assert!(bar.open);
        assert_eq!(bar.target, super::find_bar::FindTarget::NotebookSql);
        assert!(
            app.render_find_bar(false, cx).is_none(),
            "the cell bar is hidden in the text view"
        );
    });
}
