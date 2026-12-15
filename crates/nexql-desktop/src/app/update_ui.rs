//! Self-update in the window: a notification card when a newer release is
//! found, with Download and install, then Restart. The work itself is in
//! [`crate::updater`]; this file holds the state, the events and the card.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    Context, IntoElement, ParentElement as _, StatefulInteractiveElement as _, Styled as _, div, px,
};

use super::ui::{Btn, TextScale as _};
use super::{NexqlDesktopApp, UiEvent};
use crate::updater::{self, InstallSupport, UpdateInfo};

/// First check after start, so it never competes with opening the window.
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(12);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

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

impl NexqlDesktopApp {
    /// Looks for a release shortly after start and then every few hours, for
    /// as long as "Check for updates automatically" stays on.
    pub(super) fn start_update_checks(&mut self, cx: &mut Context<Self>) {
        updater::cleanup_after_update();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FIRST_CHECK_AFTER).await;
            loop {
                let alive = this.update(cx, |app, cx| {
                    if app.env.settings.auto_update_check {
                        app.check_for_updates(false, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
                cx.background_executor().timer(CHECK_EVERY).await;
            }
        })
        .detach();
    }

    pub(super) fn check_for_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        if manual {
            self.update_dismissed = None;
        }
        match self.update {
            UpdateState::Idle => {}
            // A release is already known: a manual check just shows its card.
            UpdateState::Available { .. } | UpdateState::Failed { .. } if manual => {
                cx.notify();
                return;
            }
            _ => return,
        }
        self.update = UpdateState::Checking;
        let channel = self.env.settings.update_channel;
        let events = self.events.clone();
        self.env.runtime.spawn(async move {
            let result = updater::check(channel).await;
            let _ = events.send(UiEvent::Update(UpdateEvent::Checked { manual, result }));
        });
        cx.notify();
    }

    pub(super) fn on_update_event(&mut self, event: UpdateEvent, cx: &mut Context<Self>) {
        match event {
            UpdateEvent::Checked { manual, result } => match result {
                Ok(Some(info)) => {
                    let support = std::env::current_exe()
                        .map(|exe| updater::install_support(&exe))
                        .unwrap_or_else(|e| InstallSupport::No(e.to_string()));
                    self.log(format!("NexQL {} is available.", info.version));
                    self.update = UpdateState::Available { info, support };
                }
                Ok(None) => {
                    self.update = UpdateState::Idle;
                    if manual {
                        self.warn(
                            format!("NexQL {} is up to date.", updater::CURRENT_VERSION),
                            cx,
                        );
                    }
                }
                Err(error) => {
                    self.update = UpdateState::Idle;
                    if manual {
                        self.warn(format!("Could not check for updates: {error}"), cx);
                    } else {
                        self.log(format!("Update check failed: {error}"));
                    }
                }
            },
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
        cx.notify();
    }

    fn fail_update(&mut self, info: UpdateInfo, error: String) {
        self.log(format!("Update to {} failed: {error}", info.version));
        let support = std::env::current_exe()
            .map(|exe| updater::install_support(&exe))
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
        let events = self.events.clone();
        self.env.runtime.spawn(async move {
            let mut last_percent = u64::MAX;
            let progress_events = events.clone();
            let result = updater::download(&info, &dir, move |received, total| {
                // About a hundred repaints for the whole download.
                let percent = total.map_or(received >> 20, |t| received * 100 / t.max(1));
                if percent != last_percent {
                    last_percent = percent;
                    let _ = progress_events
                        .send(UiEvent::Update(UpdateEvent::Progress { received, total }));
                }
            })
            .await;
            let _ = events.send(UiEvent::Update(UpdateEvent::Downloaded(result)));
        });
        cx.notify();
    }

    fn install_downloaded(&mut self, archive: PathBuf, _info: UpdateInfo) {
        let events = self.events.clone();
        self.env.runtime.spawn_blocking(move || {
            // The path to restart is read before the swap: afterwards Linux
            // reports the replaced file as "(deleted)".
            let result = std::env::current_exe()
                .map_err(|e| format!("cannot find the running program: {e}"))
                .and_then(|exe| updater::install(&archive, &exe).map(|()| exe));
            let _ = events.send(UiEvent::Update(UpdateEvent::Installed(result)));
        });
    }

    pub(super) fn restart_into_update(&mut self, cx: &mut Context<Self>) {
        let UpdateState::Ready { exe, .. } = self.update.clone() else {
            return;
        };
        // Tabs are saved on a timer; write them now so nothing is lost.
        self.save_workspace_now();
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
                    .on_click(cx.listener(|this, _, _, cx| this.restart_into_update(cx))),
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
                    cx.notify();
                }),
            ));
        }

        Some(
            div()
                .absolute()
                .bottom(px(36.))
                .right(px(16.))
                .w(px(380.))
                .child(
                    v_flex()
                        .gap_2()
                        .p_3()
                        .rounded(px(10.))
                        .bg(self.c(self.palette.bg2))
                        .border_1()
                        .border_color(self.ca(icon_color, 0.6))
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Icon::new(LucideIcon::Download)
                                        .size(px(14.))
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
                                    .h(px(4.))
                                    .w_full()
                                    .rounded(px(2.))
                                    .bg(self.ca(self.palette.fg0, 0.1))
                                    .child(
                                        div()
                                            .h_full()
                                            .w(gpui_kit::relative(f))
                                            .rounded(px(2.))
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

use gpui_kit::prelude::FluentBuilder as _;
