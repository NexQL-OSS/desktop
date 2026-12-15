//! Renders the real window offscreen (wgpu, no compositor) and writes PNGs,
//! so UI changes can be reviewed without opening a window.
//!
//! ```text
//! NEXQL_SCREENSHOT_DIR=/tmp/shots NEXQL_TEST_PG_URL=postgres://... \
//!     cargo test -p nexql-desktop screenshots -- --ignored --nocapture
//! ```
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
        state_store: Arc::new(StateStore::open_in_memory(PrivacyMode::HipaaStrict).unwrap()),
        hub: None,
        hub_note: "MCP is off in screenshots.".into(),
        allowlist: ClientAllowlist::new(),
        settings: Settings {
            onboarding_done: true,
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
        s.wait("the catalog", |app, _| {
            app.live().is_some() && !app.schema_index.borrow().objects.is_empty()
        });
        s.update(|app, window, cx| {
            app.expanded_schemas.insert("billing".into());
            let sql = "SELECT c.country,\n       count(*)          AS orders,\n       round(avg(o.total), 2) AS avg_total\nFROM orders o\nJOIN customers c ON c.id = o.customer_id\nGROUP BY c.country\nORDER BY orders DESC;\n";
            app.editor.update(cx, |editor, cx| editor.set_value(sql, window, cx));
            app.run_active_sql(cx);
        });
        s.wait("query results", |app, cx| {
            app.running.is_none() && app.table.read(cx).delegate().total_rows() > 0
        });
    }
    s.shoot("01-editor");

    s.update(|app, window, cx| app.open_palette_with("", window, cx));
    s.shoot("02-palette");
    s.update(|app, window, cx| app.toggle_palette(window, cx));

    s.update(|app, _, _| app.show_result_tab(ResultTab::History));
    s.shoot("03-history");

    s.update(|app, _, cx| {
        app.active_rail = RailSection::Dashboard;
        app.open_dba_tab(DbaTab::Dashboard, cx);
    });
    s.shoot("04-dba");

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

    s.update(|app, _, _| {
        use super::ai_chat::{ChatItem, ToolStatus};
        app.ai.items = vec![
            ChatItem::User {
                text: "Why is the orders report slow? Use @orders".into(),
                refs: vec!["public.orders".into()],
            },
            ChatItem::Tool {
                call_id: "1".into(),
                name: "explain_query".into(),
                summary: "SELECT * FROM orders WHERE customer_id = 42".into(),
                input: "{\"sql\": \"SELECT * FROM orders WHERE customer_id = 42\"}".into(),
                sql: Some("SELECT * FROM orders WHERE customer_id = 42".into()),
                status: ToolStatus::Done,
                output: "Seq Scan on orders (cost=0.00..2400.00 rows=10)".into(),
            },
            ChatItem::Assistant {
                text: "The plan scans `orders` sequentially and filters **98%** of rows on `customer_id`. An index on that column turns the scan into an index lookup:\n\n```sql\nCREATE INDEX CONCURRENTLY orders_customer_id_idx ON orders (customer_id);\n```\n- Test it with hypopg before creating it.\n- Then re-run `EXPLAIN` to confirm.".into(),
                streaming: false,
                meta: Some("claude-sonnet · 1.2k in / 310 out tok · $0.0081".into()),
                candidate_index: Some("CREATE INDEX orders_customer_id_idx ON orders (customer_id)".into()),
            },
            ChatItem::Tool {
                call_id: "2".into(),
                name: "execute_sql".into(),
                summary: "CREATE INDEX CONCURRENTLY orders_customer_id_idx ...".into(),
                input: "{}".into(),
                sql: Some("CREATE INDEX CONCURRENTLY orders_customer_id_idx ON orders (customer_id);".into()),
                status: ToolStatus::Waiting,
                output: String::new(),
            },
        ];
        app.ai.mode = nexql_ai::agent::AgentMode::Agent;
    });
    s.shoot("08-ai-thread");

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
            "opened Settings › Connections".into(),
            std::time::Instant::now(),
        ));
        cx.notify();
    });
    s.shoot("18-assistant-note");
    s.update(|app, _, _| app.agent_note = None);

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
