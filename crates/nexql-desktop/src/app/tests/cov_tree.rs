//! Coverage suite: see the owner list in tests.rs. Uses the helpers in
//! `super` (open_app, draw, wait_until, run_and_wait, ...).
//!
//! Menus are built with the real builders into a window of their own and
//! driven with the arrow keys, so every entry is checked in order by what it
//! does, and the list is checked to end where it should (the selection wraps).

#[allow(unused_imports)]
use super::*;

use gpui_kit::component::menu::PopupMenu;
use gpui_kit::{Context, Focusable as _, Window};
use nexql_desktop_engine::catalog::{self, ServerObjectKind, TypeKind};
use nexql_desktop_engine::{CatalogName, DbObject, NamedKind, ObjectKind};

use super::super::object_menu;
use super::super::object_view::ObjectAction;
use super::super::server_tree::ServerList;
use crate::scripts::{
    ChildKind, ChildScript, DatabaseScript, ExtensionScript, RoleScript, SchemaScript, Script,
    ScriptTarget, ServerDatabaseScript, TypeScript,
};
use crate::server_config::Setting;

type Build = Box<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

fn boxed(
    f: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> Build {
    Box::new(f)
}

/// Objects of one of everything, in a database of its own.
const SEED: &str = r#"
CREATE TABLE cov_parent (id int PRIMARY KEY, label text);
CREATE TABLE cov_items (
    id int PRIMARY KEY,
    name text NOT NULL DEFAULT 'x',
    parent_id int REFERENCES cov_parent(id),
    qty int CHECK (qty >= 0)
);
CREATE INDEX cov_items_name_idx ON cov_items (name);
CREATE FUNCTION cov_trg() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
CREATE TRIGGER cov_items_trg BEFORE INSERT ON cov_items FOR EACH ROW EXECUTE FUNCTION cov_trg();
ALTER TABLE cov_items ENABLE ROW LEVEL SECURITY;
CREATE POLICY cov_pol ON cov_items USING (true);
INSERT INTO cov_parent VALUES (1, 'a');
INSERT INTO cov_items VALUES (1, 'alpha', 1, 2), (2, 'beta', NULL, 3);
CREATE TABLE cov_part (id int, at date) PARTITION BY RANGE (at);
CREATE TABLE cov_part_1 PARTITION OF cov_part FOR VALUES FROM ('2020-01-01') TO ('2021-01-01');
CREATE TABLE cov_locked (a int);
ALTER TABLE cov_locked ENABLE ROW LEVEL SECURITY;
CREATE VIEW cov_view AS SELECT id, name FROM cov_items;
CREATE MATERIALIZED VIEW cov_mat AS SELECT id FROM cov_items;
CREATE VIEW cov_view2 AS SELECT id FROM cov_view;
CREATE SEQUENCE cov_seq;
CREATE FUNCTION cov_add(a int, b int) RETURNS int LANGUAGE sql AS 'SELECT a + b';
CREATE PROCEDURE cov_proc() LANGUAGE sql AS 'SELECT 1';
CREATE TYPE cov_mood AS ENUM ('low', 'high');
CREATE DOMAIN cov_pos AS int CHECK (VALUE > 0);
CREATE TYPE cov_pair AS (a int, b text);
CREATE TYPE cov_range AS RANGE (subtype = int4);
CREATE SCHEMA cov_other;
CREATE TYPE cov_other.cov_flag AS ENUM ('on');
CREATE TABLE cov_other.cov_far (id int);
CREATE SCHEMA cov_empty;
CREATE EXTENSION IF NOT EXISTS postgres_fdw;
CREATE SERVER cov_srv FOREIGN DATA WRAPPER postgres_fdw OPTIONS (dbname 'postgres');
CREATE USER MAPPING FOR CURRENT_USER SERVER cov_srv;
CREATE FOREIGN TABLE cov_foreign (id int) SERVER cov_srv;
CREATE PUBLICATION cov_pub FOR TABLE cov_items;
CREATE SUBSCRIPTION cov_sub CONNECTION 'dbname=postgres' PUBLICATION cov_none WITH (connect = false);
CREATE FUNCTION cov_evt() RETURNS event_trigger LANGUAGE plpgsql AS 'BEGIN END';
CREATE EVENT TRIGGER cov_evtrg ON ddl_command_start EXECUTE FUNCTION cov_evt();
ALTER EVENT TRIGGER cov_evtrg DISABLE;
CREATE COLLATION cov_coll (locale = 'C');
CREATE AGGREGATE cov_sum (int) (sfunc = int4pl, stype = int);
CREATE OPERATOR === (LEFTARG = int, RIGHTARG = int, PROCEDURE = int4eq);
CREATE TEXT SEARCH CONFIGURATION cov_ts (COPY = simple)
"#;

struct Fixture {
    app: App,
    cx: VisualTestContext,
    database: String,
    _dir: tempfile::TempDir,
    /// The page an entry starts from; another one is its effect.
    home: RailSection,
}

fn pg_url() -> Option<String> {
    let url = std::env::var("NEXQL_TEST_PG_URL").ok();
    if url.is_none() {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
    }
    url
}

fn with_database(url: &str, database: &str) -> String {
    let (base, query) = url.split_once('?').map_or((url, ""), |(b, q)| (b, q));
    let base = base.rsplit_once('/').map_or(base, |(b, _)| b);
    format!("{base}/{database}?{query}")
}

fn connect(cx: &mut TestAppContext, config: &str) -> (App, VisualTestContext, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut vcx) = open_app(cx, dir.path(), config, true, store());
    wait_until(&mut vcx, &app, "connection", |app, _| {
        app.live().is_some() && !app.ws.catalog_loading && app.ws.server_tree.databases.is_some()
    });
    app.update(&mut vcx, |app, _| {
        app.ws.access_ceiling = AccessMode::Admin;
        app.ws.access_mode = AccessMode::Admin;
    });
    (app, vcx, dir)
}

/// A fresh database `database` holding `SEED`, open in the app in ADMIN mode.
// Databases are named `zz_cov_tree_*` so they sort after every database the
// older tests in tests.rs create: a row above theirs could push their row out
// of the visible tree while both run in parallel.
fn fixture(cx: &mut TestAppContext, url: &str, database: &str) -> Fixture {
    let admin = format!("default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\n");
    {
        let (app, mut vcx, _dir) = connect(cx, &admin);
        // A subscription left by an earlier run keeps its database alive.
        run_and_wait(
            &mut vcx,
            &app,
            &format!(
                "SELECT 1 FROM pg_subscription s JOIN pg_database d ON d.oid = s.subdbid \
                 WHERE d.datname = '{database}'"
            ),
        );
        if cell(&vcx, &app, 0, 0).is_some() {
            let config = format!(
                "default_profile = \"local\"\n\n[profiles.local]\nurl = \"{}\"\n",
                with_database(url, database)
            );
            let (old, mut ocx, _dir) = connect(cx, &config);
            for sql in [
                "ALTER SUBSCRIPTION cov_sub SET (slot_name = NONE)",
                "DROP SUBSCRIPTION cov_sub",
            ] {
                run_and_wait(&mut ocx, &old, sql);
            }
        }
        for sql in [
            format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"),
            format!("CREATE DATABASE {database}"),
        ] {
            run_and_wait(&mut vcx, &app, &sql);
            app.read_with(&vcx, |app, _| assert_eq!(app.ws.pane.last_error, None));
        }
    }
    let config = format!(
        "default_profile = \"local\"\n\n[profiles.local]\nurl = \"{}\"\n",
        with_database(url, database)
    );
    let (app, mut vcx, dir) = connect(cx, &config);
    for sql in SEED.split(";\n") {
        run_and_wait(&mut vcx, &app, sql);
        app.read_with(&vcx, |app, _| {
            assert_eq!(app.ws.pane.last_error, None, "{sql}");
        });
    }
    app.update(&mut vcx, |app, _| app.load_catalog());
    wait_until(&mut vcx, &app, "catalog", |app, _| {
        !app.ws.catalog_loading
            && app
                .ws
                .schema_index
                .borrow()
                .objects
                .iter()
                .any(|o| o.name == "cov_items")
    });
    Fixture {
        app,
        cx: vcx,
        database: database.to_string(),
        _dir: dir,
        home: RailSection::Notebooks,
    }
}

impl Fixture {
    fn object(&self, name: &str) -> DbObject {
        self.app.read_with(&self.cx, |app, _| {
            app.ws
                .schema_index
                .borrow()
                .objects
                .iter()
                .find(|o| o.name == name)
                .cloned()
                .unwrap_or_else(|| panic!("{name} is not listed"))
        })
    }

    /// Puts the app where each effect of a menu entry can be told apart.
    fn reset(&mut self) {
        let app = self.app.clone();
        let home = self.home;
        wait_until(&mut self.cx, &app, "idle", |app, _| {
            app.ws.running.is_none()
        });
        app.update_in(&mut self.cx, |app, window, cx| {
            app.close_ddl_dialog(cx);
            while app.tabs.len() > 1 {
                app.close_tab(app.tabs.len() - 1, window, cx);
            }
            app.ws.selected_object = None;
            app.ws.named_focus = None;
            app.ws.erd_schema = None;
            app.messages.clear();
            app.active_rail = home;
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(String::new()));
        });
    }

    fn effect(&self) -> String {
        self.app.read_with(&self.cx, |app, cx| {
            let clip = cx.read_from_clipboard().and_then(|c| c.text());
            if let Some(text) = clip.filter(|t| !t.is_empty()) {
                format!("copy:{text}")
            } else if let Some(dialog) = &app.ddl_dialog {
                format!("dialog:{:?}", dialog.kind())
            } else if app.tabs.len() > 1 {
                format!("tab:{}", app.tabs.last().unwrap().title)
            } else if let Some(o) = &app.ws.selected_object {
                format!("select:{}", o.name)
            } else if app.active_rail != self.home {
                format!("rail:{:?}", app.active_rail)
            } else {
                "none".to_string()
            }
        })
    }

    /// Opens the menu and presses enter on entry `path[0]`; with a second
    /// index, on that entry of its submenu.
    fn press(&mut self, build: Build, path: &[usize]) {
        let handle = self.cx.add_window(|window, cx| {
            let menu = PopupMenu::build(window, cx, build);
            let focus = menu.focus_handle(cx);
            focus.focus(window, cx);
            Root::new(menu, window, cx)
        });
        let mut menu = VisualTestContext::from_window(handle.into(), &self.cx);
        draw(&mut menu);
        let key = |menu: &mut VisualTestContext, k: &str| {
            menu.simulate_keystrokes(k);
            // A submenu is placed on the frame after its item.
            draw(menu);
            menu.run_until_parked();
            draw(menu);
        };
        for _ in 0..=path[0] {
            key(&mut menu, "down");
        }
        if let Some(sub) = path.get(1) {
            key(&mut menu, "enter");
            for _ in 0..*sub {
                key(&mut menu, "down");
            }
        }
        menu.simulate_keystrokes("enter");
        menu.run_until_parked();
        menu.update(|window, _| window.remove_window());
        // The menu's window was the last to draw something of the app.
        draw(&mut self.cx);
    }

    /// Asserts entry `path` does `expected`.
    fn expect(&mut self, build: Build, path: &[usize], expected: &str) {
        self.reset();
        self.press(build, path);
        let mut got = self.effect();
        if expected != "none" {
            let deadline = Instant::now() + Duration::from_secs(15);
            while got == "none" && Instant::now() < deadline {
                self.cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
                got = self.effect();
            }
        }
        assert_eq!(got, expected, "entry {path:?}");
    }

    /// The whole menu, entry by entry. "sub" marks a submenu; after the last
    /// entry the selection wraps to the first.
    fn menu(&mut self, build: impl Fn() -> Build, expected: &[String]) {
        for (i, want) in expected.iter().enumerate() {
            let want = if want == "sub" { "none" } else { want };
            self.expect(build(), &[i], want);
        }
        if expected[0] != "sub" {
            self.expect(build(), &[expected.len()], &expected[0]);
        }
    }

    fn submenu(&mut self, build: impl Fn() -> Build, at: usize, expected: &[String]) {
        for (j, want) in expected.iter().enumerate() {
            self.expect(build(), &[at, j], want);
        }
        self.expect(build(), &[at, expected.len()], &expected[0]);
    }

    fn weak(&self) -> gpui_kit::WeakEntity<NexqlDesktopApp> {
        self.app.downgrade()
    }
}

fn dialog(kind: DialogKind) -> String {
    format!("dialog:{kind:?}")
}

fn tab(title: impl std::fmt::Display) -> String {
    format!("tab:{title}")
}

fn copy(text: impl std::fmt::Display) -> String {
    format!("copy:{text}")
}

fn verb(label: &str) -> String {
    label.to_ascii_lowercase().replace([' ', ','], "_")
}

/// The object menu of `name`, checked entry by entry, submenus included.
fn check_object_menu(f: &mut Fixture, name: &str) {
    let o = f.object(name);
    let kind = o.kind;
    let target = ScriptTarget::new(&o.schema, &o.name, kind);
    let script = |s: Script| tab(s.tab_title(&target));
    let applicable = |all: &[Script]| -> Vec<String> {
        all.iter()
            .filter(|s| s.applies(kind))
            .map(|s| script(*s))
            .collect()
    };
    let table = matches!(kind, ObjectKind::Table | ObjectKind::PartitionedTable);
    let relation = kind.is_relation() && kind != ObjectKind::Sequence;
    let routine = matches!(kind, ObjectKind::Function | ObjectKind::Procedure);

    let mut top: Vec<String> = Vec::new();
    if relation {
        top.extend([
            tab(name),
            dialog(DialogKind::FilterRows),
            script(Script::Count),
        ]);
    }
    if kind == ObjectKind::Sequence {
        top.push(script(Script::SelectAll));
    }
    if routine {
        top.push(script(Script::Call));
    }
    // Properties, Pin / unpin favorite, and Dependencies.
    top.extend([
        format!("select:{name}"),
        "none".into(),
        format!("select:{name}"),
    ]);

    let mut scripts = vec![tab(format!("{name}_create.sql"))];
    let mut templates = vec![
        Script::SelectAll,
        Script::SelectColumns,
        Script::Insert,
        Script::Update,
        Script::Delete,
        Script::Call,
        Script::SequenceNext,
    ];
    if kind == ObjectKind::Sequence {
        templates.retain(|s| *s != Script::SelectAll);
    }
    scripts.extend(applicable(&templates));

    let mut edit: Vec<String> = Vec::new();
    if table {
        edit.extend([
            dialog(DialogKind::AlterTable),
            dialog(DialogKind::CreateIndex),
            script(Script::AddColumn),
            dialog(DialogKind::CreateTrigger),
            dialog(DialogKind::CreatePolicy),
            dialog(DialogKind::CreateRule),
        ]);
    }
    if kind == ObjectKind::View {
        edit.extend([
            dialog(DialogKind::CreateTrigger),
            dialog(DialogKind::CreateRule),
        ]);
    }
    if kind == ObjectKind::MaterializedView {
        edit.push(dialog(DialogKind::CreateIndex));
    }
    if kind == ObjectKind::Sequence {
        edit.push(dialog(DialogKind::AlterSequence));
    }
    edit.push(dialog(DialogKind::Grant));
    edit.extend(applicable(&[
        Script::Rename,
        Script::SetSchema,
        Script::Owner,
        Script::Comment,
        Script::GrantSelect,
        Script::GrantAll,
        Script::Lock,
        Script::EnableRls,
        Script::DisableRls,
        Script::CreatePartition,
        Script::AttachPartition,
    ]));
    let maintenance = applicable(&[
        Script::Vacuum,
        Script::VacuumAnalyze,
        Script::Analyze,
        Script::Reindex,
        Script::Cluster,
        Script::Refresh,
        Script::RefreshConcurrently,
        Script::VacuumFull,
        Script::SequenceReset,
    ]);
    let statistics = applicable(&[Script::Stats, Script::Size, Script::Dependents]);

    let scripts_at = top.len();
    top.push("sub".into());
    let edit_at = top.len();
    top.push("sub".into());
    let maintenance_at = (!maintenance.is_empty()).then(|| {
        top.push("sub".into());
        top.len() - 1
    });
    let statistics_at = top.len();
    top.push("sub".into());
    if table {
        top.extend([
            dialog(DialogKind::ExportData),
            dialog(DialogKind::ImportData),
            "rail:Dashboard".into(),
        ]);
    }
    if table || matches!(kind, ObjectKind::View | ObjectKind::MaterializedView) {
        top.push("rail:Erd".into());
    }
    top.extend([copy(name), copy(target.qualified())]);
    if Script::Truncate.applies(kind) {
        top.extend([script(Script::Truncate), script(Script::TruncateCascade)]);
    }
    top.extend([script(Script::Drop), script(Script::DropCascade)]);

    let weak = f.weak();
    let object = o.clone();
    let build = move || boxed(object_menu::object_menu(weak.clone(), object.clone()));
    f.menu(&build, &top);
    f.submenu(&build, scripts_at, &scripts);
    f.submenu(&build, edit_at, &edit);
    if let Some(at) = maintenance_at {
        f.submenu(&build, at, &maintenance);
    }
    if !statistics.is_empty() {
        f.submenu(&build, statistics_at, &statistics);
    }
}

#[gpui_kit::test]
fn table_and_partitioned_table_menus(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let mut f = fixture(cx, &url, "zz_cov_tree_tables");
    check_object_menu(&mut f, "cov_items");
    check_object_menu(&mut f, "cov_part");

    // Row scripts read the key from the server before they are written.
    let items = f.object("cov_items");
    f.reset();
    f.app.update_in(&mut f.cx, |app, window, cx| {
        app.run_menu_command(MenuCommand::Script(items, Script::Insert), window, cx);
    });
    let app = f.app.clone();
    wait_until(&mut f.cx, &app, "insert script", |app, _| {
        app.tabs.len() > 1
    });
    app.read_with(&f.cx, |app, _| {
        let sql = &app.tabs.last().unwrap().sql;
        assert!(
            sql.contains("INSERT INTO") && sql.contains("parent_id"),
            "{sql}"
        );
    });
}

#[gpui_kit::test]
fn view_matview_foreign_sequence_and_routine_menus(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let mut f = fixture(cx, &url, "zz_cov_tree_others");
    for name in [
        "cov_view",
        "cov_mat",
        "cov_foreign",
        "cov_seq",
        "cov_add",
        "cov_proc",
    ] {
        check_object_menu(&mut f, name);
    }

    // A system relation offers nothing that changes it.
    let system = DbObject {
        schema: "pg_catalog".into(),
        name: "pg_class".into(),
        ..f.object("cov_items")
    };
    let weak = f.weak();
    let target = ScriptTarget::new("pg_catalog", "pg_class", ObjectKind::Table);
    let build = move || boxed(object_menu::object_menu(weak.clone(), system.clone()));
    f.menu(
        &build,
        &[
            tab("pg_class"),
            dialog(DialogKind::FilterRows),
            tab(Script::Count.tab_title(&target)),
            "select:pg_class".into(),
            "none".into(),
            "select:pg_class".into(),
            "sub".into(),
            "sub".into(),
            dialog(DialogKind::ExportData),
            copy("pg_class"),
            copy(target.qualified()),
        ],
    );
}

#[gpui_kit::test]
fn a_table_menu_lists_export_once(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let mut f = fixture(cx, &url, "zz_cov_tree_bug");
    let o = f.object("cov_items");
    let weak = f.weak();
    // Entries: rows, filtered, count, properties, favorite, dependencies, four
    // submenus, then "Export data…" at 10. Import should come right after it.
    f.expect(
        boxed(object_menu::object_menu(weak, o)),
        &[11],
        &dialog(DialogKind::ImportData),
    );
}

#[gpui_kit::test]
fn the_connection_menu_opens_the_dashboard(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let mut f = fixture(cx, &url, "zz_cov_tree_dash");
    let weak = f.weak();
    f.expect(
        boxed(object_menu::connection_menu(weak, "local".into(), true)),
        &[2],
        "rail:Dashboard",
    );
}

#[gpui_kit::test]
fn column_index_constraint_trigger_menus(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let mut f = fixture(cx, &url, "zz_cov_tree_children");
    let table = f.object("cov_items");
    let oid = table.oid;
    let opened = table.clone();
    f.app
        .update(&mut f.cx, |app, cx| app.toggle_table(&opened, cx));
    let app = f.app.clone();
    wait_until(&mut f.cx, &app, "parts", |app, _| {
        matches!(app.ws.table_tree.parts.get(&oid), Some(Ok(_)))
    });

    let cases = [
        (ChildKind::Column, "name", "text"),
        (ChildKind::Index, "cov_items_name_idx", "CREATE INDEX"),
        (
            ChildKind::Constraint,
            "cov_items_qty_check",
            "CHECK (qty >= 0)",
        ),
        (ChildKind::Trigger, "cov_items_trg", "CREATE TRIGGER"),
        (ChildKind::Policy, "cov_pol", "USING (true)"),
        (ChildKind::Partition, "cov_part_1", "FOR VALUES"),
    ];
    for (kind, name, definition) in cases {
        let mut expected = Vec::new();
        if kind == ChildKind::Column {
            expected.push(dialog(DialogKind::AlterColumn));
        }
        for s in ChildScript::for_kind(kind) {
            expected.push(tab(format!("{name}_{}.sql", verb(s.label()))));
        }
        if matches!(kind, ChildKind::Trigger | ChildKind::Constraint) {
            // Dependencies opens and runs a query.
            expected.push(tab(format!(
                "{}_dependencies.sql",
                format!("{name} on cov_items").replace([' ', '.'], "_")
            )));
        }
        expected.push(copy(name));
        // Refresh reads the parts again and says nothing.
        expected.push("none".into());
        let (weak, table) = (f.weak(), table.clone());
        let build = move || {
            boxed(object_menu::child_menu(
                weak.clone(),
                table.clone(),
                kind,
                name.to_string(),
                definition.to_string(),
            ))
        };
        f.menu(&build, &expected);
    }

    // A column of a view cannot be altered, and a column that is gone says so.
    let view = f.object("cov_view");
    let weak = f.weak();
    let first = tab(format!(
        "id_{}.sql",
        verb(ChildScript::for_kind(ChildKind::Column)[0].label())
    ));
    f.expect(
        boxed(object_menu::child_menu(
            weak,
            view.clone(),
            ChildKind::Column,
            "id".into(),
            "int4".into(),
        )),
        &[0],
        &first,
    );
    f.reset();
    f.app.update_in(&mut f.cx, |app, window, cx| {
        app.run_menu_command(MenuCommand::AlterColumn(view, "nope".into()), window, cx);
        assert!(app.ddl_dialog.is_none());
        assert!(
            app.messages.iter().any(|m| m.contains("columns again")),
            "{:?}",
            app.messages
        );
    });
}

#[gpui_kit::test]
fn schema_connection_and_group_menus(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let mut f = fixture(cx, &url, "zz_cov_tree_schema");
    let weak = f.weak();

    let w = weak.clone();
    let schema = move || boxed(object_menu::schema_menu(w.clone(), "cov_other".into()));
    let mut expected = vec![
        dialog(DialogKind::CreateTable),
        dialog(DialogKind::CreateView),
        dialog(DialogKind::CreateSequence),
        dialog(DialogKind::CreateFunction),
        dialog(DialogKind::CreateProcedure),
        dialog(DialogKind::CreateType),
        dialog(DialogKind::CreateDomain),
        dialog(DialogKind::CreateForeignTable),
        dialog(DialogKind::AlterSchema),
        dialog(DialogKind::Grant),
        dialog(DialogKind::Grant),
        "rail:Erd".into(),
        "rail:Dashboard".into(),
    ];
    let scripts_at = expected.len();
    expected.push("sub".into());
    expected.push(copy("cov_other"));
    for s in [SchemaScript::Drop, SchemaScript::DropCascade] {
        expected.push(tab(format!("cov_other_{}.sql", verb(s.label()))));
    }
    f.menu(&schema, &expected);
    let scripts: Vec<String> = SchemaScript::ALL
        .into_iter()
        .filter(|s| !s.destructive())
        .map(|s| tab(format!("cov_other_{}.sql", verb(s.label()))))
        .collect();
    f.submenu(&schema, scripts_at, &scripts);

    let w = weak.clone();
    f.menu(
        move || {
            boxed(object_menu::schema_menu(
                w.clone(),
                "information_schema".into(),
            ))
        },
        &[copy("information_schema")],
    );

    // The group menus of the server tree.
    let w = weak.clone();
    f.menu(
        move || boxed(object_menu::roles_group_menu(w.clone())),
        &[dialog(DialogKind::CreateRole), "none".into()],
    );
    let w = weak.clone();
    f.menu(
        move || boxed(object_menu::extensions_group_menu(w.clone())),
        &[dialog(DialogKind::CreateExtension), "none".into()],
    );
    let w = weak.clone();
    f.menu(
        move || boxed(object_menu::databases_group_menu(w.clone())),
        &[dialog(DialogKind::CreateDatabase), "none".into()],
    );
    let w = weak.clone();
    f.menu(
        move || boxed(object_menu::types_group_menu(w.clone())),
        &[
            tab(format!("new_{}.sql", TypeKind::Enum.label())),
            dialog(DialogKind::CreateDomain),
            tab(format!("new_{}.sql", TypeKind::Composite.label())),
            tab(format!("new_{}.sql", TypeKind::Range.label())),
            "none".into(),
        ],
    );
    for group in [
        ServerGroup::Tablespaces,
        ServerGroup::Publications,
        ServerGroup::Subscriptions,
        ServerGroup::ForeignData,
        ServerGroup::EventTriggers,
        ServerGroup::SchemaObjects,
    ] {
        let mut expected: Vec<String> = group
            .object_kinds()
            .iter()
            .map(|kind| match kind {
                ServerObjectKind::ForeignServer => dialog(DialogKind::CreateServer),
                ServerObjectKind::UserMapping => dialog(DialogKind::CreateUserMapping),
                ServerObjectKind::EventTrigger => dialog(DialogKind::CreateEventTrigger),
                k => tab(format!("new_{}.sql", k.label().replace(' ', "_"))),
            })
            .collect();
        expected.push("none".into());
        let w = weak.clone();
        f.menu(
            move || boxed(object_menu::server_objects_group_menu(w.clone(), group)),
            &expected,
        );
    }

    // The connection on screen.
    let w = weak.clone();
    let conn = move || {
        boxed(object_menu::connection_menu(
            w.clone(),
            "local".into(),
            true,
        ))
    };
    let top = [
        tab("query_2.sql"),
        "none".into(),
        "rail:Dashboard".into(),
        "rail:Dashboard".into(),
        dialog(DialogKind::CreateSchema),
        dialog(DialogKind::CreateRole),
        "none".into(),
        copy("local"),
    ];
    for (i, want) in top.iter().enumerate() {
        f.expect(conn(), &[i], want);
    }
    f.app.update(&mut f.cx, |app, _| {
        app.ws.dba.tab = super::super::dba_view::DbaTab::Backup
    });
    f.reset();
    f.press(conn(), &[3]);
    f.app.read_with(&f.cx, |app, _| {
        assert_eq!(app.ws.dba.tab, super::super::dba_view::DbaTab::Health);
    });
    f.press(conn(), &[2]);
    f.app.read_with(&f.cx, |app, _| {
        assert_eq!(app.ws.dba.tab, super::super::dba_view::DbaTab::Dashboard);
    });
    let database: Vec<String> = DatabaseScript::ALL
        .into_iter()
        .map(|s| tab(s.tab_title()))
        .collect();
    f.submenu(&conn, 6, &database);

    // A connection that is not on screen only offers to connect, and the one
    // on screen ends with Disconnect.
    f.reset();
    f.press(conn(), &[8]);
    f.app.read_with(&f.cx, |app, _| {
        assert!(app.live().is_none(), "Disconnect closes the connection");
    });
    f.press(
        boxed(object_menu::connection_menu(weak, "local".into(), false)),
        &[0],
    );
    let app = f.app.clone();
    wait_until(&mut f.cx, &app, "reconnect", |app, _| app.live().is_some());
}

#[gpui_kit::test]
fn role_extension_type_and_database_menus(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let mut f = fixture(cx, &url, "zz_cov_tree_server");
    let weak = f.weak();

    // Roles: reports, changes, copy, drop.
    let mut expected: Vec<String> = RoleScript::ALL
        .into_iter()
        .filter(|s| s.is_report())
        .chain(
            RoleScript::ALL
                .into_iter()
                .filter(|s| !s.is_report() && !s.destructive()),
        )
        .map(|s| tab(format!("cov_role_{}.sql", verb(s.label()))))
        .collect();
    expected.push(copy("cov_role"));
    expected.push(tab(format!(
        "cov_role_{}.sql",
        verb(RoleScript::Drop.label())
    )));
    let w = weak.clone();
    f.menu(
        move || boxed(object_menu::role_menu(w.clone(), "cov_role".into())),
        &expected,
    );

    // Extensions, installed and not.
    for installed in [true, false] {
        let mut expected = if installed {
            vec![
                dialog(DialogKind::UpdateExtension),
                dialog(DialogKind::DropExtension),
                tab("extension_plpgsql_dependencies.sql"),
            ]
        } else {
            vec![dialog(DialogKind::CreateExtension)]
        };
        expected.extend(
            ExtensionScript::ALL
                .into_iter()
                .filter(|s| s.applies(installed))
                .map(|s| tab(format!("plpgsql_{}.sql", verb(s.label())))),
        );
        let w = weak.clone();
        f.menu(
            move || {
                boxed(object_menu::extension_menu(
                    w.clone(),
                    "plpgsql".into(),
                    installed,
                ))
            },
            &expected,
        );
    }

    // Types, one of each kind, from the server.
    f.app.update(&mut f.cx, |app, cx| {
        app.toggle_server_group(ServerGroup::Types, cx)
    });
    let app = f.app.clone();
    wait_until(&mut f.cx, &app, "types", |app, _| {
        matches!(app.ws.server_tree.types, Some(Ok(_)))
    });
    let types = app.read_with(&f.cx, |app, _| {
        app.ws.server_tree.types.clone().unwrap().unwrap()
    });
    for name in ["cov_mood", "cov_pos", "cov_pair", "cov_range"] {
        let info = types.iter().find(|t| t.name == name).unwrap().clone();
        let mut expected = vec![tab(format!("public_{name}_dependencies.sql"))];
        if info.kind == TypeKind::Domain {
            expected.push(dialog(DialogKind::AlterDomain));
        }
        let mut copied = false;
        for s in TypeScript::ALL.into_iter().filter(|s| s.applies(info.kind)) {
            if s.destructive() && !copied {
                expected.push(copy(format!("public.{name}")));
                copied = true;
            }
            expected.push(tab(format!("{name}_{}.sql", verb(s.label()))));
        }
        let w = weak.clone();
        f.menu(
            move || boxed(object_menu::type_menu(w.clone(), info.clone())),
            &expected,
        );
    }

    // Databases: one that is not current, and the current one.
    let infos = app.read_with(&f.cx, |app, _| {
        app.ws.server_tree.databases.clone().unwrap().unwrap()
    });
    let other = infos.iter().find(|d| d.name == "postgres").unwrap().clone();
    let current = infos.iter().find(|d| d.name == f.database).unwrap().clone();
    for (info, is_current) in [(other.clone(), false), (current, true)] {
        let name = info.name.clone();
        let script = |s: ServerDatabaseScript| tab(format!("{name}_{}.sql", verb(s.label())));
        // The first entries switch databases or open tools; checked below.
        let skip = if is_current { 3 } else { 4 };
        let mut expected = vec![dialog(DialogKind::AlterDatabase)];
        expected.extend(
            ServerDatabaseScript::ALL
                .into_iter()
                .filter(|s| s.is_report())
                .map(script),
        );
        expected.extend(
            ServerDatabaseScript::ALL
                .into_iter()
                .filter(|s| !s.is_report() && !s.destructive() && s.applies(true))
                .map(script),
        );
        expected.push(copy(&name));
        expected.extend(
            ServerDatabaseScript::ALL
                .into_iter()
                .filter(|s| s.destructive())
                .map(script),
        );
        let w = weak.clone();
        let i = info.clone();
        let build = move || {
            boxed(object_menu::server_database_menu(
                w.clone(),
                i.clone(),
                is_current,
            ))
        };
        for (k, want) in expected.iter().enumerate() {
            f.expect(build(), &[skip + k], want);
        }
    }
    // A template that takes no connections only offers to alter and report.
    let closed = infos
        .iter()
        .find(|d| d.name == "template0")
        .unwrap()
        .clone();
    f.expect(
        boxed(object_menu::server_database_menu(
            weak.clone(),
            closed,
            false,
        )),
        &[0],
        &dialog(DialogKind::AlterDatabase),
    );

    // Tools of another database, then switching to it.
    let menu = |w: &gpui_kit::WeakEntity<NexqlDesktopApp>| {
        boxed(object_menu::server_database_menu(
            w.clone(),
            other.clone(),
            false,
        ))
    };
    for tool in [2, 1, 0] {
        f.reset();
        f.press(menu(&weak), &[tool]);
        wait_until(&mut f.cx, &app, "database tool", |app, _| {
            app.ws.database_override.is_none() || app.live().is_some()
        });
    }
}

fn blank_setting() -> Setting {
    Setting {
        name: String::new(),
        value: String::new(),
        unit: String::new(),
        category: String::new(),
        description: String::new(),
        context: String::new(),
        vartype: "string".into(),
        source: "default".into(),
        boot_value: String::new(),
        reset_value: String::new(),
        pending_restart: false,
        enum_values: Vec::new(),
        min: String::new(),
        max: String::new(),
    }
}

#[gpui_kit::test]
fn setting_and_server_object_menus(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let mut f = fixture(cx, &url, "zz_cov_tree_objects");
    let weak = f.weak();
    let app = f.app.clone();

    f.app.update(&mut f.cx, |app, cx| {
        app.open_dba_tab(super::super::dba_view::DbaTab::Config, cx)
    });
    wait_until(&mut f.cx, &app, "settings", |app, _| {
        !app.ws.dba.config.data.settings.is_empty()
    });
    for (name, context) in [("work_mem", "user"), ("shared_buffers", "postmaster")] {
        let setting = Setting {
            name: name.into(),
            value: "4MB".into(),
            context: context.into(),
            ..blank_setting()
        };
        let scripts = crate::server_config::ConfigScript::ALL
            .into_iter()
            .filter(|which| which.applies_to(&setting))
            .count();
        let w = weak.clone();
        let build = move || boxed(object_menu::setting_menu(w.clone(), setting.clone()));
        for i in 0..scripts {
            f.reset();
            f.press(build(), &[i]);
            let app = f.app.clone();
            wait_until(&mut f.cx, &app, "setting script", |app, _| {
                app.tabs.len() > 1 || app.ddl_dialog.is_some() || !app.messages.is_empty()
            });
        }
        f.expect(build(), &[scripts], &copy(name));
        f.expect(build(), &[scripts + 1], &copy("4MB"));
        f.reset();
        f.press(build(), &[scripts + 2]);
    }

    for group in [
        ServerGroup::Tablespaces,
        ServerGroup::Publications,
        ServerGroup::Subscriptions,
        ServerGroup::ForeignData,
        ServerGroup::EventTriggers,
        ServerGroup::SchemaObjects,
    ] {
        f.app
            .update(&mut f.cx, |app, cx| app.toggle_server_group(group, cx));
    }
    wait_until(&mut f.cx, &app, "server objects", |app, _| {
        app.ws.server_tree.objects.len() == 11
    });
    let objects: Vec<catalog::ServerObject> = app.read_with(&f.cx, |app, _| {
        app.ws
            .server_tree
            .objects
            .values()
            .filter_map(|r| r.as_ref().ok())
            .filter_map(|list| {
                list.iter()
                    .find(|o| o.name.starts_with("cov_") || o.name == "===")
                    .or_else(|| list.first())
            })
            .cloned()
            .collect()
    });
    assert!(objects.len() >= 9, "{}", objects.len());
    for object in objects {
        use crate::server_objects::ServerObjectScript;
        let mut expected = Vec::new();
        if object.kind == ServerObjectKind::ForeignServer {
            expected.extend([
                dialog(DialogKind::CreateUserMapping),
                dialog(DialogKind::CreateForeignTable),
            ]);
        }
        let mut separated = false;
        for s in ServerObjectScript::ALL
            .into_iter()
            .filter(|s| s.applies(&object))
        {
            if s.destructive() && !separated {
                expected.push(copy(crate::ddl::ident(&object.name)));
                separated = true;
            }
            // Some scripts refuse the object and say why instead.
            expected.push(
                match crate::server_objects::server_object_script(s, &object) {
                    Ok(_) => tab(format!("{}_{}.sql", object.name, verb(s.label()))),
                    Err(_) => "none".into(),
                },
            );
        }
        if !separated {
            expected.push(copy(crate::ddl::ident(&object.name)));
        }
        let w = weak.clone();
        f.menu(
            move || boxed(object_menu::server_object_menu(w.clone(), object.clone())),
            &expected,
        );
    }
}

#[gpui_kit::test]
fn tab_history_session_and_cell_menus(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let mut f = fixture(cx, &url, "zz_cov_tree_misc");
    let weak = f.weak();
    let app = f.app.clone();

    let w = weak.clone();
    let history = move || boxed(object_menu::history_menu(w.clone(), "SELECT 7".into()));
    f.expect(history(), &[0], &tab("query_2.sql"));
    app.read_with(&f.cx, |app, _| {
        assert_eq!(app.tabs.last().unwrap().sql, "SELECT 7");
    });
    f.expect(history(), &[3], &copy("SELECT 7"));
    f.reset();
    f.press(history(), &[1]);
    wait_until(&mut f.cx, &app, "history run", |app, _| {
        app.ws.running.is_none()
    });
    assert_eq!(cell(&f.cx, &app, 0, 0).as_deref(), Some("7"));
    f.reset();
    f.press(history(), &[2]);
    wait_until(&mut f.cx, &app, "history explain", |app, _| {
        app.ws.running.is_none() && app.ws.explain_text.contains("Result")
    });

    // The session menu of a process that is not there.
    for blocked in [true, false] {
        let w = weak.clone();
        let build = move || boxed(object_menu::session_menu(w.clone(), 424242, blocked));
        let n = if blocked { 6 } else { 5 };
        f.expect(build(), &[2], &copy(424242));
        // The selection wraps after the last entry.
        f.reset();
        f.press(build(), &[n + 2]);
        assert_eq!(f.effect(), copy(424242));
        for i in 0..n {
            f.reset();
            f.press(build(), &[i]);
        }
    }

    // Editor tab menu: which entries depend on the tab's place.
    f.reset();
    app.update_in(&mut f.cx, |app, window, cx| {
        for i in 0..3 {
            app.open_tab(Some(format!("t{i}.sql")), format!("SELECT {i}"), window, cx);
        }
    });
    let count = app.read_with(&f.cx, |app, _| app.tabs.len());
    let w = weak.clone();
    let tabs = |index: usize, count: usize| boxed(object_menu::tab_menu(w.clone(), index, count));
    // Run, Explain, Duplicate, Copy SQL, Close, Close others, Close right,
    // Close all.
    f.press(tabs(1, count), &[3]);
    app.read_with(&f.cx, |_, cx| {
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("SELECT 0")
        );
    });
    f.press(tabs(1, count), &[2]);
    app.read_with(&f.cx, |app, _| assert_eq!(app.tabs.len(), count + 1));
    f.press(tabs(1, count + 1), &[4]);
    app.read_with(&f.cx, |app, _| assert_eq!(app.tabs.len(), count));
    f.press(tabs(1, count), &[0]);
    wait_until(&mut f.cx, &app, "tab run", |app, _| {
        app.ws.running.is_none()
    });
    f.press(tabs(1, count), &[1]);
    wait_until(&mut f.cx, &app, "tab explain", |app, _| {
        app.ws.running.is_none()
    });
    f.press(tabs(1, count), &[6]);
    app.read_with(&f.cx, |app, _| assert_eq!(app.tabs.len(), 2));
    // The first of two tabs: Close others is entry 5.
    f.press(tabs(0, 2), &[5]);
    app.read_with(&f.cx, |app, _| {
        assert_eq!(app.tabs.len(), 1, "close others")
    });
    // A lone tab has neither "others" nor "right": entry 5 is Close all.
    f.press(tabs(0, 1), &[5]);
    app.read_with(&f.cx, |app, _| {
        assert_eq!(app.tabs.len(), 1, "close all leaves a fresh tab");
        assert!(app.tabs[0].sql.is_empty());
    });

    // Cells of an editable result with a key in both directions. The notebook
    // page shows the notebook's results, not the tab's.
    f.home = RailSection::Sql;
    f.reset();
    run_and_wait(&mut f.cx, &app, "SELECT * FROM cov_items ORDER BY id");
    wait_until(&mut f.cx, &app, "edit target", |app, cx| {
        app.ws.pane.edit_target.is_some() && !app.ws.cell_links(0, 2, cx).is_empty()
    });
    let at = |row: usize, col: usize| {
        let w = weak.clone();
        boxed(move |menu, window, cx| object_menu::cell_menu(&w, row, col, menu, window, cx))
    };
    for (row, col) in [(0, 0), (0, 2)] {
        f.reset();
        f.press(at(row, col), &[0]);
        assert!(f.effect().starts_with("copy:"), "{}", f.effect());
    }
    // A NULL cell copies as nothing.
    f.expect(at(1, 2), &[0], "none");
    f.expect(at(0, 1), &[0], &copy("alpha"));
    f.expect(at(0, 1), &[1], &copy("1\talpha\t1\t2"));
    f.reset();
    f.press(at(0, 1), &[2]);
    assert!(f.effect().contains("\"alpha\""), "{}", f.effect());
    f.reset();
    f.press(at(0, 1), &[3]);
    assert!(f.effect().starts_with("copy:INSERT INTO"), "{}", f.effect());
    f.expect(at(0, 1), &[4], &copy("name"));
    for (row, col) in [(0, 1), (0, 2)] {
        for i in 5..15 {
            f.reset();
            f.press(at(row, col), &[i]);
        }
        app.update(&mut f.cx, |app, cx| app.discard_staging(cx));
    }

    // A referencing submenu appears on the key of the parent.
    run_and_wait(&mut f.cx, &app, "SELECT * FROM cov_parent");
    wait_until(&mut f.cx, &app, "parent links", |app, cx| {
        !app.ws.cell_links(0, 0, cx).is_empty()
    });
    for i in 0..10 {
        f.reset();
        f.press(at(0, 0), &[i, 0]);
        wait_until(&mut f.cx, &app, "followed", |app, _| {
            app.ws.running.is_none()
        });
    }

    // A new row: its cells can be left to the default, and it is removed.
    f.reset();
    run_and_wait(&mut f.cx, &app, "SELECT * FROM cov_items ORDER BY id");
    wait_until(&mut f.cx, &app, "edit target", |app, _| {
        app.ws.pane.edit_target.is_some()
    });
    app.update(&mut f.cx, |app, cx| app.add_new_row(cx));
    for i in 0..14 {
        f.reset();
        f.press(at(2, 1), &[i]);
    }
    app.update(&mut f.cx, |app, cx| app.discard_staging(cx));

    // Gone entity: the menu is left as it was.
    let gone = gpui_kit::WeakEntity::<NexqlDesktopApp>::new_invalid();
    f.press(
        boxed(move |menu, window, cx| {
            let menu = object_menu::cell_menu(&gone, 0, 0, menu, window, cx);
            assert!(menu.is_empty());
            menu.item(gpui_kit::component::menu::PopupMenuItem::new("x"))
        }),
        &[0],
    );
}

#[gpui_kit::test]
fn menu_commands_that_need_state_say_why(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let object = DbObject {
        oid: 1,
        schema: "public".into(),
        name: "gone".into(),
        kind: ObjectKind::Table,
        arguments: None,
        row_estimate: None,
        from_extension: false,
    };
    app.update_in(&mut cx, |app, window, cx| {
        app.run_menu_command(MenuCommand::Definition(object.clone()), window, cx);
        assert!(app.messages.iter().any(|m| m.contains("Connect to read")));
        app.run_menu_command(MenuCommand::RefreshParts(1), window, cx);
        app.run_menu_command(MenuCommand::RefreshServer(ServerGroup::Roles), window, cx);
        assert!(app.ws.server_tree.roles.is_none());

        // Scripts for an offline object are written from what is known.
        app.run_menu_command(
            MenuCommand::Script(object.clone(), Script::Delete),
            window,
            cx,
        );
        assert!(app.tabs.last().unwrap().sql.contains("DELETE FROM"));

        // In a background tab, a script waits without taking the screen.
        app.background = true;
        let shown = app.active_tab;
        app.run_menu_command(MenuCommand::Database(DatabaseScript::ALL[0]), window, cx);
        app.background = false;
        assert_eq!(app.active_tab, shown);
        assert!(app.messages.last().unwrap().contains("ready in a new tab"));
    });
}

fn click_at(cx: &mut VisualTestContext, x: f32, y: f32, button: gpui_kit::MouseButton) {
    let at = gpui_kit::point(gpui_kit::px(x), gpui_kit::px(y));
    cx.simulate_mouse_down(at, button, gpui_kit::Modifiers::none());
    cx.simulate_mouse_up(at, button, gpui_kit::Modifiers::none());
}

fn tall(cx: &mut VisualTestContext) {
    cx.simulate_resize(gpui_kit::size(gpui_kit::px(1400.), gpui_kit::px(5000.)));
    draw(cx);
}

#[gpui_kit::test]
fn the_tree_draws_every_kind_of_row_and_answers_clicks(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let mut f = fixture(cx, &url, "zz_cov_tree_ui");
    let app = f.app.clone();
    let db = f.database.clone();
    tall(&mut f.cx);
    app.update(&mut f.cx, |app, cx| {
        app.unfold_database(&app.ws.key());
        for group in [
            ServerGroup::Roles,
            ServerGroup::Extensions,
            ServerGroup::Available,
            ServerGroup::Types,
            ServerGroup::Tablespaces,
            ServerGroup::Publications,
            ServerGroup::Subscriptions,
            ServerGroup::ForeignData,
            ServerGroup::EventTriggers,
            ServerGroup::SchemaObjects,
        ] {
            app.toggle_server_group(group, cx);
        }
        app.toggle_system_schemas(cx);
        for schema in ["public", "cov_other", "cov_empty"] {
            app.ws.expanded_schemas.insert(schema.into());
        }
        for (group, ..) in super::super::explorer::OBJECT_GROUPS {
            app.ws
                .table_tree
                .open_groups
                .insert(("public".into(), group));
        }
        cx.notify();
    });
    // Before the server answers the groups say they are reading.
    draw(&mut f.cx);
    wait_until(&mut f.cx, &app, "groups", |app, _| {
        let t = &app.ws.server_tree;
        matches!(t.roles, Some(Ok(_)))
            && matches!(t.extensions, Some(Ok(_)))
            && matches!(t.types, Some(Ok(_)))
            && matches!(t.system_objects, Some(Ok(_)))
            && t.objects.len() == 11
    });
    for name in ["cov_items", "cov_part", "cov_locked", "cov_view", "cov_mat"] {
        let o = f.object(name);
        app.update(&mut f.cx, |app, cx| app.toggle_table(&o, cx));
    }
    wait_until(&mut f.cx, &app, "parts", |app, _| {
        app.ws.table_tree.parts.len() == 5
    });
    // Every group of every opened table.
    app.update(&mut f.cx, |app, cx| {
        let oids: Vec<u32> = app.ws.table_tree.open.iter().copied().collect();
        for oid in oids {
            for kind in [
                ChildKind::Index,
                ChildKind::Constraint,
                ChildKind::Trigger,
                ChildKind::Policy,
                ChildKind::Partition,
            ] {
                assert!(!app.ws.table_tree.group_open(oid, kind));
                app.ws.table_tree.toggled.insert((oid, kind));
                assert!(app.ws.table_tree.group_open(oid, kind));
            }
            assert!(app.ws.table_tree.group_open(oid, ChildKind::Column));
        }
        cx.notify();
    });
    draw(&mut f.cx);

    // A part picked from the chat is marked, and by the bot highlighted.
    let items = f.object("cov_items");
    for part in [
        Some(super::super::chat_links::Part {
            kind: ChildKind::Column,
            name: "name".into(),
        }),
        None,
    ] {
        app.update(&mut f.cx, |app, cx| {
            app.ws.focus = Some(super::super::reveal::Focus {
                oid: items.oid,
                part,
                by_bot: true,
            });
            cx.notify();
        });
        draw(&mut f.cx);
    }

    // A failed read of parts shows why, and is read again.
    let part = f.object("cov_part").oid;
    app.update(&mut f.cx, |app, cx| {
        app.ws.table_tree.parts.insert(part, Err("no parts".into()));
        cx.notify();
    });
    draw(&mut f.cx);
    app.update(&mut f.cx, |app, _| app.load_table_parts(part));
    wait_until(&mut f.cx, &app, "retried parts", |app, _| {
        matches!(app.ws.table_tree.parts.get(&part), Some(Ok(_)))
    });

    // A click opens a table, a second click closes it, a double click
    // previews it, and a routine shows its details.
    let view2 = f.object("cov_view2");
    let add = f.object("cov_add");
    app.update_in(&mut f.cx, |app, window, cx| {
        app.click_object(&view2, 1, window, cx);
        assert!(app.ws.table_tree.open.contains(&view2.oid));
        app.click_object(&view2, 1, window, cx);
        assert!(!app.ws.table_tree.open.contains(&view2.oid));
        let tabs = app.tabs.len();
        app.click_object(&view2, 2, window, cx);
        assert!(app.ws.table_tree.open.contains(&view2.oid));
        assert_eq!(app.tabs.len(), tabs + 1);
        assert!(app.tabs.last().unwrap().sql.contains("LIMIT 100"));
        app.click_object(&add, 1, window, cx);
        assert_eq!(app.ws.selected_object.as_ref().unwrap().oid, add.oid);
    });
    wait_until(&mut f.cx, &app, "preview", |app, _| {
        app.ws.running.is_none()
    });

    // The filter narrows the tree, and says so when nothing matches.
    for filter in ["cov_", "nothing_at_all", ""] {
        app.update(&mut f.cx, |app, cx| {
            app.table_filter = filter.into();
            cx.notify();
        });
        draw(&mut f.cx);
    }

    // A click on the schema header folds it.
    let selector: &'static str = Box::leak(format!("schema-{db}-cov_other").into_boxed_str());
    let row =
        f.cx.debug_bounds(selector)
            .expect("the schema row is drawn");
    f.cx.simulate_click(row.center(), gpui_kit::Modifiers::none());
    app.read_with(&f.cx, |a, _| {
        assert!(!a.ws.expanded_schemas.contains("cov_other"))
    });
    draw(&mut f.cx);

    // Right-click and then left-click every row of the sidebar.
    let mut y = 40.;
    while y < 2400. {
        click_at(&mut f.cx, 90., y, gpui_kit::MouseButton::Right);
        draw(&mut f.cx);
        f.cx.simulate_keystrokes("escape");
        draw(&mut f.cx);
        y += 24.;
    }
    for x in [24., 90.] {
        let mut y = 40.;
        while y < 2400. {
            click_at(&mut f.cx, x, y, gpui_kit::MouseButton::Left);
            f.cx.run_until_parked();
            app.update(&mut f.cx, |app, cx| app.close_ddl_dialog(cx));
            draw(&mut f.cx);
            y += 24.;
        }
    }
    wait_until(&mut f.cx, &app, "idle after clicking", |app, _| {
        app.ws.running.is_none()
    });
}

#[gpui_kit::test]
fn connections_folders_tags_saved_queries_and_notices(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = "default_profile = \"a\"\n\n\
        [profiles.a]\nurl = \"postgres://u@127.0.0.1:1/db\"\nfolder = \"prod/eu\"\ntags = [\"prod\", \"eu\", \"billing\"]\n\n\
        [profiles.b]\nurl = \"postgres://u@127.0.0.1:1/db\"\nfolder = \"prod\"\ntags = [\"dev\"]\n\n\
        [profiles.c]\nurl = \"postgres://u@127.0.0.1:1/db\"\n";
    let (app, mut cx) = open_app(cx, dir.path(), config, true, store());
    tall(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.open_tab(
            Some("saved.sql".into()),
            "SELECT 'saved'".into(),
            window,
            cx,
        );
        app.save_active_query(cx);
    });
    app.read_with(&cx, |app, _| assert_eq!(app.saved_queries.len(), 1));
    draw(&mut cx);
    // A tag filter narrows the connections; an unknown tag says so.
    for (filter, shown) in [("tag:prod", true), ("tag:pro*", true), ("tag:no", false)] {
        app.update(&mut cx, |app, cx| {
            app.table_filter = filter.into();
            cx.notify();
        });
        draw(&mut cx);
        assert_eq!(cx.debug_bounds("conn-a").is_some(), shown, "{filter}");
        assert!(cx.debug_bounds("conn-c").is_none(), "{filter}");
    }
    app.update(&mut cx, |app, cx| {
        app.table_filter.clear();
        cx.notify();
    });
    draw(&mut cx);

    // Folding a folder hides what is in it.
    let folder = cx.debug_bounds("conn-folder-prod").expect("the folder");
    cx.simulate_click(folder.center(), gpui_kit::Modifiers::none());
    draw(&mut cx);
    assert!(cx.debug_bounds("conn-b").is_none());
    let folder = cx.debug_bounds("conn-folder-prod").expect("the folder");
    cx.simulate_click(folder.center(), gpui_kit::Modifiers::none());
    draw(&mut cx);
    assert!(cx.debug_bounds("conn-b").is_some());

    app.update(&mut cx, |app, cx| {
        app.toggle_section("sec-saved", cx);
        assert!(!app.section_open("sec-saved"));
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| app.toggle_section("sec-saved", cx));
    draw(&mut cx);

    // Every way a connection can be stuck shows its notice.
    wait_until(&mut cx, &app, "the failed connect", |app, _| {
        !matches!(app.ws.conn, ConnState::Connecting)
    });
    for (conn, wrong) in [
        (ConnState::Disconnected("server went away".into()), true),
        (ConnState::Failed("nope".into()), false),
    ] {
        app.update(&mut cx, |app, cx| {
            app.ws.conn = conn;
            app.ws.host_key_prompt = Some(super::super::connect::HostKeyPrompt {
                host: "bastion".into(),
                port: 22,
                fingerprint: "SHA256:abc".into(),
            });
            app.ws.passphrase_prompt = Some(super::super::connect::PassphrasePrompt {
                profile: "a".into(),
                key_path: "/tmp/key".into(),
                wrong,
            });
            cx.notify();
        });
        draw(&mut cx);
    }

    // Right and left click down the sidebar: rows, their hover buttons and
    // the notices' buttons.
    let mut y = 40.;
    while y < 700. {
        click_at(&mut cx, 90., y, gpui_kit::MouseButton::Right);
        draw(&mut cx);
        cx.simulate_keystrokes("escape");
        draw(&mut cx);
        y += 20.;
    }
    for x in [20., 60., 150., 200., 230.] {
        let mut y = 40.;
        while y < 700. {
            click_at(&mut cx, x, y, gpui_kit::MouseButton::Left);
            cx.run_until_parked();
            app.update(&mut cx, |app, cx| app.close_ddl_dialog(cx));
            draw(&mut cx);
            y += 14.;
        }
    }
}

#[gpui_kit::test]
fn object_tab_actions_parts_and_dependencies(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let mut f = fixture(cx, &url, "zz_cov_tree_view");
    let app = f.app.clone();
    tall(&mut f.cx);

    // Every kind of relation shows its card; the actions fit the kind.
    for name in [
        "cov_items",
        "cov_view",
        "cov_mat",
        "cov_seq",
        "cov_add",
        "cov_foreign",
        "cov_part",
    ] {
        let o = f.object(name);
        app.update_in(&mut f.cx, |app, window, cx| {
            app.select_object(o.clone(), window, cx)
        });
        draw(&mut f.cx);
        wait_until(&mut f.cx, &app, name, |app, _| {
            app.ws.object_detail.is_some()
        });
        draw(&mut f.cx);
        app.read_with(&f.cx, |app, _| {
            let d = app.ws.object_detail.as_ref().unwrap();
            assert_eq!(d.error, None, "{name}");
        });
        for key in ["p", "f", "d", "e", "i", "a", "n"] {
            app.update_in(&mut f.cx, |app, window, cx| {
                let action = ObjectAction::from_key(key, o.kind).expect("a key");
                let has = app
                    .ws
                    .object_detail
                    .as_ref()
                    .is_some_and(|d| d.definition.is_some());
                let applies = action.applies(o.kind, has);
                assert_eq!(
                    app.object_action(action, window, cx),
                    applies,
                    "{name} {key}"
                );
                app.close_ddl_dialog(cx);
                app.show_result_tab(ResultTab::Object);
            });
            wait_until(&mut f.cx, &app, "idle", |app, _| app.ws.running.is_none());
        }
        assert_eq!(ObjectAction::from_key("z", o.kind), None);
    }

    // Keys on the focused panel; modified keys are left alone.
    let items = f.object("cov_items");
    app.update_in(&mut f.cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.select_object(items.clone(), window, cx);
        app.ai_drawer_open = false;
    });
    wait_until(&mut f.cx, &app, "items", |app, _| {
        app.ws.object_detail.is_some()
    });
    draw(&mut f.cx);
    app.update_in(&mut f.cx, |app, window, cx| {
        app.object_focus.focus(window, cx);
    });
    draw(&mut f.cx);
    f.cx.simulate_keystrokes("shift-f");
    app.read_with(&f.cx, |app, _| assert!(app.ddl_dialog.is_none()));
    f.cx.simulate_keystrokes("f");
    app.read_with(&f.cx, |app, _| {
        assert_eq!(
            app.ddl_dialog.as_ref().map(|d| d.kind()),
            Some(DialogKind::FilterRows)
        );
    });
    app.update(&mut f.cx, |app, cx| app.close_ddl_dialog(cx));

    // Parts picked in the tree get their own card.
    for (kind, name) in [
        (ChildKind::Column, "id"),
        (ChildKind::Column, "name"),
        (ChildKind::Index, "cov_items_name_idx"),
        (ChildKind::Constraint, "cov_items_qty_check"),
        (ChildKind::Trigger, "cov_items_trg"),
        (ChildKind::Policy, "cov_pol"),
        (ChildKind::Partition, "nope"),
    ] {
        app.update(&mut f.cx, |app, cx| {
            app.show_result_tab(ResultTab::Object);
            app.ws.focus = Some(super::super::reveal::Focus {
                oid: items.oid,
                part: Some(super::super::chat_links::Part {
                    kind,
                    name: name.into(),
                }),
                by_bot: kind == ChildKind::Index,
            });
            cx.notify();
        });
        draw(&mut f.cx);
    }

    // Dependencies: direct, then transitive, then following rows and crumbs.
    app.update_in(&mut f.cx, |app, window, cx| {
        app.select_object(items.clone(), window, cx)
    });
    wait_until(&mut f.cx, &app, "deps", |app, _| {
        app.ws
            .object_detail
            .as_ref()
            .is_some_and(|d| !d.dependencies.is_empty())
    });
    draw(&mut f.cx);
    app.update(&mut f.cx, |app, cx| app.toggle_transitive_dependencies(cx));
    draw(&mut f.cx);
    wait_until(&mut f.cx, &app, "transitive", |app, _| {
        app.ws
            .object_detail
            .as_ref()
            .is_some_and(|d| d.transitive && !d.dependencies_loading)
    });
    draw(&mut f.cx);
    let view2 = f.object("cov_view2");
    let row = app.read_with(&f.cx, |app, _| {
        app.ws
            .object_detail
            .as_ref()
            .unwrap()
            .dependencies
            .iter()
            .find(|d| d.openable() == Some(view2.oid))
            .cloned()
            .expect("the view of the view uses the table")
    });
    assert!(super::super::object_view::dependency_path_text(&row).is_some());
    app.update_in(&mut f.cx, |app, window, cx| {
        app.open_dependency_row(&row, true, window, cx);
        assert_eq!(app.ws.selected_object.as_ref().unwrap().name, "cov_view2");
        assert!(app.ws.dep_trail.len() >= 2);
    });
    wait_until(&mut f.cx, &app, "view2", |app, _| {
        app.ws.object_detail.is_some()
    });
    draw(&mut f.cx);
    app.update_in(&mut f.cx, |app, window, cx| {
        // The last crumb is where we are.
        let last = app.ws.dep_trail.len() - 1;
        app.click_dep_crumb(last, window, cx);
        assert_eq!(app.ws.selected_object.as_ref().unwrap().name, "cov_view2");
        app.click_dep_crumb(0, window, cx);
        assert_eq!(app.ws.selected_object.as_ref().unwrap().name, "cov_items");
    });
    // A long trail hides its middle behind a gap; an error is shown.
    app.update_in(&mut f.cx, |app, window, cx| {
        for i in 0..12 {
            app.ws.dep_trail.visit(super::super::dep_trail::Crumb::new(
                "public".to_string(),
                format!("n{i}"),
                "table".to_string(),
                None,
            ));
        }
        app.ws.object_detail = Some(super::super::explorer::ObjectDetail {
            transitive: true,
            dependencies_loading: true,
            error: Some("could not read".into()),
            ..Default::default()
        });
        app.show_result_tab(ResultTab::Object);
        // A crumb naming nothing known goes nowhere.
        app.click_dep_crumb(3, window, cx);
        assert_eq!(app.ws.selected_object.as_ref().unwrap().name, "cov_items");
        cx.notify();
    });
    draw(&mut f.cx);
    // Nothing selected.
    app.update_in(&mut f.cx, |app, window, cx| {
        app.ws.selected_object = None;
        app.ws.named_focus = None;
        app.toggle_transitive_dependencies(cx);
        assert!(!app.object_action(ObjectAction::Preview, window, cx));
    });
    draw(&mut f.cx);
}

#[gpui_kit::test]
fn named_things_open_their_group_and_card(cx: &mut TestAppContext) {
    let Some(url) = pg_url() else { return };
    let mut f = fixture(cx, &url, "zz_cov_tree_named");
    let app = f.app.clone();
    tall(&mut f.cx);

    let role = app.read_with(&f.cx, |app, _| {
        app.ws.server_tree.databases.clone().unwrap().unwrap()[0]
            .owner
            .clone()
    });
    let named = |kind: NamedKind, schema: &str, name: &str| CatalogName {
        kind,
        schema: schema.into(),
        name: name.into(),
    };
    let server = NamedKind::Server;
    let things = vec![
        named(NamedKind::Schema, "", "cov_other"),
        named(NamedKind::Schema, "", "cov_empty"),
        named(NamedKind::Schema, "", "pg_catalog"),
        named(NamedKind::Database, "", &f.database),
        named(NamedKind::Type, "public", "cov_mood"),
        named(NamedKind::Type, "cov_other", "cov_flag"),
        named(NamedKind::Extension, "", "postgres_fdw"),
        named(NamedKind::Extension, "", "hstore"),
        named(NamedKind::Role, "", &role),
        named(server(ServerObjectKind::Publication), "", "cov_pub"),
        named(server(ServerObjectKind::Subscription), "", "cov_sub"),
        named(
            server(ServerObjectKind::ForeignDataWrapper),
            "",
            "postgres_fdw",
        ),
        named(server(ServerObjectKind::ForeignServer), "", "cov_srv"),
        named(server(ServerObjectKind::Tablespace), "", "pg_default"),
        named(server(ServerObjectKind::EventTrigger), "", "cov_evtrg"),
        named(server(ServerObjectKind::Collation), "public", "cov_coll"),
        named(server(ServerObjectKind::Aggregate), "public", "cov_sum"),
        named(server(ServerObjectKind::Operator), "public", "==="),
        named(
            server(ServerObjectKind::TextSearchConfig),
            "public",
            "cov_ts",
        ),
    ];
    for (i, thing) in things.iter().enumerate() {
        // The second time round its group is open and is read again.
        for by_bot in [false, i % 3 == 0] {
            app.update_in(&mut f.cx, |app, window, cx| {
                app.show_named(thing.clone(), by_bot, window, cx);
                assert!(app.is_named(thing.kind, &thing.schema, &thing.name));
                assert_eq!(app.active_rail, RailSection::Sql);
                assert_eq!(app.active_result_tab, ResultTab::Object);
            });
            wait_until(&mut f.cx, &app, "named group", |app, _| {
                let t = &app.ws.server_tree;
                !app.ws.catalog_loading
                    && match thing.kind {
                        NamedKind::Type => t.types.is_some(),
                        NamedKind::Extension => t.extensions.is_some(),
                        NamedKind::Role => t.roles.is_some(),
                        NamedKind::Server(k) => t.objects.contains_key(&k),
                        _ => true,
                    }
            });
            draw(&mut f.cx);
            assert!(f.cx.debug_bounds("named-card").is_some(), "{thing:?}");
        }
    }
    // A system relation waits for the system objects, then is shown.
    app.update_in(&mut f.cx, |app, window, cx| {
        app.ws.server_tree.system_open = false;
        app.ws.server_tree.system_objects = None;
        app.show_named(
            named(NamedKind::SystemRelation, "pg_catalog", "pg_class"),
            false,
            window,
            cx,
        );
    });
    wait_until(&mut f.cx, &app, "pg_class", |app, _| {
        app.ws
            .selected_object
            .as_ref()
            .is_some_and(|o| o.name == "pg_class")
    });
    draw(&mut f.cx);
    app.update_in(&mut f.cx, |app, window, cx| {
        app.show_named(
            named(NamedKind::SystemRelation, "pg_catalog", "not_there"),
            false,
            window,
            cx,
        );
    });
    wait_until(&mut f.cx, &app, "not listed", |app, _| {
        app.ws.named_focus.is_none()
    });
    app.read_with(&f.cx, |app, _| {
        assert!(app.messages.iter().any(|m| m.contains("is not listed")));
    });

    // A server list that failed shows the error, and is read again.
    app.update(&mut f.cx, |app, cx| {
        app.on_server_list(ServerList::Roles(Err("roles failed".into())));
        app.on_server_list(ServerList::Extensions(Err("ext failed".into())));
        app.on_server_list(ServerList::Types(Ok(Vec::new())));
        app.on_server_list(ServerList::Databases(Err("db failed".into())));
        app.on_server_list(ServerList::Objects(
            ServerObjectKind::Publication,
            Err("pub failed".into()),
        ));
        app.on_server_list(ServerList::SystemObjects(Err("sys failed".into())));
        app.ws.server_tree.system_open = true;
        app.ws.server_tree.databases_open = true;
        app.ws.server_tree.roles_open = true;
        app.ws.server_tree.extensions_open = true;
        app.ws.server_tree.types_open = true;
        app.ws.server_tree.open.insert(ServerGroup::Publications);
        cx.notify();
    });
    draw(&mut f.cx);
    app.update(&mut f.cx, |app, _| {
        app.ws.server_tree.databases_fresh = false;
        app.reload_server_groups()
    });
    wait_until(&mut f.cx, &app, "reloaded", |app, _| {
        matches!(app.ws.server_tree.roles, Some(Ok(_)))
            && matches!(app.ws.server_tree.extensions, Some(Ok(_)))
            && matches!(app.ws.server_tree.databases, Some(Ok(_)))
    });
    app.update(&mut f.cx, |app, cx| {
        app.toggle_server_group(ServerGroup::Databases, cx);
        app.toggle_server_group(ServerGroup::Databases, cx);
        app.ensure_roles_loaded();
    });
    // The tree for another database keeps the server-wide lists only.
    app.read_with(&f.cx, |app, _| {
        let sibling = app.ws.server_tree.sibling();
        assert!(sibling.roles.is_some() && sibling.types.is_none());
        assert!(sibling.extensions.is_none() && sibling.system_objects.is_none());
    });
}
