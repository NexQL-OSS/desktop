//! Settings: first-run guide, adding and importing connections, MCP client
//! approval and preferences.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::{Sizable as _, h_flex, input::Input, v_flex};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use nexql_account::{
    AccountTier, PaidFeature, UpdateChannel, detect_package_manager, hash_license_key,
    open_sync_envelope, require_feature, seal_sync_envelope,
};
use nexql_ai::AiProviderKind;
use nexql_conn::{params_from_url, store_profile_password};
use nexql_hub::{
    ImportSource, ImportedConnection, SharedProfileUpdate, import_database_url,
    import_dbeaver_data_sources_json, import_pg_service_conf, import_pgadmin_servers_json,
    import_pgpass, import_vscode_settings, load_and_update_profile_lossless, save_imported_profile,
};

use super::connect::{load_config, load_profile_groups, sorted_profile_names};
use super::ui::Btn;
use super::ui::TextScale as _;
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
fn add_profile(
    config_path: &Path,
    name: &str,
    url: &str,
    group: Option<&str>,
) -> Result<String, String> {
    let connection = import_database_url(name, url).map_err(|e| e.to_string())?;
    let password = params_from_url(url).map_err(|e| e.to_string())?.password;
    let saved = save_imported_profile(config_path, &connection)
        .map_err(|e| e.to_string())?
        .ok_or("That connection is already in your list.")?;
    let desktop_group = group
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(str::to_string);
    let stored = match password.filter(|p| !p.is_empty()) {
        Some(password) => Some(store_profile_password(&saved, &password).map_err(|e| {
            format!("The connection was added but its password was not stored: {e}")
        })?),
        None => None,
    };
    if stored.is_some() || desktop_group.is_some() {
        let update = SharedProfileUpdate {
            credential_provider: stored.as_ref().map(|s| s.provider.clone()),
            password_file: stored.and_then(|s| s.password_file),
            desktop_group,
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
        self.profile_groups = load_profile_groups(&self.env.config_path, &self.profile_names);
    }

    pub(super) fn add_connection(&mut self, cx: &mut Context<Self>) {
        let name = self
            .connection_name_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let group = self
            .connection_group_input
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
                let group_opt = (!group.is_empty()).then_some(group.as_str());
                let _ = events.send(UiEvent::ConnectionAdded(add_profile(
                    &path, &name, &url, group_opt,
                )));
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
                for input in [
                    &self.connection_name_input,
                    &self.connection_group_input,
                    &self.connection_url_input,
                ] {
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

    /// A settings card: rounded, raised, with a title row.
    fn section(&self, title: &'static str) -> gpui_kit::Div {
        v_flex()
            .p_4()
            .gap_2p5()
            .rounded(px(8.))
            .bg(self.c(self.palette.bg1))
            .border_1()
            .border_color(self.c(self.palette.border))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(title),
            )
    }

    pub(super) fn render_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut page = v_flex()
            .w_full()
            .max_w(px(880.))
            .mx_auto()
            .px_6()
            .py_6()
            .gap_4()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Settings"),
                    )
                    .child(self.muted(
                        "Connections, appearance, editor behaviour and the MCP hub. Stored in ~/.config/nexql.",
                    )),
            );

        if !self.env.settings.onboarding_done {
            page = page.child(
                self.section("Welcome to NexQL Desktop")
                    .child(div().text_ui().child(
                        "1. Add a PostgreSQL connection below, or import the ones you already have.",
                    ))
                    .child(div().text_ui().child(
                        "2. Every connection opens in READ mode. Switch to WRITE in the top bar when you mean to change data.",
                    ))
                    .child(div().text_ui().child(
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
                                .child(Input::new(&self.connection_name_input).small()),
                        )
                        .child(
                            div()
                                .w(px(140.))
                                .child(Input::new(&self.connection_group_input).small()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.connection_url_input).small()),
                        )
                        .child(
                            self.button("save-connection-btn", "Add", Btn::Primary)
                                .on_click(cx.listener(|this, _, _, cx| this.add_connection(cx))),
                        ),
                )
                .child(imports)
                .when(!self.settings_note.is_empty(), |el| {
                    el.child(div().text_ui().child(self.settings_note.clone()))
                })
                .child(self.muted(format!(
                    "Stored in {} (shared with the NexQL MCP server). Passwords go to your keyring.",
                    self.env.config_path.display()
                ))),
        );

        page = page.child(self.render_mcp_section(cx));
        page = page.child(self.render_ai_settings_section(cx));
        page = page.child(self.render_account_section(cx));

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
                        .child(self.muted(format!("Keymap preset: {}", settings.keymap_preset)))
                        .child(
                            self.button(
                                "keymap-standard-btn",
                                "Standard",
                                if settings.keymap_preset != "vim" {
                                    Btn::Active
                                } else {
                                    Btn::Normal
                                },
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.env.settings.keymap_preset = "standard".to_string();
                                this.vim.reset();
                                this.save_settings();
                                this.log("Keymap preset set to standard");
                                cx.notify();
                            })),
                        )
                        .child(
                            self.button(
                                "keymap-vim-btn",
                                "Vim",
                                if settings.keymap_preset == "vim" {
                                    Btn::Active
                                } else {
                                    Btn::Normal
                                },
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.env.settings.keymap_preset = "vim".to_string();
                                this.vim.reset();
                                this.save_settings();
                                this.log("Keymap preset set to vim");
                                cx.notify();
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
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(self.muted("Telemetry"))
                        .child(
                            self.button(
                                "toggle-telemetry-btn",
                                if settings.telemetry_opt_in {
                                    "On (allowlisted counters, zero SQL/PHI)"
                                } else {
                                    "Off (default)"
                                },
                                if settings.telemetry_opt_in {
                                    Btn::Active
                                } else {
                                    Btn::Normal
                                },
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.env.settings.telemetry_opt_in =
                                    !this.env.settings.telemetry_opt_in;
                                this.save_settings();
                                cx.notify();
                            })),
                        )
                        .child(
                            self.button("export-diag-btn", "Export diagnostics bundle", Btn::Normal)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.export_diagnostics_bundle_action(
                                        &format!(
                                            "nexql-diagnostics-{}.json",
                                            chrono::Utc::now().format("%Y%m%d_%H%M%S")
                                        ),
                                        cx,
                                    );
                                })),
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

        page = page.child(self.render_help_section(cx));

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
            .child(div().text_ui().child(format!(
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
        for (idx, key) in self.env.allowlist.approved().into_iter().enumerate() {
            let revoke = key.clone();
            section = section.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().text_ui().child(format!("Approved: {key}")))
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

    fn render_ai_settings_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ai = &self.env.settings.ai;
        let mut providers = h_flex().flex_wrap().gap_1p5().items_center();
        for (idx, kind) in AiProviderKind::ALL.into_iter().enumerate() {
            let active = ai.kind == kind;
            providers = providers.child(
                self.button(
                    ("ai-prov", idx),
                    kind.label(),
                    if active { Btn::Active } else { Btn::Normal },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.env.settings.ai.kind = kind;
                    this.env.settings.ai.model = kind.default_model().into();
                    this.env.settings.ai.base_url = kind.default_base_url().into();
                    this.env.settings.ai.api_key_env = kind.default_api_key_env().into();
                    this.save_settings();
                    cx.notify();
                })),
            );
        }

        self.section("AI Planner")
            .child(self.muted(
                "Outbound prompts enforce PrivacyBoundary (SQL literals scrubbed, PHI redacted). API keys come from environment variables only.",
            ))
            .child(providers)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(self.muted(format!(
                        "Model: {}   Env var: {}",
                        ai.model,
                        if ai.api_key_env.is_empty() {
                            "(none)"
                        } else {
                            ai.api_key_env.as_str()
                        }
                    )))
                    .child(
                        self.button(
                            "ai-cloud-hipaa-btn",
                            if ai.allow_cloud_under_hipaa {
                                "Cloud under HIPAA: Allowed"
                            } else {
                                "Cloud under HIPAA: Blocked"
                            },
                            if ai.allow_cloud_under_hipaa {
                                Btn::Danger
                            } else {
                                Btn::Active
                            },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.env.settings.ai.allow_cloud_under_hipaa =
                                !this.env.settings.ai.allow_cloud_under_hipaa;
                            this.save_settings();
                            cx.notify();
                        })),
                    ),
            )
    }

    fn render_account_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tiers = [
            AccountTier::Free,
            AccountTier::Sponsor,
            AccountTier::Singularity,
        ];
        let mut tier_row = h_flex().gap_1p5().items_center().flex_wrap();
        for (idx, tier) in tiers.into_iter().enumerate() {
            let active = self.account_tier == tier;
            tier_row = tier_row.child(
                self.button(
                    ("account-tier-preview", idx),
                    tier.label(),
                    if active { Btn::Active } else { Btn::Normal },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.account_tier = tier;
                    this.settings_note = format!("Previewing {} tier gates locally.", tier.label());
                    cx.notify();
                })),
            );
        }

        let gates = [
            ("Cloud Sync", PaidFeature::CloudSync),
            ("Multi-Device Vault", PaidFeature::MultiDeviceVault),
            ("Shared Notebooks", PaidFeature::TeamSharedNotebooks),
            ("Priority AI Gateway", PaidFeature::PriorityAiGateway),
        ]
        .into_iter()
        .map(|(label, feat)| {
            let state = if feat.is_enabled(self.account_tier) {
                "Enabled"
            } else {
                "Locked"
            };
            format!("{label}: {state}")
        })
        .collect::<Vec<_>>()
        .join("   |   ");

        let current_channel = self.env.settings.update_channel;
        let mut channel_row = h_flex().gap_1p5().items_center().flex_wrap();
        channel_row = channel_row.child(self.muted("Update channel:"));
        for (idx, channel) in UpdateChannel::ALL.into_iter().enumerate() {
            let active = current_channel == channel;
            channel_row = channel_row.child(
                self.button(
                    ("update-channel-btn", idx),
                    channel.label(),
                    if active { Btn::Active } else { Btn::Normal },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.env.settings.update_channel = channel;
                    this.save_settings();
                    this.log(format!("Update channel set to {}", channel.as_str()));
                    cx.notify();
                })),
            );
        }
        let pm_guard = std::env::current_exe()
            .ok()
            .as_deref()
            .and_then(detect_package_manager)
            .map_or("none (self-update enabled)", |pm| pm.label());
        channel_row = channel_row.child(self.muted(format!("Package guard: {pm_guard}")));

        self.section("Account, License & Sync")
            .child(self.muted(format!(
                "Device ID: {}   Tier: {}",
                self.device_id,
                self.account_tier.label()
            )))
            .child(self.muted(gates))
            .child(tier_row)
            .child(channel_row)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.license_key_input).small()))
                    .child(
                        self.button("license-verify-btn", "Check key hash", Btn::Normal)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let raw = this.license_key_input.read(cx).value().to_string();
                                if raw.trim().is_empty() {
                                    this.settings_note =
                                        "Enter a license key (NXQL-... or PGST-...) first."
                                            .to_string();
                                } else {
                                    let digest = hash_license_key(&raw);
                                    let short = &digest[..12.min(digest.len())];
                                    this.settings_note = format!(
                                        "Normalized key SHA-256 prefix: {short}... (ready for offline Ed25519 envelope verification)"
                                    );
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        self.button("sync-seal-test-btn", "Test Sync Seal", Btn::Normal)
                            .on_click(cx.listener(|this, _, _, cx| {
                                match require_feature(this.account_tier, PaidFeature::CloudSync) {
                                    Ok(()) => {
                                        let sample = br#"{"scope":"settings","ok":true}"#;
                                        match seal_sync_envelope(
                                            &this.device_id,
                                            "settings",
                                            1,
                                            "local-verification-passphrase",
                                            sample,
                                        )
                                        .and_then(|env| {
                                            open_sync_envelope(
                                                &env,
                                                "local-verification-passphrase",
                                            )
                                        }) {
                                            Ok(_) => {
                                                this.settings_note =
                                                    "Zero-knowledge sync envelope verified (HKDF-SHA256 + ChaCha20-Poly1305)."
                                                        .to_string();
                                            }
                                            Err(err) => {
                                                this.settings_note = format!("Sync test failed: {err}");
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        this.settings_note = format!(
                                            "Sync requires Sponsor or Singularity license ({err})."
                                        );
                                    }
                                }
                                cx.notify();
                            })),
                    ),
            )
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

    fn render_help_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        self.section("Help, Keyboard Cheat Sheet & Support")
            .child(self.muted(format!(
                "Active keymap preset: {}   (overrides supported in keymap.json)",
                self.env.settings.keymap_preset
            )))
            .child(self.muted(
                "Ctrl+K Palette   |   Ctrl+Enter Run   |   Ctrl+Shift+Enter Explain   |   Ctrl+S Save",
            ))
            .child(self.muted(
                "Ctrl+T / Ctrl+W New / Close Tab   |   Ctrl+B Sidebar   |   Ctrl+J Panel   |   Esc Close Overlay",
            ))
            .child(self.muted(
                "Vim preset: i a I A o O, v V, d c y + motion, dd yy cc, x p P u Ctrl+R   |   :w Save   :q Close Tab   :run Run   :explain Explain",
            ))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(
                        self.button(
                            "export-diagnostics-btn",
                            "Export Diagnostics (0600)",
                            Btn::Normal,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.export_diagnostics_bundle_action(
                                "nexql-diagnostics-latest.json",
                                cx,
                            );
                        })),
                    )
                    .child(
                        self.button("copy-issue-prefill-btn", "Copy Issue Prefill", Btn::Normal)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let md = crate::diagnostics::issue_prefill_markdown(
                                    &this.env.settings,
                                );
                                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(md));
                                this.settings_note =
                                    "Copied secret-free GitHub issue template to clipboard."
                                        .to_string();
                                cx.notify();
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use nexql_hub::read_desktop_profile;

    use super::*;

    #[test]
    fn add_profile_persists_optional_desktop_group() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let saved = add_profile(
            &config_path,
            "analytics_ro",
            "postgres://reader@db.internal:5432/analytics",
            Some("  Analytics  "),
        )
        .unwrap();
        assert_eq!(saved, "analytics_ro");

        let desktop = read_desktop_profile(&config_path, "analytics_ro").unwrap();
        assert_eq!(desktop.group.as_deref(), Some("Analytics"));
    }
}
