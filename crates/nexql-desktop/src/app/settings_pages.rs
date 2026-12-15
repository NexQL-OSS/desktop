//! Settings pages for appearance, editor and keys, privacy and data, AI and
//! PostgreSQL client tools, with the form state they edit.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, Sizable as _, h_flex, input::Input, input::InputState, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    KeyBinding, NoAction, ParentElement as _, PathPromptOptions, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use nexql_ai::AiProviderKind;
use nexql_state::PrivacyMode;
use nexql_theme::{ThemeKind, builtin_themes, load_custom_themes};

use super::NexqlDesktopApp;
use super::ui::Btn;
use super::ui::TextScale as _;
use crate::settings::{DEFAULT_KEYS, Settings, load_keymap, set_keymap_entry};

/// A page of the Settings screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettingsPage {
    General,
    Appearance,
    Editor,
    Connections,
    Privacy,
    Ai,
    Integrations,
    Account,
    Help,
}

impl SettingsPage {
    pub(super) const ALL: [Self; 9] = [
        Self::General,
        Self::Appearance,
        Self::Editor,
        Self::Connections,
        Self::Privacy,
        Self::Ai,
        Self::Integrations,
        Self::Account,
        Self::Help,
    ];

    /// The page a palette command names.
    pub(super) fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.key() == key)
    }

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Appearance => "appearance",
            Self::Editor => "editor",
            Self::Connections => "connections",
            Self::Privacy => "privacy",
            Self::Ai => "ai",
            Self::Integrations => "integrations",
            Self::Account => "account",
            Self::Help => "help",
        }
    }

    /// The nav group a page sits under.
    pub(super) fn group(self) -> &'static str {
        match self {
            Self::General | Self::Appearance | Self::Editor => "Workspace",
            Self::Connections | Self::Privacy => "Data",
            Self::Ai | Self::Integrations => "Intelligence",
            Self::Account | Self::Help => "Account",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Editor => "Editor & keys",
            Self::Connections => "Connections",
            Self::Privacy => "Privacy & data",
            Self::Ai => "AI assistant",
            Self::Integrations => "Integrations",
            Self::Account => "Account",
            Self::Help => "Help",
        }
    }

    pub(super) fn blurb(self) -> &'static str {
        match self {
            Self::General => "Updates, telemetry, diagnostics and where NexQL keeps its files.",
            Self::Appearance => {
                "Colour theme for the whole window. Custom VS Code themes load too."
            }
            Self::Editor => "Keymap preset, autocomplete and keyboard shortcuts.",
            Self::Connections => "Add, import and open PostgreSQL connections.",
            Self::Privacy => "What is kept on disk, for how long, and how much stays in memory.",
            Self::Ai => "The model behind the assistant, its key and its monthly budget.",
            Self::Integrations => {
                "AI clients that query through this app, and pg_dump / psql tools."
            }
            Self::Account => "License tier, paid features and encrypted sync.",
            Self::Help => "Shortcuts, diagnostics and filing an issue.",
        }
    }

    pub(super) fn icon(self) -> LucideIcon {
        match self {
            Self::General => LucideIcon::Settings,
            Self::Appearance => LucideIcon::Palette,
            Self::Editor => LucideIcon::SquarePen,
            Self::Connections => LucideIcon::Database,
            Self::Privacy => LucideIcon::Shield,
            Self::Ai => LucideIcon::Sparkles,
            Self::Integrations => LucideIcon::Plug,
            Self::Account => LucideIcon::KeyRound,
            Self::Help => LucideIcon::Info,
        }
    }
}

/// Picks the themes shown under one heading.
type KindFilter = fn(ThemeKind) -> bool;

/// Human names for the bindable commands in `DEFAULT_KEYS`.
fn command_label(command: &str) -> &'static str {
    match command {
        "palette" => "Command palette",
        "run" => "Run query",
        "explain" => "Explain query",
        "save_query" => "Save query",
        "new_tab" => "New tab",
        "close_tab" => "Close tab",
        "close_overlay" => "Close overlay",
        "toggle_sidebar" => "Toggle sidebar",
        "toggle_panel" => "Toggle results panel",
        _ => "Command",
    }
}

/// Shows `ctrl-shift-enter` as `Ctrl Shift Enter`.
fn pretty_keys(keys: &str) -> String {
    keys.split_whitespace()
        .map(|stroke| {
            stroke
                .split('-')
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => first.to_uppercase().chain(chars).collect(),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Accepts a memory budget in MB between 32 MB and 16 GB.
fn parse_memory_mb(raw: &str) -> Result<u32, String> {
    let mb: u32 = raw
        .trim()
        .trim_end_matches(|c: char| c.eq_ignore_ascii_case(&'b') || c.eq_ignore_ascii_case(&'m'))
        .trim()
        .parse()
        .map_err(|_| "Enter a whole number of megabytes, e.g. 512.".to_string())?;
    if !(32..=16_384).contains(&mb) {
        return Err("Pick between 32 MB and 16384 MB.".into());
    }
    Ok(mb)
}

/// Accepts a monthly budget in US dollars, 0 to 10000.
fn parse_budget(raw: &str) -> Result<f64, String> {
    let usd: f64 = raw
        .trim()
        .trim_start_matches('$')
        .trim()
        .parse()
        .map_err(|_| "Enter the budget in dollars, e.g. 25.".to_string())?;
    if !usd.is_finite() || !(0.0..=10_000.0).contains(&usd) {
        return Err("Pick a budget between $0 and $10000.".into());
    }
    Ok(usd)
}

/// An environment variable name: letters, digits and underscores.
fn valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Inputs and transient state of the Settings pages.
pub(super) struct SettingsForm {
    theme_filter: Entity<InputState>,
    results_mb: Entity<InputState>,
    pg_tools_dir: Entity<InputState>,
    ai_model: Entity<InputState>,
    ai_base_url: Entity<InputState>,
    ai_key_env: Entity<InputState>,
    ai_budget: Entity<InputState>,
    key_input: Entity<InputState>,
    /// The command whose shortcut is being changed.
    key_target: Option<&'static str>,
    /// Bindings as `keymap.json` and the defaults give them.
    keymap: BTreeMap<&'static str, String>,
    /// Set when a shortcut changed this session; they apply on the next launch.
    keys_changed: bool,
    /// Asked before HIPAA-strict privacy is turned off.
    confirm_privacy_downgrade: bool,
    /// The privacy mode the state store was opened with.
    privacy_at_start: PrivacyMode,
    tool_report: Vec<(String, String, bool)>,
    tools_checking: bool,
    /// The switch flipped last, so only it animates.
    pub(super) just_toggled: Option<&'static str>,
    /// What was copied last, shown as a check for a moment.
    pub(super) copied: Option<String>,
}

impl SettingsForm {
    /// The text fields, for redrawing the page while they are edited.
    pub(super) fn inputs(&self) -> Vec<Entity<InputState>> {
        vec![
            self.theme_filter.clone(),
            self.results_mb.clone(),
            self.pg_tools_dir.clone(),
            self.ai_model.clone(),
            self.ai_base_url.clone(),
            self.ai_key_env.clone(),
            self.ai_budget.clone(),
        ]
    }

    pub(super) fn new(
        settings: &Settings,
        config_dir: &Path,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let mut input = |placeholder: &'static str, value: String| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let (keymap, _) = load_keymap(&config_dir.join("keymap.json"), |_| true);
        Self {
            theme_filter: input("Filter themes...", String::new()),
            results_mb: input("256", settings.results_memory_mb.to_string()),
            pg_tools_dir: input(
                "Folder holding psql, pg_dump and pg_restore",
                settings.pg_tools_dir.clone().unwrap_or_default(),
            ),
            ai_model: input("Model id", settings.ai.model.clone()),
            ai_base_url: input("https://...", settings.ai.base_url.clone()),
            ai_key_env: input("e.g. ANTHROPIC_API_KEY", settings.ai.api_key_env.clone()),
            ai_budget: input("25", format!("{}", settings.ai.monthly_budget_usd)),
            key_input: input("e.g. ctrl-shift-r or f5", String::new()),
            key_target: None,
            keymap,
            keys_changed: false,
            confirm_privacy_downgrade: false,
            privacy_at_start: settings.privacy,
            tool_report: Vec::new(),
            tools_checking: false,
            just_toggled: None,
            copied: None,
        }
    }
}

impl NexqlDesktopApp {
    /// Copies `text` and shows a check on the button keyed `key` briefly.
    pub(super) fn copy_with_feedback(&mut self, key: String, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
        self.settings_form.copied = Some(key.clone());
        let timer = cx
            .background_executor()
            .timer(std::time::Duration::from_millis(1600));
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |app, cx| {
                if app.settings_form.copied.as_deref() == Some(key.as_str()) {
                    app.settings_form.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// A copy icon that turns into a check after it is used.
    pub(super) fn copy_button(
        &self,
        id: impl Into<gpui_kit::ElementId>,
        key: String,
        text: String,
        tooltip: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let done = self.settings_form.copied.as_deref() == Some(key.as_str());
        let button = self.icon_button(
            id,
            if done {
                LucideIcon::Check
            } else {
                LucideIcon::Copy
            },
            if done { "Copied" } else { tooltip },
            done,
        );
        button.on_click(
            cx.listener(move |this, _, _, cx| {
                this.copy_with_feedback(key.clone(), text.clone(), cx)
            }),
        )
    }

    pub(super) fn form_value(&self, input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_string()
    }

    fn set_form_value(
        input: &Entity<InputState>,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        input.update(cx, |input, cx| input.set_value(value, window, cx));
    }

    // ----- Appearance -------------------------------------------------------

    pub(super) fn reload_custom_themes(&mut self, cx: &mut Context<Self>) {
        self.custom_themes = load_custom_themes(&self.env.config_dir.join("themes"));
        self.settings_note = format!(
            "Loaded {} custom theme(s) from {}.",
            self.custom_themes.len(),
            self.env.config_dir.join("themes").display()
        );
        cx.notify();
    }

    pub(super) fn render_appearance_page(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        struct Swatch {
            id: String,
            label: String,
            kind: ThemeKind,
            bg0: u32,
            bg1: u32,
            fg0: u32,
            fg_muted: u32,
            accent: u32,
            border: u32,
            custom: bool,
        }
        let filter = self
            .form_value(&self.settings_form.theme_filter, cx)
            .to_lowercase();
        let swatches: Vec<Swatch> = self
            .custom_themes
            .iter()
            .map(|t| Swatch {
                id: t.id.clone(),
                label: t.label.clone(),
                kind: t.kind,
                bg0: t.bg0,
                bg1: t.bg1,
                fg0: t.fg0,
                fg_muted: t.fg_muted,
                accent: t.accent,
                border: t.border,
                custom: true,
            })
            .chain(builtin_themes().iter().map(|t| Swatch {
                id: t.id.to_string(),
                label: t.label.to_string(),
                kind: t.kind,
                bg0: t.bg0,
                bg1: t.bg1,
                fg0: t.fg0,
                fg_muted: t.fg_muted,
                accent: t.accent,
                border: t.border,
                custom: false,
            }))
            .filter(|s| filter.is_empty() || s.label.to_lowercase().contains(&filter))
            .collect();

        let groups: [(&'static str, KindFilter); 3] = [
            ("Dark", |k| k == ThemeKind::Dark),
            ("Light", |k| k == ThemeKind::Light),
            ("High contrast", ThemeKind::is_high_contrast),
        ];
        let mut section = self
            .section(
                "Theme",
                "Applies to the whole window at once and is saved to settings.json.",
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(px(240.))
                            .child(Input::new(&self.settings_form.theme_filter).small()),
                    )
                    .child(self.muted(format!("Current: {}", self.palette.label)))
                    .child(div().flex_1())
                    .child(
                        self.kit()
                            .action(
                                "reload-themes-btn",
                                Some(LucideIcon::RefreshCw),
                                "Reload custom themes",
                                Btn::Ghost,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.reload_custom_themes(cx))),
                    ),
            );
        if swatches.is_empty() {
            section = section.child(self.muted("No theme matches that filter."));
        }
        let mut idx = 0usize;
        for (title, belongs) in groups {
            let members: Vec<&Swatch> = swatches.iter().filter(|s| belongs(s.kind)).collect();
            if members.is_empty() {
                continue;
            }
            let mut grid = h_flex().flex_wrap().gap_2();
            for swatch in members {
                let selected = swatch.id == self.palette.id;
                let id = swatch.id.clone();
                let kit = self.kit();
                grid = grid.child(
                    v_flex()
                        .id(("theme-swatch", idx))
                        .w(px(176.))
                        .rounded(px(8.))
                        .overflow_hidden()
                        .cursor_pointer()
                        .border_2()
                        .border_color(if selected {
                            self.c(self.palette.accent)
                        } else {
                            self.c(self.palette.border)
                        })
                        .hover(|el| el.border_color(self.c(self.palette.border_strong)))
                        .child(
                            h_flex()
                                .h(px(58.))
                                .bg(kit.c(swatch.bg0))
                                .child(
                                    div()
                                        .w(px(36.))
                                        .h_full()
                                        .bg(kit.c(swatch.bg1))
                                        .border_r_1()
                                        .border_color(kit.c(swatch.border)),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .p_2()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(kit.c(swatch.fg0))
                                                .child("SELECT"),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .w(px(28.))
                                                        .h(px(5.))
                                                        .rounded(px(3.))
                                                        .bg(kit.c(swatch.accent)),
                                                )
                                                .child(
                                                    div()
                                                        .w(px(44.))
                                                        .h(px(5.))
                                                        .rounded(px(3.))
                                                        .bg(kit.c(swatch.fg_muted)),
                                                ),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .px_2()
                                .py_1p5()
                                .gap_1p5()
                                .items_center()
                                .bg(self.c(self.palette.bg0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_ui()
                                        .child(swatch.label.clone()),
                                )
                                .when(swatch.custom, |el| el.child(self.kbd("custom")))
                                .when(selected, |el| {
                                    el.child(
                                        Icon::new(LucideIcon::Check)
                                            .size(px(13.))
                                            .text_color(self.c(self.palette.accent)),
                                    )
                                }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.switch_theme(&id, cx))),
                );
                idx += 1;
            }
            section = section.child(self.label(title)).child(grid);
        }
        let themes = section.child(self.muted(format!(
            "Drop VS Code colour theme JSON files into {} and press Reload. Ctrl+K then : switches themes from anywhere.",
            self.env.config_dir.join("themes").display()
        )));
        let motion = self
            .section("Motion", "How the window moves between views.")
            .child(self.setting_row(
                "Reduce motion",
                "Pages and panels appear at once instead of fading in, and switches snap.",
                self.toggle(
                    "reduce-motion-btn",
                    self.env.settings.reduce_motion,
                    cx,
                    |this, on, _, _| {
                        this.env.settings.reduce_motion = on;
                        crate::kit::set_reduce_motion(on);
                        this.save_settings();
                    },
                ),
            ));
        vec![themes.into_any_element(), motion.into_any_element()]
    }

    // ----- Editor & keys ----------------------------------------------------

    fn start_rebind(&mut self, command: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_form.key_target = Some(command);
        let current = self
            .settings_form
            .keymap
            .get(command)
            .cloned()
            .unwrap_or_default();
        let input = self.settings_form.key_input.clone();
        Self::set_form_value(&input, current, window, cx);
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn save_rebind(&mut self, keys: Option<String>, cx: &mut Context<Self>) {
        let Some(command) = self.settings_form.key_target else {
            return;
        };
        let keys = keys.unwrap_or_else(|| self.form_value(&self.settings_form.key_input, cx));
        let keys = keys.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(bad) = keys.split_whitespace().find(|stroke| {
            KeyBinding::load(stroke, Box::new(NoAction), None, false, None, cx).is_err()
        }) {
            self.settings_note = format!("\"{bad}\" is not a key combination.");
            cx.notify();
            return;
        }
        if let Some((other, _)) = self
            .settings_form
            .keymap
            .iter()
            .find(|(c, k)| **c != command && **k == keys)
        {
            self.settings_note = format!(
                "{} is already bound to {}.",
                pretty_keys(&keys),
                command_label(other)
            );
            cx.notify();
            return;
        }
        let path = self.env.config_dir.join("keymap.json");
        match set_keymap_entry(&path, command, &keys) {
            Ok(()) => {
                self.settings_form.keymap.insert(command, keys.clone());
                self.settings_form.key_target = None;
                self.settings_form.keys_changed = true;
                self.settings_note = format!(
                    "{} is now {}. Restart NexQL to use the new shortcut.",
                    command_label(command),
                    pretty_keys(&keys)
                );
            }
            Err(why) => self.settings_note = format!("Could not save keymap.json: {why}"),
        }
        cx.notify();
    }

    fn set_keymap_preset(&mut self, preset: &str) {
        self.env.settings.keymap_preset = preset.to_string();
        self.vim.reset();
        self.save_settings();
        self.log(format!("Keymap preset set to {preset}"));
    }

    pub(super) fn render_editor_page(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let settings = &self.env.settings;
        let vim = settings.keymap_preset == "vim";
        let behaviour = self
            .section("Editing", "How the SQL and notebook editors behave.")
            .child(self.setting_row(
                "Keymap preset",
                "Vim makes the SQL and notebook editors modal (Normal, Insert, Visual). The status bar shows the mode.",
                self.choice(
                    "keymap-btn",
                    &[(false, "Standard"), (true, "Vim")],
                    vim,
                    cx,
                    |this, vim, _, _| this.set_keymap_preset(if vim { "vim" } else { "standard" }),
                ),
            ))
            .child(self.divider())
            .child(self.setting_row(
                "Autocomplete",
                "Suggest tables, columns and keywords from the schema index as you type.",
                self.toggle(
                    "autocomplete-btn",
                    settings.autocomplete,
                    cx,
                    |this, on, _, cx| {
                        if this.env.settings.autocomplete != on {
                            this.toggle_autocomplete(cx);
                        }
                    },
                ),
            ));

        let mut keys = self.section(
            "Keyboard shortcuts",
            "Saved to keymap.json with your comments kept. Changes apply the next time NexQL starts.",
        );
        for (idx, (command, default)) in DEFAULT_KEYS.iter().enumerate() {
            let command: &'static str = command;
            let current = self
                .settings_form
                .keymap
                .get(command)
                .cloned()
                .unwrap_or_else(|| default.to_string());
            let editing = self.settings_form.key_target == Some(command);
            let customised = current != *default;
            let mut row = h_flex()
                .gap_2()
                .py_1()
                .items_center()
                .border_t_1()
                .border_color(self.c(self.palette.border))
                .child(
                    v_flex()
                        .flex_1()
                        .child(div().text_ui().child(command_label(command)))
                        .when(customised, |el| {
                            el.child(self.muted(format!("Default {}", pretty_keys(default))))
                        }),
                );
            if editing {
                let reset = default.to_string();
                row = row
                    .child(
                        div()
                            .w(px(200.))
                            .child(Input::new(&self.settings_form.key_input).small()),
                    )
                    .child(
                        self.button(("key-save", idx), "Save", Btn::Primary)
                            .on_click(cx.listener(|this, _, _, cx| this.save_rebind(None, cx))),
                    )
                    .when(customised, |el| {
                        el.child(
                            self.button(("key-reset", idx), "Default", Btn::Normal)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.save_rebind(Some(reset.clone()), cx)
                                })),
                        )
                    })
                    .child(
                        self.button(("key-cancel", idx), "Cancel", Btn::Normal)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.settings_form.key_target = None;
                                cx.notify();
                            })),
                    );
            } else {
                row = row.child(self.kbd(pretty_keys(&current))).child(
                    self.icon_button(
                        ("key-edit", idx),
                        LucideIcon::Pencil,
                        "Change shortcut",
                        false,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_rebind(command, window, cx)
                    })),
                );
            }
            keys = keys.child(row);
        }
        if self.settings_form.keys_changed {
            keys = keys.child(
                div()
                    .text_ui()
                    .text_color(self.c(self.palette.warn))
                    .child("Restart NexQL to apply shortcut changes."),
            );
        }
        vec![behaviour.into_any_element(), keys.into_any_element()]
    }

    // ----- Privacy & data ---------------------------------------------------

    fn set_privacy(&mut self, mode: PrivacyMode) {
        self.settings_form.confirm_privacy_downgrade = false;
        if self.env.settings.privacy == mode {
            return;
        }
        self.env.settings.privacy = mode;
        self.save_settings();
        self.log(format!("Privacy mode set to {mode:?}"));
    }

    fn apply_results_memory(
        &mut self,
        mb: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let parsed = match mb {
            Some(mb) => Ok(mb),
            None => parse_memory_mb(&self.form_value(&self.settings_form.results_mb, cx)),
        };
        match parsed {
            Ok(mb) => {
                self.env.settings.results_memory_mb = mb;
                self.save_settings();
                let bytes = self.env.settings.results_budget_bytes();
                self.table
                    .update(cx, |table, _| table.delegate_mut().set_spill_budget(bytes));
                let input = self.settings_form.results_mb.clone();
                Self::set_form_value(&input, mb.to_string(), window, cx);
                self.settings_note = format!(
                    "Results keep up to {mb} MB in memory; the rest spills to an encrypted file."
                );
            }
            Err(why) => self.settings_note = why,
        }
        cx.notify();
    }

    pub(super) fn render_privacy_page(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let settings = &self.env.settings;
        let strict = settings.privacy == PrivacyMode::HipaaStrict;
        let pending_restart = settings.privacy != self.settings_form.privacy_at_start;
        let mode_card = |id: &'static str,
                         icon: LucideIcon,
                         title: &'static str,
                         points: [&'static str; 3],
                         selected: bool| {
            let mut card = v_flex()
                .id(id)
                .debug_selector(|| id.to_string())
                .flex_1()
                .min_w(px(260.))
                .gap_2()
                .p_3p5()
                .rounded(px(8.))
                .cursor_pointer()
                .border_1()
                .bg(if selected {
                    self.ca(self.palette.accent, 0.08)
                } else {
                    self.c(self.palette.bg0)
                })
                .border_color(if selected {
                    self.ca(self.palette.accent, 0.6)
                } else {
                    self.c(self.palette.border)
                })
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(Icon::new(icon).size(px(16.)).text_color(if selected {
                            self.c(self.palette.accent)
                        } else {
                            self.c(self.palette.fg_muted)
                        }))
                        .child(
                            div()
                                .flex_1()
                                .text_ui()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(
                            div()
                                .size(px(16.))
                                .rounded(px(8.))
                                .border_1()
                                .flex()
                                .items_center()
                                .justify_center()
                                .border_color(if selected {
                                    self.c(self.palette.accent)
                                } else {
                                    self.c(self.palette.border_strong)
                                })
                                .when(selected, |el| {
                                    el.child(
                                        div()
                                            .size(px(8.))
                                            .rounded(px(4.))
                                            .bg(self.c(self.palette.accent)),
                                    )
                                }),
                        ),
                );
            for point in points {
                card = card.child(
                    h_flex()
                        .gap_2()
                        .items_start()
                        .child(
                            Icon::new(LucideIcon::Check)
                                .size(px(12.))
                                .mt(px(2.))
                                .text_color(self.c(self.palette.fg_muted)),
                        )
                        .child(self.muted(point)),
                );
            }
            card
        };
        let mut privacy = self
            .section(
                "Privacy mode",
                "Controls what history keeps on this device. The state database is encrypted either way.",
            )
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        mode_card(
                            "privacy-strict-btn",
                            LucideIcon::ShieldAlert,
                            "HIPAA strict",
                            [
                                "Literals stripped from saved SQL",
                                "History kept 30 days, no result snapshots",
                                "Cloud AI off unless you allow it",
                            ],
                            strict,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_privacy(PrivacyMode::HipaaStrict);
                            cx.notify();
                        })),
                    )
                    .child(
                        mode_card(
                            "privacy-standard-btn",
                            LucideIcon::Shield,
                            "Standard",
                            [
                                "Full SQL text saved in history",
                                "History kept 90 days",
                                "For databases without regulated data",
                            ],
                            !strict,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.env.settings.privacy == PrivacyMode::HipaaStrict {
                                this.settings_form.confirm_privacy_downgrade = true;
                            }
                            cx.notify();
                        })),
                    ),
            );
        if self.settings_form.confirm_privacy_downgrade {
            // The text wraps and the buttons sit on their own row, so the
            // confirm button stays inside the column at any width.
            privacy = privacy.child(
                v_flex()
                    .gap_2()
                    .p_2()
                    .rounded(px(6.))
                    .bg(self.ca(self.palette.err, 0.10))
                    .border_1()
                    .border_color(self.ca(self.palette.err, 0.4))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .child(
                                Icon::new(LucideIcon::TriangleAlert)
                                    .size(px(14.))
                                    .mt(px(2.))
                                    .flex_shrink_0()
                                    .text_color(self.c(self.palette.err)),
                            )
                            .child(div().flex_1().min_w_0().text_ui().child(
                                "Standard mode writes full SQL, including literal values, to history on this device. Only switch if no regulated data passes through NexQL.",
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                self.button(
                                    "privacy-downgrade-confirm",
                                    "Switch to Standard",
                                    Btn::Danger,
                                )
                                .debug_selector(|| "privacy-downgrade-confirm".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_privacy(PrivacyMode::Standard);
                                    cx.notify();
                                })),
                            )
                            .child(
                                self.button("privacy-downgrade-cancel", "Keep strict", Btn::Normal)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.settings_form.confirm_privacy_downgrade = false;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }
        if pending_restart {
            privacy = privacy.child(
                div()
                    .text_ui()
                    .text_color(self.c(self.palette.warn))
                    .child("Restart NexQL to apply the new privacy mode to local history."),
            );
        }

        let presets: Vec<(u32, &'static str)> = vec![
            (128, "128 MB"),
            (256, "256 MB"),
            (512, "512 MB"),
            (1024, "1 GB"),
            (2048, "2 GB"),
        ];
        let memory = self
            .section(
                "Result memory",
                "Large results stay responsive: rows past this budget spill to disk.",
            )
            .child(self.setting_row(
                "Rows kept in memory",
                "Per result set. Beyond this, pages spill to an encrypted temporary file that is deleted when the result closes.",
                self.choice(
                    "results-mb-btn",
                    &presets,
                    settings.results_memory_mb,
                    cx,
                    |this, mb, window, cx| this.apply_results_memory(Some(mb), window, cx),
                ),
            ))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(self.muted("Custom (MB)"))
                    .child(
                        div()
                            .w(px(100.))
                            .child(Input::new(&self.settings_form.results_mb).small()),
                    )
                    .when(
                        self.form_value(&self.settings_form.results_mb, cx)
                            != settings.results_memory_mb.to_string(),
                        |el| {
                            el.child(
                                self.kit()
                                    .action("results-mb-apply", None, "Apply", Btn::Primary)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.apply_results_memory(None, window, cx)
                                    })),
                            )
                        },
                    ),
            );
        vec![privacy.into_any_element(), memory.into_any_element()]
    }

    // ----- AI ---------------------------------------------------------------

    fn pick_ai_provider(
        &mut self,
        kind: AiProviderKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ai = &mut self.env.settings.ai;
        if ai.kind != kind {
            ai.kind = kind;
            ai.model = kind.default_model().into();
            ai.base_url = kind.default_base_url().into();
            ai.api_key_env = kind.default_api_key_env().into();
        }
        let (model, url, env) = (
            ai.model.clone(),
            ai.base_url.clone(),
            ai.api_key_env.clone(),
        );
        let form = &self.settings_form;
        let (m, u, e) = (
            form.ai_model.clone(),
            form.ai_base_url.clone(),
            form.ai_key_env.clone(),
        );
        Self::set_form_value(&m, model, window, cx);
        Self::set_form_value(&u, url, window, cx);
        Self::set_form_value(&e, env, window, cx);
        self.save_settings();
        cx.notify();
    }

    /// Whether the AI fields differ from what is saved.
    fn ai_form_dirty(&self, cx: &App) -> bool {
        let ai = &self.env.settings.ai;
        let form = &self.settings_form;
        let budget_changed = parse_budget(&self.form_value(&form.ai_budget, cx))
            .map_or(true, |b| (b - ai.monthly_budget_usd).abs() > f64::EPSILON);
        self.form_value(&form.ai_model, cx) != ai.model
            || self.form_value(&form.ai_base_url, cx) != ai.base_url
            || self.form_value(&form.ai_key_env, cx) != ai.api_key_env
            || budget_changed
    }

    /// Puts the AI fields back to the saved values.
    fn reset_ai_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ai = self.env.settings.ai.clone();
        let form = &self.settings_form;
        let pairs = [
            (form.ai_model.clone(), ai.model),
            (form.ai_base_url.clone(), ai.base_url),
            (form.ai_key_env.clone(), ai.api_key_env),
            (form.ai_budget.clone(), format!("{}", ai.monthly_budget_usd)),
        ];
        for (input, value) in pairs {
            Self::set_form_value(&input, value, window, cx);
        }
        cx.notify();
    }

    /// The footer of an editable card: "All changes saved" at rest, and
    /// Discard / Save once something changed.
    pub(super) fn render_save_bar(
        &self,
        key: &'static str,
        dirty: bool,
        cx: &mut Context<Self>,
        on_save: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        on_discard: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        if !dirty {
            return h_flex()
                .gap_1p5()
                .items_center()
                .h(px(30.))
                .child(
                    Icon::new(LucideIcon::Check)
                        .size(px(13.))
                        .text_color(self.c(self.palette.ok)),
                )
                .child(self.muted("All changes saved"))
                .into_any_element();
        }
        crate::kit::enter(
            h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .child(self.dot(self.c(self.palette.warn), 7.))
                .child(div().flex_1().text_ui().child("Unsaved changes"))
                .child(
                    self.kit()
                        .action(
                            gpui_kit::SharedString::from(format!("discard-{key}")),
                            None,
                            "Discard",
                            Btn::Ghost,
                        )
                        .on_click(
                            cx.listener(move |this, _, window, cx| on_discard(this, window, cx)),
                        ),
                )
                .child(
                    self.kit()
                        .action(
                            gpui_kit::SharedString::from(format!("save-{key}")),
                            Some(LucideIcon::Check),
                            "Save changes",
                            Btn::Primary,
                        )
                        .on_click(
                            cx.listener(move |this, _, window, cx| on_save(this, window, cx)),
                        ),
                ),
            ("save-bar", key.len()),
            0,
        )
        .into_any_element()
    }

    fn save_ai_form(&mut self, cx: &mut Context<Self>) {
        let model = self.form_value(&self.settings_form.ai_model, cx);
        let base_url = self.form_value(&self.settings_form.ai_base_url, cx);
        let key_env = self.form_value(&self.settings_form.ai_key_env, cx);
        let budget = match parse_budget(&self.form_value(&self.settings_form.ai_budget, cx)) {
            Ok(budget) => budget,
            Err(why) => {
                self.settings_note = why;
                cx.notify();
                return;
            }
        };
        let kind = self.env.settings.ai.kind;
        if kind != AiProviderKind::Offline && model.is_empty() {
            self.settings_note = "Enter a model id.".into();
        } else if !base_url.is_empty()
            && !(base_url.starts_with("https://") || base_url.starts_with("http://"))
        {
            self.settings_note = "The base URL must start with https:// or http://.".into();
        } else if !kind.is_local() && base_url.starts_with("http://") {
            self.settings_note =
                "Cloud providers need an https:// base URL so the key is never sent in clear text."
                    .into();
        } else if !key_env.is_empty() && !valid_env_name(&key_env) {
            self.settings_note = "The key setting takes the NAME of an environment variable (letters, digits, _), never the key itself.".into();
        } else {
            let mut config = self.env.settings.ai.clone();
            config.model = model;
            config.base_url = base_url;
            config.api_key_env = key_env;
            config.monthly_budget_usd = budget;
            self.settings_note = match self.host_set_ai_config(config, cx) {
                Ok(()) => "AI settings saved.".into(),
                Err(why) => format!("Could not save settings: {why}"),
            };
        }
        cx.notify();
    }

    pub(super) fn render_ai_settings_section(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let ai = &self.env.settings.ai;
        let providers: Vec<(AiProviderKind, &'static str)> = AiProviderKind::ALL
            .into_iter()
            .map(|k| (k, k.label()))
            .collect();
        let kit = self.kit();
        let mut providers_row = kit.segmented().flex_wrap();
        for (idx, (kind, label)) in providers.into_iter().enumerate() {
            providers_row = providers_row.child(
                kit.segment(("ai-prov", idx), label, ai.kind == kind)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pick_ai_provider(kind, window, cx)
                    })),
            );
        }
        let key_state = if ai.kind.is_local() || ai.api_key_env.is_empty() {
            None
        } else {
            Some(std::env::var_os(&ai.api_key_env).is_some())
        };
        let strict = self.env.settings.privacy == PrivacyMode::HipaaStrict;
        let field = |label: &'static str, input: &Entity<InputState>| {
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .w(px(170.))
                        .text_small()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(self.c(self.palette.fg1))
                        .child(label),
                )
                .child(div().flex_1().child(Input::new(input).small()))
        };

        let spent = self.ai.budget.spent_usd;
        let ratio = if ai.monthly_budget_usd > 0.0 {
            (spent / ai.monthly_budget_usd).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let tiles = h_flex()
            .gap_3()
            .flex_wrap()
            .child(self.stat_tile("Provider", ai.kind.label(), Some(self.palette.accent), cx))
            .child(self.stat_tile(
                "Model",
                if ai.kind == AiProviderKind::Offline {
                    "Local rules".to_string()
                } else {
                    ai.model.clone()
                },
                None,
                cx,
            ))
            .child(
                self.stat_tile(
                    "This month",
                    format!("${spent:.2} of ${:.2}", ai.monthly_budget_usd),
                    None,
                    cx,
                )
                .child(
                    div()
                        .w_full()
                        .h(px(4.))
                        .rounded(px(2.))
                        .bg(self.ca(self.palette.fg0, 0.08))
                        .child(
                            div()
                                .h_full()
                                .w(gpui_kit::relative(ratio))
                                .rounded(px(2.))
                                .bg(self.c(if ratio > 0.9 {
                                    self.palette.warn
                                } else {
                                    self.palette.accent
                                })),
                        ),
                ),
            );
        let provider = self
            .section(
                "Provider",
                "Prompts pass the privacy boundary first: SQL literals are scrubbed and PHI is redacted. Offline uses no network.",
            )
            .child(providers_row)
            .child(self.divider())
            .when(ai.kind != AiProviderKind::Offline, |el| {
                el.child(field("Model", &self.settings_form.ai_model))
                    .child(field("Base URL", &self.settings_form.ai_base_url))
                    .when(!ai.kind.is_local(), |el| {
                        el.child(field("API key variable", &self.settings_form.ai_key_env))
                    })
            })
            .child(field("Monthly budget (USD)", &self.settings_form.ai_budget))
            .child(self.divider())
            .child(self.render_save_bar(
                "ai",
                self.ai_form_dirty(cx),
                cx,
                |this, _, cx| this.save_ai_form(cx),
                |this, window, cx| this.reset_ai_form(window, cx),
            ))
            .when_some(key_state, |el, set| {
                el.child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(self.dot(
                            self.c(if set { self.palette.ok } else { self.palette.warn }),
                            7.,
                        ))
                        .child(self.muted(if set {
                            format!("{} is set in this session's environment.", ai.api_key_env)
                        } else {
                            format!(
                                "{} is not set. Export it before starting NexQL; keys are never stored in settings.",
                                ai.api_key_env
                            )
                        })),
                )
            });

        let cloud = self.section("Cloud models under HIPAA", "A deliberate opt-in, off by default.").child(self.setting_row(
            "Allow cloud providers in HIPAA strict mode",
            if strict {
                "Blocked by default. Allow only if you have a BAA with the provider. Prompts are still scrubbed."
            } else {
                "Applies when privacy mode is HIPAA strict. Standard mode already allows cloud providers."
            },
            self.toggle(
                "ai-cloud-hipaa-btn",
                ai.allow_cloud_under_hipaa,
                cx,
                |this, allow, _, _| {
                    this.env.settings.ai.allow_cloud_under_hipaa = allow;
                    this.save_settings();
                },
            ),
        ));
        vec![
            tiles.into_any_element(),
            provider.into_any_element(),
            cloud.into_any_element(),
        ]
    }

    // ----- PostgreSQL client tools -----------------------------------------

    fn save_tools_dir(
        &mut self,
        value: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw = value.unwrap_or_else(|| self.form_value(&self.settings_form.pg_tools_dir, cx));
        let raw = raw.trim().to_string();
        if !raw.is_empty() && !Path::new(&raw).is_dir() {
            self.settings_note = format!("{raw} is not a folder.");
            cx.notify();
            return;
        }
        self.env.settings.pg_tools_dir = (!raw.is_empty()).then(|| raw.clone());
        self.save_settings();
        let input = self.settings_form.pg_tools_dir.clone();
        Self::set_form_value(&input, raw.clone(), window, cx);
        self.settings_note = if raw.is_empty() {
            "Using psql / pg_dump from PATH and NexQL's tools folder.".into()
        } else {
            format!("Looking for psql / pg_dump in {raw} first.")
        };
        self.check_pg_tools(cx);
    }

    fn browse_tools_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.first().cloned()
            {
                let _ = this.update_in(cx, |app, window, cx| {
                    app.save_tools_dir(Some(path.display().to_string()), window, cx)
                });
            }
        })
        .detach();
    }

    pub(super) fn check_pg_tools(&mut self, cx: &mut Context<Self>) {
        let user_dir: Option<PathBuf> = self
            .env
            .settings
            .pg_tools_dir
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let data_dir = self.env.data_dir.clone();
        self.settings_form.tools_checking = true;
        let task = cx.background_executor().spawn(async move {
            ["psql", "pg_dump", "pg_restore"]
                .into_iter()
                .map(|tool| {
                    match crate::pg_tools::resolve_tool(tool, user_dir.as_deref(), &data_dir, None)
                    {
                        Some(r) => (
                            tool.to_string(),
                            format!(
                                "{}  ({}, {})",
                                r.version_line.as_deref().unwrap_or("version unknown"),
                                r.binary.display(),
                                r.source.label()
                            ),
                            true,
                        ),
                        None => (tool.to_string(), "not found".to_string(), false),
                    }
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let report = task.await;
            let _ = this.update(cx, |app, cx| {
                app.settings_form.tool_report = report;
                app.settings_form.tools_checking = false;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_tools_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let form = &self.settings_form;
        let mut section = self
            .section(
                "PostgreSQL client tools",
                "Used by backup, restore and the psql terminal. Looked up here first, then NexQL's tools folder, then PATH.",
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&form.pg_tools_dir).small()))
                    .child(
                        self.icon_button("tools-browse", LucideIcon::FolderOpen, "Browse", false)
                            .on_click(cx.listener(|this, _, window, cx| this.browse_tools_dir(window, cx))),
                    )
                    .when(
                        self.form_value(&form.pg_tools_dir, cx)
                            != self.env.settings.pg_tools_dir.clone().unwrap_or_default(),
                        |el| {
                            el.child(
                                self.kit()
                                    .action("tools-save", Some(LucideIcon::Check), "Save", Btn::Primary)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_tools_dir(None, window, cx)
                                    })),
                            )
                        },
                    )
                    .when(self.env.settings.pg_tools_dir.is_some(), |el| {
                        el.child(self.button("tools-clear", "Clear", Btn::Normal).on_click(
                            cx.listener(|this, _, window, cx| {
                                this.save_tools_dir(Some(String::new()), window, cx)
                            }),
                        ))
                    }),
            )
            .child(
                h_flex().gap_2().items_center().child(
                    self.kit().action(
                        "tools-check",
                        Some(if form.tools_checking {
                            LucideIcon::LoaderCircle
                        } else {
                            LucideIcon::Wrench
                        }),
                        if form.tools_checking {
                            "Checking..."
                        } else {
                            "Check tools"
                        },
                        Btn::Normal,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.check_pg_tools(cx))),
                ),
            );
        for (tool, status, found) in &form.tool_report {
            section = section.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(self.dot(
                        self.c(if *found {
                            self.palette.ok
                        } else {
                            self.palette.warn
                        }),
                        7.,
                    ))
                    .child(div().w(px(90.)).text_ui().child(tool.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(self.muted(status.clone())),
                    ),
            );
        }
        section
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_and_budget_inputs_are_validated() {
        assert_eq!(parse_memory_mb("512"), Ok(512));
        assert_eq!(parse_memory_mb(" 1024 MB "), Ok(1024));
        assert!(parse_memory_mb("8").is_err());
        assert!(parse_memory_mb("lots").is_err());
        assert_eq!(parse_budget("$40"), Ok(40.0));
        assert_eq!(parse_budget("0"), Ok(0.0));
        assert!(parse_budget("-1").is_err());
        assert!(parse_budget("NaN").is_err());
    }

    #[test]
    fn key_env_must_be_a_variable_name_not_a_key() {
        assert!(valid_env_name("ANTHROPIC_API_KEY"));
        assert!(!valid_env_name("sk-ant-abc123"));
        assert!(!valid_env_name("1KEY"));
        assert!(!valid_env_name(""));
    }

    #[test]
    fn shortcuts_read_like_keys() {
        assert_eq!(pretty_keys("ctrl-shift-enter"), "Ctrl Shift Enter");
        assert_eq!(pretty_keys("ctrl-k ctrl-t"), "Ctrl K, Ctrl T");
        assert!(SettingsPage::ALL.iter().all(|p| !p.blurb().is_empty()));
        for page in SettingsPage::ALL {
            assert_eq!(SettingsPage::from_key(page.key()), Some(page));
        }
        for item in crate::palette::build_palette_items(&[], &[], &[]) {
            if let crate::palette::PaletteAction::OpenSettingsPage(key) = item.action {
                assert!(SettingsPage::from_key(key).is_some(), "{key}");
            }
        }
        assert!(
            DEFAULT_KEYS
                .iter()
                .all(|(c, _)| command_label(c) != "Command")
        );
    }
}
