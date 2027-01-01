//! Every editor tab has its own results. Uses the helpers in `super`.

use super::cov_query::{connected, fill_grid};
use super::*;

use super::super::object_menu::{CellCommand, TabCommand};
use super::super::quit_guard::QuitKind;
use super::super::result_pane::PaneKey;
use crate::staging::StagingBuffer;

const COLS: &[(&str, &str)] = &[("id", "int4"), ("name", "text")];

fn rows(names: &[&str]) -> Vec<Vec<Option<String>>> {
    let row = |(i, name): (usize, &&str)| vec![Some(i.to_string()), Some(name.to_string())];
    names.iter().enumerate().map(row).collect()
}

/// Tabs named `a.sql`, `b.sql`, ... with the last one open.
fn open_tabs(app: &App, cx: &mut VisualTestContext, names: &[&str]) {
    app.update_in(cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        let before: Vec<_> = app.tabs.drain(..).map(|t| t.id).collect();
        for name in names {
            let sql = format!("SELECT * FROM {name}");
            app.open_tab(Some(format!("{name}.sql")), sql, window, cx);
        }
        for id in before {
            app.drop_tab_pane(id, None, window, cx);
        }
    });
    draw(cx);
}

fn show_tab(app: &App, cx: &mut VisualTestContext, index: usize) {
    app.update_in(cx, |app, window, cx| app.select_tab(index, window, cx));
    draw(cx);
}

fn titles(app: &App, cx: &VisualTestContext) -> Vec<String> {
    app.read_with(cx, |app, _| {
        app.tabs.iter().map(|t| t.title.clone()).collect()
    })
}

fn stage(app: &App, cx: &mut VisualTestContext, new: &str) {
    app.update(cx, |app, _| {
        app.ws
            .pane
            .staging
            .stage_cell(0, 1, &Some("old".into()), Some(new.into()));
    });
}

fn inputs(app: &App, cx: &VisualTestContext) -> (String, String) {
    app.read_with(cx, |app, cx| {
        (
            app.cell_edit_input.read(cx).value().to_string(),
            app.where_clause_input.read(cx).value().to_string(),
        )
    })
}

#[gpui_kit::test]
fn every_tab_keeps_its_own_rows_selection_sort_and_filter(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    open_tabs(&app, &mut cx, &["a", "b"]);

    show_tab(&app, &mut cx, 0);
    fill_grid(
        &app,
        &mut cx,
        &[("SELECT * FROM a", COLS, rows(&["x", "y"]))],
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.ws.pane.table.update(cx, |table, _| {
            table.delegate_mut().set_sort(Some((0, false)));
        });
        app.ws.pane.result_where = Some("id < 5".into());
        app.select_cell(0, 1, false, window, cx);
    });
    let first = cell(&cx, &app, 0, 1);

    // The other tab has nothing yet, and shows nothing of the first.
    show_tab(&app, &mut cx, 1);
    app.read_with(&cx, |app, cx| {
        assert!(app.ws.pane.table.read(cx).delegate().results().is_empty());
        assert_eq!(app.ws.pane.selected_cell, None);
        assert_eq!(app.ws.pane.result_where, None);
    });
    assert_eq!(inputs(&app, &cx), (String::new(), String::new()));
    fill_grid(&app, &mut cx, &[("SELECT * FROM b", COLS, rows(&["only"]))]);
    assert_eq!(cell(&cx, &app, 0, 1).as_deref(), Some("only"));

    show_tab(&app, &mut cx, 0);
    assert_eq!(cell(&cx, &app, 0, 1), first);
    app.read_with(&cx, |app, cx| {
        let grid = app.ws.pane.table.read(cx).delegate();
        assert_eq!((grid.total_rows(), grid.sort()), (2, Some((0, false))));
        assert_eq!(app.ws.pane.selected_cell, Some((0, 1)));
    });
    let (cell_text, filter) = inputs(&app, &cx);
    assert!(["x", "y"].contains(&cell_text.as_str()), "{cell_text}");
    assert_eq!(filter, "id < 5");

    // Notebooks have results of their own, and the tab's come back after.
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Notebooks;
        cx.notify();
    });
    draw(&mut cx);
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane_key, PaneKey::Shared));
    for rail in [RailSection::Dashboard, RailSection::Sql] {
        app.update(&mut cx, |app, cx| {
            app.active_rail = rail;
            cx.notify();
        });
        draw(&mut cx);
        app.read_with(&cx, |app, cx| {
            assert_eq!(app.ws.pane_key, PaneKey::Tab(app.tabs[0].id));
            assert_eq!(app.ws.pane.table.read(cx).delegate().total_rows(), 2);
        });
    }
}

#[gpui_kit::test]
fn staged_edits_stay_in_their_tab_and_keep_it_open(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    open_tabs(&app, &mut cx, &["a", "b", "c", "d"]);
    show_tab(&app, &mut cx, 1);
    stage(&app, &mut cx, "new");

    show_tab(&app, &mut cx, 0);
    let refused = |app: &App, cx: &mut VisualTestContext| {
        app.update(cx, |app, _| {
            let said = app
                .messages
                .iter()
                .any(|m| m.contains("staged edits of b.sql"));
            app.messages.clear();
            said
        })
    };
    app.update_in(&mut cx, |app, window, cx| {
        assert!(app.ws.pane.staging.is_empty());
        app.close_tab(1, window, cx);
    });
    assert_eq!(titles(&app, &cx), ["a.sql", "b.sql", "c.sql", "d.sql"]);
    assert!(refused(&app, &mut cx));

    app.update_in(&mut cx, |app, window, cx| {
        app.run_tab_command(0, TabCommand::CloseRight, window, cx)
    });
    assert_eq!(titles(&app, &cx), ["a.sql", "b.sql"]);
    assert!(refused(&app, &mut cx));

    app.update_in(&mut cx, |app, window, cx| {
        app.run_tab_command(0, TabCommand::CloseOthers, window, cx)
    });
    assert_eq!(titles(&app, &cx), ["a.sql", "b.sql"]);
    assert!(refused(&app, &mut cx));

    app.update_in(&mut cx, |app, window, cx| {
        app.run_tab_command(0, TabCommand::CloseAll, window, cx)
    });
    assert_eq!(titles(&app, &cx), ["b.sql"]);
    assert!(refused(&app, &mut cx));
    app.update(&mut cx, |app, cx| {
        assert_eq!(app.ws.pane.staging.change_count(), 1, "still there");
        let held = app.ws.unsaved().expect("edits");
        assert_eq!(app.held_text(&held), "staged edits in b.sql");
        assert!(!app.may_quit(QuitKind::CloseWindow, cx));
        app.keep_working(cx);
        app.ws.pane.staging = StagingBuffer::default();
    });

    // Without edits it closes, and its results go with it.
    let id = app.read_with(&cx, |app, _| app.tabs[0].id);
    app.update_in(&mut cx, |app, window, cx| {
        app.close_tab(0, window, cx);
        assert!(app.tabs.is_empty());
        assert_eq!(app.ws.pane_key, PaneKey::Shared);
        assert!(app.ws.pane_by_key(PaneKey::Tab(id)).is_none());
    });
}

#[gpui_kit::test]
fn a_tab_with_edits_stays_on_its_connection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let (here, there) = (key("one", None), key("two", None));
    app.update_in(&mut cx, |app, window, cx| {
        app.ws.profile = here.profile.clone();
        app.tabs.truncate(1);
        app.select_tab(0, window, cx);
        app.tabs[0].conn = Some(here.clone());
        app.tabs[0].sql.clear();
        app.ws
            .pane
            .staging
            .stage_cell(0, 1, &Some("old".into()), Some("new".into()));
        let id = app.tabs[0].id;

        // Neither by hand nor because it looks empty.
        app.move_to_connection(false, there.clone(), window, cx);
        assert_eq!(app.ws.key(), here);
        app.show_workspace(there.clone(), window, cx);
        assert_eq!(app.ws.key(), there);
        let tab = app.tabs.iter().find(|t| t.id == id).unwrap();
        assert_eq!(tab.conn.as_ref(), Some(&here));
        assert_ne!(app.tabs[app.active_tab].id, id);
        assert!(app.ws.unsaved().is_none());

        app.show_workspace(here.clone(), window, cx);
        assert_eq!(app.tabs[app.active_tab].id, id);
        assert_eq!(app.ws.pane.staging.change_count(), 1);
    });
}

#[gpui_kit::test]
fn a_late_answer_about_older_rows_is_dropped(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    open_tabs(&app, &mut cx, &["a", "b"]);
    show_tab(&app, &mut cx, 0);
    fill_grid(&app, &mut cx, &[("SELECT * FROM a", COLS, rows(&["x"]))]);
    let (pane, now) = app.read_with(&cx, |app, _| (app.ws.pane_key, app.ws.pane.results_gen));
    // Asked in the first tab, answered while the second is on screen.
    show_tab(&app, &mut cx, 1);
    let answer = |cx: &mut VisualTestContext, results_gen, why: &str| {
        app.update_in(cx, |app, window, cx| {
            let event = UiEvent::EditTarget {
                workspace: app.ws.id,
                pane,
                results_gen,
                result_index: 0,
                sql: "SELECT * FROM a".into(),
                target: Err(why.into()),
            };
            app.handle_event(event, window, cx);
            app.ws.pane_by_key(pane).unwrap().edit_blocked.clone()
        })
    };
    assert!(!answer(&mut cx, now - 1, "too late").contains("too late"));
    assert!(answer(&mut cx, now, "no key").contains("no key"));
    app.read_with(&cx, |app, _| {
        assert_ne!(app.ws.pane_key, pane, "the second tab is still shown");
        assert!(!app.ws.pane.edit_blocked.contains("no key"));
    });
}

#[gpui_kit::test]
fn a_saved_query_opens_with_a_pane_for_its_own_id(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    open_tabs(&app, &mut cx, &["a"]);
    show_tab(&app, &mut cx, 0);
    app.update_in(&mut cx, |app, window, cx| {
        app.save_active_query(cx);
        let id = app.saved_queries[0].id.clone();
        app.close_tab(0, window, cx);
        app.open_saved_query(&id, window, cx);
        assert_eq!(app.tabs[0].id.to_string(), id);
        assert_eq!(app.ws.pane_key, PaneKey::Tab(app.tabs[0].id));
        assert_eq!(app.ws.hidden_panes.len(), 1, "only the shared one");
    });
}

#[gpui_kit::test]
fn many_tabs_keep_the_latest_results_and_all_edits(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let names: Vec<String> = (0..25).map(|n| format!("t{n}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    open_tabs(&app, &mut cx, &names);
    show_tab(&app, &mut cx, 0);
    stage(&app, &mut cx, "new");
    for index in 1..25 {
        show_tab(&app, &mut cx, index);
    }
    app.read_with(&cx, |app, _| {
        let has = |index: usize| {
            let key = PaneKey::Tab(app.tabs[index].id);
            app.ws.pane_by_key(key).is_some()
        };
        assert!(has(0), "it holds edits");
        assert!(!has(1) && !has(2));
        assert!(has(23) && has(24));
        assert!(app.ws.pane_by_key(PaneKey::Shared).is_some());
    });
}

/// Rows that arrive for a tab that is not looked at change nothing on screen.
#[gpui_kit::test]
fn a_query_goes_on_in_its_own_tab(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(cx, "") else {
        return;
    };
    open_tabs(&app, &mut cx, &["a", "b"]);
    run_and_wait(&mut cx, &app, "SELECT 'here' AS b");
    show_tab(&app, &mut cx, 0);
    set_sql(
        &mut cx,
        &app,
        "SELECT g, pg_sleep(0.5)::text FROM generate_series(1, 3) g",
    );
    app.update(&mut cx, |app, cx| app.run_whole_tab(cx));
    show_tab(&app, &mut cx, 1);
    app.update(&mut cx, |app, cx| {
        assert!(app.ws.running.is_some() && app.ws.running_here().is_none());
        app.active_result_tab = ResultTab::Messages;
        cx.notify();
    });
    let before = inputs(&app, &cx);
    wait_until(&mut cx, &app, "the query", |app, _| {
        app.ws.running.is_none()
    });
    draw(&mut cx);
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("here"));
    assert_eq!(inputs(&app, &cx), before);
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.active_result_tab, ResultTab::Messages);
        assert_eq!(app.ws.pane.last_error, None);
        let other = app.ws.pane_by_key(PaneKey::Tab(app.tabs[0].id)).unwrap();
        assert!(other.unseen);
        assert_eq!(other.table.read(cx).delegate().total_rows(), 3);
    });
    show_tab(&app, &mut cx, 0);
    assert_eq!(cell(&cx, &app, 2, 0).as_deref(), Some("3"));
    app.read_with(&cx, |app, _| assert!(!app.ws.pane.unseen));

    // A tab closed while its query runs: the rows go nowhere, and the next
    // query can run.
    app.update_in(&mut cx, |app, window, cx| {
        app.run_whole_tab(cx);
        assert!(app.ws.running.is_some());
        app.close_tab(0, window, cx);
        assert!(app.ws.running.is_some());
    });
    wait_until(&mut cx, &app, "its end", |app, _| app.ws.running.is_none());
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.panes().count(), 2, "this tab and the notebook");
    });
    run_and_wait(&mut cx, &app, "SELECT 'again' AS b");
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("again"));
}

/// Edits of two tables at once: each commit writes its own and no other.
#[gpui_kit::test]
fn a_commit_writes_only_the_edits_of_its_own_tab(cx: &mut TestAppContext) {
    let schema = format!("panes_{}", uuid::Uuid::new_v4().simple());
    let setup = format!(
        "CREATE SCHEMA {schema}; \
         CREATE TABLE {schema}.a (id int PRIMARY KEY, name text); \
         CREATE TABLE {schema}.b (id int PRIMARY KEY, name text); \
         INSERT INTO {schema}.a VALUES (1, 'a1'); INSERT INTO {schema}.b VALUES (1, 'b1');"
    );
    let Some((_dir, app, mut cx)) = connected(cx, &setup) else {
        return;
    };
    open_tabs(&app, &mut cx, &["a", "b"]);
    for (index, table) in ["a", "b"].into_iter().enumerate() {
        show_tab(&app, &mut cx, index);
        run_and_wait(
            &mut cx,
            &app,
            &format!("SELECT id, name FROM {schema}.{table}"),
        );
        wait_until(&mut cx, &app, "the edit target", |app, _| {
            app.ws.pane.edit_target.is_some()
        });
        app.update_in(&mut cx, |app, window, cx| {
            app.select_cell(0, 1, false, window, cx);
            app.cell_edit_input.update(cx, |input, cx| {
                input.set_value(format!("{table}2"), window, cx)
            });
            app.stage_selected_cell(false, cx);
            assert_eq!(app.ws.pane.staging.change_count(), 1);
        });
    }
    let stored = |app: &App, cx: &mut VisualTestContext| {
        app.update_in(cx, |app, window, cx| {
            app.open_tab(Some("check.sql".into()), String::new(), window, cx)
        });
        run_and_wait(
            cx,
            app,
            &format!("SELECT (SELECT name FROM {schema}.a), (SELECT name FROM {schema}.b)"),
        );
        let got = (cell(cx, app, 0, 0).unwrap(), cell(cx, app, 0, 1).unwrap());
        app.update_in(cx, |app, window, cx| {
            app.close_tab(app.tabs.len() - 1, window, cx)
        });
        got
    };

    // Committed in the second tab, and answered while the first is on screen.
    app.update_in(&mut cx, |app, window, cx| {
        app.commit_staging(cx);
        assert!(app.ws.pane.committing);
        app.select_tab(0, window, cx);
        assert!(!app.ws.pane.committing && app.ws.committing());
        app.run_whole_tab(cx);
        assert!(app.ws.running.is_none(), "not while a commit runs");
    });
    wait_until(&mut cx, &app, "the commit", |app, _| {
        !app.ws.committing() && app.ws.running.is_none()
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.pane.staging.change_count(), 1, "the first tab's");
        let other = app.ws.pane_by_key(PaneKey::Tab(app.tabs[1].id)).unwrap();
        assert!(other.staging.is_empty());
    });
    assert_eq!(stored(&app, &mut cx), ("a1".into(), "b2".into()));

    show_tab(&app, &mut cx, 0);
    app.update(&mut cx, |app, cx| {
        assert_eq!(app.ws.pane.staging.change_count(), 1);
        app.commit_staging(cx);
    });
    wait_until(&mut cx, &app, "the other commit", |app, _| {
        !app.ws.committing() && app.ws.running.is_none()
    });
    assert_eq!(stored(&app, &mut cx), ("a2".into(), "b2".into()));

    run_and_wait(&mut cx, &app, &format!("DROP SCHEMA {schema} CASCADE"));
}

/// A pinned result outlives the next runs and a reconnect, and is read-only.
#[gpui_kit::test]
fn a_pinned_result_stays_while_the_tab_runs_something_else(cx: &mut TestAppContext) {
    let schema = format!("pins_{}", uuid::Uuid::new_v4().simple());
    let setup = format!(
        "CREATE SCHEMA {schema}; CREATE TABLE {schema}.t (id int PRIMARY KEY); \
         INSERT INTO {schema}.t VALUES (1)"
    );
    let Some((_dir, app, mut cx)) = connected(cx, &setup) else {
        return;
    };
    let select = format!("SELECT id FROM {schema}.t");
    let editable = |cx: &mut VisualTestContext| {
        wait_until(cx, &app, "the edit target", |app, _| {
            app.ws.pane.edit_target.is_some()
        });
    };
    run_and_wait(&mut cx, &app, &select);
    editable(&mut cx);
    draw(&mut cx);
    assert!(
        cx.debug_bounds("result-pin-0").is_none(),
        "nothing to switch"
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.run_cell_command(0, 0, CellCommand::PinResult, window, cx);
        assert!(app.ws.pane.edit_target.is_some(), "pinning changes nothing");
    });
    draw(&mut cx);
    assert!(cx.debug_bounds("result-pin-0").is_some());

    // A run without rows, one that fails and one with rows all keep it.
    run_and_wait(&mut cx, &app, &format!("INSERT INTO {schema}.t VALUES (2)"));
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        assert_eq!(app.ws.pane.outcomes.len(), 1);
        assert!(app.ws.pane.table.read(cx).delegate().active().is_none());
        app.show_result_tab(ResultTab::Results);
    });
    draw(&mut cx);
    assert!(cx.debug_bounds("result-pin-0").is_some(), "still in reach");
    run_and_wait(&mut cx, &app, "SELECT nothing_like_it");
    run_and_wait(&mut cx, &app, &format!("{select} ORDER BY id DESC"));
    editable(&mut cx);
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("2"));
    app.update(&mut cx, |app, cx| {
        app.show_result(1, cx);
        assert_eq!(app.ws.pane.table.read(cx).delegate().total_rows(), 1);
        assert!(app.ws.pane.edit_target.is_none());
        assert!(app.ws.pane.edit_blocked.starts_with("Pinned result."));
        assert_eq!(app.active_snapshot(cx).unwrap().sql, select);
        assert!(!app.can_stage(cx));
    });
    draw(&mut cx);

    // Connecting again keeps it; closing the connection does not.
    let pins = |app: &App, cx: &VisualTestContext| {
        app.read_with(cx, |app, cx| {
            let grid = app.ws.pane.table.read(cx).delegate();
            grid.all_results().filter(|set| set.pinned).count()
        })
    };
    app.update(&mut cx, |app, cx| app.connect_current(false, cx));
    wait_live(&mut cx, &app);
    assert_eq!(pins(&app, &cx), 1);
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    run_and_wait(&mut cx, &app, &format!("DROP SCHEMA {schema} CASCADE"));
    app.update(&mut cx, |app, cx| {
        assert!(app.disconnect(cx));
    });
    assert_eq!(pins(&app, &cx), 0);
}
