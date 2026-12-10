//! Settings: first-run guide, adding and importing connections, MCP client
//! approval and preferences.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::{Sizable as _, h_flex, input::Input, v_flex};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use nexql_conn::{params_from_url, store_profile_password};
use nexql_hub::{
    ImportSource, ImportedConnection, SharedProfileUpdate, import_database_url,
    import_dbeaver_data_sources_json, import_pg_service_conf, import_pgadmin_servers_json,
    import_pgpass, import_vscode_settings, load_and_update_profile_lossless, save_imported_profile,
};

use super::connect::{load_config, sorted_profile_names};
use super::ui::Btn;
use super::{NexqlDesktopApp, RailSection, UiEvent};
use crate::completion::SqlCompletion;

const IMPORTS: &[(ImportSource, &str)] = &[
    (ImportSource::VsCode, "VS Code settings.json"),
    (ImportSource::PgAdmin, "pgAdmin servers.json"),
    (ImportSource::DBeaver, "DBeaver data-sources.json"),
    (ImportSource::PgServiceConf, "pg_service.conf"),
    (ImportSource::PgPass, ".pgpass"),
];

fn parse_import(source: ImportSource, raw: &str) -> Result<Vec<ImportedConnection>, String> {
    match source {
        ImportSource::PgAdmin => import_pgadmin_servers_json(raw).map_err(|e| e.to_string()),
        ImportSource::DBeaver => import_dbeaver_data_sources_json(raw).map_err(|e| e.to_string()),
        ImportSource::VsCode => import_vscode_settings(raw).map_err(|e| e.to_string()),
        ImportSource::PgServiceConf => Ok(import_pg_service_conf(raw)),
        ImportSource::PgPass => Ok(import_pgpass(raw)),
        ImportSource::DatabaseUrl => import_database_url("imported", raw.trim())
            .map(|c| vec![c])
            .map_err(|e| e.to_string()),
    }
}

/// Saves a new profile. The password goes to the keyring, never into the file.
fn add_profile(config_path: &Path, name: &str, url: &str) -> Result<String, String> {
    let connection = import_database_url(name, url).map_err(|e| e.to_string())?;
    let password = params_from_url(url).map_err(|e| e.to_string())?.password;
    let saved = save_imported_profile(config_path, &connection)
        .map_err(|e| e.to_string())?
        .ok_or("That connection is already in your list.")?;
    if let Some(password) = password.filter(|p| !p.is_empty()) {
        let stored = store_profile_password(&saved, &password).map_err(|e| {
            format!("The connection was added but its password was not stored: {e}")
        })?;
        let update = SharedProfileUpdate {
            credential_provider: Some(stored.provider),
            password_file: stored.password_file,
            ..Default::default()
        };
        load_and_update_profile_lossless(config_path, &saved, &update)
            .map_err(|e| e.to_string())?;
    }
    Ok(saved)
}

impl NexqlDesktopApp {
    pub(super) fn save_settings(&mut self) {
        let path = self.env.config_dir.join("settings.json");
        if let Err(why) = self.env.settings.save(&path) {
            self.log(format!("Could not save settings: {why}"));
        }
    }

    pub(super) fn reload_profiles(&mut self) {
        let mut problems = Vec::new();
        self.config = load_config(&self.env.config_path, &mut problems);
        for problem in problems {
            self.log(problem);
        }
        self.profile_names = sorted_profile_names(&self.config);
    }

    pub(super) fn add_connection(&mut self, cx: &mut Context<Self>) {
        let name = self
            .connection_name_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let url = self
            .connection_url_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if name.is_empty() || url.is_empty() {
            self.settings_note = "Enter a name and a postgres:// URL.".into();
        } else if self.config.profiles.contains_key(&name) {
            // Checked first so an existing password is never overwritten.
            self.settings_note = format!("A connection called \"{name}\" already exists.");
        } else {
            self.settings_note = "Saving...".into();
            let path = self.env.config_path.clone();
            let events = self.events.clone();
            self.env.runtime.spawn_blocking(move || {
                let _ = events.send(UiEvent::ConnectionAdded(add_profile(&path, &name, &url)));
            });
        }
        cx.notify();
    }

    pub(super) fn on_connection_added(
        &mut self,
        result: Result<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reload_profiles();
        match result {
            Ok(name) => {
                for input in [&self.connection_name_input, &self.connection_url_input] {
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                }
                self.settings_note = format!("Added \"{name}\".");
                self.finish_onboarding();
                self.sidebar_open = true;
                self.connect_profile(&name, cx);
            }
            Err(why) => self.settings_note = why,
        }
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

    fn finish_onboarding(&mut self) {
        if !self.env.settings.onboarding_done {
            self.env.settings.onboarding_done = true;
            self.save_settings();
        }
    }

    fn toggle_autocomplete(&mut self, cx: &mut Context<Self>) {
        let enabled = !self.env.settings.autocomplete;
        self.env.settings.autocomplete = enabled;
        for editor in [&self.editor, &self.notebook_editor] {
            let index = Rc::clone(&self.schema_index);
            editor.update(cx, |editor, _| {
                editor.lsp_mut().completion_provider =
                    enabled.then(|| Rc::new(SqlCompletion { index }) as _);
            });
        }
        self.save_settings();
        cx.notify();
    }

    fn section(&self, title: &'static str) -> gpui_kit::Div {
        v_flex()
            .p_3()
            .gap_2()
            .border_1()
            .border_color(self.c(self.palette.border_strong))
            .child(div().text_sm().child(title))
    }

    pub(super) fn render_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut page = v_flex().p_4().gap_3().max_w(px(820.));

        if !self.env.settings.onboarding_done {
            page = page.child(
                self.section("Welcome to NexQL Desktop")
                    .child(div().text_xs().child(
                        "1. Add a PostgreSQL connection below, or import the ones you already have.",
                    ))
                    .child(div().text_xs().child(
                        "2. Every connection opens in READ mode. Switch to WRITE in the top bar when you mean to change data.",
                    ))
                    .child(div().text_xs().child(
                        "3. Press Ctrl+K for commands, themes and objects.",
                    ))
                    .child(
                        h_flex().child(
                            self.button("onboarding-done-btn", "Start using NexQL", Btn::Primary)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.finish_onboarding();
                                    this.active_rail = RailSection::Sql;
                                    cx.notify();
                                })),
                        ),
                    ),
            );
        }

        let mut imports = h_flex()
            .flex_wrap()
            .gap_1p5()
            .items_center()
            .child(self.muted("Import:"));
        for (idx, (source, label)) in IMPORTS.iter().enumerate() {
            let source = *source;
            imports = imports.child(
                self.button(("import-btn", idx), *label, Btn::Normal)
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_import(source, cx))),
            );
        }
        page = page.child(
            self.section("Connections")
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .w(px(160.))
                                .child(Input::new(&self.connection_name_input).xsmall()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.connection_url_input).xsmall()),
                        )
                        .child(
                            self.button("save-connection-btn", "Add", Btn::Primary)
                                .on_click(cx.listener(|this, _, _, cx| this.add_connection(cx))),
                        ),
                )
                .child(imports)
                .when(!self.settings_note.is_empty(), |el| {
                    el.child(div().text_xs().child(self.settings_note.clone()))
                })
                .child(self.muted(format!(
                    "Stored in {} (shared with the NexQL MCP server). Passwords go to your keyring.",
                    self.env.config_path.display()
                ))),
        );

        page = page.child(self.render_mcp_section(cx));

        let settings = &self.env.settings;
        page = page.child(
            self.section("Preferences")
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(self.muted(format!("Theme: {}", self.palette.label)))
                        .child(
                            self.button("pick-theme-btn", "Change...", Btn::Normal)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_palette_with(":", window, cx);
                                })),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(self.muted("Autocomplete"))
                        .child(
                            self.button(
                                "toggle-autocomplete-btn",
                                if settings.autocomplete { "On" } else { "Off" },
                                if settings.autocomplete {
                                    Btn::Active
                                } else {
                                    Btn::Normal
                                },
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_autocomplete(cx))),
                        ),
                )
                .child(self.muted(format!(
                    "Results kept in memory: {} MB. Privacy mode: {:?}. Change these in settings.json, then restart.",
                    settings.results_memory_mb, settings.privacy
                )))
                .child(self.muted(format!(
                    "settings.json, keymap.json and themes/ live in {}",
                    self.env.config_dir.display()
                ))),
        );

        div()
            .id("settings-scroll")
            .size_full()
            .overflow_y_scroll()
            .bg(self.c(self.palette.bg0))
            .child(page)
    }

    fn render_mcp_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let command = std::env::current_exe()
            .unwrap_or_else(|_| PathBuf::from("nexql-desktop"))
            .display()
            .to_string();
        let mut section = self.section("AI clients (MCP)");
        if self.env.hub.is_none() {
            return section.child(self.muted(self.env.hub_note.clone()));
        }
        section = section
            .child(self.muted(
                "AI tools can query your connections, read-only, through this app. Each program needs your approval once.",
            ))
            .child(div().text_xs().child(format!(
                "MCP server command: {command}   argument: attach"
            )));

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
                            .text_xs()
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
        for (idx, key) in self.env.allowlist.approved().into_iter().enumerate() {
            let revoke = key.clone();
            section = section.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().text_xs().child(format!("Approved: {key}")))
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
}
