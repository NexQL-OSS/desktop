//! Renders the real window offscreen (wgpu, no compositor) and writes PNGs,
//! so UI changes can be reviewed without opening a window.
//!
//! ```text
//! NEXQL_SCREENSHOT_DIR=/tmp/shots NEXQL_TEST_PG_URL=postgres://... \
//!     cargo test -p nexql-desktop screenshots -- --ignored --nocapture
//! ```
//! `NEXQL_SCREENSHOT_THEME` names another theme than the default.
//! Without `NEXQL_TEST_PG_URL` the offline screens are captured.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::AllAssets;
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, HeadlessAppContext, WindowHandle, px, size,
};
use nexql_hub::ClientAllowlist;
use nexql_state::{PrivacyMode, StateStore};

use super::dba_view::DbaTab;
use super::result_view::ResultMode;
use super::{AppEnv, NexqlDesktopApp, RailSection, ResultTab};
use crate::settings::Settings;

fn env_for(dir: &Path, config: &str) -> AppEnv {
    let config_dir = dir.join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let config_path = config_dir.join("config.toml");
    if !config.is_empty() {
        std::fs::write(&config_path, config).unwrap();
    }
    AppEnv {
        config_path,
        config_dir,
        data_dir: dir.join("data"),
        runtime: Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap(),
        ),
        state_store: Arc::new(crate::first_run::tips_seen(
            StateStore::open_in_memory(PrivacyMode::HipaaStrict).unwrap(),
        )),
        hub: None,
        hub_note: "MCP is off in screenshots.".into(),
        allowlist: ClientAllowlist::new(),
        settings: Settings {
            onboarding_done: true,
            connect_at_startup: true,
            theme: std::env::var("NEXQL_SCREENSHOT_THEME")
                .unwrap_or_else(|_| crate::settings::DEFAULT_THEME.into()),
            ..Default::default()
        },
        startup_messages: Vec::new(),
        smoke_mode: false,
        startup_at: Instant::now(),
        extensions: Default::default(),
    }
}

struct Shooter {
    cx: HeadlessAppContext,
    window: AnyWindowHandle,
    app: Entity<NexqlDesktopApp>,
    out: PathBuf,
}

impl Shooter {
    fn settle(&mut self) {
        for _ in 0..5 {
            self.cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn update(
        &mut self,
        f: impl FnOnce(
            &mut NexqlDesktopApp,
            &mut gpui_kit::Window,
            &mut gpui_kit::Context<NexqlDesktopApp>,
        ),
    ) {
        let app = self.app.clone();
        self.cx
            .update_window(self.window, |_, window, cx| {
                app.update(cx, |app, cx| {
                    f(app, window, cx);
                    cx.notify();
                })
            })
            .unwrap();
        self.settle();
    }

    /// Presses and releases `button` at `(x, y)` in window pixels.
    fn click_at(&mut self, x: f32, y: f32, button: gpui_kit::MouseButton) {
        let position = gpui_kit::point(gpui_kit::px(x), gpui_kit::px(y));
        self.cx
            .update_window(self.window, |_, window, cx| {
                window.dispatch_event(
                    gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                        button,
                        position,
                        modifiers: Default::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                        button,
                        position,
                        modifiers: Default::default(),
                        click_count: 1,
                    }),
                    cx,
                );
            })
            .unwrap();
        self.settle();
    }

    fn hover_at(&mut self, x: f32, y: f32) {
        let position = gpui_kit::point(gpui_kit::px(x), gpui_kit::px(y));
        self.cx
            .update_window(self.window, |_, window, cx| {
                window.dispatch_event(
                    gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                        position,
                        pressed_button: None,
                        modifiers: Default::default(),
                    }),
                    cx,
                );
            })
            .unwrap();
        self.settle();
    }

    fn read<T>(&mut self, f: impl Fn(&NexqlDesktopApp) -> T) -> T {
        let app = self.app.clone();
        self.cx.update(|cx| f(app.read(cx)))
    }

    fn wait(&mut self, what: &str, ready: impl Fn(&NexqlDesktopApp, &gpui_kit::App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            self.settle();
            let app = self.app.clone();
            if self.cx.update(|cx| ready(app.read(cx), cx)) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
        }
    }

    fn shoot(&mut self, name: &str) {
        self.settle();
        // Paint once to start any entrance transitions, let them finish, then
        // paint the frame that is captured.
        for _ in 0..2 {
            self.cx
                .update_window(self.window, |_, window, cx| window.render_frame(cx))
                .unwrap();
            self.cx
                .advance_clock(Duration::from_millis(crate::kit::TRANSITION_MS * 4));
            self.settle();
        }
        self.cx
            .update_window(self.window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let image = self.cx.capture_screenshot(self.window).unwrap();
        let path = self.out.join(format!("{name}.png"));
        image.save(&path).unwrap();
        println!("wrote {}", path.display());
    }
}

#[test]
#[ignore = "needs a GPU adapter; writes PNGs to NEXQL_SCREENSHOT_DIR"]
fn screenshots() {
    let out = PathBuf::from(
        std::env::var("NEXQL_SCREENSHOT_DIR").unwrap_or_else(|_| "target/screenshots".into()),
    );
    std::fs::create_dir_all(&out).unwrap();
    let pg = std::env::var("NEXQL_TEST_PG_URL").ok();
    let dir = tempfile::tempdir().unwrap();
    let config = pg.as_ref().map_or(String::new(), |url| {
        format!(
            "default_profile = \"demo-shop\"\n\n[profiles.demo-shop]\nurl = \"{url}\"\naccess_mode = \"write\"\n\n[profiles.staging]\nurl = \"{url}\"\naccess_mode = \"read\"\n"
        )
    });
    let env = env_for(dir.path(), &config);

    let mut cx = HeadlessAppContext::with_platform(
        Arc::new(gpui_wgpu::CosmicTextSystem::new("IBM Plex Sans")),
        Arc::new(AllAssets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.allow_parking();
    cx.update(gpui_kit::init);
    let mut app = None;
    let handle: WindowHandle<Root> = cx
        .open_window(size(px(1600.), px(1000.)), |window, cx| {
            let view = cx.new(|cx| NexqlDesktopApp::new(window, cx, env));
            app = Some(view.clone());
            cx.new(|cx| Root::new(view, window, cx))
        })
        .unwrap();
    let mut s = Shooter {
        cx,
        window: handle.into(),
        app: app.unwrap(),
        out,
    };
    s.settle();

    if pg.is_some() {
        s.update(|app, _, _| app.unfold_database(&app.ws.key()));
        s.wait("the catalog", |app, _| {
            app.live().is_some() && !app.ws.schema_index.borrow().objects.is_empty()
        });
        s.update(|app, window, cx| {
            app.ws.expanded_schemas.insert("billing".into());
            let sql = "SELECT c.country,\n       count(*)          AS orders,\n       round(avg(o.total), 2) AS avg_total\nFROM orders o\nJOIN customers c ON c.id = o.customer_id\nGROUP BY c.country\nORDER BY orders DESC;\n";
            app.editor.update(cx, |editor, cx| editor.set_value(sql, window, cx));
            app.run_active_sql(cx);
        });
        s.wait("query results", |app, cx| {
            app.ws.running.is_none() && app.ws.pane.table.read(cx).delegate().total_rows() > 0
        });
    }
    s.shoot("01-editor");

    if pg.is_some() {
        // A second connection opens beside the first, each with its tab.
        s.update(|app, window, cx| {
            app.tabs[app.active_tab].sql = app.editor.read(cx).value().to_string();
            app.connect_profile("staging", window, cx);
        });
        s.wait("the second connection", |app, _| app.live().is_some());
        s.update(|app, window, cx| {
            let sql = "SELECT id, total, status\nFROM orders\nORDER BY id DESC\nLIMIT 20;\n";
            app.editor
                .update(cx, |editor, cx| editor.set_value(sql, window, cx));
            app.tabs[app.active_tab].sql = sql.into();
            app.run_active_sql(cx);
        });
        s.wait("its results", |app, cx| {
            app.ws.running.is_none() && app.ws.pane.table.read(cx).delegate().total_rows() > 0
        });
        s.update(|app, _, _| app.unfold_database(&app.ws.key()));
        s.wait("its schema", |app, _| {
            !app.ws.schema_index.borrow().objects.is_empty()
        });
        s.shoot("01-two-connections");
        // Back to the first, as it was left, and close the second.
        s.update(|app, window, cx| {
            app.select_tab(0, window, cx);
            let other = super::conn_workspace::WorkspaceKey {
                profile: Some("staging".into()),
                database: None,
            };
            app.close_connection(other, window, cx);
            app.close_tab(1, window, cx);
        });
        s.shoot("01-two-connections-back");
    }

    // Every panel layout, with the assistant open.
    s.update(|app, _, _| app.ai_drawer_open = true);
    for align in super::PanelAlign::ALL {
        s.update(move |app, _, cx| app.set_panel_align(align, cx));
        s.shoot(&format!("01-panel-{align:?}").to_lowercase());
    }
    s.update(|app, _, cx| {
        app.ai_drawer_open = false;
        app.set_panel_align(super::PanelAlign::Center, cx);
    });

    if pg.is_some() {
        // The question before a whole table changes, with the row estimate.
        s.update(|app, window, cx| {
            app.set_access_mode(nexql_policy::AccessMode::Write, cx);
            let sql = "UPDATE orders\nSET status = 'paid';\n";
            app.editor
                .update(cx, |editor, cx| editor.set_value(sql, window, cx));
            app.run_active_sql(cx);
        });
        s.wait("the row estimate", |app, _| {
            app.ws
                .whole_table
                .as_ref()
                .is_some_and(|p| p.estimates.iter().all(Option::is_some))
        });
        s.shoot("01-whole-table");
        s.update(|app, _, cx| {
            app.cancel_whole_table(cx);
            app.toasts.clear();
            app.dry_run_active_sql(cx);
        });
        s.shoot("01-dry-run");
        s.update(|app, _, cx| app.start_dry_run(cx));
        s.wait("the dry run", |app, _| {
            app.ws.dry_run.as_ref().is_some_and(|d| !d.is_running())
        });
        s.shoot("01-dry-run-done");
        s.update(|app, window, cx| {
            app.close_dry_run(window, cx);
            app.set_access_mode(nexql_policy::AccessMode::Admin, cx);
            let sql = "ALTER TABLE orders ADD COLUMN token uuid DEFAULT gen_random_uuid();\n";
            app.editor
                .update(cx, |editor, cx| editor.set_value(sql, window, cx));
            app.run_active_sql(cx);
        });
        s.wait("the locks", |app, _| {
            app.ws.lock_forecast.as_ref().is_some_and(|p| p.ready)
        });
        s.shoot("01-lock-forecast");
        s.update(|app, _, cx| {
            app.cancel_lock_prompt(cx);
            app.set_access_mode(nexql_policy::AccessMode::Write, cx);
        });

        // One column hidden and one pinned.
        s.update(|app, window, cx| {
            let sql = "SELECT * FROM orders ORDER BY id LIMIT 50;\n";
            app.editor
                .update(cx, |editor, cx| editor.set_value(sql, window, cx));
            app.run_active_sql(cx);
        });
        s.wait("the orders", |app, cx| {
            app.ws.running.is_none() && app.ws.pane.table.read(cx).delegate().total_rows() == 50
        });
        s.update(|app, _, cx| {
            use super::columns_ui::ColumnCommand;
            app.run_column_command(1, ColumnCommand::Hide, cx);
            app.run_column_command(3, ColumnCommand::Pin, cx);
        });
        s.shoot("01-columns");
        s.update(|app, _, cx| {
            app.run_column_command(0, super::columns_ui::ColumnCommand::Reset, cx);
        });
    }

    if pg.is_some() {
        // What READ mode says when it refuses a statement.
        s.update(|app, window, cx| {
            app.set_access_mode(nexql_policy::AccessMode::Read, cx);
            let sql = "UPDATE orders\nSET status = 'paid'\nWHERE id = 1;\n";
            app.editor
                .update(cx, |editor, cx| editor.set_value(sql, window, cx));
            app.run_active_sql(cx);
        });
        s.wait("the refusal", |app, _| !app.toasts.is_empty());
        s.shoot("01-read-mode-blocked");
        s.update(|app, _, _| {
            app.clear_mode_offer();
            app.ws.pane.last_error = None;
            app.show_result_tab(ResultTab::Results);
        });
    }

    s.update(|app, window, cx| app.open_palette_with("", window, cx));
    s.shoot("02-palette");
    s.update(|app, window, cx| app.open_shortcuts(window, cx));
    s.shoot("02-shortcuts");
    s.update(|app, _, cx| {
        app.set_shortcut("run", "f5", cx);
        app.start_recording("explain");
        cx.notify();
    });
    s.shoot("02-shortcuts-recording");
    s.update(|app, window, cx| {
        app.reset_all_shortcuts(cx);
        app.close_shortcuts(window, cx);
    });
    s.update(|app, _, cx| {
        app.palette_open = false;
        cx.notify();
    });

    s.update(|app, _, _| app.show_result_tab(ResultTab::History));
    s.shoot("03-history");
    s.update(|app, _, _| {
        if let Some(id) = app.history_rows.first().map(|e| e.id.clone()) {
            app.history_ui.selected = Some(id.clone());
            app.history_ui.expanded = Some(id);
        }
    });
    s.shoot("03-history-details");
    s.update(|app, _, _| app.history_ui.expanded = None);

    if app_is_live(&mut s) {
        // The Object panel for a table with keys and indexes.
        let orders = s.read(|app| {
            app.ws
                .schema_index
                .borrow()
                .objects
                .iter()
                .find(|o| o.name == "orders")
                .cloned()
        });
        if let Some(orders) = orders {
            s.update(move |app, window, cx| app.select_object(orders, window, cx));
            s.wait("object detail", |app, _| app.ws.object_detail.is_some());
            s.shoot("03-object");
            // Maximized, the panel shows the dependency lists too.
            s.update(|app, _, cx| {
                app.panel_maximized = true;
                cx.notify();
            });
            s.shoot("03-object-dependencies");
            s.update(|app, _, cx| {
                app.panel_maximized = false;
                cx.notify();
            });
        }
        // An analysed plan.
        s.update(|app, window, cx| {
            let sql = "SELECT c.name, sum(o.total) AS spent\nFROM customers c\nJOIN orders o ON o.customer_id = c.id\nWHERE o.status = 'paid'\nGROUP BY c.name\nORDER BY spent DESC\nLIMIT 20;\n";
            app.editor.update(cx, |editor, cx| editor.set_value(sql, window, cx));
            app.explain_active_sql(true, cx);
        });
        s.wait("the plan", |app, _| {
            app.ws.running.is_none() && app.ws.explain_plan.is_some()
        });
        s.update(|app, _, _| app.show_result_tab(ResultTab::Explain));
        s.shoot("03-explain");
        s.update(|app, _, _| app.show_result_tab(ResultTab::Results));
    }

    s.update(|app, _, cx| {
        app.active_rail = RailSection::Dashboard;
        app.open_dba_tab(DbaTab::Dashboard, cx);
    });
    if app_is_live(&mut s) {
        // A few samples so the graphs have lines.
        for n in 1..=6 {
            std::thread::sleep(Duration::from_millis(400));
            s.update(|app, _, _| app.refresh_dashboard());
            s.wait("a dashboard sample", move |app, _| {
                app.ws.dba.dash.history.len() >= n
            });
        }
        s.wait("dashboard panels", |app, _| {
            app.ws.dba.dash.panels.len() == crate::dashboard::PANELS.len()
        });
    }
    s.shoot("04-dba");
    s.update(|app, _, _| app.panel_open = false);
    s.shoot("04-dba-full");
    // The other DBA tabs, with the results pane closed so they get the room.
    let live = app_is_live(&mut s);
    // ADMIN shows the per-row Cancel and Terminate buttons.
    let mode = s.read(|app| app.ws.access_mode);
    s.update(|app, _, _| app.ws.access_mode = nexql_policy::AccessMode::Admin);
    for (tab, name) in [
        (DbaTab::Health, "04-dba-health"),
        (DbaTab::Notifications, "04-dba-notifications"),
        (DbaTab::Activity, "04-dba-activity"),
        (DbaTab::Locks, "04-dba-locks"),
        (DbaTab::Maintenance, "04-dba-maintenance"),
        (DbaTab::Backup, "04-dba-backup"),
        (DbaTab::Config, "04-dba-config"),
        (DbaTab::SchemaDiff, "04-dba-schema-diff"),
    ] {
        s.update(move |app, _, cx| app.open_dba_tab(tab, cx));
        if live {
            match tab {
                DbaTab::Health => s.wait("the health report", |app, _| {
                    app.ws.dba.health.report.is_some()
                }),
                DbaTab::Notifications => {
                    s.update(|app, _, _| {
                        app.subscribe_channel("orders".into());
                    });
                    s.wait("the subscription", |app, _| {
                        app.ws.dba.notify.channels.get("orders") == Some(&true)
                    });
                    s.update(|app, window, cx| {
                        for (input, text) in [
                            (&app.ws.dba.notify.send_channel_input, "orders"),
                            (
                                &app.ws.dba.notify.payload_input,
                                "{\"id\": 42, \"status\": \"paid\"}",
                            ),
                        ] {
                            input.update(cx, |i, cx| i.set_value(text, window, cx));
                        }
                        app.send_notification(cx);
                    });
                    s.wait("the message", |app, _| app.ws.dba.notify.log.len() > 0);
                }
                DbaTab::Activity => s.wait("activity rows", |app, _| {
                    !app.ws.dba.sessions.activity.is_empty()
                }),
                // Locks only has rows when something is blocked.
                DbaTab::Locks => {
                    for _ in 0..30 {
                        s.update(|app, _, _| app.refresh_sessions());
                        std::thread::sleep(Duration::from_millis(100));
                        s.settle();
                        if s.read(|app| !app.ws.dba.sessions.locks.is_empty()) {
                            break;
                        }
                    }
                }
                // The staging connection's public schema against an older
                // copy of the shop. Without `shop_v1` the shot shows the
                // error instead.
                DbaTab::SchemaDiff => {
                    s.update(|app, window, cx| {
                        let d = &mut app.ws.dba.diff;
                        d.source_profile = Some("staging".into());
                        d.target_schema
                            .update(cx, |i, cx| i.set_value("shop_v1", window, cx));
                        app.run_schema_diff(cx);
                    });
                    s.wait("schema diff", |app, _| !app.ws.dba.diff.running);
                }
                DbaTab::Config => {
                    s.wait("settings", |app, _| app.ws.dba.config.data.loaded);
                    s.update(|app, _, _| {
                        app.ws.dba.config.expanded = Some("work_mem".into());
                    });
                }
                _ => {}
            }
        }
        s.shoot(name);
        if live && tab == DbaTab::Activity {
            // One row opened, showing its whole query and details.
            s.update(|app, _, _| {
                let sessions = &app.ws.dba.sessions.activity;
                // The longest running query shows the layout best.
                app.ws.dba.sessions.expanded = sessions
                    .iter()
                    .filter(|r| !r.is_idle())
                    .max_by_key(|r| r.query.len())
                    .map(|r| r.pid);
                app.ws.dba.sessions.selected = app.ws.dba.sessions.expanded;
            });
            s.shoot("04-dba-activity-details");
            s.update(|app, _, _| {
                app.ws.dba.sessions.expanded = None;
                app.ws.dba.sessions.selected = None;
            });
        }
    }
    s.update(move |app, _, cx| {
        app.ws.access_mode = mode;
        app.open_dba_tab(DbaTab::Dashboard, cx);
        app.panel_open = true;
    });

    if live {
        // A notebook run to the end, with one failing cell.
        s.update(|app, window, cx| {
            app.active_rail = RailSection::Notebooks;
            app.notebook.add_cell(nexql_hub::PgsqlCell::sql(
                "SELECT count(*) FROM no_such_table;\n",
            ));
            app.select_notebook_cell(1, window, cx);
            app.run_all_notebook_cells(cx);
        });
        s.wait("the notebook run", |app, _| {
            app.ws.running.is_none() && app.ws.notebook_queue.is_empty()
        });
        // Outputs show under each cell, so the results panel can go.
        s.update(|app, window, cx| {
            app.panel_open = false;
            app.select_notebook_cell(2, window, cx);
            app.leave_notebook_cell(window, cx);
        });
        s.shoot("09-notebook");
        s.update(|app, window, cx| {
            app.select_notebook_cell(1, window, cx);
            app.edit_notebook_cell(window, cx);
        });
        s.shoot("09-notebook-editing");
        s.update(|app, window, cx| app.toggle_notebook_view(window, cx));
        s.shoot("09-notebook-plain-sql");
        s.update(|app, window, cx| app.toggle_notebook_view(window, cx));
        // A grouped result, charted, summed, pivoted and transposed.
        s.update(|app, window, cx| {
            app.notebook.add_cell(nexql_hub::PgsqlCell::sql(
                "SELECT c.country, o.status, count(*) AS orders,\n       \
                 sum(o.total) AS revenue, avg(o.total) AS avg_order\n\
                 FROM orders o JOIN customers c ON c.id = o.customer_id\n\
                 GROUP BY 1, 2\nORDER BY 1, 2;\n",
            ));
            let last = app.notebook.cells.len() - 1;
            app.select_notebook_cell(last, window, cx);
            app.run_notebook_cell(last, cx);
        });
        s.wait("the grouped cell", |app, _| app.ws.running.is_none());
        for (mode, name) in [
            (ResultMode::Chart, "09-notebook-chart"),
            (ResultMode::Stats, "09-notebook-stats"),
            (ResultMode::Pivot, "09-notebook-pivot"),
            (ResultMode::Transpose, "09-notebook-transpose"),
        ] {
            s.update(move |app, window, cx| {
                let last = app.notebook.cells.len() - 1;
                let id = app.notebook.cells[last].id;
                app.ws.result_views.entry(Some(id)).or_default().mode = mode;
                app.select_notebook_cell(last, window, cx);
                app.leave_notebook_cell(window, cx);
            });
            s.shoot(name);
        }
        // The same views in the results panel.
        s.update(|app, _, _| {
            app.active_rail = RailSection::Sql;
            app.panel_open = true;
            app.panel_maximized = true;
            app.show_result_tab(ResultTab::Results);
            app.ws.pane.result_view.mode = ResultMode::Chart;
        });
        s.shoot("02-results-chart");
        s.update(|app, _, _| {
            app.ws.pane.result_view.mode = ResultMode::Stats;
        });
        s.shoot("02-results-stats");
        s.update(|app, _, _| {
            app.ws.pane.result_view.mode = ResultMode::Table;
            app.panel_maximized = false;
            app.active_rail = RailSection::Notebooks;
        });
        s.update(|app, _, _| {
            app.active_rail = RailSection::Erd;
            app.ws.erd_selected = Some("public.orders".into());
        });
        s.shoot("10-erd");
        // Right-click menus in the explorer, pgAdmin style.
        s.update(|app, _, _| {
            app.active_rail = RailSection::Sql;
            app.panel_open = false;
        });
        s.click_at(113., 369., gpui_kit::MouseButton::Right);
        s.shoot("11-object-menu");
        s.hover_at(150., 470.);
        s.shoot("11-object-menu-scripts");
        s.click_at(1200., 700., gpui_kit::MouseButton::Left);
        // A table opened in the tree, with its parts.
        s.update(|app, _, cx| {
            let orders = app
                .ws
                .schema_index
                .borrow()
                .objects
                .iter()
                .find(|o| o.schema == "public" && o.name == "orders")
                .cloned();
            if let Some(orders) = orders {
                app.toggle_table(&orders, cx);
                for kind in [
                    crate::scripts::ChildKind::Index,
                    crate::scripts::ChildKind::Constraint,
                ] {
                    app.ws.table_tree.toggled.insert((orders.oid, kind));
                }
            }
        });
        s.wait("the table parts", |app, _| {
            !app.ws.table_tree.parts.is_empty()
                && app.ws.table_tree.parts.values().all(|p| p.is_ok())
        });
        s.shoot("11-table-parts");
        // Roles and extensions, and the dialogs they lead to.
        s.update(|app, _, cx| {
            app.ws.table_tree.clear();
            app.ws.expanded_schemas.clear();
            use super::server_tree::ServerGroup;
            app.toggle_server_group(ServerGroup::Roles, cx);
            app.toggle_server_group(ServerGroup::Extensions, cx);
        });
        s.wait("roles and extensions", |app, _| {
            matches!(app.ws.server_tree.roles, Some(Ok(_)))
                && matches!(app.ws.server_tree.extensions, Some(Ok(_)))
        });
        s.shoot("12-roles-extensions");
        s.update(|app, _, cx| {
            use super::server_tree::ServerGroup;
            app.toggle_server_group(ServerGroup::Roles, cx);
            app.toggle_server_group(ServerGroup::Extensions, cx);
            app.toggle_server_group(ServerGroup::Types, cx);
        });
        s.wait("the types", |app, _| {
            matches!(app.ws.server_tree.types, Some(Ok(_)))
        });
        s.shoot("12-types");
        s.update(|app, _, cx| {
            use super::server_tree::ServerGroup;
            app.toggle_server_group(ServerGroup::Types, cx);
            app.toggle_server_group(ServerGroup::Databases, cx);
        });
        s.wait("the databases", |app, _| {
            matches!(app.ws.server_tree.databases, Some(Ok(_)))
        });
        s.shoot("14-databases");
        {
            use super::server_tree::ServerGroup;
            const GROUPS: [ServerGroup; 5] = [
                ServerGroup::Tablespaces,
                ServerGroup::Publications,
                ServerGroup::Subscriptions,
                ServerGroup::ForeignData,
                ServerGroup::EventTriggers,
            ];
            s.update(|app, _, cx| {
                app.toggle_server_group(ServerGroup::Databases, cx);
                for group in GROUPS {
                    app.toggle_server_group(group, cx);
                }
            });
            s.wait("the server objects", |app, _| {
                GROUPS.iter().all(|g| {
                    g.object_kinds()
                        .iter()
                        .all(|k| app.ws.server_tree.objects.contains_key(k))
                })
            });
            s.shoot("14-server-objects");
            s.update(|app, _, cx| {
                for group in GROUPS {
                    app.toggle_server_group(group, cx);
                }
                app.toggle_server_group(ServerGroup::SchemaObjects, cx);
            });
            s.wait("the schema objects", |app, _| {
                ServerGroup::SchemaObjects
                    .object_kinds()
                    .iter()
                    .all(|k| app.ws.server_tree.objects.contains_key(k))
            });
            s.update(|app, window, cx| {
                use super::object_menu::MenuCommand;
                use nexql_desktop_engine::catalog::ServerObjectKind;
                let product = app
                    .ws
                    .server_tree
                    .objects
                    .get(&ServerObjectKind::Aggregate)
                    .and_then(|l| l.as_ref().ok())
                    .and_then(|l| l.first().cloned());
                if let Some(product) = product {
                    app.run_menu_command(
                        MenuCommand::ServerObject(
                            product,
                            crate::server_objects::ServerObjectScript::Create,
                        ),
                        window,
                        cx,
                    );
                }
            });
            s.shoot("14-schema-objects");
            s.update(|app, window, cx| {
                app.toggle_server_group(ServerGroup::SchemaObjects, cx);
                app.toggle_server_group(ServerGroup::Databases, cx);
                app.open_ddl_dialog(
                    super::ddl_dialog::DialogKind::CreateView,
                    "public",
                    "customer_totals",
                    window,
                    cx,
                );
                if let Some(dialog) = app.ddl_dialog.as_mut() {
                    dialog.set_materialized(
                        true,
                        "SELECT customer_id, count(*) AS orders, sum(total) AS spent\nFROM orders\nGROUP BY customer_id",
                        "",
                        window,
                        cx,
                    );
                }
            });
            s.shoot("14-materialized-view-dialog");
            s.update(|app, _, cx| app.close_ddl_dialog(cx));
        }
        s.update(|app, window, cx| {
            app.open_ddl_dialog(
                super::ddl_dialog::DialogKind::CreateDatabase,
                "",
                "analytics",
                window,
                cx,
            );
        });
        s.shoot("14-create-database-dialog");
        s.update(|app, window, cx| {
            let column = nexql_desktop_engine::catalog::ColumnInfo {
                attnum: 4,
                name: "status".into(),
                type_name: "text".into(),
                not_null: false,
                default: Some("'pending'::text".into()),
                comment: String::new(),
            };
            app.open_alter_column_dialog("public", "orders", &column, window, cx);
            if let Some(dialog) = &app.ddl_dialog {
                dialog.set_column_change("order_status", "Where the order is", window, cx);
            }
        });
        s.shoot("14-alter-column-dialog");
        s.update(|app, window, cx| {
            let orders = app
                .ws
                .schema_index
                .borrow()
                .objects
                .iter()
                .find(|o| o.schema == "public" && o.name == "orders")
                .cloned();
            if let Some(orders) = orders {
                app.open_copy_dialog(orders, false, window, cx);
            }
        });
        s.shoot("14-export-dialog");
        s.update(|app, window, cx| {
            let orders = app
                .ws
                .schema_index
                .borrow()
                .objects
                .iter()
                .find(|o| o.schema == "public" && o.name == "orders")
                .cloned();
            if let Some(orders) = orders {
                app.open_filter_dialog(orders, window, cx);
                if let Some(d) = app.ddl_dialog.as_mut() {
                    d.set_filter(
                        "status = 'paid' AND total > 100",
                        &["created_at", "created_at", "id"],
                        "100",
                        window,
                        cx,
                    );
                }
            }
        });
        s.shoot("14-filter-rows-dialog");
        s.update(|app, window, cx| {
            app.open_grant_dialog(
                crate::ddl_access::GrantObject::Table,
                "public",
                "orders",
                "",
                window,
                cx,
            );
        });
        s.shoot("12-grant-dialog");
        s.update(|app, window, cx| {
            app.open_ddl_dialog(
                super::ddl_dialog::DialogKind::CreateTrigger,
                "public",
                "orders",
                window,
                cx,
            );
        });
        s.shoot("12-trigger-dialog");
        s.update(|app, window, cx| {
            app.open_ddl_dialog(
                super::ddl_dialog::DialogKind::CreateRole,
                "",
                "",
                window,
                cx,
            );
        });
        s.shoot("12-role-dialog");
        s.update(|app, _, cx| {
            app.close_ddl_dialog(cx);
            app.ws.server_tree.clear();
            app.panel_open = true;
        });
        // The editor tab menu and the result cell menu.
        s.click_at(393., 57., gpui_kit::MouseButton::Right);
        s.shoot("13-tab-menu");
        s.click_at(1200., 700., gpui_kit::MouseButton::Left);
        s.click_at(535., 768., gpui_kit::MouseButton::Right);
        s.shoot("13-cell-menu");
        s.click_at(1200., 300., gpui_kit::MouseButton::Left);
    }

    s.update(|app, _, _| app.active_rail = RailSection::Settings);
    s.shoot("05-settings");
    for page in super::settings_view::SettingsPage::ALL {
        s.update(|app, _, _| app.settings_page = page);
        s.shoot(&format!("05-settings-{}", page.key()));
    }
    // An edited AI field shows the Save / Discard bar.
    s.update(|app, window, cx| {
        app.settings_page = super::settings_view::SettingsPage::Ai;
        let input = app.settings_form.inputs()[6].clone();
        input.update(cx, |input, cx| input.set_value("40", window, cx));
        cx.notify();
    });
    s.shoot("05-settings-ai-unsaved");
    s.update(|app, window, cx| {
        app.settings_page = super::settings_view::SettingsPage::Appearance;
        app.settings_form.font_picker = Some(true);
        app.palette_open = false;
        app.zoom_app(Some(true), window, cx);
        app.zoom_app(Some(true), window, cx);
    });
    s.shoot("05-settings-zoomed-fonts");
    s.update(|app, _, _| app.active_rail = RailSection::Sql);
    s.shoot("05-zoomed-editor");
    s.update(|app, window, cx| {
        app.settings_form.font_picker = None;
        app.zoom_app(None, window, cx);
        app.active_rail = RailSection::Settings;
    });
    s.update(|app, _, _| app.settings_page = super::settings_view::SettingsPage::General);

    s.update(|app, _, _| {
        app.active_rail = RailSection::Sql;
        app.panel_maximized = true;
        app.show_result_tab(ResultTab::Results);
    });
    s.shoot("06-panel-maximized");

    s.update(|app, _, _| {
        app.panel_maximized = false;
        app.ai_drawer_open = true;
    });
    s.shoot("07-ai-panel");

    use super::ai_chat::{ChatItem, ToolStatus};
    s.update(|app, _, _| {
        app.ai.items = vec![
            ChatItem::User {
                text: "Why is the orders report slow? Use @orders".into(),
                refs: vec!["public.orders".into()],
                conn: None,
            },
            ChatItem::Reasoning {
                text: "The report filters by customer. Check the plan first, then see whether an index on customer_id exists.".into(),
                streaming: false,
                ms: Some(2100),
            },
            ChatItem::Tool {
                call_id: "0".into(),
                name: "run_select".into(),
                summary: "SELECT id, customer_id, status, total FROM orders LIMIT 20".into(),
                input: "{}".into(),
                sql: Some("SELECT id, customer_id, status, total FROM orders LIMIT 20".into()),
                status: ToolStatus::Done,
                output: "20 rows".into(),
                ms: Some(84),
                target: None,
            },
            ChatItem::Tool {
                call_id: "1".into(),
                name: "explain_query".into(),
                summary: "SELECT * FROM orders WHERE customer_id = 42".into(),
                input: "{\"sql\": \"SELECT * FROM orders WHERE customer_id = 42\"}".into(),
                sql: Some("SELECT * FROM orders WHERE customer_id = 42".into()),
                status: ToolStatus::Done,
                output: "Seq Scan on orders (cost=0.00..2400.00 rows=10)".into(),
                ms: Some(640),
                target: None,
            },
            ChatItem::Assistant {
                text: "The plan scans `orders` sequentially and filters **98%** of rows on `customer_id`. An index on that column turns the scan into an index lookup:\n\n```sql\nCREATE INDEX CONCURRENTLY orders_customer_id_idx ON orders (customer_id);\n```\n- Test it with hypopg before creating it.\n- Then re-run `EXPLAIN` to confirm.".into(),
                streaming: false,
                meta: Some("claude-sonnet · 1.2k in / 310 out tok · $0.0081".into()),
                candidate_index: Some("CREATE INDEX orders_customer_id_idx ON orders (customer_id)".into()),
                conn: None,
                links: Vec::new(),
                actions: Vec::new(),
            },
            ChatItem::Tool {
                call_id: "2".into(),
                name: "execute_sql".into(),
                summary: "CREATE INDEX CONCURRENTLY orders_customer_id_idx ...".into(),
                input: "{}".into(),
                sql: Some("CREATE INDEX CONCURRENTLY orders_customer_id_idx ON orders (customer_id);".into()),
                status: ToolStatus::Waiting,
                output: String::new(),
                ms: None,
                target: None,
            },
        ];
        app.ai.mode = nexql_ai::agent::AgentMode::Agent;
        let cells = |row: &[&str]| row.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        app.ai.previews.insert(
            "0".into(),
            super::ai_chat::ResultPreview {
                columns: cells(&["id", "customer_id", "status", "total"]),
                rows: vec![
                    cells(&["1", "42", "paid", "120.50"]),
                    cells(&["2", "42", "pending", "18.00"]),
                    cells(&["3", "7", "shipped", "64.25"]),
                ],
                total: 20,
            },
        );
        app.ai.previews.insert(
            "1".into(),
            super::ai_chat::ResultPreview {
                columns: cells(&["QUERY PLAN"]),
                rows: vec![
                    cells(&["Seq Scan on orders  (cost=0.00..2400.00 rows=10 width=48)"]),
                    cells(&["  Filter: (customer_id = 42)"]),
                ],
                total: 2,
            },
        );
    });
    s.shoot("08-ai-thread");
    s.update(|app, _, cx| app.jump_to_latest(cx));
    for _ in 0..40 {
        s.update(|_, _, cx| cx.notify());
        s.settle();
    }
    s.shoot("08-ai-approval");
    s.update(|app, _, cx| {
        app.ai
            .scroll
            .set_offset(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)));
        app.ai.follow_tail = false;
        app.ai.expanded.insert("open:1".into());
        cx.notify();
    });
    s.shoot("08-ai-steps-open");
    let finished = s.read(|app| app.ai.items.clone());
    s.update(|app, _, cx| {
        app.ai.items.truncate(2);
        app.ai.expanded.clear();
        app.ai.busy = true;
        app.ai.turn_started = Some(std::time::Instant::now());
        if let Some(ChatItem::Reasoning { streaming, .. }) = app.ai.items.last_mut() {
            *streaming = true;
        }
        cx.notify();
    });
    s.shoot("08-ai-thinking");
    s.update(|app, _, cx| {
        app.ai.items.push(ChatItem::Assistant {
            text: "The plan scans `orders` from start to finish:\n\n```sql\nSELECT o.id, o.total -- newest first\nFROM orders o\nWHERE o.status = 'paid' AND o.total > 100\nORDER BY o.id".into(),
            streaming: true,
            meta: None,
            candidate_index: None,
            conn: None,
            links: Vec::new(),
            actions: Vec::new(),
        });
        cx.notify();
    });
    s.shoot("08-ai-writing");

    // What the bot opens: a dialog beside the chat, a page, and a tab.
    s.update(|app, window, cx| {
        use super::bot_marks::BotSurface;
        app.ai.items = finished.clone();
        app.ai.busy = false;
        app.ai.turn_started = None;
        app.ai.follow_tail = true;
        app.open_new_connection_form(window, cx);
        app.bot_marks.add(BotSurface::ConnectionForm);
    });
    s.shoot("08-bot-dialog");
    s.update(|app, _, cx| {
        use super::bot_marks::BotSurface;
        app.close_connection_form(cx);
        app.active_rail = RailSection::Settings;
        app.bot_marks.add(BotSurface::Page(RailSection::Settings));
    });
    s.shoot("08-bot-page");
    s.update(|app, _, cx| {
        use super::bot_marks::BotSurface;
        app.active_rail = RailSection::Sql;
        let tab = app.tabs[app.active_tab].id;
        app.bot_marks.add(BotSurface::Tab(tab));
        app.show_result_tab(ResultTab::History);
        app.bot_marks.add(BotSurface::ResultTab(ResultTab::History));
        app.ai.menu = Some(super::ai_chat::Menu::Mode);
        cx.notify();
    });
    s.shoot("08-bot-tab");
    s.update(|app, _, cx| {
        app.ai.menu = None;
        app.show_result_tab(ResultTab::Results);
        cx.notify();
    });

    s.update(|app, window, cx| {
        app.ai.prompt_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.insert("/", window, cx);
        });
    });
    s.shoot("09-ai-slash-menu");

    s.update(|app, window, cx| {
        app.ai.prompt_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.insert("Check @", window, cx);
        });
    });
    s.shoot("10-ai-at-menu");

    s.update(|app, window, cx| {
        app.ai
            .prompt_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        app.ai.menu = Some(super::ai_chat::Menu::Model);
    });
    s.shoot("11-ai-model-picker");

    s.update(|app, _, _| {
        app.ai.menu = None;
        app.ai.items.clear();
        app.ai.pending_approval = None;
    });
    s.shoot("12-ai-welcome-needs-key");

    // The connection editor, empty and then filled in with SSL and SSH open.
    s.update(|app, window, cx| app.open_new_connection_form(window, cx));
    s.shoot("13-connection-new");
    s.update(|app, window, cx| {
        use super::connection_form::PlatformPreset;
        app.apply_platform_preset(PlatformPreset::Neon, window, cx);
        let form = &app.conn_form;
        for (input, text) in [
            (&form.name_input, "analytics"),
            (&form.host_input, "ep-quiet-sun-123.us-east-2.aws.neon.tech"),
            (&form.database_input, "analytics"),
            (&form.username_input, "reader"),
            (&form.ssh_host_input, "bastion.example.com"),
        ] {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        app.conn_form.ssh_enabled = true;
        app.conn_form.ssh_section_open = true;
        app.conn_form.environment = "production".into();
        app.conn_form.access_mode = "read".into();
        app.conn_form.status_message = Some((false, "Connected in 84 ms — PostgreSQL 16.4".into()));
        cx.notify();
    });
    s.shoot("14-connection-filled");
    s.update(|app, _, cx| app.close_connection_form(cx));

    // Saved connections with their latest Test results.
    s.update(|app, _, cx| {
        use super::connection_form::{ParsedConnectionForm, ProfileTest, save_profile_to_disk};
        for (name, host, mode) in [
            ("analytics", "db.internal", "read"),
            ("staging", "staging.internal", "write"),
        ] {
            let mut form = ParsedConnectionForm {
                name: name.into(),
                password: None,
                proxy_password: None,
                profile: Default::default(),
                desktop: Default::default(),
            };
            form.profile.host = Some(host.into());
            form.profile.port = Some(5432);
            form.profile.dbname = Some(name.into());
            form.profile.access_mode = Some(mode.into());
            save_profile_to_disk(&app.env.config_path, form).unwrap();
        }
        app.reload_profiles();
        app.profile_tests.insert(
            "analytics".into(),
            ProfileTest::Passed("Connected in 61 ms — PostgreSQL 16.4".into()),
        );
        app.profile_tests.insert(
            "staging".into(),
            ProfileTest::Failed("connection refused (os error 111)".into()),
        );
        app.active_rail = RailSection::Settings;
        app.settings_page = super::settings_view::SettingsPage::Connections;
        cx.notify();
    });
    s.shoot("15-connections-list");
    s.update(|app, _, cx| {
        app.active_rail = RailSection::Sql;
        cx.notify();
    });
    s.shoot("16-sidebar-connections");
    s.update(|app, window, cx| {
        while !app.tabs.is_empty() {
            app.close_tab(0, window, cx);
        }
        cx.notify();
    });
    s.shoot("17-welcome");
    s.update(|app, window, cx| {
        app.open_tab(None, "SELECT now();".into(), window, cx);
        app.agent_note = Some((
            "NexQL Bot opened Settings › Connections".into(),
            std::time::Instant::now(),
        ));
        cx.notify();
    });
    s.shoot("18-assistant-note");
    s.update(|app, _, _| app.agent_note = None);
    let (reply, _answer) = tokio::sync::oneshot::channel();
    s.update(|app, window, cx| {
        let call = super::control::ControlCall {
            client: Arc::new(super::control::ControlClient::new("claude", || true)),
            name: "run_sql".into(),
            args: serde_json::json!({
                "sql": "UPDATE orders\nSET status = 'shipped'\nWHERE id = 42;"
            }),
            asks: true,
            refused: None,
            reply,
        };
        app.on_control_call(call, window, cx);
    });
    s.shoot("18b-agent-control");
    s.update(|app, window, cx| app.answer_control(false, window, cx));

    // Charts in answers, from the shared examples.
    let example = |name: &str| {
        nexql_viz::examples::EXAMPLES
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, spec)| (*spec).to_string())
            .unwrap()
    };
    let answer = |text: &str, spec: String| super::ai_chat::ChatItem::Assistant {
        text: format!("{text}\n\n```viz\n{spec}\n```"),
        streaming: false,
        meta: None,
        candidate_index: None,
        conn: None,
        links: Vec::new(),
        actions: Vec::new(),
    };
    s.update(|app, _, _| {
        app.ai_drawer_open = true;
        app.sidebar_open = false;
        app.ai.items = vec![answer(
            "Traffic was normal, about 4,100 sessions an hour. Orders were not: from 14:00 to 17:00 they fell to a sixth of the usual rate.",
            example("traffic-dip"),
        )];
    });
    s.shoot("19-viz-traffic");
    s.update(|app, _, _| {
        app.ai.items = vec![answer(
            "Nearly all of it is one error, on the payment step, on every device:",
            example("payment-errors"),
        )];
    });
    s.shoot("20-viz-errors");
    s.update(|app, _, _| {
        app.ai.items = vec![
            answer(
                "One statement stands out, the query behind the orders page:",
                example("slow-statements"),
            ),
            answer(
                "It got slow right after the migration:",
                example("p95-after-migration"),
            ),
        ];
    });
    s.shoot("21-viz-slow");
    s.update(|app, _, _| {
        app.ai.items = vec![answer(
            "A donut and an area chart with a limit line:",
            example("mix"),
        )];
    });
    s.shoot("22-viz-mix");
    s.update(|app, _, _| {
        app.ai.items.clear();
        app.sidebar_open = true;
    });
}

fn app_is_live(s: &mut Shooter) -> bool {
    let app = s.app.clone();
    s.cx.update(|cx| app.read(cx).live().is_some())
}

/// The explorer, search, saved queries, model picker and bot settings.
///
/// Needs its own `shop` database (schema `sales`) and `auth` (schema
/// `identity`) beside `postgres`, so it only runs when asked for with
/// `NEXQL_EXPLORER_SHOTS=1`: the CI screenshot job seeds a different one.
#[test]
#[ignore = "needs a GPU adapter and NEXQL_TEST_PG_URL for the test databases"]
fn explorer_screenshots() {
    if std::env::var_os("NEXQL_EXPLORER_SHOTS").is_none() {
        eprintln!("skipped: NEXQL_EXPLORER_SHOTS is not set");
        return;
    }
    let out = PathBuf::from(std::env::var("NEXQL_SCREENSHOT_DIR").unwrap());
    std::fs::create_dir_all(&out).unwrap();
    let url = std::env::var("NEXQL_TEST_PG_URL").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let shop = url.replace("/postgres?", "/shop?");
    let config = format!(
        "default_profile = \"Local\"\n\n[profiles.Local]\nurl = \"{shop}\"\naccess_mode = \"write\"\n\n[profiles.Other]\nurl = \"{url}\"\n"
    );
    let env = env_for(dir.path(), &config);
    let mut cx = HeadlessAppContext::with_platform(
        Arc::new(gpui_wgpu::CosmicTextSystem::new("IBM Plex Sans")),
        Arc::new(AllAssets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.allow_parking();
    cx.update(gpui_kit::init);
    let mut app = None;
    let handle: WindowHandle<Root> = cx
        .open_window(size(px(1400.), px(900.)), |window, cx| {
            let view = cx.new(|cx| NexqlDesktopApp::new(window, cx, env));
            app = Some(view.clone());
            cx.new(|cx| Root::new(view, window, cx))
        })
        .unwrap();
    let mut s = Shooter {
        cx,
        window: handle.into(),
        app: app.unwrap(),
        out,
    };
    let loaded = |s: &mut Shooter| {
        s.update(|app, _, _| app.unfold_database(&app.ws.key()));
        s.wait("the catalog", |app, _| {
            app.live().is_some() && !app.ws.schema_index.borrow().objects.is_empty()
        });
    };
    loaded(&mut s);
    s.update(|app, window, cx| app.switch_database("auth", window, cx));
    loaded(&mut s);
    s.update(|app, _, cx| {
        app.ws.expanded_schemas.insert("identity".into());
        app.editor.update(cx, |_, _| {});
    });
    s.update(|app, window, cx| {
        app.editor.update(cx, |editor, cx| {
            editor.set_value("SELECT * FROM identity.active_sessions;", window, cx)
        });
        app.tabs[app.active_tab].sql = "SELECT * FROM identity.active_sessions;".into();
        app.save_active_query(cx);
    });
    s.shoot("10-two-databases");
    s.update(|app, window, cx| app.switch_database("shop", window, cx));
    loaded(&mut s);
    s.update(|app, _, _| {
        app.ws.expanded_schemas.insert("sales".into());
        app.ws
            .table_tree
            .open_groups
            .insert(("sales".into(), "Tables"));
    });
    s.shoot("11-explorer");
    // A link from the bot's chat to a column and to a constraint.
    for (span, shot) in [
        ("sales.order_items.order_id", "11-bot-column"),
        ("order_items_order_id_fkey", "11-bot-constraint"),
    ] {
        s.update(move |app, window, cx| {
            let key = app.ws.key();
            let url = app.link_index(&key).unwrap().target(span).unwrap();
            app.open_chat_link(Some(&key), &url, window, cx);
        });
        s.wait("the table's parts", |app, _| {
            app.ws.table_tree.parts.values().any(|p| p.is_ok()) && app.ws.object_detail.is_some()
        });
        std::thread::sleep(Duration::from_secs(1));
        s.shoot(shot);
    }
    // And to things that are not relations.
    s.wait("the names", |app, _| !app.ws.names.is_empty());
    for (span, shot) in [
        ("sales.order_status", "11-bot-type"),
        ("plpgsql", "11-bot-extension"),
        ("postgres", "11-bot-database"),
        ("pg_catalog.pg_class", "11-bot-system"),
    ] {
        s.update(move |app, window, cx| {
            let key = app.ws.key();
            let url = app.link_index(&key).unwrap().target(span).unwrap();
            app.open_chat_link(Some(&key), &url, window, cx);
        });
        std::thread::sleep(Duration::from_secs(2));
        s.cx.run_until_parked();
        s.shoot(shot);
    }
    s.update(|app, _, _| {
        let at = app.sidebar_scroll.offset();
        app.sidebar_scroll
            .set_offset(gpui_kit::point(at.x, at.y - px(500.)));
    });
    s.shoot("12-pinned");
    s.shoot("12-pinned-settled");
    s.update(|app, window, cx| {
        app.sidebar_scroll
            .set_offset(gpui_kit::point(px(0.), px(0.)));
        app.filter_input
            .update(cx, |input, cx| input.set_value("order", window, cx));
        app.table_filter = "order".into();
    });
    std::thread::sleep(Duration::from_secs(2));
    s.shoot("13-filter-search");
    s.update(|app, window, cx| {
        app.filter_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        app.table_filter.clear();
        app.open_palette_with("@", window, cx);
        app.palette_input
            .update(cx, |input, cx| input.set_value("@grand_sum", window, cx));
        app.palette_query = "@grand_sum".into();
    });
    s.shoot("14-palette-search");
    s.update(|app, window, cx| {
        app.toggle_palette(window, cx);
        app.ai_drawer_open = true;
        app.ai.menu = Some(super::ai_chat::Menu::Model);
    });
    s.shoot("15-model-picker");
    s.update(|app, window, cx| {
        app.ai.menu = None;
        app.ai_drawer_open = false;
        app.host_open_ai_settings(cx);
        let _ = window;
    });
    s.shoot("16-bot-settings");

    // Results at a larger zoom.
    s.update(|app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.editor.update(cx, |editor, cx| {
            editor.set_value("SELECT * FROM pg_tables LIMIT 20;", window, cx)
        });
        app.run_active_sql(cx);
    });
    s.wait("results", |app, cx| {
        app.ws.running.is_none() && app.ws.pane.table.read(cx).delegate().total_rows() > 0
    });
    s.update(|app, _, _| app.show_result_tab(ResultTab::Results));
    s.shoot("17-results");
    for _ in 0..4 {
        s.update(|app, window, cx| app.zoom_app(Some(true), window, cx));
    }
    s.shoot("18-results-zoomed");
    s.update(|app, window, cx| app.zoom_app(None, window, cx));

    // Many steps under one title.
    s.update(|app, _, cx| {
        use super::ai_chat::ChatEvent;
        use nexql_ai::agent::{AgentEvent, ToolCall};
        app.ai_drawer_open = true;
        app.ai.busy = true;
        let turn = app.ai.turn;
        for i in 0..20 {
            let call = ToolCall {
                id: format!("c{i}"),
                name: "run_select".into(),
                input: serde_json::json!({"sql": format!("select {i}")}),
                signature: None,
            };
            app.on_chat_event(turn, ChatEvent::Agent(AgentEvent::ToolStarted(call)), cx);
        }
    });
    s.shoot("19-bot-steps");
    s.shoot("19-bot-steps-settled");
}

/// The highlights of a release, for its notes. Needs the demo shop that the CI
/// screenshot job seeds, and only runs with `NEXQL_RELEASE_SHOTS=1`.
#[test]
#[ignore = "needs a GPU adapter and the demo shop; writes PNGs"]
fn release_screenshots() {
    if std::env::var_os("NEXQL_RELEASE_SHOTS").is_none() {
        eprintln!("skipped: NEXQL_RELEASE_SHOTS is not set");
        return;
    }
    let out = PathBuf::from(std::env::var("NEXQL_SCREENSHOT_DIR").unwrap());
    std::fs::create_dir_all(&out).unwrap();
    let url = std::env::var("NEXQL_TEST_PG_URL").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = format!(
        "default_profile = \"demo-shop\"\n\n[profiles.demo-shop]\nurl = \"{url}\"\naccess_mode = \"write\"\n"
    );
    let mut env = env_for(dir.path(), &config);
    env.settings.ai = crate::settings::Settings::fresh_install().ai;
    let mut cx = HeadlessAppContext::with_platform(
        Arc::new(gpui_wgpu::CosmicTextSystem::new("IBM Plex Sans")),
        Arc::new(AllAssets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.allow_parking();
    cx.update(gpui_kit::init);
    let mut app = None;
    let handle: WindowHandle<Root> = cx
        .open_window(size(px(1600.), px(1000.)), |window, cx| {
            let view = cx.new(|cx| NexqlDesktopApp::new(window, cx, env));
            app = Some(view.clone());
            cx.new(|cx| Root::new(view, window, cx))
        })
        .unwrap();
    let mut s = Shooter {
        cx,
        window: handle.into(),
        app: app.unwrap(),
        out,
    };
    s.settle();
    s.update(|app, _, _| app.unfold_database(&app.ws.key()));
    s.wait("the catalog", |app, _| {
        app.live().is_some() && !app.ws.schema_index.borrow().objects.is_empty()
    });

    let run = |s: &mut Shooter, sql: &'static str| {
        s.update(move |app, window, cx| {
            app.editor
                .update(cx, |editor, cx| editor.set_value(sql, window, cx));
            app.ws.pane.last_sql.clear();
            app.run_active_sql(cx);
        });
        s.wait("query results", |app, cx| {
            app.ws.running.is_none()
                && !app.ws.pane.last_sql.is_empty()
                && app.ws.pane.table.read(cx).delegate().total_rows() > 0
        });
    };
    run(
        &mut s,
        "SELECT status, count(*) AS orders, sum(total) AS revenue\nFROM orders\nGROUP BY status\nORDER BY revenue DESC;",
    );
    s.update(|app, _, cx| app.toggle_result_pin(0, cx));
    run(
        &mut s,
        "SELECT c.country,\n       count(*)              AS orders,\n       round(avg(o.total), 2) AS avg_total,\n       sum(o.total)           AS revenue\nFROM orders o\nJOIN customers c ON c.id = o.customer_id\nGROUP BY c.country\nORDER BY revenue DESC\nLIMIT 4;",
    );
    s.update(|app, _, cx| {
        app.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().set_block((0, 1), (3, 3));
            cx.notify();
        });
    });
    s.shoot("results-pins-selection");

    s.update(|app, _, cx| {
        app.ws
            .pane
            .table
            .update(cx, |table, _| table.delegate_mut().clear_block());
        app.active_rail = RailSection::Settings;
        app.settings_page = super::settings_view::SettingsPage::Ai;
    });
    s.shoot("nexql-ai-sign-in");
    s.update(|app, _, cx| app.open_changelog(cx));
    s.shoot("whats-new");
}
