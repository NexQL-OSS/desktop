//! GPUI drag preview widget and drop handlers for Explorer objects dragged
//! into the SQL / Notebook editors or NexQL Bot chat.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Hsla, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window,
};
use nexql_ai::agent::{ContextItem, referenced};
use nexql_theme::ThemePalette;

use crate::drag_drop::ExplorerDrag;
use crate::kit::zpx;

use super::NexqlDesktopApp;
use super::ui::TextScale as _;

/// Floating pill rendered under the cursor while dragging an Explorer item.
pub(super) struct DragPreview {
    label: SharedString,
    icon: LucideIcon,
    bg: Hsla,
    border: Hsla,
    fg: Hsla,
    accent: Hsla,
}

impl Render for DragPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .px_2()
            .py_1()
            .gap_1p5()
            .items_center()
            .rounded(zpx(6.))
            .bg(self.bg)
            .border_1()
            .border_color(self.border)
            .shadow_md()
            .text_ui()
            .text_color(self.fg)
            .child(Icon::new(self.icon).size(zpx(14.)).text_color(self.accent))
            .child(self.label.clone())
    }
}

/// Builds a compact drag preview pill styled with the active palette.
pub(super) fn drag_preview(
    drag: &ExplorerDrag,
    icon: LucideIcon,
    palette: &ThemePalette,
    cx: &mut App,
) -> Entity<DragPreview> {
    let label: SharedString = drag.label().into();
    let bg: Hsla = gpui_kit::rgb(palette.bg2).into();
    let border: Hsla = gpui_kit::rgb(palette.border_strong).into();
    let fg: Hsla = gpui_kit::rgb(palette.fg0).into();
    let accent: Hsla = gpui_kit::rgb(palette.accent).into();
    cx.new(|_| DragPreview {
        label,
        icon,
        bg,
        border,
        fg,
        accent,
    })
}

impl NexqlDesktopApp {
    /// Drops an Explorer item into the active SQL editor tab (or opens a new
    /// tab if no tabs are open).
    pub(super) fn drop_into_sql_editor(
        &mut self,
        drag: &ExplorerDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shift = window.modifiers().shift;
        let snippet = if shift {
            let cols = self.drag_object_columns(drag);
            drag.sql_select_snippet_with_columns(&cols)
        } else {
            None
        };
        if self.tabs.is_empty() {
            let text = snippet.unwrap_or_else(|| drag.sql_text());
            self.open_tab(None, text, window, cx);
            return;
        }
        let (text, range) = {
            let state = self.editor.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        let insert = if shift {
            let join = drag.sql_join_snippet(&text, &self.ws.schema_index.borrow().foreign_keys);
            join.or(snippet)
                .unwrap_or_else(|| drag.sql_insert_text(&text, range.start))
        } else {
            drag.sql_insert_text(&text, range.start)
        };
        self.editor.update(cx, |editor, cx| {
            editor.replace(insert, window, cx);
            editor.focus(window, cx);
        });
        let new_sql = self.editor.read(cx).value().to_string();
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.sql = new_sql.clone();
        }
        self.workspace_dirty = true;
        self.check_syntax(&new_sql, cx);
        cx.notify();
    }

    /// Drops an Explorer item into the notebook SQL editor (plain-text view or
    /// active SQL cell).
    pub(super) fn drop_into_notebook_editor(
        &mut self,
        drag: &ExplorerDrag,
        text_view: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = if text_view {
            self.notebook_text_editor.clone()
        } else {
            self.notebook_editor.clone()
        };
        let (text, range) = {
            let state = editor.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        let insert = drag.sql_insert_text(&text, range.start);
        editor.update(cx, |state, cx| {
            state.replace(insert, window, cx);
            state.focus(window, cx);
        });
        if text_view {
            self.sync_notebook_text(cx);
        } else {
            let new_sql = editor.read(cx).value().to_string();
            let active = self.notebook.active_cell;
            self.notebook.update_cell_value(active, new_sql);
            self.workspace_dirty = true;
        }
        cx.notify();
    }

    /// Drops an Explorer item into NexQL Bot chat, attaching it as a
    /// `ContextItem` mention and inserting `@label ` into the composer if not
    /// already referenced.
    pub(super) fn drop_into_chat(
        &mut self,
        drag: &ExplorerDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let multi = self.effective_chat_conns().len() > 1;
        let conn_prefix = multi.then(|| self.target_name(&self.ws.key()));
        let label = drag.mention_label(conn_prefix.as_deref());
        let item = self.drag_context_item(drag, label.clone(), conn_prefix.as_deref());

        if !self.ai.mentions.iter().any(|m| m.label == item.label) {
            self.ai.mentions.push(item);
        }

        let (text, cursor) = {
            let input = self.ai.prompt_input.read(cx);
            (input.value().to_string(), input.cursor())
        };
        let already = referenced(&text, std::slice::from_ref(&label)).contains(&&label);
        if !already {
            let cursor = cursor.min(text.len());
            let before = text.get(..cursor).unwrap_or("");
            let lead = if before
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace())
            {
                " "
            } else {
                ""
            };
            let snippet = format!("{lead}@{label} ");
            self.ai.prompt_input.update(cx, |input, cx| {
                input.insert(snippet, window, cx);
                input.focus(window, cx);
            });
        }
        self.ai.note = Some(format!("Added {label} to chat context."));
        cx.notify();
    }

    fn drag_object_columns(&self, drag: &ExplorerDrag) -> Vec<String> {
        let ExplorerDrag::Object(obj) = drag else {
            return Vec::new();
        };
        match self.ws.table_tree.parts.get(&obj.oid) {
            Some(Ok(info)) => info.columns.iter().map(|c| c.name.clone()).collect(),
            _ => self
                .ws
                .schema_index
                .borrow()
                .columns
                .iter()
                .filter(|c| c.schema == obj.schema && c.table == obj.name)
                .map(|c| c.name.clone())
                .collect(),
        }
    }

    fn drag_context_item(
        &self,
        drag: &ExplorerDrag,
        label: String,
        conn_prefix: Option<&str>,
    ) -> ContextItem {
        let conn_line = conn_prefix
            .map(|p| format!("connection: {p}\n"))
            .unwrap_or_default();
        match drag {
            ExplorerDrag::Object(obj) => {
                let columns: Vec<String> = match self.ws.table_tree.parts.get(&obj.oid) {
                    Some(Ok(info)) => info
                        .columns
                        .iter()
                        .take(80)
                        .map(|c| format!("  {} {}", c.name, c.type_name))
                        .collect(),
                    _ => self
                        .ws
                        .schema_index
                        .borrow()
                        .columns
                        .iter()
                        .filter(|c| c.schema == obj.schema && c.table == obj.name)
                        .take(80)
                        .map(|c| format!("  {} {}", c.name, c.type_name))
                        .collect(),
                };
                ContextItem {
                    kind: obj.kind.label().to_lowercase(),
                    label,
                    content: format!("{conn_line}columns:\n{}", columns.join("\n")),
                }
            }
            ExplorerDrag::Part {
                object,
                kind,
                name,
                detail,
            } => ContextItem {
                kind: kind.label().to_lowercase(),
                label,
                content: format!(
                    "{conn_line}table: {}.{}\n{}: {} ({})",
                    object.schema,
                    object.name,
                    kind.label(),
                    name,
                    detail
                ),
            },
            ExplorerDrag::Schema { name } => {
                let objects: Vec<String> = self
                    .ws
                    .schema_index
                    .borrow()
                    .objects
                    .iter()
                    .filter(|o| &o.schema == name)
                    .take(80)
                    .map(|o| format!("  {} ({})", o.name, o.kind.label()))
                    .collect();
                ContextItem {
                    kind: "schema".into(),
                    label,
                    content: format!("{conn_line}objects in {name}:\n{}", objects.join("\n")),
                }
            }
            ExplorerDrag::SavedQuery { sql, .. } => ContextItem {
                kind: "saved-query".into(),
                label,
                content: sql.clone(),
            },
            ExplorerDrag::QueryError { message, sql } => ContextItem {
                kind: "error".into(),
                label,
                content: format!("Error:\n{message}\n\nSQL:\n{sql}"),
            },
            ExplorerDrag::ResultCell {
                column,
                value,
                row_json,
                row_num,
            } => ContextItem {
                kind: "row".into(),
                label,
                content: format!(
                    "row: {row_num}\ncolumn: {column}\nvalue: {value}\n\nrow:\n{row_json}"
                ),
            },
        }
    }
}
