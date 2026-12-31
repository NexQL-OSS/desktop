//! The question before a whole table changes, dry runs, result columns that
//! are hidden or moved, the system theme, snippets and server versions.

use super::cov_query::connected;
use super::*;

use super::super::columns_ui::ColumnCommand;
use super::super::object_menu::CellCommand;
use crate::connection_marks::{Mark, has, set};
use crate::palette::PaletteAction;

fn start(cx: &mut VisualTestContext, app: &App, sql: &str) {
    set_sql(cx, app, sql);
    app.update(cx, |app, cx| app.run_whole_tab(cx));
    cx.run_until_parked();
    draw(cx);
}

fn press_escape(cx: &mut VisualTestContext, app: &App) {
    app.update_in(cx, |app, window, cx| {
        app.perform_action(PaletteAction::CloseOverlay, window, cx);
    });
    cx.run_until_parked();
}

fn asked(cx: &VisualTestContext, app: &App) -> bool {
    app.read_with(cx, |app, _| app.ws.whole_table.is_some())
}

fn count(cx: &mut VisualTestContext, app: &App, table: &str) -> String {
    run_and_wait(cx, app, &format!("SELECT count(*) FROM {table}"));
    cell(cx, app, 0, 0).unwrap()
}

fn drop_schema(cx: &mut VisualTestContext, app: &App, schema: &str) {
    run_and_wait(cx, app, &format!("DROP SCHEMA {schema} CASCADE"));
}

#[gpui_kit::test]
fn a_statement_without_a_condition_is_asked_about_first(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_whole CASCADE; CREATE SCHEMA cov_whole; \
         CREATE TABLE cov_whole.t (id int PRIMARY KEY, n int); \
         INSERT INTO cov_whole.t SELECT g, 0 FROM generate_series(1, 1234) g; \
         ANALYZE cov_whole.t; \
         CREATE TABLE cov_whole.parts (id int) PARTITION BY RANGE (id); \
         CREATE TABLE cov_whole.p1 PARTITION OF cov_whole.parts FOR VALUES FROM (0) TO (100); \
         CREATE TABLE cov_whole.p2 PARTITION OF cov_whole.parts FOR VALUES FROM (100) TO (200); \
         INSERT INTO cov_whole.parts SELECT generate_series(1, 150); ANALYZE cov_whole.parts; \
         ANALYZE cov_whole.p1; ANALYZE cov_whole.p2",
    ) else {
        return;
    };
    let app = &app;
    let estimates = |cx: &mut VisualTestContext| {
        wait_until(cx, app, "the row estimates", |app, _| {
            app.ws
                .whole_table
                .as_ref()
                .is_some_and(|p| p.estimates.iter().any(Option::is_some))
        });
        draw(cx);
        app.read_with(cx, |app, _| {
            app.ws.whole_table.as_ref().unwrap().estimates.clone()
        })
    };

    // Nothing runs before the answer, and no is an answer.
    start(
        &mut cx,
        app,
        "DELETE FROM cov_whole.t; TRUNCATE cov_whole.parts",
    );
    app.read_with(&cx, |app, _| assert!(app.ws.running.is_none()));
    assert_eq!(estimates(&mut cx), [Some(1234), Some(150)]);
    app.update(&mut cx, |app, cx| {
        assert!(!app.run(
            "SELECT 1".into(),
            AccessMode::Write,
            super::super::query::Origin::Editor,
            cx
        ));
    });
    press_escape(&mut cx, app);
    assert!(!asked(&cx, app), "Escape closes the question");
    assert_eq!(count(&mut cx, app, "cov_whole.t"), "1234");

    // With a condition there is no question.
    run_and_wait(&mut cx, app, "UPDATE cov_whole.t SET n = 1 WHERE id = 1");
    assert!(!asked(&cx, app));

    // An open transaction neither hides the estimate nor is touched by it.
    run_and_wait(&mut cx, app, "BEGIN");
    start(&mut cx, app, "UPDATE cov_whole.t SET n = 7 WHERE true");
    assert_eq!(estimates(&mut cx), [Some(1234)]);
    click_control(&mut cx, "whole-table-run");
    wait_until(&mut cx, app, "the update", |app, _| {
        app.ws.running.is_none() && !app.ws.pane.outcomes.is_empty()
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.pane.last_error, None);
        assert_eq!(app.ws.pane.outcomes[0].summary, "1234 rows updated");
    });
    run_and_wait(&mut cx, app, "ROLLBACK");

    // "Don't ask again" counts for this connection, but never in production.
    start(&mut cx, app, "DELETE FROM cov_whole.t");
    assert!(asked(&cx, app));
    click_control(&mut cx, "whole-table-quiet");
    wait_until(&mut cx, app, "the delete", |app, _| {
        app.ws.running.is_none() && !app.ws.pane.outcomes.is_empty()
    });
    assert_eq!(count(&mut cx, app, "cov_whole.t"), "0");
    run_and_wait(&mut cx, app, "DELETE FROM cov_whole.t");
    assert!(!asked(&cx, app), "not asked twice");
    app.update(&mut cx, |app, _| {
        app.profile_envs.insert("local".into(), "Production".into());
    });
    start(&mut cx, app, "DELETE FROM cov_whole.t");
    assert!(asked(&cx, app), "production always asks");
    draw(&mut cx);
    assert!(cx.debug_bounds("whole-table-prompt").is_some());
    app.update(&mut cx, |app, cx| {
        // Even if something asks for it, production is not marked.
        crate::connection_marks::clear(&app.env.state_store, Mark::WholeTableQuiet).unwrap();
        app.confirm_whole_table(true, cx);
        assert!(!has(&app.env.state_store, Mark::WholeTableQuiet, "local"));
    });
    wait_until(&mut cx, app, "the run", |app, _| app.ws.running.is_none());

    // READ mode refuses it without a question.
    app.update(&mut cx, |app, cx| app.set_access_mode(AccessMode::Read, cx));
    run_and_wait(&mut cx, app, "DELETE FROM cov_whole.t");
    assert!(!asked(&cx, app));
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx);
        // Production asks before the schema goes, whatever was marked.
        app.profile_envs.remove("local");
    });
    drop_schema(&mut cx, app, "cov_whole");
}

#[gpui_kit::test]
fn a_notebook_cell_is_asked_about_and_can_be_left_alone(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_whole_nb CASCADE; CREATE SCHEMA cov_whole_nb; \
         CREATE TABLE cov_whole_nb.t AS SELECT 1 AS id",
    ) else {
        return;
    };
    let load = |cx: &mut VisualTestContext| {
        app.update(cx, |app, cx| {
            let mut doc = crate::notebook::NotebookDocument::new_scratch();
            doc.cells.clear();
            for sql in [
                "DELETE FROM cov_whole_nb.t",
                "SELECT count(*) FROM cov_whole_nb.t",
            ] {
                doc.insert_cell(doc.cells.len(), nexql_hub::PgsqlCell::sql(sql));
            }
            app.notebook = doc;
            app.run_all_notebook_cells(cx);
        });
        cx.run_until_parked();
    };
    load(&mut cx);
    app.update(&mut cx, |app, cx| {
        assert!(app.ws.whole_table.is_some());
        app.cancel_whole_table(cx);
        assert!(app.ws.notebook_queue.is_empty(), "the rest does not run");
        assert!(
            app.notebook
                .cells
                .iter()
                .all(|c| c.status == CellRunStatus::Idle)
        );
    });
    // Agreed to, the queue goes on after it.
    load(&mut cx);
    app.update(&mut cx, |app, cx| app.confirm_whole_table(false, cx));
    wait_until(&mut cx, &app, "both cells", |app, _| {
        app.notebook
            .cells
            .iter()
            .all(|c| matches!(c.status, CellRunStatus::Ok { .. }))
    });
    app.read_with(&cx, |app, _| {
        let out = app.notebook.cells[1].output.as_ref().unwrap();
        assert_eq!(out.rows[0][0].as_deref(), Some("0"));
    });
    drop_schema(&mut cx, &app, "cov_whole_nb");
}

#[gpui_kit::test]
fn a_dry_run_shows_the_rows_and_leaves_them(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_dry CASCADE; CREATE SCHEMA cov_dry; \
         CREATE TABLE cov_dry.t (id int PRIMARY KEY, name text); \
         INSERT INTO cov_dry.t VALUES (1, 'ann'), (2, NULL)",
    ) else {
        return;
    };
    let app = &app;
    let open = |cx: &mut VisualTestContext, sql: &str| {
        set_sql(cx, app, sql);
        app.update_in(cx, |app, window, cx| {
            app.perform_action(PaletteAction::DryRun, window, cx);
        });
        cx.run_until_parked();
        draw(cx);
    };
    let done = |cx: &mut VisualTestContext| {
        wait_until(cx, app, "the dry run", |app, _| {
            app.ws.dry_run.as_ref().is_some_and(|d| !d.is_running())
        });
        draw(cx);
    };
    let messages = |cx: &VisualTestContext| app.read_with(cx, |app, _| app.messages.join("\n"));

    open(&mut cx, "DELETE FROM cov_dry.t");
    app.read_with(&cx, |app, _| assert!(app.ws.running.is_none()));
    click_control(&mut cx, "dry-run-start");
    done(&mut cx);
    assert!(messages(&cx).contains("Dry run: 2 rows affected."));
    app.read_with(&cx, |app, _| {
        let audit = app.env.state_store.list_audit(3).unwrap();
        assert!(audit.iter().any(|a| a.action == "dry_run"));
    });
    click_control(&mut cx, "dry-run-close");
    assert_eq!(count(&mut cx, app, "cov_dry.t"), "2");

    // A failure is shown, and changes nothing either.
    open(&mut cx, "INSERT INTO cov_dry.t VALUES (1, 'again')");
    click_control(&mut cx, "dry-run-start");
    done(&mut cx);
    assert!(messages(&cx).contains("Dry run failed, nothing was changed"));
    press_escape(&mut cx, app);
    app.read_with(&cx, |app, _| assert!(app.ws.dry_run.is_none()));

    // For real, without asking about the condition again.
    open(&mut cx, "DELETE FROM cov_dry.t");
    click_control(&mut cx, "dry-run-start");
    done(&mut cx);
    click_control(&mut cx, "dry-run-for-real");
    app.read_with(&cx, |app, _| assert!(app.ws.whole_table.is_none()));
    wait_until(&mut cx, app, "the delete", |app, _| {
        app.ws.running.is_none() && !app.ws.pane.outcomes.is_empty()
    });
    assert_eq!(count(&mut cx, app, "cov_dry.t"), "0");

    // It writes before it undoes, so READ mode does not offer it.
    app.update(&mut cx, |app, cx| app.set_access_mode(AccessMode::Read, cx));
    open(&mut cx, "DELETE FROM cov_dry.t");
    app.update(&mut cx, |app, cx| {
        assert!(app.ws.dry_run.is_none() && !app.toasts.is_empty());
        app.set_access_mode(AccessMode::Write, cx);
    });
    drop_schema(&mut cx, app, "cov_dry");
}

#[gpui_kit::test]
fn an_edit_reaches_its_column_wherever_it_is_shown(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_cols CASCADE; CREATE SCHEMA cov_cols; \
         CREATE TABLE cov_cols.t (id int PRIMARY KEY, a text, b text, c text); \
         INSERT INTO cov_cols.t VALUES (1, 'a1', 'b1', 'c1')",
    ) else {
        return;
    };
    let app = &app;
    let query = "SELECT * FROM cov_cols.t";
    let run = |cx: &mut VisualTestContext| {
        run_and_wait(cx, app, query);
        wait_until(cx, app, "edit target", |app, _| {
            app.ws.pane.edit_target.is_some()
        });
        draw(cx);
    };
    let shown = |cx: &VisualTestContext| {
        app.read_with(cx, |app, cx| {
            app.ws
                .pane
                .table
                .read(cx)
                .delegate()
                .layout()
                .shown()
                .to_vec()
        })
    };
    run(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.run_column_command(1, ColumnCommand::Hide, cx);
        app.run_column_command(3, ColumnCommand::Pin, cx);
    });
    assert_eq!(shown(&cx), [3, 0, 2]);

    // The grid's own event names the third column on screen, which is `b`.
    app.update(&mut cx, |app, cx| {
        app.ws
            .pane
            .table
            .update(cx, |table, cx| table.set_selected_cell(0, 2, cx));
    });
    cx.run_until_parked();
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.ws.pane.selected_cell, Some((0, 2)));
        assert_eq!(app.cell_edit_input.read(cx).value().as_ref(), "b1");
    });
    // Moving columns keeps the selection on `b`.
    app.update(&mut cx, |app, cx| {
        app.run_column_command(3, ColumnCommand::Unpin, cx);
        app.run_column_command(0, ColumnCommand::Hide, cx);
    });
    cx.run_until_parked();
    app.update_in(&mut cx, |app, window, cx| {
        assert_eq!(app.ws.pane.table.read(cx).selected_cell(), Some((0, 1)));
        assert_eq!(app.ws.pane.selected_cell, Some((0, 2)));
        app.cell_edit_input
            .update(cx, |input, cx| input.set_value("b2", window, cx));
        app.stage_selected_cell(false, cx);
        app.commit_staging(cx);
    });
    wait_until(&mut cx, app, "the edit", |app, _| {
        !app.ws.pane.committing && app.ws.pane.staging.is_empty()
    });

    // The next run of the tab, and a tab that is restored, keep the columns.
    run(&mut cx);
    assert_eq!(shown(&cx), [3, 2]);
    let row = |cx: &mut VisualTestContext| {
        app.update_in(cx, |app, window, cx| {
            app.run_cell_command(0, 2, CellCommand::CopyRow, window, cx);
        });
        cx.read_from_clipboard().unwrap().text().unwrap()
    };
    assert_eq!(row(&mut cx), "c1\tb2");
    app.update(&mut cx, |app, _| {
        app.ws.pane.result_view.all_columns = true;
    });
    assert_eq!(row(&mut cx), "1\ta1\tb2\tc1");
    app.update(&mut cx, |app, _| {
        app.ws.pane.result_view.all_columns = false;
        app.save_workspace_now();
        let saved = super::super::persist::restore(&app.env.state_store);
        let tabs = super::super::persist::tabs_from(saved.as_ref());
        assert_eq!(
            tabs[app.active_tab].columns,
            app.tabs[app.active_tab].columns
        );
        assert!(tabs[app.active_tab].columns.is_some());
    });
    // The export writes what is shown.
    app.update(&mut cx, |app, cx| app.export_results(false, cx));
    let exported = app.read_with(&cx, |app, _| {
        let dir = app.env.data_dir.join("exports");
        let file = std::fs::read_dir(dir).unwrap().next().unwrap().unwrap();
        std::fs::read_to_string(file.path()).unwrap()
    });
    assert_eq!(exported, "c,b\nc1,b2\n");

    // An edit of a hidden column brings it back.
    app.update_in(&mut cx, |app, window, cx| {
        app.run_cell_command(0, 1, CellCommand::Edit, window, cx);
    });
    cx.run_until_parked();
    assert!(shown(&cx).contains(&1));
    app.update(&mut cx, |app, cx| {
        app.run_column_command(0, ColumnCommand::Reset, cx)
    });
    assert_eq!(shown(&cx), [0, 1, 2, 3]);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.tabs[app.active_tab].columns, None)
    });
    drop_schema(&mut cx, app, "cov_cols");
}

#[gpui_kit::test]
fn the_theme_follows_the_system_when_asked_to(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let id = |cx: &VisualTestContext| app.read_with(cx, |app, _| app.palette.id.clone());
    let fixed = id(&cx);
    app.update(&mut cx, |app, cx| {
        app.on_system_theme(true, cx);
        app.on_system_theme(false, cx);
    });
    assert_eq!(id(&cx), fixed, "off by default");

    app.update(&mut cx, |app, cx| app.set_follow_system_theme(true, cx));
    assert_eq!(id(&cx), crate::settings::DEFAULT_LIGHT_THEME);
    app.update(&mut cx, |app, cx| app.on_system_theme(true, cx));
    assert_eq!(id(&cx), crate::settings::DEFAULT_THEME);

    // A pick goes to the light or the dark one, whichever it is.
    app.update(&mut cx, |app, cx| {
        app.switch_theme("nexql-ember-day", cx);
        assert_eq!(app.palette.id, crate::settings::DEFAULT_THEME);
        assert!(app.settings_note.contains("while the system is light"));
        app.switch_theme("nexql-ember-dark", cx);
        assert_eq!(app.palette.id, "nexql-ember-dark");
        app.on_system_theme(false, cx);
        assert_eq!(app.palette.id, "nexql-ember-day");
        app.active_rail = RailSection::Settings;
        app.settings_page = super::super::settings_view::SettingsPage::Appearance;
        cx.notify();
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        assert_eq!(
            app.env.settings.theme, fixed,
            "the fixed theme is not touched"
        );
        app.set_follow_system_theme(false, cx);
        assert_eq!(
            app.env.settings.theme, "nexql-ember-day",
            "what is on screen stays"
        );
        app.on_system_theme(true, cx);
        assert_eq!(app.palette.id, "nexql-ember-day");
    });
    let saved = crate::settings::Settings::load(&dir.path().join("config/settings.json")).0;
    assert_eq!(saved.theme_mode, "fixed");
    assert_eq!(saved.theme_dark, "nexql-ember-dark");
}

#[gpui_kit::test]
fn auto_theme_pickers_and_palette_toggle(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());

    // Toggle auto theme on via PaletteAction.
    app.update_in(&mut cx, |app, window, cx| {
        app.execute_palette_action(crate::palette::PaletteAction::ToggleAutoTheme, window, cx);
        assert!(app.env.settings.follows_system_theme());
        app.on_system_theme(false, cx);
        assert_eq!(app.palette.id, crate::settings::DEFAULT_LIGHT_THEME);
    });

    // Explicitly pick light and dark themes.
    app.update(&mut cx, |app, cx| {
        app.set_light_theme("nexql-ember-day", cx);
        assert_eq!(app.env.settings.theme_light, "nexql-ember-day");
        assert_eq!(app.palette.id, "nexql-ember-day");

        app.set_dark_theme("nexql-ember-dark", cx);
        assert_eq!(app.env.settings.theme_dark, "nexql-ember-dark");
        assert!(app.settings_note.contains("while the system is dark"));
        assert_eq!(app.palette.id, "nexql-ember-day");

        app.on_system_theme(true, cx);
        assert_eq!(app.palette.id, "nexql-ember-dark");

        app.active_rail = RailSection::Settings;
        app.settings_page = super::super::settings_view::SettingsPage::Appearance;
        cx.notify();
    });
    draw(&mut cx);

    let saved = crate::settings::Settings::load(&dir.path().join("config/settings.json")).0;
    assert_eq!(saved.theme_mode, "system");
    assert_eq!(saved.theme_light, "nexql-ember-day");
    assert_eq!(saved.theme_dark, "nexql-ember-dark");

    // Toggle auto theme back off via PaletteAction.
    app.update_in(&mut cx, |app, window, cx| {
        app.execute_palette_action(crate::palette::PaletteAction::ToggleAutoTheme, window, cx);
        assert!(!app.env.settings.follows_system_theme());
    });
}

#[gpui_kit::test]
fn a_saved_query_completes_from_its_word(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config/snippets")).unwrap();
    std::fs::write(
        dir.path().join("config/snippets/a.code-snippets"),
        r#"{"F": {"prefix": "fromfile", "body": "SELECT 'file'"}}"#,
    )
    .unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let body = "SELECT ${2:*} FROM $1 LIMIT 5;";
    set_sql(&mut cx, &app, body);
    app.update_in(&mut cx, |app, window, cx| {
        app.tabs[0].sql = body.into();
        app.active_rail = RailSection::Sql;
        app.save_active_query(cx);
        let id = app.saved_queries[0].id.clone();
        app.ask_snippet_word(&id, window, cx);
    });
    draw(&mut cx);
    let answer = |cx: &mut VisualTestContext, word: &str| {
        app.update_in(cx, |app, window, cx| {
            let input = app.word_prompt.as_ref().unwrap().input.clone();
            input.update(cx, |input, cx| {
                input.set_value(word.to_string(), window, cx)
            });
            app.save_snippet_word(window, cx);
        });
        cx.run_until_parked();
        draw(cx);
    };
    answer(&mut cx, "two words");
    app.read_with(&cx, |app, _| {
        assert!(app.word_prompt.as_ref().unwrap().error.is_some());
    });
    answer(&mut cx, "pick");
    app.read_with(&cx, |app, _| {
        assert!(app.word_prompt.is_none());
        let words: Vec<_> = app
            .snippets
            .borrow()
            .iter()
            .map(|s| s.word.clone())
            .collect();
        assert_eq!(words, ["pick", "fromfile"]);
    });

    // Typed in another tab, it is offered, and Tab visits its places.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_tab(None, String::new(), window, cx);
        app.editor.update(cx, |editor, cx| editor.focus(window, cx));
    });
    cx.simulate_input("pic");
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    draw(&mut cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let state = |cx: &VisualTestContext| {
        app.read_with(cx, |app, cx| {
            let editor = app.editor.read(cx);
            (editor.value().to_string(), editor.selected_range())
        })
    };
    assert_eq!(state(&cx), ("SELECT * FROM  LIMIT 5;".into(), 14..14));
    cx.simulate_input("t9");
    cx.run_until_parked();
    app.update_in(&mut cx, |app, window, cx| {
        app.on_tab_in_snippet(&gpui_kit::component::input::IndentInline, window, cx);
    });
    assert_eq!(state(&cx), ("SELECT * FROM t9 LIMIT 5;".into(), 7..8));
    app.read_with(&cx, |app, _| assert!(app.snippet_session.is_none()));

    // Saving the query again keeps its word.
    app.update_in(&mut cx, |app, window, cx| {
        let id = app.saved_queries[0].id.clone();
        app.open_saved_query(&id, window, cx);
        app.save_active_query(cx);
        assert_eq!(
            crate::snippets::word_of(&app.saved_queries[0]).as_deref(),
            Some("pick")
        );
    });
}

#[gpui_kit::test]
fn a_server_newer_than_the_parser_is_not_called_wrong(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(cx, "") else {
        return;
    };
    let major = app.read_with(&cx, |app, _| {
        app.live()
            .unwrap()
            .session
            .server_major()
            .expect("a version")
    });
    let sql = "SELECT 1 FROBNICATE x y";
    set_sql(&mut cx, &app, sql);
    app.update(&mut cx, |app, cx| app.check_syntax(sql, cx));
    cx.run_until_parked();
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        let problem = app.syntax.as_ref().expect("a problem");
        assert_eq!(
            problem.uncertain,
            major > nexql_desktop_engine::PARSER_MAJOR
        );
        assert_eq!(problem.message.starts_with("Newer than"), problem.uncertain);
        // Every version CI tests is one the app says nothing about.
        assert!(!has(&app.env.state_store, Mark::OldServerTold, "local"));
    });
    // SHOW works in READ mode, SET does not.
    app.update(&mut cx, |app, cx| app.set_access_mode(AccessMode::Read, cx));
    run_and_wait(&mut cx, &app, "SHOW work_mem");
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));
    assert!(cell(&cx, &app, 0, 0).is_some());
    run_and_wait(&mut cx, &app, "SET work_mem = '8MB'");
    app.read_with(&cx, |app, _| {
        assert!(
            app.ws
                .pane
                .last_error
                .as_deref()
                .unwrap()
                .contains("READ mode")
        );
    });
}

#[gpui_kit::test]
fn marks_go_with_a_deleted_connection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = "[profiles.gone]\nurl = \"postgres://x@127.0.0.1:1/x\"\n";
    let (app, mut cx) = open_app(cx, dir.path(), config, true, store());
    app.update(&mut cx, |app, cx| {
        set(&app.env.state_store, Mark::WholeTableQuiet, "gone").unwrap();
        app.delete_connection_profile("gone", cx);
        assert!(!has(&app.env.state_store, Mark::WholeTableQuiet, "gone"));
    });
}

#[gpui_kit::test]
fn the_bots_session_stays_read_only_in_a_write_window(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_bot_read CASCADE; CREATE SCHEMA cov_bot_read; \
         CREATE TABLE cov_bot_read.t AS SELECT 1 AS id",
    ) else {
        return;
    };
    let (scope, runtime) = app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.access_mode, AccessMode::Write);
        let (profile, database, params, config) = app.host_tool_scope().unwrap();
        let scope = crate::ext::ToolScope::new(profile, database, params, config);
        (scope, Arc::clone(&app.env.runtime))
    });
    runtime.block_on(async {
        let session = crate::ext::read_only_tool_session(scope).await.unwrap();
        assert_eq!(session.access_mode(), AccessMode::Read);
        let policy = session.connection_policy("local").unwrap();
        assert_eq!(policy.access_mode, AccessMode::Read);
        // As the chat builds it, with the window's own mode as the ceiling.
        let router = nexql_tools::ToolRouter::new(session).with_access_ceiling(AccessMode::Write);
        for (tool, sql) in [
            ("run_select", "DELETE FROM cov_bot_read.t RETURNING id"),
            ("execute_sql", "DELETE FROM cov_bot_read.t"),
        ] {
            let out = router.call(tool, serde_json::json!({ "sql": sql })).await;
            assert!(out.is_error, "{tool}: {}", out.text);
        }
    });
    assert_eq!(count(&mut cx, &app, "cov_bot_read.t"), "1");
    drop_schema(&mut cx, &app, "cov_bot_read");
}
