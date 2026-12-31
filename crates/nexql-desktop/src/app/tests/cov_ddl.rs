//! Coverage suite for the guided DDL dialogs, the import/export dialog and
//! table copy. Chips and fields have no test ids, so they are reached the way
//! a user reaches them: by clicking where they are drawn.

use std::collections::BTreeSet;

use gpui_kit::{Modifiers, MouseButton, Pixels, Point, point, px};

#[allow(unused_imports)]
use super::*;

type Open<'a> = dyn Fn(&mut VisualTestContext, &App) + 'a;

fn offline(cx: &mut TestAppContext, dir: &Path) -> (App, VisualTestContext) {
    open_app(cx, dir, "", true, store())
}

fn open(cx: &mut VisualTestContext, app: &App, kind: DialogKind, schema: &str, object: &str) {
    app.update_in(cx, |app, window, cx| {
        app.open_ddl_dialog(kind, schema, object, window, cx);
    });
    draw(cx);
}

fn sql(cx: &VisualTestContext, app: &App) -> Result<String, String> {
    app.read_with(cx, |app, cx| {
        app.ddl_dialog
            .as_ref()
            .expect("a dialog is open")
            .sql_for_test(cx)
    })
}

fn ok_sql(cx: &VisualTestContext, app: &App) -> String {
    sql(cx, app).unwrap_or_else(|why| panic!("dialog is not ready: {why}"))
}

/// Everything about the open dialog that a click can be seen to change.
fn print(cx: &VisualTestContext, app: &App) -> String {
    app.read_with(cx, |app, cx| match &app.ddl_dialog {
        None => "closed".to_string(),
        Some(d) => format!(
            "{}\n[{}|{}|{}|{}|{}|{}|{}|{}|{}|{}]",
            d.sql_for_test(cx)
                .unwrap_or_else(|why| format!("ERR {why}")),
            d.schema.read(cx).value(),
            d.name.read(cx).value(),
            d.target.read(cx).value(),
            d.more.wrapper.read(cx).value(),
            d.more.server.read(cx).value(),
            d.more.version.read(cx).value(),
            d.more.checks.len(),
            d.more.options.len(),
            d.more.foreign_columns.len(),
            d.more.drop_checks.len(),
        ),
    })
}

/// The dialog box is 820 wide, centred, below the title bar, at most 640 tall.
fn box_area(cx: &mut VisualTestContext) -> (f32, f32, f32, f32) {
    let width = f32::from(cx.update(|w, _| w.viewport_size()).width);
    let wide = 820f32.min(width * 0.96);
    let x0 = (width - wide) / 2.;
    (x0 + 6., x0 + wide - 6., 90., 686.)
}

fn grid(cx: &mut VisualTestContext) -> Vec<Point<Pixels>> {
    let (x0, x1, y0, y1) = box_area(cx);
    let mut points = Vec::new();
    let mut y = y0;
    while y < y1 {
        let mut x = x0 + 8.;
        while x < x1 {
            points.push(point(px(x), px(y)));
            x += 21.;
        }
        y += 20.;
    }
    points
}

fn click(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_click(at, Modifiers::none());
    draw(cx);
}

fn assert_reached(seen: &[String], wanted: &[&str]) {
    let missing: Vec<&&str> = wanted
        .iter()
        .filter(|want| !seen.iter().any(|s| s.contains(**want)))
        .collect();
    assert!(
        missing.is_empty(),
        "no click led to {missing:?}; states: {seen:#?}"
    );
}

/// Clicks over a dialog, one change at a time from a fresh start, until
/// every wanted state has been reached by a single click.
fn reach(
    cx: &mut VisualTestContext,
    app: &App,
    start: &Open,
    wanted: &[&str],
) -> Vec<(Point<Pixels>, String)> {
    let found = probe(cx, app, start, wanted);
    let states: Vec<String> = found.iter().map(|(_, s)| s.clone()).collect();
    assert_reached(&states, wanted);
    found
}

/// The text fields and editors of the dialog, in reading order. A mouse press
/// focuses a field; releasing outside the window keeps buttons from firing.
fn fields(cx: &mut VisualTestContext) -> Vec<Point<Pixels>> {
    let mut found: Vec<(gpui_kit::FocusHandle, Point<Pixels>)> = Vec::new();
    let outside = point(px(-20.), px(-20.));
    // Pressing an empty spot focuses the window itself; that is not a field.
    let points = grid(cx);
    cx.update(|w, cx| w.blur(cx));
    cx.simulate_mouse_down(points[0], MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::none());
    let background = cx.update(|w, cx| w.focused(cx));
    for at in points {
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::none());
        if let Some(handle) = cx.update(|w, cx| w.focused(cx))
            && Some(&handle) != background.as_ref()
            && !found.iter().any(|(h, _)| *h == handle)
        {
            found.push((handle, at));
        }
    }
    draw(cx);
    found.into_iter().map(|(_, at)| at).collect()
}

/// Replaces the text of the field drawn at `at`.
fn type_at(cx: &mut VisualTestContext, at: Point<Pixels>, text: &str) {
    click(cx, at);
    cx.simulate_keystrokes("secondary-a backspace");
    if !text.is_empty() {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.to_string()));
        cx.simulate_keystrokes("secondary-v");
    }
    draw(cx);
}

/// Where each distinct reaction to a single click is: the point and the state
/// it led to. Stops once every wanted text has been reached (with nothing
/// wanted, it covers the whole dialog).
fn probe(
    cx: &mut VisualTestContext,
    app: &App,
    start: &Open,
    wanted: &[&str],
) -> Vec<(Point<Pixels>, String)> {
    let fresh = |cx: &mut VisualTestContext| {
        app.update(cx, |app, cx| app.close_ddl_dialog(cx));
        draw(cx);
        start(cx, app);
        draw(cx);
    };
    fresh(cx);
    let base = print(cx, app);
    let mut found: Vec<(Point<Pixels>, String)> = Vec::new();
    let mut missing: Vec<&str> = wanted.to_vec();
    for at in grid(cx) {
        cx.simulate_click(at, Modifiers::none());
        let now = print(cx, app);
        if now != base {
            missing.retain(|want| !now.contains(want));
            found.push((at, now));
            fresh(cx);
            if !wanted.is_empty() && missing.is_empty() {
                break;
            }
        }
    }
    fresh(cx);
    found
}

/// Types into the text fields of the dialog, by their place in reading order.
fn fill(cx: &mut VisualTestContext, at: &[Point<Pixels>], values: &[(usize, &str)]) {
    for (n, text) in values {
        type_at(cx, at[*n], text);
    }
}

/// A connected window in WRITE mode, or `None` without a test server.
fn live(cx: &mut TestAppContext, dir: &Path) -> Option<(App, VisualTestContext)> {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return None;
    };
    let config = format!("default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n");
    let (app, mut cx) = open_app(cx, dir, &config, true, store());
    wait_live(&mut cx, &app);
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    Some((app, cx))
}

type Field = Entity<gpui_kit::component::input::InputState>;

fn put(
    cx: &mut VisualTestContext,
    app: &App,
    pick: impl Fn(&super::super::ddl_dialog::DdlDialog) -> Field,
    text: &str,
) {
    let text = text.to_string();
    app.update_in(cx, |app, window, cx| {
        let input = pick(app.ddl_dialog.as_ref().expect("a dialog is open"));
        input.update(cx, |input, cx| input.set_value(text, window, cx));
    });
    draw(cx);
}

fn flip(
    cx: &mut VisualTestContext,
    app: &App,
    change: impl Fn(&mut super::super::ddl_dialog::DdlDialog),
) {
    app.update(cx, |app, cx| {
        change(app.dialog_mut().expect("a dialog is open"));
        cx.notify();
    });
    draw(cx);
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

/// Runs the dialog's SQL on the server and fails on any server error.
fn run_dialog(cx: &mut VisualTestContext, app: &App) -> String {
    let text = ok_sql(cx, app);
    app.update_in(cx, |app, window, cx| {
        app.finish_ddl_dialog(true, window, cx)
    });
    wait_until(cx, app, &text, |app, _| app.ws.running.is_none());
    app.read_with(cx, |app, _| {
        assert_eq!(app.ws.pane.last_error, None, "{text}");
        assert!(app.ddl_dialog.is_none());
    });
    text
}

#[gpui_kit::test]
fn cov_ddl_more_dialogs_say_what_is_missing_then_write_the_sql(cx: &mut TestAppContext) {
    use crate::ddl_more::{EventTriggerEvent, RuleEvent};
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = offline(cx, dir.path());

    // Domain: a base type, default, NOT NULL, two checks and a comment.
    open(&mut cx, &app, DialogKind::CreateDomain, "cov_ddl", "");
    assert_eq!(sql(&cx, &app).unwrap_err(), "Domain name is empty.");
    put(&mut cx, &app, |d| d.name.clone(), "cov_ddl_money");
    put(
        &mut cx,
        &app,
        |d| d.more.data_type.clone(),
        "numeric(12, 2)",
    );
    put(&mut cx, &app, |d| d.more.default.clone(), "0");
    put(&mut cx, &app, |d| d.more.comment.clone(), "amounts");
    put(&mut cx, &app, |d| d.more.checks[0].name.clone(), "positive");
    put(
        &mut cx,
        &app,
        |d| d.more.checks[0].condition.clone(),
        "VALUE >= 0",
    );
    flip(&mut cx, &app, |d| d.more.not_null = true);
    let text = ok_sql(&cx, &app);
    for want in [
        "CREATE DOMAIN cov_ddl.cov_ddl_money AS numeric(12, 2)",
        "DEFAULT 0",
        "NOT NULL",
        "CONSTRAINT positive CHECK (VALUE >= 0)",
        "COMMENT ON DOMAIN cov_ddl.cov_ddl_money IS 'amounts';",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }

    // Rule: each event, a condition, an action and INSTEAD.
    open(
        &mut cx,
        &app,
        DialogKind::CreateRule,
        "cov_ddl",
        "cov_ddl_orders",
    );
    assert!(sql(&cx, &app).is_err());
    put(&mut cx, &app, |d| d.name.clone(), "cov_ddl_keep");
    for event in RuleEvent::ALL {
        flip(&mut cx, &app, |d| d.more.rule_event = event);
        let text = ok_sql(&cx, &app);
        assert!(
            text.contains(&format!("ON {} TO cov_ddl.cov_ddl_orders", event.sql())),
            "{text}"
        );
        assert!(text.contains("DO ALSO NOTHING"), "{text}");
    }
    put(
        &mut cx,
        &app,
        |d| d.more.rule_condition.clone(),
        "OLD.id > 0",
    );
    flip(&mut cx, &app, |d| {
        d.or_replace = true;
        d.more.rule_instead = true;
    });
    let text = ok_sql(&cx, &app);
    assert!(
        text.starts_with("CREATE OR REPLACE RULE cov_ddl_keep"),
        "{text}"
    );
    assert!(
        text.contains("WHERE (OLD.id > 0)") && text.contains("DO INSTEAD"),
        "{text}"
    );

    // Event trigger: tags are refused for none but login.
    open(&mut cx, &app, DialogKind::CreateEventTrigger, "", "");
    assert!(sql(&cx, &app).is_err());
    put(&mut cx, &app, |d| d.name.clone(), "cov_ddl_et");
    put(
        &mut cx,
        &app,
        |d| d.more.event_trigger_function.clone(),
        "cov_ddl.note_ddl",
    );
    put(
        &mut cx,
        &app,
        |d| d.more.event_trigger_tags.clone(),
        "CREATE TABLE, DROP TABLE",
    );
    put(&mut cx, &app, |d| d.more.comment.clone(), "watch ddl");
    let text = ok_sql(&cx, &app);
    assert!(
        text.contains("WHEN TAG IN ('CREATE TABLE', 'DROP TABLE')"),
        "{text}"
    );
    for event in EventTriggerEvent::ALL {
        flip(&mut cx, &app, |d| d.more.event_trigger_event = event);
        if event == EventTriggerEvent::Login {
            put(&mut cx, &app, |d| d.more.event_trigger_tags.clone(), "");
        }
        let text = ok_sql(&cx, &app);
        assert!(text.contains(&format!("ON {}", event.sql())), "{text}");
    }

    // Extensions: create, update, drop.
    open(&mut cx, &app, DialogKind::CreateExtension, "", "");
    assert!(sql(&cx, &app).is_err());
    put(&mut cx, &app, |d| d.name.clone(), "hstore");
    put(&mut cx, &app, |d| d.schema.clone(), "cov_ddl");
    put(&mut cx, &app, |d| d.more.version.clone(), "1.8");
    flip(&mut cx, &app, |d| {
        d.if_not_exists = true;
        d.more.cascade = true;
    });
    let text = ok_sql(&cx, &app);
    assert!(
        text.contains("CREATE EXTENSION IF NOT EXISTS hstore"),
        "{text}"
    );
    assert!(
        text.contains("SCHEMA cov_ddl")
            && text.contains("VERSION '1.8'")
            && text.contains("CASCADE"),
        "{text}"
    );

    open(&mut cx, &app, DialogKind::UpdateExtension, "", "hstore");
    assert_eq!(ok_sql(&cx, &app).trim(), "ALTER EXTENSION hstore UPDATE;");
    put(&mut cx, &app, |d| d.more.version.clone(), "1.8");
    assert!(ok_sql(&cx, &app).contains("UPDATE TO '1.8'"));

    open(&mut cx, &app, DialogKind::DropExtension, "", "hstore");
    assert_eq!(ok_sql(&cx, &app).trim(), "DROP EXTENSION hstore;");
    flip(&mut cx, &app, |d| d.more.cascade = true);
    assert!(ok_sql(&cx, &app).contains("DROP EXTENSION hstore CASCADE;"));

    // Foreign server with options.
    open(&mut cx, &app, DialogKind::CreateServer, "", "");
    assert!(sql(&cx, &app).is_err());
    put(&mut cx, &app, |d| d.name.clone(), "cov_ddl_srv");
    assert!(sql(&cx, &app).unwrap_err().contains("wrapper"));
    put(&mut cx, &app, |d| d.more.wrapper.clone(), "postgres_fdw");
    put(&mut cx, &app, |d| d.more.server_type.clone(), "pg");
    put(&mut cx, &app, |d| d.more.version.clone(), "17");
    put(
        &mut cx,
        &app,
        |d| d.more.options[0].value.clone(),
        "db.example",
    );
    put(
        &mut cx,
        &app,
        |d| d.more.options[2].value.clone(),
        "reports",
    );
    put(&mut cx, &app, |d| d.more.comment.clone(), "remote");
    flip(&mut cx, &app, |d| d.if_not_exists = true);
    let text = ok_sql(&cx, &app);
    for want in [
        "CREATE SERVER IF NOT EXISTS cov_ddl_srv",
        "TYPE 'pg'",
        "VERSION '17'",
        "FOREIGN DATA WRAPPER postgres_fdw",
        "host 'db.example'",
        "port '5432'",
        "dbname 'reports'",
        "COMMENT ON SERVER cov_ddl_srv IS 'remote';",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }

    // User mapping: the password never goes into the script.
    open(
        &mut cx,
        &app,
        DialogKind::CreateUserMapping,
        "",
        "cov_ddl_srv",
    );
    let text = ok_sql(&cx, &app);
    assert!(
        text.contains("CREATE USER MAPPING FOR CURRENT_USER"),
        "{text}"
    );
    assert!(
        text.contains("SERVER cov_ddl_srv") && text.contains("--"),
        "{text}"
    );
    put(&mut cx, &app, |d| d.more.remote_user.clone(), "reader");
    flip(&mut cx, &app, |d| {
        d.more.mapping_password_note = false;
        d.if_not_exists = true;
    });
    let text = ok_sql(&cx, &app);
    assert!(
        text.contains("\"user\" 'reader'") && !text.contains("--"),
        "{text}"
    );
    put(&mut cx, &app, |d| d.name.clone(), "PUBLIC");
    assert!(ok_sql(&cx, &app).contains("FOR PUBLIC"));

    // Foreign table with renamed column, default and options.
    open(&mut cx, &app, DialogKind::CreateForeignTable, "cov_ddl", "");
    assert!(sql(&cx, &app).is_err());
    put(&mut cx, &app, |d| d.name.clone(), "cov_ddl_remote");
    put(&mut cx, &app, |d| d.more.server.clone(), "cov_ddl_srv");
    put(
        &mut cx,
        &app,
        |d| d.more.foreign_columns[1].name.clone(),
        "note",
    );
    put(
        &mut cx,
        &app,
        |d| d.more.foreign_columns[1].remote_name.clone(),
        "remark",
    );
    put(
        &mut cx,
        &app,
        |d| d.more.foreign_columns[1].default.clone(),
        "'-'",
    );
    put(&mut cx, &app, |d| d.more.options[0].value.clone(), "orders");
    put(&mut cx, &app, |d| d.more.comment.clone(), "mirror");
    flip(&mut cx, &app, |d| d.if_not_exists = true);
    let text = ok_sql(&cx, &app);
    for want in [
        "CREATE FOREIGN TABLE IF NOT EXISTS cov_ddl.cov_ddl_remote",
        "id bigint NOT NULL",
        "OPTIONS (column_name 'remark')",
        "DEFAULT '-'",
        "SERVER cov_ddl_srv",
        "table_name 'orders'",
        "COMMENT ON FOREIGN TABLE cov_ddl.cov_ddl_remote IS 'mirror';",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }

    // A dialog that cannot run warns and stays open.
    put(&mut cx, &app, |d| d.name.clone(), "");
    app.update_in(&mut cx, |app, window, cx| {
        app.finish_ddl_dialog(true, window, cx);
        assert!(app.ddl_dialog.is_some());
        app.close_ddl_dialog(cx);
        // With nothing open, finishing is a no-op.
        app.finish_ddl_dialog(true, window, cx);
        app.finish_copy_dialog(window, cx);
        assert!(app.ddl_dialog.is_none());
    });
}

#[gpui_kit::test]
fn cov_ddl_grant_column_view_and_fk_dialogs(cx: &mut TestAppContext) {
    use crate::ddl_access::GrantObject;
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = offline(cx, dir.path());

    // Each object kind starts from its first privilege.
    for object in GrantObject::ALL {
        app.update_in(&mut cx, |app, window, cx| {
            app.open_grant_dialog(object, "cov_ddl", "thing", "integer, text", window, cx);
        });
        draw(&mut cx);
        let why = sql(&cx, &app).expect_err("no grantees yet");
        assert!(!why.is_empty(), "{}", object.label());
    }

    // The column dialog starts from the column as it is.
    let column = nexql_desktop_engine::catalog::ColumnInfo {
        attnum: 1,
        name: "total".into(),
        type_name: "integer".into(),
        not_null: true,
        default: Some("0".into()),
        comment: "sum".into(),
    };
    app.update_in(&mut cx, |app, window, cx| {
        app.open_alter_column_dialog("cov_ddl", "cov_ddl_orders", &column, window, cx);
    });
    draw(&mut cx);
    assert_eq!(sql(&cx, &app).unwrap_err(), "Nothing changed.");
    app.update_in(&mut cx, |app, window, cx| {
        app.dialog_mut()
            .unwrap()
            .set_column_change("bigint", "", window, cx);
    });
    draw(&mut cx);
    let text = ok_sql(&cx, &app);
    assert!(text.contains("ALTER COLUMN total TYPE bigint"), "{text}");
    assert!(
        text.contains("COMMENT ON COLUMN cov_ddl.cov_ddl_orders.total IS NULL"),
        "{text}"
    );

    // Alter domain: what is there is read from its definition.
    let info = nexql_desktop_engine::catalog::TypeInfo {
        schema: "cov_ddl".into(),
        name: "cov_ddl_money".into(),
        kind: nexql_desktop_engine::catalog::TypeKind::Domain,
        definition: "CREATE DOMAIN cov_ddl.cov_ddl_money AS numeric\n    DEFAULT 0\n    NOT NULL\n    CONSTRAINT positive CHECK ((VALUE >= (0)::numeric));".into(),
        labels: Vec::new(),
    };
    app.update_in(&mut cx, |app, window, cx| {
        app.open_alter_domain_dialog(&info, window, cx);
    });
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        let more = &app.ddl_dialog.as_ref().unwrap().more;
        assert!(more.not_null);
        assert_eq!(more.domain_before.checks.len(), 1);
    });
    assert!(sql(&cx, &app).is_err(), "nothing changed yet");
    put(&mut cx, &app, |d| d.more.default.clone(), "");
    put(&mut cx, &app, |d| d.target.clone(), "cov_ddl_cash");
    flip(&mut cx, &app, |d| {
        d.more.not_null = false;
        d.more.drop_checks.push("positive".into());
        d.more.not_valid = true;
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.dialog_mut().unwrap().more.add_check(window, cx);
    });
    put(
        &mut cx,
        &app,
        |d| d.more.checks[0].condition.clone(),
        "VALUE < 100",
    );
    let text = ok_sql(&cx, &app);
    for want in [
        "DROP DEFAULT",
        "DROP NOT NULL",
        "DROP CONSTRAINT positive",
        "CHECK (VALUE < 100) NOT VALID",
        "RENAME TO cov_ddl_cash",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }

    // A foreign key drawn in the ERD arrives as a filled change.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_add_fk_dialog(
            "cov_ddl",
            "cov_ddl_orders",
            "customer_id",
            "cov_ddl",
            "cov_ddl_customers",
            "id",
            window,
            cx,
        );
    });
    draw(&mut cx);
    let text = ok_sql(&cx, &app);
    assert!(text.contains("FOREIGN KEY (customer_id)"), "{text}");
    assert!(
        text.contains("REFERENCES cov_ddl.cov_ddl_customers (id)"),
        "{text}"
    );

    // A materialized view shows its own options.
    open(
        &mut cx,
        &app,
        DialogKind::CreateView,
        "cov_ddl",
        "cov_ddl_totals",
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.dialog_mut()
            .unwrap()
            .set_materialized(true, "SELECT 1 AS n", "pg_default", window, cx);
    });
    draw(&mut cx);
    let text = ok_sql(&cx, &app);
    assert!(
        text.contains("CREATE MATERIALIZED VIEW cov_ddl.cov_ddl_totals"),
        "{text}"
    );
    assert!(
        text.contains("TABLESPACE pg_default") && text.contains("WITH NO DATA"),
        "{text}"
    );

    // In READ mode Run only opens the tab and offers to switch.
    app.update_in(&mut cx, |app, window, cx| {
        app.ws.access_mode = AccessMode::Read;
        app.finish_ddl_dialog(true, window, cx);
        assert!(app.ddl_dialog.is_none());
        assert_eq!(app.tabs.last().unwrap().title, "create_view.sql");
        assert!(
            app.messages
                .iter()
                .any(|m| m.contains("Switch from READ to WRITE"))
        );
    });
}

#[gpui_kit::test]
fn cov_ddl_live_domain_rule_and_event_trigger(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let Some((app, mut cx)) = live(cx, dir.path()) else {
        return;
    };
    exec(
        &mut cx,
        &app,
        "DROP EVENT TRIGGER IF EXISTS cov_ddl_et; DROP SCHEMA IF EXISTS cov_ddl CASCADE; CREATE SCHEMA cov_ddl; CREATE TABLE cov_ddl.cov_ddl_orders (id int PRIMARY KEY, total int); CREATE FUNCTION cov_ddl.note_ddl() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN END $$",
    );

    open(&mut cx, &app, DialogKind::CreateDomain, "cov_ddl", "");
    put(&mut cx, &app, |d| d.name.clone(), "cov_ddl_money");
    put(
        &mut cx,
        &app,
        |d| d.more.data_type.clone(),
        "numeric(12, 2)",
    );
    put(&mut cx, &app, |d| d.more.default.clone(), "0");
    put(&mut cx, &app, |d| d.more.checks[0].name.clone(), "positive");
    put(
        &mut cx,
        &app,
        |d| d.more.checks[0].condition.clone(),
        "VALUE >= 0",
    );
    flip(&mut cx, &app, |d| d.more.not_null = true);
    run_dialog(&mut cx, &app);
    assert_eq!(
        scalar(
            &mut cx,
            &app,
            "SELECT typnotnull, typdefault FROM pg_type WHERE typname = 'cov_ddl_money'"
        ),
        "t"
    );

    // Alter the real domain from the definition the server reports.
    app.update(&mut cx, |app, cx| {
        app.toggle_server_group(super::super::server_tree::ServerGroup::Types, cx)
    });
    wait_until(
        &mut cx,
        &app,
        "types",
        |app, _| matches!(&app.ws.server_tree.types, Some(Ok(t)) if t.iter().any(|t| t.name == "cov_ddl_money")),
    );
    let info = app.read_with(&cx, |app, _| {
        let Some(Ok(types)) = &app.ws.server_tree.types else {
            unreachable!()
        };
        types
            .iter()
            .find(|t| t.name == "cov_ddl_money")
            .unwrap()
            .clone()
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.open_alter_domain_dialog(&info, window, cx);
    });
    draw(&mut cx);
    let check = app.read_with(&cx, |app, _| {
        let before = &app.ddl_dialog.as_ref().unwrap().more.domain_before;
        assert!(before.not_null, "{}", info.definition);
        before.checks[0].0.clone()
    });
    assert_eq!(check, "positive");
    put(&mut cx, &app, |d| d.more.default.clone(), "5");
    flip(&mut cx, &app, |d| {
        d.more.drop_checks.push("positive".into())
    });
    run_dialog(&mut cx, &app);
    exec(&mut cx, &app, "SELECT (-1)::cov_ddl.cov_ddl_money");

    open(
        &mut cx,
        &app,
        DialogKind::CreateRule,
        "cov_ddl",
        "cov_ddl_orders",
    );
    put(&mut cx, &app, |d| d.name.clone(), "cov_ddl_keep");
    flip(&mut cx, &app, |d| {
        d.more.rule_event = crate::ddl_more::RuleEvent::Delete;
        d.more.rule_instead = true;
    });
    run_dialog(&mut cx, &app);
    exec(
        &mut cx,
        &app,
        "INSERT INTO cov_ddl.cov_ddl_orders VALUES (1, 1)",
    );
    run_and_agree(&mut cx, &app, "DELETE FROM cov_ddl.cov_ddl_orders");
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));
    assert_eq!(
        scalar(&mut cx, &app, "SELECT count(*) FROM cov_ddl.cov_ddl_orders"),
        "1"
    );

    open(&mut cx, &app, DialogKind::CreateEventTrigger, "", "");
    put(&mut cx, &app, |d| d.name.clone(), "cov_ddl_et");
    put(
        &mut cx,
        &app,
        |d| d.more.event_trigger_function.clone(),
        "cov_ddl.note_ddl",
    );
    put(
        &mut cx,
        &app,
        |d| d.more.event_trigger_tags.clone(),
        "CREATE TABLE",
    );
    put(&mut cx, &app, |d| d.more.comment.clone(), "watch ddl");
    run_dialog(&mut cx, &app);
    assert_eq!(
        scalar(
            &mut cx,
            &app,
            "SELECT evtevent FROM pg_event_trigger WHERE evtname = 'cov_ddl_et'"
        ),
        "ddl_command_end"
    );
    exec(
        &mut cx,
        &app,
        "DROP EVENT TRIGGER cov_ddl_et; DROP SCHEMA cov_ddl CASCADE",
    );
}

/// Extensions and foreign data: the dialogs list what the server has, and
/// their scripts create real objects. They work in a database of their own,
/// so that database-wide extensions do not touch the other suites.
#[gpui_kit::test]
fn cov_ddl_live_extensions_and_foreign_data(cx: &mut TestAppContext) {
    use super::super::server_tree::ServerGroup;
    let dir = tempfile::tempdir().unwrap();
    let Some((app, mut cx)) = live(cx, dir.path()) else {
        return;
    };
    exec(
        &mut cx,
        &app,
        "DROP DATABASE IF EXISTS zz_cov_ddl_ext WITH (FORCE)",
    );
    exec(&mut cx, &app, "CREATE DATABASE zz_cov_ddl_ext");
    let home = app.read_with(&cx, |app, _| app.database_name());
    // Back to the first database, which can then drop the one used here.
    let drop_database = |cx: &mut VisualTestContext| {
        app.update_in(cx, |app, window, cx| {
            app.switch_database(&home, window, cx);
        });
        wait_live(cx, &app);
        app.update(cx, |app, cx| app.set_access_mode(AccessMode::Write, cx));
        exec(cx, &app, "DROP DATABASE zz_cov_ddl_ext WITH (FORCE)");
    };
    app.update_in(&mut cx, |app, window, cx| {
        app.switch_database("zz_cov_ddl_ext", window, cx);
    });
    wait_live(&mut cx, &app);
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    assert_eq!(
        scalar(&mut cx, &app, "SELECT current_database()"),
        "zz_cov_ddl_ext"
    );
    let available = scalar(
        &mut cx,
        &app,
        "SELECT count(*) FROM pg_available_extensions WHERE name IN ('hstore', 'postgres_fdw')",
    );
    if available != "2" {
        eprintln!("skipped: hstore and postgres_fdw are not installed on the test server");
        drop_database(&mut cx);
        return;
    }
    exec(&mut cx, &app, "CREATE SCHEMA cov_ddl");

    // The dialog reads the versions the server can install.
    open(&mut cx, &app, DialogKind::CreateExtension, "", "hstore");
    wait_until(&mut cx, &app, "extension versions", |app, _| {
        app.ddl_dialog.as_ref().is_some_and(|d| {
            !d.more.ext_versions_loading && d.more.ext_versions.contains_key("hstore")
        })
    });
    draw(&mut cx);
    let oldest = app.read_with(&cx, |app, _| {
        app.ddl_dialog.as_ref().unwrap().more.ext_versions["hstore"][0].clone()
    });
    put(&mut cx, &app, |d| d.schema.clone(), "cov_ddl");
    put(&mut cx, &app, |d| d.more.version.clone(), &oldest);
    run_dialog(&mut cx, &app);
    let installed = "SELECT extversion FROM pg_extension WHERE extname = 'hstore'";
    assert_eq!(scalar(&mut cx, &app, installed), oldest);

    open(&mut cx, &app, DialogKind::UpdateExtension, "", "hstore");
    wait_until(&mut cx, &app, "versions to update to", |app, _| {
        app.ddl_dialog
            .as_ref()
            .is_some_and(|d| d.more.ext_versions.contains_key("hstore"))
    });
    draw(&mut cx);
    run_dialog(&mut cx, &app);
    assert_ne!(scalar(&mut cx, &app, installed), oldest);

    open(&mut cx, &app, DialogKind::DropExtension, "", "hstore");
    flip(&mut cx, &app, |d| d.more.cascade = true);
    run_dialog(&mut cx, &app);
    assert_eq!(
        scalar(
            &mut cx,
            &app,
            "SELECT count(*) FROM pg_extension WHERE extname = 'hstore'"
        ),
        "0"
    );

    exec(&mut cx, &app, "CREATE EXTENSION postgres_fdw");
    app.update(&mut cx, |app, cx| {
        app.toggle_server_group(ServerGroup::ForeignData, cx)
    });
    open(&mut cx, &app, DialogKind::CreateServer, "", "");
    wait_until(&mut cx, &app, "wrappers", |app, _| {
        matches!(
            app.ws.server_tree.objects.get(&ServerObjectKind::ForeignDataWrapper),
            Some(Ok(list)) if !list.is_empty()
        )
    });
    draw(&mut cx);
    put(&mut cx, &app, |d| d.name.clone(), "cov_ddl_srv");
    put(&mut cx, &app, |d| d.more.wrapper.clone(), "postgres_fdw");
    put(
        &mut cx,
        &app,
        |d| d.more.options[0].value.clone(),
        "localhost",
    );
    put(
        &mut cx,
        &app,
        |d| d.more.options[2].value.clone(),
        "postgres",
    );
    put(&mut cx, &app, |d| d.more.comment.clone(), "remote");
    run_dialog(&mut cx, &app);
    assert_eq!(
        scalar(
            &mut cx,
            &app,
            "SELECT count(*) FROM pg_foreign_server WHERE srvname = 'cov_ddl_srv'"
        ),
        "1"
    );

    app.update(&mut cx, |app, _| {
        app.load_server_group(ServerGroup::ForeignData)
    });
    wait_until(&mut cx, &app, "the server", |app, _| {
        matches!(
            app.ws.server_tree.objects.get(&ServerObjectKind::ForeignServer),
            Some(Ok(list)) if list.iter().any(|s| s.name == "cov_ddl_srv")
        )
    });
    open(
        &mut cx,
        &app,
        DialogKind::CreateUserMapping,
        "",
        "cov_ddl_srv",
    );
    put(&mut cx, &app, |d| d.more.remote_user.clone(), "postgres");
    run_dialog(&mut cx, &app);
    assert_eq!(
        scalar(
            &mut cx,
            &app,
            "SELECT count(*) FROM pg_user_mappings WHERE srvname = 'cov_ddl_srv'"
        ),
        "1"
    );

    open(
        &mut cx,
        &app,
        DialogKind::CreateForeignTable,
        "cov_ddl",
        "cov_ddl_srv",
    );
    put(&mut cx, &app, |d| d.name.clone(), "cov_ddl_remote");
    put(
        &mut cx,
        &app,
        |d| d.more.foreign_columns[1].name.clone(),
        "note",
    );
    put(
        &mut cx,
        &app,
        |d| d.more.options[0].value.clone(),
        "pg_class",
    );
    run_dialog(&mut cx, &app);
    assert_eq!(
        scalar(
            &mut cx,
            &app,
            "SELECT count(*) FROM information_schema.foreign_tables WHERE foreign_table_name = 'cov_ddl_remote'"
        ),
        "1"
    );
    drop_database(&mut cx);
}

#[gpui_kit::test]
fn cov_ddl_clicking_alter_table_adds_every_kind_of_change(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = offline(cx, dir.path());
    let start = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::AlterTable, "cov_ddl", "orders")
    };
    let mut adders = probe(&mut cx, &app, &start, &[]);
    adders.retain(|(_, state)| state != "closed");
    assert!(!adders.is_empty(), "the add chips react to clicks");
    let first = adders[0].0;
    click(&mut cx, first);
    let row = fields(&mut cx);
    // Schema, table, then the fields of the change.
    assert!(row.len() >= 3, "{row:?}");
    let mut written = BTreeSet::new();
    let mut tried: Vec<Point<Pixels>> = Vec::new();
    for (at, _) in &adders {
        // Grid points closer than a chip's width hit the same chip mostly.
        if tried.iter().any(|t| t.y == at.y && at.x - t.x < px(40.)) {
            continue;
        }
        tried.push(*at);
        start(&mut cx, &app);
        click(&mut cx, *at);
        type_at(&mut cx, row[2], "total");
        for text in ["bigint", "1"] {
            cx.simulate_keystrokes("tab");
            cx.simulate_keystrokes("secondary-a backspace");
            cx.simulate_input(text);
        }
        draw(&mut cx);
        if let Ok(text) = sql(&cx, &app) {
            written.insert(text);
        }
    }
    let written: Vec<String> = written.into_iter().collect();
    assert_reached(
        &written,
        &[
            "ADD COLUMN total bigint DEFAULT 1",
            "DROP COLUMN total",
            "RENAME COLUMN total TO",
            "ALTER COLUMN total TYPE bigint",
            "ALTER COLUMN total SET NOT NULL",
            "ALTER COLUMN total DROP NOT NULL",
            "ALTER COLUMN total SET DEFAULT bigint",
            "ALTER COLUMN total DROP DEFAULT",
            "FOREIGN KEY (total)",
            "RENAME TO total",
        ],
    );

    // The toggles and the remove button of one change.
    let with_column = |cx: &mut VisualTestContext, app: &App| {
        start(cx, app);
        click(cx, first);
        type_at(cx, row[2], "total");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("bigint");
        draw(cx);
    };
    reach(
        &mut cx,
        &app,
        &with_column,
        &[
            "ADD COLUMN total bigint NOT NULL",
            "Add at least one change",
        ],
    );
}

#[gpui_kit::test]
fn cov_ddl_clicking_create_table_toggles_columns_and_keys(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = offline(cx, dir.path());
    let start = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateTable, "cov_ddl", "t")
    };
    let found = reach(
        &mut cx,
        &app,
        &start,
        &[
            "CREATE TABLE IF NOT EXISTS cov_ddl.t",
            "IDENTITY NOT NULL\n);",
            "IDENTITY PRIMARY KEY",
            "bigint NOT NULL PRIMARY KEY",
            "Add at least one column.",
            "Foreign key 1 has no columns.",
            "closed",
        ],
    );
    let add_fk = found
        .iter()
        .find(|(_, s)| s.contains("Foreign key 1 has no columns."))
        .unwrap()
        .0;
    start(&mut cx, &app);
    let inputs = fields(&mut cx);
    start(&mut cx, &app);
    fill(
        &mut cx,
        &inputs,
        &[(5, "parent_id"), (6, "integer"), (7, "0")],
    );
    let text = ok_sql(&cx, &app);
    assert!(text.contains("parent_id integer DEFAULT 0"), "{text}");

    let with_key = |cx: &mut VisualTestContext, app: &App| {
        start(cx, app);
        fill(cx, &inputs, &[(5, "parent_id"), (6, "integer")]);
        click(cx, add_fk);
    };
    with_key(&mut cx, &app);
    let key = fields(&mut cx);
    let n = key.len();
    assert!(n > inputs.len(), "the key brought its fields: {key:?}");
    let filled = |cx: &mut VisualTestContext, app: &App| {
        with_key(cx, app);
        fill(
            cx,
            &key,
            &[
                (n - 3, "parent_id"),
                (n - 2, "cov_ddl.parents"),
                (n - 1, "id"),
            ],
        );
    };
    filled(&mut cx, &app);
    let text = ok_sql(&cx, &app);
    assert!(
        text.contains("FOREIGN KEY (parent_id) REFERENCES cov_ddl.parents (id)"),
        "{text}"
    );
    reach(&mut cx, &app, &filled, &["ON UPDATE ", "ON DELETE "]);
}

#[gpui_kit::test]
fn cov_ddl_clicking_index_view_and_schema_options(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = offline(cx, dir.path());

    let index = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateIndex, "cov_ddl", "orders")
    };
    index(&mut cx, &app);
    let at = fields(&mut cx);
    let typed = |cx: &mut VisualTestContext, app: &App| {
        index(cx, app);
        fill(cx, &at, &[(2, "cov_ddl_ix"), (3, "id"), (4, "total > 0")]);
    };
    typed(&mut cx, &app);
    let text = ok_sql(&cx, &app);
    assert!(
        text.contains("CREATE INDEX cov_ddl_ix ON cov_ddl.orders"),
        "{text}"
    );
    assert!(
        text.contains("(id)") && text.contains("WHERE total > 0"),
        "{text}"
    );
    reach(
        &mut cx,
        &app,
        &typed,
        &[
            "CREATE UNIQUE INDEX",
            "INDEX CONCURRENTLY",
            "INDEX IF NOT EXISTS",
            "USING hash",
            "USING gist",
            "USING gin",
            "USING brin",
        ],
    );

    let view = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateView, "cov_ddl", "totals")
    };
    view(&mut cx, &app);
    let at = fields(&mut cx);
    let typed = |cx: &mut VisualTestContext, app: &App| {
        view(cx, app);
        fill(cx, &at, &[(at.len() - 1, "SELECT 1 AS n")]);
    };
    let found = reach(
        &mut cx,
        &app,
        &typed,
        &["CREATE OR REPLACE VIEW", "CREATE MATERIALIZED VIEW"],
    );
    let mat = found
        .iter()
        .find(|(_, s)| s.contains("MATERIALIZED"))
        .unwrap()
        .0;
    let materialized = |cx: &mut VisualTestContext, app: &App| {
        typed(cx, app);
        click(cx, mat);
    };
    reach(
        &mut cx,
        &app,
        &materialized,
        &["WITH NO DATA", "MATERIALIZED VIEW IF NOT EXISTS"],
    );

    let schema = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateSchema, "cov_ddl_new", "")
    };
    reach(
        &mut cx,
        &app,
        &schema,
        &["CREATE SCHEMA IF NOT EXISTS cov_ddl_new"],
    );
    schema(&mut cx, &app);
    let at = fields(&mut cx);
    fill(&mut cx, &at, &[(1, "app_owner")]);
    assert!(ok_sql(&cx, &app).contains("AUTHORIZATION app_owner"));

    open(&mut cx, &app, DialogKind::AlterSchema, "cov_ddl", "");
    assert!(sql(&cx, &app).is_err());
    let at = fields(&mut cx);
    fill(&mut cx, &at, &[(1, "cov_ddl_renamed"), (2, "app_owner")]);
    let text = ok_sql(&cx, &app);
    assert!(
        text.contains("RENAME TO cov_ddl_renamed") && text.contains("OWNER TO app_owner"),
        "{text}"
    );
}

#[gpui_kit::test]
fn cov_ddl_clicking_sequence_options(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = offline(cx, dir.path());
    let start = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateSequence, "cov_ddl", "seq")
    };
    start(&mut cx, &app);
    let at = fields(&mut cx);
    fill(
        &mut cx,
        &at,
        &[
            (2, "10"),
            (3, "5"),
            (4, "20"),
            (5, "1"),
            (6, "1000"),
            (7, "orders.id"),
        ],
    );
    let text = ok_sql(&cx, &app);
    for want in [
        "START WITH 10",
        "INCREMENT BY 5",
        "CACHE 20",
        "MINVALUE 1",
        "MAXVALUE 1000",
        "OWNED BY orders.id",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }
    reach(
        &mut cx,
        &app,
        &start,
        &[
            "AS smallint",
            "AS integer",
            "CYCLE",
            "SEQUENCE IF NOT EXISTS",
        ],
    );

    let alter = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::AlterSequence, "cov_ddl", "seq")
    };
    reach(&mut cx, &app, &alter, &["RESTART;"]);
    let restart = probe(&mut cx, &app, &alter, &["RESTART;"])
        .into_iter()
        .find(|(_, s)| s.contains("RESTART;"))
        .expect("a RESTART chip")
        .0;
    alter(&mut cx, &app);
    let at = fields(&mut cx);
    click(&mut cx, restart);
    fill(
        &mut cx,
        &at,
        &[(2, "100"), (3, "2"), (4, "NONE"), (5, "app_owner")],
    );
    let text = ok_sql(&cx, &app);
    for want in [
        "RESTART WITH 100",
        "INCREMENT BY 2",
        "OWNED BY NONE",
        "OWNER TO app_owner",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }
}

#[gpui_kit::test]
fn cov_ddl_clicking_function_and_procedure_options(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = offline(cx, dir.path());
    let start = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateFunction, "cov_ddl", "f")
    };
    let found = reach(
        &mut cx,
        &app,
        &start,
        &[
            "LANGUAGE plpgsql",
            "RETURN arg + 1",
            "STABLE",
            "IMMUTABLE",
            "STRICT",
            "SECURITY DEFINER",
            "CREATE OR REPLACE FUNCTION",
            "OUT arg integer",
            "Add at least one result column.",
        ],
    );
    // TABLE returns bring result columns of their own.
    let table = found
        .iter()
        .find(|(_, s)| s.contains("Add at least one result column."))
        .unwrap()
        .0;
    let returns_table = |cx: &mut VisualTestContext, app: &App| {
        start(cx, app);
        click(cx, table);
    };
    returns_table(&mut cx, &app);
    let at = fields(&mut cx);
    let n = at.len();
    let typed = |cx: &mut VisualTestContext, app: &App| {
        returns_table(cx, app);
        // schema, name, argument (3), result column (2), body.
        fill(cx, &at, &[(n - 3, "total"), (n - 2, "bigint")]);
    };
    typed(&mut cx, &app);
    let text = ok_sql(&cx, &app);
    assert!(
        text.contains("RETURNS TABLE") && text.contains("total bigint"),
        "{text}"
    );
    reach(&mut cx, &app, &typed, &["RETURNS integer"]);

    let procedure = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateProcedure, "cov_ddl", "p")
    };
    reach(
        &mut cx,
        &app,
        &procedure,
        &[
            "LANGUAGE plpgsql",
            "PERFORM arg + 1",
            "SECURITY DEFINER",
            "CREATE OR REPLACE PROCEDURE",
            "OUT arg",
        ],
    );
}

#[gpui_kit::test]
fn cov_ddl_clicking_type_shapes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = offline(cx, dir.path());
    let start = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateType, "cov_ddl", "mood")
    };
    let found = probe(&mut cx, &app, &start, &[]);
    let point_of = |word: &str| {
        found
            .iter()
            .find(|(_, s)| s.to_lowercase().contains(word))
            .unwrap_or_else(|| panic!("no chip led to {word}: {found:#?}"))
            .0
    };
    let composite = point_of("attribute");
    let range = point_of("subtype");
    start(&mut cx, &app);
    let at = fields(&mut cx);
    fill(&mut cx, &at, &[(2, "low, high")]);
    assert!(ok_sql(&cx, &app).contains("AS ENUM ('low', 'high')"));

    let shaped = |cx: &mut VisualTestContext, app: &App| {
        start(cx, app);
        click(cx, composite);
    };
    shaped(&mut cx, &app);
    let at = fields(&mut cx);
    let typed = |cx: &mut VisualTestContext, app: &App| {
        shaped(cx, app);
        fill(cx, &at, &[(2, "lo"), (3, "integer")]);
    };
    typed(&mut cx, &app);
    assert!(ok_sql(&cx, &app).contains("lo integer"));
    // Adding and removing attributes.
    reach(&mut cx, &app, &typed, &["Add at least one attribute."]);

    start(&mut cx, &app);
    click(&mut cx, range);
    let at = fields(&mut cx);
    fill(&mut cx, &at, &[(2, "numeric")]);
    assert!(ok_sql(&cx, &app).contains("AS RANGE (SUBTYPE = numeric)"));
}

#[gpui_kit::test]
fn cov_ddl_clicking_role_and_trigger_options(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = offline(cx, dir.path());
    let role = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateRole, "", "cov_ddl_role")
    };
    reach(
        &mut cx,
        &app,
        &role,
        &[
            "NOLOGIN",
            " SUPERUSER",
            " CREATEDB",
            " CREATEROLE",
            "NOINHERIT",
            " REPLICATION",
            " BYPASSRLS",
        ],
    );
    role(&mut cx, &app);
    let at = fields(&mut cx);
    fill(
        &mut cx,
        &at,
        &[(1, "5"), (2, "2027-01-01"), (3, "readers"), (4, "temp")],
    );
    let text = ok_sql(&cx, &app);
    for want in [
        "CONNECTION LIMIT 5",
        "VALID UNTIL '2027-01-01'",
        "IN ROLE readers",
        "'temp'",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }

    let trigger = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateTrigger, "cov_ddl", "orders")
    };
    trigger(&mut cx, &app);
    let at = fields(&mut cx);
    let typed = |cx: &mut VisualTestContext, app: &App| {
        trigger(cx, app);
        fill(cx, &at, &[(5, "cov_ddl.audit")]);
    };
    typed(&mut cx, &app);
    assert!(ok_sql(&cx, &app).contains("CREATE TRIGGER orders_trigger"));
    reach(
        &mut cx,
        &app,
        &typed,
        &[
            "BEFORE",
            "INSTEAD OF",
            "DELETE",
            "TRUNCATE",
            "FOR EACH STATEMENT",
            "AFTER UPDATE",
            "AFTER INSERT ON",
        ],
    );
    typed(&mut cx, &app);
    fill(
        &mut cx,
        &at,
        &[(3, "total"), (4, "NEW.total > 0"), (6, "orders, full")],
    );
    let text = ok_sql(&cx, &app);
    assert!(
        text.contains("UPDATE OF total") && text.contains("WHEN (NEW.total > 0)"),
        "{text}"
    );
    assert!(text.contains("('orders', 'full')"), "{text}");
}

#[gpui_kit::test]
fn cov_ddl_clicking_grant_and_policy_options(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = offline(cx, dir.path());
    let grant = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::Grant, "cov_ddl", "orders")
    };
    grant(&mut cx, &app);
    let at = fields(&mut cx);
    let typed = |cx: &mut VisualTestContext, app: &App| {
        grant(cx, app);
        fill(cx, &at, &[(2, "analyst")]);
    };
    typed(&mut cx, &app);
    assert!(ok_sql(&cx, &app).contains("GRANT SELECT ON TABLE cov_ddl.orders TO analyst"));
    reach(
        &mut cx,
        &app,
        &typed,
        &[
            "SELECT, INSERT",
            "REVOKE SELECT",
            "WITH GRANT OPTION",
            "PUBLIC",
            "ON SCHEMA",
            "ON SEQUENCE",
            "ON ALL TABLES IN SCHEMA cov_ddl",
            "GRANT ALL",
        ],
    );

    let policy = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreatePolicy, "cov_ddl", "orders")
    };
    policy(&mut cx, &app);
    let at = fields(&mut cx);
    let typed = |cx: &mut VisualTestContext, app: &App| {
        policy(cx, app);
        fill(cx, &at, &[(2, "own_rows"), (4, "owner = current_user")]);
    };
    typed(&mut cx, &app);
    assert!(ok_sql(&cx, &app).contains("CREATE POLICY own_rows ON cov_ddl.orders"));
    reach(
        &mut cx,
        &app,
        &typed,
        &[
            "FOR SELECT",
            "INSERT",
            "FOR UPDATE",
            "FOR DELETE",
            "RESTRICTIVE",
            "TO PUBLIC",
        ],
    );
    typed(&mut cx, &app);
    fill(&mut cx, &at, &[(3, "app"), (5, "total > 0")]);
    let text = ok_sql(&cx, &app);
    assert!(
        text.contains("TO app") && text.contains("WITH CHECK (total > 0)"),
        "{text}"
    );
}

#[gpui_kit::test]
fn cov_ddl_clicking_database_and_column_dialogs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = offline(cx, dir.path());
    let create = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateDatabase, "", "cov_ddl_db")
    };
    reach(
        &mut cx,
        &app,
        &create,
        &[
            "ENCODING = 'UTF8'",
            "ENCODING = 'LATIN1'",
            "ENCODING = 'SQL_ASCII'",
            "IS_TEMPLATE",
        ],
    );
    create(&mut cx, &app);
    let at = fields(&mut cx);
    fill(
        &mut cx,
        &at,
        &[(1, "template0"), (2, "7"), (3, "app_owner"), (5, "C")],
    );
    let text = ok_sql(&cx, &app);
    for want in [
        "TEMPLATE = template0",
        "CONNECTION LIMIT = 7",
        "OWNER = app_owner",
        "LC_COLLATE = 'C'",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }

    open(&mut cx, &app, DialogKind::AlterDatabase, "", "cov_ddl_db");
    assert!(sql(&cx, &app).is_err());
    let at = fields(&mut cx);
    fill(
        &mut cx,
        &at,
        &[
            (1, "cov_ddl_db2"),
            (2, "3"),
            (3, "app_owner"),
            (4, "renamed"),
        ],
    );
    let text = ok_sql(&cx, &app);
    for want in [
        "RENAME TO cov_ddl_db2",
        "CONNECTION LIMIT",
        "OWNER TO app_owner",
        "'renamed'",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }

    let column = nexql_desktop_engine::catalog::ColumnInfo {
        attnum: 1,
        name: "total".into(),
        type_name: "integer".into(),
        not_null: false,
        default: None,
        comment: String::new(),
    };
    let alter = |cx: &mut VisualTestContext, app: &App| {
        app.update_in(cx, |app, window, cx| {
            app.open_alter_column_dialog("cov_ddl", "orders", &column, window, cx);
        });
        draw(cx);
    };
    reach(
        &mut cx,
        &app,
        &alter,
        &[
            "TYPE text",
            "TYPE varchar(255)",
            "TYPE bigint",
            "TYPE numeric(12,2)",
            "TYPE boolean",
            "TYPE date",
            "TYPE timestamptz",
            "TYPE uuid",
            "TYPE jsonb",
            "SET NOT NULL",
        ],
    );
}

#[gpui_kit::test]
fn cov_ddl_clicking_domain_rule_and_event_trigger_chips(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = offline(cx, dir.path());
    let domain = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateDomain, "cov_ddl", "");
        put(cx, app, |d| d.name.clone(), "d");
    };
    reach(
        &mut cx,
        &app,
        &domain,
        &["NOT NULL", "|2|0|0|0]", "|0|0|0|0]", "closed"],
    );

    let info = nexql_desktop_engine::catalog::TypeInfo {
        schema: "cov_ddl".into(),
        name: "d".into(),
        kind: nexql_desktop_engine::catalog::TypeKind::Domain,
        definition:
            "CREATE DOMAIN cov_ddl.d AS integer\n    CONSTRAINT positive CHECK (VALUE > 0);".into(),
        labels: Vec::new(),
    };
    let alter = |cx: &mut VisualTestContext, app: &App| {
        app.update_in(cx, |app, window, cx| {
            app.open_alter_domain_dialog(&info, window, cx);
        });
        draw(cx);
        put(cx, app, |d| d.target.clone(), "d2");
    };
    reach(
        &mut cx,
        &app,
        &alter,
        &["DROP CONSTRAINT positive", "SET NOT NULL", "|1|0|0|0]"],
    );

    let rule = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateRule, "cov_ddl", "orders");
        put(cx, app, |d| d.name.clone(), "r");
    };
    reach(
        &mut cx,
        &app,
        &rule,
        &[
            "ON UPDATE TO",
            "ON DELETE TO",
            "DO INSTEAD",
            "CREATE OR REPLACE RULE",
        ],
    );

    let trigger = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateEventTrigger, "", "");
        put(cx, app, |d| d.name.clone(), "et");
        put(cx, app, |d| d.more.event_trigger_function.clone(), "f");
    };
    reach(
        &mut cx,
        &app,
        &trigger,
        &[
            "ON ddl_command_start",
            "ON table_rewrite",
            "ON sql_drop",
            "ON login",
        ],
    );

    let drop_extension = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::DropExtension, "", "hstore")
    };
    reach(
        &mut cx,
        &app,
        &drop_extension,
        &["DROP EXTENSION hstore CASCADE"],
    );
}

#[gpui_kit::test]
fn cov_ddl_clicking_foreign_data_chips(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = offline(cx, dir.path());
    let server = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateServer, "", "");
        put(cx, app, |d| d.name.clone(), "s");
        put(cx, app, |d| d.more.wrapper.clone(), "postgres_fdw");
    };
    reach(
        &mut cx,
        &app,
        &server,
        &["|0|4|0|0]", "|0|2|0|0]", "SERVER IF NOT EXISTS s"],
    );

    let mapping = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateUserMapping, "", "s");
        put(cx, app, |d| d.name.clone(), "someone");
    };
    reach(
        &mut cx,
        &app,
        &mapping,
        &[
            "FOR CURRENT_USER",
            "FOR PUBLIC",
            "MAPPING IF NOT EXISTS",
            "|0|1|0|0]",
        ],
    );

    let table = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateForeignTable, "cov_ddl", "s");
        put(cx, app, |d| d.name.clone(), "ft");
        put(cx, app, |d| d.more.foreign_columns[1].name.clone(), "note");
    };
    reach(
        &mut cx,
        &app,
        &table,
        &[
            "|0|1|3|0]",
            "|0|1|1|0]",
            "id bigint,",
            "note text NOT NULL",
            "|0|2|2|0]",
            "|0|0|2|0]",
            "TABLE IF NOT EXISTS",
        ],
    );
}

fn table_object(
    cx: &mut VisualTestContext,
    app: &App,
    schema: &str,
    name: &str,
) -> nexql_desktop_engine::DbObject {
    app.update(cx, |app, _| app.load_catalog());
    wait_until(cx, app, "catalog", |app, _| {
        !app.ws.catalog_loading
            && app
                .ws
                .schema_index
                .borrow()
                .objects
                .iter()
                .any(|o| o.schema == schema && o.name == name)
    });
    app.read_with(cx, |app, _| {
        app.ws
            .schema_index
            .borrow()
            .objects
            .iter()
            .find(|o| o.schema == schema && o.name == name)
            .cloned()
            .unwrap()
    })
}

/// Waits for the report of a copy that started after `before` messages.
fn copy_report(cx: &mut VisualTestContext, app: &App, before: usize) -> String {
    let done = |m: &str| {
        m.starts_with("Exported ")
            || m.starts_with("Export of ")
            || m.starts_with("Imported ")
            || m.starts_with("Nothing was imported")
    };
    wait_until(cx, app, "a copy report", |app, _| {
        app.messages.iter().skip(before).any(|m| done(m))
    });
    app.read_with(cx, |app, _| {
        app.messages
            .iter()
            .skip(before)
            .find(|m| done(m))
            .unwrap()
            .clone()
    })
}

fn message_count(cx: &VisualTestContext, app: &App) -> usize {
    app.read_with(cx, |app, _| app.messages.len())
}

fn export(
    cx: &mut VisualTestContext,
    app: &App,
    table: &nexql_desktop_engine::DbObject,
    path: &Path,
    options: crate::copy_options::CopyOptions,
) -> String {
    let before = message_count(cx, app);
    app.update(cx, |app, cx| {
        app.export_table(table, path.to_path_buf(), &options, cx)
    });
    copy_report(cx, app, before)
}

#[gpui_kit::test]
fn cov_ddl_live_table_export_and_import(cx: &mut TestAppContext) {
    use crate::copy_options::{CopyFormat, CopyOptions};
    use crate::file_import::{ColumnMapping, StructuredFormat};
    let dir = tempfile::tempdir().unwrap();
    let Some((app, mut cx)) = live(cx, dir.path()) else {
        return;
    };
    exec(
        &mut cx,
        &app,
        "DROP SCHEMA IF EXISTS cov_ddl_copy CASCADE; CREATE SCHEMA cov_ddl_copy; CREATE TABLE cov_ddl_copy.items (id int, name text); INSERT INTO cov_ddl_copy.items VALUES (1, 'apple'), (2, NULL); CREATE TABLE cov_ddl_copy.sink (id int, name text)",
    );
    let items = table_object(&mut cx, &app, "cov_ddl_copy", "items");
    let sink = table_object(&mut cx, &app, "cov_ddl_copy", "sink");
    let file = |name: &str| dir.path().join(name);
    let of = |format: CopyFormat| CopyOptions {
        format,
        header: matches!(format, CopyFormat::Csv | CopyFormat::Xlsx),
        ..Default::default()
    };

    for (format, name) in [
        (CopyFormat::Csv, "items.csv"),
        (CopyFormat::Text, "items.txt"),
        (CopyFormat::Binary, "items.bin"),
        (CopyFormat::Xlsx, "items.xlsx"),
        (CopyFormat::SqlInsert, "items.sql"),
        (CopyFormat::Markdown, "items.md"),
        (CopyFormat::Html, "items.html"),
    ] {
        let report = export(&mut cx, &app, &items, &file(name), of(format));
        assert!(report.starts_with("Exported "), "{format:?}: {report}");
        assert!(std::fs::metadata(file(name)).unwrap().len() > 0);
    }
    let read = |name: &str| std::fs::read_to_string(file(name)).unwrap();
    assert_eq!(read("items.csv"), "id,name\n1,apple\n2,\n");
    assert_eq!(read("items.txt"), "1\tapple\n2\t\\N\n");
    assert!(
        std::fs::read(file("items.bin"))
            .unwrap()
            .starts_with(b"PGCOPY")
    );
    assert!(read("items.sql").contains("INSERT INTO") && read("items.sql").contains("'apple'"));
    assert!(
        read("items.md").contains("| apple |"),
        "{}",
        read("items.md")
    );
    assert!(read("items.html").contains("<td>apple</td>"));
    app.read_with(&cx, |app, _| {
        let audit = app.env.state_store.list_audit(20).unwrap();
        for action in ["export_csv", "export_xlsx"] {
            assert!(audit.iter().any(|a| a.action == action), "{action}");
        }
    });

    // Failures say why and leave nothing behind.
    let missing = dir.path().join("no-such-dir/x.csv");
    for format in [CopyFormat::Csv, CopyFormat::Xlsx, CopyFormat::Markdown] {
        let report = export(&mut cx, &app, &items, &missing, of(format));
        assert!(report.starts_with("Export of "), "{report}");
    }
    let ghost = object(1, "cov_ddl_copy", "ghost");
    for format in [CopyFormat::Csv, CopyFormat::Xlsx, CopyFormat::SqlInsert] {
        let report = export(&mut cx, &app, &ghost, &file("ghost.out"), of(format));
        assert!(
            report.starts_with("Export of ") && report.contains("ghost"),
            "{report}"
        );
    }
    assert!(!file("ghost.nexql-part").exists());
    app.update(&mut cx, |app, cx| {
        app.export_table(&items, file("x.json"), &of(CopyFormat::Json), cx);
        assert!(app.messages.last().unwrap().contains("result toolbar"));
        app.ws.pane.committing = true;
        app.export_table(&items, file("x.csv"), &of(CopyFormat::Csv), cx);
        assert!(
            app.messages
                .last()
                .unwrap()
                .contains("Wait for the running query")
        );
        app.ws.pane.committing = false;
    });

    // Structured import: the workbook just written, then JSON.
    let mapping = |names: &[(&str, &str)]| -> Vec<ColumnMapping> {
        names
            .iter()
            .enumerate()
            .map(|(i, (from, to))| ColumnMapping {
                source_index: i,
                source_name: from.to_string(),
                target_column: Some(to.to_string()),
            })
            .collect()
    };
    let import =
        |cx: &mut VisualTestContext, path: std::path::PathBuf, format, map: Vec<ColumnMapping>| {
            let before = message_count(cx, &app);
            app.update(cx, |app, cx| {
                app.import_structured_table(&sink, path, format, None, true, map, cx)
            });
            copy_report(cx, &app, before)
        };
    let both = mapping(&[("id", "id"), ("name", "name")]);
    let report = import(
        &mut cx,
        file("items.xlsx"),
        StructuredFormat::Xlsx,
        both.clone(),
    );
    assert_eq!(report, "Imported 2 row(s) into \"cov_ddl_copy\".\"sink\"");
    std::fs::write(file("in.json"), r#"[{"id": 3, "name": "pear"}]"#).unwrap();
    let report = import(
        &mut cx,
        file("in.json"),
        StructuredFormat::Json,
        both.clone(),
    );
    assert!(report.starts_with("Imported 1 row(s)"), "{report}");
    std::fs::write(file("bad.json"), r#"[{"id": "not a number", "name": "x"}]"#).unwrap();
    let report = import(
        &mut cx,
        file("bad.json"),
        StructuredFormat::Json,
        both.clone(),
    );
    assert!(report.starts_with("Nothing was imported"), "{report}");
    let report = import(
        &mut cx,
        file("gone.json"),
        StructuredFormat::Json,
        both.clone(),
    );
    assert!(report.starts_with("Nothing was imported"), "{report}");
    assert_eq!(
        scalar(&mut cx, &app, "SELECT count(*) FROM cov_ddl_copy.sink"),
        "3"
    );
    app.update(&mut cx, |app, cx| {
        app.import_structured_table(
            &sink,
            file("in.json"),
            StructuredFormat::Json,
            None,
            true,
            Vec::new(),
            cx,
        );
        assert!(
            app.messages
                .last()
                .unwrap()
                .to_lowercase()
                .contains("column")
        );
        app.ws.pane.committing = true;
        app.import_structured_table(
            &sink,
            file("in.json"),
            StructuredFormat::Json,
            None,
            true,
            both.clone(),
            cx,
        );
        app.import_table(&sink, file("items.csv"), &of(CopyFormat::Csv), cx);
        app.ws.pane.committing = false;
        app.ws.access_mode = AccessMode::Read;
        app.import_structured_table(
            &sink,
            file("in.json"),
            StructuredFormat::Json,
            None,
            true,
            both.clone(),
            cx,
        );
        assert!(app.messages.iter().any(|m| m.contains("READ to WRITE")));
        app.ws.access_mode = AccessMode::Write;
    });

    // Plain COPY imports: a missing file, and one with a wrong row.
    let before = message_count(&cx, &app);
    app.update(&mut cx, |app, cx| {
        app.import_table(&sink, file("gone.csv"), &of(CopyFormat::Csv), cx)
    });
    let report = copy_report(&mut cx, &app, before);
    assert!(report.contains("could not open"), "{report}");
    std::fs::write(file("bad.csv"), "id,name\n1,a\noops,b\n").unwrap();
    let before = message_count(&cx, &app);
    app.update(&mut cx, |app, cx| {
        app.import_table(&sink, file("bad.csv"), &of(CopyFormat::Csv), cx)
    });
    let report = copy_report(&mut cx, &app, before);
    assert!(report.starts_with("Nothing was imported"), "{report}");

    // The file pickers: cancelled, then answered.
    app.update_in(&mut cx, |app, window, cx| {
        app.choose_export_file(items.clone(), of(CopyFormat::Csv), window, cx)
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    let before = message_count(&cx, &app);
    app.update_in(&mut cx, |app, window, cx| {
        app.choose_export_file(items.clone(), of(CopyFormat::Csv), window, cx)
    });
    cx.run_until_parked();
    let picked = file("picked.csv");
    cx.simulate_new_path_selection(|dir| {
        assert!(dir.ends_with("exports"));
        Some(picked.clone())
    });
    assert!(copy_report(&mut cx, &app, before).ends_with("picked.csv"));

    app.update_in(&mut cx, |app, window, cx| {
        app.choose_import_file(sink.clone(), of(CopyFormat::Csv), window, cx)
    });
    cx.run_until_parked();
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    let before = message_count(&cx, &app);
    app.update_in(&mut cx, |app, window, cx| {
        app.choose_import_file(sink.clone(), of(CopyFormat::Csv), window, cx)
    });
    cx.run_until_parked();
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && !options.multiple);
        Some(vec![picked.clone()])
    });
    assert!(copy_report(&mut cx, &app, before).starts_with("Imported 2 row(s)"));
    app.update_in(&mut cx, |app, window, cx| {
        app.ws.access_mode = AccessMode::Read;
        app.choose_import_file(sink.clone(), of(CopyFormat::Csv), window, cx);
        assert!(app.messages.iter().any(|m| m.contains("READ to WRITE")));
        app.ws.access_mode = AccessMode::Write;
    });

    // The dialogs hand their options on to the pickers.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_copy_dialog(items.clone(), false, window, cx);
        app.finish_copy_dialog(window, cx);
        assert!(app.ddl_dialog.is_none());
    });
    cx.run_until_parked();
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    app.update_in(&mut cx, |app, window, cx| {
        app.open_copy_dialog(sink.clone(), true, window, cx);
        app.ws.access_mode = AccessMode::Read;
        app.finish_copy_dialog(window, cx);
        assert!(app.ddl_dialog.is_some(), "READ mode keeps the dialog");
        app.ws.access_mode = AccessMode::Write;
        app.finish_copy_dialog(window, cx);
        assert!(app.ddl_dialog.is_none());
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();

    // The export dialog's chips change the COPY statement.
    let export_dialog = |cx: &mut VisualTestContext, app: &App| {
        app.update_in(cx, |app, window, cx| {
            app.open_copy_dialog(items.clone(), false, window, cx);
        });
        draw(cx);
    };
    let found = reach(
        &mut cx,
        &app,
        &export_dialog,
        &[
            "(SELECT * FROM \"cov_ddl_copy\".\"items\") TO STDOUT WITH (FORMAT text",
            "FORMAT binary",
            "(FORMAT csv)",
            "DELIMITER ';'",
            "DELIMITER '|'",
            "SELECT name FROM",
            "SELECT id FROM",
        ],
    );
    // Every format draws its own fields.
    for (at, state) in &found {
        if state.contains("FORMAT") || state.contains("SELECT *") {
            export_dialog(&mut cx, &app);
            click(&mut cx, *at);
        }
    }
    app.update(&mut cx, |app, cx| app.close_ddl_dialog(cx));

    let filter = |cx: &mut VisualTestContext, app: &App| {
        app.update_in(cx, |app, window, cx| {
            app.open_filter_dialog(items.clone(), window, cx);
        });
        draw(cx);
    };
    let found = reach(
        &mut cx,
        &app,
        &filter,
        &[
            "SELECT name\nFROM",
            "SELECT id\nFROM",
            "ORDER BY id\n",
            "ORDER BY name\n",
            "LIMIT 100;",
            "LIMIT 10000;",
            "\"items\";",
        ],
    );
    let by_id = found
        .iter()
        .find(|(_, s)| s.contains("ORDER BY id\n"))
        .unwrap()
        .0;
    let by_name = found
        .iter()
        .find(|(_, s)| s.contains("ORDER BY name\n"))
        .unwrap()
        .0;
    filter(&mut cx, &app);
    // Chips to the left keep their place when a later one grows its arrow.
    click(&mut cx, by_name);
    click(&mut cx, by_name);
    click(&mut cx, by_id);
    assert!(ok_sql(&cx, &app).contains("ORDER BY name DESC, id"));

    exec(&mut cx, &app, "DROP SCHEMA cov_ddl_copy CASCADE");
}

/// A structured import picked, mapped and run from the dialog itself.
#[gpui_kit::test]
fn cov_ddl_live_structured_import_dialog(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let Some((app, mut cx)) = live(cx, dir.path()) else {
        return;
    };
    exec(
        &mut cx,
        &app,
        "DROP SCHEMA IF EXISTS cov_ddl_imp CASCADE; CREATE SCHEMA cov_ddl_imp; CREATE TABLE cov_ddl_imp.t (id int, name text)",
    );
    let table = table_object(&mut cx, &app, "cov_ddl_imp", "t");
    let json = dir.path().join("rows.json");
    std::fs::write(&json, r#"[{"id": 1, "name": "a", "extra": null}]"#).unwrap();
    let broken = dir.path().join("broken.json");
    std::fs::write(&broken, "{ not json").unwrap();
    let start = |cx: &mut VisualTestContext, app: &App| {
        app.update_in(cx, |app, window, cx| {
            app.open_copy_dialog(table.clone(), true, window, cx);
        });
        draw(cx);
    };
    let found = probe(&mut cx, &app, &start, &[]);
    let structured: Vec<Point<Pixels>> = found
        .iter()
        .filter(|(_, s)| s.contains("Pick a file to preview"))
        .map(|(at, _)| *at)
        .collect();
    assert!(!structured.is_empty(), "{found:#?}");
    // The JSON chip is the last of the structured formats.
    let as_json = *structured.last().unwrap();
    let chosen = |cx: &mut VisualTestContext, app: &App| {
        start(cx, app);
        click(cx, as_json);
    };
    // Find the button that asks for the file.
    chosen(&mut cx, &app);
    while cx.did_prompt_for_paths() {
        cx.simulate_path_prompt_response(|_| None);
        cx.run_until_parked();
    }
    let mut pick = None;
    for at in grid(&mut cx) {
        cx.simulate_click(at, Modifiers::none());
        if cx.did_prompt_for_paths() {
            pick = Some(at);
            break;
        }
        if sql(&cx, &app).is_err_and(|e| !e.contains("Pick a file")) {
            chosen(&mut cx, &app);
        }
        if app.read_with(&cx, |app, _| app.ddl_dialog.is_none()) {
            chosen(&mut cx, &app);
        }
    }
    let pick = pick.expect("a Choose file button");
    cx.simulate_path_prompt_response(|_| Some(vec![broken.clone()]));
    cx.run_until_parked();
    draw(&mut cx);
    assert!(sql(&cx, &app).is_err());

    let loaded = |cx: &mut VisualTestContext, app: &App| {
        chosen(cx, app);
        click(cx, pick);
        cx.simulate_path_prompt_response(|_| Some(vec![json.clone()]));
        cx.run_until_parked();
        draw(cx);
    };
    loaded(&mut cx, &app);
    let text = ok_sql(&cx, &app);
    assert!(
        text.contains("\"cov_ddl_imp\".\"t\" (\"id\", \"name\")"),
        "{text}"
    );
    // Mapping chips cycle a column through the table's columns and skip.
    reach(&mut cx, &app, &loaded, &["ERR ", "(\"id\")"]);

    loaded(&mut cx, &app);
    let before = message_count(&cx, &app);
    app.update_in(&mut cx, |app, window, cx| {
        app.finish_copy_dialog(window, cx)
    });
    let report = copy_report(&mut cx, &app, before);
    assert!(report.starts_with("Imported 1 row(s)"), "{report}");
    assert_eq!(scalar(&mut cx, &app, "SELECT name FROM cov_ddl_imp.t"), "a");
    exec(&mut cx, &app, "DROP SCHEMA cov_ddl_imp CASCADE");
}

/// With a server, the dialogs offer its roles, columns and schemas as chips.
#[gpui_kit::test]
fn cov_ddl_live_chips_from_the_server(cx: &mut TestAppContext) {
    use super::super::server_tree::ServerGroup;
    let dir = tempfile::tempdir().unwrap();
    let Some((app, mut cx)) = live(cx, dir.path()) else {
        return;
    };
    exec(
        &mut cx,
        &app,
        "DROP SCHEMA IF EXISTS cov_ddl_chips CASCADE; CREATE SCHEMA cov_ddl_chips; CREATE TABLE cov_ddl_chips.t (alpha int, beta text)",
    );
    table_object(&mut cx, &app, "cov_ddl_chips", "t");
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Read, cx);
        app.toggle_server_group(ServerGroup::Roles, cx);
    });
    wait_until(&mut cx, &app, "roles", |app, _| {
        matches!(app.ws.server_tree.roles, Some(Ok(_)))
    });

    let index = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateIndex, "cov_ddl_chips", "t")
    };
    let found = probe(&mut cx, &app, &index, &[]);
    // With no column typed, only a column chip can make the SQL ready.
    let chip = found
        .iter()
        .find(|(_, s)| s.contains("(alpha)"))
        .expect("an alpha chip")
        .0;
    let second = found
        .iter()
        .find(|(_, s)| s.contains("(beta)"))
        .expect("a beta chip")
        .0;
    index(&mut cx, &app);
    click(&mut cx, chip);
    click(&mut cx, second);
    assert!(ok_sql(&cx, &app).contains("(alpha, beta)"));

    let role = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateRole, "", "cov_ddl_role")
    };
    reach(&mut cx, &app, &role, &["IN ROLE postgres"]);

    let grant = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::Grant, "cov_ddl_chips", "t")
    };
    reach(&mut cx, &app, &grant, &["TO postgres", "TO PUBLIC"]);

    let database = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::CreateDatabase, "", "cov_ddl_db")
    };
    reach(&mut cx, &app, &database, &["OWNER = postgres"]);

    let alter = |cx: &mut VisualTestContext, app: &App| {
        open(cx, app, DialogKind::AlterDatabase, "", "cov_ddl_db")
    };
    reach(&mut cx, &app, &alter, &["OWNER TO postgres"]);
    exec(&mut cx, &app, "SELECT 1");
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    exec(&mut cx, &app, "DROP SCHEMA cov_ddl_chips CASCADE");
}
