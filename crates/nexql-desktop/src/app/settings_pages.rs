//! Settings pages for appearance, editor and keys, privacy and data, AI and
//! PostgreSQL client tools, with the form state they edit.

mod ai;
mod pg_tools_ui;

pub(in crate::app) use pg_tools_ui::{MissingTool, ToolsFetch};

use crate::access::{Control as _, Role};
use crate::kit::{tpx, zpx};
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _, h_flex, input::Input, input::InputState, v_flex};
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _,
};
use nexql_state::PrivacyMode;
use nexql_theme::{ThemeKind, builtin_themes, load_custom_themes};

use super::NexqlDesktopApp;
use super::ui::Btn;
use super::ui::TextScale as _;
use crate::commands::KeySet;
use crate::settings::Settings;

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
    Help,
}

impl SettingsPage {
    pub(super) const ALL: [Self; 8] = [
        Self::General,
        Self::Appearance,
        Self::Editor,
        Self::Connections,
        Self::Privacy,
        Self::Ai,
        Self::Integrations,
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
            Self::Help => "help",
        }
    }

    /// The nav group a page sits under.
    pub(super) fn group(self) -> &'static str {
        match self {
            Self::General | Self::Appearance | Self::Editor => "Workspace",
            Self::Connections | Self::Privacy => "Data",
            Self::Ai | Self::Integrations => "Intelligence",
            Self::Help => "Support",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Editor => "Editor & keys",
            Self::Connections => "Connections",
            Self::Privacy => "Privacy & data",
            Self::Ai => "NexQL Bot",
            Self::Integrations => "Integrations",
            Self::Help => "Help",
        }
    }

    pub(super) fn blurb(self) -> &'static str {
        match self {
            Self::General => "Updates, telemetry, diagnostics and where NexQL keeps its files.",
            Self::Appearance => "Fonts, zoom and colour theme. Custom VS Code themes load too.",
            Self::Editor => "Keymap preset, autocomplete and keyboard shortcuts.",
            Self::Connections => "Add, import and open PostgreSQL connections.",
            Self::Privacy => "What is kept on disk, for how long, and how much stays in memory.",
            Self::Ai => "The model behind NexQL Bot, its key and its monthly budget.",
            Self::Integrations => {
                "AI clients that query through this app, and pg_dump / psql tools."
            }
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
            Self::Help => LucideIcon::Info,
        }
    }
}

/// Picks the themes shown under one heading.
type KindFilter = fn(ThemeKind) -> bool;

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

/// Accepts a default row limit: 0 for no limit, or a whole number of rows.
fn parse_row_limit(raw: &str) -> Result<u32, String> {
    raw.trim()
        .replace(',', "")
        .parse()
        .map_err(|_| "Enter a whole number of rows, or 0 for no limit.".to_string())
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
    pub(in crate::app) font_filter: Entity<InputState>,
    /// The font list that is open: the editor's (`true`) or the interface's.
    pub(in crate::app) font_picker: Option<bool>,
    results_mb: Entity<InputState>,
    pub(in crate::app) default_row_limit: Entity<InputState>,
    pg_tools_dir: Entity<InputState>,
    pub(in crate::app) ai_model: Entity<InputState>,
    pub(in crate::app) ai_base_url: Entity<InputState>,
    pub(in crate::app) ai_key_env: Entity<InputState>,
    pub(in crate::app) ai_budget: Entity<InputState>,
    /// Asked before HIPAA-strict privacy is turned off.
    confirm_privacy_downgrade: bool,
    /// A settings backup waiting for confirmation: the parsed file and what
    /// restoring it would change.
    pub(in crate::app) restore_pending: Option<(crate::settings_backup::Backup, Vec<String>)>,
    /// The privacy mode the state store was opened with.
    privacy_at_start: PrivacyMode,
    tool_report: Vec<(String, String, bool)>,
    tools_checking: bool,
    /// A client-tools download (see `pg_tools_ui`).
    pub(in crate::app) tools_fetch: ToolsFetch,
    /// A tool a view could not use, to offer the download there.
    pub(in crate::app) tools_missing: Option<MissingTool>,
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
            self.font_filter.clone(),
            self.default_row_limit.clone(),
        ]
    }

    pub(super) fn new(settings: &Settings, window: &mut Window, cx: &mut App) -> Self {
        let mut input = |placeholder: &'static str, value: String| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        Self {
            theme_filter: input("Filter themes...", String::new()),
            font_filter: input("Filter fonts...", String::new()),
            font_picker: None,
            results_mb: input("128", settings.results_memory_mb.to_string()),
            default_row_limit: input("10000", settings.default_row_limit.to_string()),
            pg_tools_dir: input(
                "Folder holding psql, pg_dump and pg_restore",
                settings.pg_tools_dir.clone().unwrap_or_default(),
            ),
            ai_model: input("Model id", settings.ai.model.clone()),
            ai_base_url: input("https://...", settings.ai.base_url.clone()),
            ai_key_env: input("e.g. ANTHROPIC_API_KEY", settings.ai.api_key_env.clone()),
            ai_budget: input("25", format!("{}", settings.ai.monthly_budget_usd)),
            confirm_privacy_downgrade: false,
            restore_pending: None,
            privacy_at_start: settings.privacy,
            tool_report: Vec::new(),
            tools_checking: false,
            tools_fetch: ToolsFetch::default(),
            tools_missing: None,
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

    /// Refills the fields whose setting another window changed.
    pub(super) fn sync_settings_form(
        &mut self,
        old: &Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let new = &self.env.settings;
        let results = (old.results_memory_mb != new.results_memory_mb)
            .then(|| new.results_memory_mb.to_string());
        let row_limit = (old.default_row_limit != new.default_row_limit)
            .then(|| new.default_row_limit.to_string());
        let tools = (old.pg_tools_dir != new.pg_tools_dir)
            .then(|| new.pg_tools_dir.clone().unwrap_or_default());
        if let Some(value) = results {
            Self::set_form_value(&self.settings_form.results_mb, value, window, cx);
        }
        if let Some(value) = row_limit {
            Self::set_form_value(&self.settings_form.default_row_limit, value, window, cx);
        }
        if let Some(value) = tools {
            Self::set_form_value(&self.settings_form.pg_tools_dir, value, window, cx);
        }
    }

    // ----- Appearance -------------------------------------------------------

    pub(super) fn reload_custom_themes(&mut self, cx: &mut Context<Self>) {
        self.custom_themes = load_custom_themes(&self.env.config_dir.join("themes"));
        self.publish(super::windows::Change::CustomThemes);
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

        let following = self.env.settings.follows_system_theme();
        // Id and label of the theme picked for light and for dark.
        let picked = |name: &str| {
            super::shell::find_palette(name, &self.custom_themes)
                .map_or_else(|| (name.to_string(), name.to_string()), |t| (t.id, t.label))
        };
        let light = picked(&self.env.settings.theme_light);
        let dark = picked(&self.env.settings.theme_dark);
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
                            .w(zpx(240.))
                            .child(Input::new(&self.settings_form.theme_filter).aria_label("Search themes").small()),
                    )
                    .child(self.muted(if following {
                        format!("Light: {}. Dark: {}.", light.1, dark.1)
                    } else {
                        format!("Current: {}", self.palette.label)
                    }))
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
            )
            .child(self.setting_row(
                "Auto theme switcher (follow system)",
                if following {
                    "Automatically switches between your chosen light and dark themes to match the OS."
                } else {
                    "Automatically switch between a light and a dark theme to match the OS."
                },
                self.toggle("follow-system-theme-btn", "Follow the system theme", following, cx, |this, on, _, cx| {
                    this.set_follow_system_theme(on, cx);
                }),
            ));
        if following {
            let light_options: Vec<(String, String)> = self
                .custom_themes
                .iter()
                .filter(|t| !t.kind.is_dark())
                .map(|t| (t.id.clone(), t.label.clone()))
                .chain(
                    builtin_themes()
                        .iter()
                        .filter(|t| !t.kind.is_dark())
                        .map(|t| (t.id.to_string(), t.label.to_string())),
                )
                .collect();
            let dark_options: Vec<(String, String)> = self
                .custom_themes
                .iter()
                .filter(|t| t.kind.is_dark())
                .map(|t| (t.id.clone(), t.label.clone()))
                .chain(
                    builtin_themes()
                        .iter()
                        .filter(|t| t.kind.is_dark())
                        .map(|t| (t.id.to_string(), t.label.to_string())),
                )
                .collect();
            let light_current = light.0.clone();
            let dark_current = dark.0.clone();
            let weak_light = cx.weak_entity();
            let weak_dark = cx.weak_entity();
            let light_picker = Button::new("theme-light-picker")
                .outline()
                .small()
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(Icon::new(LucideIcon::Sun).size(zpx(13.)))
                        .child(light.1.clone())
                        .child(Icon::new(LucideIcon::ChevronDown).size(zpx(13.))),
                )
                .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                    for (id, label) in &light_options {
                        let weak = weak_light.clone();
                        let picked_id = id.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label.clone())
                                .checked(id == &light_current)
                                .on_click(move |_, _, cx| {
                                    let _ = weak.update(cx, |app, cx| {
                                        app.set_light_theme(&picked_id, cx);
                                    });
                                }),
                        );
                    }
                    menu
                });
            let dark_picker = Button::new("theme-dark-picker")
                .outline()
                .small()
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(Icon::new(LucideIcon::Moon).size(zpx(13.)))
                        .child(dark.1.clone())
                        .child(Icon::new(LucideIcon::ChevronDown).size(zpx(13.))),
                )
                .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                    for (id, label) in &dark_options {
                        let weak = weak_dark.clone();
                        let picked_id = id.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label.clone())
                                .checked(id == &dark_current)
                                .on_click(move |_, _, cx| {
                                    let _ = weak.update(cx, |app, cx| {
                                        app.set_dark_theme(&picked_id, cx);
                                    });
                                }),
                        );
                    }
                    menu
                });
            section = section
                .child(self.setting_row(
                    "Light mode theme",
                    "Color theme used when the system is in light mode.",
                    light_picker,
                ))
                .child(self.setting_row(
                    "Dark mode theme",
                    "Color theme used when the system is in dark mode.",
                    dark_picker,
                ));
        }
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
                let selected = if following {
                    swatch.id == light.0 || swatch.id == dark.0
                } else {
                    swatch.id == self.palette.id
                };
                let id = swatch.id.clone();
                let kit = self.kit();
                grid = grid.child(
                    v_flex()
                        .id(("theme-swatch", idx))
                        .control(Role::RadioButton, format!("Theme {}", swatch.label))
                        .w(zpx(176.))
                        .rounded(zpx(8.))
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
                                .h(zpx(58.))
                                .bg(kit.c(swatch.bg0))
                                .child(
                                    div()
                                        .w(zpx(36.))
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
                                                .text_size(tpx(13.))
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(kit.c(swatch.fg0))
                                                .child("SELECT"),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .w(zpx(28.))
                                                        .h(zpx(5.))
                                                        .rounded(zpx(3.))
                                                        .bg(kit.c(swatch.accent)),
                                                )
                                                .child(
                                                    div()
                                                        .w(zpx(44.))
                                                        .h(zpx(5.))
                                                        .rounded(zpx(3.))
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
                                .when(following && swatch.id == light.0, |el| {
                                    el.child(self.kbd("Light"))
                                })
                                .when(following && swatch.id == dark.0, |el| {
                                    el.child(self.kbd("Dark"))
                                })
                                .when(selected, |el| {
                                    el.child(
                                        Icon::new(LucideIcon::Check)
                                            .size(zpx(13.))
                                            .text_color(self.c(self.palette.accent)),
                                    )
                                }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.switch_theme(&id, cx)))
                        .on_hover(cx.listener({
                            let hover_id = swatch.id.clone();
                            move |this, hovered: &bool, _, cx| {
                                if *hovered {
                                    this.preview_theme(&hover_id, cx);
                                } else {
                                    this.clear_theme_preview(cx);
                                }
                            }
                        })),
                );
                idx += 1;
            }
            section = section.child(self.label(title)).child(grid);
        }
        let themes = section.child(self.muted(format!(
            "Drop VS Code colour theme JSON files into {} and press Reload. The command palette switches themes from anywhere.",
            self.env.config_dir.join("themes").display()
        )));
        let motion = self
            .section("Motion", "How the window moves between views.")
            .child(self.setting_row(
                "Reduce motion",
                "Pages and panels appear at once instead of fading in, and switches snap.",
                self.toggle(
                    "reduce-motion-btn",
                    "Reduce motion",
                    self.env.settings.reduce_motion,
                    cx,
                    |this, on, _, _| {
                        this.env.settings.reduce_motion = on;
                        crate::kit::set_reduce_motion(on);
                        this.save_settings();
                    },
                ),
            ));
        // Above the themes, whose grid is long.
        vec![
            self.render_fonts_section(cx),
            themes.into_any_element(),
            motion.into_any_element(),
        ]
    }

    // ----- Editor & keys ----------------------------------------------------

    fn set_keymap_preset(&mut self, preset: &str) {
        self.env.settings.keymap_preset = preset.to_string();
        self.vim.reset();
        self.save_settings();
        self.log(format!("Keymap preset set to {preset}"));
    }

    /// The macOS choice between the `Cmd` and `Ctrl` shortcuts; binds them at
    /// once.
    pub(super) fn set_mac_modifier(&mut self, value: &str, cx: &mut Context<Self>) {
        self.env.settings.mac_modifier = value.to_string();
        self.save_settings();
        self.rebind_keys(cx);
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
            .when(self.mac, |el| {
                let cmd = self.key_set() == KeySet::Cmd;
                el.child(self.divider()).child(self.setting_row(
                    "Shortcut keys",
                    "The modifier of the default shortcuts. Shortcuts you changed stay as they are.",
                    self.choice(
                        "mac-modifier-btn",
                        &[(true, "Cmd"), (false, "Ctrl")],
                        cmd,
                        cx,
                        |this, cmd, _, cx| {
                            this.set_mac_modifier(if cmd { "cmd" } else { "ctrl" }, cx)
                        },
                    ),
                ))
            })
            .child(self.divider())
            .child(self.setting_row(
                "Autocomplete",
                "Suggest tables, columns and keywords from the schema index as you type.",
                self.toggle(
                    "autocomplete-btn",
                    "Autocomplete",
                    settings.autocomplete,
                    cx,
                    |this, on, _, cx| {
                        if this.env.settings.autocomplete != on {
                            this.toggle_autocomplete(cx);
                        }
                    },
                ),
            ));

        let keys = self
            .section(
                "Keyboard shortcuts",
                "Search, record and reset them. Saved to keymap.json with your comments kept; changes apply at once.",
            )
            .child(self.open_shortcuts_button("settings-open-shortcuts", cx));
        vec![
            behaviour.into_any_element(),
            self.render_formatting_section(cx),
            keys.into_any_element(),
        ]
    }

    // ----- Privacy & data ---------------------------------------------------

    fn set_privacy(&mut self, mode: PrivacyMode) {
        self.settings_form.confirm_privacy_downgrade = false;
        if self.env.settings.privacy == mode {
            return;
        }
        self.env.settings.privacy = mode;
        if mode == PrivacyMode::HipaaStrict {
            self.env.allowlist.stop_all_control();
        }
        self.sync_telemetry();
        self.env.settings.privacy_chosen = true;
        self.save_settings();
        self.log(format!("Privacy mode set to {mode:?}"));
    }

    /// Applies the default row limit typed in Settings › Editor & keys.
    pub(super) fn apply_default_row_limit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parsed = parse_row_limit(&self.form_value(&self.settings_form.default_row_limit, cx));
        match parsed {
            Ok(limit) => {
                self.env.settings.default_row_limit = limit;
                self.save_settings();
                let input = self.settings_form.default_row_limit.clone();
                Self::set_form_value(&input, limit.to_string(), window, cx);
                self.settings_note = if limit == 0 {
                    "Results show every row unless the connection limits them.".into()
                } else {
                    format!("Results stop after {limit} rows unless the connection limits them.")
                };
            }
            Err(why) => self.settings_note = why,
        }
        cx.notify();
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
                for ws in self.workspaces() {
                    ws.pane
                        .table
                        .update(cx, |table, _| table.delegate_mut().set_spill_budget(bytes));
                }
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
                .control(Role::RadioButton, title)
                .aria_toggled(selected.into())
                .debug_selector(|| id.to_string())
                .flex_1()
                .min_w(zpx(260.))
                .gap_2()
                .p_3p5()
                .rounded(zpx(8.))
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
                        .child(Icon::new(icon).size(zpx(16.)).text_color(if selected {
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
                                .size(zpx(16.))
                                .rounded(zpx(8.))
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
                                            .size(zpx(8.))
                                            .rounded(zpx(4.))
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
                                .size(zpx(12.))
                                .mt(zpx(2.))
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
                    .rounded(zpx(6.))
                    .bg(self.ca(self.palette.err, 0.10))
                    .border_1()
                    .border_color(self.ca(self.palette.err, 0.4))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .child(
                                Icon::new(LucideIcon::TriangleAlert)
                                    .size(zpx(14.))
                                    .mt(zpx(2.))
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
                            .w(zpx(100.))
                            .child(Input::new(&self.settings_form.results_mb).aria_label("Memory for results in MB").small()),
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
        let idle = [
            (0u32, "Never"),
            (10, "10 min"),
            (30, "30 min"),
            (60, "1 hour"),
            (240, "4 hours"),
        ];
        let connections = self
            .section(
                "Open connections",
                "Switching keeps the other connections open behind the one on screen.",
            )
            .child(self.setting_row(
                "Close idle connections",
                "After this long in the background with nothing running. Choosing a tab opens it again.",
                self.choice(
                    "idle-close-btn",
                    &idle,
                    settings.idle_close_minutes,
                    cx,
                    |this, minutes, _, cx| {
                        this.env.settings.idle_close_minutes = minutes;
                        this.save_settings();
                        cx.notify();
                    },
                ),
            ));
        vec![
            privacy.into_any_element(),
            memory.into_any_element(),
            connections.into_any_element(),
        ]
    }

    // ----- AI ---------------------------------------------------------------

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
                .h(zpx(30.))
                .child(
                    Icon::new(LucideIcon::Check)
                        .size(zpx(13.))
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
            ["psql", "pg_dump", "pg_restore", "pg_dumpall"]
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
                "Used by backup, restore and the psql terminal. Looked up here first, then the tools NexQL downloaded, then PATH.",
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&form.pg_tools_dir).aria_label("Folder of the PostgreSQL tools").small()))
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
                    .child(div().w(zpx(90.)).text_ui().child(tool.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(self.muted(status.clone())),
                    ),
            );
        }
        let any_missing = form.tool_report.iter().any(|(_, _, found)| !found);
        if any_missing || !matches!(form.tools_fetch, ToolsFetch::Idle) {
            section = section.child(self.render_pg_tools_download(
                "tools-download",
                self.connected_server_major(),
                cx,
            ));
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
        assert_eq!(parse_row_limit("10000"), Ok(10_000));
        assert_eq!(parse_row_limit("10,000"), Ok(10_000));
        assert_eq!(parse_row_limit(" 0 "), Ok(0));
        assert!(parse_row_limit("-1").is_err());
        assert!(parse_row_limit("lots").is_err());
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
    fn settings_pages_have_keys_and_blurbs() {
        assert!(SettingsPage::ALL.iter().all(|p| !p.blurb().is_empty()));
        for page in SettingsPage::ALL {
            assert_eq!(SettingsPage::from_key(page.key()), Some(page));
        }
        for item in crate::palette::build_palette_items(&[], &[], &[]) {
            if let crate::palette::PaletteAction::OpenSettingsPage(key) = item.action {
                assert!(SettingsPage::from_key(key).is_some(), "{key}");
            }
        }
    }
}
