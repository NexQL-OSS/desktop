//! The `.pgsql` notebook panel: cells stacked like VS Code's notebooks, each
//! with its own run button, status and output, or the whole notebook as one
//! SQL text. Both views edit the same cells.
//!
//! Like VS Code, a cell is either being edited (its editor has the keys) or
//! selected in command mode (Esc), where single keys add, delete, move and
//! convert cells.

use std::collections::VecDeque;
use std::path::Path;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::input::EditorState;
use gpui_kit::component::{ActiveTheme as _, h_flex, input::Editor, text::TextView, v_flex};
use gpui_kit::{
    AnyElement, ClickEvent, Context, Entity, Focusable as _, FontWeight, InteractiveElement as _,
    IntoElement, KeyDownEvent, Keystroke, ParentElement as _, PathPromptOptions, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
    relative,
};
use nexql_hub::PgsqlCell;
use uuid::Uuid;

use super::query::Origin;
use super::ui::Btn;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, ResultTab};
use crate::notebook::{CellOutput, CellRunStatus, NotebookDocument};

const SHORTCUTS: &str = "Command mode (Esc):\n\
↑ ↓ or J K  select a cell\n\
Enter  edit it\n\
A / B  add a cell above / below\n\
D D  delete it\n\
M / Y  make it a note / SQL\n\
Alt+↑ / Alt+↓  move it\n\
\n\
In a cell or in command mode:\n\
Ctrl+Enter  run the cell\n\
Shift+Enter  run it and go to the next one\n\
Alt+Enter  run it and add a cell below\n\
Ctrl+S  save the notebook";

/// The most lines a cell's editor shows before it scrolls.
const EDITOR_MAX_ROWS: usize = 40;

/// The widest a value in a cell's output is drawn.
const OUTPUT_CHARS: usize = 60;

#[derive(Default)]
pub(super) struct NotebookUi {
    /// The plain-SQL view instead of cells.
    pub text_view: bool,
    /// The active cell shows its editor and has the keys.
    pub editing: bool,
    /// `D` was pressed once in command mode; a second `D` deletes.
    pub pending_delete: bool,
    /// The cell whose rows the results panel holds.
    pub last_run: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CellKey {
    Up,
    Down,
    Edit,
    Leave,
    InsertAbove,
    InsertBelow,
    Delete,
    ToNote,
    ToSql,
    MoveUp,
    MoveDown,
    RunNext,
    RunInsert,
}

impl CellKey {
    /// Keys in command mode, when the cell list has the focus.
    pub(super) fn command(key: &str, ctrl: bool, shift: bool, alt: bool) -> Option<Self> {
        if ctrl {
            return None;
        }
        Some(match (key, shift, alt) {
            ("up", false, true) => Self::MoveUp,
            ("down", false, true) => Self::MoveDown,
            ("up" | "k", false, false) => Self::Up,
            ("down" | "j", false, false) => Self::Down,
            ("enter", false, false) => Self::Edit,
            ("enter", true, false) => Self::RunNext,
            ("enter", false, true) => Self::RunInsert,
            ("escape", false, false) => Self::Leave,
            ("a", false, false) => Self::InsertAbove,
            ("b", false, false) => Self::InsertBelow,
            ("d", false, false) => Self::Delete,
            ("m", false, false) => Self::ToNote,
            ("y", false, false) => Self::ToSql,
            _ => return None,
        })
    }

    /// Keys taken from a cell's editor before it sees them.
    pub(super) fn editing(key: &str, ctrl: bool, shift: bool, alt: bool) -> Option<Self> {
        if ctrl {
            return None;
        }
        match (key, shift, alt) {
            ("escape", false, false) => Some(Self::Leave),
            ("enter", true, false) => Some(Self::RunNext),
            ("enter", false, true) => Some(Self::RunInsert),
            _ => None,
        }
    }
}

/// `value` on one line and cut to `OUTPUT_CHARS`.
fn output_value(value: &str) -> String {
    let flat: String = value
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .collect();
    if flat.chars().count() > OUTPUT_CHARS {
        let cut: String = flat.chars().take(OUTPUT_CHARS - 1).collect();
        format!("{cut}…")
    } else {
        flat
    }
}

impl NexqlDesktopApp {
    /// Makes cell `index` the active one and loads it into its editor.
    pub(super) fn select_notebook_cell(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cell) = self.notebook.cells.get(index) else {
            return;
        };
        let value = cell.cell.value.clone();
        self.notebook.active_cell = index;
        self.notebook_ui.pending_delete = false;
        self.cell_editor().update(cx, |editor, cx| {
            editor.set_value(value, window, cx);
        });
        self.notebook_scroll.scroll_to_item(index);
        cx.notify();
    }

    /// The editor for the active cell's kind.
    fn cell_editor(&self) -> Entity<EditorState> {
        if self.notebook.active_cell().is_some_and(|c| c.is_markdown()) {
            self.notebook_md_editor.clone()
        } else {
            self.notebook_editor.clone()
        }
    }

    /// Edit mode: the active cell's editor takes the keys.
    pub(super) fn edit_notebook_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.notebook.cells.is_empty() {
            return;
        }
        self.notebook_ui.editing = true;
        self.notebook_ui.pending_delete = false;
        self.cell_editor()
            .update(cx, |editor, cx| editor.focus(window, cx));
        cx.notify();
    }

    /// Command mode: single keys act on the selected cell.
    pub(super) fn leave_notebook_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.notebook_ui.editing = false;
        self.notebook_focus.focus(window, cx);
        cx.notify();
    }

    /// Adds an empty cell at `at` and starts editing it.
    pub(super) fn insert_notebook_cell(
        &mut self,
        at: usize,
        markdown: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cell = if markdown {
            PgsqlCell::markdown("")
        } else {
            PgsqlCell::sql("")
        };
        let at = self.notebook.insert_cell(at, cell);
        self.workspace_dirty = true;
        self.select_notebook_cell(at, window, cx);
        self.edit_notebook_cell(window, cx);
    }

    pub(super) fn run_notebook_cell(&mut self, index: usize, cx: &mut Context<Self>) {
        self.notebook_queue.clear();
        self.start_notebook_cell(index, cx);
    }

    fn start_notebook_cell(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let Some((id, sql)) = self
            .notebook
            .cells
            .get(index)
            .filter(|c| c.is_sql() && !c.cell.value.trim().is_empty())
            .map(|c| (c.id, c.cell.value.clone()))
        else {
            return false;
        };
        if !self.run(sql, self.access_mode, Origin::Notebook(id), cx) {
            return false;
        }
        self.notebook.runs += 1;
        let runs = self.notebook.runs;
        let cell = &mut self.notebook.cells[index];
        cell.status = CellRunStatus::Running;
        cell.exec = Some(runs);
        self.notebook_ui.last_run = Some(id);
        self.show_result_tab(ResultTab::Results);
        true
    }

    pub(super) fn run_all_notebook_cells(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            self.warn("A query is already running.", cx);
            return;
        }
        self.sync_notebook_text(cx);
        for cell in &mut self.notebook.cells {
            cell.status = CellRunStatus::Idle;
        }
        self.notebook_queue = self
            .notebook
            .sql_cells_in_order()
            .into_iter()
            .map(|(index, _)| self.notebook.cells[index].id)
            .collect::<VecDeque<_>>();
        self.run_next_notebook_cell(cx);
    }

    /// Cells run one at a time; a failure empties the queue. A cell deleted
    /// while it waited is skipped.
    pub(super) fn run_next_notebook_cell(&mut self, cx: &mut Context<Self>) {
        while let Some(id) = self.notebook_queue.pop_front() {
            let Some(index) = self.notebook.index_of(id) else {
                continue;
            };
            if !self.start_notebook_cell(index, cx) {
                self.notebook_queue.clear();
            }
            return;
        }
    }

    /// Ctrl+Enter in the notebook: the cell under the cursor in the plain
    /// view, else the active cell. On a note it only leaves the editor.
    pub(super) fn run_notebook_from_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.notebook_ui.text_view {
            self.sync_notebook_text(cx);
            let (text, cursor) = {
                let editor = self.notebook_text_editor.read(cx);
                (editor.value().to_string(), editor.cursor())
            };
            if let Some(index) = crate::notebook_text::cell_at(&text, cursor) {
                self.notebook.active_cell = index;
                self.run_notebook_cell(index, cx);
            }
            return;
        }
        if self.notebook.active_cell().is_some_and(|c| c.is_markdown()) {
            if self.notebook_ui.editing {
                self.leave_notebook_cell(window, cx);
            }
            return;
        }
        self.run_notebook_cell(self.notebook.active_cell, cx);
    }

    /// Acts on one cell key. Returns whether it was used.
    pub(super) fn notebook_cell_key(
        &mut self,
        key: CellKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let len = self.notebook.cells.len();
        if len == 0 {
            return false;
        }
        let at = self.notebook.active_cell.min(len - 1);
        if key != CellKey::Delete {
            self.notebook_ui.pending_delete = false;
        }
        match key {
            CellKey::Up => {
                if at > 0 {
                    self.select_notebook_cell(at - 1, window, cx);
                }
            }
            CellKey::Down => {
                if at + 1 < len {
                    self.select_notebook_cell(at + 1, window, cx);
                }
            }
            CellKey::Edit => self.edit_notebook_cell(window, cx),
            CellKey::Leave => {
                if !self.notebook_ui.editing {
                    return false;
                }
                self.leave_notebook_cell(window, cx);
            }
            CellKey::InsertAbove => self.insert_notebook_cell(at, false, window, cx),
            CellKey::InsertBelow => self.insert_notebook_cell(at + 1, false, window, cx),
            CellKey::Delete => {
                if !self.notebook_ui.pending_delete {
                    self.notebook_ui.pending_delete = true;
                    cx.notify();
                    return true;
                }
                self.notebook_ui.pending_delete = false;
                if len > 1 {
                    self.notebook.delete_cell(at);
                } else {
                    // The last cell empties instead of going.
                    self.notebook.update_cell_value(0, String::new());
                }
                self.workspace_dirty = true;
                let active = self.notebook.active_cell;
                self.select_notebook_cell(active, window, cx);
            }
            CellKey::ToNote | CellKey::ToSql => {
                self.notebook.set_kind(at, key == CellKey::ToNote);
                self.workspace_dirty = true;
                self.select_notebook_cell(at, window, cx);
            }
            CellKey::MoveUp | CellKey::MoveDown => {
                if key == CellKey::MoveUp {
                    self.notebook.move_cell_up(at);
                } else {
                    self.notebook.move_cell_down(at);
                }
                self.workspace_dirty = true;
                let active = self.notebook.active_cell;
                self.select_notebook_cell(active, window, cx);
            }
            CellKey::RunNext => {
                let editing = self.notebook_ui.editing;
                if self.notebook.cells[at].is_sql() {
                    self.run_notebook_cell(at, cx);
                }
                if at + 1 >= len {
                    self.insert_notebook_cell(len, false, window, cx);
                } else {
                    self.select_notebook_cell(at + 1, window, cx);
                    if editing {
                        self.edit_notebook_cell(window, cx);
                    }
                }
            }
            CellKey::RunInsert => {
                if self.notebook.cells[at].is_sql() {
                    self.run_notebook_cell(at, cx);
                }
                self.insert_notebook_cell(at + 1, false, window, cx);
            }
        }
        cx.notify();
        true
    }

    /// Cell keys typed inside a cell's editor (Esc, Shift+Enter,
    /// Alt+Enter). Runs before the editor and Vim see the key.
    pub(super) fn notebook_edit_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active_rail != RailSection::Notebooks
            || self.notebook_ui.text_view
            || self.palette_open
        {
            return false;
        }
        let sql_focused = self
            .notebook_editor
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let md_focused = self
            .notebook_md_editor
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        if !sql_focused && !md_focused {
            return false;
        }
        let m = &keystroke.modifiers;
        let Some(key) = CellKey::editing(&keystroke.key, m.control || m.platform, m.shift, m.alt)
        else {
            return false;
        };
        // In Vim, Esc first goes back to Normal mode.
        if key == CellKey::Leave
            && sql_focused
            && self.vim_enabled()
            && !self.vim.notebook.is_idle()
        {
            return false;
        }
        self.notebook_cell_key(key, window, cx)
    }

    /// Takes the plain-SQL view's text into the cells, when it is shown.
    fn sync_notebook_text(&mut self, cx: &mut Context<Self>) {
        if !self.notebook_ui.text_view {
            return;
        }
        let text = self.notebook_text_editor.read(cx).value().to_string();
        if text != self.notebook.to_text() {
            self.notebook.apply_text(&text);
            self.workspace_dirty = true;
        }
    }

    /// Switches between cells and the plain-SQL view.
    pub(super) fn toggle_notebook_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.notebook_ui.text_view {
            self.sync_notebook_text(cx);
            self.notebook_ui.text_view = false;
            let active = self
                .notebook
                .active_cell
                .min(self.notebook.cells.len().saturating_sub(1));
            self.select_notebook_cell(active, window, cx);
            self.leave_notebook_cell(window, cx);
        } else {
            let text = self.notebook.to_text();
            self.notebook_ui.text_view = true;
            self.notebook_ui.editing = false;
            self.notebook_text_editor.update(cx, |editor, cx| {
                editor.set_value(text, window, cx);
                editor.focus(window, cx);
            });
        }
        cx.notify();
    }

    /// Forgets every cell's output and run number.
    fn clear_notebook_outputs(&mut self, cx: &mut Context<Self>) {
        for cell in &mut self.notebook.cells {
            if cell.status != CellRunStatus::Running {
                cell.status = CellRunStatus::Idle;
            }
            cell.output = None;
            cell.exec = None;
        }
        self.notebook.runs = 0;
        cx.notify();
    }

    fn replace_notebook(
        &mut self,
        notebook: NotebookDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // An unsaved notebook would otherwise be lost.
        let current = self.notebook.to_pgsql_string_sanitized().ok();
        let untouched = NotebookDocument::new_scratch()
            .to_pgsql_string_sanitized()
            .ok();
        if self.notebook.path.is_none() && current != untouched {
            let stamp = chrono::Utc::now().format("%Y%m%d_%H%M%S%3f");
            let path = self
                .env
                .data_dir
                .join("notebooks")
                .join(format!("unsaved_{stamp}.pgsql"));
            self.write_notebook(&path);
        }
        self.notebook_queue.clear();
        self.notebook = notebook;
        self.notebook_ui.editing = false;
        self.notebook_ui.last_run = None;
        self.workspace_dirty = true;
        self.select_notebook_cell(self.notebook.active_cell, window, cx);
        if self.notebook_ui.text_view {
            let text = self.notebook.to_text();
            self.notebook_text_editor.update(cx, |editor, cx| {
                editor.set_value(text, window, cx);
            });
        }
    }

    pub(super) fn open_notebook_file(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match NotebookDocument::open(path) {
            Ok(notebook) => {
                self.replace_notebook(notebook, window, cx);
                self.log(format!("Opened {}", path.display()));
            }
            Err(why) => self.warn(format!("Could not open the notebook: {why}"), cx),
        }
    }

    pub(super) fn pick_notebook(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = picked.await;
            let _ = this.update_in(cx, |app, window, cx| match picked {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.first() {
                        app.open_notebook_file(path, window, cx);
                    }
                }
                Ok(Err(err)) => app.warn(format!("The file picker failed: {err}"), cx),
                _ => {}
            });
        })
        .detach();
    }

    /// Writes the notebook without outputs. Returns whether it worked.
    fn write_notebook(&mut self, path: &Path) -> bool {
        let written = self.notebook.to_pgsql_string_sanitized().and_then(|json| {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(path, json).map_err(|e| e.to_string())
        });
        match written {
            Ok(()) => {
                self.log(format!("Saved notebook to {}", path.display()));
                true
            }
            Err(why) => {
                self.log(format!("Could not save the notebook: {why}"));
                false
            }
        }
    }

    pub(super) fn save_notebook(&mut self, cx: &mut Context<Self>) {
        self.sync_notebook_text(cx);
        if let Some(path) = self.notebook.path.clone() {
            self.write_notebook(&path);
            cx.notify();
            return;
        }
        let dir = self.env.data_dir.join("notebooks");
        let _ = std::fs::create_dir_all(&dir);
        let picked = cx.prompt_for_new_path(&dir, Some("notebook.pgsql"));
        cx.spawn(async move |this, cx| {
            let picked = picked.await;
            let _ = this.update(cx, |app, cx| {
                match picked {
                    Ok(Ok(Some(path))) => {
                        if app.write_notebook(&path) {
                            app.notebook.title = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "notebook.pgsql".into());
                            app.notebook.path = Some(path);
                            app.workspace_dirty = true;
                        }
                    }
                    Ok(Err(err)) => app.log(format!("The file picker failed: {err}")),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_notebook_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let bg0 = self.c(p.bg0);
        let bg1 = self.c(p.bg1);
        let border = self.c(p.border);
        let accent = self.c(p.accent);
        let ok = self.c(p.ok);
        let err = self.c(p.err);
        let muted = self.c(p.fg_muted);
        let text_view = self.notebook_ui.text_view;
        let busy = self.running.is_some();

        let ran = self
            .notebook
            .cells
            .iter()
            .filter(|c| matches!(c.status, CellRunStatus::Ok { .. }))
            .count();
        let failed = self
            .notebook
            .cells
            .iter()
            .filter(|c| matches!(c.status, CellRunStatus::Error(_)))
            .count();
        let saved_tip = match &self.notebook.path {
            Some(path) => format!("Saved at {}", path.display()),
            None => "Not saved to a file yet".to_string(),
        };

        let header = h_flex()
            .h(px(36.))
            .flex_shrink_0()
            .px_3()
            .gap_1p5()
            .items_center()
            .bg(bg1)
            .border_b_1()
            .border_color(border)
            .child(self.hint_icon("nb-title-icon", LucideIcon::NotebookPen, saved_tip, accent))
            .child(div().text_ui().child(self.notebook.title.clone()))
            .child(self.icon_chip(
                "nb-cells-chip",
                LucideIcon::Rows3,
                self.notebook.cells.len().to_string(),
                "Cells",
                muted,
            ))
            .when(ran > 0, |el| {
                el.child(self.icon_chip(
                    "nb-ok-chip",
                    LucideIcon::CircleCheck,
                    ran.to_string(),
                    "Cells that ran",
                    ok,
                ))
            })
            .when(failed > 0, |el| {
                el.child(self.icon_chip(
                    "nb-err-chip",
                    LucideIcon::CircleX,
                    failed.to_string(),
                    "Cells that failed",
                    err,
                ))
            })
            .child(div().w(px(6.)))
            .when(!text_view, |el| {
                el.child(
                    self.icon_button(
                        "nb-add-sql-btn",
                        LucideIcon::SquareCode,
                        "Add a SQL cell below (B)",
                        false,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        let at = this.notebook.active_cell + 1;
                        this.insert_notebook_cell(at, false, window, cx);
                    })),
                )
                .child(
                    self.icon_button(
                        "nb-add-md-btn",
                        LucideIcon::StickyNote,
                        "Add a note below",
                        false,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        let at = this.notebook.active_cell + 1;
                        this.insert_notebook_cell(at, true, window, cx);
                    })),
                )
                .child(
                    self.icon_button(
                        "nb-clear-btn",
                        LucideIcon::Eraser,
                        "Clear every output",
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.clear_notebook_outputs(cx))),
                )
            })
            .child(div().flex_1())
            .child(self.hint_icon("nb-keys", LucideIcon::Keyboard, SHORTCUTS, muted))
            .child(
                self.icon_button(
                    "nb-view-toggle",
                    if text_view {
                        LucideIcon::NotebookPen
                    } else {
                        LucideIcon::FileCode
                    },
                    if text_view {
                        "Show as cells"
                    } else {
                        "Show as plain SQL (cells start at -- %%)"
                    },
                    text_view,
                )
                .on_click(cx.listener(|this, _, window, cx| this.toggle_notebook_view(window, cx))),
            )
            .child(
                self.icon_button("nb-new-btn", LucideIcon::FilePlus, "New notebook", false)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.replace_notebook(NotebookDocument::new_scratch(), window, cx);
                    })),
            )
            .child(
                self.icon_button(
                    "nb-open-btn",
                    LucideIcon::FolderOpen,
                    "Open a .pgsql file",
                    false,
                )
                .on_click(cx.listener(|this, _, window, cx| this.pick_notebook(window, cx))),
            )
            .child(
                self.icon_button("nb-save-btn", LucideIcon::Save, "Save (Ctrl+S)", false)
                    .on_click(cx.listener(|this, _, _, cx| this.save_notebook(cx))),
            )
            .child(
                self.icon_label_button(
                    "nb-run-all-btn",
                    LucideIcon::Play,
                    "Run all",
                    if busy { Btn::Disabled } else { Btn::Primary },
                )
                .on_click(cx.listener(|this, _, _, cx| this.run_all_notebook_cells(cx))),
            );

        let body = if text_view {
            div()
                .flex_1()
                .min_h_0()
                .child(
                    Editor::new(&self.notebook_text_editor)
                        .h(relative(1.0))
                        .bordered(false),
                )
                .into_any_element()
        } else {
            let mono = cx.theme().mono_font_family.clone();
            let mut list = v_flex()
                .id("nb-cells-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.notebook_scroll)
                .track_focus(&self.notebook_focus)
                .key_context("Notebook")
                .px_3()
                .pb_6()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    // Keys typed in a cell's editor bubble here too.
                    if !this.notebook_focus.is_focused(window) {
                        return;
                    }
                    let k = &event.keystroke;
                    let m = &k.modifiers;
                    if let Some(key) =
                        CellKey::command(&k.key, m.control || m.platform, m.shift, m.alt)
                        && this.notebook_cell_key(key, window, cx)
                    {
                        cx.stop_propagation();
                    }
                }));
            for idx in 0..self.notebook.cells.len() {
                list = list.child(self.render_cell(idx, mono.clone(), cx));
            }
            list = list.child(self.insert_bar(self.notebook.cells.len(), true, cx));
            list.into_any_element()
        };

        v_flex().size_full().bg(bg0).child(header).child(body)
    }

    /// The "+ SQL / + Note" row between cells, shown on hover; the last one
    /// always shows.
    fn insert_bar(&self, at: usize, always: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let group = SharedString::from(format!("nb-insert-group-{at}"));
        h_flex()
            .id(("nb-insert", at))
            .group(group.clone())
            .h(px(28.))
            .pl(px(48.))
            .gap_1()
            .items_center()
            .child(
                h_flex()
                    .gap_1()
                    .when(!always, |el| {
                        el.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.))
                    })
                    .child(
                        self.icon_label_button(
                            ("nb-insert-sql", at),
                            LucideIcon::Plus,
                            "SQL",
                            Btn::Ghost,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.insert_notebook_cell(at, false, window, cx);
                            },
                        )),
                    )
                    .child(
                        self.icon_label_button(
                            ("nb-insert-md", at),
                            LucideIcon::Plus,
                            "Note",
                            Btn::Ghost,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.insert_notebook_cell(at, true, window, cx);
                            },
                        )),
                    ),
            )
    }

    fn render_cell(&self, idx: usize, mono: SharedString, cx: &mut Context<Self>) -> AnyElement {
        let p = &self.palette;
        let bg0 = self.c(p.bg0);
        let bg1 = self.c(p.bg1);
        let border = self.c(p.border);
        let accent = self.c(p.accent);
        let ok = self.c(p.ok);
        let err = self.c(p.err);
        let warn = self.c(p.warn);
        let muted = self.c(p.fg_muted);

        let cell = &self.notebook.cells[idx];
        let key = cell.id.as_u128() as usize;
        let md = cell.is_markdown();
        let active = idx == self.notebook.active_cell;
        let editing = active && self.notebook_ui.editing;
        let value = cell.cell.value.clone();

        // Left gutter: run button and `[n]`, as in VS Code.
        let running = cell.status == CellRunStatus::Running;
        let exec = match (running, cell.exec) {
            (true, _) => "[*]".to_string(),
            (false, Some(n)) => format!("[{n}]"),
            (false, None) => "[ ]".to_string(),
        };
        let gutter = v_flex()
            .w(px(44.))
            .flex_shrink_0()
            .items_center()
            .gap_0p5()
            .pt_1()
            .when(!md, |el| {
                el.child(
                    self.icon_button_sized(
                        ("nb-run-cell", idx),
                        if running {
                            LucideIcon::LoaderCircle
                        } else {
                            LucideIcon::Play
                        },
                        "Run cell (Ctrl+Enter)",
                        false,
                        26.,
                        14.,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.run_notebook_cell(idx, cx);
                    })),
                )
                .child(
                    div()
                        .font_family(mono.clone())
                        .text_small()
                        .text_color(if running { warn } else { muted })
                        .child(exec),
                )
            });

        // The cell's text: its editor while editing, else drawn.
        let content: AnyElement = if editing {
            let editor = if md {
                &self.notebook_md_editor
            } else {
                &self.notebook_editor
            };
            // The code editor does not grow by itself, so it gets the
            // height of its lines (one spare for a new line), up to a cap.
            let state = editor.read(cx);
            let line = state.line_height().map_or(20., f32::from);
            let lines = state.value().split('\n').count() + usize::from(md);
            let rows = lines.clamp(1, EDITOR_MAX_ROWS) as f32;
            div()
                .py_0p5()
                .child(Editor::new(editor).h(px(rows * line + 8.)).bordered(false))
                .into_any_element()
        } else if value.trim().is_empty() {
            div()
                .px_3()
                .py_2()
                .text_small()
                .text_color(muted)
                .child(if md {
                    "Empty note. Double-click or press Enter to write."
                } else {
                    "Empty SQL cell. Click to write."
                })
                .into_any_element()
        } else if md {
            div()
                .px_3()
                .py_1()
                .child(TextView::markdown(("nb-md", key), value.clone()))
                .into_any_element()
        } else {
            self.code_lines(value.trim_end_matches(['\n', '\r']), true)
                .px_1()
                .font_family(mono.clone())
                .text_small()
                .line_height(px(18.))
                .into_any_element()
        };
        let content = div()
            .id(("nb-content", key))
            .debug_selector(move || format!("nb-content-{idx}"))
            .cursor_text()
            .child(content)
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                if this.notebook_ui.editing && this.notebook.active_cell == idx {
                    return;
                }
                this.select_notebook_cell(idx, window, cx);
                // Notes open on a double-click, SQL on a click.
                if !md || event.click_count() >= 2 {
                    this.edit_notebook_cell(window, cx);
                } else {
                    this.leave_notebook_cell(window, cx);
                }
            }));

        // Status and output under SQL cells.
        let status_row = match &cell.status {
            CellRunStatus::Idle => None,
            CellRunStatus::Running => Some((LucideIcon::LoaderCircle, warn, "Running".to_string())),
            CellRunStatus::Ok { rows, duration_ms } => {
                let unit = if *rows == 1 { "row" } else { "rows" };
                Some((
                    LucideIcon::CircleCheck,
                    ok,
                    format!("{rows} {unit} · {duration_ms} ms"),
                ))
            }
            CellRunStatus::Error(_) => Some((LucideIcon::CircleX, err, "Failed".to_string())),
        };
        let error = match &cell.status {
            CellRunStatus::Error(message) => Some(message.clone()),
            _ => None,
        };
        let output = match (&cell.status, &cell.output) {
            (CellRunStatus::Ok { .. }, Some(out)) if !out.columns.is_empty() => {
                Some(self.output_view(
                    key,
                    out,
                    self.notebook_ui.last_run == Some(cell.id),
                    &mono,
                    cx,
                ))
            }
            _ => None,
        };

        let toolbar = h_flex()
            .absolute()
            .top(px(-13.))
            .right(px(10.))
            .gap_0p5()
            .px_0p5()
            .rounded(px(4.))
            .bg(bg1)
            .border_1()
            .border_color(border)
            .when(!md, |el| {
                el.child(
                    self.icon_button_sized(
                        ("nb-to-note", idx),
                        LucideIcon::StickyNote,
                        "Make it a note (M)",
                        false,
                        22.,
                        13.,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.notebook.active_cell = idx;
                        this.notebook_cell_key(CellKey::ToNote, window, cx);
                    })),
                )
            })
            .when(md, |el| {
                el.child(
                    self.icon_button_sized(
                        ("nb-to-sql", idx),
                        LucideIcon::Code,
                        "Make it SQL (Y)",
                        false,
                        22.,
                        13.,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.notebook.active_cell = idx;
                        this.notebook_cell_key(CellKey::ToSql, window, cx);
                    })),
                )
            })
            .child(
                self.icon_button_sized(
                    ("nb-up-cell", idx),
                    LucideIcon::ArrowUp,
                    "Move up (Alt+↑)",
                    false,
                    22.,
                    13.,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.notebook.active_cell = idx;
                    this.notebook_cell_key(CellKey::MoveUp, window, cx);
                })),
            )
            .child(
                self.icon_button_sized(
                    ("nb-down-cell", idx),
                    LucideIcon::ArrowDown,
                    "Move down (Alt+↓)",
                    false,
                    22.,
                    13.,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.notebook.active_cell = idx;
                    this.notebook_cell_key(CellKey::MoveDown, window, cx);
                })),
            )
            .child(
                self.icon_button_sized(
                    ("nb-del-cell", idx),
                    LucideIcon::Trash,
                    "Delete (D D)",
                    false,
                    22.,
                    13.,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.notebook.active_cell = idx;
                    this.notebook_ui.pending_delete = true;
                    this.notebook_cell_key(CellKey::Delete, window, cx);
                })),
            );

        let pending_delete = active && self.notebook_ui.pending_delete;
        let card = v_flex()
            .id(("nb-cell-row", key))
            .relative()
            .flex_1()
            .min_w_0()
            .rounded(px(6.))
            .border_1()
            .border_color(if pending_delete {
                err
            } else if editing {
                accent
            } else if active {
                self.ca(p.accent, 0.45)
            } else {
                border
            })
            .bg(if md && !editing { bg0 } else { bg1 })
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.notebook_ui.editing && this.notebook.active_cell == idx {
                    return;
                }
                this.select_notebook_cell(idx, window, cx);
                this.leave_notebook_cell(window, cx);
            }))
            .child(content)
            .when_some(status_row, |el, (icon, color, text)| {
                el.child(
                    h_flex()
                        .px_3()
                        .py_1()
                        .gap_1p5()
                        .items_center()
                        .border_t_1()
                        .border_color(self.ca(p.border, 0.6))
                        .text_small()
                        .child(self.hint_icon(("nb-status", key), icon, text.clone(), color))
                        .child(div().text_color(muted).child(text)),
                )
            })
            .when_some(error, |el, message| {
                el.child(
                    div()
                        .px_3()
                        .pb_2()
                        .font_family(mono.clone())
                        .text_small()
                        .text_color(err)
                        .whitespace_normal()
                        .child(message),
                )
            })
            .children(output)
            .when(active, |el| el.child(toolbar));

        v_flex()
            .child(self.insert_bar(idx, false, cx))
            .child(h_flex().items_start().gap_1().child(gutter).child(card))
            .into_any_element()
    }

    /// The first rows of a cell's result, as a small table.
    fn output_view(
        &self,
        key: usize,
        out: &CellOutput,
        latest: bool,
        mono: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let line = self.ca(p.border, 0.5);
        let col_w = px(160.);
        let mut header = h_flex().border_b_1().border_color(line);
        for name in &out.columns {
            header = header.child(
                div()
                    .w(col_w)
                    .flex_shrink_0()
                    .px_2()
                    .py_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(output_value(name)),
            );
        }
        let mut table = v_flex().child(header);
        for row in &out.rows {
            let mut r = h_flex().border_b_1().border_color(line);
            for value in row {
                let cell = div()
                    .w(col_w)
                    .flex_shrink_0()
                    .px_2()
                    .py_0p5()
                    .overflow_hidden()
                    .whitespace_nowrap();
                r = r.child(match value {
                    Some(v) => cell.child(output_value(v)),
                    None => cell.text_color(muted).italic().child("NULL"),
                });
            }
            table = table.child(r);
        }
        let shown = out.rows.len();
        let unit = if out.total == 1 { "row" } else { "rows" };
        let summary = if shown < out.total {
            format!("First {shown} of {} {unit}", out.total)
        } else {
            format!("{} {unit}", out.total)
        };
        v_flex()
            .border_t_1()
            .border_color(line)
            .child(
                div()
                    .id(("nb-out", key))
                    .overflow_x_scroll()
                    .px_1()
                    .font_family(mono.clone())
                    .text_small()
                    .child(table),
            )
            .child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_1()
                    .items_center()
                    .text_small()
                    .text_color(muted)
                    .child(div().flex_1().child(summary))
                    .when(latest, |el| {
                        el.child(
                            self.icon_button_sized(
                                ("nb-open-results", key),
                                LucideIcon::Maximize2,
                                "Show every row in the results panel",
                                false,
                                22.,
                                13.,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.panel_open = true;
                                this.show_result_tab(ResultTab::Results);
                                cx.notify();
                            })),
                        )
                    }),
            )
            .into_any_element()
    }
}
