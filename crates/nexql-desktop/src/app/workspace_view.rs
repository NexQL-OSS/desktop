//! The centre of the window: query tabs, editor, toolbar and the result panel.

use std::path::Path;

use crate::access::{Control as _, FollowsFocus as _, Role};
use crate::kit::zpx;
use crate::open_files::{self, SqlFile};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::input::{Diagnostic, DiagnosticSeverity};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, h_flex,
    input::{Editor, EditorState, RopeExt as _},
    table::DataTable,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::{
    Anchor, AppContext as _, ClickEvent, Context, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
    relative,
};
use nexql_policy::AccessMode;
use uuid::Uuid;

use super::bot_marks::BotSurface;
use super::focus_areas::Area;
use super::object_menu::{self, TabCommand};
use super::result_pane::PaneKey;
use super::result_view::ResultMode;
use super::ui::{Btn, PANEL_HEADER_H, TAB_BAR_H, TOOLBAR_H, TextScale as _};
use super::{NexqlDesktopApp, QueryTab, RailSection, ResultTab};
use crate::result_analysis::CopyFormat;
use crate::row_export::RowFormat;

/// Payload carried when dragging a SQL tab to reorder it.
#[derive(Clone, Copy)]
struct TabDrag(usize);

struct TabDragPreview {
    title: SharedString,
    bg: gpui_kit::Hsla,
    border: gpui_kit::Hsla,
    fg: gpui_kit::Hsla,
}

impl Render for TabDragPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2p5()
            .py_1()
            .rounded(zpx(6.))
            .bg(self.bg)
            .border_1()
            .border_color(self.border)
            .shadow_md()
            .text_ui()
            .text_color(self.fg)
            .child(self.title.clone())
    }
}

/// Element ids of the results panel's own result view.
const PANEL_VIEW_SLOT: usize = 1_000_000;
use crate::completion::SyntaxProblem;

/// Underlines the syntax error, if any, in the editor.
pub(super) fn show_problem(
    editor: &mut EditorState,
    problem: Option<SyntaxProblem>,
    cx: &mut Context<EditorState>,
) {
    let text = editor.text().clone();
    if let Some(diagnostics) = editor.diagnostics_mut() {
        diagnostics.reset(&text);
        if let Some(problem) = problem {
            let start = text.offset_to_position(problem.range.start.min(text.len()));
            let end = text.offset_to_position(problem.range.end.min(text.len()));
            diagnostics.push(Diagnostic::new(start..end, problem.message).with_severity(
                if problem.uncertain {
                    DiagnosticSeverity::Hint
                } else {
                    DiagnosticSeverity::Error
                },
            ));
        }
        cx.notify();
    }
}

impl NexqlDesktopApp {
    pub(super) fn open_tab(
        &mut self,
        title: Option<String>,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = title.unwrap_or_else(|| {
            (1..)
                .map(|n| format!("query_{n}.sql"))
                .find(|name| self.tabs.iter().all(|t| &t.title != name))
                .expect("an unused tab name exists")
        });
        self.tabs.push(QueryTab {
            id: Uuid::new_v4(),
            title,
            sql,
            conn: self.ws.profile.is_some().then(|| self.ws.key()),
            file: None,
            columns: None,
            used: 0,
        });
        self.select_tab(self.tabs.len() - 1, window, cx);
    }

    /// Opens a file from disk: a notebook in the notebook page, anything else
    /// as SQL text. Nothing in it runs. A `nexql://` link shows its object.
    pub(super) fn open_file(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(link) = open_files::link_in(path) {
            self.open_link(link, window, cx);
            return;
        }
        if open_files::is_notebook(path) {
            self.active_rail = RailSection::Notebooks;
            self.open_notebook_file(path, window, cx);
            cx.notify();
            return;
        }
        let (file, sql) = match SqlFile::read(path) {
            Ok(read) => read,
            Err(why) => {
                self.warn(format!("Could not open {}: {why}", path.display()), cx);
                return;
            }
        };
        self.active_rail = RailSection::Sql;
        let open = self
            .tabs
            .iter()
            .position(|t| t.file.as_ref().is_some_and(|f| f.path == file.path));
        if let Some(index) = open {
            let tab = &mut self.tabs[index];
            let edited = !tab.file.as_ref().is_some_and(|f| f.matches(&tab.sql));
            if !edited {
                tab.sql = sql;
                tab.file = Some(file);
            } else if tab.file.as_ref() != Some(&file) {
                self.warn(
                    format!("{} changed on disk. Your edits are kept.", path.display()),
                    cx,
                );
            }
            self.select_tab(index, window, cx);
            return;
        }
        let title = path.file_name().map(|n| n.to_string_lossy().into_owned());
        self.open_tab(title, sql, window, cx);
        self.tabs[self.active_tab].file = Some(file);
        self.log(format!("Opened {}", path.display()));
    }

    /// Writes the open tab back to its file. A file changed by another program
    /// is only replaced when saving a second time.
    pub(super) fn save_tab_file(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        let Some(file) = tab.file.as_mut() else {
            return;
        };
        let path = file.path.display().to_string();
        let saved = file.save(&tab.sql);
        self.workspace_dirty = true;
        match saved {
            Ok(true) => self.log(format!("Saved {path}")),
            Ok(false) => self.warn(
                format!("{path} changed on disk. Save again to replace it."),
                cx,
            ),
            Err(why) => self.warn(format!("Could not save {path}: {why}"), cx),
        }
        cx.notify();
    }

    pub(super) fn select_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((sql, id)) = self.tabs.get(index).map(|t| (t.sql.clone(), t.id)) else {
            return;
        };
        self.active_tab = index;
        self.watch_tab_changed(Some(id), cx);
        self.workspace_dirty = true;
        self.tab_seq += 1;
        let current = self.ws.profile.is_some().then(|| self.ws.key());
        let tab = &mut self.tabs[index];
        tab.used = self.tab_seq;
        if tab.conn.is_none() {
            tab.conn = current;
        }
        let conn = tab.conn.clone();
        self.editor.update(cx, |editor, cx| {
            editor.set_value(sql.clone(), window, cx);
            editor.focus_handle(cx).focus(window, cx);
        });
        self.check_syntax(&sql, cx);
        // Choosing a tab chooses the connection it runs on.
        if let Some(conn) = conn {
            self.activate_connection(conn, window, cx);
        }
        self.show_current_pane(window, cx);
        cx.notify();
    }

    pub(super) fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        if self.refuse_tab_close(index, cx) {
            return;
        }
        let removed = self.tabs.remove(index);
        self.forget_closed_tab(&removed, cx);
        if self.tabs.is_empty() {
            // No editor has to stay open: the welcome page takes over.
            self.show_no_tab(window, cx);
            self.drop_tab_pane(removed.id, None, window, cx);
            return;
        }
        let next = if self.active_tab > index {
            self.active_tab - 1
        } else {
            self.active_tab.min(self.tabs.len() - 1)
        };
        self.select_tab(next, window, cx);
        self.drop_tab_pane(removed.id, None, window, cx);
    }

    fn show_no_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_tab = 0;
        self.syntax = None;
        self.editor
            .update(cx, |editor, cx| editor.set_value("", window, cx));
        self.show_current_pane(window, cx);
        cx.notify();
    }

    /// Reopens the most recently closed SQL tab.
    pub(super) fn reopen_closed_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.closed_tabs.pop() else {
            return;
        };
        self.tabs.push(tab);
        self.select_tab(self.tabs.len() - 1, window, cx);
    }

    /// Starts inline renaming for the tab at `index`.
    pub(super) fn start_tab_rename(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(title) = self.tabs.get(index).map(|t| t.title.clone()) else {
            return;
        };
        self.renaming_tab = Some(index);
        self.tab_rename_input.update(cx, |input, cx| {
            input.set_value(title, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Commits the active inline tab rename, if any.
    pub(super) fn commit_tab_rename(&mut self, cx: &mut Context<Self>) {
        let Some(idx) = self.renaming_tab.take() else {
            return;
        };
        let next = self.tab_rename_input.read(cx).value().trim().to_string();
        if !next.is_empty()
            && let Some(tab) = self.tabs.get_mut(idx)
            && tab.title != next
        {
            tab.title = next;
            self.workspace_dirty = true;
        }
        cx.notify();
    }

    /// Moves the tab at `from` to index `to`, keeping `active_tab` tracking
    /// the same tab.
    pub(super) fn reorder_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from == to || from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let active_id = self.tabs.get(self.active_tab).map(|t| t.id);
        let moved = self.tabs.remove(from);
        self.tabs.insert(to, moved);
        if let Some(id) = active_id
            && let Some(new_idx) = self.tabs.iter().position(|t| t.id == id)
        {
            self.active_tab = new_idx;
        }
        self.workspace_dirty = true;
        cx.notify();
    }

    /// Horizontal Run / Explain CodeLens strip shown when the active SQL tab
    /// contains 2 or more statements.
    fn render_statement_codelens(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let sql = self.tabs.get(self.active_tab)?.sql.as_str();
        let stmts = nexql_desktop_engine::split_statements(sql).ok()?;
        if stmts.len() < 2 {
            return None;
        }
        let border = self.c(self.palette.border);
        let bg1 = self.c(self.palette.bg1);
        let hover = self.hover_bg();
        let accent = self.c(self.palette.accent);
        let fg_muted = self.c(self.palette.fg_muted);

        let mut bar = h_flex()
            .id("stmt-codelens-bar")
            .h(zpx(24.))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .items_center()
            .overflow_x_scroll()
            .bg(bg1)
            .border_b_1()
            .border_color(border);

        for (idx, stmt) in stmts.into_iter().take(20).enumerate() {
            let preview: String = stmt
                .sql
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(26)
                .collect();
            let range = stmt.start_byte..stmt.end_byte;
            let run_sql = stmt.sql.clone();
            let explain_range = stmt.start_byte..stmt.end_byte;
            bar = bar.child(
                h_flex()
                    .id(("stmt-lens", idx))
                    .control(
                        Role::Button,
                        format!("Select statement {}: {preview}", idx + 1),
                    )
                    .h(zpx(18.))
                    .px_1p5()
                    .gap_1()
                    .flex_shrink_0()
                    .items_center()
                    .rounded(zpx(4.))
                    .border_1()
                    .border_color(border)
                    .text_small()
                    .text_color(fg_muted)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.editor.update(cx, |e, cx| {
                            e.set_selected_range(range.clone(), cx);
                            e.focus(window, cx);
                        });
                    }))
                    .child(format!("#{} {preview}", idx + 1))
                    .child(
                        div()
                            .id(("stmt-lens-run", idx))
                            .control(Role::Button, format!("Run statement {}", idx + 1))
                            .px_0p5()
                            .rounded(zpx(3.))
                            .text_color(accent)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .tooltip(|w, cx| Tooltip::new("Run this statement").build(w, cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.run(
                                    run_sql.clone(),
                                    this.ws.access_mode,
                                    super::query::Origin::Editor,
                                    cx,
                                );
                            }))
                            .child(Icon::new(LucideIcon::Play).size(zpx(10.))),
                    )
                    .child(
                        div()
                            .id(("stmt-lens-explain", idx))
                            .control(Role::Button, format!("Explain statement {}", idx + 1))
                            .px_0p5()
                            .rounded(zpx(3.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .tooltip(|w, cx| Tooltip::new("Explain this statement").build(w, cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.editor.update(cx, |e, cx| {
                                    e.set_selected_range(explain_range.clone(), cx);
                                });
                                this.explain_active_sql(false, cx);
                            }))
                            .child(Icon::new(LucideIcon::ListTree).size(zpx(10.))),
                    ),
            );
        }
        Some(bar.into_any_element())
    }

    /// Runs an entry of an editor tab's right-click menu.
    pub(super) fn run_tab_command(
        &mut self,
        index: usize,
        command: TabCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(index).cloned() else {
            return;
        };
        match command {
            TabCommand::Run | TabCommand::Explain => {
                if index != self.active_tab {
                    self.select_tab(index, window, cx);
                }
                if command == TabCommand::Run {
                    self.run_whole_tab(cx);
                } else {
                    self.explain_active_sql(false, cx);
                }
            }
            TabCommand::Duplicate => {
                let stem = tab.title.trim_end_matches(".sql");
                let title = (1..)
                    .map(|n| {
                        if n == 1 {
                            format!("{stem}_copy.sql")
                        } else {
                            format!("{stem}_copy_{n}.sql")
                        }
                    })
                    .find(|name| self.tabs.iter().all(|t| &t.title != name))
                    .expect("an unused tab name exists");
                self.tabs.insert(
                    index + 1,
                    QueryTab {
                        id: Uuid::new_v4(),
                        title,
                        sql: tab.sql,
                        conn: tab.conn,
                        file: None,
                        columns: None,
                        used: 0,
                    },
                );
                self.select_tab(index + 1, window, cx);
            }
            TabCommand::CopySql => {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(tab.sql));
                self.log(format!("Copied the SQL of {}", tab.title));
            }
            TabCommand::Close => self.close_tab(index, window, cx),
            TabCommand::CloseOthers => {
                let others = self.tabs.iter().map(|t| t.id).filter(|id| *id != tab.id);
                self.close_tabs(others.collect(), tab.id, window, cx);
            }
            TabCommand::CloseRight => {
                let right = self.tabs.iter().skip(index + 1).map(|t| t.id).collect();
                let open = self.tabs.get(self.active_tab.min(index)).map(|t| t.id);
                self.close_tabs(right, open.unwrap_or(tab.id), window, cx);
            }
            TabCommand::CloseAll => {
                let all = self.tabs.iter().map(|t| t.id).collect();
                self.close_tabs(all, tab.id, window, cx);
                if self.tabs.is_empty() {
                    self.open_tab(None, String::new(), window, cx);
                }
            }
            TabCommand::ReopenClosed => self.reopen_closed_tab(window, cx),
        }
        self.workspace_dirty = true;
    }

    /// Closes the tabs `ids`, except those whose results hold edits, and shows
    /// `then` when it is still open.
    fn close_tabs(
        &mut self,
        ids: Vec<Uuid>,
        then: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut closed = Vec::new();
        for id in ids {
            let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
                continue;
            };
            if self.refuse_tab_close(index, cx) {
                continue;
            }
            let removed = self.tabs.remove(index);
            self.forget_closed_tab(&removed, cx);
            closed.push(id);
        }
        if self.tabs.is_empty() {
            self.show_no_tab(window, cx);
        } else {
            let then = self.tabs.iter().position(|tab| tab.id == then);
            self.select_tab(then.unwrap_or(0), window, cx);
        }
        for id in closed {
            self.drop_tab_pane(id, None, window, cx);
        }
    }

    /// Bookkeeping shared by every way a tab is closed.
    fn forget_closed_tab(&mut self, removed: &QueryTab, cx: &mut Context<Self>) {
        if self.watch.as_ref().is_some_and(|w| w.tab == removed.id) {
            self.stop_watch("the tab closed", cx);
        }
        if !removed.sql.trim().is_empty() || removed.file.is_some() {
            self.closed_tabs.push(removed.clone());
            if self.closed_tabs.len() > 20 {
                self.closed_tabs.remove(0);
            }
        }
        self.tab_params.remove(&removed.id);
        if self
            .query_error
            .as_ref()
            .is_some_and(|m| m.tab == removed.id)
        {
            self.query_error = None;
        }
        self.workspace_dirty = true;
    }

    pub(super) fn render_center(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg0 = self.c(self.palette.bg0);

        if self.changelog_open && self.active_rail == RailSection::Sql {
            return self.render_changelog_page(cx).into_any_element();
        }

        if self.active_rail == RailSection::Sql && self.tabs.is_empty() {
            let accent = self.c(self.palette.accent);
            return div()
                .size_full()
                .bg(bg0)
                .drag_over::<crate::drag_drop::ExplorerDrag>(move |s, _, _, _| {
                    s.border_2().border_color(accent)
                })
                .on_drop(
                    cx.listener(|this, drag: &crate::drag_drop::ExplorerDrag, window, cx| {
                        this.drop_into_sql_editor(drag, window, cx);
                    }),
                )
                .child(self.render_welcome(cx))
                .into_any_element();
        }

        let top_pane = match self.active_rail {
            RailSection::Notebooks => self.render_notebook_panel(cx).into_any_element(),
            RailSection::Dashboard => self.render_dba_panel(cx).into_any_element(),
            RailSection::Erd => self.render_erd_panel(cx).into_any_element(),
            RailSection::Sql | RailSection::Settings => v_flex()
                .size_full()
                .bg(bg0)
                .child(self.render_tab_bar(cx))
                .child(self.render_toolbar(cx))
                .children(self.render_statement_codelens(cx))
                .children(self.render_find_bar(true, cx))
                .child({
                    let accent = self.c(self.palette.accent);
                    div()
                        .flex_1()
                        .min_h_0()
                        .capture_key_down(cx.listener(|this, _, _, cx| this.use_active_tab(cx)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.use_active_tab(cx)),
                        )
                        .drag_over::<crate::drag_drop::ExplorerDrag>(move |s, _, _, _| {
                            s.border_2().border_color(accent)
                        })
                        .on_drop(cx.listener(
                            |this, drag: &crate::drag_drop::ExplorerDrag, window, cx| {
                                this.drop_into_sql_editor(drag, window, cx);
                            },
                        ))
                        .child(
                            Editor::new(&self.editor)
                                .aria_label("SQL editor")
                                .h(relative(1.0))
                                .bordered(false),
                        )
                })
                .into_any_element(),
        };

        let body = if !self.panel_open || self.panel_apart() {
            top_pane
        } else if self.panel_maximized {
            self.area(Area::Results, self.render_results_panel(cx))
                .into_any_element()
        } else {
            let results = self
                .render_results_panel(cx)
                .border_t_1()
                .border_color(self.c(self.palette.border));
            let results = self.area(Area::Results, results);
            self.stack(top_pane, results.into_any_element(), cx)
        };
        div().size_full().bg(bg0).child(body).into_any_element()
    }

    /// The results panel: its tabs, the open one and the footer.
    pub(super) fn render_results_panel(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        v_flex()
            .size_full()
            .bg(self.c(self.palette.bg0))
            .child(self.render_result_strip(cx))
            .child(div().flex_1().min_h_0().child(self.render_result_body(cx)))
            .child(self.render_result_footer(cx))
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg0 = self.c(self.palette.bg0);
        let border = self.c(self.palette.border);
        let fg_muted = self.c(self.palette.fg_muted);
        let hover = self.hover_bg();

        let mut tabs = h_flex()
            .id("tab-scroll")
            .h_full()
            .flex_1()
            .min_w_0()
            .overflow_x_scroll();
        let weak = cx.entity().downgrade();
        let count = self.tabs.len();
        for (idx, tab) in self.tabs.iter().enumerate() {
            let tab_id = tab.id;
            let bot_tab = self.bot_marks.has(BotSurface::Tab(tab_id));
            let active = idx == self.active_tab;
            let conn = tab.conn.clone().unwrap_or_default();
            let conn_color = self.connection_color(&conn);
            let runs_on = format!("Runs on {}", self.target_name(&conn));
            // A query can end in a tab that is not looked at.
            let pane = PaneKey::Tab(tab_id);
            let ws = self.workspaces().find(|ws| ws.key() == conn);
            let busy = ws
                .and_then(|ws| ws.running.as_ref())
                .is_some_and(|run| run.pane == pane);
            let unseen = !busy
                && ws
                    .and_then(|ws| ws.pane_by_key(pane))
                    .is_some_and(|pane| pane.unseen);
            let state = match (busy, unseen) {
                (true, _) => ", running",
                (_, true) => ", new results",
                _ => "",
            };
            let group: SharedString = format!("tab-{idx}").into();
            tabs = tabs.child(
                h_flex()
                    .id(("tab-item", idx))
                    .control(Role::Tab, format!("{}{state}, {runs_on}", tab.title))
                    .aria_selected(active)
                    .debug_selector(move || format!("tab-item-{idx}"))
                    .group(group.clone())
                    .relative()
                    .h_full()
                    .flex_shrink_0()
                    .pl_3()
                    .pr_1p5()
                    .gap_1p5()
                    .items_center()
                    .cursor_pointer()
                    .border_r_1()
                    .border_color(border)
                    .when(active, |el| {
                        el.bg(bg0).child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .right_0()
                                .h(zpx(2.))
                                .bg(conn_color),
                        )
                    })
                    .when(!active, |el| {
                        el.text_color(fg_muted)
                            .border_b_1()
                            .hover(move |s| s.bg(hover))
                    })
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.select_tab(idx, window, cx);
                        this.use_bot_surface(BotSurface::Tab(tab_id), cx);
                        if event.click_count() >= 2 {
                            this.start_tab_rename(idx, window, cx);
                        }
                    }))
                    .on_drag(TabDrag(idx), {
                        let title: SharedString = tab.title.clone().into();
                        let bg = self.c(self.palette.bg2);
                        let border = self.c(self.palette.border_strong);
                        let fg = self.c(self.palette.fg0);
                        move |_, _, _, cx| {
                            cx.new(|_| TabDragPreview {
                                title: title.clone(),
                                bg,
                                border,
                                fg,
                            })
                        }
                    })
                    .drag_over::<TabDrag>(move |s, _, _, _| s.border_l_2().border_color(conn_color))
                    .on_drop(cx.listener(move |this, drag: &TabDrag, _, cx| {
                        this.reorder_tab(drag.0, idx, cx);
                    }))
                    // Middle click closes the tab, as in a browser.
                    .on_mouse_up(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| {
                            this.close_tab(idx, window, cx);
                        }),
                    )
                    .tooltip(move |window, cx| Tooltip::new(runs_on.clone()).build(window, cx))
                    .child(
                        Icon::new(LucideIcon::FileCode)
                            .size(zpx(14.))
                            .text_color(conn_color),
                    )
                    .child(if self.renaming_tab == Some(idx) {
                        div()
                            .w(zpx(110.))
                            .child(
                                gpui_kit::component::input::Input::new(&self.tab_rename_input)
                                    .aria_label("Rename tab")
                                    .small(),
                            )
                            .into_any_element()
                    } else {
                        let dirty = tab.file.as_ref().is_some_and(|f| !f.matches(&tab.sql));
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(div().text_ui().whitespace_nowrap().child(tab.title.clone()))
                            .when(dirty, |el| {
                                el.child(
                                    div()
                                        .text_ui()
                                        .text_color(self.c(self.palette.warn))
                                        .child("•"),
                                )
                            })
                            .into_any_element()
                    })
                    .when(busy, |el| {
                        el.child(
                            Icon::new(LucideIcon::LoaderCircle)
                                .size(zpx(13.))
                                .text_color(self.c(self.palette.accent)),
                        )
                    })
                    .when(unseen, |el| {
                        el.child(
                            div()
                                .size(zpx(6.))
                                .rounded_full()
                                .bg(self.c(self.palette.accent)),
                        )
                    })
                    .when(bot_tab, |el| {
                        el.child(
                            Icon::new(LucideIcon::Bot)
                                .size(zpx(13.))
                                .text_color(self.c(self.palette.accent)),
                        )
                    })
                    .child(
                        div()
                            .id(("tab-close", idx))
                            .control(Role::Button, "Close tab")
                            .mouse_only()
                            .size(zpx(18.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(zpx(4.))
                            .text_color(fg_muted)
                            .when(!active, |el| {
                                el.opacity(0.).group_hover(group, |s| s.opacity(1.))
                            })
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab(idx, window, cx);
                            }))
                            .child(Icon::new(LucideIcon::X).size(zpx(13.))),
                    )
                    .children(self.bot_ring(BotSurface::Tab(tab_id), 6.))
                    .context_menu(object_menu::tab_menu(weak.clone(), idx, count)),
            );
        }
        tabs = tabs.child(div().flex_1().h_full().border_b_1().border_color(border));

        h_flex()
            .h(zpx(TAB_BAR_H))
            .flex_shrink_0()
            .bg(self.c(self.palette.bg1))
            .items_center()
            .child(tabs)
            .child(
                h_flex()
                    .h_full()
                    .px_1()
                    .gap_0p5()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .when(!self.closed_tabs.is_empty(), |el| {
                        el.child(
                            self.icon_button(
                                "reopen-tab-btn",
                                LucideIcon::Undo2,
                                "Reopen closed tab",
                                false,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.reopen_closed_tab(window, cx);
                                },
                            )),
                        )
                    })
                    .child(
                        self.icon_button(
                            "new-tab-btn",
                            LucideIcon::Plus,
                            self.tip("New query", "new_tab"),
                            false,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_tab(None, String::new(), window, cx);
                        })),
                    )
                    .child(
                        self.icon_button(
                            "close-tab-btn",
                            LucideIcon::X,
                            self.tip("Close query", "close_tab"),
                            false,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_current(window, cx);
                        })),
                    ),
            )
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.ws.running.is_some();
        let run_elapsed = self
            .ws
            .running
            .as_ref()
            .map(|r| super::query::elapsed_text(r.started.elapsed()))
            .unwrap_or_default();
        let fg_muted = self.c(self.palette.fg_muted);
        let crumb_sep = || {
            Icon::new(LucideIcon::ChevronRight)
                .size(zpx(12.))
                .text_color(fg_muted)
        };
        let title = self
            .tabs
            .get(self.active_tab)
            .map(|t| t.title.clone())
            .unwrap_or_default();
        let crumbs = h_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_small()
            .text_color(fg_muted)
            .child(self.render_connection_picker("tab-connection", false, cx))
            .child(crumb_sep())
            .child(div().text_color(self.c(self.palette.fg1)).child(title))
            .when_some(self.syntax.as_ref(), |el, problem| {
                el.child(
                    h_flex()
                        .ml_3()
                        .gap_1()
                        .items_center()
                        .text_color(self.c(if problem.uncertain {
                            self.palette.fg_muted
                        } else {
                            self.palette.err
                        }))
                        .child(Icon::new(LucideIcon::CircleAlert).size(zpx(13.)))
                        .child(problem.message.clone()),
                )
            });

        let disconnected = matches!(self.ws.conn, super::connect::ConnState::Disconnected(_));
        let in_tx = self.live().is_some_and(|l| l.session.in_transaction());
        let tx_aborted = self.live().is_some_and(|l| l.session.tx_aborted());
        let conn_stripe = self.connection_color(&self.ws.key());
        h_flex()
            .relative()
            .h(zpx(TOOLBAR_H))
            .flex_shrink_0()
            .pl_3()
            .pr_2()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(self.c(self.palette.border))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(zpx(3.))
                    .bg(conn_stripe),
            )
            .child(crumbs)
            .when(disconnected, |el| {
                el.child(
                    self.icon_label_button(
                        "toolbar-reconnect-btn",
                        LucideIcon::RefreshCw,
                        "Reconnect",
                        Btn::Primary,
                    )
                    .tooltip({
                        let tip = self.tip("Reconnect to the server", "reconnect");
                        move |window, cx| Tooltip::new(tip.clone()).build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.reconnect(cx))),
                )
            })
            .when(in_tx, |el| {
                el.child(
                    self.icon_label_button(
                        "tx-commit-btn",
                        LucideIcon::GitCommitHorizontal,
                        "Commit",
                        if tx_aborted || self.ws.access_mode == AccessMode::Read || running {
                            Btn::Disabled
                        } else {
                            Btn::Primary
                        },
                    )
                    .tooltip({
                        let tip = if tx_aborted {
                            gpui_kit::SharedString::from(
                                "Transaction aborted — roll back before continuing",
                            )
                        } else {
                            self.tip("Commit open transaction", "commit_transaction")
                        };
                        move |window, cx| Tooltip::new(tip.clone()).build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.commit_transaction(cx))),
                )
                .child(
                    self.icon_label_button(
                        "tx-rollback-btn",
                        LucideIcon::Undo2,
                        "Rollback",
                        if running { Btn::Disabled } else { Btn::Danger },
                    )
                    .tooltip({
                        let tip = self.tip("Roll back open transaction", "rollback_transaction");
                        move |window, cx| Tooltip::new(tip.clone()).build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.rollback_transaction(cx))),
                )
            })
            .when(running, |el| {
                el.child(
                    self.icon_label_button(
                        "cancel-sql-btn",
                        LucideIcon::Square,
                        "Cancel",
                        Btn::Danger,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_running(cx))),
                )
            })
            .child(
                self.icon_button(
                    "explain-sql-btn",
                    LucideIcon::ListTree,
                    self.tip("Explain", "explain"),
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| this.explain_active_sql(false, cx))),
            )
            .child(
                self.icon_button(
                    "analyze-sql-btn",
                    LucideIcon::Activity,
                    self.tip("Explain Analyze, runs the query", "explain_analyze"),
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| this.explain_active_sql(true, cx))),
            )
            .child(
                self.icon_button(
                    "save-query-btn",
                    LucideIcon::Save,
                    self.tip("Save query", "save_query"),
                    false,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.format_tab_before_save(window, cx);
                    this.save_active_query(cx)
                })),
            )
            .child(
                div()
                    .w(zpx(1.))
                    .h(zpx(16.))
                    .mx_1()
                    .bg(self.c(self.palette.border)),
            )
            .child(
                self.icon_label_button(
                    "run-sql-btn",
                    if running {
                        LucideIcon::LoaderCircle
                    } else {
                        LucideIcon::Play
                    },
                    if running { "Running" } else { "Run" },
                    Btn::Primary,
                )
                .tooltip({
                    let tip = self.tip("Run selection or current statement", "run");
                    move |window, cx| Tooltip::new(tip.clone()).build(window, cx)
                })
                .on_click(cx.listener(|this, _, _, cx| this.run_active_sql(cx))),
            )
            .when(running && !run_elapsed.is_empty(), |el| {
                el.child(
                    div()
                        .text_small()
                        .text_color(self.c(self.palette.fg_muted))
                        .child(run_elapsed.clone()),
                )
            })
            .child(self.render_watch_controls(cx))
    }

    fn result_tab_button(
        &self,
        label: &'static str,
        tab: ResultTab,
        badge: Option<(usize, u32)>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.active_result_tab == tab;
        let fg0 = self.c(self.palette.fg0);
        h_flex()
            .id(("res-tab-btn", tab as usize))
            .control(
                Role::Tab,
                match badge {
                    Some((count, _)) => format!("{label}, {count}"),
                    None => label.to_string(),
                },
            )
            .aria_selected(active)
            .relative()
            .h(zpx(26.))
            .px_3()
            .gap_1p5()
            .items_center()
            .rounded(zpx(13.))
            .cursor_pointer()
            .text_small()
            .font_weight(FontWeight::MEDIUM)
            .when(!active, |el| {
                let hover = self.hover_bg();
                el.text_color(self.c(self.palette.fg_muted))
                    .hover(move |s| s.bg(hover).text_color(fg0))
            })
            .when(active, |el| {
                el.text_color(self.c(self.palette.accent))
                    .bg(self.selected_bg())
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.show_result_tab(tab);
                this.use_bot_surface(BotSurface::ResultTab(tab), cx);
                cx.notify();
            }))
            .children(self.bot_ring(BotSurface::ResultTab(tab), 13.))
            .child(crate::kit::sentence_case(label.into()))
            .when_some(badge, |el, (count, color)| {
                el.child(self.count_badge(count, color))
            })
    }

    fn render_result_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let delegate = self.ws.pane.table.read(cx).delegate();
        let rows = delegate.total_rows();
        let has_results = delegate.active().is_some();
        let results_badge = has_results.then_some((rows, self.palette.accent));
        let messages_badge = self
            .ws
            .pane
            .last_error
            .as_ref()
            .map(|_| (1, self.palette.err));
        let exports_badge = (!self.exports.files.is_empty())
            .then_some((self.exports.files.len(), self.palette.fg_muted));
        h_flex()
            .h(zpx(PANEL_HEADER_H))
            .flex_shrink_0()
            .pl_1()
            .pr_1()
            .bg(self.c(self.palette.bg1))
            .border_b_1()
            .border_color(self.c(self.palette.border))
            .justify_between()
            .items_center()
            .child(
                h_flex()
                    .h_full()
                    .gap_1()
                    .child(self.result_tab_button("RESULTS", ResultTab::Results, results_badge, cx))
                    .child(self.result_tab_button("EXPLAIN", ResultTab::Explain, None, cx))
                    .child(self.result_tab_button("OBJECT", ResultTab::Object, None, cx))
                    .child(self.result_tab_button("HISTORY", ResultTab::History, None, cx))
                    .child(self.result_tab_button(
                        "MESSAGES",
                        ResultTab::Messages,
                        messages_badge,
                        cx,
                    ))
                    .child(self.result_tab_button("psql", ResultTab::Psql, None, cx))
                    .child(self.result_tab_button(
                        "EXPORTS",
                        ResultTab::Exports,
                        exports_badge,
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_0p5()
                    .items_center()
                    .when(
                        self.active_result_tab == ResultTab::Results && has_results,
                        |el| el.child(self.render_result_modes(cx)),
                    )
                    .child(
                        self.icon_label_button(
                            "edit-mode-toggle-btn",
                            LucideIcon::Pencil,
                            if self.ws.pane.edit_mode {
                                format!("Editing ({})", self.ws.pane.staging.change_count())
                            } else {
                                "Edit rows".into()
                            },
                            if self.ws.pane.edit_mode {
                                Btn::Active
                            } else {
                                Btn::Normal
                            },
                        )
                        .h(zpx(24.))
                        .mr_1()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ws.pane.edit_mode = !this.ws.pane.edit_mode;
                            if this.ws.pane.edit_mode {
                                this.ws.pane.result_view.mode = ResultMode::Table;
                            }
                            cx.notify();
                        })),
                    )
                    .child(self.render_results_copy_menu(cx))
                    .child(self.render_results_export_menu(cx))
                    .child(self.render_panel_align_menu(cx))
                    .child(
                        self.icon_button(
                            "maximize-panel-btn",
                            if self.panel_maximized {
                                LucideIcon::Minimize2
                            } else {
                                LucideIcon::Maximize2
                            },
                            self.tip("Maximize or restore panel", "maximize_panel"),
                            self.panel_maximized,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.panel_maximized = !this.panel_maximized;
                            cx.notify();
                        })),
                    )
                    .child(
                        self.icon_button(
                            "close-panel-btn",
                            LucideIcon::X,
                            self.tip("Hide panel", "toggle_panel"),
                            false,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_panel(cx))),
                    ),
            )
    }

    fn render_result_body(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let page = self.render_result_page(cx);
        // A page without rows has no switcher of its own, and pinned results
        // have to stay in reach.
        let delegate = self.ws.pane.table.read(cx).delegate();
        let empty = delegate.active().is_none() && delegate.all_results().next().is_some();
        let editing = self.ws.pane.edit_mode || !self.ws.pane.staging.is_empty();
        if self.active_result_tab != ResultTab::Results || !empty || editing {
            return page;
        }
        v_flex()
            .size_full()
            .child(self.render_result_picker(cx))
            .child(div().flex_1().min_h_0().child(page))
            .into_any_element()
    }

    fn render_result_page(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let scroll = |id: &'static str| div().id(id).size_full().scrolls(id);
        match self.active_result_tab {
            ResultTab::Results
                if self.ws.running_here().is_none()
                    && !self.ws.pane.outcomes.is_empty()
                    && self.ws.pane.table.read(cx).delegate().active().is_none()
                    && self.ws.pane.staging.is_empty() =>
            {
                scroll("outcomes-scroll")
                    .child(self.render_outcomes(cx))
                    .into_any_element()
            }
            ResultTab::Results
                if self.ws.pane.table.read(cx).delegate().active().is_none()
                    && !self.ws.pane.edit_mode
                    && self.ws.pane.staging.is_empty() =>
            {
                if let Some(run) = self.ws.running_here() {
                    let took = super::query::elapsed_text(run.started.elapsed());
                    let title = if took.is_empty() {
                        "Running query…".to_string()
                    } else {
                        format!("Running query… {took}")
                    };
                    let hint = if run.rows == 0 {
                        "Waiting for the first rows".to_string()
                    } else {
                        format!(
                            "{} {}",
                            run.rows,
                            if run.rows == 1 { "row" } else { "rows" }
                        )
                    };
                    self.empty_state(LucideIcon::LoaderCircle, title, hint)
                        .into_any_element()
                } else if self.ws.pane.where_state.base.is_some() {
                    // The filtered query failed: keep the WHERE box to fix it.
                    v_flex()
                        .size_full()
                        .child(self.render_grid_filter_bar(cx))
                        .child(self.empty_state(
                            LucideIcon::Funnel,
                            "No rows to show",
                            "Change or clear the WHERE condition above.",
                        ))
                        .into_any_element()
                } else {
                    self.empty_state(
                        LucideIcon::Table2,
                        "No results yet",
                        match self.keys_for("run") {
                            Some(keys) => format!("Write a query and press {keys} to run it."),
                            None => "Write a query and run it.".to_string(),
                        },
                    )
                    .into_any_element()
                }
            }
            ResultTab::Results
                if self.result_view_state(None).mode != ResultMode::Table
                    && !self.ws.pane.edit_mode
                    && self.ws.pane.staging.is_empty() =>
            {
                let picker = if self.shows_result_picker(cx) {
                    Some(self.render_result_picker(cx).into_any_element())
                } else {
                    None
                };
                let body = match self.active_snapshot(cx) {
                    Some(out) => {
                        self.result_view(None, PANEL_VIEW_SLOT, &out, None, Vec::new(), cx)
                    }
                    None => self
                        .empty_state(
                            LucideIcon::Table2,
                            "This statement returned no rows",
                            "Chart, transpose, statistics and pivot work on results with columns.",
                        )
                        .into_any_element(),
                };
                v_flex()
                    .size_full()
                    .bg(self.c(self.palette.bg0))
                    .children(picker)
                    .child(div().flex_1().min_h_0().child(body))
                    .into_any_element()
            }
            ResultTab::Results => v_flex()
                .size_full()
                .bg(self.c(self.palette.bg0))
                .when(self.shows_result_picker(cx), |el| {
                    el.child(self.render_result_picker(cx))
                })
                .when(
                    self.ws.pane.edit_mode || !self.ws.pane.staging.is_empty(),
                    |el| el.child(self.render_staging_bar(cx)),
                )
                .child(self.render_grid_filter_bar(cx))
                .children(self.render_result_find_bar(cx))
                .child(
                    h_flex()
                        .flex_1()
                        .min_h_0()
                        .child(
                            div().flex_1().min_w_0().h_full().child(
                                DataTable::new(&self.ws.pane.table)
                                    .accessibility_label("Results")
                                    .stripe(true)
                                    .header_row_height(crate::kit::tpx(56.))
                                    // Rows are a fixed height, so they grow with the text.
                                    .when(crate::kit::tpx(1.) != gpui_kit::px(1.), |table| {
                                        table.with_size(gpui_kit::component::Size::Size(
                                            crate::kit::tpx(32.),
                                        ))
                                    }),
                            ),
                        )
                        .when(self.ws.pane.value_panel.open, |el| {
                            el.child(self.render_value_panel(cx))
                        }),
                )
                .into_any_element(),
            ResultTab::Explain => self.render_explain_panel(cx),
            ResultTab::Object => scroll("object-scroll")
                .child(self.render_object_panel(cx))
                .into_any_element(),
            ResultTab::History => scroll("history-scroll")
                .child(self.render_history(cx))
                .into_any_element(),
            ResultTab::Messages => {
                let mut list = v_flex().py_1();
                let border = self.ca(self.palette.border, 0.6);
                let mono = cx.theme().mono_font_family.clone();
                let total = self.messages.len();
                // Newest first, so the latest message is always in view.
                for (idx, message) in self.messages.iter().rev().enumerate() {
                    let orig_idx = total - 1 - idx;
                    let mark = (self.message_marks.len() == total)
                        .then(|| self.message_marks[orig_idx].as_ref())
                        .flatten()
                        .cloned();
                    let lower = message.to_ascii_lowercase();
                    let (icon, color) = if lower.contains("error") || lower.contains("fail") {
                        (LucideIcon::CircleX, self.palette.err)
                    } else if lower.contains("warn") || lower.contains("waiting") {
                        (LucideIcon::TriangleAlert, self.palette.warn)
                    } else {
                        (LucideIcon::Info, self.palette.fg_muted)
                    };
                    let content = if let Some(mark) = mark {
                        let (body, pos_line) = super::params_prompt::split_position_line(message);
                        let valid = self.error_mark_valid(&mark);
                        let pos_label = match pos_line {
                            Some(tail) => {
                                format!("Line {}, column {} ({tail})", mark.line, mark.column)
                            }
                            None => format!("Line {}, column {}", mark.line, mark.column),
                        };
                        let link = if valid {
                            let click_mark = mark.clone();
                            let hover = self.ca(self.palette.accent, 0.14);
                            h_flex()
                                .child(
                                    div()
                                        .id(("msg-error-pos", orig_idx))
                                        .control(Role::Link, format!("Go to {pos_label}"))
                                        .px_1()
                                        .rounded(zpx(4.))
                                        .cursor_pointer()
                                        .text_color(self.c(self.palette.accent))
                                        .hover(move |s| s.bg(hover))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.jump_to_error(&click_mark, window, cx);
                                        }))
                                        .child(pos_label),
                                )
                                .into_any_element()
                        } else {
                            div()
                                .text_color(self.c(self.palette.fg_muted))
                                .child(format!("{pos_label} (text changed)"))
                                .into_any_element()
                        };
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .text_small()
                            .font_family(mono.clone())
                            .child(body.to_string())
                            .child(link)
                            .into_any_element()
                    } else {
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_small()
                            .font_family(mono.clone())
                            .child(message.clone())
                            .into_any_element()
                    };
                    list =
                        list.child(
                            h_flex()
                                .px_3()
                                .py_1()
                                .gap_2()
                                .items_start()
                                .border_b_1()
                                .border_color(border)
                                .when(idx == 0, |el| el.bg(self.ca(self.palette.fg0, 0.03)))
                                .child(div().pt(zpx(2.)).child(
                                    Icon::new(icon).size(zpx(13.)).text_color(self.c(color)),
                                ))
                                .child(content),
                        );
                }
                // Blocked by READ mode is not a mistake in the SQL, so it
                // gets the ways to run it and not the ways to fix it.
                let blocked_bar = self.render_blocked_bar(cx);
                let failed = self.ws.pane.last_error.is_some() && blocked_bar.is_none();
                let jump_mark = self
                    .query_error
                    .as_ref()
                    .filter(|m| self.error_mark_valid(m))
                    .cloned();
                let error_actions = failed.then(|| {
                    let drag_error = crate::drag_drop::ExplorerDrag::QueryError {
                        message: self.ws.pane.last_error.clone().unwrap_or_default(),
                        sql: self.editor.read(cx).value().to_string(),
                    };
                    let drag_palette = self.palette.clone();
                    h_flex()
                        .id("query-error-bar")
                        .px_3()
                        .py_1p5()
                        .gap_1p5()
                        .items_center()
                        .border_b_1()
                        .border_color(self.c(self.palette.border))
                        .bg(self.ca(self.palette.err, 0.05))
                        .cursor_grab()
                        .on_drag(drag_error, move |drag, _, _, cx| {
                            super::drag_drop::drag_preview(
                                drag,
                                LucideIcon::CircleX,
                                &drag_palette,
                                cx,
                            )
                        })
                        .child(
                            Icon::new(LucideIcon::CircleX)
                                .size(zpx(13.))
                                .text_color(self.c(self.palette.err)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(self.muted("The last statement failed.")),
                        )
                        .when_some(jump_mark, |el, mark| {
                            let label = format!("Line {}, col {}", mark.line, mark.column);
                            el.child(self.button("msg-jump-error", label, Btn::Normal).on_click(
                                cx.listener(move |this, _, window, cx| {
                                    this.jump_to_error(&mark, window, cx);
                                }),
                            ))
                        })
                        .child(
                            self.icon_label_button(
                                "msg-explain-error",
                                LucideIcon::Sparkles,
                                "Explain error",
                                Btn::Normal,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    let sql = this.editor.read(cx).value().to_string();
                                    let error = this.ws.pane.last_error.clone().unwrap_or_default();
                                    this.open_assistant(
                                        crate::ext::AgentIntent::ExplainError { sql, error },
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            self.icon_label_button(
                                "msg-fix-query",
                                LucideIcon::Wrench,
                                "Fix query",
                                Btn::Primary,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    let sql = this.editor.read(cx).value().to_string();
                                    let error = this.ws.pane.last_error.clone().unwrap_or_default();
                                    this.open_assistant(
                                        crate::ext::AgentIntent::FixQuery { sql, error },
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                });
                v_flex()
                    .size_full()
                    .children(blocked_bar)
                    .children(error_actions)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(scroll("messages-scroll").child(list)),
                    )
                    .into_any_element()
            }
            ResultTab::Psql => self.render_psql_panel(cx).into_any_element(),
            ResultTab::Exports => self.render_exports_panel(cx),
        }
    }

    /// The Copy dropdown in the results panel header.
    fn render_results_copy_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let button = Button::new("results-copy-menu-btn")
            .ghost()
            .small()
            .icon(Icon::new(LucideIcon::Copy).size(zpx(15.)))
            .label("Copy")
            .tooltip("Copy results as…")
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                for (label, format) in [
                    ("Copy as CSV", CopyFormat::Csv),
                    ("Copy as Markdown", CopyFormat::Markdown),
                    ("Copy as SQL INSERT", CopyFormat::SqlInsert),
                    ("Copy as JSON", CopyFormat::Json),
                    ("Copy as TSV", CopyFormat::Tsv),
                    ("Copy as HTML", CopyFormat::Html),
                ] {
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |app, cx| app.copy_results_as(format, cx));
                    }));
                }
                menu
            });
        div()
            .debug_selector(|| "results-copy-menu-btn".into())
            .child(button)
    }

    /// The Export dropdown in the results panel header.
    fn render_results_export_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        #[derive(Clone, Copy)]
        enum ExportAction {
            Csv,
            Json,
            Xlsx,
            SqlInsert,
            Markdown,
            Html,
        }
        let weak = cx.weak_entity();
        let manage_weak = cx.weak_entity();
        let button = Button::new("results-export-menu-btn")
            .ghost()
            .small()
            .icon(Icon::new(LucideIcon::Download).size(zpx(15.)))
            .label("Export")
            .tooltip("Export results as…")
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                for (label, action) in [
                    ("Export as CSV (.csv)", ExportAction::Csv),
                    ("Export as JSON (.json)", ExportAction::Json),
                    ("Export as Excel (.xlsx)", ExportAction::Xlsx),
                    ("Export as SQL INSERT (.sql)", ExportAction::SqlInsert),
                    ("Export as Markdown (.md)", ExportAction::Markdown),
                    ("Export as HTML (.html)", ExportAction::Html),
                ] {
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |app, cx| match action {
                            ExportAction::Csv => app.export_results(false, cx),
                            ExportAction::Json => app.export_results(true, cx),
                            ExportAction::Xlsx => app.export_results_xlsx(cx),
                            ExportAction::SqlInsert => {
                                app.export_results_as(RowFormat::SqlInsert, cx)
                            }
                            ExportAction::Markdown => {
                                app.export_results_as(RowFormat::Markdown, cx)
                            }
                            ExportAction::Html => app.export_results_as(RowFormat::Html, cx),
                        });
                    }));
                }
                let manage_weak = manage_weak.clone();
                menu.separator()
                    .item(
                        PopupMenuItem::new("Manage exported files…").on_click(move |_, _, cx| {
                            let _ = manage_weak.update(cx, |app, cx| app.open_exports_panel(cx));
                        }),
                    )
            });
        div()
            .debug_selector(|| "results-export-menu-btn".into())
            .child(button)
    }

    /// Table, transpose, chart, statistics and pivot for the panel's rows.
    fn render_result_modes(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.result_view_state(None).mode;
        let mut row = h_flex()
            .gap_0p5()
            .mr_1()
            .pr_1()
            .border_r_1()
            .border_color(self.c(self.palette.border));
        for (mode, id, icon, tip) in [
            (
                ResultMode::Table,
                "panel-mode-table",
                LucideIcon::Table2,
                "Table (editable)",
            ),
            (
                ResultMode::Transpose,
                "panel-mode-transpose",
                LucideIcon::ArrowLeftRight,
                "Transpose: columns as rows",
            ),
            (
                ResultMode::Chart,
                "panel-mode-chart",
                LucideIcon::ChartColumn,
                "Chart",
            ),
            (
                ResultMode::Stats,
                "panel-mode-stats",
                LucideIcon::Sigma,
                "Column statistics",
            ),
            (
                ResultMode::Pivot,
                "panel-mode-pivot",
                LucideIcon::Grid3x3,
                "Pivot table",
            ),
        ] {
            row = row.child(self.icon_button(id, icon, tip, current == mode).on_click(
                cx.listener(move |this, _, _, cx| {
                    if mode != ResultMode::Table
                        && (this.ws.pane.edit_mode || !this.ws.pane.staging.is_empty())
                    {
                        if !this.ws.pane.staging.is_empty() {
                            this.warn("Commit or discard staged edits first.", cx);
                            return;
                        }
                        this.ws.pane.edit_mode = false;
                    }
                    this.ws.pane.result_view.mode = mode;
                    cx.notify();
                }),
            ));
        }
        row
    }

    /// What each statement did, when none of them returned rows.
    fn render_outcomes(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let mut list = v_flex().py_1();
        for outcome in &self.ws.pane.outcomes {
            list = list.child(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(self.ca(self.palette.border, 0.6))
                    .child(
                        Icon::new(LucideIcon::CircleCheck)
                            .size(zpx(14.))
                            .text_color(self.c(self.palette.ok)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_weight(FontWeight::MEDIUM)
                            .child(outcome.summary.clone()),
                    )
                    .child(
                        self.muted(super::toast::sql_preview(&outcome.sql))
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone()),
                    ),
            );
        }
        list
    }

    fn shows_result_picker(&self, cx: &Context<Self>) -> bool {
        let delegate = self.ws.pane.table.read(cx).delegate();
        let sets = delegate.results().len();
        delegate.all_results().any(|set| set.pinned)
            || (sets > 0 && sets + self.ws.pane.outcomes.len() > 1)
    }

    fn render_result_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let delegate = self.ws.pane.table.read(cx).delegate();
        let active = delegate.active().map(|_| delegate.active_index());
        let current = delegate.results().len();
        let sets: Vec<(String, bool)> = delegate
            .all_results()
            .enumerate()
            .map(|(idx, r)| {
                let name = if idx < current {
                    format!("Statement {}", r.statement_index + 1)
                } else {
                    r.ran_at.format("%H:%M:%S").to_string()
                };
                (format!("{name} · {} rows", r.total_rows()), r.pinned)
            })
            .collect();
        let mut row = h_flex()
            .px_2()
            .py_1p5()
            .gap_1()
            .flex_wrap()
            .border_b_1()
            .border_color(self.c(self.palette.border));
        for (idx, (label, pinned)) in sets.into_iter().enumerate() {
            let kind = if Some(idx) == active {
                Btn::Active
            } else {
                Btn::Normal
            };
            let (icon, tip) = match (pinned, idx < current) {
                (false, _) => (LucideIcon::Pin, "Pin: keep this result when you run again"),
                (true, true) => (LucideIcon::PinOff, "Unpin this result"),
                (true, false) => (LucideIcon::PinOff, "Unpin and remove this result"),
            };
            row = row
                .child(
                    self.button(("result-set", idx), label, kind)
                        .on_click(cx.listener(move |this, _, _, cx| this.show_result(idx, cx))),
                )
                .child(
                    self.icon_button(("result-pin", idx), icon, tip, pinned)
                        .debug_selector(move || format!("result-pin-{idx}"))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_result_pin(idx, cx)),
                        ),
                );
        }
        for outcome in &self.ws.pane.outcomes {
            row = row.child(self.muted(format!(
                "Statement {} · {}",
                outcome.statement_index + 1,
                outcome.summary
            )));
        }
        row
    }

    fn render_staging_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let mono = cx.theme().mono_font_family.clone();
        let mut row = h_flex().px_3().py_1().gap_1().items_center();
        match &self.ws.pane.edit_target {
            Some(t) => {
                let keys: Vec<&str> = t.key_columns.iter().map(|(_, n)| n.as_str()).collect();
                row = row.child(self.icon_chip(
                    "edit-target",
                    LucideIcon::Pencil,
                    t.display.clone(),
                    "The table these edits change",
                    self.c(p.warn),
                ));
                row = match &t.rows_blocked {
                    None => row.child(self.icon_chip(
                        "edit-keys",
                        LucideIcon::KeyRound,
                        keys.join(", "),
                        "Rows are matched on these key columns",
                        muted,
                    )),
                    Some(why) => row.child(self.icon_chip(
                        "edit-new-only",
                        LucideIcon::PencilOff,
                        "New rows only".into(),
                        why.clone(),
                        muted,
                    )),
                };
            }
            None => {
                row = row
                    .child(
                        Icon::new(LucideIcon::PencilOff)
                            .size(zpx(13.))
                            .text_color(self.c(p.warn)),
                    )
                    .child(
                        div()
                            .text_small()
                            .text_color(self.c(p.warn))
                            .child(self.ws.pane.edit_blocked.clone()),
                    );
            }
        }
        if self.ws.pane.edit_target.is_some() {
            let changes = self.ws.pane.staging.change_count();
            row = row
                .child(
                    self.icon_button("stage-add-btn", LucideIcon::ListPlus, "Add row", false)
                        .on_click(cx.listener(|this, _, _, cx| this.add_new_row(cx))),
                )
                .child(
                    self.icon_button(
                        "stage-duplicate-btn",
                        LucideIcon::CopyPlus,
                        "Duplicate row",
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.duplicate_selected_row(cx))),
                )
                .child(
                    self.icon_button(
                        "stage-del-btn",
                        LucideIcon::Trash,
                        "Delete this row (or undo)",
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_delete_selected_row(cx))),
                )
                .child(div().flex_1())
                .child(
                    self.icon_button(
                        "stage-discard-btn",
                        LucideIcon::Undo2,
                        "Discard every staged change",
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.discard_staging(cx))),
                )
                .child(
                    self.icon_label_button(
                        "stage-commit-btn",
                        if self.ws.pane.committing {
                            LucideIcon::LoaderCircle
                        } else {
                            LucideIcon::GitCommitHorizontal
                        },
                        if self.ws.pane.committing {
                            "Committing".to_string()
                        } else {
                            format!("Commit {changes}")
                        },
                        if self.ws.access_mode == AccessMode::Read || changes == 0 {
                            Btn::Disabled
                        } else {
                            Btn::Primary
                        },
                    )
                    .tooltip(|window, cx| {
                        Tooltip::new("Write the staged changes in one transaction")
                            .build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.commit_staging(cx))),
                );
        }
        let bar = v_flex()
            .bg(self.c(p.bg1))
            .border_b_1()
            .border_color(self.c(p.border_strong))
            .child(row);
        bar.when_some(self.ws.pane.staging_preview.as_ref(), |el, preview| {
            let mut block = v_flex().px_3().py_1().gap_0p5().bg(self.c(p.bg0));
            for line in preview.lines().take(8) {
                block = block.child(self.sql_line(line, mono.clone()));
            }
            let hidden = preview.lines().count().saturating_sub(8);
            el.child(block.when(hidden > 0, |b| {
                b.child(self.muted(format!("… {hidden} more lines")))
            }))
        })
    }

    fn render_result_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_load_more = self.ws.running.is_none() && self.cut_result(cx).is_some();
        let delegate = self.ws.pane.table.read(cx).delegate();
        let spilled = delegate.active().map_or(0, |r| r.spilled_pages());
        let truncated_at = delegate.active().and_then(|r| r.truncated_at);
        let mut note = format!("Privacy: {:?}", self.env.state_store.privacy());
        if spilled > 0 {
            note.push_str(&format!(" · {spilled} result pages on disk (encrypted)"));
        }
        let summary = match (
            delegate.active().is_none(),
            truncated_at,
            self.ws.pane.last_exec_ms,
        ) {
            (true, _, Some(ms)) if !self.ws.pane.outcomes.is_empty() => {
                match self.ws.pane.outcomes.as_slice() {
                    [only] => format!("{} · {ms} ms", only.summary),
                    many => format!("{} statements · {ms} ms", many.len()),
                }
            }
            (true, _, _) => String::new(),
            (false, limit, _) if delegate.shows_earlier() => {
                let ran_at = delegate.active().map(|set| set.ran_at.format("%H:%M"));
                let rows = match limit {
                    Some(limit) => crate::row_limit::truncated_label(limit),
                    None => format!("{} rows", delegate.total_rows()),
                };
                format!(
                    "{rows} · pinned, from {}",
                    ran_at.map_or(String::new(), |t| t.to_string())
                )
            }
            (false, Some(limit), Some(ms)) => {
                format!("{} · {ms} ms", crate::row_limit::truncated_label(limit))
            }
            (false, Some(limit), None) => crate::row_limit::truncated_label(limit),
            (false, None, Some(ms)) => format!("{} rows · {ms} ms", delegate.total_rows()),
            (false, None, None) => format!("{} rows", delegate.total_rows()),
        };
        let mut summary_row = h_flex().gap_2().items_center().child(self.muted(summary));
        if can_load_more {
            summary_row = summary_row
                .child(
                    self.button("result-load-more", "Load 10× more", Btn::Normal)
                        .h(zpx(20.))
                        .debug_selector(|| "result-load-more".into())
                        .on_click(cx.listener(|this, _, _, cx| this.load_more_result(false, cx))),
                )
                .child(
                    self.button("result-load-all", "Load all", Btn::Normal)
                        .h(zpx(20.))
                        .debug_selector(|| "result-load-all".into())
                        .on_click(cx.listener(|this, _, _, cx| this.load_more_result(true, cx))),
                );
        }
        h_flex()
            .h(zpx(26.))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .bg(self.c(self.palette.bg1))
            .border_t_1()
            .border_color(self.c(self.palette.border))
            .justify_between()
            .items_center()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_color(self.c(self.palette.fg_muted))
                    .child(Icon::new(LucideIcon::Lock).size(zpx(12.)))
                    .child(self.muted(note)),
            )
            .child(summary_row)
    }
}
