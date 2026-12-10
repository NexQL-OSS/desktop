//! Window chrome: top bar, activity rail, status bar, command palette and the
//! AI drawer.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, Sizable as _, h_flex, input::Input, v_flex};
use gpui_kit::{
    Context, Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use nexql_policy::AccessMode;
use nexql_theme::{ThemePalette, apply_palette_to_gpui, builtin_themes, find_theme};

use super::dba_view::DbaTab;
use super::ui::Btn;
use super::{NexqlDesktopApp, RailSection, ResultTab};
use crate::palette::{PaletteAction, build_palette_items, filter_palette_items};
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
            PaletteAction::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            PaletteAction::ToggleAiDrawer => self.ai_drawer_open = !self.ai_drawer_open,
            PaletteAction::ToggleEditMode => self.edit_mode = !self.edit_mode,
            PaletteAction::RefreshSchema => self.load_catalog(),
            PaletteAction::OpenSettings => self.active_rail = RailSection::Settings,
            PaletteAction::OpenNotebooks => self.active_rail = RailSection::Notebooks,
            PaletteAction::OpenNotebookFile => {
                self.active_rail = RailSection::Notebooks;
                self.pick_notebook(window, cx);
            }
            PaletteAction::OpenDashboard => self.show_dba(DbaTab::Dashboard, cx),
            PaletteAction::OpenActivityMonitor => self.show_dba(DbaTab::Activity, cx),
            PaletteAction::OpenLocks => self.show_dba(DbaTab::Locks, cx),
            PaletteAction::OpenMaintenance => self.show_dba(DbaTab::Maintenance, cx),
            PaletteAction::OpenBackupRestore => self.show_dba(DbaTab::Backup, cx),
            PaletteAction::OpenPsqlPane => {
                if self.active_rail == RailSection::Settings {
                    self.active_rail = RailSection::Sql;
                }
                self.active_result_tab = ResultTab::Psql;
            }
            PaletteAction::ExportCsv => self.export_results(false, cx),
            PaletteAction::ExportJson => self.export_results(true, cx),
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

    pub(super) fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = self.c(self.palette.accent);
        let live = self.live().is_some();
        let dot = if live {
            self.c(self.palette.ok)
        } else {
            self.c(self.palette.fg_muted)
        };
        // WRITE and ADMIN are loud on purpose.
        let mode_kind = match self.access_mode {
            AccessMode::Read => Btn::Normal,
            AccessMode::Write | AccessMode::Admin => Btn::Danger,
        };

        h_flex()
            .h(px(34.))
            .flex_shrink_0()
            .px_3()
            .bg(self.c(self.palette.bg1))
            .border_b_1()
            .border_color(self.c(self.palette.border))
            .justify_between()
            .items_center()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .id("toggle-sidebar-btn")
                            .px_1p5()
                            .py_1()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sidebar_open = !this.sidebar_open;
                                this.workspace_dirty = true;
                                cx.notify();
                            }))
                            .child(Icon::new(LucideIcon::PanelLeft).size(px(14.))),
                    )
                    .child(self.muted("NEXQL DESKTOP"))
                    .child(div().size(px(6.)).bg(dot))
                    .child(div().text_xs().child(self.connection_label()))
                    .child(
                        self.button("toggle-mode-btn", mode_label(self.access_mode), mode_kind)
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_access_mode(cx))),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        self.button("open-palette-btn", "Ctrl+K  Commands", Btn::Normal)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_palette(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("toggle-ai-btn")
                            .px_2()
                            .py_0p5()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if self.ai_drawer_open {
                                accent
                            } else {
                                self.c(self.palette.border_strong)
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ai_drawer_open = !this.ai_drawer_open;
                                cx.notify();
                            }))
                            .child(Icon::new(LucideIcon::Bot).size(px(13.)).text_color(accent)),
                    ),
            )
    }

    pub(super) fn render_activity_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg0 = self.c(self.palette.bg0);
        let bg1 = self.c(self.palette.bg1);
        let border_strong = self.c(self.palette.border_strong);
        let accent = self.c(self.palette.accent);
        let fg_muted = self.c(self.palette.fg_muted);

        let item = |id: &'static str, icon: LucideIcon, active: bool| {
            div()
                .id(id)
                .size(px(28.))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(if active { border_strong } else { bg1 })
                .bg(if active { bg0 } else { bg1 })
                .text_color(if active { accent } else { fg_muted })
                .child(Icon::new(icon).size(px(15.)))
        };
        let section = |section: RailSection| self.active_rail == section;

        v_flex()
            .w(px(40.))
            .h_full()
            .bg(bg1)
            .border_r_1()
            .border_color(self.c(self.palette.border))
            .py_2()
            .gap_1p5()
            .items_center()
            .child(
                item("rail-sql", LucideIcon::Terminal, section(RailSection::Sql)).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.active_rail = RailSection::Sql;
                        cx.notify();
                    }),
                ),
            )
            .child(
                item(
                    "rail-notebooks",
                    LucideIcon::BookOpen,
                    section(RailSection::Notebooks),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.active_rail = RailSection::Notebooks;
                    cx.notify();
                })),
            )
            .child(item("rail-search", LucideIcon::Search, false).on_click(
                cx.listener(|this, _, window, cx| this.open_palette_with("@", window, cx)),
            ))
            .child(
                item("rail-history", LucideIcon::Clock, false).on_click(cx.listener(
                    |this, _, _, cx| {
                        if this.active_rail == RailSection::Settings {
                            this.active_rail = RailSection::Sql;
                        }
                        this.active_result_tab = ResultTab::History;
                        cx.notify();
                    },
                )),
            )
            .child(
                item(
                    "rail-dash",
                    LucideIcon::Wrench,
                    section(RailSection::Dashboard),
                )
                .on_click(cx.listener(|this, _, _, cx| this.show_dba(this.dba.tab, cx))),
            )
            .child(div().flex_1())
            .child(
                item(
                    "rail-settings",
                    LucideIcon::Settings,
                    section(RailSection::Settings),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.active_rail = RailSection::Settings;
                    cx.notify();
                })),
            )
    }

    pub(super) fn render_status_bar(&self) -> impl IntoElement {
        let ok = self.c(self.palette.ok);
        let err = self.c(self.palette.err);
        let summary = match (&self.syntax, &self.last_error) {
            (Some(_), _) => "Syntax error".to_string(),
            (None, Some(_)) => "Last query failed (see Messages)".to_string(),
            (None, None) => format!("{} statement(s) in editor", self.statement_count),
        };
        let healthy = self.syntax.is_none() && self.last_error.is_none();
        let waiting = self.env.allowlist.pending().len();
        let mcp = match (&self.env.hub, waiting) {
            (None, _) => "MCP off".to_string(),
            (Some(_), 0) => "MCP on".to_string(),
            (Some(_), n) => format!("MCP: {n} client(s) waiting for approval"),
        };

        h_flex()
            .h(px(24.))
            .flex_shrink_0()
            .px_3()
            .bg(self.c(self.palette.status_bg))
            .text_color(self.c(self.palette.status_fg))
            .border_t_1()
            .border_color(self.c(self.palette.border))
            .justify_between()
            .items_center()
            .text_xs()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(div().size(px(6.)).bg(if healthy { ok } else { err }))
                    .child(summary),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(self.palette.label.clone())
                    .child(mcp),
            )
    }

    pub(super) fn render_ai_drawer(&self) -> impl IntoElement {
        v_flex()
            .size_full()
            .bg(self.c(self.palette.bg1))
            .border_l_1()
            .border_color(self.c(self.palette.border))
            .p_2p5()
            .gap_2()
            .child(div().text_xs().child("NEXQL PLANNER"))
            .child(self.muted("The AI planner arrives in the next stage (Phase 3)."))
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

    pub(super) fn render_palette_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg0 = self.c(self.palette.bg0);
        let accent = self.c(self.palette.accent);
        let border = self.c(self.palette.border);

        let mut list = v_flex();
        for (idx, item) in self.palette_matches().into_iter().enumerate() {
            let action = item.action.clone();
            list = list.child(
                h_flex()
                    .id(("pal-item", idx))
                    .px_2p5()
                    .py_1p5()
                    .cursor_pointer()
                    .border_b_1()
                    .border_color(border)
                    .justify_between()
                    .items_center()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.execute_palette_action(action.clone(), window, cx);
                    }))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(accent)
                                    .child(item.category.prefix_badge()),
                            )
                            .child(div().text_xs().child(item.label)),
                    )
                    .child(self.muted(item.detail)),
            );
        }

        div()
            .id("palette-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(64.))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_palette(window, cx)))
            .child(
                v_flex()
                    .id("palette-box")
                    .w(px(640.))
                    .h(px(440.))
                    .bg(self.c(self.palette.bg1))
                    .border_1()
                    .border_color(accent)
                    // Clicks inside must not close the palette.
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .p_2()
                            .bg(bg0)
                            .child(Input::new(&self.palette_input).small()),
                    )
                    .child(
                        div()
                            .id("palette-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(list),
                    ),
            )
    }
}
