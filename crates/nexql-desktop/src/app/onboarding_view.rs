//! First steps on the welcome page: servers found on this machine, "Try the
//! demo DB", and the one-time READ-mode explainer on the first connection.
//!
//! A found server only opens the connection form, filled in: nothing is saved
//! and nothing connects until the person types credentials and saves. The
//! demo asks before its one write (`CREATE DATABASE nexql_demo`).

use std::cell::Cell;
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use nexql_hub::read_desktop_profile;
use nexql_policy::AccessMode;

use super::NexqlDesktopApp;
use super::conn_workspace::WorkspaceKey;
use super::connect::ConnState;
use super::toast::ToastAction;
use super::ui::{Btn, CARD_RADIUS, TextScale as _};
use crate::demo_db::{self, DEMO_DATABASE, DemoOutcome};
use crate::kit::zpx;
use crate::local_discovery::{self, Found, Scope, Source};
use crate::profiles::{ConnectRequest, limit_mode};

/// Cards shown at most; the rest are a scroll away in Settings > Import.
const MAX_CARDS: usize = 6;

#[derive(Default)]
pub(super) enum DemoStep {
    #[default]
    Idle,
    /// Asking: which local connection, and may it create the database.
    Confirm {
        candidates: Vec<String>,
        picked: Option<String>,
    },
    Running(String),
    Failed(String),
}

#[derive(Default)]
pub(super) struct Onboarding {
    /// The automatic scan was started once for this window.
    auto_started: Cell<bool>,
    pub scanning: bool,
    /// The widest scan that ran, if any.
    pub scanned: Option<Scope>,
    pub found: Vec<Found>,
    pub demo: DemoStep,
}

/// CI runs the tests on this version and every newer one.
const OLDEST_TESTED_SERVER: u32 = 15;

impl NexqlDesktopApp {
    /// Scans once when the welcome page first shows. HIPAA strict only does
    /// the passive part by itself (see [`crate::local_discovery`]). Tests and
    /// smoke runs never scan the machine they run on.
    fn auto_scan(&self, cx: &mut Context<Self>) {
        if cfg!(test) || self.env.smoke_mode || self.onboarding.auto_started.replace(true) {
            return;
        }
        let scope = if self.strict_privacy() {
            Scope::Passive
        } else {
            Scope::Full
        };
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = this.update(cx, |app, cx| app.scan_local(scope, cx));
        });
    }

    pub(super) fn scan_local(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.onboarding.scanning {
            return;
        }
        self.onboarding.scanning = true;
        let job = self
            .env
            .runtime
            .spawn_blocking(move || local_discovery::discover(scope));
        cx.spawn(async move |this, cx| {
            while !job.is_finished() {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
            let found = job.await.unwrap_or_default();
            let _ = this.update(cx, |app, cx| {
                app.onboarding.scanning = false;
                app.onboarding.scanned = Some(match app.onboarding.scanned {
                    Some(Scope::Full) => Scope::Full,
                    _ => scope,
                });
                app.onboarding.found = found;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Opens the connection form filled with what was found. The person adds
    /// the password and saves; nothing connects before that.
    pub(super) fn connect_found(
        &mut self,
        found: &Found,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_new_connection_form(window, cx);
        self.prefill_connection_form(&found.form_args(), window, cx);
        self.sidebar_open = true;
        cx.notify();
    }

    /// Saved connections to a server on this machine, for the demo.
    fn local_profiles(&self) -> Vec<String> {
        self.profile_names
            .iter()
            .filter(|name| {
                let Some(profile) = self.config.profiles.get(*name) else {
                    return false;
                };
                let desktop = read_desktop_profile(&self.env.config_path, name).unwrap_or_default();
                demo_db::is_local_profile(profile, &desktop)
            })
            .cloned()
            .collect()
    }

    pub(super) fn ask_demo(&mut self, cx: &mut Context<Self>) {
        let candidates = self.local_profiles();
        let picked = candidates.first().cloned();
        self.onboarding.demo = DemoStep::Confirm { candidates, picked };
        cx.notify();
    }

    /// Creates the demo on the picked connection's server, after the person
    /// confirmed, then opens it in READ mode.
    pub(super) fn create_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let DemoStep::Confirm {
            picked: Some(name), ..
        } = &self.onboarding.demo
        else {
            return;
        };
        let name = name.clone();
        let Some(profile) = self.config.profiles.get(&name).cloned() else {
            return;
        };
        let desktop = read_desktop_profile(&self.env.config_path, &name).unwrap_or_default();
        if !demo_db::is_local_profile(&profile, &desktop) {
            self.onboarding.demo =
                DemoStep::Failed(format!("\"{name}\" is not a server on this machine."));
            cx.notify();
            return;
        }
        let request = ConnectRequest {
            name: name.clone(),
            profile,
            desktop,
            confirmed_fingerprints: self.confirmed_fingerprints.clone(),
            ssh_passphrase: None,
            database: None,
        };
        self.log(format!(
            "Creating database {DEMO_DATABASE} on \"{name}\" with the demo shop."
        ));
        self.onboarding.demo = DemoStep::Running(name.clone());
        let job = self.env.runtime.spawn(demo_db::create(request));
        cx.spawn_in(window, async move |this, cx| {
            while !job.is_finished() {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
            }
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update_in(cx, |app, window, cx| {
                app.demo_done(name, result, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn demo_done(
        &mut self,
        name: String,
        result: Result<DemoOutcome, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(outcome) => {
                self.log(match outcome {
                    DemoOutcome::Created => {
                        format!("Created {DEMO_DATABASE} on \"{name}\". It opens in READ mode.")
                    }
                    DemoOutcome::AlreadyThere => format!(
                        "{DEMO_DATABASE} already exists on \"{name}\"; it was left as it is."
                    ),
                });
                self.onboarding.demo = DemoStep::Idle;
                self.open_demo(&name, window, cx);
            }
            Err(why) => {
                self.log(format!("The demo database could not be set up: {why}"));
                self.onboarding.demo = DemoStep::Failed(why);
            }
        }
        cx.notify();
    }

    /// Opens `nexql_demo` on `profile`'s server, starting in READ whatever
    /// mode that connection was last used in.
    pub(super) fn open_demo(&mut self, profile: &str, window: &mut Window, cx: &mut Context<Self>) {
        let database =
            (self.profile_database(profile) != DEMO_DATABASE).then(|| DEMO_DATABASE.to_string());
        let key = WorkspaceKey {
            profile: Some(profile.to_string()),
            database,
        };
        self.sidebar_open = true;
        self.open_connection(key, window, cx);
        match self.ws.conn {
            ConnState::Connecting => self.ws.reconnect_mode = Some(AccessMode::Read),
            ConnState::Live(_) if self.ws.access_mode != AccessMode::Read => {
                self.set_access_mode(AccessMode::Read, cx);
            }
            _ => {}
        }
    }

    /// On the first connection ever, says once that it opened in READ mode
    /// and how to switch.
    pub(super) fn explain_read_mode_once(&mut self, cx: &mut Context<Self>) {
        if self.background
            || self.ws.access_mode != AccessMode::Read
            || crate::first_run::read_mode_explained(&self.env.state_store)
        {
            return;
        }
        let keys = self.keys_for("access_mode");
        let (title, detail) = crate::first_run::read_mode_explainer(keys.as_deref());
        let actions = if limit_mode(AccessMode::Write, self.ws.access_ceiling) == AccessMode::Write
        {
            vec![ToastAction::Switch(AccessMode::Write)]
        } else {
            Vec::new()
        };
        self.push_toast(title, detail, actions, cx);
        if let Err(why) = crate::first_run::mark_read_mode_explained(&self.env.state_store) {
            self.log(format!(
                "Could not save that the READ mode tip was shown: {why}"
            ));
        }
    }

    /// Says once per connection that its server is older than the versions
    /// NexQL is tested on.
    pub(super) fn mention_old_server_once(&mut self, cx: &mut Context<Self>) {
        use crate::connection_marks::{Mark, has, set};
        let Some(major) = self.live().and_then(|l| l.session.server_major()) else {
            return;
        };
        let name = self.ws.profile.clone().unwrap_or_default();
        if major >= OLDEST_TESTED_SERVER || has(&self.env.state_store, Mark::OldServerTold, &name) {
            return;
        }
        let text = format!(
            "This server runs PostgreSQL {major}. NexQL is tested on {OLDEST_TESTED_SERVER} and newer; most things work, but not everything was checked."
        );
        if self.background {
            self.log(text);
        } else {
            self.push_toast("An older PostgreSQL".into(), text, Vec::new(), cx);
        }
        if let Err(why) = set(&self.env.state_store, Mark::OldServerTold, &name) {
            self.log(format!("Could not save that this was said: {why}"));
        }
    }

    /// The "Found on this machine" and demo sections of the welcome page.
    pub(super) fn render_onboarding(&self, cx: &mut Context<Self>) -> impl IntoElement {
        self.auto_scan(cx);
        let fg0 = self.c(self.palette.fg0);
        let fg_muted = self.c(self.palette.fg_muted);
        let border = self.ca(self.palette.fg0, 0.08);
        let state = &self.onboarding;

        let scan_label = if state.scanning {
            "Scanning…"
        } else {
            "Scan"
        };
        let header = h_flex()
            .gap_2()
            .items_center()
            .child(self.label("Found on this machine"))
            .child(div().flex_1())
            .child(
                self.icon_label_button(
                    "welcome-scan",
                    LucideIcon::RefreshCw,
                    scan_label,
                    Btn::Ghost,
                )
                .on_click(cx.listener(|this, _, _, cx| this.scan_local(Scope::Full, cx))),
            );

        let mut cards = h_flex().gap_2().flex_wrap();
        for (idx, found) in state.found.iter().take(MAX_CARDS).enumerate() {
            let icon = match found.source {
                Source::Container { .. } => LucideIcon::Package,
                Source::Service { .. } => LucideIcon::FileCode,
                Source::Socket | Source::Tcp => LucideIcon::Server,
            };
            let target = found.clone();
            cards = cards.child(
                v_flex()
                    .id(("welcome-found", idx))
                    .w(zpx(196.))
                    .gap_1()
                    .p_3()
                    .rounded(zpx(CARD_RADIUS))
                    .border_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(icon).size(zpx(14.)).text_color(fg_muted))
                            .child(
                                div()
                                    .text_ui()
                                    .text_color(fg0)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(found.name.clone()),
                            ),
                    )
                    .child(self.muted(found.detail()))
                    .child(
                        self.button(("welcome-found-connect", idx), "Connect", Btn::Normal)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.connect_found(&target, window, cx);
                            })),
                    ),
            );
        }
        let note = match (state.scanning, state.scanned, state.found.is_empty()) {
            (true, _, true) => Some("Looking for PostgreSQL on this machine…".to_string()),
            (false, Some(Scope::Passive), _) => Some(
                "HIPAA strict: only sockets and pg_service.conf were checked. Scan also tries localhost ports and Docker / Podman."
                    .to_string(),
            ),
            (false, Some(Scope::Full), true) => {
                Some("No local PostgreSQL found on ports 5432-5435, sockets, containers or pg_service.conf.".into())
            }
            (false, None, _) => Some("Scan looks for PostgreSQL on this machine.".into()),
            _ => None,
        };

        let discovered = v_flex()
            .gap_1p5()
            .child(header)
            .children(note.map(|n| self.muted(n)))
            .when(!state.found.is_empty(), |el| el.child(cards));

        v_flex()
            .gap_6()
            .child(discovered)
            .child(self.render_demo(cx))
    }

    fn render_demo(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let mut section = v_flex().gap_1p5().child(self.label("Demo database"));
        match &self.onboarding.demo {
            DemoStep::Idle => {
                section = section.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            self.icon_label_button(
                                "welcome-demo",
                                LucideIcon::Sparkles,
                                "Try the demo DB",
                                Btn::Normal,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.ask_demo(cx))),
                        )
                        .child(self.muted("A small sample shop on a local server.")),
                );
            }
            DemoStep::Confirm { candidates, picked } => {
                if candidates.is_empty() {
                    section = section
                        .child(self.muted(
                            "Save a connection to a server on this machine first (Connect on a card above), then try again.",
                        ))
                        .child(
                            self.button("welcome-demo-cancel", "Close", Btn::Ghost)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.onboarding.demo = DemoStep::Idle;
                                    cx.notify();
                                })),
                        );
                } else {
                    let mut picker = self.kit().segmented();
                    for (idx, name) in candidates.iter().enumerate() {
                        let value = name.clone();
                        picker = picker.child(
                            self.kit()
                                .segment(
                                    ("welcome-demo-pick", idx),
                                    name.clone(),
                                    picked.as_deref() == Some(name.as_str()),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let DemoStep::Confirm { picked, .. } =
                                        &mut this.onboarding.demo
                                    {
                                        *picked = Some(value.clone());
                                    }
                                    cx.notify();
                                })),
                        );
                    }
                    let on = picked.clone().unwrap_or_default();
                    section = section
                        .child(picker)
                        .child(self.muted(format!(
                            "This runs CREATE DATABASE {DEMO_DATABASE} on \"{on}\" and loads a small sample shop (500 customers, 5,000 orders) into the new database. Nothing else on the server changes. The demo then opens in READ mode."
                        )))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    self.button(
                                        "welcome-demo-create",
                                        format!("Create {DEMO_DATABASE}"),
                                        Btn::Primary,
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| this.create_demo(window, cx))),
                                )
                                .child(
                                    self.button("welcome-demo-cancel", "Cancel", Btn::Ghost)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.onboarding.demo = DemoStep::Idle;
                                            cx.notify();
                                        })),
                                ),
                        );
                }
            }
            DemoStep::Running(name) => {
                section = section.child(self.muted(format!(
                    "Creating {DEMO_DATABASE} on \"{name}\" and loading the sample shop…"
                )));
            }
            DemoStep::Failed(why) => {
                section = section.child(self.muted(why.clone())).child(
                    self.button("welcome-demo-retry", "Try again", Btn::Normal)
                        .on_click(cx.listener(|this, _, _, cx| this.ask_demo(cx))),
                );
            }
        }
        section.into_any_element()
    }
}
