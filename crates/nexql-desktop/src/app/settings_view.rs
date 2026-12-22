//! Settings: the page frame and navigation, first-run guide, updates and
//! files, adding and importing connections, MCP client approval, account and
//! help. The other pages are in `settings_pages`.

use crate::kit::{tpx, zpx};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, input::Input, v_flex};

use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use nexql_account::{
    AccountTier, PaidFeature, UpdateChannel, detect_package_manager, hash_license_key,
    open_sync_envelope, require_feature, seal_sync_envelope,
};
use nexql_hub::{
    ImportSource, ImportedConnection, import_database_url, import_dbeaver_data_sources_json,
    import_env_file, import_pg_service_conf, import_pgadmin_servers_json, import_pgpass,
    import_vscode_settings, save_imported_profile,
};

use super::connect::{load_config, load_profile_groups, sorted_profile_names};
use super::connection_form::ProfileTest;
pub(super) use super::settings_pages::{SettingsForm, SettingsPage};
use super::ui::Btn;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection};
use crate::kit::enter;

const IMPORTS: &[(ImportSource, &str)] = &[
    (ImportSource::VsCode, "VS Code settings.json"),
    (ImportSource::PgAdmin, "pgAdmin servers.json"),
    (ImportSource::DBeaver, "DBeaver data-sources.json"),
    (ImportSource::PgServiceConf, "pg_service.conf"),
    (ImportSource::PgPass, ".pgpass"),
    (ImportSource::EnvFile, ".env file"),
];

fn parse_import(source: ImportSource, raw: &str) -> Result<Vec<ImportedConnection>, String> {
    match source {
        ImportSource::PgAdmin => import_pgadmin_servers_json(raw).map_err(|e| e.to_string()),
        ImportSource::DBeaver => import_dbeaver_data_sources_json(raw).map_err(|e| e.to_string()),
        ImportSource::VsCode => import_vscode_settings(raw).map_err(|e| e.to_string()),
        ImportSource::PgServiceConf => Ok(import_pg_service_conf(raw)),
        ImportSource::PgPass => Ok(import_pgpass(raw)),
        ImportSource::EnvFile => Ok(import_env_file(raw)),
        ImportSource::DatabaseUrl => import_database_url("imported", raw.trim())
            .map(|c| vec![c])
            .map_err(|e| e.to_string()),
    }
}

impl NexqlDesktopApp {
    pub(super) fn save_settings(&mut self) {
        let path = self.env.config_dir.join("settings.json");
        if let Err(why) = self.env.settings.save(&path) {
            self.log(format!("Could not save settings: {why}"));
        }
        self.publish_settings();
    }

    pub(super) fn publish_settings(&self) {
        self.publish(super::windows::Change::Settings(Box::new(
            self.env.settings.clone(),
        )));
    }

    /// Applies the opt-in and privacy mode to the telemetry sender.
    pub(super) fn sync_telemetry(&self) {
        let s = &self.env.settings;
        let on = !self.env.smoke_mode
            && crate::telemetry::allowed(
                s.telemetry_opt_in,
                s.privacy == nexql_state::PrivacyMode::HipaaStrict,
            );
        crate::telemetry::set_enabled(on);
        if on {
            crate::telemetry::track_daily_active();
        }
    }

    pub(super) fn reload_profiles(&mut self) {
        let mut problems = Vec::new();
        let before = std::mem::replace(
            &mut self.config,
            load_config(&self.env.config_path, &mut problems),
        );
        for problem in problems {
            self.log(problem);
        }
        let databases: Vec<(String, String)> = before
            .profiles
            .iter()
            .map(|(name, old)| (name.clone(), super::connect::own_database(old)))
            .collect();
        self.keep_files_on_their_database(&databases);
        self.profile_names = sorted_profile_names(&self.config);
        self.profile_groups = load_profile_groups(&self.env.config_path, &self.profile_names);
        self.profile_envs =
            super::connect::load_profile_envs(&self.env.config_path, &self.profile_names);
        // A parked connection to a profile that changed is not kept, unless it
        // is working: an edit, perhaps in another window, cancels nothing.
        // A working one is held to the new access mode and redone later.
        let mut changed: BTreeSet<String> = before
            .profiles
            .iter()
            .filter(|(name, old)| {
                self.config
                    .profiles
                    .get(*name)
                    .is_none_or(|new| format!("{new:?}") != format!("{old:?}"))
            })
            .map(|(name, _)| name.clone())
            .collect();
        // The desktop's own settings (SSH, pooler) are not in `config`.
        changed.extend(self.workspaces().filter_map(|ws| {
            let name = ws.profile.clone()?;
            (ws.settings? != self.settings_fingerprint(&name)).then_some(name)
        }));
        for name in &changed {
            self.mark_profile_changed(name);
        }
        self.close_parked(|ws| {
            ws.idle() && ws.profile.as_ref().is_some_and(|p| changed.contains(p))
        });
    }

    pub(super) fn import_file(
        &mut self,
        source: ImportSource,
        path: &Path,
        cx: &mut Context<Self>,
    ) {
        let parsed = std::fs::read_to_string(path)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))
            .and_then(|raw| parse_import(source, &raw));
        self.settings_note = match parsed {
            Err(why) => why,
            Ok(connections) => {
                let (mut added, mut skipped, mut failed) = (0, 0, Vec::new());
                for connection in &connections {
                    match save_imported_profile(&self.env.config_path, connection) {
                        Ok(Some(_)) => added += 1,
                        Ok(None) => skipped += 1,
                        Err(err) => failed.push(format!("{}: {err}", connection.name)),
                    }
                }
                self.reload_profiles();
                self.publish(super::windows::Change::Profiles(None));
                let mut note = format!(
                    "Imported {added} connection(s), {skipped} already present. Passwords are not imported."
                );
                if !failed.is_empty() {
                    note.push_str(&format!(" Failed: {}", failed.join("; ")));
                }
                note
            }
        };
        cx.notify();
    }

    fn pick_import(&mut self, source: ImportSource, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let picked = picked.await;
            let _ = this.update(cx, |app, cx| match picked {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.first() {
                        app.import_file(source, path, cx);
                    }
                }
                Ok(Err(err)) => {
                    app.settings_note = format!("The file picker failed: {err}");
                    cx.notify();
                }
                _ => {}
            });
        })
        .detach();
    }

    pub(super) fn finish_onboarding(&mut self) {
        if !self.env.settings.onboarding_done {
            self.env.settings.onboarding_done = true;
            self.save_settings();
        }
    }

    pub(super) fn toggle_autocomplete(&mut self, cx: &mut Context<Self>) {
        let enabled = !self.env.settings.autocomplete;
        self.env.settings.autocomplete = enabled;
        self.install_completion(cx);
        self.save_settings();
        cx.notify();
    }

    /// A settings card in the extension's Settings Hub style: a header band
    /// with the title and a one-line description, then a padded body that
    /// the caller's children fill.
    pub(super) fn section(
        &self,
        title: &'static str,
        description: impl Into<gpui_kit::SharedString>,
    ) -> gpui_kit::Div {
        self.kit().card(title, Some(description.into()))
    }

    /// A monospace, uppercase group label (`.pg-mono-label`).
    pub(super) fn mono_label(&self, text: &'static str, _cx: &Context<Self>) -> gpui_kit::Div {
        div()
            .text_small()
            .font_weight(gpui_kit::FontWeight::MEDIUM)
            .text_color(self.c(self.palette.fg_muted))
            .child(crate::kit::sentence_case(text.to_uppercase().into()))
    }

    /// One setting: a title and a description on the left, its control on
    /// the right. Rows after the first in a card get a hairline above.
    pub(super) fn setting_row(
        &self,
        title: impl Into<gpui_kit::SharedString>,
        description: impl Into<gpui_kit::SharedString>,
        control: impl IntoElement,
    ) -> gpui_kit::Div {
        h_flex()
            .w_full()
            .gap_8()
            .items_center()
            .py_2p5()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .text_ui()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(self.c(self.palette.fg0))
                            .child(title.into()),
                    )
                    .child(self.muted(description.into())),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1p5()
                    .items_center()
                    .child(control),
            )
    }

    /// A hairline between rows inside a card.
    pub(super) fn divider(&self) -> gpui_kit::Div {
        div().w_full().h(zpx(1.)).bg(self.c(self.palette.border))
    }

    /// A segmented control: mutually exclusive options in one tray.
    pub(super) fn choice<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        options: &[(T, &'static str)],
        current: T,
        cx: &mut Context<Self>,
        on_pick: impl Fn(&mut Self, T, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> gpui_kit::Div {
        let kit = self.kit();
        let mut tray = kit.segmented();
        for (idx, (value, label)) in options.iter().enumerate() {
            let value = *value;
            let on_pick = on_pick.clone();
            tray = tray.child(
                kit.segment((id, idx), *label, value == current)
                    .debug_selector(move || format!("{id}-{idx}"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_pick(this, value, window, cx);
                        cx.notify();
                    })),
            );
        }
        tray
    }

    /// An on/off switch bound to a boolean setting.
    pub(super) fn toggle(
        &self,
        id: &'static str,
        on: bool,
        cx: &mut Context<Self>,
        on_change: impl Fn(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let animate = self.settings_form.just_toggled == Some(id);
        self.kit()
            .switch(id, on, animate)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.settings_form.just_toggled = Some(id);
                on_change(this, !on, window, cx);
                cx.notify();
            }))
    }

    /// A figure tile (`.pg-stat`): a mono label over a value.
    pub(super) fn stat_tile(
        &self,
        label: &'static str,
        value: impl Into<gpui_kit::SharedString>,
        color: Option<u32>,
        cx: &Context<Self>,
    ) -> gpui_kit::Div {
        v_flex()
            .flex_1()
            .min_w(zpx(150.))
            .gap_1()
            .px_3p5()
            .py_3()
            .rounded(zpx(8.))
            .bg(self.c(self.palette.bg1))
            .border_1()
            .border_color(self.c(self.palette.border))
            .shadow_sm()
            .child(self.mono_label(label, cx))
            .child(
                div()
                    .text_ui()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .truncate()
                    .text_color(self.c(color.unwrap_or(self.palette.fg0)))
                    .child(value.into()),
            )
    }

    pub(super) fn render_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.settings_page;
        let page_no = SettingsPage::ALL
            .iter()
            .position(|p| *p == page)
            .unwrap_or(0);
        let mut nav = v_flex()
            .id("settings-nav")
            .w(zpx(236.))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .pt_6()
            .pb_6()
            .px_3()
            .gap_0p5()
            .bg(self.ca(self.palette.bg1, 0.9))
            .child(
                v_flex()
                    .px_2()
                    .pb_2()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(tpx(18.))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Settings"),
                    )
                    .child(self.muted("Saved as you go")),
            );
        let mut group = "";
        for (idx, item) in SettingsPage::ALL.into_iter().enumerate() {
            if item.group() != group {
                group = item.group();
                nav = nav.child(
                    div()
                        .px_2()
                        .pt_5()
                        .pb_1p5()
                        .child(self.mono_label(group, cx)),
                );
            }
            let active = item == page;
            let badge = self.settings_badge(item);
            let hover = self.hover_bg();
            let fg0 = self.c(self.palette.fg0);
            nav = nav.child(
                h_flex()
                    .id(("settings-nav-item", idx))
                    .relative()
                    .gap_3()
                    .px_3()
                    .h(zpx(36.))
                    .rounded(zpx(12.))
                    .items_center()
                    .cursor_pointer()
                    .text_ui()
                    .when(active, |el| {
                        el.bg(self.ca(self.palette.accent, 0.13))
                            .text_color(fg0)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                    })
                    .when(!active, |el| {
                        el.text_color(self.c(self.palette.fg1))
                            .hover(move |el| el.bg(hover).text_color(fg0))
                    })
                    .child(Icon::new(item.icon()).size(zpx(16.)).text_color(if active {
                        self.c(self.palette.accent)
                    } else {
                        self.c(self.palette.fg_muted)
                    }))
                    .child(div().flex_1().child(item.label()))
                    .when_some(badge, |el, color| el.child(self.dot(self.c(color), 7.)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.settings_page != item {
                            this.settings_page = item;
                            this.settings_note.clear();
                            this.settings_form.just_toggled = None;
                        }
                        cx.notify();
                    })),
            );
        }

        let header = v_flex()
            .w_full()
            .gap_1p5()
            .pb_5()
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .size(zpx(36.))
                            .rounded(zpx(10.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(self.ca(self.palette.accent, 0.14))
                            .child(
                                Icon::new(page.icon())
                                    .size(zpx(18.))
                                    .text_color(self.c(self.palette.accent)),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(tpx(22.))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .child(page.label()),
                            )
                            .child(
                                div()
                                    .text_ui()
                                    .text_color(self.c(self.palette.fg_muted))
                                    .child(page.blurb()),
                            ),
                    )
                    .child(div().flex_1())
                    .child(
                        self.icon_button("settings-close", LucideIcon::X, "Close settings", false)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.active_rail = RailSection::Sql;
                                cx.notify();
                            })),
                    ),
            )
            .child(div().pt_4().child(self.kit().ribbon(3.)));

        let sections: Vec<gpui_kit::AnyElement> = match page {
            SettingsPage::General => self.render_general_page(cx),
            SettingsPage::Appearance => self.render_appearance_page(cx),
            SettingsPage::Editor => self.render_editor_page(cx),
            SettingsPage::Connections => self.render_connections_page(cx),
            SettingsPage::Privacy => self.render_privacy_page(cx),
            SettingsPage::Ai => self.render_ai_settings_section(cx),
            SettingsPage::Integrations => vec![
                self.render_mcp_section(cx).into_any_element(),
                self.render_tools_section(cx).into_any_element(),
            ],
            SettingsPage::Account => self.render_account_section(cx),
            SettingsPage::Help => self.render_help_section(cx),
        };

        let mut body = v_flex()
            .w_full()
            .max_w(zpx(840.))
            .mx_auto()
            .px_10()
            .pt_10()
            .pb_16()
            .gap_5()
            .child(enter(header, ("settings-header", page_no), 0));
        if !self.settings_note.is_empty() {
            let note_id = {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                self.settings_note.hash(&mut h);
                h.finish() as usize
            };
            body = body.child(enter(
                self.render_settings_note(cx),
                ("settings-note", note_id),
                0,
            ));
        }
        for (idx, section) in sections.into_iter().enumerate() {
            body = body.child(enter(
                div().w_full().child(section),
                ("settings-section", page_no * 64 + idx),
                idx + 1,
            ));
        }

        h_flex()
            .size_full()
            .bg(self.c(self.palette.bg0))
            .child(nav)
            .child(
                div()
                    .id("settings-scroll")
                    .flex_1()
                    .h_full()
                    .overflow_y_scroll()
                    .child(body),
            )
    }

    /// The message under the page header, with an accent edge.
    fn render_settings_note(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        h_flex()
            .w_full()
            .relative()
            .overflow_hidden()
            .gap_3()
            .pl_5()
            .pr_2()
            .py_2p5()
            .rounded(zpx(8.))
            .items_center()
            .bg(self.ca(self.palette.accent, 0.08))
            .border_1()
            .border_color(self.ca(self.palette.accent, 0.28))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(zpx(3.))
                    .bg(self.c(self.palette.accent)),
            )
            .child(
                Icon::new(LucideIcon::Info)
                    .size(zpx(15.))
                    .text_color(self.c(self.palette.accent)),
            )
            .child(div().flex_1().text_ui().child(self.settings_note.clone()))
            .child(
                self.icon_button("settings-note-close", LucideIcon::X, "Dismiss", false)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.settings_note.clear();
                        cx.notify();
                    })),
            )
    }

    /// A dot on a nav entry that needs attention.
    fn settings_badge(&self, page: SettingsPage) -> Option<u32> {
        match page {
            SettingsPage::General if !self.env.settings.onboarding_done => {
                Some(self.palette.accent)
            }
            SettingsPage::Integrations
                if self.env.hub.is_some() && !self.env.allowlist.pending().is_empty() =>
            {
                Some(self.palette.warn)
            }
            SettingsPage::Ai
                if !self.env.settings.ai.kind.is_local()
                    && !self.env.settings.ai.api_key_env.is_empty()
                    && std::env::var_os(&self.env.settings.ai.api_key_env).is_none() =>
            {
                Some(self.palette.warn)
            }
            _ => None,
        }
    }

    fn render_general_page(&self, cx: &mut Context<Self>) -> Vec<gpui_kit::AnyElement> {
        use gpui_kit::IntoElement as _;
        let mut out = Vec::new();
        if !self.env.settings.onboarding_done {
            out.push(
                self.section("Welcome to NexQL Desktop", "Three steps to your first query.")
                    .child(div().text_ui().child(
                        "1. Add a PostgreSQL connection, or import the ones you already have.",
                    ))
                    .child(div().text_ui().child(
                        "2. Every connection opens in READ mode. Switch to WRITE in the top bar when you mean to change data.",
                    ))
                    .child(div().text_ui().child(
                        "3. Open the command palette for commands, themes and objects; Keyboard shortcuts lists every key.",
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                self.button("onboarding-add-btn", "Add a connection", Btn::Primary)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_new_connection_form(window, cx);
                                    })),
                            )
                            .child(
                                self.button("onboarding-done-btn", "Start using NexQL", Btn::Normal)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.finish_onboarding();
                                        this.active_rail = RailSection::Sql;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let settings = &self.env.settings;
        let pm_guard = std::env::current_exe()
            .ok()
            .as_deref()
            .and_then(detect_package_manager)
            .map(|pm| pm.label());
        let channels: Vec<(UpdateChannel, &'static str)> = UpdateChannel::ALL
            .into_iter()
            .map(|c| (c, c.label()))
            .collect();
        out.push(
            self.section("Updates", "Where new versions come from.")
                .child(self.setting_row(
                    "Update channel",
                    match pm_guard {
                        Some(pm) => format!(
                            "Installed with {pm}: updates come from the package manager, not the app."
                        ),
                        None => "Self-update is enabled for this install.".to_string(),
                    },
                    self.choice(
                        "update-channel-btn",
                        &channels,
                        settings.update_channel,
                        cx,
                        |this, channel, _, _| {
                            this.env.settings.update_channel = channel;
                            this.save_settings();
                            this.log(format!("Update channel set to {}", channel.as_str()));
                        },
                    ),
                ))
                .child(self.divider())
                .child(self.setting_row(
                    "Check automatically",
                    "Asks GitHub for new releases a few seconds after start and every hour. Sends nothing about you.",
                    self.toggle(
                        "auto-update-btn",
                        settings.auto_update_check,
                        cx,
                        |this, on, _, _| {
                            this.env.settings.auto_update_check = on;
                            this.save_settings();
                        },
                    ),
                ))
                .child(self.divider())
                .child(self.setting_row(
                    "Check now",
                    self.update_status_line(),
                    self.button("update-check-btn", "Check for updates", Btn::Normal)
                        .on_click(cx.listener(|this, _, _, cx| this.check_for_updates(true, cx))),
                ))
                .into_any_element(),
        );

        out.push(
            self.section(
                "Notifications",
                "System notifications for queries, notebook runs, backups and restores that end while NexQL is not focused.",
            )
            .child(self.setting_row(
                "Notify when long work ends",
                "Shows the connection, whether it worked and how long it took. Never SQL, data or error text.",
                self.toggle(
                    "notify-btn",
                    settings.notify_long_queries,
                    cx,
                    |this, on, _, _| {
                        this.env.settings.notify_long_queries = on;
                        this.save_settings();
                    },
                ),
            ))
            .child(self.divider())
            .child(self.setting_row(
                "Longer than",
                "Shorter runs stay quiet.",
                self.choice(
                    "notify-after-btn",
                    &[(5, "5 s"), (10, "10 s"), (30, "30 s"), (60, "1 min"), (300, "5 min")],
                    settings.notify_after_secs,
                    cx,
                    |this, secs, _, _| {
                        this.env.settings.notify_after_secs = secs;
                        this.save_settings();
                    },
                ),
            ))
            .into_any_element(),
        );

        out.push(
            self.section("Telemetry & diagnostics", "Nothing leaves this device unless you turn it on.")
                .child(self.setting_row(
                    "Usage telemetry",
                    "Allowlisted counters only. Never SQL, results, hostnames or PHI. Off by default.",
                    self.toggle(
                        "telemetry-btn",
                        settings.telemetry_opt_in,
                        cx,
                        |this, on, _, _| {
                            this.env.settings.telemetry_opt_in = on;
                            this.save_settings();
                            this.sync_telemetry();
                        },
                    ),
                ))
                .child(self.divider())
                .child(self.setting_row(
                    "What is sent",
                    "Every event, what is never collected, and how it is used.",
                    self.button("telemetry-info-btn", "Read more", Btn::Normal)
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.open_url("https://nexql.astrx.dev/telemetry")
                        })),
                ))
                .child(self.divider())
                .child(self.setting_row(
                    "Diagnostics bundle",
                    "A sanitized JSON report (versions, settings, tool paths) for bug reports. Written with 0600 permissions.",
                    self.kit().action("export-diag-btn", Some(LucideIcon::FileBraces), "Export", Btn::Normal).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.export_diagnostics_bundle_action(
                                &format!(
                                    "nexql-diagnostics-{}.json",
                                    chrono::Utc::now().format("%Y%m%d_%H%M%S")
                                ),
                                cx,
                            );
                        },
                    )),
                ))
                .into_any_element(),
        );

        let files: [(&'static str, &'static str, PathBuf); 6] = [
            (
                "Connections",
                "Shared with the MCP server and the extension.",
                self.env.config_path.clone(),
            ),
            (
                "Settings",
                "Comments and unknown keys are kept on save.",
                self.env.config_dir.join("settings.json"),
            ),
            (
                "Keyboard shortcuts",
                "Overrides such as {\"run\": \"f5\"}.",
                self.env.config_dir.join("keymap.json"),
            ),
            (
                "Custom themes",
                "VS Code colour theme JSON files.",
                self.env.config_dir.join("themes"),
            ),
            (
                "App data",
                "History, notebooks, backups, exports, spill files.",
                self.env.data_dir.clone(),
            ),
            (
                "Schema index",
                "Shared with the MCP server and the extension.",
                self.env.data_dir.join("dbindex"),
            ),
        ];
        let mono = cx.theme().mono_font_family.clone();
        let mut where_section = self.section(
            "Files & folders",
            "Plain files you can version, sync or edit by hand.",
        );
        for (idx, (title, desc, path)) in files.into_iter().enumerate() {
            let shown = path.display().to_string();
            if idx > 0 {
                where_section = where_section.child(self.divider());
            }
            where_section = where_section.child(
                h_flex()
                    .gap_4()
                    .py_1p5()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_baseline()
                                    .child(
                                        div()
                                            .text_ui()
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .child(title),
                                    )
                                    .child(self.muted(desc)),
                            )
                            .child(
                                div()
                                    .text_small()
                                    .font_family(mono.clone())
                                    .text_color(self.c(self.palette.fg1))
                                    .truncate()
                                    .child(shown.clone()),
                            ),
                    )
                    .child(self.copy_button(
                        ("copy-path", idx),
                        format!("path-{idx}"),
                        shown.clone(),
                        "Copy path",
                        cx,
                    )),
            );
        }
        out.push(where_section.into_any_element());
        out
    }

    fn render_connections_page(&self, cx: &mut Context<Self>) -> Vec<gpui_kit::AnyElement> {
        use gpui_kit::IntoElement as _;
        let mut imports = h_flex().flex_wrap().gap_1p5().items_center();
        for (idx, (source, label)) in IMPORTS.iter().enumerate() {
            let source = *source;
            imports = imports.child(
                self.button(("import-btn", idx), *label, Btn::Normal)
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_import(source, cx))),
            );
        }
        let import = self
            .section(
                "Import",
                "Bring in connections from other tools. Passwords are never imported; you are asked on first connect.",
            )
            .child(imports);

        let startup = self
            .section("Startup", "What NexQL does when the window opens.")
            .child(self.setting_row(
                "Connect at startup",
                "Opens your last connection when NexQL starts. Off: NexQL waits until you connect.",
                self.toggle(
                    "connect-at-startup-btn",
                    self.env.settings.connect_at_startup,
                    cx,
                    |this, on, _, _| {
                        this.env.settings.connect_at_startup = on;
                        this.save_settings();
                    },
                ),
            ));

        let mut list = self
            .section(
                "Your connections",
                "Every profile in config.toml. Passwords stay in your keyring.",
            )
            .child(
                h_flex().child(
                    self.kit()
                        .action(
                            "conn-new-btn",
                            Some(LucideIcon::Plus),
                            "New connection",
                            Btn::Primary,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_new_connection_form(window, cx);
                        })),
                ),
            );
        if self.profile_names.is_empty() {
            list = list.child(
                self.muted("No connections yet. Add one, or import from another tool below."),
            );
        }
        for (idx, name) in self.profile_names.iter().enumerate() {
            let profile = self.config.profiles.get(name);
            let mode = profile
                .and_then(|p| p.access_mode.clone())
                .unwrap_or_else(|| "read".to_string());
            let group = self.profile_groups.get(name).cloned();
            let target = profile
                .map(|p| {
                    let host = p.host.clone().unwrap_or_default();
                    let db = p.dbname.clone().unwrap_or_default();
                    match (host.is_empty(), db.is_empty(), p.url.is_some()) {
                        (false, false, _) => format!("{host} / {db}"),
                        (false, true, _) => host,
                        (true, _, true) => "from URL".to_string(),
                        _ => "PG environment / service".to_string(),
                    }
                })
                .unwrap_or_default();
            let connected = self.ws.profile.as_deref() == Some(name.as_str());
            let is_default = self.config.default_profile.as_deref() == Some(name.as_str());
            let connect = name.clone();
            let edit = name.clone();
            let delete = name.clone();
            let default = name.clone();
            let test = name.clone();
            let tested = self.profile_tests.get(name).cloned();
            list = list.child(
                v_flex()
                    .rounded(zpx(12.))
                    .bg(self.c(self.palette.bg0))
                    .child(
                        h_flex()
                            .gap_2()
                            .py_2()
                            .items_center()
                            .px_3()
                            .child(Icon::new(LucideIcon::Database).size(zpx(15.)).text_color(
                                self.c(if connected {
                                    self.palette.ok
                                } else {
                                    self.palette.fg_muted
                                }),
                            ))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_ui().child(name.clone()))
                                    .child(self.muted(match &group {
                                        Some(g) => format!("{target}   ·   {g}"),
                                        None => target,
                                    })),
                            )
                            .when(is_default, |el| {
                                el.child(self.kit().chip("Default", self.palette.accent))
                            })
                            .child(self.kit().chip(
                                mode.to_uppercase(),
                                match mode.as_str() {
                                    "write" => self.palette.err,
                                    "admin" => self.palette.warn,
                                    _ => self.palette.ok,
                                },
                            ))
                            .child(
                                self.icon_button(
                                    ("settings-default", idx),
                                    LucideIcon::Star,
                                    "Open this connection at startup",
                                    is_default,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.set_default_connection_profile(&default, cx);
                                    },
                                )),
                            )
                            .child(
                                self.icon_button(
                                    ("settings-edit", idx),
                                    LucideIcon::Pencil,
                                    "Edit connection",
                                    false,
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.open_connection_editor_for(&edit, window, cx);
                                    },
                                )),
                            )
                            .child(
                                self.icon_button(
                                    ("settings-delete", idx),
                                    LucideIcon::Trash,
                                    "Delete connection",
                                    false,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.delete_connection_profile(&delete, cx);
                                    },
                                )),
                            )
                            .child(
                                self.button(
                                    ("settings-test", idx),
                                    if matches!(tested, Some(ProfileTest::Running)) {
                                        "Testing…"
                                    } else {
                                        "Test"
                                    },
                                    Btn::Normal,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.test_saved_profile(&test, cx);
                                    },
                                )),
                            )
                            .child(
                                self.button(
                                    ("settings-connect", idx),
                                    if connected { "Connected" } else { "Connect" },
                                    if connected { Btn::Active } else { Btn::Normal },
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.active_rail = RailSection::Sql;
                                        this.sidebar_open = true;
                                        this.connect_profile(&connect, window, cx);
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .when_some(tested, |el, result| {
                        let (is_error, text) = match result {
                            ProfileTest::Running => (false, "Testing…".to_string()),
                            ProfileTest::Passed(msg) => (false, msg),
                            ProfileTest::Failed(msg) => (true, msg),
                        };
                        let color = if is_error {
                            self.palette.err
                        } else {
                            self.palette.ok
                        };
                        el.child(
                            div()
                                .mx_3()
                                .mb_2()
                                .px_3()
                                .py_1p5()
                                .rounded(zpx(10.))
                                .bg(self.ca(color, 0.12))
                                .text_color(self.c(color))
                                .text_small()
                                .child(text),
                        )
                    }),
            );
        }
        vec![
            startup.into_any_element(),
            list.into_any_element(),
            import.into_any_element(),
        ]
    }

    fn render_mcp_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let command = std::env::current_exe()
            .unwrap_or_else(|_| PathBuf::from("nexql-desktop"))
            .display()
            .to_string();
        let mut section = self.section("AI clients (MCP hub)", "Each program that connects through this app needs your approval once. Approval gives read-only access to your databases. Controlling the app is a separate permission.");
        if self.env.hub.is_none() {
            return section.child(self.muted(self.env.hub_note.clone()));
        }
        let mono = cx.theme().mono_font_family.clone();
        let copy = format!("{command} attach");
        section = section.child(
            h_flex()
                .gap_2()
                .pl_3()
                .pr_1()
                .py_1()
                .items_center()
                .rounded(zpx(6.))
                .border_1()
                .border_color(self.c(self.palette.border))
                .bg(self.c(self.palette.bg0))
                .child(self.mono_label("Command", cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_small()
                        .font_family(mono)
                        .child(copy.clone()),
                )
                .child(self.copy_button(
                    "mcp-copy-command",
                    "mcp".into(),
                    copy,
                    "Copy command",
                    cx,
                )),
        );

        for (idx, client) in self.env.allowlist.pending().into_iter().enumerate() {
            let approve = client.key.clone();
            let deny = client.key.clone();
            section = section.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_ui()
                            .text_color(self.c(self.palette.warn))
                            .child(format!("Waiting: {} ({})", client.key, client.command)),
                    )
                    .child(
                        self.button(("mcp-approve", idx), "Approve", Btn::Primary)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.env.allowlist.approve(approve.clone());
                                this.log(format!("Approved MCP client {approve}"));
                                cx.notify();
                            })),
                    )
                    .child(
                        self.button(("mcp-deny", idx), "Dismiss", Btn::Normal)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.env.allowlist.dismiss(&deny);
                                cx.notify();
                            })),
                    ),
            );
        }
        let strict = self.strict_privacy();
        let approved = self.env.allowlist.approved();
        if !approved.is_empty() {
            section = section.child(self.muted(if strict {
                "Controlling the app is not available in HIPAA strict mode."
            } else {
                "Allow control lets a program open pages, read and write the editor and run SQL in this window. Anything that changes something asks you first. It covers every script that program runs, and ends when the app closes. Reconnect the program to see the new tools."
            }));
        }
        for (idx, key) in approved.into_iter().enumerate() {
            let revoke = key.clone();
            let toggle = key.clone();
            let controls = self.env.allowlist.may_control(&key);
            section = section.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_ui()
                            .child(format!("Approved: {key}"))
                            .when(controls, |el| {
                                el.child(self.muted("Can control the app until it closes."))
                            }),
                    )
                    .when(!strict, |el| {
                        el.child(
                            self.button(
                                ("mcp-control", idx),
                                if controls {
                                    "Stop control"
                                } else {
                                    "Allow control"
                                },
                                Btn::Normal,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if controls {
                                        this.env.allowlist.stop_control(&toggle);
                                        this.log(format!("{toggle} can no longer control the app"));
                                    } else if this.env.allowlist.allow_control(&toggle) {
                                        this.log(format!("{toggle} can control the app"));
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                    })
                    .child(
                        self.button(("mcp-revoke", idx), "Revoke", Btn::Danger)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.env.allowlist.revoke(&revoke);
                                this.log(format!("Revoked MCP client {revoke}"));
                                cx.notify();
                            })),
                    ),
            );
        }
        section
    }

    fn check_license_hash(&mut self, cx: &mut Context<Self>) {
        let raw = self.license_key_input.read(cx).value().to_string();
        self.settings_note = if raw.trim().is_empty() {
            "Enter a license key (NXQL-... or PGST-...) first.".to_string()
        } else {
            let digest = hash_license_key(&raw);
            let short = &digest[..12.min(digest.len())];
            format!(
                "Normalized key SHA-256 prefix: {short}... (ready for offline Ed25519 envelope verification)"
            )
        };
        cx.notify();
    }

    fn test_sync_seal(&mut self, cx: &mut Context<Self>) {
        const PASS: &str = "local-verification-passphrase";
        self.settings_note = match require_feature(self.account_tier, PaidFeature::CloudSync) {
            Ok(()) => {
                let sample = br#"{"scope":"settings","ok":true}"#;
                match seal_sync_envelope(&self.device_id, "settings", 1, PASS, sample)
                    .and_then(|env| open_sync_envelope(&env, PASS))
                {
                    Ok(_) => {
                        "Zero-knowledge sync envelope verified (HKDF-SHA256 + ChaCha20-Poly1305)."
                            .to_string()
                    }
                    Err(err) => format!("Sync test failed: {err}"),
                }
            }
            Err(err) => format!("Sync requires a Sponsor or Singularity license ({err})."),
        };
        cx.notify();
    }

    fn render_account_section(&self, cx: &mut Context<Self>) -> Vec<gpui_kit::AnyElement> {
        let tiers: Vec<(AccountTier, &'static str)> = [
            AccountTier::Free,
            AccountTier::Sponsor,
            AccountTier::Singularity,
        ]
        .into_iter()
        .map(|t| (t, t.label()))
        .collect();
        let sync_on = PaidFeature::CloudSync.is_enabled(self.account_tier);
        let short_device: String = self.device_id.chars().take(8).collect();
        let tiles = h_flex()
            .gap_3()
            .flex_wrap()
            .child(self.stat_tile(
                "Tier",
                self.account_tier.label(),
                Some(self.palette.accent),
                cx,
            ))
            .child(self.stat_tile("Device", format!("{short_device}..."), None, cx))
            .child(self.stat_tile(
                "Cloud sync",
                if sync_on { "Available" } else { "Locked" },
                Some(if sync_on {
                    self.palette.ok
                } else {
                    self.palette.fg_muted
                }),
                cx,
            ));

        let license = self
            .section(
                "License",
                "Keys are verified offline against an Ed25519 envelope. Only a hash is ever compared.",
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.license_key_input).small()))
                    .child(
                        self.kit().action(
                            "license-verify-btn",
                            Some(LucideIcon::KeyRound),
                            "Check key",
                            if self.license_key_input.read(cx).value().trim().is_empty() {
                                Btn::Disabled
                            } else {
                                Btn::Primary
                            },
                        )
                            .on_click(cx.listener(|this, _, _, cx| this.check_license_hash(cx))),
                    ),
            )
            .child(self.divider())
            .child(self.setting_row(
                "Preview tier",
                "Try the feature gates of another tier locally. Nothing is purchased or unlocked.",
                self.choice(
                    "account-tier-preview",
                    &tiers,
                    self.account_tier,
                    cx,
                    |this, tier, _, _| {
                        this.account_tier = tier;
                        this.settings_note =
                            format!("Previewing {} tier gates locally.", tier.label());
                    },
                ),
            ));

        let mut features = self.section(
            "Paid features",
            "What the current tier includes. Everything else in NexQL Desktop is free.",
        );
        for (idx, (label, desc, feat)) in [
            (
                "Cloud sync",
                "Settings and saved queries, end-to-end encrypted.",
                PaidFeature::CloudSync,
            ),
            (
                "Multi-device vault",
                "Connection secrets shared across your devices.",
                PaidFeature::MultiDeviceVault,
            ),
            (
                "Shared notebooks",
                "Team notebooks with review history.",
                PaidFeature::TeamSharedNotebooks,
            ),
            (
                "Priority AI gateway",
                "Hosted models without your own key.",
                PaidFeature::PriorityAiGateway,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let on = feat.is_enabled(self.account_tier);
            if idx > 0 {
                features = features.child(self.divider());
            }
            features = features.child(self.setting_row(
                label,
                desc,
                self.kit().pill(
                    if on { "Included" } else { "Locked" },
                    if on {
                        self.palette.ok
                    } else {
                        self.palette.fg_muted
                    },
                ),
            ));
        }
        features = features.child(self.divider()).child(self.setting_row(
            "Sync self-test",
            "Seals and opens a sample envelope on this device (HKDF-SHA256 + ChaCha20-Poly1305).",
            self.kit().action("sync-seal-test-btn", Some(LucideIcon::FlaskConical), "Run test", Btn::Normal)
                .on_click(cx.listener(|this, _, _, cx| this.test_sync_seal(cx))),
        ));

        vec![
            tiles.into_any_element(),
            license.into_any_element(),
            features.into_any_element(),
        ]
    }

    fn export_diagnostics_bundle_action(&mut self, filename: &str, cx: &mut Context<Self>) {
        let path = self.env.data_dir.join("diagnostics").join(filename);
        match crate::diagnostics::write_diagnostics_bundle(
            &path,
            &self.env.config_dir,
            &self.env.data_dir,
        ) {
            Ok(written) => {
                let msg = format!("Wrote sanitized diagnostics to {}", written.display());
                self.settings_note = msg.clone();
                self.log(msg);
            }
            Err(err) => {
                self.settings_note = format!("Diagnostics bundle failed: {err}");
            }
        }
        cx.notify();
    }

    pub(super) fn open_shortcuts_button(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        h_flex()
            .gap_2()
            .items_center()
            .child(
                self.button(id, "Open keyboard shortcuts", Btn::Normal)
                    .on_click(cx.listener(|this, _, window, cx| this.open_shortcuts(window, cx))),
            )
            .children(self.keys_for("shortcuts").map(|keys| self.kbd(keys)))
    }

    fn render_help_section(&self, cx: &mut Context<Self>) -> Vec<gpui_kit::AnyElement> {
        let shortcut_grid = |rows: &[(&'static str, &'static str)]| {
            let mut grid = h_flex().flex_wrap().gap_x_6().gap_y_2();
            for (keys, what) in rows {
                grid = grid.child(
                    h_flex()
                        .w(zpx(340.))
                        .gap_3()
                        .items_center()
                        .child(div().w(zpx(150.)).flex().child(self.kbd(*keys)))
                        .child(
                            div()
                                .text_ui()
                                .text_color(self.c(self.palette.fg1))
                                .child(*what),
                        ),
                );
            }
            grid
        };
        let shortcuts = self
            .section(
                "Shortcuts",
                "Every command has one, and you can change them all.",
            )
            .child(self.open_shortcuts_button("help-open-shortcuts", cx));
        let vim = self
            .section(
                "Vim preset",
                "Active when the keymap preset is Vim. The status bar shows the mode and pending keys.",
            )
            .child(shortcut_grid(&[
                ("i a I A o O", "Insert"),
                ("v V", "Visual, Visual line"),
                ("d c y + motion", "Delete, change, yank"),
                ("dd yy cc x p P", "Line edits and paste"),
                ("u  Ctrl R  .", "Undo, redo, repeat"),
                ("/ ? n N * #", "Search"),
                ("m{a-z}  '{a-z}", "Set and jump to marks"),
                ("\"{reg}", "Named registers"),
                ("iw aw i( a\"", "Text objects"),
                (":w :q :run :explain", "Save, close, run, explain"),
            ]));
        let support = self
            .section(
                "Support",
                "Both outputs are secret-free: no SQL, hostnames, passwords or keys.",
            )
            .child(self.setting_row(
                "Diagnostics bundle",
                "Writes nexql-diagnostics-latest.json to the app data folder with 0600 permissions.",
                self.kit().action("export-diagnostics-btn", Some(LucideIcon::FileBraces), "Export", Btn::Normal).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.export_diagnostics_bundle_action("nexql-diagnostics-latest.json", cx);
                    }),
                ),
            ))
            .child(self.divider())
            .child(self.setting_row(
                "Report an issue",
                "Copies a GitHub issue template with your versions and settings filled in.",
                self.kit().action(
                    "copy-issue-prefill-btn",
                    Some(LucideIcon::Copy),
                    "Copy template",
                    Btn::Normal,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    let md = crate::diagnostics::issue_prefill_markdown(&this.env.settings);
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(md));
                    this.settings_note =
                        "Copied secret-free GitHub issue template to clipboard.".to_string();
                    cx.notify();
                })),
            ));
        vec![
            shortcuts.into_any_element(),
            vim.into_any_element(),
            support.into_any_element(),
        ]
    }
}

#[cfg(test)]
mod tests {
    use nexql_hub::read_desktop_profile;

    #[test]
    fn save_profile_persists_optional_desktop_group() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let mut form = super::super::connection_form::ParsedConnectionForm {
            name: "analytics_ro".into(),
            password: None,
            proxy_password: None,
            profile: Default::default(),
            desktop: Default::default(),
        };
        form.profile.host = Some("db.internal".into());
        form.profile.port = Some(5432);
        form.profile.dbname = Some("analytics".into());
        form.profile.user = Some("reader".into());
        form.profile.access_mode = Some("read".into());
        form.desktop.group = Some("Analytics".into());
        let saved =
            super::super::connection_form::save_profile_to_disk(&config_path, form).unwrap();
        assert_eq!(saved, "analytics_ro");

        let desktop = read_desktop_profile(&config_path, "analytics_ro").unwrap();
        assert_eq!(desktop.group.as_deref(), Some("Analytics"));
    }
}
