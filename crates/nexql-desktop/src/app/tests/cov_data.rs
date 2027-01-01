//! Coverage suite: see the owner list in tests.rs. Uses the helpers in
//! `super` (open_app, draw, wait_until, run_and_wait, ...).
//!
//! Covers data compare, data search, schema diff, transfer, global search,
//! history, exports and notebooks against a live PostgreSQL.

#[allow(unused_imports)]
use super::*;

use crate::app::exports_view::ExportPreview;
use crate::app::history_view::HistoryKey;
use crate::app::notebook_view::CellKey;
use crate::data_compare::{DataComparison, DiffKind};
use crate::data_search::MatchMode;
use crate::row_export::RowFormat;
use crate::schema_compare::{Comparison, Presence};
use gpui_kit::component::input::InputState;
use gpui_kit::{Modifiers, point, px};

fn pg_url() -> Option<String> {
    let url = std::env::var("NEXQL_TEST_PG_URL").ok();
    if url.is_none() {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
    }
    url
}

/// `local` is connected, `again` is the same server under another name,
/// `locked` is capped at READ and `gone` points at a closed port.
fn live_app(cx: &mut TestAppContext, dir: &Path, url: &str) -> (App, VisualTestContext) {
    let config = format!(
        "default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n\n\
         [profiles.again]\nurl = \"{url}\"\n\n\
         [profiles.locked]\nurl = \"{url}\"\naccess_mode = \"read\"\n\n\
         [profiles.gone]\nhost = \"127.0.0.1\"\nport = 1\nuser = \"postgres\"\ndbname = \"postgres\"\n"
    );
    let (app, mut cx) = open_app(cx, dir, &config, true, store());
    wait_live(&mut cx, &app);
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    wait_live(&mut cx, &app);
    (app, cx)
}

fn exec(cx: &mut VisualTestContext, app: &App, sql: &str) {
    run_and_wait(cx, app, sql);
    app.read_with(cx, |app, _| {
        assert_eq!(app.ws.pane.last_error, None, "{sql}")
    });
}

fn scalar(cx: &mut VisualTestContext, app: &App, sql: &str) -> String {
    exec(cx, app, sql);
    cell(cx, app, 0, 0).unwrap_or_default()
}

fn put(cx: &mut VisualTestContext, input: &Entity<InputState>, text: &str) {
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.set_value(text.to_string(), window, cx)
        })
    });
}

fn show_dba(cx: &mut VisualTestContext, app: &App, tab: DbaTab) {
    app.update(cx, |app, cx| {
        app.active_rail = RailSection::Dashboard;
        app.open_dba_tab(tab, cx);
    });
    draw(cx);
}

/// Clicks over the content area on a grid until `done`. The app's buttons
/// are plain divs without test ids, so they are found by where they react.
/// A click that leaves the screen under test (another tab) is undone.
fn click_until(
    cx: &mut VisualTestContext,
    app: &App,
    what: &str,
    done: impl Fn(&NexqlDesktopApp) -> bool,
) -> (f32, f32) {
    click_below(cx, app, 70., what, done)
}

/// `click_until`, leaving alone what is above `top`.
fn click_below(
    cx: &mut VisualTestContext,
    app: &App,
    top: f32,
    what: &str,
    done: impl Fn(&NexqlDesktopApp) -> bool,
) -> (f32, f32) {
    let size = cx.update(|window, _| window.viewport_size());
    let (w, h) = (f32::from(size.width), f32::from(size.height));
    let place = |app: &NexqlDesktopApp| {
        (
            app.active_rail,
            app.ws.dba.tab,
            app.active_result_tab,
            app.palette_open,
            app.panel_open,
        )
    };
    draw(cx);
    let home = app.read_with(cx, |app, _| place(app));
    let mut y = top;
    while y < h - 30. {
        // The dashboard has no sidebar beside it; elsewhere it is skipped.
        let mut x = if home.0 == RailSection::Dashboard {
            58.
        } else {
            300.
        };
        while x < w - 10. {
            cx.simulate_click(point(px(x), px(y)), Modifiers::none());
            if app.read_with(cx, |app, _| done(app)) {
                draw(cx);
                return (x, y);
            }
            if app.read_with(cx, |app, _| place(app)) != home {
                app.update(cx, |app, cx| {
                    app.active_rail = home.0;
                    app.ws.dba.tab = home.1;
                    app.active_result_tab = home.2;
                    app.palette_open = home.3;
                    app.panel_open = home.4;
                    cx.notify();
                });
                draw(cx);
            }
            x += 24.;
        }
        // A click may have opened a menu that now swallows the rest.
        cx.simulate_keystrokes("escape");
        draw(cx);
        y += 12.;
    }
    panic!("nothing on screen does: {what}");
}

fn compare(cx: &mut VisualTestContext, app: &App) -> Result<DataComparison, String> {
    app.update(cx, |app, cx| app.run_data_compare(cx));
    wait_until(cx, app, "data compare", |app, _| {
        !app.ws.dba.data_compare.running
    });
    draw(cx);
    app.read_with(cx, |app, _| {
        app.ws.dba.data_compare.result.clone().expect("a result")
    })
}

#[gpui_kit::test]
fn data_compare_finds_differences_and_its_script_syncs_them(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = live_app(cx, dir.path(), &url);
    exec(
        &mut cx,
        &app,
        "DROP SCHEMA IF EXISTS cov_data_cmp CASCADE; CREATE SCHEMA cov_data_cmp; \
         CREATE TABLE cov_data_cmp.src (id int PRIMARY KEY, name text, qty int); \
         CREATE TABLE cov_data_cmp.dst (id int PRIMARY KEY, name text, qty int); \
         CREATE TABLE cov_data_cmp.nokey (id int); \
         CREATE TABLE cov_data_cmp.otherkey (id int, name text PRIMARY KEY, qty int); \
         INSERT INTO cov_data_cmp.src VALUES (1,'same',1),(2,'new',20),(3,'only-src',NULL); \
         INSERT INTO cov_data_cmp.dst VALUES (1,'same',1),(2,'old',2),(4,'only-dst',4)",
    );
    show_dba(&mut cx, &app, DbaTab::DataCompare);

    let (source_table, target_table) = app.read_with(&cx, |app, _| {
        let dc = &app.ws.dba.data_compare;
        (dc.source_table.clone(), dc.target_table.clone())
    });
    put(&mut cx, &source_table, "cov_data_cmp.src");
    put(&mut cx, &target_table, "cov_data_cmp.dst");
    let c = compare(&mut cx, &app).unwrap();
    assert_eq!(
        (c.left_total, c.right_total, c.identical),
        (3, 3, 1),
        "{c:?}"
    );
    assert_eq!(c.count(DiffKind::Changed), 1);
    assert_eq!(c.count(DiffKind::OnlyLeft), 1);
    assert_eq!(c.count(DiffKind::OnlyRight), 1);

    // Each filter hides its rows; with all off the list says so.
    for kind in DiffKind::ALL {
        app.update(&mut cx, |app, cx| {
            app.ws.dba.data_compare.shown.remove(&kind);
            cx.notify();
        });
        draw(&mut cx);
    }

    // The script opens in a tab and is never run by itself.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_data_sync_script(window, cx)
    });
    let script = app.read_with(&cx, |app, cx| {
        assert_eq!(app.tabs[app.active_tab].title, "data_sync.sql");
        assert!(app.ws.running.is_none());
        app.editor.read(cx).value().to_string()
    });
    assert!(script.contains("INSERT INTO"), "{script}");
    assert!(script.contains("UPDATE"), "{script}");
    assert!(script.contains("-- DELETE FROM"), "{script}");
    exec(&mut cx, &app, &script);
    show_dba(&mut cx, &app, DbaTab::DataCompare);
    let c = compare(&mut cx, &app).unwrap();
    assert_eq!(
        (c.identical, c.count(DiffKind::OnlyRight), c.total_diffs()),
        (3, 1, 1)
    );

    // Identical tables say so.
    put(&mut cx, &target_table, "");
    let c = compare(&mut cx, &app).unwrap();
    assert_eq!((c.identical, c.total_diffs()), (3, 0));

    // Each way it can refuse.
    for (src, dst, expect) in [
        ("cov_data_cmp.nokey", "cov_data_cmp.nokey", "primary key"),
        (
            "cov_data_cmp.src",
            "cov_data_cmp.otherkey",
            "Primary keys differ",
        ),
        ("cov_data_cmp.missing", "", "Source:"),
        ("cov_data_cmp.src", "cov_data_cmp.missing", "Target:"),
        ("", "", ""),
    ] {
        put(&mut cx, &source_table, src);
        put(&mut cx, &target_table, dst);
        let err = compare(&mut cx, &app).unwrap_err();
        assert!(err.contains(expect), "{src} -> {dst}: {err}");
    }
    exec(&mut cx, &app, "DROP SCHEMA cov_data_cmp CASCADE");
}

#[gpui_kit::test]
fn data_compare_of_queries_checks_keys_and_connections(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = live_app(cx, dir.path(), &url);
    show_dba(&mut cx, &app, DbaTab::DataCompare);
    click_until(&mut cx, &app, "switch to query mode", |app| {
        app.ws.dba.data_compare.mode == super::super::data_compare_view::CompareMode::Query
    });
    draw(&mut cx);
    let (left, right, keys, database) = app.read_with(&cx, |app, _| {
        let dc = &app.ws.dba.data_compare;
        (
            dc.source_query.clone(),
            dc.target_query.clone(),
            dc.key_columns.clone(),
            dc.source_database.clone(),
        )
    });
    put(
        &mut cx,
        &left,
        "SELECT * FROM (VALUES (1,'a'),(2,'b')) v(id, name);",
    );
    put(
        &mut cx,
        &right,
        "SELECT * FROM (VALUES (1,'a'),(2,'c')) v(id, name)",
    );
    let c = compare(&mut cx, &app).unwrap();
    assert_eq!((c.identical, c.count(DiffKind::Changed)), (1, 1));
    assert!(c.source.label.ends_with("(query)"), "{}", c.source.label);
    // No table to write to, so the script names a placeholder.
    let script = crate::data_sync::sync_script(&c);
    assert!(script.contains("UPDATE target_table SET"), "{script}");

    // A blank target query means the same query.
    put(&mut cx, &right, "");
    assert_eq!(compare(&mut cx, &app).unwrap().identical, 2);

    for (key, expect) in [("", "at least one key"), ("nope", "was not found")] {
        put(&mut cx, &keys, key);
        let err = compare(&mut cx, &app).unwrap_err();
        assert!(err.contains(expect), "{err}");
    }
    put(&mut cx, &keys, "id");
    for (l, r, expect) in [
        ("DELETE FROM pg_class", "", "read-only"),
        ("SELECT 1 AS id", "SELECT 1 AS other", "share no column"),
        ("SELECT nope", "", "Could not inspect"),
        ("SELECT 1 AS id", "SELECT nope", "Target:"),
    ] {
        put(&mut cx, &left, l);
        put(&mut cx, &right, r);
        let err = compare(&mut cx, &app).unwrap_err();
        assert!(err.contains(expect), "{l} / {r}: {err}");
    }

    // Another connection for the source, then one that cannot be reached.
    put(&mut cx, &left, "SELECT 1 AS id");
    put(&mut cx, &right, "");
    app.update(&mut cx, |app, _| {
        app.ws.dba.data_compare.source_profile = Some("again".into())
    });
    draw(&mut cx);
    assert_eq!(compare(&mut cx, &app).unwrap().identical, 1);
    put(&mut cx, &database, "cov_data_no_such_db");
    let err = compare(&mut cx, &app).unwrap_err();
    assert!(err.starts_with("Source connection:"), "{err}");
    put(&mut cx, &database, "");
    for (name, expect) in [("gone", "Source connection:"), ("nobody", "was not found")] {
        app.update(&mut cx, |app, _| {
            app.ws.dba.data_compare.source_profile = Some(name.into())
        });
        let err = compare(&mut cx, &app).unwrap_err();
        assert!(err.contains(expect), "{err}");
    }

    // Cancel drops the run; a stale reply is ignored.
    app.update(&mut cx, |app, cx| {
        app.ws.dba.data_compare.source_profile = None;
        app.run_data_compare(cx);
        assert!(app.ws.dba.data_compare.running);
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.cancel_data_compare(cx);
        assert!(app.ws.dba.data_compare.cancel.is_none());
        app.ws.dba.data_compare.forget_server();
        assert!(!app.ws.dba.data_compare.running);
        assert!(app.ws.dba.data_compare.result.is_none());
        app.on_data_compare(0, Err("stale".into()));
        assert!(app.ws.dba.data_compare.result.is_none());
    });
}

fn search(cx: &mut VisualTestContext, app: &App) {
    app.update(cx, |app, cx| app.start_data_search(cx));
    wait_until(cx, app, "data search", |app, _| {
        let s = &app.ws.dba.data_search;
        !s.planning && !s.running
    });
    draw(cx);
}

#[gpui_kit::test]
fn data_search_matches_rows_by_mode_case_and_type(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = live_app(cx, dir.path(), &url);
    exec(
        &mut cx,
        &app,
        "DROP SCHEMA IF EXISTS cov_data_find CASCADE; CREATE SCHEMA cov_data_find; \
         CREATE TABLE cov_data_find.people (id int PRIMARY KEY, name text, note text, num int); \
         INSERT INTO cov_data_find.people VALUES (1,'Needle','x',4242),(2,'needle two','has needle',1),(3,'hay',NULL,2); \
         CREATE TABLE cov_data_find.loose (word text); INSERT INTO cov_data_find.loose VALUES ('a needle'); \
         CREATE VIEW cov_data_find.boom AS SELECT (1/(g - g))::text AS bad FROM generate_series(1,2) g",
    );
    show_dba(&mut cx, &app, DbaTab::DataSearch);
    let (needle, scope, limit, timeout) = app.read_with(&cx, |app, _| {
        let s = &app.ws.dba.data_search;
        (
            s.needle_input.clone(),
            s.scope_input.clone(),
            s.limit_input.clone(),
            s.timeout_input.clone(),
        )
    });

    // Nothing to look for, and a scope that does not parse.
    search(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        assert_eq!(
            app.ws.dba.data_search.error.as_deref(),
            Some("Type the text to look for.")
        );
    });
    put(&mut cx, &needle, "needle");
    put(&mut cx, &scope, "\"open");
    search(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        assert_eq!(
            app.ws.dba.data_search.error.as_deref(),
            Some("A quote is not closed.")
        );
    });

    put(&mut cx, &scope, "cov_data_find, cov_data_nowhere");
    put(&mut cx, &limit, "50");
    put(&mut cx, &timeout, "5");
    search(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        let s = &app.ws.dba.data_search;
        assert_eq!(s.error, None);
        assert_eq!((s.total_hits, s.total_tables, s.done_tables), (3, 2, 2));
        assert_eq!(s.missing, ["cov_data_nowhere"]);
        assert!(s.searched && !s.cancelled && !s.truncated);
    });

    // A hit opens as a SELECT of that row; a group header folds it away.
    click_until(&mut cx, &app, "open a hit", |app| {
        app.tabs[app.active_tab].title.ends_with("_hit.sql")
    });
    app.read_with(&cx, |app, cx| {
        let sql = app.editor.read(cx).value().to_string();
        assert!(sql.contains("cov_data_find"), "{sql}");
    });
    show_dba(&mut cx, &app, DbaTab::DataSearch);

    for (mode, case, expect) in [
        (MatchMode::Contains, true, 2),
        (MatchMode::Exact, false, 1),
        (MatchMode::Exact, true, 0),
        (MatchMode::Regex, false, 3),
        (MatchMode::Regex, true, 2),
    ] {
        app.update(&mut cx, |app, _| {
            app.ws.dba.data_search.mode = mode;
            app.ws.dba.data_search.match_case = case;
        });
        search(&mut cx, &app);
        app.read_with(&cx, |app, _| {
            assert_eq!(app.ws.dba.data_search.total_hits, expect, "{mode:?} {case}");
        });
    }

    // Numbers are only looked at with every column type.
    put(&mut cx, &needle, "4242");
    search(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.dba.data_search.total_hits, 0)
    });
    click_until(&mut cx, &app, "all column types", |app| {
        app.ws.dba.data_search.all_types
    });
    search(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.dba.data_search.total_hits, 1)
    });
    click_until(&mut cx, &app, "match case off", |app| {
        !app.ws.dba.data_search.match_case
    });
    click_until(&mut cx, &app, "the Contains mode", |app| {
        app.ws.dba.data_search.mode == MatchMode::Contains
    });

    // A table that fails is reported beside the others.
    put(&mut cx, &scope, "cov_data_find.boom, cov_data_find.loose");
    put(&mut cx, &needle, "needle");
    search(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        let s = &app.ws.dba.data_search;
        assert_eq!((s.total_hits, s.total_tables), (1, 2));
    });

    // The Search button does the same.
    let before = app.read_with(&cx, |app, _| app.ws.dba.data_search.request);
    click_until(&mut cx, &app, "press Search", |app| {
        app.ws.dba.data_search.request > before
    });
    wait_until(&mut cx, &app, "button search", |app, _| {
        !app.ws.dba.data_search.planning && !app.ws.dba.data_search.running
    });

    // Cancelled before the first table is read.
    put(&mut cx, &scope, "cov_data_find");
    app.update(&mut cx, |app, cx| app.start_data_search(cx));
    app.update(&mut cx, |app, cx| {
        app.cancel_data_search(cx);
        app.ws.dba.data_search.forget_server();
        assert!(!app.ws.dba.data_search.searched);
        assert_eq!(app.ws.dba.data_search.total_hits, 0);
    });
    draw(&mut cx);
    exec(&mut cx, &app, "DROP SCHEMA cov_data_find CASCADE");
}

#[gpui_kit::test]
fn data_search_warns_about_large_tables_and_stops_at_the_hit_cap(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = live_app(cx, dir.path(), &url);
    let mut sql = String::from(
        "DROP SCHEMA IF EXISTS cov_data_big CASCADE; CREATE SCHEMA cov_data_big; \
         DROP SCHEMA IF EXISTS cov_data_cap CASCADE; CREATE SCHEMA cov_data_cap; \
         CREATE TABLE cov_data_big.small (v text); INSERT INTO cov_data_big.small VALUES ('zz');",
    );
    for i in 0..10 {
        sql.push_str(&format!(
            "CREATE TABLE cov_data_big.huge{i} (v text); INSERT INTO cov_data_big.huge{i} VALUES ('zz');"
        ));
    }
    for i in 0..11 {
        sql.push_str(&format!(
            "CREATE TABLE cov_data_cap.t{i:02} (v text); INSERT INTO cov_data_cap.t{i:02} SELECT 'zz' FROM generate_series(1,500);"
        ));
    }
    exec(&mut cx, &app, &sql);
    // Only the planner's estimate says they are large.
    exec(
        &mut cx,
        &app,
        "UPDATE pg_class SET reltuples = 9000000 WHERE relkind = 'r' AND relname ~ '^huge' \
         AND relnamespace = 'cov_data_big'::regnamespace",
    );
    show_dba(&mut cx, &app, DbaTab::DataSearch);
    let (needle, scope, limit) = app.read_with(&cx, |app, _| {
        let s = &app.ws.dba.data_search;
        (
            s.needle_input.clone(),
            s.scope_input.clone(),
            s.limit_input.clone(),
        )
    });
    put(&mut cx, &needle, "zz");
    put(&mut cx, &scope, "cov_data_big");

    // Nothing is read until the warning is answered.
    search(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        let s = &app.ws.dba.data_search;
        assert_eq!(s.error, None);
        assert!(!s.searched);
    });
    // "Search all" is the first button of the warning.
    // Cancelling while it waits leaves every table unread.
    app.update(&mut cx, |app, cx| {
        app.cancel_data_search(cx);
        assert!(!app.ws.dba.data_search.searched);
        app.ws.dba.data_search.forget_server();
        assert_eq!(app.ws.dba.data_search.total_tables, 0);
    });
    draw(&mut cx);

    put(&mut cx, &scope, "cov_data_cap");
    put(&mut cx, &limit, "500");
    search(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        let s = &app.ws.dba.data_search;
        assert!(s.truncated);
        assert_eq!(s.total_hits, crate::data_search::MAX_HITS);
    });
    exec(
        &mut cx,
        &app,
        "DROP SCHEMA cov_data_big CASCADE; DROP SCHEMA cov_data_cap CASCADE",
    );
}

fn diff(cx: &mut VisualTestContext, app: &App) -> Result<Comparison, String> {
    app.update(cx, |app, cx| app.run_schema_diff(cx));
    wait_until(cx, app, "schema diff", |app, _| !app.ws.dba.diff.running);
    draw(cx);
    app.read_with(cx, |app, _| {
        app.ws.dba.diff.result.clone().expect("a result")
    })
}

#[gpui_kit::test]
fn schema_diff_lists_differences_and_its_script_applies_them(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = live_app(cx, dir.path(), &url);
    exec(
        &mut cx,
        &app,
        "DROP SCHEMA IF EXISTS cov_data_a CASCADE; CREATE SCHEMA cov_data_a; \
         DROP SCHEMA IF EXISTS cov_data_b CASCADE; CREATE SCHEMA cov_data_b; \
         DROP SCHEMA IF EXISTS cov_data_empty CASCADE; CREATE SCHEMA cov_data_empty; \
         CREATE TABLE cov_data_a.same (id int PRIMARY KEY); CREATE TABLE cov_data_b.same (id int PRIMARY KEY); \
         CREATE TABLE cov_data_a.changed (id int PRIMARY KEY, name text NOT NULL DEFAULT 'x', extra int); \
         CREATE TABLE cov_data_b.changed (id int PRIMARY KEY, name text, gone int); \
         CREATE INDEX changed_extra ON cov_data_a.changed (extra); \
         CREATE TABLE cov_data_a.fresh (id int); CREATE TABLE cov_data_b.stale (id int)",
    );
    show_dba(&mut cx, &app, DbaTab::SchemaDiff);
    let (source, target, database) = app.read_with(&cx, |app, _| {
        let d = &app.ws.dba.diff;
        (
            d.source_schema.clone(),
            d.target_schema.clone(),
            d.source_database.clone(),
        )
    });
    put(&mut cx, &source, "cov_data_a");
    put(&mut cx, &target, "cov_data_b");
    let c = diff(&mut cx, &app).unwrap();
    let presence = |name: &str| {
        c.tables
            .iter()
            .find(|t| t.name == name)
            .map(Comparison::presence)
    };
    assert_eq!(presence("same"), Some(Presence::Identical));
    assert_eq!(presence("changed"), Some(Presence::Different));
    assert_eq!(presence("fresh"), Some(Presence::SourceOnly));
    assert_eq!(presence("stale"), Some(Presence::TargetOnly));
    app.read_with(&cx, |app, _| {
        assert!(app.ws.dba.diff.open.contains("changed"));
    });

    // Rows open and close; filters show the identical ones too.
    click_until(&mut cx, &app, "show identical tables", |app| {
        app.ws.dba.diff.shown.contains(&Presence::Identical)
    });
    draw(&mut cx);
    click_below(&mut cx, &app, 150., "open another table", |app| {
        app.ws.dba.diff.open.iter().any(|name| name != "changed")
    });
    app.update(&mut cx, |app, cx| {
        app.ws.dba.diff.open = c.tables.iter().map(|t| t.name.clone()).collect();
        cx.notify();
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.ws.dba.diff.shown.clear();
        cx.notify();
    });
    draw(&mut cx);

    app.update(&mut cx, |app, _| app.ws.dba.diff.source_profile = None);
    put(&mut cx, &source, "cov_data_a");
    put(&mut cx, &target, "cov_data_b");
    put(&mut cx, &database, "");
    diff(&mut cx, &app).unwrap();
    app.update_in(&mut cx, |app, window, cx| {
        app.open_schema_diff_script(window, cx)
    });
    let script = app.read_with(&cx, |app, cx| {
        assert_eq!(app.tabs[app.active_tab].title, "schema_diff.sql");
        app.editor.read(cx).value().to_string()
    });
    assert!(script.contains("cov_data_b"), "{script}");
    exec(&mut cx, &app, &script);
    show_dba(&mut cx, &app, DbaTab::SchemaDiff);
    let c = diff(&mut cx, &app).unwrap();
    // Only the table the script leaves alone (drops are commented) differs.
    for t in &c.tables {
        let want = match t.name.as_str() {
            "stale" => Presence::TargetOnly,
            // Its extra column `gone` is only dropped by hand.
            "changed" => Presence::Different,
            _ => Presence::Identical,
        };
        assert_eq!(Comparison::presence(t), want, "{}: {script}", t.name);
    }
    let changed = c.tables.iter().find(|t| t.name == "changed").unwrap();
    let left: Vec<String> = crate::schema_compare::parts(changed)
        .into_iter()
        .filter(|p| p.presence != Presence::Identical)
        .map(|p| p.name)
        .collect();
    assert_eq!(left, ["gone"]);

    // Through another connection to the same server.
    app.update(&mut cx, |app, _| {
        app.ws.dba.diff.source_profile = Some("again".into())
    });
    assert_eq!(diff(&mut cx, &app).unwrap().tables.len(), c.tables.len());
    put(&mut cx, &database, "cov_data_no_such_db");
    let err = diff(&mut cx, &app).unwrap_err();
    assert!(err.starts_with("Source connection:"), "{err}");
    put(&mut cx, &database, "");
    for (name, expect) in [("gone", "Source connection:"), ("nobody", "was not found")] {
        app.update(&mut cx, |app, _| {
            app.ws.dba.diff.source_profile = Some(name.into())
        });
        let err = diff(&mut cx, &app).unwrap_err();
        assert!(err.contains(expect), "{err}");
    }
    app.update(&mut cx, |app, _| app.ws.dba.diff.source_profile = None);
    for (a, b, expect) in [
        ("cov_data_a", "cov_data_a", "same schema"),
        ("", "cov_data_a", "Name a schema"),
        ("cov_data_empty", "cov_data_nowhere", "has any table"),
    ] {
        put(&mut cx, &source, a);
        put(&mut cx, &target, b);
        let err = diff(&mut cx, &app).unwrap_err();
        assert!(err.contains(expect), "{a}/{b}: {err}");
    }
    app.update(&mut cx, |app, cx| {
        app.ws.dba.diff.forget_server();
        assert!(app.ws.dba.diff.result.is_none());
        app.on_schema_diff(0, Err("stale".into()));
        assert!(app.ws.dba.diff.result.is_none());
        cx.notify();
    });
    draw(&mut cx);
    exec(
        &mut cx,
        &app,
        "DROP SCHEMA cov_data_a CASCADE; DROP SCHEMA cov_data_b CASCADE; DROP SCHEMA cov_data_empty CASCADE",
    );
}

fn transfer(cx: &mut VisualTestContext, app: &App) -> Result<u64, String> {
    app.update(cx, |app, cx| {
        app.ws.dba.transfer.result = None;
        app.run_transfer(cx)
    });
    wait_until(cx, app, "transfer", |app, _| !app.ws.dba.transfer.running);
    draw(cx);
    app.read_with(cx, |app, _| {
        app.ws
            .dba
            .transfer
            .result
            .clone()
            .expect("a result")
            .map(|o| o.rows_copied)
    })
}

#[gpui_kit::test]
fn transfer_copies_rows_atomically_and_only_in_write_mode(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = live_app(cx, dir.path(), &url);
    exec(
        &mut cx,
        &app,
        "DROP SCHEMA IF EXISTS cov_data_tr CASCADE; CREATE SCHEMA cov_data_tr; \
         CREATE TABLE cov_data_tr.src (id serial PRIMARY KEY, name text); \
         CREATE TABLE cov_data_tr.dst (id serial PRIMARY KEY, name text); \
         CREATE TABLE cov_data_tr.plain (name text); \
         CREATE TABLE cov_data_tr.unrelated (other int); \
         INSERT INTO cov_data_tr.src (name) VALUES ('a'),('b'),(E'tab\\there'); \
         INSERT INTO cov_data_tr.dst VALUES (100, 'keep')",
    );
    show_dba(&mut cx, &app, DbaTab::Transfer);
    let (source, target, database) = app.read_with(&cx, |app, _| {
        let t = &app.ws.dba.transfer;
        (
            t.source_table.clone(),
            t.target_table.clone(),
            t.source_database.clone(),
        )
    });
    put(&mut cx, &source, "cov_data_tr.src");
    put(&mut cx, &target, "cov_data_tr.dst");

    assert_eq!(transfer(&mut cx, &app), Ok(3));
    app.read_with(&cx, |app, _| {
        let audit = app.env.state_store.list_audit(5).unwrap();
        assert!(audit.iter().any(|a| a.action == "transfer_table"));
    });
    assert_eq!(
        scalar(&mut cx, &app, "SELECT count(*) FROM cov_data_tr.dst"),
        "4"
    );

    // The sequence reminder opens as a comment to review.
    show_dba(&mut cx, &app, DbaTab::Transfer);
    app.update_in(&mut cx, |app, window, cx| {
        app.open_transfer_sequence_sql(window, cx)
    });
    app.read_with(&cx, |app, cx| {
        assert_eq!(app.tabs[app.active_tab].title, "advance_sequences.sql");
        assert!(app.editor.read(cx).value().contains("setval"));
    });

    // A duplicate key leaves the target as it was.
    show_dba(&mut cx, &app, DbaTab::Transfer);
    let err = transfer(&mut cx, &app).unwrap_err();
    assert!(err.starts_with("Target:"), "{err}");
    assert_eq!(
        scalar(&mut cx, &app, "SELECT count(*) FROM cov_data_tr.dst"),
        "4"
    );

    show_dba(&mut cx, &app, DbaTab::Transfer);
    click_until(&mut cx, &app, "truncate first", |app| {
        app.ws.dba.transfer.truncate_first
    });
    assert_eq!(transfer(&mut cx, &app), Ok(3));
    assert_eq!(
        scalar(&mut cx, &app, "SELECT count(*) FROM cov_data_tr.dst"),
        "3"
    );

    // Same name on both sides by default; no sequence, no reminder.
    show_dba(&mut cx, &app, DbaTab::Transfer);
    app.update(&mut cx, |app, _| app.ws.dba.transfer.truncate_first = false);
    put(&mut cx, &target, "cov_data_tr.plain");
    assert_eq!(transfer(&mut cx, &app), Ok(3));
    let tabs = app.read_with(&cx, |app, _| app.tabs.len());
    app.update_in(&mut cx, |app, window, cx| {
        app.open_transfer_sequence_sql(window, cx);
        assert_eq!(app.tabs.len(), tabs);
    });

    for (dst, expect) in [
        ("cov_data_tr.unrelated", "No matching column"),
        ("cov_data_tr.missing", "Target:"),
    ] {
        put(&mut cx, &target, dst);
        let err = transfer(&mut cx, &app).unwrap_err();
        assert!(err.contains(expect), "{err}");
    }
    put(&mut cx, &source, "cov_data_tr.missing");
    let err = transfer(&mut cx, &app).unwrap_err();
    assert!(err.starts_with("Source:"), "{err}");
    put(&mut cx, &source, "cov_data_tr.src");
    put(&mut cx, &target, "cov_data_tr.plain");

    app.update(&mut cx, |app, _| {
        app.ws.dba.transfer.source_profile = Some("again".into())
    });
    assert_eq!(transfer(&mut cx, &app), Ok(3));
    put(&mut cx, &database, "cov_data_no_such_db");
    let err = transfer(&mut cx, &app).unwrap_err();
    assert!(err.starts_with("Source connection:"), "{err}");
    put(&mut cx, &database, "");
    for (name, expect) in [("gone", "Source connection:"), ("nobody", "was not found")] {
        app.update(&mut cx, |app, _| {
            app.ws.dba.transfer.source_profile = Some(name.into())
        });
        let err = transfer(&mut cx, &app).unwrap_err();
        assert!(err.contains(expect), "{err}");
    }

    // Cancel, then forget the server.
    app.update(&mut cx, |app, cx| {
        app.ws.dba.transfer.source_profile = None;
        app.run_transfer(cx);
        assert!(app.ws.dba.transfer.running);
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.cancel_transfer(cx);
        assert!(app.ws.dba.transfer.cancel.is_none());
        app.ws.dba.transfer.forget_server();
        assert!(!app.ws.dba.transfer.running);
        app.on_transfer(0, Err("stale".into()));
        assert!(app.ws.dba.transfer.result.is_none());
    });

    // READ refuses before anything is opened.
    app.update(&mut cx, |app, cx| app.set_access_mode(AccessMode::Read, cx));
    wait_live(&mut cx, &app);
    show_dba(&mut cx, &app, DbaTab::Transfer);
    app.update(&mut cx, |app, cx| {
        app.run_transfer(cx);
        assert!(!app.ws.dba.transfer.running);
        assert!(app.ws.dba.transfer.result.is_none());
    });
    draw(&mut cx);
    exec(&mut cx, &app, "SELECT 1");
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    wait_live(&mut cx, &app);
    exec(&mut cx, &app, "DROP SCHEMA cov_data_tr CASCADE");
}

#[gpui_kit::test]
fn the_dba_tools_explain_themselves_without_a_server(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    for tab in [
        DbaTab::DataCompare,
        DbaTab::DataSearch,
        DbaTab::SchemaDiff,
        DbaTab::Transfer,
    ] {
        show_dba(&mut cx, &app, tab);
    }
    app.update_in(&mut cx, |app, window, cx| {
        app.run_data_compare(cx);
        app.run_schema_diff(cx);
        app.run_transfer(cx);
        app.start_data_search(cx);
        assert_eq!(
            app.ws.dba.data_search.error.as_deref(),
            Some("Connect to a server first.")
        );
        assert!(!app.ws.dba.data_compare.running);
        assert!(!app.ws.dba.diff.running);
        assert!(!app.ws.dba.transfer.running);
        let tabs = app.tabs.len();
        app.open_data_sync_script(window, cx);
        app.open_schema_diff_script(window, cx);
        app.open_transfer_sequence_sql(window, cx);
        assert_eq!(app.tabs.len(), tabs);
    });
    draw(&mut cx);
}

fn show_panel(cx: &mut VisualTestContext, app: &App, tab: ResultTab) {
    app.update(cx, |app, cx| {
        app.active_rail = RailSection::Sql;
        app.panel_open = true;
        app.show_result_tab(tab);
        cx.notify();
    });
    draw(cx);
}

#[gpui_kit::test]
fn history_keys_select_open_copy_and_rerun_past_queries(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = live_app(cx, dir.path(), &url);
    show_panel(&mut cx, &app, ResultTab::History);
    exec(&mut cx, &app, "SELECT current_user AS cov_data_h");
    run_and_wait(&mut cx, &app, "SELECT * FROM cov_data_no_such_table");
    exec(&mut cx, &app, "SELECT pg_sleep(1.1) AS cov_data_slow");
    show_panel(&mut cx, &app, ResultTab::History);

    let ids: Vec<String> = app.read_with(&cx, |app, _| {
        app.shown_history().iter().map(|e| e.id.clone()).collect()
    });
    assert_eq!(ids.len(), 3);
    let key = |cx: &mut VisualTestContext, k: HistoryKey| {
        let used = app.update_in(cx, |app, window, cx| app.history_key(k, window, cx));
        draw(cx);
        used
    };
    let selected =
        |cx: &VisualTestContext| app.read_with(cx, |app, _| app.history_ui.selected.clone());

    // Nothing is selected yet, so there is nothing to act on.
    for k in [
        HistoryKey::Toggle,
        HistoryKey::Close,
        HistoryKey::Open,
        HistoryKey::Copy,
    ] {
        assert!(!key(&mut cx, k), "{k:?}");
    }
    assert!(key(&mut cx, HistoryKey::Up));
    assert_eq!(selected(&cx).as_ref(), ids.last());
    assert!(key(&mut cx, HistoryKey::Up));
    assert_eq!(selected(&cx).as_ref(), Some(&ids[1]));
    assert!(key(&mut cx, HistoryKey::Toggle));
    // The open row follows the selection.
    assert!(key(&mut cx, HistoryKey::Down));
    app.read_with(&cx, |app, _| {
        assert_eq!(app.history_ui.expanded.as_ref(), Some(&ids[2]));
    });
    assert!(key(&mut cx, HistoryKey::Toggle));
    app.read_with(&cx, |app, _| assert_eq!(app.history_ui.expanded, None));
    assert!(key(&mut cx, HistoryKey::Toggle));
    assert!(key(&mut cx, HistoryKey::Close));
    assert!(key(&mut cx, HistoryKey::Close));
    assert_eq!(selected(&cx), None);

    // The failed filter leaves only the failure, with its details.
    assert!(key(&mut cx, HistoryKey::FailedOnly));
    assert!(key(&mut cx, HistoryKey::Down));
    assert!(key(&mut cx, HistoryKey::Toggle));
    app.read_with(&cx, |app, _| {
        let shown = app.shown_history();
        assert_eq!(shown.len(), 1);
        assert!(shown[0].sql_text.contains("cov_data_no_such_table"));
    });
    assert!(key(&mut cx, HistoryKey::Copy));
    let copied = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
    assert!(copied.contains("cov_data_no_such_table"));
    let tabs = app.read_with(&cx, |app, _| app.tabs.len());
    assert!(key(&mut cx, HistoryKey::Open));
    app.read_with(&cx, |app, _| {
        assert_eq!(app.tabs.len(), tabs + 1);
        assert!(app.ws.running.is_none());
    });
    show_panel(&mut cx, &app, ResultTab::History);
    assert!(key(&mut cx, HistoryKey::RunAgain));
    wait_until(&mut cx, &app, "run again", |app, _| {
        app.ws.running.is_none()
    });
    app.read_with(&cx, |app, _| assert!(app.ws.pane.last_error.is_some()));
    show_panel(&mut cx, &app, ResultTab::History);
    assert!(key(&mut cx, HistoryKey::FailedOnly));

    // The row, and its run button, answer to the mouse.
    let target = app.read_with(&cx, |app, _| {
        app.shown_history()
            .iter()
            .find(|e| e.sql_text.contains("cov_data_h"))
            .map(|e| e.id.clone())
            .unwrap()
    });
    app.update(&mut cx, |app, _| {
        app.history_ui.selected = None;
        app.history_ui.expanded = None;
    });
    show_panel(&mut cx, &app, ResultTab::History);
    let name: &'static str = Box::leak(format!("history-row-{target}").into_boxed_str());
    let row = cx.debug_bounds(name).expect("the row is drawn");
    cx.simulate_click(
        point(row.origin.x + px(40.), row.center().y),
        Modifiers::none(),
    );
    assert_eq!(selected(&cx), Some(target.clone()));
    draw(&mut cx);
    let tabs = app.read_with(&cx, |app, _| app.tabs.len());
    let name: &'static str = Box::leak(format!("history-run-{target}").into_boxed_str());
    let run = cx.debug_bounds(name).expect("the run button is drawn");
    cx.simulate_click(run.center(), Modifiers::none());
    wait_until(&mut cx, &app, "run from the row", |app, _| {
        app.ws.running.is_none()
    });
    app.read_with(&cx, |app, _| assert_eq!(app.tabs.len(), tabs + 1));
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("postgres"));
    show_panel(&mut cx, &app, ResultTab::History);

    // The keyboard reaches the list once it has the focus.
    cx.simulate_keystrokes("j enter escape");
}

fn exported(dir: &Path, ext: &str) -> String {
    let path = std::fs::read_dir(dir.join("data/exports"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == ext))
        .unwrap_or_else(|| panic!("no .{ext} export"));
    String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned()
}

#[gpui_kit::test]
fn exports_are_written_previewed_copied_and_deleted(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = live_app(cx, dir.path(), &url);
    // Nothing to export yet.
    app.update(&mut cx, |app, cx| {
        app.export_results(false, cx);
        app.open_exports_folder(cx);
        assert!(app.exports.files.is_empty());
    });
    show_panel(&mut cx, &app, ResultTab::Exports);
    exec(
        &mut cx,
        &app,
        "SELECT g AS id, 'name-' || g AS name FROM generate_series(1, 2) g",
    );
    app.update(&mut cx, |app, cx| {
        app.export_results(false, cx);
        app.export_results(true, cx);
        app.export_results_as(RowFormat::Markdown, cx);
        app.export_results_xlsx(cx);
    });
    assert_eq!(exported(dir.path(), "csv").lines().count(), 3);
    assert!(exported(dir.path(), "json").contains("name-2"));
    assert!(exported(dir.path(), "md").contains("| name-1"));
    assert!(exported(dir.path(), "xlsx").starts_with("PK"));
    let folder = dir.path().join("data/exports");
    std::fs::write(folder.join("empty.txt"), "").unwrap();
    std::fs::write(folder.join("big.log"), "line\n".repeat(60_000)).unwrap();
    let file = std::fs::File::create(folder.join("huge.csv")).unwrap();
    file.set_len(17 * 1024 * 1024).unwrap();

    app.update(&mut cx, |app, cx| app.open_exports_panel(cx));
    app.update(&mut cx, |app, cx| {
        app.panel_open = true;
        app.refresh_exports(cx);
        assert_eq!(app.exports.files.len(), 7);
    });
    draw(&mut cx);
    assert!(cx.debug_bounds("exports-file-list").is_some());

    // Each file previews by what it is.
    let row = cx.debug_bounds("export-row-0").expect("a file row");
    cx.simulate_click(row.center(), Modifiers::none());
    app.read_with(&cx, |app, _| assert!(app.exports.selected.is_some()));
    draw(&mut cx);
    let names: Vec<String> = app.read_with(&cx, |app, _| {
        app.exports.files.iter().map(|f| f.name.clone()).collect()
    });
    for name in &names {
        app.update(&mut cx, |app, cx| app.select_export(name, cx));
        draw(&mut cx);
        app.read_with(&cx, |app, _| {
            match app.exports.preview.as_ref().expect("a preview") {
                ExportPreview::Binary { badge, .. } => assert_eq!(badge, "XLSX"),
                ExportPreview::Text {
                    truncated, text, ..
                } => {
                    assert_eq!(*truncated, name == "big.log" || name == "huge.csv");
                    assert_eq!(text.is_empty(), name == "empty.txt");
                }
                ExportPreview::Error(e) => panic!("{name}: {e}"),
            }
        });
    }
    app.update(&mut cx, |app, cx| {
        app.exports.preview = None;
        cx.notify();
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.exports.preview = Some(ExportPreview::Error("gone".into()));
        cx.notify();
    });
    draw(&mut cx);

    let csv = names
        .iter()
        .find(|n| n.ends_with(".csv") && *n != "huge.csv")
        .unwrap();
    let xlsx = names.iter().find(|n| n.ends_with(".xlsx")).unwrap();
    app.update(&mut cx, |app, cx| {
        app.copy_export_contents(csv, cx);
        let text = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
        assert!(text.contains("name-1"), "{text}");
        app.copy_export_path(csv, cx);
        let text = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
        assert!(text.ends_with(csv.as_str()), "{text}");
        for (name, expect) in [(xlsx.as_str(), "binary"), ("huge.csv", "too large")] {
            app.copy_export_contents(name, cx);
            assert!(app.messages.last().unwrap().contains(expect));
        }
        app.copy_export_path("../x", cx);
        assert!(app.messages.last().unwrap().contains("Could not copy"));
        app.open_export_file(csv, cx);
        assert!(app.messages.last().unwrap().contains("disabled in tests"));
        app.open_export_file("nope.csv", cx);
        assert!(app.messages.last().unwrap().contains("Could not open"));
        app.open_exports_folder(cx);
        assert!(app.delete_export("nope.csv", cx).is_err());
    });
    draw(&mut cx);

    // The toolbar and the preview's buttons.
    app.update(&mut cx, |app, cx| app.select_export(csv, cx));
    std::fs::write(folder.join("late.sql"), "SELECT 1;").unwrap();
    click_until(&mut cx, &app, "refresh", |app| {
        app.exports.files.iter().any(|f| f.name == "late.sql")
    });
    app.update(&mut cx, |app, cx| {
        app.select_export("late.sql", cx);
        app.delete_export("late.sql", cx).unwrap();
        assert!(app.exports.selected.is_none());
        assert!(!folder.join("late.sql").exists());
        // Gone behind the app's back: selecting and refreshing forget it.
        app.select_export("empty.txt", cx);
        std::fs::remove_file(folder.join("empty.txt")).unwrap();
        app.refresh_exports(cx);
        assert!(app.exports.selected.is_none());
        app.select_export("empty.txt", cx);
        assert!(app.exports.selected.is_none());
    });
    app.update(&mut cx, |app, cx| {
        app.select_export(csv, cx);
        app.delete_export(csv, cx).unwrap();
    });
    assert!(!folder.join(csv).exists());
    app.update(&mut cx, |app, cx| {
        let left = app.exports.files.len();
        assert_eq!(app.clear_exports(cx), Ok(left));
        assert!(app.exports.files.is_empty());
    });
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    draw(&mut cx);
}

fn settle_notebook(cx: &mut VisualTestContext, app: &App) {
    wait_until(cx, app, "notebook run", |app, _| {
        app.ws.running.is_none() && app.ws.notebook_queue.is_empty()
    });
    draw(cx);
}

#[gpui_kit::test]
fn notebook_cells_run_in_order_and_stop_at_a_failure(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = live_app(cx, dir.path(), &url);
    let path = dir.path().join("cov.pgsql");
    let doc = serde_json::json!({ "cells": [
        { "kind": "markdown", "value": "# Title", "language": "markdown" },
        { "kind": "sql", "value": "SELECT 1 AS cov_data_one", "language": "sql" },
        { "kind": "sql", "value": "SELECT * FROM cov_data_no_such_table", "language": "sql" },
        { "kind": "sql", "value": "SELECT 3 AS three", "language": "sql" },
    ]});
    std::fs::write(&path, doc.to_string()).unwrap();
    app.update_in(&mut cx, |app, window, cx| {
        app.open_notebook_file(&dir.path().join("none.pgsql"), window, cx);
        assert!(app.messages.last().unwrap().contains("Could not open"));
        app.open_notebook_file(&path, window, cx);
        app.active_rail = RailSection::Notebooks;
        assert_eq!(app.notebook.cells.len(), 4, "{:?}", app.messages);
    });
    draw(&mut cx);

    app.update(&mut cx, |app, cx| {
        app.run_all_notebook_cells(cx);
        app.run_all_notebook_cells(cx);
        assert!(app.messages.last().unwrap().contains("already running"));
    });
    draw(&mut cx);
    settle_notebook(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        let cells = &app.notebook.cells;
        assert!(matches!(cells[1].status, CellRunStatus::Ok { rows: 1, .. }));
        assert_eq!(cells[1].output.as_ref().unwrap().columns, ["cov_data_one"]);
        assert!(matches!(cells[2].status, CellRunStatus::Error(_)));
        assert!(
            matches!(cells[3].status, CellRunStatus::Idle),
            "not reached"
        );
        assert_eq!(cells[1].exec, Some(1));
        assert_eq!(cells[2].exec, Some(2));
    });

    // Editing the rows of an older result runs the cell again first.
    let id = app.read_with(&cx, |app, _| app.notebook.cells[1].id);
    app.update(&mut cx, |app, cx| app.edit_notebook_rows(id, cx));
    settle_notebook(&mut cx, &app);
    wait_until(&mut cx, &app, "edit mode", |app, _| app.ws.pane.edit_mode);
    app.update(&mut cx, |app, cx| {
        assert_eq!(app.notebook.cells[1].exec, Some(3));
        app.ws.pane.edit_mode = false;
        app.edit_notebook_rows(id, cx);
        assert!(app.ws.pane.edit_mode, "already in the panel");
        app.ws.pane.edit_mode = false;
        app.active_rail = RailSection::Notebooks;
    });
    draw(&mut cx);

    // Keys: run and move on, run and insert, run on a note does nothing.
    app.update_in(&mut cx, |app, window, cx| {
        app.select_notebook_cell(3, window, cx);
        assert!(app.notebook_cell_key(CellKey::RunNext, window, cx));
        assert_eq!(app.notebook.cells.len(), 5);
        assert_eq!(app.notebook.active_cell, 4);
    });
    settle_notebook(&mut cx, &app);
    app.update_in(&mut cx, |app, window, cx| {
        assert!(matches!(
            app.notebook.cells[3].status,
            CellRunStatus::Ok { .. }
        ));
        app.select_notebook_cell(1, window, cx);
        app.edit_notebook_cell(window, cx);
        app.notebook_cell_key(CellKey::RunInsert, window, cx);
        assert_eq!(app.notebook.cells.len(), 6);
        assert_eq!(app.notebook.active_cell, 2);
    });
    settle_notebook(&mut cx, &app);
    app.update_in(&mut cx, |app, window, cx| {
        let runs = app.notebook.runs;
        // An empty cell and a note do not run.
        app.run_notebook_cell(2, cx);
        app.select_notebook_cell(0, window, cx);
        app.edit_notebook_cell(window, cx);
        app.run_notebook_from_key(window, cx);
        assert!(!app.notebook_ui.editing);
        app.run_notebook_from_key(window, cx);
        assert_eq!(app.notebook.runs, runs);
        app.select_notebook_cell(1, window, cx);
        app.run_notebook_from_key(window, cx);
    });
    settle_notebook(&mut cx, &app);

    // In the plain view the cell under the cursor runs.
    app.update_in(&mut cx, |app, window, cx| {
        app.toggle_notebook_view(window, cx);
        assert!(app.notebook_ui.text_view);
        app.run_notebook_from_key(window, cx);
    });
    settle_notebook(&mut cx, &app);
    let editor = app.read_with(&cx, |app, _| app.notebook_text_editor.clone());
    let text = app.read_with(&cx, |app, _| app.notebook.to_text());
    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.set_value(format!("{text}\n-- cov_data_added\n"), window, cx)
        })
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.toggle_notebook_view(window, cx);
        assert!(!app.notebook_ui.text_view);
        assert!(app.notebook.to_text().contains("cov_data_added"));
        app.save_notebook(window, cx);
    });
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("cov_data_added"), "{saved}");
    assert!(!saved.contains("\"outputs\":[{"), "{saved}");
}

#[gpui_kit::test]
fn notebook_keys_and_buttons_edit_the_cell_list(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| app.new_notebook(window, cx));
    draw(&mut cx);
    let count = |cx: &VisualTestContext| app.read_with(cx, |app, _| app.notebook.cells.len());
    let key = |cx: &mut VisualTestContext, k: CellKey| {
        let used = app.update_in(cx, |app, window, cx| app.notebook_cell_key(k, window, cx));
        draw(cx);
        used
    };
    let start = count(&cx);
    assert!(!key(&mut cx, CellKey::Leave), "not editing");
    assert!(key(&mut cx, CellKey::Up));
    assert!(key(&mut cx, CellKey::Up));
    assert!(key(&mut cx, CellKey::Down));
    assert!(key(&mut cx, CellKey::Edit));
    assert!(key(&mut cx, CellKey::Leave));
    assert!(key(&mut cx, CellKey::InsertAbove));
    assert!(key(&mut cx, CellKey::InsertBelow));
    assert_eq!(count(&cx), start + 2);
    assert!(key(&mut cx, CellKey::ToNote));
    app.read_with(&cx, |app, _| {
        assert!(app.notebook.active_cell().unwrap().is_markdown());
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.edit_notebook_cell(window, cx)
    });
    draw(&mut cx);
    assert!(key(&mut cx, CellKey::Leave));
    assert!(key(&mut cx, CellKey::ToSql));
    assert!(key(&mut cx, CellKey::MoveUp));
    assert!(key(&mut cx, CellKey::MoveDown));
    // D arms, another key disarms, D D deletes.
    assert!(key(&mut cx, CellKey::Delete));
    app.read_with(&cx, |app, _| assert!(app.notebook_ui.pending_delete));
    assert!(key(&mut cx, CellKey::Up));
    app.read_with(&cx, |app, _| assert!(!app.notebook_ui.pending_delete));
    assert!(key(&mut cx, CellKey::Delete));
    assert!(key(&mut cx, CellKey::Delete));
    assert_eq!(count(&cx), start + 1);
    assert!(key(&mut cx, CellKey::Down));

    // The hover toolbar of the selected cell.
    click_until(&mut cx, &app, "a toolbar or insert button", |app| {
        app.notebook.cells.len() != start + 1
    });
    draw(&mut cx);

    // The last cell empties instead of going.
    while count(&cx) > 1 {
        key(&mut cx, CellKey::Delete);
        key(&mut cx, CellKey::Delete);
    }
    key(&mut cx, CellKey::Delete);
    key(&mut cx, CellKey::Delete);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.notebook.cells.len(), 1);
        assert_eq!(app.notebook.cells[0].cell.value, "");
    });

    // An unsaved notebook is kept when another takes its place.
    app.update_in(&mut cx, |app, window, cx| {
        app.insert_notebook_cell(0, false, window, cx);
        app.notebook
            .update_cell_value(0, "SELECT 'cov_data_unsaved'".into());
        app.new_notebook(window, cx);
        let files = app.notebook_files();
        assert_eq!(files.len(), 1, "{:?}", app.messages);
        let kept = std::fs::read_to_string(&files[0].1).unwrap();
        assert!(kept.contains("cov_data_unsaved"), "{kept}");
        app.open_notebook_file(&files[0].1.clone(), window, cx);
        assert!(app.notebook.path.is_some());
        app.run_all_notebook_cells(cx);
        assert!(app.ws.running.is_none(), "offline");
    });
    draw(&mut cx);

    // Picking a path for a new notebook writes it there.
    app.update_in(&mut cx, |app, window, cx| {
        app.new_notebook(window, cx);
        app.save_notebook(window, cx);
    });
    let target = dir.path().join("picked.pgsql");
    let chosen = target.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    cx.run_until_parked();
    app.read_with(&cx, |app, _| {
        assert_eq!(app.notebook.path.as_deref(), Some(target.as_path()));
        assert_eq!(app.notebook.title, "picked.pgsql");
    });
    assert!(target.exists());
}

#[gpui_kit::test]
fn search_finds_objects_on_every_connection_and_opens_them(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = live_app(cx, dir.path(), &url);
    exec(
        &mut cx,
        &app,
        "DROP SCHEMA IF EXISTS cov_data_search CASCADE; CREATE SCHEMA cov_data_search; \
         CREATE TABLE cov_data_search.cov_data_needlebox (cov_data_needlecol int)",
    );
    app.update(&mut cx, |app, cx| app.set_access_mode(AccessMode::Read, cx));
    wait_live(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        assert!(app.search_hits("  ", 10).is_empty());
    });
    // The first search also reads the connections that are not open.
    let found = |app: &NexqlDesktopApp| {
        app.search_hits("cov_data_needle", 40)
            .iter()
            .any(|h| h.profile == "again")
            && app
                .search_hits("cov_data_needle", 40)
                .iter()
                .any(|h| h.profile == "local" && h.object.is_some())
    };
    wait_until(
        &mut cx,
        &app,
        "the other connection to be read",
        |app, _| {
            app.forget_search_cache();
            found(app)
        },
    );
    let hits = app.read_with(&cx, |app, _| app.search_hits("cov_data_needle", 40));
    let local = hits
        .iter()
        .find(|h| h.profile == "local" && h.object.is_some())
        .expect("a hit here")
        .clone();
    assert!(local.label().contains("cov_data_needle"));

    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Sql;
        app.table_filter = "cov_data_needle".into();
        cx.notify();
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.table_filter = "cov_data_matches_nothing_at_all".into();
        cx.notify();
    });
    draw(&mut cx);
    app.update(&mut cx, |app, _| {
        let marked = app.marked("cov_data_needlebox".into(), "needle");
        drop(marked);
        app.table_filter.clear();
    });

    app.update_in(&mut cx, |app, window, cx| {
        app.open_hit(&local, window, cx);
    });
    wait_until(&mut cx, &app, "the revealed table", |app, _| {
        app.ws
            .selected_object
            .as_ref()
            .is_some_and(|o| o.name == "cov_data_needlebox")
    });
    // A hit with no object opens its connection.
    let mut other = local.clone();
    other.profile = "again".into();
    other.object = None;
    app.update_in(&mut cx, |app, window, cx| app.open_hit(&other, window, cx));
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.profile.as_deref(), Some("again"));
    });
    wait_live(&mut cx, &app);
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    wait_live(&mut cx, &app);
    exec(&mut cx, &app, "DROP SCHEMA cov_data_search CASCADE");
}
