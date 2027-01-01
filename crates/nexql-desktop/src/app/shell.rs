//! Window chrome: top bar, activity rail, status bar, command palette and the
//! AI drawer.

use std::sync::{Arc, LazyLock};

use crate::access::{Control as _, FollowsFocus as _, Role, Toggled};
use crate::kit::zpx;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::input::{Escape as InputEscape, MoveDown, MoveUp};
use gpui_kit::component::{Icon, h_flex, input::Input, tooltip::Tooltip, v_flex};
use gpui_kit::{
    Context, Focusable as _, FontWeight, Image, ImageFormat, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, img,
    prelude::FluentBuilder as _, relative,
};
use nexql_policy::AccessMode;
use nexql_theme::{ThemePalette, apply_palette_to_gpui, builtin_themes, find_theme};

use super::bot_marks::BotSurface;
use super::connect::ConnState;
use super::dba_view::DbaTab;
use super::ui::{ACTIVITY_BAR_W, RADIUS, STATUS_BAR_H, TITLE_BAR_H, TextScale as _};
use super::{NexqlDesktopApp, RailSection, ResultTab};
use crate::palette::{
    PaletteAction, PaletteCategory, PaletteItem, PanelPage, build_palette_items,
    filter_palette_items,
};
use crate::profiles::mode_label;

static LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    let png = include_bytes!("../../../../packaging/icons/nexql-mark.png");
    Arc::new(Image::from_bytes(ImageFormat::Png, png.to_vec()))
});

/// A built-in or user theme by id.
pub(super) fn find_palette(id: &str, custom: &[ThemePalette]) -> Option<ThemePalette> {
    custom
        .iter()
        .find(|t| t.id == id)
        .cloned()
        .or_else(|| find_theme(id).map(ThemePalette::from))
}

impl NexqlDesktopApp {
    /// Temporarily applies a theme for live hover preview without saving it.
    pub(super) fn preview_theme(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(palette) = find_palette(id, &self.custom_themes) else {
            return;
        };
        if self.preview_origin.is_none() {
            self.preview_origin = Some(self.palette.clone());
        }
        if palette == self.palette {
            return;
        }
        apply_palette_to_gpui(&palette, cx);
        self.apply_fonts(cx);
        self.use_palette(palette, cx);
        cx.notify();
    }

    /// Reverts any active live theme preview back to the saved palette.
    pub(super) fn clear_theme_preview(&mut self, cx: &mut Context<Self>) {
        let Some(origin) = self.preview_origin.take() else {
            return;
        };
        if origin != self.palette {
            apply_palette_to_gpui(&origin, cx);
            self.apply_fonts(cx);
            self.use_palette(origin, cx);
            cx.notify();
        }
    }

    /// Picks a theme. While NexQL follows the system, a dark theme becomes the
    /// one for dark and a light one the one for light.
    pub(super) fn switch_theme(&mut self, id: &str, cx: &mut Context<Self>) {
        self.preview_origin = None;
        let Some(palette) = find_palette(id, &self.custom_themes) else {
            return;
        };
        let settings = &mut self.env.settings;
        let dark = palette.kind.is_dark();
        let slot = match (settings.follows_system_theme(), dark) {
            (false, _) => &mut settings.theme,
            (true, true) => &mut settings.theme_dark,
            (true, false) => &mut settings.theme_light,
        };
        *slot = id.to_string();
        if settings.follows_system_theme() && dark != self.system_dark {
            self.settings_note = format!(
                "{} is used while the system is {}.",
                palette.label,
                if dark { "dark" } else { "light" }
            );
        }
        self.show_wanted_theme(cx);
        self.save_settings();
        cx.notify();
    }

    /// Turns following the system's light or dark mode on or off. Turned off,
    /// the theme on screen stays.
    pub(super) fn set_follow_system_theme(&mut self, on: bool, cx: &mut Context<Self>) {
        self.preview_origin = None;
        if on {
            self.env.settings.theme_mode = "system".into();
        } else {
            self.env.settings.theme = self.palette.id.clone();
            self.env.settings.theme_mode = "fixed".into();
        }
        self.show_wanted_theme(cx);
        self.save_settings();
        cx.notify();
    }

    /// Sets the light-mode theme used when following the system.
    pub(super) fn set_light_theme(&mut self, id: &str, cx: &mut Context<Self>) {
        self.preview_origin = None;
        let Some(palette) = find_palette(id, &self.custom_themes) else {
            return;
        };
        self.env.settings.theme_light = palette.id.clone();
        if self.env.settings.follows_system_theme() && self.system_dark {
            self.settings_note = format!("{} is used while the system is light.", palette.label);
        }
        self.show_wanted_theme(cx);
        self.save_settings();
        cx.notify();
    }

    /// Sets the dark-mode theme used when following the system.
    pub(super) fn set_dark_theme(&mut self, id: &str, cx: &mut Context<Self>) {
        self.preview_origin = None;
        let Some(palette) = find_palette(id, &self.custom_themes) else {
            return;
        };
        self.env.settings.theme_dark = palette.id.clone();
        if self.env.settings.follows_system_theme() && !self.system_dark {
            self.settings_note = format!("{} is used while the system is dark.", palette.label);
        }
        self.show_wanted_theme(cx);
        self.save_settings();
        cx.notify();
    }

    /// Cycles the theme mode: Auto → opposite fixed (Light/Dark) → other fixed → Auto.
    pub(super) fn cycle_theme_mode(&mut self, cx: &mut Context<Self>) {
        if self.env.settings.follows_system_theme() {
            let currently_dark = self.palette.kind.is_dark();
            let next_id = if currently_dark {
                self.env.settings.theme_light.clone()
            } else {
                self.env.settings.theme_dark.clone()
            };
            self.env.settings.theme_mode = "fixed".into();
            self.env.settings.theme = next_id;
            self.show_wanted_theme(cx);
            self.save_settings();
            cx.notify();
        } else if !self.palette.kind.is_dark() {
            let next_id = self.env.settings.theme_dark.clone();
            self.env.settings.theme = next_id;
            self.show_wanted_theme(cx);
            self.save_settings();
            cx.notify();
        } else {
            self.set_follow_system_theme(true, cx);
        }
    }

    /// The system switched between light and dark.
    pub(super) fn on_system_theme(&mut self, dark: bool, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.system_dark, dark) != dark {
            self.show_wanted_theme(cx);
            cx.notify();
        }
    }

    /// Puts the theme the settings ask for on screen, if it is not there yet.
    fn show_wanted_theme(&mut self, cx: &mut Context<Self>) {
        let wanted = self.env.settings.theme_for(self.system_dark);
        let Some(palette) = find_palette(wanted, &self.custom_themes) else {
            let why = format!("Theme \"{wanted}\" was not found; the current one stays.");
            self.log(why);
            return;
        };
        if palette == self.palette {
            return;
        }
        apply_palette_to_gpui(&palette, cx);
        self.apply_fonts(cx);
        self.use_palette(palette, cx);
    }

    /// Keys reach the workspace's shortcuts only from a focused element inside
    /// it. With no editor on screen (the welcome page) nothing is focused, or
    /// the hidden editor is, so a stand-in takes focus.
    pub(super) fn keep_focus(
        &mut self,
        drawn_with: Option<gpui_kit::FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A key handled since the frame was drawn may have moved focus to
        // something the next frame shows; that frame checks again.
        if window.focused(cx) != drawn_with {
            return;
        }
        // A menu or dialog drawn outside the workspace has contexts of its own.
        let stack = window.context_stack();
        if stack.len() <= 1 && !stack.iter().any(|c| c.contains("NexqlWorkspace")) {
            self.workspace_focus.focus(window, cx);
        }
    }

    pub(super) fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_open {
            self.palette_open = false;
            self.clear_theme_preview(cx);
            // At once: the chosen command may depend on where you are.
            if !self.leave_dialogs(window, cx) {
                self.editor.update(cx, |editor, cx| {
                    editor.focus_handle(cx).focus(window, cx);
                });
            }
            cx.notify();
        } else {
            self.open_palette_with("", window, cx);
        }
    }

    pub(super) fn open_palette_with(
        &mut self,
        query: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.palette_open = true;
        self.forget_search_cache();
        self.palette_query = query.to_string();
        self.palette_selected = 0;
        self.palette_input.update(cx, |input, cx| {
            input.set_value(query, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn execute_palette_action(
        &mut self,
        action: PaletteAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_palette(window, cx);
        self.perform_action(action, window, cx);
    }

    /// Runs a command by its id, as its shortcut does. Where you are decides
    /// what Run and Save mean.
    pub(super) fn run_command(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(command) = crate::commands::find(id) else {
            return;
        };
        let notebook = self.active_rail == RailSection::Notebooks;
        match &command.action {
            PaletteAction::RunQuery if self.save_edited_value(window, cx) => {}
            PaletteAction::RunQuery if notebook => self.run_notebook_from_key(window, cx),
            PaletteAction::SaveQuery if notebook => self.save_notebook(window, cx),
            PaletteAction::PressToast(index) => {
                if !self.press_toast_key(*index, window, cx) {
                    cx.propagate();
                }
            }
            action => self.perform_action(action.clone(), window, cx),
        }
    }

    /// Escape: closes whatever is on top.
    fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.changelog_open {
            self.close_changelog(cx);
            return;
        }
        if self.quit_prompt.is_some() {
            self.keep_working(cx);
            return;
        }
        if self.ws.whole_table.is_some() {
            self.cancel_whole_table(cx);
            return;
        }
        if self.ws.lock_forecast.is_some() {
            self.cancel_lock_prompt(cx);
            return;
        }
        if self.ws.dry_run.is_some() {
            self.close_dry_run(window, cx);
            return;
        }
        if self.word_prompt.is_some() {
            self.close_word_prompt(window, cx);
            return;
        }
        if self.params_prompt.is_some() {
            self.cancel_params_prompt(window, cx);
            return;
        }
        self.end_snippet();
        if self.escape_belongs_to_chat(window, cx) {
            return;
        }
        if self.palette_open {
            self.toggle_palette(window, cx);
        } else if self.shortcuts.open {
            self.close_shortcuts(window, cx);
        } else if self.conn_form.open {
            self.close_connection_form(cx);
        } else if self.ddl_dialog.is_some() {
            self.close_ddl_dialog(cx);
        } else {
            self.close_newest_toast(cx);
        }
    }

    /// Does what a palette entry names. The palette and the assistant both
    /// come through here, so a command behaves the same either way.
    pub(super) fn perform_action(
        &mut self,
        action: PaletteAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PaletteAction::RunQuery => self.run_active_sql(cx),
            PaletteAction::ExplainQuery => self.explain_active_sql(false, cx),
            PaletteAction::ExplainAnalyze => self.explain_active_sql(true, cx),
            PaletteAction::DryRun => self.dry_run_active_sql(cx),
            PaletteAction::LockForecast => self.forecast_active_sql(cx),
            PaletteAction::CancelQuery => self.cancel_running(cx),
            PaletteAction::WatchQuery => self.watch_command(cx),
            PaletteAction::NewTab => {
                self.active_rail = RailSection::Sql;
                self.open_tab(None, String::new(), window, cx);
            }
            PaletteAction::SaveQuery => {
                self.format_tab_before_save(window, cx);
                self.save_active_query(cx)
            }
            PaletteAction::FormatSql => self.format_sql(window, cx),
            PaletteAction::ToggleComment => self.toggle_comment(window, cx),
            PaletteAction::Find => self.open_find(false, window, cx),
            PaletteAction::Replace => self.open_find(true, window, cx),
            PaletteAction::FindNext => self.find_step(true, window, cx),
            PaletteAction::FindPrevious => self.find_step(false, window, cx),
            PaletteAction::ZoomIn => self.zoom_app(Some(true), window, cx),
            PaletteAction::ZoomOut => self.zoom_app(Some(false), window, cx),
            PaletteAction::ZoomReset => self.zoom_app(None, window, cx),
            PaletteAction::EditCell => self.edit_cell_with_keys(window, cx),
            PaletteAction::NextArea => self.go_to_next_area(false, window, cx),
            PaletteAction::PreviousArea => self.go_to_next_area(true, window, cx),
            PaletteAction::ToggleSidebar => self.toggle_sidebar(cx),
            PaletteAction::TogglePanel => self.toggle_panel(cx),
            PaletteAction::MaximizePanel => {
                self.panel_open = true;
                self.panel_maximized = !self.panel_maximized;
            }
            PaletteAction::AlignPanel(align) => self.set_panel_align(align, cx),
            PaletteAction::ToggleAiDrawer => self.ai_drawer_open = !self.ai_drawer_open,
            PaletteAction::ToggleEditMode => {
                self.ws.pane.edit_mode = !self.ws.pane.edit_mode;
                if self.ws.pane.edit_mode {
                    self.ws.pane.value_panel.open = true;
                } else {
                    self.stop_value_edit();
                }
            }
            PaletteAction::ToggleValuePanel => self.toggle_value_panel(cx),
            PaletteAction::RefreshSchema => self.load_catalog(),
            PaletteAction::OpenSettings => self.active_rail = RailSection::Settings,
            PaletteAction::OpenSettingsPage(key) => {
                self.active_rail = RailSection::Settings;
                if let Some(page) = super::settings_view::SettingsPage::from_key(key) {
                    self.settings_page = page;
                }
            }
            PaletteAction::OpenNotebooks => self.active_rail = RailSection::Notebooks,
            PaletteAction::OpenNotebookFile => {
                self.active_rail = RailSection::Notebooks;
                self.pick_notebook(window, cx);
            }
            PaletteAction::OpenDashboard => self.show_dba(DbaTab::Dashboard, cx),
            PaletteAction::OpenHealth => self.show_dba(DbaTab::Health, cx),
            PaletteAction::OpenNotifications => self.show_dba(DbaTab::Notifications, cx),
            PaletteAction::OpenErd => {
                self.active_rail = RailSection::Erd;
            }
            PaletteAction::OpenActivityMonitor => self.show_dba(DbaTab::Activity, cx),
            PaletteAction::OpenLocks => self.show_dba(DbaTab::Locks, cx),
            PaletteAction::OpenMaintenance => self.show_dba(DbaTab::Maintenance, cx),
            PaletteAction::OpenBackupRestore => self.show_dba(DbaTab::Backup, cx),
            PaletteAction::OpenServerConfig => self.show_dba(DbaTab::Config, cx),
            PaletteAction::OpenSchemaDiff => self.show_dba(DbaTab::SchemaDiff, cx),
            PaletteAction::OpenServerLog => self.show_dba(DbaTab::ServerLog, cx),
            PaletteAction::OpenScheduledJobs => self.show_dba(DbaTab::ScheduledJobs, cx),
            PaletteAction::OpenDataSearch => self.show_dba(DbaTab::DataSearch, cx),
            PaletteAction::OpenDataCompare => self.show_dba(DbaTab::DataCompare, cx),
            PaletteAction::ShowDependencies => match self.ws.selected_object.clone() {
                Some(object) => {
                    self.panel_open = true;
                    self.select_object(object, window, cx);
                }
                None => self.warn("Select a table, view or function first.", cx),
            },
            PaletteAction::OpenTransfer => self.show_dba(DbaTab::Transfer, cx),
            PaletteAction::OpenPsqlPane => {
                if self.active_rail == RailSection::Settings {
                    self.active_rail = RailSection::Sql;
                }
                self.show_result_tab(ResultTab::Psql);
            }
            PaletteAction::ExportCsv => self.export_results(false, cx),
            PaletteAction::ExportJson => self.export_results(true, cx),
            PaletteAction::ExportXlsx => self.export_results_xlsx(cx),
            PaletteAction::ExportSqlInsert => {
                self.export_results_as(crate::row_export::RowFormat::SqlInsert, cx)
            }
            PaletteAction::ExportMarkdown => {
                self.export_results_as(crate::row_export::RowFormat::Markdown, cx)
            }
            PaletteAction::ExportHtml => {
                self.export_results_as(crate::row_export::RowFormat::Html, cx)
            }
            PaletteAction::TogglePalette => self.toggle_palette(window, cx),
            PaletteAction::OpenPalette(scope) => self.open_palette_with(scope, window, cx),
            PaletteAction::OpenShortcuts => self.open_shortcuts(window, cx),
            PaletteAction::CloseOverlay => self.close_overlay(window, cx),
            PaletteAction::PressToast(index) => {
                self.press_toast_key(index, window, cx);
            }
            PaletteAction::CloseTab => self.close_current(window, cx),
            PaletteAction::StepTab(step) => {
                let count = self.tabs.len() as isize;
                if count > 0 {
                    self.active_rail = RailSection::Sql;
                    let next = (self.active_tab as isize + step).rem_euclid(count);
                    self.select_tab(next as usize, window, cx);
                }
            }
            PaletteAction::NewWindow => self.open_new_window(window, cx),
            PaletteAction::NewNotebook => self.new_notebook(window, cx),
            PaletteAction::NewConnection => self.open_new_connection_form(window, cx),
            PaletteAction::Reconnect => self.reconnect(cx),
            PaletteAction::CycleAccessMode => self.cycle_access_mode(cx),
            PaletteAction::ToggleCommitMode => self.toggle_commit_mode(cx),
            PaletteAction::CommitTransaction => self.commit_transaction(cx),
            PaletteAction::RollbackTransaction => self.rollback_transaction(cx),
            PaletteAction::ShowPanel(page) => {
                if self.active_rail == RailSection::Settings {
                    self.active_rail = RailSection::Sql;
                }
                self.show_result_tab(match page {
                    PanelPage::Results => ResultTab::Results,
                    PanelPage::Explain => ResultTab::Explain,
                    PanelPage::Object => ResultTab::Object,
                    PanelPage::History => ResultTab::History,
                    PanelPage::Messages => ResultTab::Messages,
                    PanelPage::Exports => ResultTab::Exports,
                });
            }
            PaletteAction::CommitEdits if self.ws.pane.staging.is_empty() => {}
            PaletteAction::CommitEdits => self.commit_staging(cx),
            PaletteAction::DiscardEdits => self.discard_staging(cx),
            PaletteAction::SwitchTheme(id) => self.switch_theme(&id, cx),
            PaletteAction::OpenChangelog => self.open_changelog(cx),
            PaletteAction::ToggleAutoTheme => {
                let next = !self.env.settings.follows_system_theme();
                self.set_follow_system_theme(next, cx);
                self.log(if next {
                    "Auto theme switcher enabled (following system)."
                } else {
                    "Auto theme switcher disabled."
                });
            }
            PaletteAction::SelectConnection(name) => self.open_profile(&name, window, cx),
            PaletteAction::OpenHit(hit) => self.open_hit(&hit, window, cx),
            PaletteAction::OpenObject(oid) => {
                let object = self
                    .ws
                    .schema_index
                    .borrow()
                    .objects
                    .iter()
                    .find(|o| o.oid == oid)
                    .cloned();
                if let Some(object) = object {
                    self.select_object(object, window, cx);
                }
            }
        }
        cx.notify();
    }

    fn show_dba(&mut self, tab: DbaTab, cx: &mut Context<Self>) {
        self.active_rail = RailSection::Dashboard;
        self.open_dba_tab(tab, cx);
    }

    /// The connection and database on screen, for the title bar and status bar.
    fn short_connection(&self) -> String {
        match (&self.ws.conn, self.ws.profile.as_deref()) {
            (_, None) if self.profile_names.is_empty() => "No connection".into(),
            (_, None) => "Not connected".into(),
            (_, Some(_)) => self.target_name(&self.ws.key()),
        }
    }

    pub(super) fn connection_dot(&self) -> gpui_kit::Hsla {
        match &self.ws.conn {
            ConnState::Live(_) => self.c(self.palette.ok),
            ConnState::Connecting | ConnState::Disconnected(_) => self.c(self.palette.warn),
            ConnState::Failed(_) => self.c(self.palette.err),
            ConnState::Offline => self.c(self.palette.fg_muted),
        }
    }

    pub(super) fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let hover = self.hover_bg();
        let fg_muted = self.c(self.palette.fg_muted);

        // WRITE and ADMIN are loud on purpose.
        let mode_color = match self.ws.access_mode {
            AccessMode::Read => self.palette.ok,
            AccessMode::Write => self.palette.warn,
            AccessMode::Admin => self.palette.err,
        };

        let brand = h_flex()
            .gap_2()
            .items_center()
            .child(img(Arc::clone(&LOGO)).size(zpx(22.)).flex_none())
            .child(
                div()
                    .text_ui()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("NexQL"),
            );

        let command_center = h_flex()
            .id("open-palette-btn")
            .control(Role::Button, "Command palette")
            .w(zpx(520.))
            .max_w(relative(0.5))
            .px_2p5()
            .gap_2()
            .items_center()
            .h(zpx(30.))
            .rounded(zpx(15.))
            .bg(self.ca(self.palette.fg0, 0.06))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_palette(window, cx)))
            .child(
                Icon::new(LucideIcon::Search)
                    .size(zpx(14.))
                    .text_color(fg_muted),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ui()
                    .text_color(fg_muted)
                    .child(format!(
                        "{} — Search objects, commands, themes",
                        self.short_connection()
                    )),
            )
            .children(self.keys_for("palette").map(|k| self.kbd(k)));

        let connection_pill = h_flex()
            .id("title-connection")
            .control(
                Role::Button,
                format!("Connection {}, switch", self.short_connection()),
            )
            .h(zpx(28.))
            .px_2p5()
            .gap_2()
            .items_center()
            .rounded(zpx(14.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(|this, _, window, cx| this.open_palette_with("#", window, cx)))
            .tooltip(|window, cx| Tooltip::new("Switch connection").build(window, cx))
            .child(self.dot(self.connection_dot(), 8.))
            .child(div().text_ui().child(self.short_connection()));

        let mode_pill = div()
            .id("toggle-mode-btn")
            .control(
                Role::Button,
                format!("Access mode {}, change", mode_label(self.ws.access_mode)),
            )
            .h(zpx(22.))
            .px_2p5()
            .flex()
            .items_center()
            .rounded(zpx(11.))
            .bg(self.ca(mode_color, 0.16))
            .text_color(self.c(mode_color))
            .text_label()
            .font_weight(FontWeight::BOLD)
            .cursor_pointer()
            .tooltip(|window, cx| {
                Tooltip::new("Access mode — click to cycle READ / WRITE / ADMIN").build(window, cx)
            })
            .on_click(cx.listener(|this, _, _, cx| this.cycle_access_mode(cx)))
            .child(mode_label(self.ws.access_mode));

        h_flex()
            .h(zpx(TITLE_BAR_H))
            .flex_shrink_0()
            .pl_3()
            .pr_2()
            .items_center()
            .child(
                h_flex()
                    .flex_1()
                    .flex_basis(relative(0.))
                    .gap_3()
                    .items_center()
                    .child(brand)
                    .min_w_0()
                    .child(connection_pill)
                    .child(mode_pill),
            )
            .child(command_center)
            .child(
                h_flex()
                    .flex_1()
                    .flex_basis(relative(0.))
                    .gap_0p5()
                    .justify_end()
                    .items_center()
                    .child(
                        self.icon_button(
                            "toggle-sidebar-btn",
                            LucideIcon::PanelLeft,
                            self.tip("Toggle sidebar", "toggle_sidebar"),
                            self.sidebar_open,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
                    )
                    .child(
                        self.icon_button(
                            "toggle-panel-btn",
                            LucideIcon::PanelBottom,
                            self.tip("Toggle results panel", "toggle_panel"),
                            self.panel_open,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_panel(cx))),
                    )
                    .child(
                        self.icon_button(
                            "toggle-ai-btn",
                            LucideIcon::PanelRight,
                            self.tip("Toggle NexQL Bot", "toggle_assistant"),
                            self.ai_drawer_open,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ai_drawer_open = !this.ai_drawer_open;
                            cx.notify();
                        })),
                    ),
            )
    }

    pub(super) fn render_activity_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = self.c(self.palette.accent);
        let fg0 = self.c(self.palette.fg0);
        let fg_muted = self.c(self.palette.fg_muted);
        let accent_bg = self.ca(self.palette.accent, 0.16);
        let hover_bg = self.hover_bg();

        let item = |id: &'static str, icon: LucideIcon, tip: &'static str, active: bool| {
            div()
                .id(id)
                .control(Role::Button, tip)
                .when(active, |el| el.aria_toggled(Toggled::True))
                .w(zpx(ACTIVITY_BAR_W))
                .h(zpx(44.))
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(if active { accent } else { fg_muted })
                .hover(move |s| s.text_color(if active { accent } else { fg0 }))
                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                .child(
                    div()
                        .size(zpx(38.))
                        .rounded(zpx(12.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(active, |el| el.bg(accent_bg))
                        .hover(move |s| s.bg(hover_bg))
                        .child(Icon::new(icon).size(zpx(20.))),
                )
        };
        let section = |section: RailSection| self.active_rail == section;
        let history_active = self.panel_open
            && self.active_result_tab == ResultTab::History
            && section(RailSection::Sql);

        v_flex()
            .w(zpx(ACTIVITY_BAR_W))
            .h_full()
            .flex_shrink_0()
            .py_1()
            .items_center()
            .child(
                item(
                    "rail-sql",
                    LucideIcon::Database,
                    "Explorer & SQL editor",
                    section(RailSection::Sql),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    // Clicking the open section folds the sidebar, as in VS Code.
                    if this.active_rail == RailSection::Sql {
                        this.toggle_sidebar(cx);
                    } else {
                        this.active_rail = RailSection::Sql;
                        this.sidebar_open = true;
                        cx.notify();
                    }
                })),
            )
            .child(
                item(
                    "rail-search",
                    LucideIcon::Search,
                    "Find object (@ in the command palette)",
                    false,
                )
                .on_click(
                    cx.listener(|this, _, window, cx| this.open_palette_with("@", window, cx)),
                ),
            )
            .child(
                item(
                    "rail-notebooks",
                    LucideIcon::NotebookPen,
                    "Notebooks",
                    section(RailSection::Notebooks),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.active_rail = RailSection::Notebooks;
                    cx.notify();
                })),
            )
            .child(
                item(
                    "rail-history",
                    LucideIcon::Clock,
                    "Query history",
                    history_active,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.active_rail == RailSection::Settings {
                        this.active_rail = RailSection::Sql;
                    }
                    this.show_result_tab(ResultTab::History);
                    cx.notify();
                })),
            )
            .child(
                item(
                    "rail-dash",
                    LucideIcon::Gauge,
                    "DBA dashboard",
                    section(RailSection::Dashboard),
                )
                .on_click(cx.listener(|this, _, _, cx| this.show_dba(this.ws.dba.tab, cx))),
            )
            .child(
                item(
                    "rail-erd",
                    LucideIcon::GitFork,
                    "Entity Relationship Diagram",
                    section(RailSection::Erd),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.active_rail = RailSection::Erd;
                    cx.notify();
                })),
            )
            .child(div().flex_1())
            .child(
                item("rail-ai", LucideIcon::Bot, "NexQL Bot", self.ai_drawer_open).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.ai_drawer_open = !this.ai_drawer_open;
                        cx.notify();
                    }),
                ),
            )
            .child(
                item(
                    "rail-settings",
                    LucideIcon::Settings,
                    "Settings & connections",
                    section(RailSection::Settings),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.active_rail = RailSection::Settings;
                    cx.notify();
                })),
            )
    }

    /// A segment that only shows something.
    fn status_text(&self) -> gpui_kit::Div {
        h_flex().px_2().gap_1().items_center().whitespace_nowrap()
    }

    /// One clickable segment of the status bar.
    fn status_item(
        &self,
        id: &'static str,
        name: impl Into<gpui_kit::SharedString>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let hover = self.hover_bg();
        h_flex()
            .id(id)
            .control(Role::Button, name)
            .h(zpx(STATUS_BAR_H - 4.))
            .rounded(zpx(10.))
            .px_2()
            .gap_1()
            .items_center()
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
    }

    pub(super) fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let problems = usize::from(self.syntax.as_ref().is_some_and(|p| !p.uncertain))
            + usize::from(self.ws.pane.last_error.is_some());
        let waiting = self.env.allowlist.pending().len();
        let mcp = match (&self.env.hub, waiting) {
            (None, _) => "MCP off".to_string(),
            (Some(_), 0) if self.env.allowlist.any_control() => "MCP · control on".to_string(),
            (Some(_), 0) => "MCP".to_string(),
            (Some(_), n) => format!("MCP · {n} waiting"),
        };
        let (rows, truncated_at) = {
            let delegate = self.ws.pane.table.read(cx).delegate();
            (
                delegate.total_rows(),
                delegate.active().and_then(|r| r.truncated_at),
            )
        };
        let manual_commit = self.ws.commit_mode == nexql_desktop_engine::CommitMode::Manual;
        let in_tx = self.live().is_some_and(|l| l.session.in_transaction());
        let tx_aborted = self.live().is_some_and(|l| l.session.tx_aborted());
        let disconnected = matches!(self.ws.conn, ConnState::Disconnected(_));
        let offline = matches!(self.ws.conn, ConnState::Offline) && self.ws.profile.is_some();
        let mode_color = match self.ws.access_mode {
            AccessMode::Read => None,
            AccessMode::Write => Some(self.palette.warn),
            AccessMode::Admin => Some(self.palette.err),
        };
        let accent_fg = self.c(self.palette.accent_fg);

        let connection = match (&self.ws.conn, self.live()) {
            (_, Some(live)) if live.session.is_tunneled() => {
                format!(
                    "{} · {}",
                    self.short_connection(),
                    live.session.tunnel_label().unwrap_or_default()
                )
            }
            (ConnState::Connecting, _) => {
                format!("{} · connecting…", self.short_connection())
            }
            (ConnState::Disconnected(_), _) => {
                format!("{} · disconnected", self.short_connection())
            }
            (ConnState::Failed(_), _) => {
                format!("{} · failed", self.short_connection())
            }
            (ConnState::Offline, _) if self.ws.profile.is_some() => {
                format!("{} · not connected", self.short_connection())
            }
            _ => self.short_connection(),
        };
        let problem_text = match problems {
            0 => "No problems".to_string(),
            1 => "1 problem".to_string(),
            n => format!("{n} problems"),
        };
        let row_text = match (truncated_at, self.ws.pane.last_exec_ms) {
            (Some(limit), Some(ms)) => {
                format!("{} · {ms} ms", crate::row_limit::truncated_label(limit))
            }
            (Some(limit), None) => crate::row_limit::truncated_label(limit),
            (None, Some(ms)) => format!("{rows} rows · {ms} ms"),
            (None, None) => format!("{rows} rows"),
        };
        let running_elapsed = self
            .ws
            .running
            .as_ref()
            .map(|r| super::query::elapsed_text(r.started.elapsed()))
            .unwrap_or_default();
        let quick_stats = self.ws.pane.grid_stats.clone();
        let left = h_flex()
            .h_full()
            .gap_1()
            .items_center()
            .child(
                self.status_item("status-connection", connection.clone())
                    .px_2p5()
                    .bg(self.c(self.palette.accent))
                    .text_color(accent_fg)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_palette_with("#", window, cx);
                    }))
                    .tooltip({
                        let detail = self.connection_label();
                        move |window, cx| Tooltip::new(detail.clone()).build(window, cx)
                    })
                    .child(Icon::new(LucideIcon::Plug).size(zpx(12.)))
                    .child(connection),
            )
            .when(offline, |el| {
                el.child(
                    self.status_item("status-connect", "Connect")
                        .bg(self.c(self.palette.bg2))
                        .text_color(self.c(self.palette.fg0))
                        .on_click(cx.listener(|this, _, _, cx| this.connect_current(false, cx)))
                        .child(Icon::new(LucideIcon::Plug).size(zpx(12.)))
                        .child("Connect"),
                )
            })
            .when(disconnected, |el| {
                el.child(
                    self.status_item("status-reconnect", "Reconnect")
                        .bg(self.c(self.palette.warn))
                        .text_color(self.c(self.palette.bg0))
                        .on_click(cx.listener(|this, _, _, cx| this.reconnect(cx)))
                        .child(Icon::new(LucideIcon::RefreshCw).size(zpx(12.)))
                        .child("Reconnect"),
                )
            })
            .child(
                self.status_item(
                    "status-mode",
                    format!("Access mode {}, change", mode_label(self.ws.access_mode)),
                )
                .when_some(mode_color, |el, color| {
                    el.bg(self.c(color)).text_color(self.c(self.palette.bg0))
                })
                .on_click(cx.listener(|this, _, _, cx| this.cycle_access_mode(cx)))
                .child(Icon::new(LucideIcon::Shield).size(zpx(12.)))
                .child(mode_label(self.ws.access_mode)),
            )
            .child(
                self.status_item(
                    "status-commit-mode",
                    if manual_commit {
                        "Commit mode manual, change"
                    } else {
                        "Commit mode auto, change"
                    },
                )
                .when(manual_commit, |el| {
                    el.bg(self.ca(self.palette.warn, 0.2))
                        .text_color(self.c(self.palette.warn))
                })
                .on_click(cx.listener(|this, _, _, cx| this.toggle_commit_mode(cx)))
                .tooltip({
                    let tip = self.tip("Toggle Auto / Manual commit", "toggle_commit_mode");
                    move |window, cx| Tooltip::new(tip.clone()).build(window, cx)
                })
                .child(Icon::new(LucideIcon::GitCommitHorizontal).size(zpx(12.)))
                .child(if manual_commit { "Manual" } else { "Auto" }),
            )
            .when(in_tx, |el| {
                el.child(
                    self.status_item(
                        "status-tx",
                        if tx_aborted {
                            "Transaction aborted, roll back"
                        } else {
                            "In a transaction, commit"
                        },
                    )
                    .bg(self.c(if tx_aborted {
                        self.palette.err
                    } else {
                        self.palette.warn
                    }))
                    .text_color(self.c(self.palette.bg0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if tx_aborted {
                            this.rollback_transaction(cx);
                        } else {
                            this.commit_transaction(cx);
                        }
                    }))
                    .child(if tx_aborted {
                        "Tx aborted · Rollback"
                    } else {
                        "In tx"
                    }),
                )
            })
            .child(
                self.status_item("status-problems", problem_text.clone())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_result_tab(ResultTab::Messages);
                        cx.notify();
                    }))
                    .child(
                        Icon::new(if problems == 0 {
                            LucideIcon::CircleCheck
                        } else {
                            LucideIcon::CircleX
                        })
                        .size(zpx(12.)),
                    )
                    .child(problem_text),
            )
            .when_some(self.visible_vim_editor(), |el, which| {
                el.child(self.status_text().child(self.vim.get(which).status()))
            })
            .when(self.ws.running.is_some(), |el| {
                let label = if running_elapsed.is_empty() {
                    "Running — click to cancel".to_string()
                } else {
                    format!("Running {running_elapsed} — click to cancel")
                };
                el.child(
                    self.status_item("status-running", "Running, cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_running(cx)))
                        .child(Icon::new(LucideIcon::LoaderCircle).size(zpx(12.)))
                        .child(label),
                )
            });

        let right = h_flex()
            .h_full()
            .gap_0p5()
            .items_center()
            .when_some(quick_stats, |el, stats| {
                el.child(self.status_text().child(stats))
            })
            .child(
                self.status_item("status-rows", row_text.clone())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_result_tab(ResultTab::Results);
                        cx.notify();
                    }))
                    .child(row_text),
            )
            .child(
                self.status_text()
                    .child(format!("{} stmt", self.statement_count)),
            )
            .child(self.status_text().child("PostgreSQL"))
            .child({
                let auto = self.env.settings.follows_system_theme();
                let dark = self.palette.kind.is_dark();
                let (icon, tip) = if auto {
                    (LucideIcon::SunMoon, "Theme mode: Auto (click to switch)")
                } else if dark {
                    (LucideIcon::Moon, "Theme mode: Dark (click to switch)")
                } else {
                    (LucideIcon::Sun, "Theme mode: Light (click to switch)")
                };
                self.status_item("status-theme-mode", tip)
                    .on_click(cx.listener(|this, _, _, cx| this.cycle_theme_mode(cx)))
                    .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                    .child(Icon::new(icon).size(zpx(12.)))
            })
            .child(
                self.status_item(
                    "status-theme",
                    format!("Theme {}, change", self.palette.label),
                )
                .on_click(
                    cx.listener(|this, _, window, cx| this.open_palette_with(":", window, cx)),
                )
                .child(Icon::new(LucideIcon::Palette).size(zpx(12.)))
                .child(self.palette.label.clone()),
            )
            .child(
                self.status_item("status-mcp", mcp.clone())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.active_rail = RailSection::Settings;
                        this.settings_page = super::settings_view::SettingsPage::Integrations;
                        cx.notify();
                    }))
                    .child(Icon::new(LucideIcon::Cable).size(zpx(12.)))
                    .child(mcp),
            )
            .child(
                self.status_item("status-messages", "Messages")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_result_tab(ResultTab::Messages);
                        cx.notify();
                    }))
                    .child(Icon::new(LucideIcon::Bell).size(zpx(12.))),
            );

        h_flex()
            .h(zpx(STATUS_BAR_H))
            .flex_shrink_0()
            .px_2()
            .text_color(self.c(self.palette.fg_muted))
            .justify_between()
            .items_center()
            .text_small()
            .overflow_hidden()
            .child(left)
            .child(right)
    }

    pub(super) fn render_ai_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_ai_drawer_panel(cx)
    }

    pub(super) fn palette_matches(&self) -> Vec<crate::palette::PaletteItem> {
        let connections = &self.profile_names;
        let themes: Vec<(String, String)> = self
            .custom_themes
            .iter()
            .map(|t| (t.id.clone(), t.label.clone()))
            .chain(
                builtin_themes()
                    .iter()
                    .map(|t| (t.id.to_string(), t.label.to_string())),
            )
            .collect();
        let items =
            build_palette_items(connections, &self.ws.schema_index.borrow().objects, &themes);
        let query = self.palette_query.trim();
        // `@` and a bare search look through every connection.
        let needle = match query.chars().next() {
            Some('@') => query[1..].trim(),
            Some('>' | ':' | '#') => "",
            _ => query,
        };
        let mut found = filter_palette_items(&items, &self.palette_query, 60);
        if !needle.is_empty() {
            found.retain(|i| i.category != PaletteCategory::SchemaObject);
            found.extend(
                self.search_hits(needle, 60)
                    .into_iter()
                    .map(|hit| PaletteItem {
                        category: PaletteCategory::SchemaObject,
                        label: hit.short_label(),
                        detail: format!("{} {}", hit.kind, hit.detail).trim().to_string(),
                        action: PaletteAction::OpenHit(Box::new(hit)),
                        command: None,
                    }),
            );
        }
        // Boost recently visited objects to the top of SchemaObject matches.
        if !self.ws.recent_objects.is_empty() {
            let recent = &self.ws.recent_objects;
            let idx = self.ws.schema_index.borrow();
            let rank = |item: &PaletteItem| -> usize {
                match &item.action {
                    PaletteAction::OpenObject(oid) => idx
                        .objects
                        .iter()
                        .find(|o| o.oid == *oid)
                        .and_then(|o| {
                            recent
                                .iter()
                                .position(|(s, n)| s == &o.schema && n == &o.name)
                        })
                        .unwrap_or(usize::MAX),
                    _ => usize::MAX,
                }
            };
            found.sort_by_key(|item| (item.category != PaletteCategory::SchemaObject, rank(item)));
        }
        found
    }

    /// Moves the palette highlight by `delta` rows, wrapping around.
    fn move_palette_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.palette_matches().len();
        if count == 0 {
            return;
        }
        let next = (self.palette_selected as isize + delta).rem_euclid(count as isize) as usize;
        self.palette_selected = next;
        self.palette_scroll.scroll_to_item(next);
        let picked = self.palette_matches().get(next).cloned();
        match picked.map(|p| p.action) {
            Some(PaletteAction::SwitchTheme(id)) => self.preview_theme(&id, cx),
            _ => self.clear_theme_preview(cx),
        }
        cx.notify();
    }

    /// Runs the highlighted palette row (Enter in the palette input).
    pub(super) fn confirm_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.palette_open {
            return;
        }
        let matches = self.palette_matches();
        if let Some(item) = matches.get(self.palette_selected.min(matches.len().saturating_sub(1)))
        {
            self.execute_palette_action(item.action.clone(), window, cx);
        }
    }

    pub(super) fn render_palette_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let fg_muted = self.c(self.palette.fg_muted);
        let border = self.c(self.palette.border);
        let hover = self.hover_bg();
        let selected_bg = self.selected_bg();
        let matches = self.palette_matches();
        let selected = self.palette_selected.min(matches.len().saturating_sub(1));

        let mut list = v_flex().p_1();
        if matches.is_empty() {
            list = list.child(
                div()
                    .p_4()
                    .child(self.muted("No matching commands or objects")),
            );
        }
        for (idx, item) in matches.into_iter().enumerate() {
            let action = item.action.clone();
            let icon = match item.category {
                PaletteCategory::Action => LucideIcon::Zap,
                PaletteCategory::Theme => LucideIcon::Palette,
                PaletteCategory::Connection => LucideIcon::Plug,
                PaletteCategory::SchemaObject => LucideIcon::Table,
            };
            let is_selected = idx == selected;
            list = list.child(
                h_flex()
                    .id(("pal-item", idx))
                    .control(Role::ListBoxOption, item.label.clone())
                    .aria_selected(is_selected)
                    // The arrow keys choose while the cursor stays in the field.
                    .mouse_only()
                    .h(zpx(30.))
                    .px_2()
                    .gap_2p5()
                    .rounded(zpx(RADIUS))
                    .cursor_pointer()
                    .items_center()
                    .when(is_selected, |el| el.bg(selected_bg))
                    .when(!is_selected, |el| el.hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.execute_palette_action(action.clone(), window, cx);
                    }))
                    .when(matches!(item.action, PaletteAction::SwitchTheme(_)), |el| {
                        let preview_id = match &item.action {
                            PaletteAction::SwitchTheme(id) => id.clone(),
                            _ => String::new(),
                        };
                        el.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                            if *hovered {
                                this.preview_theme(&preview_id, cx);
                            }
                        }))
                    })
                    .child(Icon::new(icon).size(zpx(14.)).text_color(if is_selected {
                        self.c(self.palette.accent)
                    } else {
                        fg_muted
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ui()
                            .child(
                                self.marked(
                                    item.label,
                                    self.palette_query
                                        .trim()
                                        .trim_start_matches(['@', '>', ':', '#']),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(zpx(260.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_small()
                            .text_color(fg_muted)
                            .child(item.detail),
                    )
                    .children(
                        item.command
                            .and_then(|id| self.keys_for(id))
                            .map(|keys| self.kbd(keys)),
                    ),
            );
        }

        let hint = |keys: &'static str, what: &'static str| {
            h_flex()
                .gap_1()
                .items_center()
                .child(self.kbd(keys))
                .child(self.muted(what))
        };

        self.dialog_backdrop("palette-backdrop", BotSurface::Palette, cx)
            .flex()
            .justify_center()
            .items_start()
            .pt(zpx(TITLE_BAR_H + 8.))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_palette(window, cx)))
            .child(
                v_flex()
                    .id("palette-box")
                    .key_context("CommandPalette")
                    .w(zpx(680.))
                    .max_w(relative(0.96))
                    .max_h(zpx(520.))
                    .bg(self.c(self.palette.bg1))
                    .rounded(zpx(10.))
                    .border_1()
                    .border_color(self.c(self.palette.border_strong))
                    .shadow_lg()
                    .overflow_hidden()
                    // The palette input owns Up/Down/Escape; take them first.
                    .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                        cx.stop_propagation();
                        this.move_palette_selection(-1, cx);
                    }))
                    .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                        cx.stop_propagation();
                        this.move_palette_selection(1, cx);
                    }))
                    .capture_action(cx.listener(|this, _: &InputEscape, window, cx| {
                        cx.stop_propagation();
                        this.toggle_palette(window, cx);
                    }))
                    // Clicks inside must not close the palette.
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(border)
                            .child(
                                Icon::new(LucideIcon::Search)
                                    .size(zpx(16.))
                                    .text_color(fg_muted),
                            )
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.palette_input)
                                        .aria_label("Command")
                                        .appearance(false),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .id("palette-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.palette_scroll)
                            .follows_focus(&self.palette_scroll)
                            .child(list),
                    )
                    .child(
                        h_flex()
                            .h(zpx(30.))
                            .flex_shrink_0()
                            .px_3()
                            .gap_4()
                            .items_center()
                            .border_t_1()
                            .border_color(border)
                            .bg(self.c(self.palette.bg0))
                            .child(hint("↑↓", "navigate"))
                            .child(hint("Enter", "run"))
                            .child(hint("Esc", "close"))
                            .child(div().flex_1())
                            .children(self.bot_tag(BotSurface::Palette))
                            .child(self.muted("> commands   : themes   # connections   @ objects")),
                    )
                    .children(self.bot_ring(BotSurface::Palette, 9.)),
            )
    }
}
