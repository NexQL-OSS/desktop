//! VS Code-style editor keybindings and behaviors layered onto NexQL's SQL,
//! notebook, and chat composer editors via `intercept_keystrokes`.

use gpui_kit::base::input::{AddCursorAbove, AddCursorBelow, Enter};
use gpui_kit::component::input::{EditorState, Redo};
use gpui_kit::{Context, Entity, Focusable as _, Keystroke, Window};

use crate::commands::primary_held;
use crate::editor_ops;
use crate::vim::Mode as VimMode;

use super::vim_view::VimEditor;
use super::{NexqlDesktopApp, RailSection};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusedEditor {
    Sql,
    NotebookSql,
    NotebookText,
    NotebookMd,
}

impl NexqlDesktopApp {
    fn focused_editor_kind(&self, window: &Window, cx: &Context<Self>) -> Option<FocusedEditor> {
        let checks = [
            (FocusedEditor::Sql, &self.editor),
            (FocusedEditor::NotebookSql, &self.notebook_editor),
            (FocusedEditor::NotebookText, &self.notebook_text_editor),
            (FocusedEditor::NotebookMd, &self.notebook_md_editor),
        ];
        checks
            .into_iter()
            .find(|(_, e)| e.read(cx).focus_handle(cx).is_focused(window))
            .map(|(kind, _)| kind)
    }

    fn editor_entity(&self, kind: FocusedEditor) -> &Entity<EditorState> {
        match kind {
            FocusedEditor::Sql => &self.editor,
            FocusedEditor::NotebookSql => &self.notebook_editor,
            FocusedEditor::NotebookText => &self.notebook_text_editor,
            FocusedEditor::NotebookMd => &self.notebook_md_editor,
        }
    }

    fn sync_editor_after_edit(&mut self, kind: FocusedEditor, cx: &mut Context<Self>) {
        match kind {
            FocusedEditor::Sql => {
                let sql = self.editor.read(cx).value().to_string();
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    tab.sql = sql.clone();
                }
                self.workspace_dirty = true;
                self.check_syntax(&sql, cx);
            }
            FocusedEditor::NotebookSql => {
                let sql = self.notebook_editor.read(cx).value().to_string();
                let active = self.notebook.active_cell;
                self.notebook.update_cell_value(active, sql);
                self.workspace_dirty = true;
            }
            FocusedEditor::NotebookText => {
                self.sync_notebook_text(cx);
            }
            FocusedEditor::NotebookMd => {
                let text = self.notebook_md_editor.read(cx).value().to_string();
                let active = self.notebook.active_cell;
                self.notebook.update_cell_value(active, text);
                self.workspace_dirty = true;
            }
        }
    }

    /// Intercepts VS Code-style editor keystrokes before default input
    /// bindings run. Returns `true` when the keystroke was handled.
    pub(super) fn editor_vscode_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.palette_open {
            return false;
        }
        let mac = cfg!(target_os = "macos");
        let m = &keystroke.modifiers;
        let primary = primary_held(m, mac);
        let key = keystroke.key.as_str();

        // 0. Quick-jump to SQL tab by number (Ctrl+1..9 / Cmd+1..9).
        if self.active_rail == RailSection::Sql
            && !self.tabs.is_empty()
            && primary
            && !m.shift
            && !m.alt
            && key.len() == 1
            && let Some(d @ 1..=9) = key.chars().next().and_then(|c| c.to_digit(10))
        {
            let idx = if d == 9 {
                self.tabs.len() - 1
            } else {
                (d as usize - 1).min(self.tabs.len() - 1)
            };
            self.select_tab(idx, window, cx);
            return true;
        }

        // Handle AI chat composer first if it has focus.
        if self.ai_drawer_open
            && self
                .ai
                .prompt_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        {
            return self.composer_vscode_keystroke(keystroke, primary, mac, window, cx);
        }

        let Some(kind) = self.focused_editor_kind(window, cx) else {
            return false;
        };

        // Respect Vim modal editing: only run VS Code keys in Insert mode.
        if self.vim_enabled() {
            let vim_which = match kind {
                FocusedEditor::Sql => Some(VimEditor::Query),
                FocusedEditor::NotebookSql => Some(VimEditor::Notebook),
                _ => None,
            };
            if let Some(which) = vim_which
                && self.vim.get(which).status() != VimMode::Insert.label()
            {
                return false;
            }
        }

        let editor = self.editor_entity(kind).clone();
        let (text, cursor, sel, selections, menu_open) = {
            let state = editor.read(cx);
            let menu_open =
                state.completion_menu_state().open || state.code_action_menu_state().open;
            (
                state.value().to_string(),
                state.cursor(),
                state.selected_range(),
                state.selections(),
                menu_open,
            )
        };

        // 0b. Tab accepts the open SQL completion suggestion instead of indenting.
        if key == "tab"
            && !m.control
            && !m.alt
            && !m.platform
            && !m.shift
            && editor.read(cx).completion_menu_state().open
        {
            window.dispatch_action(
                Box::new(Enter {
                    secondary: false,
                    shift: false,
                }),
                cx,
            );
            return true;
        }

        // 1. Plain Up on first line -> offset 0; plain Down on last line -> len.
        if !m.control && !m.alt && !m.platform && !m.shift && !menu_open {
            if key == "up"
                && let Some(target) =
                    editor_ops::first_line_up_target(&text, cursor, !sel.is_empty())
            {
                editor.update(cx, |s, cx| s.set_selected_range(target..target, cx));
                return true;
            }
            if key == "down"
                && let Some(target) =
                    editor_ops::last_line_down_target(&text, cursor, !sel.is_empty())
            {
                editor.update(cx, |s, cx| s.set_selected_range(target..target, cx));
                return true;
            }
        }

        // 2. Surround non-empty selection with quotes or brackets.
        if !m.control && !m.alt && !m.platform && !sel.is_empty() {
            let typed = keystroke.key_char.as_deref().unwrap_or(key);
            if let Some((open, close)) = editor_ops::surround_pair(typed) {
                if selections.len() == 1 {
                    let inner = text[sel.clone()].to_string();
                    let replacement = format!("{open}{inner}{close}");
                    let inner_start = sel.start + open.len();
                    let inner_end = inner_start + inner.len();
                    let (_, reversed) = selections[0];
                    editor.update(cx, |s, cx| {
                        s.replace(replacement, window, cx);
                        s.set_selected_range_with_direction(inner_start..inner_end, reversed, cx);
                    });
                } else if let Some((new_text, new_sels)) =
                    editor_ops::surround_selections(&text, &selections, open, close)
                {
                    editor.update(cx, |s, cx| {
                        s.set_selected_range(0..text.len(), cx);
                        s.replace(new_text, window, cx);
                        s.set_selections(new_sels, cx);
                    });
                }
                self.sync_editor_after_edit(kind, cx);
                return true;
            }
        }

        // 3. Smart Home / Shift+Home.
        if key == "home" && !m.control && !m.alt && !m.platform {
            let target = editor_ops::smart_home_offset(&text, cursor);
            editor.update(cx, |s, cx| {
                if m.shift {
                    let anchor = if s.is_selection_reversed() {
                        sel.end
                    } else {
                        sel.start
                    };
                    let (start, end, rev) = if target < anchor {
                        (target, anchor, true)
                    } else {
                        (anchor, target, false)
                    };
                    s.set_selected_range_with_direction(start..end, rev, cx);
                } else {
                    s.set_selected_range(target..target, cx);
                }
            });
            return true;
        }

        // 4. Alt+Up / Alt+Down: move lines.
        if m.alt && !m.control && !m.platform && !m.shift && matches!(key, "up" | "down") {
            let up = key == "up";
            if let Some((range, replacement, new_sel)) = editor_ops::move_lines(&text, sel, up) {
                editor.update(cx, |s, cx| {
                    s.set_selected_range(range, cx);
                    s.replace(replacement, window, cx);
                    s.set_selected_range(new_sel, cx);
                });
                self.sync_editor_after_edit(kind, cx);
                return true;
            }
            return false;
        }

        // 5. Shift+Alt+Up / Shift+Alt+Down: duplicate lines.
        if m.alt && m.shift && !m.control && !m.platform && matches!(key, "up" | "down") {
            let up = key == "up";
            let (range, replacement, new_sel) = editor_ops::duplicate_lines(&text, sel, up);
            editor.update(cx, |s, cx| {
                s.set_selected_range(range, cx);
                s.replace(replacement, window, cx);
                s.set_selected_range(new_sel, cx);
            });
            self.sync_editor_after_edit(kind, cx);
            return true;
        }

        // 6. Ctrl+Shift+Up / Ctrl+Shift+Down (non-macOS): add cursor above/below.
        if !mac && m.control && m.shift && !m.alt && !m.platform && matches!(key, "up" | "down") {
            let action: Box<dyn gpui_kit::Action> = if key == "up" {
                Box::new(AddCursorAbove)
            } else {
                Box::new(AddCursorBelow)
            };
            window.dispatch_action(action, cx);
            return true;
        }

        // 7. Ctrl+D / Cmd+D: select word / add next occurrence.
        if primary && !m.shift && !m.alt && key == "d" {
            if let Some(new_sels) = editor_ops::select_next_occurrence(&text, &selections) {
                editor.update(cx, |s, cx| s.set_selections(new_sels, cx));
                return true;
            }
            return false;
        }

        // 8. Ctrl+Shift+L / Cmd+Shift+L: select all occurrences.
        if primary && m.shift && !m.alt && key == "l" {
            if let Some(new_sels) = editor_ops::select_all_occurrences(&text, &selections) {
                editor.update(cx, |s, cx| s.set_selections(new_sels, cx));
                return true;
            }
            return false;
        }

        // 9. Shift+Alt+A: toggle block comment (/* ... */).
        if m.alt && m.shift && !m.control && !m.platform && key == "a" {
            let (range, replacement, new_sel) = editor_ops::toggle_block_comment(&text, sel);
            editor.update(cx, |s, cx| {
                s.set_selected_range(range, cx);
                s.replace(replacement, window, cx);
                s.set_selected_range(new_sel, cx);
            });
            self.sync_editor_after_edit(kind, cx);
            return true;
        }

        // 10. Ctrl+Shift+Z (non-macOS): Redo.
        if !mac && m.control && m.shift && !m.alt && !m.platform && key == "z" {
            window.dispatch_action(Box::new(Redo), cx);
            return true;
        }

        // 11. Ctrl+Shift+\ / Cmd+Shift+\: jump to matching bracket.
        if primary && m.shift && !m.alt && matches!(key, "\\" | "|") {
            if let Some(target) = editor_ops::matching_bracket(&text, cursor) {
                editor.update(cx, |s, cx| s.set_selected_range(target..target, cx));
                return true;
            }
            return false;
        }

        // 12. Shift+Alt+U / Shift+Alt+L: transform case (UPPER / lower).
        if m.alt && m.shift && !m.control && !m.platform && matches!(key, "u" | "l") {
            if let Some((range, replacement, new_sel)) =
                editor_ops::transform_case(&text, sel, key == "u")
            {
                editor.update(cx, |s, cx| {
                    s.set_selected_range(range, cx);
                    s.replace(replacement, window, cx);
                    s.set_selected_range(new_sel, cx);
                });
                self.sync_editor_after_edit(kind, cx);
                return true;
            }
            return false;
        }

        // 13. Shift+Alt+V: paste clipboard as SQL IN (...) list.
        if m.alt && m.shift && !m.control && !m.platform && key == "v" {
            if let Some(raw) = cx.read_from_clipboard().and_then(|c| c.text())
                && let Some(formatted) = editor_ops::format_as_sql_in_list(&raw)
            {
                editor.update(cx, |s, cx| {
                    s.replace(formatted, window, cx);
                });
                self.sync_editor_after_edit(kind, cx);
                return true;
            }
            return false;
        }

        // 14. Shift+Alt+S / Shift+Alt+D: sort lines (or sort & deduplicate).
        if m.alt && m.shift && !m.control && !m.platform && matches!(key, "s" | "d") {
            let dedup = key == "d";
            if let Some((range, replacement, new_sel)) = editor_ops::sort_lines(&text, sel, dedup) {
                editor.update(cx, |s, cx| {
                    s.set_selected_range(range, cx);
                    s.replace(replacement, window, cx);
                    s.set_selected_range(new_sel, cx);
                });
                self.sync_editor_after_edit(kind, cx);
                return true;
            }
            return false;
        }

        // 15. Shift+Alt+Right / Shift+Alt+Left: AST expand / shrink selection.
        if m.alt && m.shift && !m.control && !m.platform && key == "right" {
            if let Some(expanded) = editor_ops::expand_selection(&text, sel.clone()) {
                self.selection_history.push(sel);
                if self.selection_history.len() > 32 {
                    self.selection_history.remove(0);
                }
                editor.update(cx, |s, cx| s.set_selected_range(expanded, cx));
                return true;
            }
            return false;
        }
        if m.alt && m.shift && !m.control && !m.platform && key == "left" {
            if let Some(prev) = self.selection_history.pop() {
                let clamped = prev.start.min(text.len())..prev.end.min(text.len());
                editor.update(cx, |s, cx| s.set_selected_range(clamped, cx));
                return true;
            }
            return false;
        }

        false
    }

    fn composer_vscode_keystroke(
        &mut self,
        keystroke: &Keystroke,
        primary: bool,
        mac: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let m = &keystroke.modifiers;
        let key = keystroke.key.as_str();
        let popup_open = self.composer_popup(cx).is_some();

        let (text, cursor, sel, selections) = {
            let input = self.ai.prompt_input.read(cx);
            (
                input.value().to_string(),
                input.cursor(),
                input.selected_range(),
                input.selections(),
            )
        };

        // Plain Up/Down edge jump when the @ / / popup is closed.
        if !popup_open && !m.control && !m.alt && !m.platform && !m.shift {
            if key == "up"
                && let Some(target) =
                    editor_ops::first_line_up_target(&text, cursor, !sel.is_empty())
            {
                self.ai
                    .prompt_input
                    .update(cx, |s, cx| s.set_selected_range(target..target, cx));
                return true;
            }
            if key == "down"
                && let Some(target) =
                    editor_ops::last_line_down_target(&text, cursor, !sel.is_empty())
            {
                self.ai
                    .prompt_input
                    .update(cx, |s, cx| s.set_selected_range(target..target, cx));
                return true;
            }
        }

        // Surround non-empty selection with quotes or brackets.
        if !m.control && !m.alt && !m.platform && !sel.is_empty() {
            let typed = keystroke.key_char.as_deref().unwrap_or(key);
            if let Some((open, close)) = editor_ops::surround_pair(typed) {
                let inner = text[sel.clone()].to_string();
                let replacement = format!("{open}{inner}{close}");
                let inner_start = sel.start + open.len();
                let inner_end = inner_start + inner.len();
                let reversed = selections.first().is_some_and(|(_, r)| *r);
                self.ai.prompt_input.update(cx, |s, cx| {
                    s.replace(replacement, window, cx);
                    s.set_selected_range_with_direction(inner_start..inner_end, reversed, cx);
                });
                return true;
            }
        }

        // Ctrl+Shift+Z (non-macOS): Redo.
        if !mac && primary && m.shift && !m.alt && key == "z" {
            window.dispatch_action(Box::new(Redo), cx);
            return true;
        }

        false
    }
}
