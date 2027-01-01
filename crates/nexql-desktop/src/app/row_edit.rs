//! New rows in the results grid: adding, duplicating and removing them. They
//! stay in the staging buffer like other edits until they are committed.

use gpui_kit::{App, Context};

use super::NexqlDesktopApp;
use super::conn_workspace::Workspace;
use super::result_view::ResultMode;
use crate::grid::{RowRef, select_source_cell};
use crate::staging::{NewRow, duplicate_cells};

impl Workspace {
    /// The place among the staged new rows of grid row `row`, when it is one.
    /// New rows are drawn below the rows that were read.
    pub(super) fn new_row_index(&self, row: usize, cx: &App) -> Option<usize> {
        self.pane.table.read(cx).delegate().new_row_index(row)
    }

    /// What a cell holds now, staged changes included. The outer `None` means
    /// there is no such cell, or a new row leaves it to the server.
    pub(super) fn cell_value(&self, row: usize, col: usize, cx: &App) -> Option<Option<String>> {
        let delegate = self.pane.table.read(cx).delegate();
        match delegate.row_ref(row)? {
            RowRef::New(index) => self.pane.staging.new_rows().get(index)?.get(&col).cloned(),
            RowRef::Result(source) => match self.pane.staging.staged_value(source, col) {
                Some(staged) => Some(staged.clone()),
                None => delegate.value(source, col),
            },
        }
    }
}

impl NexqlDesktopApp {
    /// Whether rows can be staged now; says why when they cannot. A commit
    /// clears what is staged when it ends, so nothing may join it late.
    pub(super) fn can_stage(&mut self, cx: &mut Context<Self>) -> bool {
        if self.ws.pane.edit_target.is_none() {
            let why = self.ws.pane.edit_blocked.clone();
            self.warn(why, cx);
            return false;
        }
        if self.ws.pane.committing {
            self.warn("Wait for the commit to finish.", cx);
            return false;
        }
        true
    }

    pub(super) fn add_new_row(&mut self, cx: &mut Context<Self>) {
        self.stage_new_row(NewRow::new(), cx);
    }

    /// Adds a copy of the selected row, as it is shown now.
    pub(super) fn duplicate_selected_row(&mut self, cx: &mut Context<Self>) {
        let Some((row, _)) = self.ws.pane.selected_cell else {
            self.warn("Select a cell on the row first.", cx);
            return;
        };
        let Some(target) = &self.ws.pane.edit_target else {
            let why = self.ws.pane.edit_blocked.clone();
            self.warn(why, cx);
            return;
        };
        let cells = duplicate_cells(target, |col| self.ws.cell_value(row, col, cx));
        self.stage_new_row(cells, cx);
    }

    fn stage_new_row(&mut self, cells: NewRow, cx: &mut Context<Self>) {
        if !self.can_stage(cx) {
            return;
        }
        // Rows still arriving would push the new row down.
        if self.ws.running_here().is_some() {
            self.warn("Wait for the running query to finish.", cx);
            return;
        }
        let Some(target) = &self.ws.pane.edit_target else {
            return;
        };
        // Start where the person most likely has to type: a copied key, which
        // has to change, or else the first cell that can be set.
        let copied_key = target
            .key_columns
            .iter()
            .map(|(col, _)| *col)
            .find(|col| cells.contains_key(col));
        let first = || {
            target
                .columns
                .keys()
                .copied()
                .find(|col| !target.locked.contains(col) && !target.key_defaults.contains(col))
        };
        let col = copied_key.or_else(first).unwrap_or(0);

        let index = self.ws.pane.staging.add_row(cells);
        self.ws.pane.edit_mode = true;
        self.ws.pane.result_view.mode = ResultMode::Table;
        self.new_rows_changed(cx);
        let row = self.ws.pane.table.read(cx).delegate().visible_old_count() + index;
        self.ws.pane.selected_cell = Some((row, col));
        self.ws.pane.table.update(cx, |table, cx| {
            // Its event loads the cell into the value box.
            select_source_cell(table, row, col, cx);
            table.scroll_to_row(row, cx);
        });
    }

    /// Sets a cell of a new row, or leaves it to the server with `None`.
    pub(super) fn stage_new_cell(
        &mut self,
        index: usize,
        col: usize,
        value: Option<Option<String>>,
        cx: &mut Context<Self>,
    ) {
        self.ws.pane.staging.set_new_cell(index, col, value);
        self.new_rows_changed(cx);
    }

    /// Leaves the selected cell of a new row to the server's default.
    pub(super) fn use_default_for_selected_cell(&mut self, cx: &mut Context<Self>) {
        if !self.can_stage(cx) {
            return;
        }
        let selected = self
            .ws
            .pane
            .selected_cell
            .and_then(|(row, col)| Some((self.ws.new_row_index(row, cx)?, col)));
        match selected {
            Some((index, col)) => self.stage_new_cell(index, col, None, cx),
            None => self.warn("Select a cell of a new row first.", cx),
        }
    }

    pub(super) fn remove_new_row(&mut self, index: usize, cx: &mut Context<Self>) {
        self.ws.pane.staging.remove_new_row(index);
        // The rows below moved up, so the selection would name another one.
        self.ws.pane.selected_cell = None;
        self.ws
            .pane
            .table
            .update(cx, |table, cx| table.clear_selection(cx));
        self.new_rows_changed(cx);
    }

    /// Shows the staged new rows in the grid and in the SQL preview.
    fn new_rows_changed(&mut self, cx: &mut Context<Self>) {
        let rows = self.ws.pane.staging.new_rows().to_vec();
        self.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().set_new_rows(rows);
            cx.notify();
        });
        self.refresh_staging_preview(cx);
        cx.notify();
    }
}
