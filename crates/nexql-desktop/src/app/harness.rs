//! An offscreen window for screenshot tests in crates that extend the app
//! (enabled by the `test-support` feature). It renders with wgpu and needs a
//! GPU adapter (lavapipe works), but no compositor.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::AllAssets;
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, HeadlessAppContext, WindowHandle, px, size,
};
use nexql_ai::AiProviderConfig;
use nexql_hub::ClientAllowlist;
use nexql_state::{PrivacyMode, StateStore};

use super::{AppEnv, NexqlDesktopApp};
use crate::ext::{AgentIntent, Extensions};
use crate::settings::Settings;

/// A 1600×1000 window with no saved connections.
pub struct Harness {
    cx: HeadlessAppContext,
    window: AnyWindowHandle,
    app: Entity<NexqlDesktopApp>,
    _dir: tempfile::TempDir,
}

impl Harness {
    pub fn open(extensions: Extensions, ai: AiProviderConfig, privacy: PrivacyMode) -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let config_dir = dir.path().join("config");
        std::fs::create_dir_all(&config_dir).expect("config dir");
        let env = AppEnv {
            config_path: config_dir.join("config.toml"),
            config_dir,
            data_dir: dir.path().join("data"),
            runtime: Arc::new(
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("runtime"),
            ),
            state_store: Arc::new(crate::first_run::tips_seen(
                StateStore::open_in_memory(privacy).expect("state store"),
            )),
            hub: None,
            hub_note: "MCP is off in this harness.".into(),
            allowlist: ClientAllowlist::new(),
            settings: Settings {
                onboarding_done: true,
                privacy,
                ai,
                ..Default::default()
            },
            startup_messages: Vec::new(),
            smoke_mode: false,
            startup_at: Instant::now(),
            extensions,
        };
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
            .expect("window");
        let mut harness = Self {
            cx,
            window: handle.into(),
            app: app.expect("app view"),
            _dir: dir,
        };
        harness.settle();
        harness
    }

    /// Lets pending work and frames finish.
    pub fn settle(&mut self) {
        for _ in 0..5 {
            self.cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Runs `f` with the window and app contexts, then settles.
    pub fn update<R>(&mut self, f: impl FnOnce(&mut gpui_kit::Window, &mut App) -> R) -> R {
        let out = self
            .cx
            .update_window(self.window, |_, window, cx| f(window, cx))
            .expect("window open");
        self.settle();
        out
    }

    pub fn set_editor_sql(&mut self, sql: &str) {
        let app = self.app.clone();
        self.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.editor
                    .update(cx, |editor, cx| editor.set_value(sql, window, cx));
                cx.notify();
            })
        });
    }

    pub fn set_last_error(&mut self, error: Option<&str>) {
        let app = self.app.clone();
        self.update(|_, cx| {
            app.update(cx, |app, cx| {
                app.ws.pane.last_error = error.map(str::to_string);
                cx.notify();
            })
        });
    }

    /// Opens the assistant (the extension's panel, if any) with `intent`.
    pub fn open_assistant(&mut self, intent: AgentIntent) {
        let app = self.app.clone();
        self.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.open_assistant(intent, window, cx);
                cx.notify();
            })
        });
    }

    /// Writes the window to `path` as PNG.
    pub fn shoot(&mut self, path: &Path) {
        self.settle();
        // Paint once to start any entrance transitions, let them finish, then
        // paint the frame that is captured.
        for _ in 0..2 {
            self.cx
                .update_window(self.window, |_, window, cx| window.render_frame(cx))
                .expect("window open");
            self.cx
                .advance_clock(Duration::from_millis(crate::kit::TRANSITION_MS * 4));
            self.settle();
        }
        self.cx
            .update_window(self.window, |_, window, cx| window.render_frame(cx))
            .expect("window open");
        let image = self.cx.capture_screenshot(self.window).expect("screenshot");
        image.save(path).expect("write png");
    }
}
