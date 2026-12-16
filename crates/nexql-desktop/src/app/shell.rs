//! Window chrome: top bar, activity rail, status bar, command palette and the
//! AI drawer.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::input::{Escape as InputEscape, MoveDown, MoveUp};
use gpui_kit::component::{Icon, h_flex, input::Input, tooltip::Tooltip, v_flex};
use gpui_kit::{
    Context, Focusable as _, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
    relative,
};
use nexql_policy::AccessMode;
use nexql_theme::{ThemePalette, apply_palette_to_gpui, builtin_themes, find_theme};

use super::bot_marks::BotSurface;
use super::connect::ConnState;
use super::dba_view::DbaTab;
use super::ui::{ACTIVITY_BAR_W, RADIUS, STATUS_BAR_H, TITLE_BAR_H, TextScale as _};
use super::{NexqlDesktopApp, RailSection, ResultTab};
use crate::palette::{
    PaletteAction, PaletteCategory, PanelPage, build_palette_items, filter_palette_items,
};
use crate::profiles::mode_label;

/// A built-in or user theme by id.
pub(super) fn find_palette(id: &str, custom: &[ThemePalette]) -> Option<ThemePalette> {
    custom
        .iter()
        .find(|t| t.id == id)
        .cloned()
        .or_else(|| find_theme(id).map(ThemePalette::from))
}

impl NexqlDesktopApp {
    pub(super) fn switch_theme(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(palette) = find_palette(id, &self.custom_themes) else {
            return;
        };
        apply_palette_to_gpui(&palette, cx);
        self.table.update(cx, |table, cx| {
            table.delegate_mut().update_theme(&palette);
            cx.notify();
        });
        self.palette = palette;
        self.env.settings.theme = id.to_string();
        self.save_settings();
        cx.notify();
    }

    pub(super) fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_open {
            self.palette_open = false;
            self.editor.update(cx, |editor, cx| {
                editor.focus_handle(cx).focus(window, cx);
            });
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
            PaletteAction::RunQuery if notebook => self.run_notebook_from_key(window, cx),
            PaletteAction::SaveQuery if notebook => self.save_notebook(cx),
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
            PaletteAction::CancelQuery => self.cancel_running(cx),
            PaletteAction::NewTab => {
                self.active_rail = RailSection::Sql;
                self.open_tab(None, String::new(), window, cx);
            }
            PaletteAction::SaveQuery => self.save_active_query(cx),
            PaletteAction::ToggleSidebar => self.toggle_sidebar(cx),
            PaletteAction::TogglePanel => self.toggle_panel(cx),
            PaletteAction::MaximizePanel => {
                self.panel_open = true;
                self.panel_maximized = !self.panel_maximized;
            }
            PaletteAction::AlignPanel(align) => self.set_panel_align(align, cx),
            PaletteAction::ToggleAiDrawer => self.ai_drawer_open = !self.ai_drawer_open,
            PaletteAction::ToggleEditMode => self.edit_mode = !self.edit_mode,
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
            PaletteAction::OpenErd => {
                self.active_rail = RailSection::Erd;
            }
            PaletteAction::OpenActivityMonitor => self.show_dba(DbaTab::Activity, cx),
            PaletteAction::OpenLocks => self.show_dba(DbaTab::Locks, cx),
            PaletteAction::OpenMaintenance => self.show_dba(DbaTab::Maintenance, cx),
            PaletteAction::OpenBackupRestore => self.show_dba(DbaTab::Backup, cx),
            PaletteAction::OpenServerConfig => self.show_dba(DbaTab::Config, cx),
            PaletteAction::OpenSchemaDiff => self.show_dba(DbaTab::SchemaDiff, cx),
            PaletteAction::OpenPsqlPane => {
                if self.active_rail == RailSection::Settings {
                    self.active_rail = RailSection::Sql;
                }
                self.show_result_tab(ResultTab::Psql);
            }
            PaletteAction::ExportCsv => self.export_results(false, cx),
            PaletteAction::ExportJson => self.export_results(true, cx),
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
            PaletteAction::NewNotebook => self.new_notebook(window, cx),
            PaletteAction::NewConnection => self.open_new_connection_form(window, cx),
            PaletteAction::CycleAccessMode => self.cycle_access_mode(cx),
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
                });
            }
            PaletteAction::CommitEdits if self.staging.is_empty() => {}
            PaletteAction::CommitEdits => self.commit_staging(cx),
            PaletteAction::DiscardEdits => self.discard_staging(cx),
            PaletteAction::SwitchTheme(id) => self.switch_theme(&id, cx),
            PaletteAction::SelectConnection(name) => self.connect_profile(&name, cx),
            PaletteAction::OpenObject(oid) => {
                let object = self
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

    /// Shell of the connection name for the title bar and status bar.
    fn short_connection(&self) -> String {
        match (&self.conn, self.active_profile.as_deref()) {
            (_, None) if self.profile_names.is_empty() => "No connection".into(),
            (_, None) => "Not connected".into(),
            (_, Some(name)) => name.to_string(),
        }
    }

    pub(super) fn connection_dot(&self) -> gpui_kit::Hsla {
        match &self.conn {
            ConnState::Live(_) => self.c(self.palette.ok),
            ConnState::Connecting => self.c(self.palette.warn),
            ConnState::Failed(_) => self.c(self.palette.err),
            ConnState::Offline => self.c(self.palette.fg_muted),
        }
    }

    pub(super) fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = self.palette.accent;
        let hover = self.hover_bg();
        let fg_muted = self.c(self.palette.fg_muted);

        // WRITE and ADMIN are loud on purpose.
        let mode_color = match self.access_mode {
            AccessMode::Read => self.palette.ok,
            AccessMode::Write => self.palette.warn,
            AccessMode::Admin => self.palette.err,
        };

        let brand = h_flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .size(px(22.))
                    .rounded(px(7.))
                    .bg(self.c(accent))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(LucideIcon::Database)
                            .size(px(12.))
                            .text_color(self.c(self.palette.accent_fg)),
                    ),
            )
            .child(
                div()
                    .text_ui()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("NexQL"),
            );

        let command_center = h_flex()
            .id("open-palette-btn")
            .w(px(520.))
            .max_w(relative(0.5))
            .px_2p5()
            .gap_2()
            .items_center()
            .h(px(30.))
            .rounded(px(15.))
            .bg(self.ca(self.palette.fg0, 0.06))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_palette(window, cx)))
            .child(
                Icon::new(LucideIcon::Search)
                    .size(px(14.))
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
            .h(px(28.))
            .px_2p5()
            .gap_2()
            .items_center()
            .rounded(px(14.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(|this, _, window, cx| this.open_palette_with("#", window, cx)))
            .tooltip(|window, cx| Tooltip::new("Switch connection").build(window, cx))
            .child(self.dot(self.connection_dot(), 8.))
            .child(div().text_ui().child(self.short_connection()));

        let mode_pill = div()
            .id("toggle-mode-btn")
            .h(px(22.))
            .px_2p5()
            .flex()
            .items_center()
            .rounded(px(11.))
            .bg(self.ca(mode_color, 0.16))
            .text_color(self.c(mode_color))
            .text_label()
            .font_weight(FontWeight::BOLD)
            .cursor_pointer()
            .tooltip(|window, cx| {
                Tooltip::new("Access mode — click to cycle READ / WRITE / ADMIN").build(window, cx)
            })
            .on_click(cx.listener(|this, _, _, cx| this.cycle_access_mode(cx)))
            .child(mode_label(self.access_mode));

        h_flex()
            .h(px(TITLE_BAR_H))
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
                .w(px(ACTIVITY_BAR_W))
                .h(px(44.))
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
                        .size(px(38.))
                        .rounded(px(12.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(active, |el| el.bg(accent_bg))
                        .hover(move |s| s.bg(hover_bg))
                        .child(Icon::new(icon).size(px(20.))),
                )
        };
        let section = |section: RailSection| self.active_rail == section;
        let history_active = self.panel_open
            && self.active_result_tab == ResultTab::History
            && section(RailSection::Sql);

        v_flex()
            .w(px(ACTIVITY_BAR_W))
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
                .on_click(cx.listener(|this, _, _, cx| this.show_dba(this.dba.tab, cx))),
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

    /// One clickable segment of the status bar.
    fn status_item(&self, id: &'static str) -> gpui_kit::Stateful<gpui_kit::Div> {
        let hover = self.hover_bg();
        h_flex()
            .id(id)
            .h(px(STATUS_BAR_H - 4.))
            .rounded(px(10.))
            .px_2()
            .gap_1()
            .items_center()
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
    }

    pub(super) fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let problems = usize::from(self.syntax.is_some()) + usize::from(self.last_error.is_some());
        let waiting = self.env.allowlist.pending().len();
        let mcp = match (&self.env.hub, waiting) {
            (None, _) => "MCP off".to_string(),
            (Some(_), 0) => "MCP".to_string(),
            (Some(_), n) => format!("MCP · {n} waiting"),
        };
        let rows = self.table.read(cx).delegate().total_rows();
        let mode_color = match self.access_mode {
            AccessMode::Read => None,
            AccessMode::Write => Some(self.palette.warn),
            AccessMode::Admin => Some(self.palette.err),
        };
        let accent_fg = self.c(self.palette.accent_fg);

        let left = h_flex()
            .h_full()
            .gap_1()
            .items_center()
            .child(
                self.status_item("status-connection")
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
                    .child(Icon::new(LucideIcon::Plug).size(px(12.)))
                    .child(match (&self.conn, self.live()) {
                        (_, Some(live)) if live.session.is_tunneled() => {
                            format!("{} · SSH", self.short_connection())
                        }
                        (ConnState::Connecting, _) => {
                            format!("{} · connecting…", self.short_connection())
                        }
                        (ConnState::Failed(_), _) => {
                            format!("{} · failed", self.short_connection())
                        }
                        _ => self.short_connection(),
                    }),
            )
            .child(
                self.status_item("status-mode")
                    .when_some(mode_color, |el, color| {
                        el.bg(self.c(color)).text_color(self.c(self.palette.bg0))
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.cycle_access_mode(cx)))
                    .child(Icon::new(LucideIcon::Shield).size(px(12.)))
                    .child(mode_label(self.access_mode)),
            )
            .child(
                self.status_item("status-problems")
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
                        .size(px(12.)),
                    )
                    .child(match problems {
                        0 => "No problems".to_string(),
                        1 => "1 problem".to_string(),
                        n => format!("{n} problems"),
                    }),
            )
            .when_some(self.visible_vim_editor(), |el, which| {
                el.child(
                    self.status_item("status-vim")
                        .child(self.vim.get(which).status()),
                )
            })
            .when(self.running.is_some(), |el| {
                el.child(
                    self.status_item("status-running")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_running(cx)))
                        .child(Icon::new(LucideIcon::LoaderCircle).size(px(12.)))
                        .child("Running — click to cancel"),
                )
            });

        let right = h_flex()
            .h_full()
            .gap_0p5()
            .items_center()
            .child(
                self.status_item("status-rows")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_result_tab(ResultTab::Results);
                        cx.notify();
                    }))
                    .child(match self.last_exec_ms {
                        Some(ms) => format!("{rows} rows · {ms} ms"),
                        None => format!("{rows} rows"),
                    }),
            )
            .child(
                self.status_item("status-statements")
                    .child(format!("{} stmt", self.statement_count)),
            )
            .child(self.status_item("status-lang").child("PostgreSQL"))
            .child(
                self.status_item("status-theme")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_palette_with(":", window, cx)),
                    )
                    .child(Icon::new(LucideIcon::Palette).size(px(12.)))
                    .child(self.palette.label.clone()),
            )
            .child(
                self.status_item("status-mcp")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.active_rail = RailSection::Settings;
                        this.settings_page = super::settings_view::SettingsPage::Integrations;
                        cx.notify();
                    }))
                    .child(Icon::new(LucideIcon::Cable).size(px(12.)))
                    .child(mcp),
            )
            .child(
                self.status_item("status-messages")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_result_tab(ResultTab::Messages);
                        cx.notify();
                    }))
                    .child(Icon::new(LucideIcon::Bell).size(px(12.))),
            );

        h_flex()
            .h(px(STATUS_BAR_H))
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
        let items = build_palette_items(connections, &self.schema_index.borrow().objects, &themes);
        filter_palette_items(&items, &self.palette_query, 60)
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
                    .h(px(30.))
                    .px_2()
                    .gap_2p5()
                    .rounded(px(RADIUS))
                    .cursor_pointer()
                    .items_center()
                    .when(is_selected, |el| el.bg(selected_bg))
                    .when(!is_selected, |el| el.hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.execute_palette_action(action.clone(), window, cx);
                    }))
                    .child(Icon::new(icon).size(px(14.)).text_color(if is_selected {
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
                            .child(item.label),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(260.))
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
            .pt(px(TITLE_BAR_H + 8.))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_palette(window, cx)))
            .child(
                v_flex()
                    .id("palette-box")
                    .key_context("CommandPalette")
                    .w(px(680.))
                    .max_w(relative(0.96))
                    .max_h(px(520.))
                    .bg(self.c(self.palette.bg1))
                    .rounded(px(10.))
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
                                    .size(px(16.))
                                    .text_color(fg_muted),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.palette_input).appearance(false)),
                            ),
                    )
                    .child(
                        div()
                            .id("palette-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.palette_scroll)
                            .child(list),
                    )
                    .child(
                        h_flex()
                            .h(px(30.))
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
