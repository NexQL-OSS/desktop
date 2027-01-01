//! The cell value panel beside the results grid. It shows the selected cell
//! whole: JSON and XML indented, `bytea` as a hex dump or a picture, other
//! values as wrapped text. Non-binary values can be edited there; a save goes
//! through the same staging as the grid, so it is committed with the rest.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, Image, ImageFormat,
    InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, div, img,
    prelude::FluentBuilder as _, relative,
};
use nexql_policy::AccessMode;

use super::NexqlDesktopApp;
use super::ui::{Btn, TextScale as _};
use crate::cell_value::{self, CellView, ImageKind, Shown, TEXT_CAP, ValueKind};
use crate::grid::RowRef;
use crate::kit::zpx;

/// What identifies the value on show: a change to any part reloads it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    results_gen: u64,
    row: RowRef,
    col: usize,
    /// Hash of the staged value of the cell, if any.
    staged: u64,
}

struct Loaded {
    key: Key,
    view: Rc<CellView>,
    column: String,
    pg_type: String,
    row_label: String,
    /// A new row's cell left to the server.
    server_default: bool,
    image: Option<Arc<Image>>,
}

#[derive(Default)]
pub(crate) struct ValuePanel {
    pub open: bool,
    pub editing: bool,
    /// Why the last save was refused.
    pub error: Option<String>,
    /// A double-click asked to edit; applied once the cell is loaded.
    edit_requested: bool,
    editor: Option<Entity<EditorState>>,
    loaded: Option<Loaded>,
}

impl NexqlDesktopApp {
    pub(super) fn toggle_value_panel(&mut self, cx: &mut Context<Self>) {
        let panel = &mut self.ws.pane.value_panel;
        panel.open = !panel.open;
        panel.editing = false;
        panel.error = None;
        panel.edit_requested = false;
        panel.loaded = None;
        cx.notify();
    }

    /// Opens the panel on a cell, from its right-click menu.
    pub(super) fn show_value_panel(&mut self, cx: &mut Context<Self>) {
        self.ws.pane.value_panel.open = true;
        self.ws.pane.value_panel.editing = false;
        self.ws.pane.value_panel.error = None;
        self.ws.pane.value_panel.edit_requested = false;
        self.ws.pane.value_panel.loaded = None;
        cx.notify();
    }

    /// Forgets the loaded cell and any edit in progress, so the next draw
    /// loads the selected cell fresh.
    pub(super) fn reset_value_panel(&mut self) {
        let panel = &mut self.ws.pane.value_panel;
        panel.editing = false;
        panel.error = None;
        panel.edit_requested = false;
        panel.loaded = None;
    }

    /// Opens the panel on the selected cell and enters edit mode once it is
    /// loaded, unless editing is blocked.
    pub(super) fn open_value_panel_for_edit(&mut self, allowed: bool) {
        self.reset_value_panel();
        let panel = &mut self.ws.pane.value_panel;
        panel.open = true;
        if allowed {
            panel.editing = true;
            panel.edit_requested = true;
        }
    }

    /// Leaves edit mode, without closing the panel.
    pub(super) fn stop_value_edit(&mut self) {
        self.ws.pane.value_panel.editing = false;
        self.ws.pane.value_panel.edit_requested = false;
    }

    fn value_key(&self, cx: &Context<Self>) -> Option<Key> {
        let (row, col) = self.ws.pane.selected_cell?;
        let row = self.ws.pane.table.read(cx).delegate().row_ref(row)?;
        let staged = match row {
            RowRef::Result(source) => self.ws.pane.staging.staged_value(source, col).cloned(),
            RowRef::New(index) => self
                .ws
                .pane
                .staging
                .new_rows()
                .get(index)
                .and_then(|r| r.get(&col).cloned()),
        };
        let mut hasher = DefaultHasher::new();
        staged.hash(&mut hasher);
        Some(Key {
            results_gen: self.ws.pane.results_gen,
            row,
            col,
            staged: hasher.finish(),
        })
    }

    /// Loads the selected cell into the panel when it changed. Called while
    /// the window draws, as the editor needs the window to take new text.
    pub(super) fn prepare_value_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ws.pane.value_panel.open {
            return;
        }
        let key = self.value_key(cx);
        let current = self.ws.pane.value_panel.loaded.as_ref().map(|l| &l.key);
        if key.as_ref() == current {
            return;
        }
        let edit_requested = self.ws.pane.value_panel.edit_requested;
        let panel = &mut self.ws.pane.value_panel;
        if !edit_requested {
            panel.editing = false;
            panel.error = None;
        }
        let Some(key) = key else {
            panel.loaded = None;
            panel.edit_requested = false;
            return;
        };
        let Some((row, col)) = self.ws.pane.selected_cell else {
            return;
        };
        let (column, pg_type) = self
            .ws
            .pane
            .table
            .read(cx)
            .delegate()
            .schema()
            .get(col)
            .map(|c| (c.name.clone(), c.pg_type.clone()))
            .unwrap_or_default();
        let raw = self.ws.cell_value(row, col, cx);
        let server_default = matches!(key.row, RowRef::New(_)) && raw.is_none();
        let raw = raw.flatten();
        let view = Rc::new(cell_value::view(&pg_type, raw.as_deref()));
        let image = match &view.shown {
            Shown::Binary {
                image: Some(info),
                bytes,
                ..
            } => {
                let format = match info.kind {
                    ImageKind::Png => ImageFormat::Png,
                    ImageKind::Jpeg => ImageFormat::Jpeg,
                    ImageKind::Gif => ImageFormat::Gif,
                    ImageKind::Webp => ImageFormat::Webp,
                };
                Some(Arc::new(Image::from_bytes(format, bytes.clone())))
            }
            _ => None,
        };
        let editor_text = match (&view.shown, view.kind) {
            (Shown::Text { text, .. }, kind) if kind != ValueKind::Bytea => Some(text.clone()),
            (Shown::Null, kind) if kind != ValueKind::Bytea => Some(String::new()),
            _ => None,
        };
        if let Some(text) = editor_text {
            let editor = self
                .ws
                .pane
                .value_panel
                .editor
                .get_or_insert_with(|| {
                    cx.new(|cx| {
                        EditorState::new(window, cx)
                            .line_number(false)
                            .soft_wrap(true)
                    })
                })
                .clone();
            editor.update(cx, |e, cx| e.set_value(text, window, cx));
        }
        let row_label = match key.row {
            RowRef::Result(source) => format!("row {}", source + 1),
            RowRef::New(index) => format!("new row {}", index + 1),
        };
        self.ws.pane.value_panel.loaded = Some(Loaded {
            key,
            view,
            column,
            pg_type,
            row_label,
            server_default,
            image,
        });
        if self.ws.pane.value_panel.edit_requested {
            self.ws.pane.value_panel.edit_requested = false;
            if self.value_edit_blocked().is_none() {
                self.ws.pane.value_panel.editing = true;
                if let Some(editor) = self.ws.pane.value_panel.editor.clone() {
                    editor.update(cx, |e, cx| e.focus(window, cx));
                }
            } else {
                self.ws.pane.value_panel.editing = false;
            }
        }
        cx.notify();
    }

    /// Why the shown cell cannot be staged (set to NULL or a default), if it
    /// cannot. Binary and oversized values can still be set to NULL.
    fn value_stage_blocked_for(&self, row: RowRef, col: usize) -> Option<String> {
        if self.ws.access_mode == AccessMode::Read {
            return Some("READ mode: switch the connection to WRITE to edit.".into());
        }
        let Some(target) = &self.ws.pane.edit_target else {
            return Some(self.ws.pane.edit_blocked.clone());
        };
        if !target.columns.contains_key(&col) || target.locked.contains(&col) {
            return Some("This column cannot be edited.".into());
        }
        if matches!(row, RowRef::Result(_))
            && let Some(why) = &target.rows_blocked
        {
            return Some(format!("Only new rows can be added: {why}."));
        }
        None
    }

    fn value_stage_blocked(&self) -> Option<String> {
        let loaded = self.ws.pane.value_panel.loaded.as_ref()?;
        self.value_stage_blocked_for(loaded.key.row, loaded.key.col)
    }

    /// Why the shown cell cannot be edited as text in the panel, if it cannot.
    fn value_edit_blocked_for(&self, row: RowRef, col: usize, view: &CellView) -> Option<String> {
        if let Some(why) = self.value_stage_blocked_for(row, col) {
            return Some(why);
        }
        if view.kind == ValueKind::Bytea {
            return Some("Binary values cannot be edited as text.".into());
        }
        if let Shown::Text {
            truncated: true, ..
        } = view.shown
        {
            return Some("The value is too large to edit here.".into());
        }
        None
    }

    fn value_edit_blocked(&self) -> Option<String> {
        let loaded = self.ws.pane.value_panel.loaded.as_ref()?;
        self.value_edit_blocked_for(loaded.key.row, loaded.key.col, &loaded.view)
    }

    pub(super) fn value_edit_blocked_for_cell(
        &self,
        row: usize,
        col: usize,
        raw: Option<&str>,
        cx: &App,
    ) -> Option<String> {
        let delegate = self.ws.pane.table.read(cx).delegate();
        let Some(row_ref) = delegate.row_ref(row) else {
            return Some("This cell cannot be edited.".into());
        };
        let pg_type = delegate
            .schema()
            .get(col)
            .map(|c| c.pg_type.as_str())
            .unwrap_or_default();
        let view = cell_value::view(pg_type, raw);
        self.value_edit_blocked_for(row_ref, col, &view)
    }

    /// `F2`: edits the selected cell, or the first one, as a double click
    /// does.
    pub(super) fn edit_cell_with_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let table = self.ws.pane.table.read(cx).delegate();
        if table.active().is_none() {
            self.warn("There is no result to edit.", cx);
            return;
        }
        let (row, col) = match self.ws.pane.selected_cell {
            Some(cell) => cell,
            None => (0, table.layout().source(0).unwrap_or(0)),
        };
        self.select_cell(row, col, true, window, cx);
    }

    /// Run, while a value is being typed, keeps the value. False when none is.
    pub(super) fn save_edited_value(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let typing = self.ws.pane.value_panel.editing
            && self
                .ws
                .pane
                .value_panel
                .editor
                .as_ref()
                .is_some_and(|e| e.focus_handle(cx).is_focused(window));
        if typing {
            self.save_value_panel(window, cx);
            // The panel's editor goes, so back to the cell.
            self.ws.pane.table.focus_handle(cx).focus(window, cx);
        }
        typing
    }

    /// Checks the edited value and stages it for the selected cell.
    fn save_value_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(why) = self.value_edit_blocked() {
            self.ws.pane.value_panel.error = Some(why);
            cx.notify();
            return;
        }
        let Some(editor) = self.ws.pane.value_panel.editor.clone() else {
            return;
        };
        let text = editor.read(cx).value().to_string();
        let is_json = self
            .ws
            .pane
            .value_panel
            .loaded
            .as_ref()
            .is_some_and(|l| l.view.kind == ValueKind::Json);
        if is_json && let Err(why) = cell_value::validate_json(&text) {
            self.ws.pane.value_panel.error = Some(why);
            cx.notify();
            return;
        }
        // The panel follows the selection, so the selected cell is the one
        // on show; staging reads the grid's value box.
        self.cell_edit_input
            .update(cx, |input, cx| input.set_value(text, window, cx));
        self.stage_selected_cell(false, cx);
        self.reset_value_panel();
        cx.notify();
    }

    fn stage_value_panel_null(&mut self, cx: &mut Context<Self>) {
        if let Some(why) = self.value_stage_blocked() {
            self.ws.pane.value_panel.error = Some(why);
            cx.notify();
            return;
        }
        self.stage_selected_cell(true, cx);
        self.reset_value_panel();
        cx.notify();
    }

    fn stage_value_panel_default(&mut self, cx: &mut Context<Self>) {
        if let Some(why) = self.value_stage_blocked() {
            self.ws.pane.value_panel.error = Some(why);
            cx.notify();
            return;
        }
        self.use_default_for_selected_cell(cx);
        self.reset_value_panel();
        cx.notify();
    }

    fn copy_panel_value(&mut self, cx: &mut Context<Self>) {
        let Some((row, col)) = self.ws.pane.selected_cell else {
            return;
        };
        let value = self.ws.cell_value(row, col, cx).flatten();
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
            value.unwrap_or_default(),
        ));
        self.log("Copied the value");
    }

    pub(super) fn render_value_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let mono = cx.theme().mono_font_family.clone();
        let panel = &self.ws.pane.value_panel;
        let shell = v_flex()
            .w(zpx(380.))
            .h_full()
            .flex_shrink_0()
            .border_l_1()
            .border_color(self.c(p.border))
            .bg(self.c(p.bg0));
        let Some(loaded) = &panel.loaded else {
            return shell
                .child(self.value_panel_header(None, cx))
                .child(self.empty_state(
                    LucideIcon::PanelRight,
                    "No cell selected",
                    "Click a cell to see its whole value.",
                ))
                .into_any_element();
        };
        let blocked = self.value_edit_blocked();
        let editing = panel.editing;
        let mut body = v_flex().flex_1().min_h_0().gap_1().p_1();
        if let Some(note) = &loaded.view.note {
            body = body.child(div().text_small().text_color(muted).child(note.clone()));
        }
        body = match &loaded.view.shown {
            Shown::Null if editing => match &panel.editor {
                Some(editor) => body.child(
                    div().flex_1().min_h_0().child(
                        Editor::new(editor)
                            .aria_label(format!("Value of {}", loaded.column))
                            .h(relative(1.0))
                            .bordered(true)
                            .readonly(false),
                    ),
                ),
                None => body.child(div().italic().text_color(muted).child("NULL")),
            },
            Shown::Null => body.child(div().italic().text_color(muted).child(
                if loaded.server_default {
                    "Left to the server's default"
                } else {
                    "NULL"
                },
            )),
            Shown::Text { truncated, .. } => {
                let body = body.when(*truncated, |el| {
                    el.child(div().text_small().text_color(self.c(p.warn)).child(format!(
                        "Truncated: showing the first {} MiB. Copy value takes all of it.",
                        TEXT_CAP / (1024 * 1024)
                    )))
                });
                match &panel.editor {
                    Some(editor) => body.child(
                        div().flex_1().min_h_0().child(
                            Editor::new(editor)
                                .aria_label(format!("Value of {}", loaded.column))
                                .h(relative(1.0))
                                .bordered(editing)
                                .readonly(!editing),
                        ),
                    ),
                    None => body,
                }
            }
            Shown::Binary {
                total,
                dump,
                dumped,
                image,
                ..
            } => {
                let mut body = body.child(
                    div()
                        .text_small()
                        .text_color(muted)
                        .child(format!("{total} bytes")),
                );
                if let Some(info) = image {
                    let size = info
                        .size
                        .map(|(w, h)| format!(" · {w} × {h}"))
                        .unwrap_or_default();
                    body = body.child(
                        div()
                            .text_small()
                            .child(format!("{} image{size}", info.kind.label())),
                    );
                    if let Some(image) = &loaded.image {
                        body = body.child(
                            div().w_full().h(zpx(220.)).flex_shrink_0().child(
                                img(image.clone())
                                    .size_full()
                                    .object_fit(ObjectFit::Contain),
                            ),
                        );
                    }
                }
                if dumped < total {
                    body = body.child(
                        div()
                            .text_small()
                            .text_color(muted)
                            .child(format!("Hex dump of the first {} KiB.", dumped / 1024)),
                    );
                }
                let lines = dump.lines().map(|l| div().child(l.to_string()));
                body.child(
                    div()
                        .id("value-hex-dump")
                        .flex_1()
                        .min_h_0()
                        .overflow_scroll()
                        .font_family(mono)
                        .text_small()
                        .whitespace_nowrap()
                        .children(lines),
                )
            }
        };
        let stage_blocked = self.value_stage_blocked();
        let can_stage_here =
            self.ws.pane.edit_target.is_some() && self.ws.access_mode != AccessMode::Read;
        let on_new_row = matches!(loaded.key.row, RowRef::New(_));
        let tooltip_for = |tip: Option<String>, el: gpui_kit::Stateful<gpui_kit::Div>| {
            el.when_some(tip, |el, tip| {
                el.opacity(0.5).tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
            })
        };
        let footer = h_flex()
            .gap_1()
            .p_1()
            .flex_shrink_0()
            .flex_wrap()
            .items_center()
            .border_t_1()
            .border_color(self.c(p.border))
            .child(
                self.icon_label_button(
                    "value-copy-btn",
                    LucideIcon::Copy,
                    "Copy value",
                    Btn::Normal,
                )
                .on_click(cx.listener(|this, _, _, cx| this.copy_panel_value(cx))),
            )
            .when(loaded.view.kind != ValueKind::Bytea && !editing, |el| {
                el.child(
                    tooltip_for(
                        blocked.clone(),
                        self.icon_label_button(
                            "value-edit-btn",
                            LucideIcon::Pencil,
                            "Edit",
                            Btn::Normal,
                        )
                        .debug_selector(|| "value-edit-btn".into()),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        match this.value_edit_blocked() {
                            Some(why) => this.ws.pane.value_panel.error = Some(why),
                            None => {
                                this.ws.pane.value_panel.editing = true;
                                this.ws.pane.value_panel.error = None;
                                if let Some(editor) = this.ws.pane.value_panel.editor.clone() {
                                    editor.update(cx, |e, cx| e.focus(window, cx));
                                }
                            }
                        }
                        cx.notify();
                    })),
                )
            })
            .when(editing, |el| {
                el.child(
                    self.icon_label_button("value-save-btn", LucideIcon::Save, "Save", Btn::Active)
                        .debug_selector(|| "value-save-btn".into())
                        .on_click(
                            cx.listener(|this, _, window, cx| this.save_value_panel(window, cx)),
                        ),
                )
                .child(
                    self.icon_label_button(
                        "value-cancel-btn",
                        LucideIcon::X,
                        "Cancel",
                        Btn::Normal,
                    )
                    .debug_selector(|| "value-cancel-btn".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reset_value_panel();
                        cx.notify();
                    })),
                )
            })
            .when(can_stage_here, |el| {
                el.child(
                    tooltip_for(
                        stage_blocked.clone(),
                        self.icon_label_button(
                            "stage-null-btn",
                            LucideIcon::CircleSlash,
                            "NULL",
                            Btn::Normal,
                        )
                        .debug_selector(|| "stage-null-btn".into()),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.stage_value_panel_null(cx))),
                )
                .when(on_new_row, |el| {
                    el.child(
                        tooltip_for(
                            stage_blocked.clone(),
                            self.icon_label_button(
                                "stage-default-btn",
                                LucideIcon::Eraser,
                                "Default",
                                Btn::Normal,
                            )
                            .debug_selector(|| "stage-default-btn".into()),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.stage_value_panel_default(cx))),
                    )
                })
            });
        shell
            .child(self.value_panel_header(Some(loaded), cx))
            .child(body)
            .when_some(panel.error.clone(), |el, why| {
                el.child(
                    div()
                        .px_1()
                        .text_small()
                        .text_color(self.c(p.err))
                        .child(why),
                )
            })
            .child(footer)
            .into_any_element()
    }

    fn value_panel_header(&self, loaded: Option<&Loaded>, cx: &mut Context<Self>) -> AnyElement {
        let p = &self.palette;
        let title = match loaded {
            Some(l) => format!(
                "{} · {} · {} ({})",
                l.row_label,
                l.column,
                l.view.kind.label(),
                l.pg_type
            ),
            None => "Cell value".to_string(),
        };
        h_flex()
            .flex_shrink_0()
            .px_1()
            .py_0p5()
            .gap_1()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(self.c(p.border))
            .bg(self.c(p.bg1))
            .child(div().text_small().truncate().min_w_0().child(title))
            .child(
                self.icon_button(
                    "close-value-panel-btn",
                    LucideIcon::X,
                    self.tip("Close the value panel", "toggle_value_panel"),
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_value_panel(cx))),
            )
            .into_any_element()
    }
}
