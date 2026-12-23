//! Self-update in the window: a notification card when a newer release is
//! found, with Download and install, then Restart. The work itself is in
//! [`crate::updater`]; this file holds the state, the events and the card.

use crate::kit::zpx;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    Context, IntoElement, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window,
    div,
};
use tokio::sync::mpsc::UnboundedSender;

use super::NexqlDesktopApp;
use super::ui::{Btn, TextScale as _};
use super::windows::{Change, Message};
use crate::previous_build;
use crate::updater::{self, InstallSupport, UpdateInfo};

#[derive(Debug, Clone, Default)]
pub(super) enum UpdateState {
    #[default]
    Idle,
    Checking,
    Available {
        info: UpdateInfo,
        support: InstallSupport,
    },
    Downloading {
        info: UpdateInfo,
        received: u64,
        total: Option<u64>,
    },
    Installing {
        info: UpdateInfo,
    },
    /// Installed; the running copy is still the old one until it restarts.
    Ready {
        version: String,
        exe: PathBuf,
    },
    Failed {
        info: UpdateInfo,
        support: InstallSupport,
        error: String,
    },
}
#[derive(Clone)]
pub(super) enum UpdateEvent {
    Checked {
        manual: bool,
        result: Result<Option<UpdateInfo>, String>,
    },
    Progress {
        received: u64,
        total: Option<u64>,
    },
    Downloaded(Result<PathBuf, String>),
    Installed(Result<PathBuf, String>),
}

/// Use without a crash for this long means that this version works here.
pub(super) const RUNS_WELL_AFTER: Duration = Duration::from_secs(30);

impl NexqlDesktopApp {
    /// Confirms this version once it has been in use for a while, and says so
    /// if it is only back because the next one failed.
    pub(super) fn watch_whether_it_runs(&mut self, cx: &mut Context<Self>) {
        if let Some(version) = previous_build::take_went_back(&self.env.data_dir) {
            self.push_toast(
                format!("NexQL {version} did not start"),
                format!(
                    "This is {} again, the version you had before. {version} is not offered \
                     again; the next version will be.",
                    updater::CURRENT_VERSION
                ),
                vec![super::toast::ToastAction::OpenDownloads],
                cx,
            );
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RUNS_WELL_AFTER).await;
            let _ = this.update(cx, |app, _| app.note_it_runs());
        })
        .detach();
    }

    /// Ends the count of failed starts and lets go of the previous version.
    /// Also called when the app is closed in the normal way.
    pub(super) fn note_it_runs(&self) {
        if self.env.smoke_mode || !self.primary {
            return;
        }
        let data_dir = &self.env.data_dir;
        let _ = nexql_account::BootGuard::confirm_boot_healthy(data_dir);
        // Again: Windows keeps a program that is still ending.
        updater::cleanup_after_update();
        let done = previous_build::current_exe()
            .and_then(|exe| previous_build::runs_well(&exe, data_dir, updater::CURRENT_VERSION));
        if let Err(why) = done {
            tracing::warn!("{why}");
        }
    }

    pub(super) fn check_for_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        if manual {
            self.update_dismissed = None;
        }
        match self.update {
            UpdateState::Idle => {
                self.update = UpdateState::Checking;
                self.share_update();
            }
            // A release is already known: a manual check just shows its card.
            UpdateState::Available { .. } | UpdateState::Failed { .. } if manual => {
                cx.notify();
                return;
            }
            // A scheduled one looks for a newer release, leaving the card up.
            UpdateState::Available { .. } | UpdateState::Failed { .. } => {}
            _ => return,
        }
        let channel = self.env.settings.update_channel;
        let failed = previous_build::UpdateHistory::load(&self.env.data_dir).failed;
        let (bus, from) = (self.bus.clone(), self.seq);
        self.env.runtime.spawn(async move {
            let result = updater::check(channel, &failed).await;
            report(&bus, from, UpdateEvent::Checked { manual, result });
        });
        cx.notify();
    }

    pub(super) fn on_update_event(&mut self, event: UpdateEvent, cx: &mut Context<Self>) {
        match event {
            UpdateEvent::Checked { manual, result } => {
                super::windows::note_update_check(result.is_err(), cx);
                if !matches!(result, Ok(Some(_))) && matches!(self.update, UpdateState::Checking) {
                    self.update = UpdateState::Idle;
                }
                match result {
                    Ok(Some(info)) => self.offer_update(info),
                    Ok(None) => {
                        if manual {
                            let failed =
                                previous_build::UpdateHistory::load(&self.env.data_dir).failed;
                            self.warn(up_to_date(&failed), cx);
                        }
                    }
                    Err(error) => {
                        if manual {
                            self.warn(format!("Could not check for updates: {error}"), cx);
                        } else {
                            self.log(format!("Update check failed: {error}"));
                        }
                    }
                }
            }
            UpdateEvent::Progress { received, total } => {
                if let UpdateState::Downloading {
                    received: r,
                    total: t,
                    ..
                } = &mut self.update
                {
                    *r = received;
                    *t = total;
                }
            }
            UpdateEvent::Downloaded(result) => {
                let UpdateState::Downloading { info, .. } = &self.update else {
                    return;
                };
                let info = info.clone();
                match result {
                    Ok(archive) => {
                        self.update = UpdateState::Installing { info: info.clone() };
                        self.install_downloaded(archive, info);
                    }
                    Err(error) => self.fail_update(info, error),
                }
            }
            UpdateEvent::Installed(result) => {
                let UpdateState::Installing { info } = &self.update else {
                    return;
                };
                let info = info.clone();
                match result {
                    Ok(exe) => {
                        self.log(format!(
                            "NexQL {} is installed. Restart to use it.",
                            info.version
                        ));
                        self.update = UpdateState::Ready {
                            version: info.version,
                            exe,
                        };
                    }
                    Err(error) => self.fail_update(info, error),
                }
            }
        }
        self.share_update();
        cx.notify();
    }

    /// Shows the card for a release not already on it. An install under way
    /// is left alone.
    fn offer_update(&mut self, info: UpdateInfo) {
        match &self.update {
            UpdateState::Idle | UpdateState::Checking => {}
            UpdateState::Available { info: shown, .. }
            | UpdateState::Failed { info: shown, .. }
                if shown.version != info.version => {}
            _ => return,
        }
        let support = std::env::current_exe()
            .map(|exe| updater::support_for(&info, &exe))
            .unwrap_or_else(|e| InstallSupport::No(e.to_string()));
        self.log(format!("NexQL {} is available.", info.version));
        self.update = UpdateState::Available { info, support };
    }

    /// Tells someone whose update replaced only the program inside the Mac
    /// app, once per version, how to get the rest of it.
    pub(super) fn offer_whole_app(&mut self, exe: &Path, cx: &mut Context<Self>) {
        let Some(around) = updater::outdated_app_around(exe) else {
            return;
        };
        let told = self.env.data_dir.join("told-about-app");
        if std::fs::read_to_string(&told).is_ok_and(|v| v == updater::CURRENT_VERSION) {
            return;
        }
        let _ = std::fs::create_dir_all(&self.env.data_dir);
        if let Err(e) = std::fs::write(&told, updater::CURRENT_VERSION) {
            self.log(format!("Could not write {}: {e}", told.display()));
        }
        self.push_toast(
            "Download NexQL once more".into(),
            format!(
                "The last update replaced only part of the app: macOS still sees version {around}. \
                 Install the .dmg over it once. Later updates replace everything."
            ),
            vec![super::toast::ToastAction::OpenDownloads],
            cx,
        );
    }

    /// The other windows show the same card.
    fn share_update(&self) {
        self.publish(Change::UpdateState(
            self.update.clone(),
            self.update_dismissed.clone(),
        ));
    }

    fn fail_update(&mut self, info: UpdateInfo, error: String) {
        self.log(format!("Update to {} failed: {error}", info.version));
        let support = std::env::current_exe()
            .map(|exe| updater::support_for(&info, &exe))
            .unwrap_or(InstallSupport::Yes);
        self.update = UpdateState::Failed {
            info,
            support,
            error,
        };
    }

    /// Download and install. Only runs for an install the app may replace.
    pub(super) fn start_update_install(&mut self, cx: &mut Context<Self>) {
        let UpdateState::Available { info, support } = &self.update else {
            return;
        };
        if *support != InstallSupport::Yes {
            return;
        }
        let info = info.clone();
        self.update = UpdateState::Downloading {
            info: info.clone(),
            received: 0,
            total: info.asset.as_ref().map(|a| a.size).filter(|s| *s > 0),
        };
        let dir = self.env.data_dir.join("updates");
        self.share_update();
        let (bus, from) = (self.bus.clone(), self.seq);
        self.env.runtime.spawn(async move {
            let mut last_percent = u64::MAX;
            let progress = bus.clone();
            let result = updater::download(&info, &dir, move |received, total| {
                // About a hundred repaints for the whole download.
                let percent = total.map_or(received >> 20, |t| received * 100 / t.max(1));
                if percent != last_percent {
                    last_percent = percent;
                    report(&progress, from, UpdateEvent::Progress { received, total });
                }
            })
            .await;
            report(&bus, from, UpdateEvent::Downloaded(result));
        });
        cx.notify();
    }

    fn install_downloaded(&mut self, archive: PathBuf, info: UpdateInfo) {
        let data_dir = self.env.data_dir.clone();
        let (bus, from) = (self.bus.clone(), self.seq);
        self.env.runtime.spawn_blocking(move || {
            // The path to restart is read before the swap: afterwards Linux
            // reports the replaced file as "(deleted)".
            let result = std::env::current_exe()
                .map_err(|e| format!("cannot find the running program: {e}"))
                .and_then(|exe| {
                    updater::install(&archive, &exe, &info.version, &data_dir).map(|()| exe)
                });
            report(&bus, from, UpdateEvent::Installed(result));
        });
    }

    pub(super) fn restart_into_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_quit(super::quit_guard::QuitKind::RestartForUpdate, cx) {
            self.relaunch_into_update(window, cx);
        }
    }

    /// Ends every window and starts the new release.
    pub(super) fn relaunch_into_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let UpdateState::Ready { exe, .. } = self.update.clone() else {
            return;
        };
        // Tabs are saved on a timer; write them now so nothing is lost.
        self.save_every_window(window, cx);
        match updater::relaunch(&exe) {
            Ok(()) => cx.quit(),
            Err(e) => self.warn(e, cx),
        }
    }

    /// A short line for Settings about what the updater is doing.
    pub(super) fn update_status_line(&self) -> String {
        match &self.update {
            UpdateState::Idle => format!("NexQL {}", updater::CURRENT_VERSION),
            UpdateState::Checking => "Checking for updates…".to_string(),
            UpdateState::Available { info, .. } => format!("{} is available", info.version),
            UpdateState::Downloading { info, .. } => format!("Downloading {}…", info.version),
            UpdateState::Installing { info } => format!("Installing {}…", info.version),
            UpdateState::Ready { version, .. } => {
                format!("{version} is installed. Restart to use it.")
            }
            UpdateState::Failed { error, .. } => format!("Update failed: {error}"),
        }
    }

    pub(super) fn render_update_card(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let version = match &self.update {
            UpdateState::Idle | UpdateState::Checking => return None,
            UpdateState::Available { info, .. }
            | UpdateState::Downloading { info, .. }
            | UpdateState::Installing { info }
            | UpdateState::Failed { info, .. } => info.version.clone(),
            UpdateState::Ready { version, .. } => version.clone(),
        };
        // "Later" hides the card for this release until the next start or
        // a manual check; an install in progress is always shown.
        let busy = matches!(
            self.update,
            UpdateState::Downloading { .. }
                | UpdateState::Installing { .. }
                | UpdateState::Ready { .. }
        );
        if !busy && self.update_dismissed.as_deref() == Some(version.as_str()) {
            return None;
        }

        let page_url = match &self.update {
            UpdateState::Available { info, .. } | UpdateState::Failed { info, .. } => {
                Some(info.page_url.clone())
            }
            _ => None,
        };
        let (title, detail): (String, String) = match &self.update {
            UpdateState::Available { support, .. } => (
                format!("NexQL {version} is available"),
                match support {
                    InstallSupport::Yes => format!("You have {}.", updater::CURRENT_VERSION),
                    InstallSupport::No(why) => {
                        format!("{why}, so update it the way you installed it.")
                    }
                    InstallSupport::Unsigned => {
                        "It has no signature, so NexQL does not install it by itself.".to_string()
                    }
                },
            ),
            UpdateState::Downloading {
                received, total, ..
            } => (
                format!("Downloading NexQL {version}"),
                match total {
                    Some(t) => format!("{} of {} MB", received >> 20, t >> 20),
                    None => format!("{} MB", received >> 20),
                },
            ),
            UpdateState::Installing { .. } => (
                format!("Installing NexQL {version}"),
                "Almost done.".to_string(),
            ),
            UpdateState::Ready { .. } => (
                format!("NexQL {version} is installed"),
                "Restart to start using it. Open tabs come back.".to_string(),
            ),
            UpdateState::Failed { error, .. } => {
                (format!("Could not update to {version}"), error.clone())
            }
            _ => return None,
        };
        let fraction = match &self.update {
            UpdateState::Downloading {
                received,
                total: Some(t),
                ..
            } if *t > 0 => Some((*received as f32 / *t as f32).clamp(0.0, 1.0)),
            _ => None,
        };

        let icon_color = match self.update {
            UpdateState::Failed { .. } => self.palette.err,
            UpdateState::Ready { .. } => self.palette.ok,
            _ => self.palette.accent,
        };
        let mut actions = h_flex().gap_2().justify_end();
        match &self.update {
            UpdateState::Available { support, .. } => {
                if *support == InstallSupport::Yes {
                    actions = actions.child(
                        self.icon_label_button(
                            "update-install",
                            LucideIcon::Download,
                            "Download and install",
                            Btn::Primary,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.start_update_install(cx))),
                    );
                } else if let Some(url) = page_url.clone() {
                    actions = actions.child(
                        self.button("update-open", "Release page", Btn::Primary)
                            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url))),
                    );
                }
            }
            UpdateState::Ready { .. } => {
                actions = actions.child(
                    self.icon_label_button(
                        "update-restart",
                        LucideIcon::RefreshCw,
                        "Restart now",
                        Btn::Primary,
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.restart_into_update(window, cx)),
                    ),
                );
            }
            UpdateState::Failed { .. } => {
                if let Some(url) = page_url {
                    actions = actions.child(
                        self.button("update-open", "Release page", Btn::Normal)
                            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url))),
                    );
                }
                actions = actions.child(
                    self.button("update-retry", "Try again", Btn::Primary)
                        .on_click(cx.listener(|this, _, _, cx| this.retry_update(cx))),
                );
            }
            _ => {}
        }
        if !busy {
            let dismissed = version.clone();
            actions = actions.child(self.button("update-later", "Later", Btn::Ghost).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.update_dismissed = Some(dismissed.clone());
                    this.share_update();
                    cx.notify();
                }),
            ));
        }

        Some(
            // The window stacks this with the toasts, bottom right.
            div().w_full().child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(zpx(10.))
                    .bg(self.c(self.palette.bg2))
                    .border_1()
                    .border_color(self.ca(icon_color, 0.6))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Icon::new(LucideIcon::Download)
                                    .size(zpx(14.))
                                    .text_color(self.c(icon_color)),
                            )
                            .child(
                                div()
                                    .text_ui()
                                    .text_color(self.c(self.palette.fg0))
                                    .child(title),
                            ),
                    )
                    .child(self.muted(detail))
                    .when_some(fraction, |el, f| {
                        el.child(
                            div()
                                .h(zpx(4.))
                                .w_full()
                                .rounded(zpx(2.))
                                .bg(self.ca(self.palette.fg0, 0.1))
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui_kit::relative(f))
                                        .rounded(zpx(2.))
                                        .bg(self.c(self.palette.accent)),
                                ),
                        )
                    })
                    .child(actions),
            ),
        )
    }

    fn retry_update(&mut self, cx: &mut Context<Self>) {
        let UpdateState::Failed { info, support, .. } = &self.update else {
            return;
        };
        self.update = UpdateState::Available {
            info: info.clone(),
            support: support.clone(),
        };
        self.start_update_install(cx);
    }
}

fn up_to_date(failed: &[String]) -> String {
    let current = updater::CURRENT_VERSION;
    match failed.last() {
        Some(version) => format!(
            "NexQL {current} is the newest version that works here. {version} did not start."
        ),
        None => format!("NexQL {current} is up to date."),
    }
}

fn report(bus: &UnboundedSender<Message>, from: u64, event: UpdateEvent) {
    let _ = bus.send(Message {
        from,
        change: Change::Update(event),
    });
}

use gpui_kit::prelude::FluentBuilder as _;
