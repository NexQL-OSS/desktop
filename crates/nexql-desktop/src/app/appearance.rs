//! Fonts, zoom and editor settings: applying them to the window, their part of
//! the Settings pages, and the Format SQL command.

use gpui_kit::component::input::{Input, TabSize};
use gpui_kit::component::{Sizable as _, Theme};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};

use super::ui::Btn;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection};
use crate::access::{Control as _, FollowsFocus as _, Role};
use crate::kit::{tpx, zpx};
use crate::settings::{
    EDITOR_FONT_SIZES, INDENT_WIDTHS, Settings, UI_FONT_SIZE, UI_FONT_SIZES, zoom_step,
};
use crate::sql_format;
use gpui_kit::component::input::EditorState;

/// The fonts the theme came with, and those the system has.
#[derive(Clone)]
pub(super) struct Fonts {
    ui: SharedString,
    mono: SharedString,
    pub(super) installed: Vec<String>,
}

impl Fonts {
    /// Read before any setting is applied to the theme.
    pub(super) fn read(cx: &App) -> Self {
        let theme = Theme::global(cx);
        let installed = cx
            .text_system()
            .all_font_names()
            .into_iter()
            .filter(|name| !name.starts_with('.'))
            .collect();
        Self {
            ui: theme.font_family.clone(),
            mono: theme.mono_font_family.clone(),
            installed,
        }
    }

    /// The chosen family, or the default when none is or it has gone.
    fn family(&self, chosen: &str, default: &SharedString) -> SharedString {
        if self.installed.iter().any(|f| f == chosen) {
            chosen.to_string().into()
        } else {
            default.clone()
        }
    }
}

/// Sets the scale every view measures with.
pub(super) fn set_scale(settings: &Settings) {
    crate::kit::set_scale(
        settings.zoom as f32 / 100.,
        settings.ui_font_size / UI_FONT_SIZE,
    );
}

impl NexqlDesktopApp {
    /// Puts fonts and sizes on the theme. Needed again after a theme change,
    /// which brings its own.
    pub(super) fn apply_fonts(&self, cx: &mut App) {
        let settings = &self.env.settings;
        set_scale(settings);
        let ui = self.fonts.family(&settings.ui_font, &self.fonts.ui);
        let mono = self.fonts.family(&settings.editor_font, &self.fonts.mono);
        // 14px is the themes' base size, which `rem` lengths follow.
        let (base, code) = (tpx(14.), zpx(settings.editor_font_size));
        Theme::update(cx, |theme| {
            theme.font_family = ui;
            theme.mono_font_family = mono;
            theme.font_size = base;
            theme.mono_font_size = code;
        });
    }

    /// Applies indentation and wrapping to the SQL and notebook editors.
    pub(super) fn apply_editor_options(&self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = &self.env.settings;
        let tab = TabSize {
            tab_size: settings.indent_width as usize,
            hard_tabs: settings.indent_tabs,
        };
        let wrap = settings.word_wrap;
        let code: [&Entity<EditorState>; 3] = [
            &self.editor,
            &self.notebook_editor,
            &self.notebook_text_editor,
        ];
        for editor in code {
            editor.update(cx, |editor, cx| {
                editor.set_tab_size(tab, cx);
                editor.set_soft_wrap(wrap, window, cx);
            });
        }
        // Notes are prose and always wrap.
        self.notebook_md_editor
            .update(cx, |editor, cx| editor.set_tab_size(tab, cx));
    }

    /// Saves a changed setting and shows it at once.
    fn change_appearance(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Settings),
    ) {
        let before = (self.env.settings.zoom, self.env.settings.ui_font_size);
        change(&mut self.env.settings);
        self.env.settings.clamp_appearance();
        self.save_settings();
        self.apply_fonts(cx);
        self.apply_editor_options(window, cx);
        if before != (self.env.settings.zoom, self.env.settings.ui_font_size) {
            self.refresh_tables(cx);
        }
        window.refresh();
        cx.notify();
    }

    /// `Ctrl+=` (`Some(true)`), `Ctrl+-` and `Ctrl+0` (`None`).
    pub(super) fn zoom_app(
        &mut self,
        step: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_appearance(window, cx, |s| {
            s.zoom = step.map_or(100, |up| zoom_step(s.zoom, up));
        });
    }

    fn reset_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.change_appearance(window, cx, |s| {
            let d = Settings::default();
            s.ui_font = d.ui_font;
            s.ui_font_size = d.ui_font_size;
            s.editor_font = d.editor_font;
            s.editor_font_size = d.editor_font_size;
            s.zoom = d.zoom;
        });
    }

    fn reset_editor_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.change_appearance(window, cx, |s| {
            let d = Settings::default();
            s.indent_width = d.indent_width;
            s.indent_tabs = d.indent_tabs;
            s.word_wrap = d.word_wrap;
            s.format_on_save = d.format_on_save;
            s.ask_parameters = d.ask_parameters;
            s.default_row_limit = d.default_row_limit;
        });
        let sql = self.editor.read(cx).value().to_string();
        self.check_syntax(&sql, cx);
    }

    // ----- Format SQL ---------------------------------------------------------

    /// Formats the selection in `editor`, or all of it. Returns the new text
    /// when it changed; the editor can undo it.
    fn format_editor(
        &mut self,
        editor: &Entity<EditorState>,
        selection_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Option<String>, String> {
        let indent = self.env.settings.indent_unit();
        let (text, range) = {
            let state = editor.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        if selection_only && !range.is_empty() {
            let part = sql_format::format_selection(&text, range.clone(), &indent)?;
            if text.get(range.clone()) == Some(part.as_str()) {
                return Ok(None);
            }
            editor.update(cx, |editor, cx| editor.replace(part, window, cx));
        } else {
            let out = sql_format::format(&text, &indent)?;
            if out == text {
                return Ok(None);
            }
            let caret = sql_format::caret_after(&text, range.end, &out);
            editor.update(cx, |editor, cx| {
                editor.replace_all(out, window, cx);
                editor.set_selected_range(caret..caret, cx);
            });
        }
        Ok(Some(editor.read(cx).value().to_string()))
    }

    /// The Format SQL command: the selection, else the whole tab, cell or
    /// notebook text.
    pub(super) fn format_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let done = match self.active_rail {
            RailSection::Sql if !self.tabs.is_empty() => {
                let editor = self.editor.clone();
                self.format_editor(&editor, true, window, cx).map(|text| {
                    if let Some(text) = text
                        && let Some(tab) = self.tabs.get_mut(self.active_tab)
                    {
                        tab.sql = text;
                        self.workspace_dirty = true;
                    }
                })
            }
            RailSection::Notebooks if self.notebook_ui.text_view => {
                let editor = self.notebook_text_editor.clone();
                if editor.read(cx).selected_range().is_empty() {
                    // Cell by cell, so the notes are left as they are.
                    let failed = self.format_cells(window, cx);
                    failed.map_or(Ok(()), Err)
                } else {
                    self.format_editor(&editor, true, window, cx).map(|text| {
                        if let Some(text) = text {
                            self.notebook.apply_text(&text);
                            self.workspace_dirty = true;
                        }
                    })
                }
            }
            RailSection::Notebooks if self.notebook.active_cell().is_some_and(|c| c.is_sql()) => {
                let editor = self.notebook_editor.clone();
                let editing = self.notebook_ui.editing;
                self.format_editor(&editor, editing, window, cx)
                    .map(|text| {
                        if let Some(text) = text {
                            let active = self.notebook.active_cell;
                            self.notebook.update_cell_value(active, text);
                            self.workspace_dirty = true;
                        }
                    })
            }
            _ => Err("Open a SQL tab or a SQL cell to format it.".to_string()),
        };
        if let Err(why) = done {
            self.warn(why, cx);
        }
        cx.notify();
    }

    /// Comments or uncomments the lines at the caret or in the selection.
    pub(super) fn toggle_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = match self.active_rail {
            RailSection::Sql if !self.tabs.is_empty() => self.editor.clone(),
            RailSection::Notebooks if self.notebook_ui.text_view => {
                self.notebook_text_editor.clone()
            }
            RailSection::Notebooks if self.notebook_ui.editing => {
                if !self.notebook.active_cell().is_some_and(|c| c.is_sql()) {
                    return;
                }
                self.notebook_editor.clone()
            }
            _ => return,
        };
        let (text, range) = {
            let state = editor.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        let (lines, new) = sql_format::toggle_comment(&text, range.clone());
        let old_len = lines.len();
        let after = if range.is_empty() {
            // The caret stays on the same character.
            let moved = (range.start + new.len()).saturating_sub(old_len);
            let at = moved.max(lines.start);
            at..at
        } else {
            lines.start..lines.start + new.len()
        };
        editor.update(cx, |editor, cx| {
            editor.set_selected_range(lines, cx);
            editor.replace(new, window, cx);
            editor.set_selected_range(after, cx);
        });
        let text = editor.read(cx).value().to_string();
        match self.active_rail {
            RailSection::Sql => {
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    tab.sql = text;
                }
            }
            _ if self.notebook_ui.text_view => self.notebook.apply_text(&text),
            _ => {
                let active = self.notebook.active_cell;
                self.notebook.update_cell_value(active, text);
            }
        }
        self.workspace_dirty = true;
        cx.notify();
    }

    /// Formats every SQL cell of the notebook and reloads what is on screen.
    /// Cells that cannot be formatted are kept; the first reason is returned.
    pub(super) fn format_cells(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let indent = self.env.settings.indent_unit();
        let (mut failed, mut changed) = (None, Vec::new());
        for (index, cell) in self.notebook.cells.iter_mut().enumerate() {
            if !cell.is_sql() {
                continue;
            }
            match sql_format::format(&cell.cell.value, &indent) {
                Ok(out) if out != cell.cell.value => {
                    cell.cell.value = out;
                    changed.push(index);
                }
                Ok(_) => {}
                Err(why) => {
                    failed.get_or_insert(format!("Cell {}: {why}", index + 1));
                }
            }
        }
        if changed.is_empty() {
            return failed;
        }
        self.workspace_dirty = true;
        let shown = if self.notebook_ui.text_view {
            Some((self.notebook_text_editor.clone(), self.notebook.to_text()))
        } else {
            let active = self.notebook.active_cell;
            changed.contains(&active).then(|| {
                let value = self.notebook.cells[active].cell.value.clone();
                (self.notebook_editor.clone(), value)
            })
        };
        if let Some((editor, text)) = shown {
            editor.update(cx, |editor, cx| editor.replace_all(text, window, cx));
        }
        failed
    }

    /// "Format on save" for the SQL tab about to be saved. What cannot be
    /// formatted is saved as it is.
    pub(super) fn format_tab_before_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.env.settings.format_on_save || self.tabs.get(self.active_tab).is_none() {
            return;
        }
        let editor = self.editor.clone();
        match self.format_editor(&editor, false, window, cx) {
            Ok(Some(text)) => {
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    tab.sql = text;
                }
            }
            Ok(None) => {}
            Err(why) => self.log(format!("Saved without formatting. {why}")),
        }
    }

    // ----- Settings pages -----------------------------------------------------

    /// `-  value  +`, greyed out at the ends.
    #[allow(clippy::too_many_arguments)]
    fn stepper(
        &self,
        id: &'static str,
        label: String,
        value: f32,
        (low, high): (f32, f32),
        step: f32,
        cx: &mut Context<Self>,
        set: fn(&mut Settings, f32),
    ) -> gpui_kit::Div {
        let button = |end: &'static str, text: &'static str, next: f32, off: bool| {
            self.button(
                SharedString::from(format!("{id}-{end}")),
                text,
                if off { Btn::Disabled } else { Btn::Normal },
            )
            .debug_selector(move || format!("{id}-{end}"))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.change_appearance(window, cx, |s| set(s, next));
            }))
        };
        h_flex()
            .gap_1p5()
            .items_center()
            .child(button("down", "-", value - step, value <= low))
            .child(
                div()
                    .min_w(zpx(48.))
                    .flex()
                    .justify_center()
                    .text_ui()
                    .child(label),
            )
            .child(button("up", "+", value + step, value >= high))
    }

    /// The button naming the chosen font, which opens the list under it.
    fn font_button(&self, editor: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = &self.env.settings;
        let chosen = if editor {
            &settings.editor_font
        } else {
            &settings.ui_font
        };
        let label = match chosen.as_str() {
            "" => "System default".to_string(),
            name if self.fonts.installed.iter().any(|f| f == name) => name.to_string(),
            name => format!("{name} (not installed)"),
        };
        let id = if editor { "editor-font" } else { "ui-font" };
        let open = self.settings_form.font_picker == Some(editor);
        self.button(id, label, if open { Btn::Active } else { Btn::Normal })
            .debug_selector(move || id.to_string())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.settings_form.font_picker = (!open).then_some(editor);
                this.settings_form
                    .font_filter
                    .update(cx, |input, cx| input.set_value("", window, cx));
                cx.notify();
            }))
    }

    fn font_list(&self, editor: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let filter = self
            .form_value(&self.settings_form.font_filter, cx)
            .to_lowercase();
        let chosen = if editor {
            &self.env.settings.editor_font
        } else {
            &self.env.settings.ui_font
        };
        let names = std::iter::once(("", "System default"))
            .chain(
                self.fonts
                    .installed
                    .iter()
                    .map(|f| (f.as_str(), f.as_str())),
            )
            .filter(|(_, label)| filter.is_empty() || label.to_lowercase().contains(&filter));
        let mut list = v_flex()
            .id("font-list")
            .max_h(zpx(220.))
            .scrolls("font-list")
            .gap_0p5();
        for (index, (name, label)) in names.enumerate() {
            let name = name.to_string();
            list = list.child(
                div()
                    .id(("font-row", index))
                    .control(Role::ListBoxOption, label.to_string())
                    .aria_selected(&name == chosen)
                    .debug_selector(move || format!("font-row-{index}"))
                    .flex_shrink_0()
                    .px_2()
                    .py_1()
                    .rounded(zpx(6.))
                    .text_ui()
                    .cursor_pointer()
                    .when(&name == chosen, |el| {
                        el.bg(self.ca(self.palette.accent, 0.16))
                    })
                    .hover(|el| el.bg(self.ca(self.palette.fg0, 0.07)))
                    .child(label.to_string())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.settings_form.font_picker = None;
                        let name = name.clone();
                        this.change_appearance(window, cx, |s| {
                            if editor {
                                s.editor_font = name;
                            } else {
                                s.ui_font = name;
                            }
                        });
                    })),
            );
        }
        v_flex()
            .gap_1p5()
            .child(
                Input::new(&self.settings_form.font_filter)
                    .aria_label("Search fonts")
                    .small(),
            )
            .child(list)
    }

    fn reset_button(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
        reset: fn(&mut Self, &mut Window, &mut Context<Self>),
    ) -> gpui_kit::Div {
        h_flex().child(
            self.button(id, "Reset to defaults", Btn::Ghost)
                .debug_selector(move || id.to_string())
                .on_click(cx.listener(move |this, _, window, cx| reset(this, window, cx))),
        )
    }

    /// How to zoom from the keyboard, with the keys bound now.
    fn zoom_hint(&self) -> String {
        let keys: Vec<String> = ["zoom_in", "zoom_out", "zoom_reset"]
            .into_iter()
            .filter_map(|id| self.keys_for(id))
            .collect();
        if keys.is_empty() {
            "Applied at once.".into()
        } else {
            format!("Applied at once. {} zoom from anywhere.", keys.join(", "))
        }
    }

    pub(super) fn render_fonts_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let settings = &self.env.settings;
        let zoom = settings.zoom;
        let zoom_control = h_flex()
            .gap_1p5()
            .items_center()
            .child(
                self.button("zoom-out", "-", Btn::Normal)
                    .on_click(cx.listener(|this, _, w, cx| this.zoom_app(Some(false), w, cx))),
            )
            .child(
                div()
                    .min_w(zpx(48.))
                    .flex()
                    .justify_center()
                    .text_ui()
                    .child(format!("{zoom}%")),
            )
            .child(
                self.button("zoom-in", "+", Btn::Normal)
                    .debug_selector(|| "zoom-in".into())
                    .on_click(cx.listener(|this, _, w, cx| this.zoom_app(Some(true), w, cx))),
            );
        let picker = self.settings_form.font_picker;
        let size_label = |v: f32| format!("{v} px");
        self.section("Fonts and zoom", self.zoom_hint())
            .child(self.setting_row("Zoom", "Scales the whole window.", zoom_control))
            .child(self.divider())
            .child(self.setting_row(
                "Interface font",
                "Menus, trees, tabs and buttons.",
                self.font_button(false, cx),
            ))
            .when(picker == Some(false), |el| {
                el.child(self.font_list(false, cx))
            })
            .child(self.setting_row(
                "Interface size",
                "Size of body text.",
                self.stepper(
                    "ui-size",
                    size_label(settings.ui_font_size),
                    settings.ui_font_size,
                    UI_FONT_SIZES,
                    1.,
                    cx,
                    |s, v| s.ui_font_size = v,
                ),
            ))
            .child(self.divider())
            .child(self.setting_row(
                "Editor font",
                "SQL editors, notebooks and other code. A monospace font lines up best.",
                self.font_button(true, cx),
            ))
            .when(picker == Some(true), |el| {
                el.child(self.font_list(true, cx))
            })
            .child(self.setting_row(
                "Editor size",
                "Size of the text in SQL editors and notebooks.",
                self.stepper(
                    "editor-size",
                    size_label(settings.editor_font_size),
                    settings.editor_font_size,
                    EDITOR_FONT_SIZES,
                    0.5,
                    cx,
                    |s, v| s.editor_font_size = v,
                ),
            ))
            .child(self.reset_button("reset-appearance", cx, Self::reset_appearance))
            .into_any_element()
    }

    pub(super) fn render_formatting_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let settings = &self.env.settings;
        self.section(
            "Indentation and formatting",
            "For SQL tabs and notebooks. Format SQL lays out the selection or the whole tab.",
        )
        .child(self.setting_row(
            "Indent width",
            "Columns per level.",
            self.stepper(
                "indent-width",
                settings.indent_width.to_string(),
                settings.indent_width as f32,
                (INDENT_WIDTHS.0 as f32, INDENT_WIDTHS.1 as f32),
                1.,
                cx,
                |s, v| s.indent_width = v as u32,
            ),
        ))
        .child(self.setting_row(
            "Indent with",
            "What Tab and the formatter write.",
            self.choice(
                "indent-kind",
                &[(false, "Spaces"), (true, "Tabs")],
                settings.indent_tabs,
                cx,
                |this, tabs, window, cx| {
                    this.change_appearance(window, cx, |s| s.indent_tabs = tabs)
                },
            ),
        ))
        .child(self.divider())
        .child(self.setting_row(
            "Word wrap",
            "Wrap long lines instead of scrolling sideways.",
            self.toggle(
                "word-wrap-btn",
                "Word wrap",
                settings.word_wrap,
                cx,
                |this, on, window, cx| this.change_appearance(window, cx, |s| s.word_wrap = on),
            ),
        ))
        .child(self.setting_row(
            "Format on save",
            "Format SQL when a query or notebook is saved. Only white space and keyword case change.",
            self.toggle(
                "format-on-save-btn",
                "Format on save",
                settings.format_on_save,
                cx,
                |this, on, window, cx| {
                    this.change_appearance(window, cx, |s| s.format_on_save = on)
                },
            ),
        ))
        .child(self.setting_row(
            "Prompt for query parameters",
            "Ask for values of :name and $1 placeholders before running or explaining SQL.",
            self.toggle(
                "ask-parameters-btn",
                "Ask for parameters",
                settings.ask_parameters,
                cx,
                |this, on, window, cx| {
                    this.change_appearance(window, cx, |s| s.ask_parameters = on);
                    let sql = this.editor.read(cx).value().to_string();
                    this.check_syntax(&sql, cx);
                },
            ),
        ))
        .child(self.setting_row(
            "Default row limit",
            "Rows kept for editor and notebook results when the connection has no Max rows. 0 shows every row.",
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div().w(zpx(100.)).child(
                        Input::new(&self.settings_form.default_row_limit)
                            .aria_label("Default row limit in rows")
                            .small(),
                    ),
                )
                .when(
                    self.form_value(&self.settings_form.default_row_limit, cx)
                        != settings.default_row_limit.to_string(),
                    |el| {
                        el.child(
                            self.button("default-row-limit-apply", "Apply", Btn::Primary)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.apply_default_row_limit(window, cx)
                                })),
                        )
                    },
                ),
        ))
        .child(self.reset_button("reset-editor", cx, Self::reset_editor_settings))
        .into_any_element()
    }
}
