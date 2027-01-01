//! More than one window. Each is a [`NexqlDesktopApp`] with its own tabs,
//! connections and chat; this module is what they share. A window that changes
//! something shared publishes a [`Change`], which reaches the others.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, Global, TaskExt as _,
    TitlebarOptions, WeakEntity, Window, WindowBounds, WindowOptions, point, px,
};
use nexql_state::SavedQuery;
use nexql_theme::{ThemePalette, load_custom_themes};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::appearance::Fonts;
use super::conn_workspace::WorkspaceKey;
use super::control::ControlCall;
use super::persist::SavedUi;
use super::settings_view::SettingsPage;
use super::update_ui::{UpdateEvent, UpdateState};
use super::{NexqlDesktopApp, RailSection};
use crate::commands::Keymap;
use crate::open_files::{self, Inbox};
use crate::settings::Settings;
use crate::updater;

/// First check after start, so it never competes with opening the window.
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(12);
const CHECK_FILES_EVERY: Duration = Duration::from_millis(400);
/// How often a running app asks again.
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
/// How soon to ask again after a check that failed, often because the network
/// was not up yet.
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);
/// How often the clock is looked at. Timers stand still while the machine
/// sleeps, so the wait is measured on the wall clock instead.
const CHECK_TICK: Duration = Duration::from_secs(60);

/// Something shared that one window changed.
#[derive(Clone)]
pub(super) enum Change {
    Settings(Box<Settings>),
    /// `config.toml` was written; the connection that was edited or deleted.
    Profiles(Option<String>),
    Keymap(Keymap),
    CustomThemes,
    History,
    SavedQueries,
    AiKeys(std::collections::BTreeMap<nexql_ai::AiProviderKind, crate::ai_keys::KeyHome>),
    /// Money one window's assistant spent: the budget is for the whole app.
    AiSpent(f64),
    /// The updater moved on, or its card was dismissed.
    UpdateState(UpdateState, Option<String>),
    /// Background update work reporting back. Goes to one window only.
    Update(UpdateEvent),
}

pub(super) struct Message {
    pub from: u64,
    pub change: Change,
}

struct OpenWindow {
    seq: u64,
    handle: AnyWindowHandle,
    app: WeakEntity<NexqlDesktopApp>,
}

/// The open windows, oldest first.
struct Windows {
    open: Vec<OpenWindow>,
    last_seq: u64,
    /// The one last focused.
    focused: u64,
    bus: mpsc::UnboundedSender<Message>,
    /// The fonts as they were before any setting was applied to the theme.
    fonts: Fonts,
    checking_updates: bool,
    /// The last update check did not get an answer.
    update_check_failed: bool,
}

impl Global for Windows {}

/// What a new window takes over from the one that opened it.
pub(super) struct Inherit {
    pub ui: SavedUi,
    pub sidebar_open: bool,
    pub key: Option<WorkspaceKey>,
    pub confirmed_fingerprints: Vec<String>,
    pub ssh_passphrases: std::collections::HashMap<String, nexql_desktop_engine::SshPassphrase>,
    pub ai_spent_usd: f64,
    pub update: UpdateState,
    pub update_dismissed: Option<String>,
}

/// The fonts to start a window with: what the first one read.
pub(super) fn fonts(cx: &mut App) -> Fonts {
    match cx.try_global::<Windows>() {
        Some(windows) => windows.fonts.clone(),
        None => Fonts::read(cx),
    }
}

/// Adds a window to the list. Returns its number and the way to publish.
pub(super) fn register(
    handle: AnyWindowHandle,
    app: WeakEntity<NexqlDesktopApp>,
    fonts: &Fonts,
    cx: &mut App,
) -> (u64, mpsc::UnboundedSender<Message>) {
    if cx.try_global::<Windows>().is_none() {
        let (bus, mut messages) = mpsc::unbounded_channel::<Message>();
        cx.set_global(Windows {
            open: Vec::new(),
            last_seq: 0,
            focused: 0,
            bus,
            fonts: fonts.clone(),
            checking_updates: false,
            update_check_failed: false,
        });
        cx.spawn(async move |cx| {
            while let Some(message) = messages.recv().await {
                cx.update(|cx| deliver(message, cx));
            }
        })
        .detach();
    }
    let windows = cx.global_mut::<Windows>();
    windows.last_seq += 1;
    let seq = windows.last_seq;
    windows.open.push(OpenWindow { seq, handle, app });
    (seq, windows.bus.clone())
}

/// Takes a closing window off the list.
pub(super) fn forget(seq: u64, cx: &mut App) {
    if cx.try_global::<Windows>().is_some() {
        cx.global_mut::<Windows>().open.retain(|w| w.seq != seq);
    }
}

/// Remembers which window the person is in.
pub(super) fn focused(seq: u64, cx: &mut App) {
    if cx.try_global::<Windows>().is_some() {
        cx.global_mut::<Windows>().focused = seq;
    }
}

/// Hands calls from agents outside the app to the window last focused. With
/// no window open a call is dropped, which its sender reports.
pub(crate) fn serve_control(mut calls: mpsc::UnboundedReceiver<ControlCall>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Some(call) = calls.recv().await {
            cx.update(|cx| {
                let focused = cx.try_global::<Windows>().map(|w| w.focused);
                let windows = live(cx);
                let target = windows
                    .iter()
                    .find(|(seq, ..)| Some(*seq) == focused)
                    .or_else(|| windows.first());
                if let Some((_, handle, app)) = target {
                    let _ = handle.update(cx, |_, window, cx| {
                        app.update(cx, |app, cx| app.on_control_call(call, window, cx))
                    });
                }
            });
        }
    })
    .detach();
}

/// How every window opens: with the app's name, and on Linux the id that gives
/// it the icon of the installed app.
pub(crate) fn window_options(bounds: WindowBounds) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(bounds),
        titlebar: Some(TitlebarOptions {
            title: Some("NexQL Desktop".into()),
            ..Default::default()
        }),
        app_id: Some("nexql-desktop".into()),
        ..Default::default()
    }
}

/// Opens `files`, then those later starts of the app and macOS hand over, in
/// the window last focused.
pub(crate) fn serve_files(
    mut inbox: Inbox,
    files: Vec<PathBuf>,
    from_system: Arc<Mutex<Vec<String>>>,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        let mut waiting = files;
        loop {
            waiting.extend(inbox.take());
            if let Ok(mut opened) = from_system.lock() {
                waiting.extend(open_files::files_in(&std::mem::take(&mut *opened)));
            }
            if !waiting.is_empty() {
                cx.update(|cx| {
                    let focused = cx.try_global::<Windows>().map(|w| w.focused);
                    let windows = live(cx);
                    let target = windows
                        .iter()
                        .find(|(seq, ..)| Some(*seq) == focused)
                        .or_else(|| windows.first());
                    // The first window may still be opening: try again then.
                    if let Some((_, handle, app)) = target {
                        let _ = handle.update(cx, |_, window, cx| {
                            window.activate_window();
                            app.update(cx, |app, cx| {
                                for path in waiting.drain(..) {
                                    app.open_file(&path, window, cx);
                                }
                            });
                        });
                    }
                });
            }
            cx.background_executor().timer(CHECK_FILES_EVERY).await;
        }
    })
    .detach();
}

fn live(cx: &App) -> Vec<(u64, AnyWindowHandle, Entity<NexqlDesktopApp>)> {
    cx.try_global::<Windows>()
        .map(|windows| {
            windows
                .open
                .iter()
                .filter_map(|w| Some((w.seq, w.handle, w.app.upgrade()?)))
                .collect()
        })
        .unwrap_or_default()
}

/// Every open window but `seq`, oldest first.
pub(super) fn others(seq: u64, cx: &App) -> Vec<(AnyWindowHandle, Entity<NexqlDesktopApp>)> {
    live(cx)
        .into_iter()
        .filter(|(other, ..)| *other != seq)
        .map(|(_, handle, app)| (handle, app))
        .collect()
}

fn deliver(message: Message, cx: &mut App) {
    let windows = live(cx);
    if let Change::Update(event) = message.change {
        // To the window that asked, or the oldest left when it has closed.
        let target = windows
            .iter()
            .find(|(seq, ..)| *seq == message.from)
            .or_else(|| windows.first());
        if let Some((_, handle, app)) = target {
            let _ = handle.update(cx, |_, _, cx| {
                app.update(cx, |app, cx| app.on_update_event(event, cx))
            });
        }
        return;
    }
    for (seq, handle, app) in windows {
        if seq == message.from {
            continue;
        }
        let change = message.change.clone();
        let _ = handle.update(cx, |_, window, cx| {
            app.update(cx, |app, cx| app.adopt(change, window, cx))
        });
    }
}

/// Looks for a release shortly after start and then every hour, once for the
/// whole app however many windows are open.
pub(super) fn start_update_checks(cx: &mut App) {
    let Some(windows) = cx.try_global::<Windows>() else {
        return;
    };
    if windows.checking_updates {
        return;
    }
    cx.global_mut::<Windows>().checking_updates = true;
    updater::cleanup_after_update();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(FIRST_CHECK_AFTER).await;
        let mut last = None;
        loop {
            cx.update(|cx| {
                let failed = cx
                    .try_global::<Windows>()
                    .is_some_and(|w| w.update_check_failed);
                if !check_due(last, SystemTime::now(), failed) {
                    return;
                }
                let Some((_, handle, app)) = live(cx).into_iter().next() else {
                    return;
                };
                let _ = handle.update(cx, |_, _, cx| {
                    app.update(cx, |app, cx| {
                        if app.env.settings.auto_update_check {
                            last = Some(SystemTime::now());
                            app.check_for_updates(false, cx);
                        }
                    })
                });
            });
            cx.background_executor().timer(CHECK_TICK).await;
        }
    })
    .detach();
}

/// Records whether the last update check got an answer.
pub(super) fn note_update_check(failed: bool, cx: &mut App) {
    if cx.has_global::<Windows>() {
        cx.global_mut::<Windows>().update_check_failed = failed;
    }
}

fn check_due(last: Option<SystemTime>, now: SystemTime, failed: bool) -> bool {
    let wait = if failed { RETRY_AFTER } else { CHECK_EVERY };
    // A clock set back also counts as due.
    last.is_none_or(|last| now.duration_since(last).map_or(true, |since| since >= wait))
}

impl NexqlDesktopApp {
    /// Tells the other windows about something shared that changed here.
    pub(super) fn publish(&self, change: Change) {
        let _ = self.bus.send(Message {
            from: self.seq,
            change,
        });
    }

    /// Takes on what another window changed.
    fn adopt(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        match change {
            Change::Settings(settings) => self.adopt_settings(*settings, window, cx),
            Change::Profiles(edited) => self.adopt_profiles(edited, cx),
            Change::Keymap(keymap) => self.keymap = keymap,
            Change::CustomThemes => {
                self.custom_themes = load_custom_themes(&self.env.config_dir.join("themes"));
                let wanted = self.env.settings.theme_for(self.system_dark).to_string();
                if let Some(palette) = super::shell::find_palette(&wanted, &self.custom_themes)
                    && palette != self.palette
                {
                    nexql_theme::apply_palette_to_gpui(&palette, cx);
                    self.apply_fonts(cx);
                    self.use_palette(palette, cx);
                }
            }
            Change::History => {
                self.history_rows = self.env.state_store.list_history(50).unwrap_or_default();
                self.refresh_history_search(cx);
            }
            Change::SavedQueries => self.reload_saved_queries(),
            Change::AiKeys(keys) => self.ai_setup.saved_keys = keys,
            Change::AiSpent(cost) => self.ai.budget.spent_usd += cost,
            Change::UpdateState(update, dismissed) => {
                self.update = update;
                self.update_dismissed = dismissed;
            }
            Change::Update(_) => {}
        }
        cx.notify();
    }

    /// The other window already applied what is app-wide (theme colours,
    /// fonts, zoom, motion); this brings the window's own copies up to date.
    fn adopt_settings(&mut self, new: Settings, window: &mut Window, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.env.settings, new);
        let new = self.env.settings.clone();
        let wanted = new.theme_for(self.system_dark);
        if old.theme_for(self.system_dark) != wanted
            && let Some(palette) = super::shell::find_palette(wanted, &self.custom_themes)
        {
            self.use_palette(palette, cx);
        }
        if (old.zoom, old.ui_font_size) != (new.zoom, new.ui_font_size) {
            self.refresh_tables(cx);
        }
        if old.results_memory_mb != new.results_memory_mb {
            let bytes = new.results_budget_bytes();
            let tables: Vec<_> = self.workspaces().flat_map(|ws| ws.tables()).collect();
            for table in tables {
                table.update(cx, |table, _| table.delegate_mut().set_spill_budget(bytes));
            }
        }
        self.apply_editor_options(window, cx);
        self.install_completion(cx);
        self.reload_snippets();
        if old.keymap_preset != new.keymap_preset {
            self.vim.reset();
        }
        // The window that changed it has bound the keys; this one only lists
        // them.
        if old.mac_modifier != new.mac_modifier {
            self.reload_keymap(cx);
        }
        if old.privacy != new.privacy {
            self.ai.tools = None;
        }
        self.ai.budget.monthly_limit_usd = new.ai.monthly_budget_usd;
        // Stale fields would undo the change when saved from here.
        if old.ai != new.ai {
            if old.ai.kind != new.ai.kind {
                self.ai_setup.reset_for_provider();
            }
            self.sync_ai_form(window, cx);
        }
        self.sync_settings_form(&old, window, cx);
        window.refresh();
    }

    /// Connections were saved or deleted elsewhere. An idle connection to one
    /// that changed is redone; a busy one stays, capped to what is now allowed.
    fn adopt_profiles(&mut self, edited: Option<String>, cx: &mut Context<Self>) {
        self.reload_profiles();
        // A new password shows in no file.
        if let Some(name) = &edited {
            self.mark_profile_changed(name);
            self.close_parked(|ws| ws.idle() && ws.profile.as_ref() == Some(name));
        }

        let Some(name) = self.ws.profile.clone() else {
            return;
        };
        let deleted = !self.config.profiles.contains_key(&name);
        if deleted && self.ws.idle() {
            self.drop_connection(false, cx);
            self.ws.profile = None;
            self.ws.database_override = None;
            self.log(format!("\"{name}\" was deleted in another window."));
        } else if self.ws.stale && !self.reconnect_stale(cx) {
            self.log(format!(
                "\"{name}\" was changed in another window. It reconnects once its work is finished."
            ));
        }
    }

    fn open_elsewhere(&self, what: impl Fn(&Self) -> bool, cx: &App) -> bool {
        others(self.seq, cx)
            .iter()
            .any(|(_, app)| what(app.read(cx)))
    }

    /// Two windows writing one chat would overwrite each other.
    pub(super) fn chat_open_elsewhere(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let taken = self.open_elsewhere(|app| app.ai.chat_id == id, cx);
        if taken {
            self.warn("That chat is open in another window.", cx);
        }
        taken
    }

    /// Opens another window on the connection this one shows.
    pub(super) fn open_new_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut ui = self.ui_snapshot();
        ui.rail = RailSection::Sql as usize;
        ui.settings_page = SettingsPage::ALL
            .iter()
            .position(|p| *p == SettingsPage::General)
            .unwrap_or(0);
        ui.ai_drawer_open = false;
        let inherit = Inherit {
            ui,
            sidebar_open: self.sidebar_open,
            key: self.ws.profile.is_some().then(|| self.ws.key()),
            confirmed_fingerprints: self.confirmed_fingerprints.clone(),
            ssh_passphrases: self.ssh_passphrases.clone(),
            ai_spent_usd: self.ai.budget.spent_usd,
            update: self.update.clone(),
            update_dismissed: self.update_dismissed.clone(),
        };
        let mut env = self.env.clone();
        env.startup_messages = Vec::new();
        env.startup_at = std::time::Instant::now();
        let here = window.bounds();
        let bounds = Bounds::new(here.origin + point(px(32.), px(32.)), here.size);
        cx.defer(move |cx| {
            gpui_kit::open_window(
                window_options(WindowBounds::Windowed(bounds)),
                cx,
                move |window, cx| {
                    window.activate_window();
                    cx.new(|cx| NexqlDesktopApp::build(window, cx, env, Some(inherit)))
                },
            )
            .detach_and_log_err(cx);
        });
    }

    /// A window other than the first is not restored, so the text in it that
    /// is nowhere else is kept in the saved queries: as it is typed, so a
    /// crash loses little, and once more when the window closes. Each tab
    /// keeps one entry, rewritten in place.
    pub(super) fn keep_unsaved_text(&mut self, closing: bool, cx: &mut Context<Self>) {
        self.sync_notebook_text(cx);
        let mut texts: Vec<(Uuid, String, String, Option<WorkspaceKey>)> = self
            .tabs
            .iter()
            .map(|t| (t.id, t.title.clone(), t.sql.clone(), t.conn.clone()))
            .collect();
        let on_disk = self
            .notebook
            .path
            .as_ref()
            .and_then(|path| crate::notebook::NotebookDocument::open(path).ok())
            .is_some_and(|saved| saved.to_text() == self.notebook.to_text());
        if !on_disk && !self.notebook_is_blank() {
            texts.push((
                Uuid::nil(),
                self.notebook.title.clone(),
                self.notebook.to_text(),
                self.notebook_conn.clone(),
            ));
        }
        texts.retain(|(_, _, text, _)| !text.trim().is_empty());
        let now: HashMap<Uuid, String> = texts
            .iter()
            .map(|(id, _, text, _)| (*id, text.clone()))
            .collect();
        if !closing && now == self.kept_text {
            return;
        }

        let ours = format!("window-{}-", self.recovery_id);
        let others = self
            .env
            .state_store
            .list_saved_queries()
            .unwrap_or_default();
        let mut written: Vec<String> = Vec::new();
        let mut wanted = HashSet::new();
        let mut failed = false;
        for (id, title, sql_text, conn) in texts {
            let saved_elsewhere = others
                .iter()
                .any(|q| !q.id.starts_with(&ours) && q.sql_text == sql_text);
            if saved_elsewhere || written.contains(&sql_text) {
                continue;
            }
            written.push(sql_text.clone());
            let query = SavedQuery {
                id: format!("{ours}{id}"),
                title: format!(
                    "{title} ({} window)",
                    if closing { "closed" } else { "other" }
                ),
                profile_id: conn.as_ref().and_then(|k| k.profile.clone()),
                database_name: conn.as_ref().and_then(|k| k.database.clone()),
                sql_text,
                tags_json: "[]".into(),
                updated_at: chrono::Utc::now().timestamp(),
            };
            wanted.insert(query.id.clone());
            if let Err(why) = self.env.state_store.upsert_saved_query(&query) {
                self.log(format!("Could not keep \"{title}\": {why}"));
                failed = true;
            }
        }
        // Tabs closed, emptied or saved by hand since the last time.
        for stale in others
            .iter()
            .filter(|q| q.id.starts_with(&ours) && !wanted.contains(&q.id))
        {
            let _ = self.env.state_store.delete_saved_query(&stale.id);
        }
        // A failed write is tried again.
        self.kept_text = if failed { HashMap::new() } else { now };
        self.publish(Change::SavedQueries);
    }

    pub(super) fn use_palette(&mut self, palette: ThemePalette, cx: &mut Context<Self>) {
        let tables: Vec<_> = self.workspaces().flat_map(|ws| ws.tables()).collect();
        for table in tables {
            table.update(cx, |table, cx| {
                table.delegate_mut().update_theme(&palette);
                cx.notify();
            });
        }
        self.palette = palette;
    }

    /// Result columns keep the widths they were laid out with.
    pub(super) fn refresh_tables(&self, cx: &mut Context<Self>) {
        let tables: Vec<_> = self.workspaces().flat_map(|ws| ws.tables()).collect();
        for table in tables {
            table.update(cx, |table, cx| table.refresh(cx));
        }
    }
}

#[cfg(test)]
mod update_schedule_tests {
    use super::*;

    #[test]
    fn checks_hourly_and_retries_a_failure_sooner() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        assert!(check_due(None, start, false));
        let later = start + RETRY_AFTER;
        assert!(!check_due(Some(start), later, false));
        assert!(check_due(Some(start), later, true));
        assert!(check_due(Some(start), start + CHECK_EVERY, false));
        assert!(check_due(Some(later), start, false));
    }
}
