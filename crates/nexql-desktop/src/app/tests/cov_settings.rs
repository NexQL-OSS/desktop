//! Coverage suite: see the owner list in tests.rs. Uses the helpers in
//! `super` (open_app, draw, wait_until, run_and_wait, ...).
//!
//! Most controls on the settings screens carry no debug selector, so `sweep`
//! clicks across a page and records what each click changed. A test then
//! asserts that the page holds a control for every expected effect.

#[allow(unused_imports)]
use super::*;

use std::collections::BTreeSet;

use gpui_kit::component::input::InputState;
use gpui_kit::{Context, Modifiers, Window, point, px, size};
use nexql_desktop_engine::SshPassphrase;

use super::super::connection_form::{PlatformPreset, ProfileTest};
use super::super::onboarding_view::DemoStep;
use super::super::settings_pages::ToolsFetch;
use super::super::settings_view::SettingsPage;
use super::super::update_ui::{UpdateEvent, UpdateState};
use crate::cloud_login::SignIn;
use crate::local_discovery::{Found, Source};
use crate::profiles::ConnectError;
use crate::server_config::SettingsFilter;
use crate::updater::{InstallSupport, UpdateInfo};

/// Nothing listens on port 1, so a connection is refused at once.
const DEAD: &str = "host = \"127.0.0.1\"\nport = 1\nuser = \"nobody\"\n";

struct Pg {
    url: String,
    host: String,
    port: u16,
    user: String,
    database: String,
}

fn pg() -> Option<Pg> {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return None;
    };
    let p = nexql_conn::params_from_url(&url).unwrap();
    Some(Pg {
        host: p.host.unwrap_or_else(|| "127.0.0.1".into()),
        port: p.port.unwrap_or(5432),
        user: p.user.unwrap_or_else(|| "postgres".into()),
        database: p.dbname.unwrap_or_else(|| "postgres".into()),
        url,
    })
}

/// Draws with entrance animations off, so controls are where they will stay.
/// They run on real time, which a headless sweep does not wait for.
fn draw_still(cx: &mut VisualTestContext) {
    crate::kit::set_reduce_motion(true);
    draw(cx);
}

fn tall(cx: &mut VisualTestContext, height: f32) {
    cx.simulate_resize(size(px(1300.), px(height)));
    draw(cx);
}

type Observe<'a> = &'a dyn Fn(&NexqlDesktopApp, &gpui_kit::App) -> String;
type Restore<'a> = &'a dyn Fn(&mut NexqlDesktopApp, &mut Window, &mut Context<NexqlDesktopApp>);

/// Columns or rows to click: from, to, step.
type Span = (f32, f32, f32);

/// The settings navigation.
const NAV: Span = (120., 121., 1.);
/// Where setting rows keep their controls: right-aligned in an 840px column.
const RIGHT: Span = (845., 1190., 24.);
/// Left-aligned buttons and cards in the same column.
const LEFT: Span = (385., 780., 56.);

/// Clicks a grid. After every click that changes `observe`, records the new
/// value and calls `restore`. Returns everything seen.
fn sweep(
    cx: &mut VisualTestContext,
    app: &App,
    columns: &[Span],
    (y0, y1, dy): Span,
    observe: Observe,
    restore: Restore,
) -> Vec<String> {
    crate::kit::set_reduce_motion(true);
    app.update(cx, |_, cx| cx.notify());
    draw_still(cx);
    let mut base = app.read_with(cx, |app, cx| observe(app, cx));
    let mut seen = BTreeSet::new();
    // A click may leave the screen (a close button, say) without changing what
    // the caller watches; the sweep then has to come back.
    let screen = |app: &NexqlDesktopApp| (app.active_rail, app.settings_page, app.ws.dba.tab);
    let start = app.read_with(cx, |app, _| screen(app));
    let mut y = y0;
    while y < y1 {
        for x in columns.iter().flat_map(|&(x0, x1, dx)| {
            (0..)
                .map(move |i| x0 + dx * i as f32)
                .take_while(move |x| *x < x1)
        }) {
            cx.simulate_click(point(px(x), px(y)), Modifiers::none());
            let now = app.read_with(cx, |app, cx| observe(app, cx));
            let left = app.read_with(cx, |app, _| screen(app)) != start;
            let changed = now != base;
            if changed {
                seen.insert(now);
            }
            if changed || left {
                app.update_in(cx, |app, window, cx| {
                    restore(app, window, cx);
                    (app.active_rail, app.settings_page, app.ws.dba.tab) = start;
                    cx.notify();
                });
                draw_still(cx);
                base = app.read_with(cx, |app, cx| observe(app, cx));
            }
        }
        y += dy;
    }
    seen.into_iter().collect()
}

/// `wait_until` for work polled on a timer, which only the test clock fires.
fn wait_ticking(
    cx: &mut VisualTestContext,
    app: &App,
    what: &str,
    ready: impl Fn(&NexqlDesktopApp, &gpui_kit::App) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        if app.read_with(cx, |app, cx| ready(app, cx)) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}: {:#?}",
            app.read_with(cx, |app, _| app.messages.clone())
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn has(seen: &[String], what: &str) {
    assert!(
        seen.iter().any(|s| s.contains(what)),
        "no click gave {what:?}; saw {seen:#?}"
    );
}

fn settings_line(s: &Settings) -> String {
    format!(
        "channel={:?};auto={};notify={};after={};tel={};keymap={};ac={};indent={};tabs={};\
         wrap={};onsave={};params={};motion={};theme={};zoom={};uifont={:?};uisize={};\
         edfont={:?};edsize={};privacy={:?};mem={};idle={};tools={:?};onboarded={};",
        s.update_channel,
        s.auto_update_check,
        s.notify_long_queries,
        s.notify_after_secs,
        s.telemetry_opt_in,
        s.keymap_preset,
        s.autocomplete,
        s.indent_width,
        s.indent_tabs,
        s.word_wrap,
        s.format_on_save,
        s.ask_parameters,
        s.reduce_motion,
        s.theme,
        s.zoom,
        s.ui_font,
        s.ui_font_size,
        s.editor_font,
        s.editor_font_size,
        s.privacy,
        s.results_memory_mb,
        s.idle_close_minutes,
        s.pg_tools_dir,
        s.onboarding_done,
    )
}

fn page_line(app: &NexqlDesktopApp) -> String {
    format!(
        "{}page={:?};rail={:?};note={};copied={:?};picker={:?};conn={};",
        settings_line(&app.env.settings),
        app.settings_page,
        app.active_rail,
        app.settings_note,
        app.settings_form.copied,
        app.settings_form.font_picker,
        app.conn_form.open,
    )
}

/// The saved file says what is in memory.
fn assert_persisted(app: &NexqlDesktopApp) {
    let (saved, warning) = Settings::load(&app.env.config_dir.join("settings.json"));
    assert!(warning.is_none(), "{warning:?}");
    assert_eq!(settings_line(&saved), settings_line(&app.env.settings));
}

fn show_page(cx: &mut VisualTestContext, app: &App, page: SettingsPage) {
    app.update(cx, |app, cx| {
        app.active_rail = RailSection::Settings;
        app.settings_page = page;
        cx.notify();
    });
    draw(cx);
}

/// Sweeps one settings page, putting settings and page state back after every
/// change. Every change to a setting must also have been saved.
fn sweep_page(
    cx: &mut VisualTestContext,
    app: &App,
    page: SettingsPage,
    height: f32,
) -> Vec<String> {
    tall(cx, height);
    show_page(cx, app, page);
    let original = app.read_with(cx, |app, _| app.env.settings.clone());
    let base = settings_line(&original);
    sweep(
        cx,
        app,
        &[NAV, LEFT, RIGHT],
        (8., height, 16.),
        &|app, _| page_line(app),
        &move |app, window, cx| {
            if settings_line(&app.env.settings) != base {
                assert_persisted(app);
            }
            if app.env.settings.theme != original.theme {
                app.switch_theme(&original.theme, cx);
            }
            app.env.settings = original.clone();
            app.save_settings();
            app.apply_fonts(cx);
            app.apply_editor_options(window, cx);
            app.settings_page = page;
            app.active_rail = RailSection::Settings;
            app.settings_note.clear();
            app.settings_form.copied = None;
            app.settings_form.font_picker = None;
            app.close_connection_form(cx);
        },
    )
}

fn type_into(cx: &mut VisualTestContext, app: &App, input: &Entity<InputState>, text: &str) {
    app.update_in(cx, |_, window, cx| {
        input.update(cx, |input, cx| {
            input.set_value(text.to_string(), window, cx)
        });
        cx.notify();
    });
}

fn release(version: &str) -> UpdateInfo {
    UpdateInfo {
        version: version.into(),
        page_url: "https://example.invalid/releases".into(),
        asset: None,
        notes: String::new(),
        signed_list: None,
        sums_url: None,
        channel: UpdateChannel::Stable,
    }
}

#[gpui_kit::test]
fn general_page_controls_change_and_persist_settings(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", false, store());
    // A download under way keeps "Check for updates" off the network.
    app.update(&mut cx, |app, _| {
        app.update = UpdateState::Installing {
            info: release("9.9.9"),
        };
    });
    let seen = sweep_page(&mut cx, &app, SettingsPage::General, 2000.);
    for what in [
        "auto=false",
        "notify=false",
        "after=5;",
        "after=30;",
        "after=60;",
        "after=300;",
        "tel=true",
        "onboarded=true",
        "note=Wrote sanitized diagnostics",
        "copied=Some(\"path-0\")",
        "conn=true",
        // The navigation reaches every page.
        "page=Appearance",
        "page=Editor",
        "page=Connections",
        "page=Privacy",
        "page=Ai",
        "page=Integrations",
        "page=Help",
        "rail=Sql",
    ] {
        has(&seen, what);
    }
    // Both channels other than the default are offered.
    let channels: BTreeSet<&str> = seen
        .iter()
        .filter_map(|s| s.split(';').next())
        .filter(|c| *c != "channel=Stable")
        .collect();
    assert_eq!(channels.len(), UpdateChannel::ALL.len() - 1, "{channels:?}");
}

#[gpui_kit::test]
fn appearance_page_controls_apply_themes_fonts_and_motion(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    // The steppers go down as well as up.
    tall(&mut cx, 3200.);
    show_page(&mut cx, &app, SettingsPage::Appearance);
    click_on(&mut cx, "editor-size-down");
    app.update(&mut cx, |app, cx| {
        assert_eq!(app.env.settings.editor_font_size, 13.);
        assert_persisted(app);
        app.env.settings = Settings {
            onboarding_done: true,
            ..Default::default()
        };
        app.apply_fonts(cx);
    });
    let seen = sweep_page(&mut cx, &app, SettingsPage::Appearance, 3200.);
    for what in [
        "motion=true",
        "zoom=110",
        "zoom=90",
        "uisize=14",
        "uisize=12",
        "edsize=13.5",
        "picker=Some(false)",
        "picker=Some(true)",
        "note=Loaded 0 custom theme(s)",
    ] {
        has(&seen, what);
    }
    let themes: BTreeSet<&str> = seen
        .iter()
        .filter_map(|s| s.split(';').find(|p| p.starts_with("theme=")))
        .collect();
    assert!(themes.len() > 3, "{themes:?}");
    crate::kit::set_reduce_motion(false);
}

#[gpui_kit::test]
fn custom_themes_load_filter_and_fonts_are_picked_from_the_list(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let themes = dir.path().join("config/themes");
    std::fs::create_dir_all(&themes).unwrap();
    std::fs::write(
        themes.join("mine.json"),
        r##"{"name":"Cov Mine","type":"dark","colors":{"editor.background":"#101010","editor.foreground":"#eeeeee"}}"##,
    )
    .unwrap();
    tall(&mut cx, 1600.);
    show_page(&mut cx, &app, SettingsPage::Appearance);
    app.update(&mut cx, |app, cx| app.reload_custom_themes(cx));
    let id = app.read_with(&cx, |app, _| {
        assert_eq!(app.custom_themes.len(), 1);
        assert!(app.settings_note.starts_with("Loaded 1 custom theme"));
        app.custom_themes[0].id.clone()
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| app.switch_theme(&id, cx));
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.theme, id);
        assert_persisted(app);
    });

    // A filter that matches nothing says so; one that matches keeps drawing.
    let inputs = app.read_with(&cx, |app, _| app.settings_form.inputs());
    for filter in ["zzzz-no-theme", "cov mine"] {
        type_into(&mut cx, &app, &inputs[0], filter);
        draw(&mut cx);
    }

    // A chosen font that is gone is named as such.
    app.update(&mut cx, |app, cx| {
        app.env.settings.editor_font = "Gone Mono".into();
        app.env.settings.ui_font = "Gone Sans".into();
        app.settings_form.font_picker = Some(true);
        cx.notify();
    });
    draw(&mut cx);
    // Picking the first row, "System default", clears the choice.
    click_on(&mut cx, "font-row-0");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.editor_font, "");
        assert_eq!(app.settings_form.font_picker, None);
    });
    click_on(&mut cx, "ui-font");
    assert_eq!(
        app.read_with(&cx, |app, _| app.settings_form.font_picker),
        Some(false)
    );
    click_on(&mut cx, "font-row-0");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.ui_font, "");
        assert_persisted(app);
    });
    app.update(&mut cx, |app, cx| {
        app.env.settings.zoom = 150;
        cx.notify();
    });
    click_on(&mut cx, "reset-appearance");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.zoom, 100);
        assert_persisted(app);
    });
}

#[gpui_kit::test]
fn editor_page_controls_change_editing_behaviour(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let seen = sweep_page(&mut cx, &app, SettingsPage::Editor, 1100.);
    for what in [
        "keymap=vim",
        "ac=false",
        "indent=3",
        "indent=1",
        "tabs=true",
        "wrap=false",
        "onsave=true",
        "params=false",
    ] {
        has(&seen, what);
    }
}

#[gpui_kit::test]
fn settings_backup_restores_after_confirmation_and_cancel_changes_nothing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    std::fs::write(source.path().join("settings.json"), r#"{"zoom":125}"#).unwrap();
    std::fs::write(source.path().join("keymap.json"), r#"{"palette":"f9"}"#).unwrap();
    let backup = dir.path().join("backup.json");
    crate::settings_backup::write_backup(source.path(), &backup).unwrap();

    let (app, mut cx) = open_bound_app(cx, dir.path());
    tall(&mut cx, 2600.);
    show_page(&mut cx, &app, SettingsPage::General);
    draw_still(&mut cx);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.zoom, 100);
        assert_eq!(app.keymap["palette"], on_platform("ctrl-k"));
    });

    // Cancel leaves the app and the files exactly as they were.
    app.update(&mut cx, |app, cx| app.start_restore_backup(&backup, cx));
    draw_still(&mut cx);
    assert!(cx.debug_bounds("settings-backup-confirm").is_some());
    click_on(&mut cx, "settings-backup-cancel");
    draw_still(&mut cx);
    assert!(cx.debug_bounds("settings-backup-confirm").is_none());
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.zoom, 100);
        assert_eq!(app.keymap["palette"], on_platform("ctrl-k"));
    });
    assert!(!dir.path().join("config/settings.json").exists());

    // Confirming applies the zoom and the shortcut at once.
    app.update(&mut cx, |app, cx| app.start_restore_backup(&backup, cx));
    draw_still(&mut cx);
    click_on(&mut cx, "settings-backup-confirm");
    cx.run_until_parked();
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.zoom, 125);
        assert_eq!(app.keymap["palette"], "f9");
        assert!(app.settings_note.contains("settings-before-restore-"));
        assert!(app.settings_note.contains("Restored"));
    });
    assert_eq!(
        crate::settings_backup::read_backup_file(&backup)
            .unwrap()
            .settings["zoom"],
        125
    );
    let before = std::fs::read_dir(dir.path().join("data/backups"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("settings-before-restore-")
        })
        .count();
    assert_eq!(before, 1);
    draw_still(&mut cx);
    cx.simulate_keystrokes("f9");
    app.read_with(&cx, |app, _| {
        assert!(app.palette_open, "the new key is bound")
    });
}

#[gpui_kit::test]
fn privacy_downgrade_needs_a_confirmation(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    tall(&mut cx, 1400.);
    show_page(&mut cx, &app, SettingsPage::Privacy);
    let privacy = |cx: &mut VisualTestContext| app.read_with(cx, |app, _| app.env.settings.privacy);
    assert_eq!(privacy(&mut cx), PrivacyMode::Standard);

    click_on(&mut cx, "privacy-strict-btn");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.privacy, PrivacyMode::HipaaStrict);
        assert!(app.env.settings.privacy_chosen);
        assert_persisted(app);
    });

    // Asking for Standard does not switch by itself.
    click_on(&mut cx, "privacy-standard-btn");
    assert_eq!(privacy(&mut cx), PrivacyMode::HipaaStrict);
    // "Keep strict" sits right of the confirm button and dismisses it.
    draw(&mut cx);
    let confirm = cx.debug_bounds("privacy-downgrade-confirm").unwrap();
    let at = point(confirm.right() + px(40.), confirm.center().y);
    cx.simulate_click(at, Modifiers::none());
    draw(&mut cx);
    assert!(cx.debug_bounds("privacy-downgrade-confirm").is_none());
    assert_eq!(privacy(&mut cx), PrivacyMode::HipaaStrict);

    click_on(&mut cx, "privacy-standard-btn");
    click_on(&mut cx, "privacy-downgrade-confirm");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.env.settings.privacy, PrivacyMode::Standard);
        assert_persisted(app);
    });
    // Choosing Standard again asks nothing.
    click_on(&mut cx, "privacy-standard-btn");
    draw(&mut cx);
    assert!(cx.debug_bounds("privacy-downgrade-confirm").is_none());
}

#[gpui_kit::test]
fn result_memory_and_idle_close_are_validated_and_applied(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let seen = sweep_page(&mut cx, &app, SettingsPage::Privacy, 1000.);
    for what in [
        "mem=128;",
        "mem=512;",
        "mem=1024;",
        "mem=2048;",
        "idle=0;",
        "idle=10;",
        "idle=60;",
        "idle=240;",
        "note=Results keep up to 512 MB",
    ] {
        has(&seen, what);
    }

    // The custom box: Apply appears once it differs, and validates.
    let input = app.read_with(&cx, |app, _| app.settings_form.inputs()[1].clone());
    for (typed, note, kept) in [
        ("8", "Pick between 32 MB", 256),
        ("plenty", "Enter a whole number", 256),
        ("700 MB", "Results keep up to 700 MB", 700),
    ] {
        app.update(&mut cx, |app, _| {
            app.settings_note.clear();
            app.env.settings.results_memory_mb = 256;
        });
        type_into(&mut cx, &app, &input, typed);
        let seen = sweep(
            &mut cx,
            &app,
            &[(385., 820., 22.)],
            (200., 900., 16.),
            &|app, _| {
                format!(
                    "{}|{}",
                    app.settings_note.starts_with(note),
                    app.env.settings.results_memory_mb,
                )
            },
            // A preset click rewrites the box, so the text is typed again.
            &|app, window, cx| {
                app.settings_note.clear();
                app.env.settings.results_memory_mb = 256;
                input.update(cx, |input, cx| {
                    input.set_value(typed.to_string(), window, cx)
                });
            },
        );
        has(&seen, &format!("true|{kept}"));
    }
}

#[gpui_kit::test]
fn help_page_writes_diagnostics_and_copies_an_issue_template(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let seen = sweep_page(&mut cx, &app, SettingsPage::Help, 1200.);
    has(&seen, "note=Wrote sanitized diagnostics");
    has(&seen, "note=Copied secret-free GitHub issue template");
    let bundle = dir
        .path()
        .join("data/diagnostics/nexql-diagnostics-latest.json");
    assert!(bundle.is_file());

    // A data folder that cannot be written says why.
    std::fs::remove_dir_all(bundle.parent().unwrap()).unwrap();
    std::fs::write(bundle.parent().unwrap(), "a file in the way").unwrap();
    app.update(&mut cx, |app, _| app.settings_note.clear());
    let seen = sweep_page(&mut cx, &app, SettingsPage::Help, 1200.);
    has(&seen, "note=Diagnostics bundle failed");
}

/// A settings page with a real hub listening on a socket in `dir`.
#[cfg(unix)]
fn open_hub(cx: &mut TestAppContext, dir: &Path) -> (App, VisualTestContext, std::path::PathBuf) {
    use std::os::unix::fs::MetadataExt as _;
    let (app, mut cx) = open_app(cx, dir, "", true, store());
    // Wide, so that a long command line has room.
    cx.simulate_resize(size(px(3000.), px(1200.)));
    show_page(&mut cx, &app, SettingsPage::Integrations);
    let socket = dir.join("hub.sock");
    let allowlist = app.read_with(&cx, |app, _| app.env.allowlist.clone());
    let runtime = app.read_with(&cx, |app, _| app.env.runtime.clone());
    let factory: nexql_hub::BackendFactory = Arc::new(|_| unreachable!("nobody is served"));
    let uid = std::fs::metadata(dir).unwrap().uid();
    let hub = {
        let _guard = runtime.enter();
        nexql_hub::McpHubServer::bind(&socket, uid, allowlist, factory).unwrap()
    };
    app.update(&mut cx, |app, cx| {
        app.env.hub = Some(Arc::new(hub));
        cx.notify();
    });
    (app, cx, socket)
}

#[cfg(unix)]
fn client_line(app: &NexqlDesktopApp, _: &gpui_kit::App) -> String {
    let approved = app.env.allowlist.approved();
    format!(
        "pending={};approved={};control={};copied={:?};",
        app.env.allowlist.pending().len(),
        approved.len(),
        approved.iter().any(|k| app.env.allowlist.may_control(k)),
        app.settings_form.copied,
    )
}

/// The buttons of the client rows, at the right of the column.
const CLIENT_BUTTONS: &[Span] = &[(1700., 2060., 24.)];

/// A client with a short command line: `python3`, where there is one.
#[cfg(unix)]
struct Client(std::process::Child);

#[cfg(unix)]
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_waiting_mcp_client_is_approved_or_dismissed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx, socket) = open_hub(cx, dir.path());
    std::fs::write(
        dir.path().join("c.py"),
        "import socket, time\ns = socket.socket(socket.AF_UNIX)\ns.connect('hub.sock')\ntime.sleep(60)\n",
    )
    .unwrap();
    let connect = || {
        std::process::Command::new("python3")
            .current_dir(dir.path())
            .args(["-I", "c.py"])
            .spawn()
            .map(Client)
    };
    assert!(socket.exists());
    let Ok(_client) = connect() else {
        eprintln!("skipped: python3 is not installed");
        return;
    };
    wait_until(&mut cx, &app, "a waiting client", |app, _| {
        !app.env.allowlist.pending().is_empty()
    });
    let allowlist = app.read_with(&cx, |app, _| app.env.allowlist.clone());
    let key = allowlist.pending()[0].key.clone();
    app.update(&mut cx, |_, cx| cx.notify());
    let seen = sweep(
        &mut cx,
        &app,
        CLIENT_BUTTONS,
        (200., 800., 16.),
        &client_line,
        &|app, _, _| {
            app.settings_form.copied = None;
        },
    );
    // One of the two buttons answered the request; approving lists it.
    has(&seen, "pending=0");
    assert!(
        allowlist.is_approved(&key) || allowlist.pending().is_empty(),
        "{seen:#?}"
    );
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_client_with_a_long_path_can_still_be_approved(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx, socket) = open_hub(cx, dir.path());
    // This test binary: a long command line, as programs under node_modules have.
    let _client = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    wait_until(&mut cx, &app, "a waiting client", |app, _| {
        !app.env.allowlist.pending().is_empty()
    });
    app.update(&mut cx, |_, cx| cx.notify());
    let seen = sweep(
        &mut cx,
        &app,
        &[(1200., 2990., 24.)],
        (200., 1100., 16.),
        &client_line,
        &|app, _, _| {
            app.settings_form.copied = None;
        },
    );
    has(&seen, "pending=0");
}

#[cfg(unix)]
#[gpui_kit::test]
fn approved_mcp_clients_can_be_revoked_and_given_control(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx, _socket) = open_hub(cx, dir.path());
    let allowlist = app.read_with(&cx, |app, _| app.env.allowlist.clone());
    let key = "/usr/bin/editor".to_string();
    allowlist.approve(key.clone());
    app.update(&mut cx, |_, cx| cx.notify());
    let ys = (200., 800., 16.);

    let again = key.clone();
    let seen = sweep(
        &mut cx,
        &app,
        CLIENT_BUTTONS,
        ys,
        &client_line,
        &move |app, _, _| {
            app.settings_form.copied = None;
            app.env.allowlist.stop_control(&again);
            app.env.allowlist.approve(again.clone());
        },
    );
    has(&seen, "approved=0");
    has(&seen, "control=true");
    has(&seen, "copied=Some(\"mcp\")");

    // With control given, the button takes it back.
    assert!(allowlist.allow_control(&key));
    app.update(&mut cx, |_, cx| cx.notify());
    let again = key.clone();
    let seen = sweep(
        &mut cx,
        &app,
        CLIENT_BUTTONS,
        ys,
        &client_line,
        &move |app, _, _| {
            app.settings_form.copied = None;
            app.env.allowlist.approve(again.clone());
            app.env.allowlist.allow_control(&again);
        },
    );
    has(&seen, "control=false");

    // Strict privacy offers no control at all.
    app.update(&mut cx, |app, cx| {
        app.env.settings.privacy = PrivacyMode::HipaaStrict;
        app.env.allowlist.stop_all_control();
        cx.notify();
    });
    let again = key.clone();
    let seen = sweep(
        &mut cx,
        &app,
        CLIENT_BUTTONS,
        ys,
        &client_line,
        &move |app, _, _| {
            app.settings_form.copied = None;
            app.env.allowlist.approve(again.clone());
        },
    );
    assert!(
        !seen.iter().any(|s| s.contains("control=true")),
        "{seen:#?}"
    );
}

#[gpui_kit::test]
fn client_tools_folder_is_checked_saved_and_cleared(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let tools = dir.path().join("bin");
    std::fs::create_dir_all(&tools).unwrap();
    tall(&mut cx, 1200.);
    // Strict privacy keeps the download button off the network.
    app.update(&mut cx, |app, _| {
        app.env.settings.privacy = PrivacyMode::HipaaStrict;
        app.env.settings.privacy_chosen = true;
    });
    show_page(&mut cx, &app, SettingsPage::Integrations);
    let input = app.read_with(&cx, |app, _| app.settings_form.inputs()[2].clone());
    let observe = |app: &NexqlDesktopApp, _: &gpui_kit::App| {
        format!(
            "tools={:?};note={};",
            app.env.settings.pg_tools_dir, app.settings_note,
        )
    };
    let xs: &[Span] = &[(700., 1190., 24.)];
    let ys = (150., 600., 16.);
    let clear = |app: &mut NexqlDesktopApp, _: &mut Window, _: &mut Context<NexqlDesktopApp>| {
        app.settings_note.clear();
    };

    type_into(&mut cx, &app, &input, "/nonexistent/cov-settings");
    let seen = sweep(&mut cx, &app, xs, ys, &observe, &clear);
    has(&seen, "/nonexistent/cov-settings is not a folder.");

    let folder = tools.to_str().unwrap().to_string();
    type_into(&mut cx, &app, &input, &folder);
    let seen = sweep(&mut cx, &app, xs, ys, &observe, &|app, window, cx| {
        if app.env.settings.pg_tools_dir.is_some() {
            assert_persisted(app);
        }
        app.settings_note.clear();
        app.env.settings.pg_tools_dir = None;
        input.update(cx, |input, cx| input.set_value(folder.clone(), window, cx));
    });
    has(&seen, "Looking for psql / pg_dump in");
    has(&seen, &format!("tools={:?};", Some(&folder)));
    app.update(&mut cx, |app, _| {
        app.env.settings.pg_tools_dir = Some(folder.clone());
    });

    // Another window's change refills the fields.
    app.update_in(&mut cx, |app, window, cx| {
        let old = app.env.settings.clone();
        app.env.settings.pg_tools_dir = Some("/elsewhere".into());
        app.env.settings.results_memory_mb = 999;
        app.sync_settings_form(&old, window, cx);
    });
    app.read_with(&cx, |app, cx| {
        let inputs = app.settings_form.inputs();
        assert_eq!(app.form_value(&inputs[2], cx), "/elsewhere");
        assert_eq!(app.form_value(&inputs[1], cx), "999");
    });

    // Clear goes back to PATH.
    let seen = sweep(&mut cx, &app, xs, ys, &observe, &clear);
    has(&seen, "Using psql / pg_dump from PATH");
}

#[gpui_kit::test]
fn client_tools_download_is_blocked_in_strict_mode_and_offered_where_missing(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update(&mut cx, |app, cx| {
        app.env.settings.privacy = PrivacyMode::HipaaStrict;
        assert!(
            app.pg_tools_download_blocked()
                .unwrap()
                .contains("HIPAA-strict")
        );
        assert!(app.render_missing_pg_tool("cov", &["psql"], cx).is_none());
        app.note_missing_pg_tool("psql", Some(17));
        assert!(app.render_missing_pg_tool("cov", &["psql"], cx).is_some());
        assert!(
            app.render_missing_pg_tool("cov", &["pg_dump"], cx)
                .is_none()
        );
        app.start_pg_tools_download(Some(17), cx);
        assert!(matches!(
            &app.settings_form.tools_fetch,
            ToolsFetch::Failed(why) if why.contains("HIPAA-strict")
        ));
        // A failure is shown where any tool is wanted.
        assert!(
            app.render_missing_pg_tool("cov", &["pg_dump"], cx)
                .is_some()
        );
    });
    // Each state of a download draws on the settings page.
    tall(&mut cx, 1200.);
    for state in [
        ToolsFetch::Running {
            label: "tools".into(),
            received: 1 << 20,
            total: Some(2 << 20),
        },
        ToolsFetch::Running {
            label: "tools".into(),
            received: 1 << 20,
            total: None,
        },
        ToolsFetch::Done("installed".into()),
        ToolsFetch::Failed("no".into()),
    ] {
        app.update(&mut cx, |app, cx| {
            app.settings_form.tools_fetch = state;
            cx.notify();
        });
        show_page(&mut cx, &app, SettingsPage::Integrations);
    }
    // A download under way is not started twice.
    app.update(&mut cx, |app, cx| {
        app.settings_form.tools_fetch = ToolsFetch::Running {
            label: "first".into(),
            received: 0,
            total: None,
        };
        app.start_pg_tools_download(None, cx);
        assert!(matches!(
            &app.settings_form.tools_fetch,
            ToolsFetch::Running { label, .. } if label == "first"
        ));
        assert_eq!(app.connected_server_major(), None);
    });
}

fn profiles_config() -> String {
    format!(
        "default_profile = \"cov_settings_a\"\n\n\
         [profiles.cov_settings_a]\n{DEAD}dbname = \"shop\"\nfolder = \"prod/eu\"\naccess_mode = \"write\"\n\n\
         [profiles.cov_settings_b]\nurl = \"postgres://nobody@127.0.0.1:1/x?sslmode=require\"\naccess_mode = \"admin\"\n\n\
         [profiles.cov_settings_c]\nport = 1\n"
    )
}

#[gpui_kit::test]
fn connections_page_edits_tests_defaults_and_deletes_profiles(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = profiles_config();
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    let path = dir.path().join("config/config.toml");
    tall(&mut cx, 1100.);
    app.update_in(&mut cx, |app, _, cx| {
        app.disconnect(cx);
        app.ws.profile = None;
    });
    show_page(&mut cx, &app, SettingsPage::Connections);
    let seen = sweep(
        &mut cx,
        &app,
        &[LEFT, (700., 1190., 22.)],
        (100., 700., 16.),
        &|app, _| {
            let tests: BTreeSet<&String> = app.profile_tests.keys().collect();
            format!(
                "default={:?};names={:?};form={}:{:?};tests={tests:?};profile={:?};rail={:?};",
                app.config.default_profile,
                app.profile_names,
                app.conn_form.open,
                app.conn_form.editing_profile,
                app.ws.profile,
                app.active_rail,
            )
        },
        &move |app, _, cx| {
            app.close_connection_form(cx);
            app.profile_tests.clear();
            app.disconnect(cx);
            app.ws.profile = None;
            std::fs::write(&path, &config).unwrap();
            app.reload_profiles();
            app.active_rail = RailSection::Settings;
        },
    );
    for what in [
        "default=Some(\"cov_settings_b\")",
        "form=true:Some(\"cov_settings_a\")",
        "form=true:None",
        "tests={\"cov_settings_a\"}",
        "profile=Some(\"cov_settings_a\")",
        // Deleting leaves the other two.
        "names=[\"cov_settings_b\", \"cov_settings_c\"]",
    ] {
        has(&seen, what);
    }
}

#[gpui_kit::test]
fn testing_a_saved_profile_reports_success_and_failure(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let live = pg();
    let mut config = format!("[profiles.cov_settings_dead]\n{DEAD}");
    if let Some(pg) = &live {
        config.push_str(&format!(
            "\n[profiles.cov_settings_ok]\nurl = \"{}\"\n",
            pg.url
        ));
    }
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    tall(&mut cx, 1100.);
    app.update(&mut cx, |app, cx| {
        app.test_saved_profile("cov_settings_missing", cx);
        assert!(app.profile_tests.is_empty());
        app.test_saved_profile("cov_settings_dead", cx);
        // Asking again while it runs changes nothing.
        app.test_saved_profile("cov_settings_dead", cx);
    });
    show_page(&mut cx, &app, SettingsPage::Connections);
    wait_until(&mut cx, &app, "the failed test", |app, _| {
        matches!(
            app.profile_tests.get("cov_settings_dead"),
            Some(ProfileTest::Failed(_))
        )
    });
    draw(&mut cx);
    if live.is_some() {
        app.update(&mut cx, |app, cx| {
            app.test_saved_profile("cov_settings_ok", cx)
        });
        wait_until(&mut cx, &app, "the passing test", |app, _| {
            matches!(
                app.profile_tests.get("cov_settings_ok"),
                Some(ProfileTest::Passed(msg)) if msg.starts_with("Connected in")
            )
        });
        draw(&mut cx);
    }
    // An unreadable config is reported rather than ignored.
    std::fs::write(dir.path().join("config/config.toml"), "[profiles").unwrap();
    app.update(&mut cx, |app, cx| {
        app.profile_tests.clear();
        app.test_saved_profile("cov_settings_dead", cx);
        assert!(matches!(
            app.profile_tests.get("cov_settings_dead"),
            Some(ProfileTest::Failed(_))
        ));
        app.reload_profiles();
        assert!(app.profile_names.is_empty());
        assert!(app.messages.iter().any(|m| m.contains("Could not load")));
    });
}

/// Puts text in the named fields of the connection form.
fn fill(cx: &mut VisualTestContext, app: &App, fields: &[(&str, &str)]) {
    for (field, value) in fields {
        let input = app.read_with(cx, |app, _| {
            let f = &app.conn_form;
            match *field {
                "url" => f.url_paste_input.clone(),
                "name" => f.name_input.clone(),
                "folder" => f.group_input.clone(),
                "tags" => f.tags_input.clone(),
                "host" => f.host_input.clone(),
                "port" => f.port_input.clone(),
                "database" => f.database_input.clone(),
                "user" => f.username_input.clone(),
                "password" => f.password_input.clone(),
                "region" => f.aws_region_input.clone(),
                "aws_profile" => f.aws_profile_input.clone(),
                "rootcert" => f.sslrootcert_input.clone(),
                "cert" => f.sslcert_input.clone(),
                "key" => f.sslkey_input.clone(),
                "ssh_host" => f.ssh_host_input.clone(),
                "ssh_port" => f.ssh_port_input.clone(),
                "ssh_user" => f.ssh_user_input.clone(),
                "ssh_key" => f.ssh_key_input.clone(),
                "ssh_jump" => f.ssh_jump_input.clone(),
                "proxy_host" => f.proxy_host_input.clone(),
                "proxy_port" => f.proxy_port_input.clone(),
                "proxy_user" => f.proxy_user_input.clone(),
                "proxy_password" => f.proxy_password_input.clone(),
                "max_rows" => f.max_rows_input.clone(),
                "timeout" => f.statement_timeout_input.clone(),
                other => panic!("unknown field {other}"),
            }
        });
        type_into(cx, app, &input, value);
    }
}

fn open_new_form(cx: &mut VisualTestContext, app: &App, fields: &[(&str, &str)]) {
    app.update_in(cx, |app, window, cx| {
        app.open_new_connection_form(window, cx)
    });
    fill(cx, app, fields);
}

#[gpui_kit::test]
fn connection_form_refuses_what_it_cannot_save(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    type Tweak = fn(&mut NexqlDesktopApp);
    let none: Tweak = |_| {};
    let ssh: Tweak = |a| a.conn_form.ssh_enabled = true;
    let proxy: Tweak = |a| a.conn_form.proxy_enabled = true;
    let http: Tweak = |a| {
        a.conn_form.proxy_enabled = true;
        a.conn_form.proxy_kind = "http".into();
    };
    let aws: Tweak = |a| a.conn_form.sign_in = SignIn::AwsIam;
    let aws_tls: Tweak = |a| {
        a.conn_form.sign_in = SignIn::AwsIam;
        a.conn_form.sslmode = "require".into();
    };
    let ok = [("name", "n"), ("host", "h")];
    #[allow(clippy::type_complexity)]
    let cases: Vec<(Tweak, Vec<(&str, &str)>, &str)> = vec![
        (none, vec![("host", "h")], "Connection Name is required"),
        (none, vec![("name", "n")], "Host is required"),
        (none, vec![("port", "pg")], "must be a number"),
        (none, vec![("port", "0")], "Port must be greater than 0"),
        (none, vec![("cert", "/c.crt")], "must be provided together"),
        (ssh, vec![], "SSH Host is required"),
        (
            ssh,
            vec![("ssh_host", "b"), ("ssh_port", "x")],
            "SSH Port \"x\" is invalid",
        ),
        (proxy, vec![], "Proxy Host is required"),
        (proxy, vec![("proxy_host", "a b")], "cannot contain spaces"),
        (
            proxy,
            vec![("proxy_host", "p"), ("proxy_port", "x")],
            "Proxy Port \"x\"",
        ),
        (
            proxy,
            vec![("proxy_host", "p"), ("proxy_port", "0")],
            "Proxy Port must be greater",
        ),
        (
            proxy,
            vec![("proxy_host", "p"), ("proxy_password", "s")],
            "Proxy User is required",
        ),
        (
            http,
            vec![("proxy_host", "p"), ("proxy_user", "a:b")],
            "cannot contain a colon",
        ),
        (none, vec![("max_rows", "-1")], "Max Rows \"-1\""),
        (
            none,
            vec![("timeout", "soon")],
            "Statement Timeout \"soon\"",
        ),
        (aws, vec![("user", "u")], ""),
        (aws_tls, vec![], "User is required"),
    ];
    for (tweak, fields, expected) in cases {
        let skip_ok = matches!(expected, "Connection Name is required" | "Host is required");
        let mut all: Vec<(&str, &str)> = if skip_ok { Vec::new() } else { ok.to_vec() };
        all.extend(fields.iter().copied());
        open_new_form(&mut cx, &app, &all);
        app.update(&mut cx, |app, cx| {
            tweak(app);
            let Err(why) = app.build_profile_from_form(cx) else {
                panic!("accepted a form that should say {expected:?}");
            };
            assert!(why.contains(expected), "{why:?} for {expected:?}");
            // Save and Test show the reason and start nothing.
            app.save_connection_form(cx);
            assert_eq!(app.conn_form.status_message, Some((true, why.clone())));
            app.test_connection_form(cx);
            assert!(!app.conn_form.saving && !app.conn_form.testing);
        });
        draw(&mut cx);
    }
    assert!(!dir.path().join("config/config.toml").exists());
}

#[gpui_kit::test]
fn connection_form_builds_the_profile_it_shows(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    open_new_form(
        &mut cx,
        &app,
        &[
            ("name", "cov_full"),
            ("host", "db.abc.eu-west-1.rds.amazonaws.com"),
            ("port", ""),
            ("database", "shop"),
            ("user", "app"),
            ("folder", "prod/eu"),
            ("tags", "a, b"),
            ("rootcert", "/ca"),
            ("cert", "/c"),
            ("key", "/k"),
            ("ssh_host", "bastion"),
            ("ssh_port", ""),
            ("ssh_user", "me"),
            ("ssh_key", "/id"),
            ("ssh_jump", "j:22"),
            ("proxy_host", "proxy"),
            ("proxy_port", "3128"),
            ("proxy_user", "pu"),
            ("proxy_password", "pp"),
            ("max_rows", "500"),
            ("timeout", "3000"),
        ],
    );
    app.update(&mut cx, |app, cx| {
        let f = &mut app.conn_form;
        f.ssh_enabled = true;
        f.proxy_enabled = true;
        f.proxy_kind = "http".into();
        f.sign_in = SignIn::AwsIam;
        f.sslmode = "verify-full".into();
        f.environment = "staging".into();
        f.pooler_mode = "transaction".into();
        f.access_mode = "read".into();
        let p = app.build_profile_from_form(cx).ok().unwrap();
        assert_eq!(p.name, "cov_full");
        assert_eq!(p.profile.port, Some(5432));
        assert_eq!(p.profile.access_mode.as_deref(), Some("read"));
        assert_eq!(p.profile.max_rows, Some(500));
        assert_eq!(p.profile.statement_timeout_ms, Some(3000));
        assert_eq!(p.profile.folder.as_deref(), Some("prod/eu"));
        assert_eq!(p.profile.tags, ["a", "b"]);
        assert!(
            p.profile
                .password_command
                .unwrap()
                .contains("--region eu-west-1")
        );
        assert_eq!(p.password, None);
        assert_eq!(p.proxy_password.as_deref(), Some("pp"));
        let ssh = p.desktop.ssh.unwrap();
        assert_eq!((ssh.host.as_str(), ssh.port), ("bastion", Some(22)));
        let proxy = p.desktop.proxy.unwrap();
        assert_eq!((proxy.kind.as_str(), proxy.port), ("http", Some(3128)));
        assert_eq!(p.desktop.environment.as_deref(), Some("staging"));
        assert_eq!(p.desktop.pooler_mode.as_deref(), Some("transaction"));

        // A custom command is kept as it was written.
        app.conn_form.sign_in = SignIn::Custom;
        app.conn_form.custom_password_command = Some("vault read".into());
        let p = app.build_profile_from_form(cx).ok().unwrap();
        assert_eq!(p.profile.password_command.as_deref(), Some("vault read"));
    });
}

#[gpui_kit::test]
fn pasting_a_url_fills_the_connection_form(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let apply = |cx: &mut VisualTestContext, url: &str| {
        open_new_form(cx, &app, &[("url", url)]);
        app.update_in(cx, |app, window, cx| app.apply_url_to_form(window, cx));
        app.read_with(cx, |app, _| app.conn_form.status_message.clone().unwrap())
    };
    let (error, message) = apply(&mut cx, "");
    assert!(error && message.contains("Paste a postgres"));
    let (error, message) = apply(&mut cx, "mysql://x");
    assert!(error && message.starts_with("Invalid URL"), "{message}");

    let (error, _) = apply(
        &mut cx,
        "postgresql://bob:secret@db.example:6543/shop?sslmode=require",
    );
    assert!(!error);
    app.read_with(&cx, |app, cx| {
        let f = &app.conn_form;
        assert_eq!(app.form_value(&f.host_input, cx), "db.example");
        assert_eq!(app.form_value(&f.port_input, cx), "6543");
        assert_eq!(app.form_value(&f.database_input, cx), "shop");
        assert_eq!(app.form_value(&f.username_input, cx), "bob");
        assert_eq!(app.form_value(&f.password_input, cx), "secret");
        assert_eq!(app.form_value(&f.name_input, cx), "shop");
        assert_eq!(f.sslmode, "require");
        assert!(f.ssl_section_open);
    });
}

#[gpui_kit::test]
fn assistant_prefill_takes_plain_details_only(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    open_new_form(&mut cx, &app, &[]);
    app.update_in(&mut cx, |app, window, cx| {
        let filled = app.prefill_connection_form(
            &serde_json::json!({
                "platform": "neon", "name": "n", "folder": "f", "tags": "t",
                "host": "h", "port": 6000, "database": "d", "user": "u",
                "ssh_host": "s", "ssh_port": 2222, "ssh_user": "su", "ssh_jump": "j",
                "environment": "Production", "access_mode": "admin",
                "password": "nope", "sslmode": "disable",
            }),
            window,
            cx,
        );
        for field in [
            "platform",
            "name",
            "host",
            "port",
            "database",
            "user",
            "ssh_host",
            "environment",
        ] {
            assert!(filled.contains(&field), "{field} not in {filled:?}");
        }
        assert!(!filled.contains(&"access_mode") && !filled.contains(&"password"));
        assert_eq!(app.conn_form.environment, "production");
        assert_ne!(app.conn_form.access_mode, "admin");
        assert_eq!(app.form_value(&app.conn_form.password_input, cx), "");
        assert_eq!(app.form_value(&app.conn_form.port_input, cx), "6000");
    });
    for preset in PlatformPreset::ALL {
        app.update_in(&mut cx, |app, window, cx| {
            app.apply_platform_preset(preset, window, cx);
            assert_eq!(
                app.form_value(&app.conn_form.port_input, cx),
                preset.default_port().to_string()
            );
            assert_eq!(app.conn_form.sslmode, preset.default_sslmode());
        });
        draw(&mut cx);
    }
}

#[gpui_kit::test]
fn editing_a_profile_shows_it_and_saves_the_changes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = "[profiles.cov_edit]\nurl = \"postgres://u@127.0.0.1:1/urldb?sslmode=require\"\n\
                  access_mode = \"READ\"\nmax_rows = 10\nstatement_timeout_ms = 20\ntags = [\"x\"]\n\
                  sslrootcert = \"/ca\"\nfolder = \"prod/eu\"\n\n\
                  [profiles.cov_edit.desktop]\nenvironment = \"staging\"\npooler_mode = \"session\"\n\n\
                  [profiles.cov_edit.desktop.ssh]\nhost = \"bastion\"\nuser = \"me\"\n\n\
                  [profiles.cov_edit.desktop.proxy]\nkind = \"http\"\nhost = \"px\"\nport = 8080\n\n\
                  [profiles.cov_other]\nhost = \"127.0.0.1\"\nport = 1\nfolder = \"prod/us\"\n\
                  password_command = \"vault read\"\n";
    let (app, mut cx) = open_app(cx, dir.path(), config, true, store());
    app.update_in(&mut cx, |app, window, cx| {
        app.disconnect(cx);
        app.open_connection_editor_for("cov_missing", window, cx);
        app.open_connection_editor_for("cov_edit", window, cx);
    });
    app.read_with(&cx, |app, cx| {
        let f = &app.conn_form;
        assert_eq!(f.editing_profile.as_deref(), Some("cov_edit"));
        assert_eq!(app.form_value(&f.host_input, cx), "127.0.0.1");
        assert_eq!(app.form_value(&f.database_input, cx), "urldb");
        assert_eq!(f.access_mode, "read");
        assert_eq!(f.sslmode, "require");
        assert_eq!(app.form_value(&f.max_rows_input, cx), "10");
        assert!(f.ssl_section_open && f.limits_section_open);
    });
    tall(&mut cx, 1800.);

    // Another profile's custom sign-in is offered and kept.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_connection_editor_for("cov_other", window, cx);
        assert_eq!(app.conn_form.sign_in, SignIn::Custom);
        assert!(!app.conn_form.ssh_enabled && !app.conn_form.proxy_enabled);
        app.open_connection_editor_for("cov_edit", window, cx);
    });
    draw(&mut cx);
    fill(&mut cx, &app, &[("database", "changed"), ("max_rows", "")]);
    app.update(&mut cx, |app, cx| app.save_connection_form(cx));
    wait_until(&mut cx, &app, "the save", |app, _| !app.conn_form.saving);
    app.read_with(&cx, |app, _| {
        assert!(!app.conn_form.open, "{:?}", app.conn_form.status_message);
        assert_eq!(app.settings_note, "Updated \"cov_edit\".");
        assert_eq!(
            app.config.profiles["cov_edit"].dbname.as_deref(),
            Some("changed")
        );
        assert_eq!(app.config.profiles["cov_edit"].url, None);
    });

    // A new connection may not take a name in use.
    open_new_form(&mut cx, &app, &[("name", "cov_edit"), ("host", "h")]);
    app.update(&mut cx, |app, cx| {
        app.save_connection_form(cx);
        assert!(
            app.conn_form
                .status_message
                .as_ref()
                .unwrap()
                .1
                .contains("already exists")
        );
    });

    // A new one is added, written without a password, and connected.
    open_new_form(
        &mut cx,
        &app,
        &[("name", "cov_new"), ("host", "127.0.0.1"), ("port", "1")],
    );
    app.update(&mut cx, |app, cx| app.save_connection_form(cx));
    // The earlier profile may have been refused already.
    wait_until(&mut cx, &app, "the refused connection", |app, _| {
        app.ws.profile.as_deref() == Some("cov_new") && matches!(app.ws.conn, ConnState::Failed(_))
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.settings_note, "Added \"cov_new\".");
        assert_eq!(app.ws.profile.as_deref(), Some("cov_new"));
        assert!(app.profile_names.contains(&"cov_new".to_string()));
    });

    // A config that cannot be written keeps the form open with the reason.
    let path = dir.path().join("config/config.toml");
    let saved = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, "[profiles").unwrap();
    open_new_form(&mut cx, &app, &[("name", "cov_broken"), ("host", "h")]);
    app.update(&mut cx, |app, cx| app.save_connection_form(cx));
    wait_until(&mut cx, &app, "the failed save", |app, _| {
        !app.conn_form.saving
    });
    app.update(&mut cx, |app, cx| {
        assert!(app.conn_form.open);
        assert!(app.conn_form.status_message.as_ref().unwrap().0);
        app.set_default_connection_profile("cov_edit", cx);
        assert!(app.settings_note.starts_with("Could not set default"));
        app.delete_connection_profile("cov_edit", cx);
        assert!(app.settings_note.starts_with("Could not delete"));
    });
    std::fs::write(&path, saved).unwrap();

    app.update(&mut cx, |app, _| app.reload_profiles());
    app.update_in(&mut cx, |app, window, cx| {
        app.set_default_connection_profile("cov_edit", cx);
        assert_eq!(app.config.default_profile.as_deref(), Some("cov_edit"));
        app.open_connection_editor_for("cov_edit", window, cx);
        assert!(app.delete_connection_profile("cov_edit", cx));
        assert!(!app.conn_form.open);
        assert_eq!(app.settings_note, "Deleted connection \"cov_edit\".");
        assert!(!app.profile_names.contains(&"cov_edit".to_string()));
        assert!(app.delete_connection_profile("cov_edit", cx));
        assert!(app.settings_note.contains("was not found"));
    });
}

/// Every part of the form that a click can change.
fn form_line(app: &NexqlDesktopApp, cx: &gpui_kit::App) -> String {
    let f = &app.conn_form;
    format!(
        "open={};preset={:?};signin={:?};env={};access={};pooler={};ssl={};ssh={};proxy={}:{};\
         folds={}{}{}{};folder={};port={};testing={};saving={};status={:?};",
        f.open,
        f.preset,
        f.sign_in,
        f.environment,
        f.access_mode,
        f.pooler_mode,
        f.sslmode,
        f.ssh_enabled,
        f.proxy_enabled,
        f.proxy_kind,
        u8::from(f.ssl_section_open),
        u8::from(f.ssh_section_open),
        u8::from(f.proxy_section_open),
        u8::from(f.limits_section_open),
        app.form_value(&f.group_input, cx),
        app.form_value(&f.port_input, cx),
        f.testing,
        f.saving,
        f.status_message,
    )
}

#[gpui_kit::test]
fn every_control_of_the_connection_editor_changes_the_form(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = "[profiles.cov_folders]\nhost = \"127.0.0.1\"\nport = 1\nfolder = \"prod/eu\"\n";
    let (app, mut cx) = open_app(cx, dir.path(), config, true, store());
    tall(&mut cx, 1900.);
    // Everything unfolded, on a platform that offers a pooler.
    let reset =
        |app: &mut NexqlDesktopApp, window: &mut Window, cx: &mut Context<NexqlDesktopApp>| {
            app.open_new_connection_form(window, cx);
            app.apply_platform_preset(PlatformPreset::Neon, window, cx);
            app.conn_form.ssl_section_open = true;
            app.conn_form.ssh_section_open = true;
            app.conn_form.proxy_section_open = true;
            app.conn_form.limits_section_open = true;
            app.conn_form.ssh_enabled = true;
            app.conn_form.proxy_enabled = true;
        };
    app.update_in(&mut cx, |app, window, cx| reset(app, window, cx));
    let seen = sweep(
        &mut cx,
        &app,
        &[(330., 985., 26.)],
        (100., 1800., 16.),
        &form_line,
        &reset,
    );
    for what in [
        "open=false",
        "preset=Vanilla",
        "preset=Yugabyte;",
        "preset=AzureFlexible",
        "signin=AwsIam",
        "signin=AzureEntra",
        "signin=GoogleIam",
        "env=production",
        "access=read",
        "access=admin",
        "pooler=transaction",
        "ssl=verify-full",
        "ssl=disable",
        "ssh=false",
        "proxy=false",
        "proxy=true:http",
        "folds=0111",
        "folds=1011",
        "folds=1101",
        "folds=1110",
        "folder=prod;",
        "folder=prod/eu",
        // Fill fields and Save with nothing typed say what is missing.
        "Paste a postgres",
        "Connection Name is required",
    ] {
        has(&seen, what);
    }

    // The password and cloud hints, editing with a saved proxy password, and
    // the busy footer all draw.
    for sign_in in [
        SignIn::Password,
        SignIn::AwsIam,
        SignIn::GoogleIam,
        SignIn::Custom,
    ] {
        app.update(&mut cx, |app, cx| {
            app.conn_form.sign_in = sign_in;
            app.conn_form.ssh_enabled = false;
            app.conn_form.editing_profile = Some("cov_folders".into());
            app.conn_form.proxy_credential_provider = Some("keyring".into());
            app.conn_form.testing = true;
            app.conn_form.saving = sign_in == SignIn::Custom;
            app.conn_form.status_message = Some((false, "ok".into()));
            cx.notify();
        });
        draw(&mut cx);
    }
}

#[gpui_kit::test]
fn testing_the_form_connects_or_explains(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    open_new_form(
        &mut cx,
        &app,
        &[("name", "cov_test"), ("host", "127.0.0.1"), ("port", "1")],
    );
    app.update(&mut cx, |app, cx| app.test_connection_form(cx));
    wait_until(&mut cx, &app, "the refusal", |app, _| {
        !app.conn_form.testing
    });
    app.read_with(&cx, |app, _| {
        assert!(app.conn_form.status_message.as_ref().unwrap().0);
    });
    let Some(pg) = pg() else {
        return;
    };
    let port = pg.port.to_string();
    open_new_form(
        &mut cx,
        &app,
        &[
            ("name", "cov_test"),
            ("host", &pg.host),
            ("port", &port),
            ("user", &pg.user),
            ("database", &pg.database),
            ("password", "unused-with-trust"),
        ],
    );
    app.update(&mut cx, |app, cx| {
        app.conn_form.sslmode = "disable".into();
        app.test_connection_form(cx);
    });
    wait_until(&mut cx, &app, "the test", |app, _| !app.conn_form.testing);
    app.read_with(&cx, |app, _| {
        let (error, message) = app.conn_form.status_message.clone().unwrap();
        assert!(!error && message.starts_with("Connected in"), "{message}");
    });
    // Testing saves nothing.
    assert!(!dir.path().join("config/config.toml").exists());
}

#[gpui_kit::test]
fn update_card_follows_the_state_of_the_update(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let event = |cx: &mut VisualTestContext, event: UpdateEvent| {
        app.update(cx, |app, cx| app.on_update_event(event, cx));
        draw(cx);
    };
    let line = |cx: &mut VisualTestContext| app.read_with(cx, |app, _| app.update_status_line());
    let set = |cx: &mut VisualTestContext, state: UpdateState| {
        app.update(cx, |app, cx| {
            app.update = state;
            app.update_dismissed = None;
            cx.notify();
        });
        draw(cx);
    };

    // Nothing newer: idle again, and a manual check says so.
    set(&mut cx, UpdateState::Checking);
    assert!(line(&mut cx).contains("Checking"));
    event(
        &mut cx,
        UpdateEvent::Checked {
            manual: true,
            result: Ok(None),
        },
    );
    assert!(line(&mut cx).starts_with("NexQL "));
    set(&mut cx, UpdateState::Checking);
    event(
        &mut cx,
        UpdateEvent::Checked {
            manual: true,
            result: Err("offline".into()),
        },
    );
    event(
        &mut cx,
        UpdateEvent::Checked {
            manual: false,
            result: Err("offline".into()),
        },
    );
    app.read_with(&cx, |app, _| {
        assert!(matches!(app.update, UpdateState::Idle));
        assert!(
            app.messages
                .iter()
                .any(|m| m.contains("Update check failed"))
        );
    });

    event(
        &mut cx,
        UpdateEvent::Checked {
            manual: false,
            result: Ok(Some(release("9.0.0"))),
        },
    );
    assert_eq!(line(&mut cx), "9.0.0 is available");
    // A newer release replaces the card.
    event(
        &mut cx,
        UpdateEvent::Checked {
            manual: false,
            result: Ok(Some(release("9.1.0"))),
        },
    );
    assert_eq!(line(&mut cx), "9.1.0 is available");
    // A manual check of a known release does not go to the network.
    app.update(&mut cx, |app, cx| app.check_for_updates(true, cx));
    assert_eq!(line(&mut cx), "9.1.0 is available");

    for support in [
        InstallSupport::Yes,
        InstallSupport::Unsigned,
        InstallSupport::No("Packaged".into()),
    ] {
        set(
            &mut cx,
            UpdateState::Available {
                info: release("9.1.0"),
                support,
            },
        );
    }
    // An install the app may not replace is not started.
    app.update(&mut cx, |app, cx| {
        app.start_update_install(cx);
        assert!(matches!(app.update, UpdateState::Available { .. }));
    });

    // This release has no build, so the download fails without the network.
    set(
        &mut cx,
        UpdateState::Available {
            info: release("9.1.0"),
            support: InstallSupport::Yes,
        },
    );
    app.update(&mut cx, |app, cx| app.start_update_install(cx));
    wait_until(&mut cx, &app, "the failed download", |app, _| {
        matches!(app.update, UpdateState::Failed { .. })
    });
    draw(&mut cx);
    assert!(line(&mut cx).starts_with("Update failed: this release has no build"));

    for total in [Some(4 << 20), None] {
        set(
            &mut cx,
            UpdateState::Downloading {
                info: release("9.1.0"),
                received: 0,
                total: None,
            },
        );
        event(
            &mut cx,
            UpdateEvent::Progress {
                received: 1 << 20,
                total,
            },
        );
        assert_eq!(line(&mut cx), "Downloading 9.1.0…");
    }
    event(&mut cx, UpdateEvent::Downloaded(Err("cut off".into())));
    assert_eq!(line(&mut cx), "Update failed: cut off");

    set(
        &mut cx,
        UpdateState::Downloading {
            info: release("9.1.0"),
            received: 0,
            total: None,
        },
    );
    // A downloaded file that is not an archive fails to install.
    let junk = dir.path().join("junk.tar.gz");
    std::fs::write(&junk, "not an archive").unwrap();
    app.update(&mut cx, |app, cx| {
        app.on_update_event(UpdateEvent::Downloaded(Ok(junk)), cx);
        assert_eq!(app.update_status_line(), "Installing 9.1.0…");
    });
    draw(&mut cx);
    wait_until(&mut cx, &app, "the failed install", |app, _| {
        matches!(app.update, UpdateState::Failed { .. })
    });

    set(
        &mut cx,
        UpdateState::Installing {
            info: release("9.1.0"),
        },
    );
    event(&mut cx, UpdateEvent::Installed(Err("read-only".into())));
    assert_eq!(line(&mut cx), "Update failed: read-only");
    set(
        &mut cx,
        UpdateState::Installing {
            info: release("9.1.0"),
        },
    );
    event(
        &mut cx,
        UpdateEvent::Installed(Ok(dir.path().join("nexql"))),
    );
    assert_eq!(line(&mut cx), "9.1.0 is installed. Restart to use it.");
    // Events that do not belong to the state are ignored.
    event(&mut cx, UpdateEvent::Downloaded(Err("late".into())));
    event(&mut cx, UpdateEvent::Installed(Err("late".into())));
    assert!(line(&mut cx).contains("is installed"));
}

#[gpui_kit::test]
fn update_card_buttons_dismiss_and_retry(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    tall(&mut cx, 800.);
    let failed = || UpdateState::Failed {
        info: release("9.1.0"),
        support: InstallSupport::Yes,
        error: "no".into(),
    };
    app.update(&mut cx, |app, cx| {
        app.update = failed();
        cx.notify();
    });
    let observe = |app: &NexqlDesktopApp, _: &gpui_kit::App| {
        format!("{}|{:?}", app.update_status_line(), app.update_dismissed)
    };
    // The card sits in the bottom right corner.
    let seen = sweep(
        &mut cx,
        &app,
        &[(900., 1298., 14.)],
        (640., 798., 10.),
        &observe,
        &move |app, _, _| {
            app.update = failed();
            app.update_dismissed = None;
        },
    );
    has(&seen, "Some(\"9.1.0\")");
    // "Try again" starts over, which fails for want of a build.
    assert!(
        seen.iter()
            .any(|s| s.contains("Downloading") || s.contains("no build")),
        "{seen:#?}"
    );

    // Restarting into a program that is not there says so and stays open.
    app.update_in(&mut cx, |app, window, cx| {
        app.update = UpdateState::Ready {
            version: "9.1.0".into(),
            exe: std::path::PathBuf::from("/nonexistent/cov-settings/nexql"),
        };
        app.restart_into_update(window, cx);
        app.update = UpdateState::Idle;
        app.relaunch_into_update(window, cx);
    });
}

#[gpui_kit::test]
fn a_refused_connection_is_shown_and_can_be_retried(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = format!("[profiles.cov_dead]\n{DEAD}dbname = \"shop\"\n");
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    app.update_in(&mut cx, |app, window, cx| {
        app.connect_profile("cov_dead", window, cx)
    });
    wait_until(&mut cx, &app, "the refusal", |app, _| {
        matches!(app.ws.conn, ConnState::Failed(_))
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        assert!(app.connection_label().ends_with("connection failed"));
        assert!(app.messages.iter().any(|m| m.contains("Connect error")));
        assert_eq!(app.active_database().as_deref(), Some("shop"));
        assert_eq!(app.profile_database("cov_dead"), "shop");
        app.reconnect(cx);
        assert!(app.connection_label().ends_with("connecting..."));
        app.disconnect(cx);
        assert!(app.connection_label().ends_with("not connected"));

        app.mark_disconnected("the server went away".into(), true, cx);
        assert!(app.connection_label().ends_with("disconnected"));
        assert!(
            app.messages
                .iter()
                .any(|m| m.contains("transaction was lost"))
        );
        app.mark_disconnected("again".into(), false, cx);

        app.open_database_tool("other", DatabaseTool::SqlFile, window, cx);
        app.disconnect(cx);
        app.ws.profile = None;
        app.connect_current(false, cx);
        app.reconnect(cx);
        app.switch_database("x", window, cx);
        assert_eq!(app.connection_label(), "no profile · not connected");
        assert!(app.active_database().is_none());

        app.ws.profile = Some("cov_gone".into());
        app.connect_current(false, cx);
        assert!(matches!(&app.ws.conn, ConnState::Failed(m) if m.contains("was not found")));
    });
}

#[gpui_kit::test]
fn ssh_prompts_for_host_key_and_passphrase(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = format!("[profiles.cov_ssh]\n{DEAD}");
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    let settle = |cx: &mut VisualTestContext| {
        wait_until(cx, &app, "the refusal", |app, _| {
            matches!(app.ws.conn, ConnState::Failed(_))
        })
    };
    app.update_in(&mut cx, |app, window, cx| {
        app.connect_profile("cov_ssh", window, cx)
    });
    settle(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.on_connect_failed(ConnectError::UnknownHost {
            host: "bastion".into(),
            port: 22,
            fingerprint: "SHA256:abc".into(),
        });
        cx.notify();
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        assert_eq!(app.ws.host_key_prompt.as_ref().unwrap().host, "bastion");
        app.trust_host_key(cx);
        assert_eq!(app.confirmed_fingerprints, ["SHA256:abc"]);
        assert!(app.ws.host_key_prompt.is_none());
    });
    settle(&mut cx);
    let ask = |cx: &mut VisualTestContext, wrong: bool| {
        app.update(cx, |app, cx| {
            app.ssh_passphrases
                .insert("cov_ssh".into(), SshPassphrase::new("old".to_string()));
            app.on_connect_failed(ConnectError::KeyPassphrase {
                key_path: "/id".into(),
                wrong,
            });
            // One that did not work is forgotten.
            assert!(!app.ssh_passphrases.contains_key("cov_ssh"));
            cx.notify();
        });
        draw(cx);
    };
    ask(&mut cx, false);
    app.update_in(&mut cx, |app, window, cx| {
        app.submit_ssh_passphrase(window, cx);
        assert!(app.ws.passphrase_prompt.is_some(), "empty is not sent");
        app.cancel_ssh_passphrase(window, cx);
        assert!(app.ws.passphrase_prompt.is_none());
        app.submit_ssh_passphrase(window, cx);
    });
    ask(&mut cx, true);
    let input = app.read_with(&cx, |app, _| app.ssh_passphrase_input.clone());
    type_into(&mut cx, &app, &input, "open sesame");
    app.update_in(&mut cx, |app, window, cx| {
        app.submit_ssh_passphrase(window, cx);
        assert!(app.ssh_passphrases.contains_key("cov_ssh"));
        assert_eq!(app.ssh_passphrase_input.read(cx).value().to_string(), "");
    });
    settle(&mut cx);
    app.read_with(&cx, |app, _| {
        assert!(
            app.messages
                .iter()
                .any(|m| m.contains("needs its passphrase"))
        );
        assert!(app.messages.iter().any(|m| m.contains("is wrong")));
    });
}

#[gpui_kit::test]
fn welcome_page_lists_connections_and_saved_queries(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = format!("[profiles.cov_w]\n{DEAD}folder = \"team\"\n");
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    tall(&mut cx, 1000.);
    let close_all =
        |app: &mut NexqlDesktopApp, window: &mut Window, cx: &mut Context<NexqlDesktopApp>| {
            app.active_rail = RailSection::Sql;
            app.disconnect(cx);
            app.ws.profile = None;
            app.ai_drawer_open = false;
            app.sidebar_open = false;
            app.onboarding.demo = DemoStep::Idle;
            app.close_connection_form(cx);
            while !app.tabs.is_empty() {
                app.close_tab(0, window, cx);
            }
        };
    app.update_in(&mut cx, |app, window, cx| {
        app.open_tab(Some("kept.sql".into()), "SELECT 1".into(), window, cx);
        app.save_active_query(cx);
        close_all(app, window, cx);
    });
    let observe = |app: &NexqlDesktopApp, _: &gpui_kit::App| {
        format!(
            "tabs={:?};rail={:?};form={};ai={};profile={:?};demo={};scanning={};",
            app.tabs.iter().map(|t| &t.title).collect::<Vec<_>>(),
            app.active_rail,
            app.conn_form.open,
            app.ai_drawer_open,
            app.ws.profile,
            matches!(app.onboarding.demo, DemoStep::Confirm { .. }),
            app.onboarding.scanning,
        )
    };
    let seen = sweep(
        &mut cx,
        &app,
        &[(340., 980., 30.)],
        (150., 800., 16.),
        &observe,
        &close_all,
    );
    for what in [
        "kept.sql",
        "rail=Notebooks",
        "form=true",
        "ai=true",
        "profile=Some(\"cov_w\")",
        "demo=true",
    ] {
        has(&seen, what);
    }

    // Ctrl+W leaves a page first, then closes the tab.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_tab(None, String::new(), window, cx);
        app.active_rail = RailSection::Settings;
        app.close_current(window, cx);
        assert_eq!(app.active_rail, RailSection::Sql);
        assert_eq!(app.tabs.len(), 1);
        app.close_current(window, cx);
        assert!(app.tabs.is_empty());
    });
}

#[gpui_kit::test]
fn found_servers_and_demo_choices_on_the_welcome_page(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = format!(
        "[profiles.cov_one]\n{DEAD}\n[profiles.cov_two]\n{DEAD}\n\
         [profiles.cov_far]\nhost = \"db.example.invalid\"\n"
    );
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    tall(&mut cx, 1100.);
    let found = |source: Source, name: &str| Found {
        source,
        host: "127.0.0.1".into(),
        port: 5433,
        database: Some("app".into()),
        user: Some("me".into()),
        name: name.into(),
    };
    app.update_in(&mut cx, |app, window, cx| {
        app.disconnect(cx);
        app.ws.profile = None;
        while !app.tabs.is_empty() {
            app.close_tab(0, window, cx);
        }
        app.active_rail = RailSection::Sql;
        app.onboarding.found = vec![
            found(Source::Tcp, "tcp"),
            found(Source::Socket, "sock"),
            found(
                Source::Container {
                    runtime: "docker".into(),
                    name: "pg".into(),
                },
                "box",
            ),
            found(
                Source::Service {
                    file: "pg_service.conf".into(),
                },
                "svc",
            ),
        ];
    });
    draw(&mut cx);
    let picked = |app: &NexqlDesktopApp| match &app.onboarding.demo {
        DemoStep::Confirm { picked, candidates } => {
            format!("confirm {candidates:?} {picked:?}")
        }
        DemoStep::Idle => "idle".into(),
        DemoStep::Running(n) => format!("running {n}"),
        DemoStep::Failed(w) => format!("failed {w}"),
    };
    // Only servers on this machine are offered for the demo.
    app.update(&mut cx, |app, cx| {
        app.ask_demo(cx);
        assert_eq!(
            picked(app),
            "confirm [\"cov_one\", \"cov_two\"] Some(\"cov_one\")"
        );
    });
    let observe = |app: &NexqlDesktopApp, cx: &gpui_kit::App| {
        format!(
            "{};form={}:{};",
            picked(app),
            app.conn_form.open,
            app.form_value(&app.conn_form.name_input, cx),
        )
    };
    let reset = |app: &mut NexqlDesktopApp, _: &mut Window, cx: &mut Context<NexqlDesktopApp>| {
        app.close_connection_form(cx);
        if !matches!(app.onboarding.demo, DemoStep::Confirm { .. }) {
            app.ask_demo(cx);
        }
        if let DemoStep::Confirm { picked, .. } = &mut app.onboarding.demo {
            *picked = Some("cov_one".into());
        }
    };
    let xs: &[Span] = &[(340., 980., 30.)];
    let ys = (300., 1090., 16.);
    let seen = sweep(&mut cx, &app, xs, ys, &observe, &reset);
    has(&seen, "Some(\"cov_two\")");
    has(&seen, "form=true:tcp");
    has(&seen, "form=true:box");
    has(&seen, "idle;");

    // A far server is refused even if picked.
    app.update_in(&mut cx, |app, window, cx| {
        app.onboarding.demo = DemoStep::Confirm {
            candidates: vec![],
            picked: Some("cov_far".into()),
        };
        app.create_demo(window, cx);
        assert!(picked(app).contains("is not a server on this machine"));
        cx.notify();
    });
    let seen = sweep(&mut cx, &app, xs, ys, &observe, &|app, _, cx| {
        app.close_connection_form(cx);
    });
    has(&seen, "confirm");
    // With no local connection it says what to do first.
    app.update(&mut cx, |app, cx| {
        app.onboarding.demo = DemoStep::Confirm {
            candidates: vec![],
            picked: None,
        };
        cx.notify();
    });
    let seen = sweep(&mut cx, &app, xs, ys, &observe, &|app, _, cx| {
        app.close_connection_form(cx);
    });
    has(&seen, "idle;");

    // A server that does not answer fails with a reason and offers a retry.
    app.update_in(&mut cx, |app, window, cx| {
        app.ask_demo(cx);
        app.create_demo(window, cx);
        assert_eq!(picked(app), "running cov_one");
    });
    draw(&mut cx);
    wait_ticking(&mut cx, &app, "the failed demo", |app, _| {
        matches!(app.onboarding.demo, DemoStep::Failed(_))
    });
    draw(&mut cx);
}

#[gpui_kit::test]
fn demo_database_is_created_once_and_opens_read_only(cx: &mut TestAppContext) {
    let Some(pg) = pg() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = format!("[profiles.cov_demo]\nurl = \"{}\"\n", pg.url);
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    // The second time it is already there and left alone.
    for _ in 0..2 {
        app.update_in(&mut cx, |app, window, cx| {
            app.ask_demo(cx);
            app.create_demo(window, cx);
        });
        wait_ticking(&mut cx, &app, "the demo", |app, _| {
            matches!(app.onboarding.demo, DemoStep::Idle)
                && app.live().is_some()
                && app.active_database().as_deref() == Some("nexql_demo")
        });
        app.read_with(&cx, |app, _| {
            assert_eq!(app.ws.access_mode, AccessMode::Read);
        });
    }
    // Opening it again from WRITE goes back to READ.
    app.update_in(&mut cx, |app, window, cx| {
        app.set_access_mode(AccessMode::Write, cx);
        app.open_demo("cov_demo", window, cx);
        assert_eq!(app.ws.access_mode, AccessMode::Read);
    });
    app.read_with(&cx, |app, _| {
        assert!(app.messages.iter().any(|m| m.contains("already exists")));
    });
}

fn setting_row(
    name: &str,
    value: &str,
    category: &str,
    context: &str,
    pending: &str,
) -> Vec<Option<String>> {
    [
        name, value, "kB", category, "about it", context, "integer", "default", "1", "1", pending,
        "", "0", "100",
    ]
    .into_iter()
    .map(|s| Some(s.to_string()))
    .collect()
}

#[gpui_kit::test]
fn configuration_tab_lists_filters_and_scripts_settings(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let live = pg();
    let config = match &live {
        Some(pg) => format!(
            "default_profile = \"cov_cfg\"\n[profiles.cov_cfg]\nurl = \"{}\"\n",
            pg.url
        ),
        None => String::new(),
    };
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    tall(&mut cx, 1200.);
    let show = |cx: &mut VisualTestContext| {
        app.update(cx, |app, cx| {
            app.active_rail = RailSection::Dashboard;
            app.ws.dba.tab = DbaTab::Config;
            cx.notify();
        });
        draw(cx);
    };
    show(&mut cx);
    if live.is_none() {
        return;
    }
    wait_live(&mut cx, &app);
    app.update(&mut cx, |app, _| {
        app.refresh_settings();
        app.refresh_settings();
    });
    wait_until(&mut cx, &app, "the settings", |app, _| {
        app.ws.dba.config.data.loaded && !app.ws.dba.config.in_flight
    });
    app.read_with(&cx, |app, _| {
        assert!(app.ws.dba.config.data.settings.len() > 100);
    });

    // Reload is refused in READ and offers WRITE.
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Read, cx);
        app.reload_config(cx);
    });
    show(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx);
        app.reload_config(cx);
    });

    // A short list so every row is on screen.
    let rows = vec![
        setting_row("cov_session", "4096", "Memory", "user", "false"),
        setting_row("cov_restart", "8", "Memory", "postmaster", "true"),
        setting_row("cov_reload", "1", "Other", "sighup", "false"),
        setting_row("cov_backend", "1", "Other", "backend", "false"),
        setting_row("cov_internal", "1", "Other", "internal", "false"),
    ];
    let load = {
        let rows = rows.clone();
        move |app: &mut NexqlDesktopApp| app.on_settings(Ok(rows.clone()))
    };
    app.update(&mut cx, |app, _| load(app));
    show(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.ws.dba.config.expanded = Some("cov_session".into());
        cx.notify();
    });
    show(&mut cx);
    let observe = |app: &NexqlDesktopApp, _: &gpui_kit::App| {
        let c = &app.ws.dba.config;
        format!(
            "filter={:?};expanded={:?};tab={:?};rail={:?};refreshed={};",
            c.filter,
            c.expanded,
            app.tabs.get(app.active_tab).map(|t| &t.title),
            app.active_rail,
            // A fast server has answered before the click returns.
            c.in_flight || c.data.settings.len() > 100,
        )
    };
    let restore = |app: &mut NexqlDesktopApp, _: &mut Window, _: &mut Context<NexqlDesktopApp>| {
        app.ws.dba.config.filter = SettingsFilter::All;
        app.ws.dba.config.expanded = Some("cov_session".into());
        app.ws.dba.config.in_flight = false;
        app.ws.dba.config.data.settings = crate::server_config::parse_settings(&rows);
        app.active_rail = RailSection::Dashboard;
        app.ws.dba.tab = DbaTab::Config;
    };
    let seen = sweep(
        &mut cx,
        &app,
        &[(250., 1295., 24.)],
        (60., 600., 14.),
        &observe,
        &restore,
    );
    for what in [
        "filter=Changed",
        "filter=PendingRestart",
        "expanded=None",
        "expanded=Some(\"cov_restart\")",
        "refreshed=true",
        "cov_session_edit_with_alter_system.sql",
        "cov_session_set_for_this_session.sql",
    ] {
        has(&seen, what);
    }

    // Nothing matching, a failed read and a script for an unknown name.
    app.update_in(&mut cx, |app, window, cx| {
        app.ws.dba.config.needle = "zzzz".into();
        assert!(app.ws.dba.config.shown().is_empty());
        app.open_config_script("cov_unknown", ConfigScript::SetRole, window, cx);
        app.open_config_script("cov_internal", ConfigScript::SetSession, window, cx);
        cx.notify();
    });
    show(&mut cx);
    app.update(&mut cx, |app, _| {
        app.on_settings(Err("denied".into()));
        assert_eq!(app.ws.dba.config.data.error.as_deref(), Some("denied"));
    });
    show(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.ws.dba.config.forget_server();
        assert!(!app.ws.dba.config.data.loaded);
        cx.notify();
    });
    show(&mut cx);
}
