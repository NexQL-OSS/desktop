//! The `.pgsql` notebook panel.

use std::collections::VecDeque;
use std::path::Path;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{ActiveTheme as _, h_flex, input::Editor, v_flex};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
    relative,
};
use nexql_hub::PgsqlCell;

use super::query::Origin;
use super::ui::Btn;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, ResultTab};
use crate::notebook::{CellRunStatus, NotebookDocument};

impl NexqlDesktopApp {
    pub(super) fn select_notebook_cell(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(value) = self.notebook.cells.get(index).map(|c| c.cell.value.clone()) else {
            return;
        };
        self.notebook.active_cell = index;
        self.notebook_editor.update(cx, |editor, cx| {
            editor.set_value(value, window, cx);
        });
        cx.notify();
    }

    pub(super) fn run_notebook_cell(&mut self, index: usize, cx: &mut Context<Self>) {
        self.notebook_queue.clear();
        self.start_notebook_cell(index, cx);
    }

    fn start_notebook_cell(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let Some(sql) = self
            .notebook
            .cells
            .get(index)
            .filter(|c| c.is_sql())
            .map(|c| c.cell.value.clone())
        else {
            return false;
        };
        if !self.run(sql, self.access_mode, Origin::Notebook(index), cx) {
            return false;
        }
        self.notebook.cells[index].status = CellRunStatus::Running;
        self.show_result_tab(ResultTab::Results);
        true
    }

    pub(super) fn run_all_notebook_cells(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            self.warn("A query is already running.", cx);
            return;
        }
        for cell in &mut self.notebook.cells {
            cell.status = CellRunStatus::Idle;
        }
        self.notebook_queue = self
            .notebook
            .sql_cells_in_order()
            .into_iter()
            .map(|(index, _)| index)
            .collect::<VecDeque<_>>();
        self.run_next_notebook_cell(cx);
    }

    /// Cells run one at a time; a failure empties the queue.
    pub(super) fn run_next_notebook_cell(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.notebook_queue.pop_front()
            && !self.start_notebook_cell(index, cx)
        {
            self.notebook_queue.clear();
        }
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
        self.workspace_dirty = true;
        self.select_notebook_cell(self.notebook.active_cell, window, cx);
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
        let bg0 = self.c(self.palette.bg0);
        let bg1 = self.c(self.palette.bg1);
        let bg2 = self.c(self.palette.bg2);
        let border = self.c(self.palette.border);
        let accent = self.c(self.palette.accent);
        let ok = self.c(self.palette.ok);
        let err = self.c(self.palette.err);
        let warn = self.c(self.palette.warn);
        let muted = self.c(self.palette.fg_muted);
        let mono = cx.theme().mono_font_family.clone();
        let busy = self.running.is_some();

        let mut cells = v_flex().gap_1().p_2();
        for (idx, cell) in self.notebook.cells.iter().enumerate() {
            let active = idx == self.notebook.active_cell;
            let first = cell
                .cell
                .value
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim()
                .to_string();
            let (status_icon, status_color, status_tip): (LucideIcon, _, String) =
                match &cell.status {
                    CellRunStatus::Idle => (LucideIcon::Circle, muted, "Not run yet".into()),
                    CellRunStatus::Running => (LucideIcon::LoaderCircle, warn, "Running".into()),
                    CellRunStatus::Ok { rows, duration_ms } => (
                        LucideIcon::CircleCheck,
                        ok,
                        format!("Ran: {rows} rows in {duration_ms} ms"),
                    ),
                    CellRunStatus::Error(e) => (
                        LucideIcon::CircleX,
                        err,
                        format!("Failed: {}", e.chars().take(300).collect::<String>()),
                    ),
                };
            let summary: Option<String> = match &cell.status {
                CellRunStatus::Ok { rows, duration_ms } => {
                    let unit = if *rows == 1 { "row" } else { "rows" };
                    Some(format!("{rows} {unit} · {duration_ms} ms"))
                }
                CellRunStatus::Error(e) => {
                    Some(e.lines().next().unwrap_or("").chars().take(48).collect())
                }
                _ => None,
            };
            let failed = matches!(cell.status, CellRunStatus::Error(_));
            let (kind_icon, kind_tip) = if cell.is_sql() {
                (LucideIcon::Code, "SQL cell")
            } else {
                (LucideIcon::StickyNote, "Note cell")
            };
            let preview = if first.is_empty() {
                div()
                    .text_ui()
                    .text_color(muted)
                    .child("(empty)")
                    .into_any_element()
            } else if cell.is_sql() {
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ui()
                    .child(self.sql_line(&first, mono.clone()))
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ui()
                    .child(first.trim_start_matches('#').trim().to_string())
                    .into_any_element()
            };
            let row_id = cell.id.as_u128() as usize;
            cells = cells.child(
                v_flex()
                    .id(("nb-cell-row", row_id))
                    .px_2()
                    .py_1()
                    .gap_0p5()
                    .cursor_pointer()
                    .bg(if active { bg2 } else { bg1 })
                    .border_1()
                    .border_color(if active { accent } else { border })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_notebook_cell(idx, window, cx);
                    }))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .w(px(18.))
                                    .text_small()
                                    .text_color(muted)
                                    .child(format!("{}", idx + 1)),
                            )
                            .child(self.hint_icon(("nb-kind", row_id), kind_icon, kind_tip, muted))
                            .child(preview)
                            .child(self.hint_icon(
                                ("nb-status", row_id),
                                status_icon,
                                status_tip,
                                status_color,
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_0p5()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .pl(px(24.))
                                    .text_small()
                                    .text_color(if failed { err } else { muted })
                                    .children(summary),
                            )
                            .when(cell.is_sql(), |el| {
                                el.child(
                                    self.icon_button_sized(
                                        ("nb-run-cell", idx),
                                        LucideIcon::Play,
                                        "Run cell (Ctrl+Enter)",
                                        false,
                                        22.,
                                        13.,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.run_notebook_cell(idx, cx);
                                        },
                                    )),
                                )
                            })
                            .child(
                                self.icon_button_sized(
                                    ("nb-up-cell", idx),
                                    LucideIcon::ArrowUp,
                                    "Move up",
                                    false,
                                    22.,
                                    13.,
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        if this.running.is_none() {
                                            this.notebook.move_cell_up(idx);
                                            let active = this.notebook.active_cell;
                                            this.select_notebook_cell(active, window, cx);
                                        }
                                    },
                                )),
                            )
                            .child(
                                self.icon_button_sized(
                                    ("nb-down-cell", idx),
                                    LucideIcon::ArrowDown,
                                    "Move down",
                                    false,
                                    22.,
                                    13.,
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        if this.running.is_none() {
                                            this.notebook.move_cell_down(idx);
                                            let active = this.notebook.active_cell;
                                            this.select_notebook_cell(active, window, cx);
                                        }
                                    },
                                )),
                            )
                            .child(
                                self.icon_button_sized(
                                    ("nb-del-cell", idx),
                                    LucideIcon::Trash,
                                    "Delete cell",
                                    false,
                                    22.,
                                    13.,
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        if this.running.is_none() {
                                            this.notebook.delete_cell(idx);
                                            let active = this.notebook.active_cell;
                                            this.select_notebook_cell(active, window, cx);
                                        }
                                    },
                                )),
                            ),
                    ),
            );
        }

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
            .h(px(32.))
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
            .child(
                self.icon_button(
                    "nb-add-sql-btn",
                    LucideIcon::SquareCode,
                    "Add SQL cell",
                    false,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    let idx = this.notebook.add_cell(PgsqlCell::sql("SELECT 1;\n"));
                    this.select_notebook_cell(idx, window, cx);
                })),
            )
            .child(
                self.icon_button(
                    "nb-add-md-btn",
                    LucideIcon::StickyNote,
                    "Add note cell",
                    false,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    let idx = this.notebook.add_cell(PgsqlCell::markdown("## Note\n"));
                    this.select_notebook_cell(idx, window, cx);
                })),
            )
            .child(div().flex_1())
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

        v_flex().size_full().bg(bg0).child(header).child(
            h_flex()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("nb-cells-scroll")
                        .w(px(340.))
                        .h_full()
                        .overflow_y_scroll()
                        .border_r_1()
                        .border_color(border)
                        .child(cells),
                )
                .child(
                    div().flex_1().h_full().child(
                        Editor::new(&self.notebook_editor)
                            .h(relative(1.0))
                            .bordered(false),
                    ),
                ),
        )
    }
}
