use crate::kit::{tpx, zpx};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::{
    App, AppContext as _, Context, Div, Entity, Hsla, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div,
};
use nexql_desktop_engine::{ColumnSchema, EngineError, ResultPage, SpillStore};
use nexql_theme::{ThemePalette, rgba_to_hsla};

use crate::column_layout::{ColumnLayout, SavedColumns};
use crate::staging::NewRow;

/// Longest cell text drawn in the grid. Exports always contain the full value.
const MAX_CELL_CHARS: usize = 300;

/// Where result pages go once they exceed the memory budget.
#[derive(Debug, Clone)]
pub struct SpillConfig {
    pub dir: PathBuf,
    pub budget_bytes: usize,
}

/// The rows returned by one statement.
pub struct ResultSet {
    pub statement_index: usize,
    pub sql: String,
    pub schema: Vec<ColumnSchema>,
    /// First row number of each page.
    page_starts: Vec<usize>,
    total_rows: usize,
    /// When set, reading stopped at this profile `max_rows` limit.
    pub truncated_at: Option<usize>,
    store: RefCell<SpillStore>,
}

impl ResultSet {
    pub fn new(
        statement_index: usize,
        sql: String,
        schema: Vec<ColumnSchema>,
        spill: &SpillConfig,
    ) -> Result<Self, EngineError> {
        Ok(Self {
            statement_index,
            sql,
            schema,
            page_starts: Vec::new(),
            total_rows: 0,
            truncated_at: None,
            store: RefCell::new(SpillStore::new(&spill.dir, spill.budget_bytes, true)?),
        })
    }

    pub fn push_page(&mut self, mut page: ResultPage) -> Result<(), EngineError> {
        page.page_index = self.page_starts.len();
        let rows = page.row_count;
        self.store.get_mut().push_page(page)?;
        self.page_starts.push(self.total_rows);
        self.total_rows += rows;
        Ok(())
    }

    pub fn total_rows(&self) -> usize {
        self.total_rows
    }

    pub fn spilled_pages(&self) -> usize {
        self.store.borrow().spilled_count()
    }

    /// Full server text of a cell. The outer `None` means there is no such
    /// cell, the inner `None` means SQL `NULL`.
    pub fn value(&self, row: usize, col: usize) -> Option<Option<String>> {
        if row >= self.total_rows {
            return None;
        }
        let page_ix = self.page_starts.partition_point(|start| *start <= row) - 1;
        let mut store = self.store.borrow_mut();
        let page = store.page(page_ix).ok().flatten()?;
        page.text_at(row - self.page_starts[page_ix], col)
    }

    pub(crate) fn for_each_row(
        &self,
        mut f: impl FnMut(&[Option<String>]) -> std::io::Result<()>,
    ) -> std::io::Result<usize> {
        let store = self.store.borrow();
        for page_ix in 0..self.page_starts.len() {
            let page = store
                .load_page(page_ix)
                .map_err(std::io::Error::other)?
                .ok_or_else(|| std::io::Error::other("a result page is missing"))?;
            for row in 0..page.row_count {
                let values: Vec<Option<String>> = (0..self.schema.len())
                    .map(|col| page.text_at(row, col).flatten())
                    .collect();
                f(&values)?;
            }
        }
        Ok(self.total_rows)
    }
}

/// Virtualized 2D `TableDelegate` over the result sets of the last run. One
/// result set is shown at a time.
/// Builds the right-click menu of the cell at `(row, column)`.
pub type CellMenu =
    std::rc::Rc<dyn Fn(usize, usize, PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// Identifies a displayed row by where it comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowRef {
    /// A row read from the active result set, by source row index.
    Result(usize),
    /// A staged new row, by its index in `new_rows`.
    New(usize),
}

struct FilterInput {
    input: Entity<InputState>,
    _sub: Subscription,
}

pub struct ResultGridDelegate {
    cell_menu: Option<CellMenu>,
    results: Vec<ResultSet>,
    active: usize,
    /// Columns shown, moved and pinned in the active result.
    layout: ColumnLayout,
    /// The choices of the tab whose results these are.
    saved_columns: Option<SavedColumns>,
    spill: SpillConfig,
    staged_overrides: HashMap<(usize, usize), Option<String>>,
    deleted_rows: HashSet<usize>,
    /// Staged new rows, drawn below the rows that were read.
    new_rows: Vec<NewRow>,
    /// Per-column text filters, keyed by result column index.
    column_filters: HashMap<usize, String>,
    /// Source row indices currently shown, or `None` while no filter is active.
    visible_rows: Option<Vec<usize>>,
    /// Inline filter inputs, created lazily while the grid header renders.
    filter_inputs: HashMap<usize, FilterInput>,
    /// Auto-fitted or custom column widths, keyed by source column index.
    col_widths: HashMap<usize, f32>,
    /// Client-side sort: result column and whether it is descending.
    sort: Option<(usize, bool)>,
    ok_color: Hsla,
    warn_color: Hsla,
    accent_color: Hsla,
    muted_color: Hsla,
}

impl Drop for ResultGridDelegate {
    /// Closing a result tab frees its pages; give that memory back to the OS.
    fn drop(&mut self) {
        if !self.results.is_empty() {
            self.results.clear();
            crate::heap::trim();
        }
    }
}

impl ResultGridDelegate {
    /// Memory kept per result set before rows spill to disk. Applies to the
    /// next result set; open ones keep the budget they started with.
    pub fn set_spill_budget(&mut self, budget_bytes: usize) {
        self.spill.budget_bytes = budget_bytes;
    }

    pub fn empty(palette: &ThemePalette, spill: SpillConfig) -> Self {
        Self {
            cell_menu: None,
            results: Vec::new(),
            active: 0,
            layout: ColumnLayout::default(),
            saved_columns: None,
            spill,
            staged_overrides: HashMap::new(),
            deleted_rows: HashSet::new(),
            new_rows: Vec::new(),
            column_filters: HashMap::new(),
            visible_rows: None,
            filter_inputs: HashMap::new(),
            col_widths: HashMap::new(),
            sort: None,
            ok_color: rgba_to_hsla(palette.ok),
            warn_color: rgba_to_hsla(palette.warn),
            accent_color: rgba_to_hsla(palette.accent),
            muted_color: rgba_to_hsla(palette.fg_muted),
        }
    }

    /// Gives every cell a right-click menu.
    pub fn set_cell_menu(&mut self, menu: CellMenu) {
        self.cell_menu = Some(menu);
    }

    pub fn update_theme(&mut self, palette: &ThemePalette) {
        self.ok_color = rgba_to_hsla(palette.ok);
        self.warn_color = rgba_to_hsla(palette.warn);
        self.accent_color = rgba_to_hsla(palette.accent);
        self.muted_color = rgba_to_hsla(palette.fg_muted);
    }

    pub fn clear(&mut self) {
        self.results.clear();
        crate::heap::trim();
        self.active = 0;
        self.layout = ColumnLayout::default();
        self.col_widths.clear();
        self.sort = None;
        self.reset_column_filters();
        self.clear_staging();
    }

    pub fn begin_result(
        &mut self,
        statement_index: usize,
        sql: String,
        schema: Vec<ColumnSchema>,
    ) -> Result<(), EngineError> {
        let set = ResultSet::new(statement_index, sql, schema, &self.spill)?;
        self.results.push(set);
        if self.results.len() - 1 == self.active {
            self.lay_out_columns();
        }
        Ok(())
    }

    pub fn push_page(
        &mut self,
        statement_index: usize,
        page: ResultPage,
    ) -> Result<(), EngineError> {
        let Some(index) = self
            .results
            .iter()
            .position(|r| r.statement_index == statement_index)
        else {
            return Ok(());
        };
        let is_active = index == self.active;
        if is_active && self.sort.is_some() {
            // A new page can land anywhere in the sorted order.
            self.results[index].push_page(page)?;
            self.rebuild_visible();
            return Ok(());
        }
        let filters = if is_active {
            self.active_filters()
        } else {
            Vec::new()
        };
        let start = self.results[index].total_rows();
        let matched: Vec<usize> = if filters.is_empty() {
            Vec::new()
        } else {
            (0..page.row_count)
                .filter(|&row| page_row_matches(&page, row, &filters))
                .map(|row| start + row)
                .collect()
        };
        self.results[index].push_page(page)?;
        if !filters.is_empty() {
            if self.visible_rows.is_none() && start > 0 {
                self.rebuild_visible();
            } else {
                if self.visible_rows.is_none() {
                    self.visible_rows = Some(Vec::new());
                }
                if let Some(visible) = self.visible_rows.as_mut() {
                    visible.extend(matched);
                }
            }
        }
        Ok(())
    }

    pub fn mark_truncated(&mut self, statement_index: usize, limit: usize) {
        if let Some(set) = self
            .results
            .iter_mut()
            .find(|r| r.statement_index == statement_index)
        {
            set.truncated_at = Some(limit);
        }
    }

    pub fn results(&self) -> &[ResultSet] {
        &self.results
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn set_active(&mut self, index: usize) {
        if index < self.results.len() {
            self.active = index;
            self.lay_out_columns();
            self.sort = None;
            self.reset_column_filters();
            self.clear_staging();
        }
    }

    fn lay_out_columns(&mut self) {
        self.layout = ColumnLayout::new(self.schema(), self.saved_columns.as_ref());
    }

    /// Which columns are shown, and where.
    pub fn layout(&self) -> &ColumnLayout {
        &self.layout
    }

    /// Measures header and up to 200 visible rows to size `source_col`.
    pub fn auto_fit_column(&mut self, source_col: usize) {
        let header_len = self
            .schema()
            .get(source_col)
            .map(|c| c.name.chars().count() + c.pg_type.chars().count() + 2)
            .unwrap_or(8);
        let mut max_chars = header_len;
        let sample = self.visible_rows_count().min(200);
        for r in 0..sample {
            if let Some(src) = self.source_row(r)
                && let Some((s, _)) = self.cell_display(src, source_col)
            {
                max_chars = max_chars.max(s.chars().count().min(60));
            }
        }
        let width = (max_chars as f32 * 8.2 + 28.).clamp(80., 480.);
        self.col_widths.insert(source_col, width);
    }

    /// Auto-fits every column in the active result set.
    pub fn auto_fit_all_columns(&mut self) {
        let count = self.schema().len();
        for col in 0..count {
            self.auto_fit_column(col);
        }
    }

    /// Resets all auto-fitted column widths back to the default.
    pub fn reset_column_widths(&mut self) {
        self.col_widths.clear();
    }

    /// Takes on the column choices of a tab, for its results.
    pub fn set_saved_columns(&mut self, saved: Option<SavedColumns>) {
        self.saved_columns = saved;
        self.lay_out_columns();
    }

    /// The column choices of the tab, those made here included.
    pub fn saved_columns(&self) -> Option<&SavedColumns> {
        self.saved_columns.as_ref()
    }

    /// Changes the layout. Go through [`change_columns`] while the grid is on
    /// screen, so that the selection stays on its column.
    fn change_layout(&mut self, change: impl FnOnce(&mut ColumnLayout)) {
        change(&mut self.layout);
        self.saved_columns = self.layout.save(self.saved_columns.as_ref());
    }

    pub fn active(&self) -> Option<&ResultSet> {
        self.results.get(self.active)
    }

    pub fn schema(&self) -> &[ColumnSchema] {
        self.active().map_or(&[], |r| r.schema.as_slice())
    }

    pub fn total_rows(&self) -> usize {
        self.active().map_or(0, ResultSet::total_rows)
    }

    /// Number of source rows currently displayed, before new rows.
    pub fn visible_old_count(&self) -> usize {
        self.visible_rows
            .as_ref()
            .map_or(self.total_rows(), Vec::len)
    }

    /// Number of rows the grid draws, including staged new rows.
    pub fn visible_rows_count(&self) -> usize {
        self.visible_old_count() + self.new_rows.len()
    }

    /// The source row behind a displayed row.
    pub fn source_row(&self, display_row: usize) -> Option<usize> {
        match &self.visible_rows {
            Some(rows) => rows.get(display_row).copied(),
            None => (display_row < self.total_rows()).then_some(display_row),
        }
    }

    /// Where a displayed row lives among the staged new rows.
    pub fn new_row_index(&self, display_row: usize) -> Option<usize> {
        let index = display_row.checked_sub(self.visible_old_count())?;
        (index < self.new_rows.len()).then_some(index)
    }

    /// What a displayed row stands for.
    pub fn row_ref(&self, display_row: usize) -> Option<RowRef> {
        if let Some(index) = self.new_row_index(display_row) {
            return Some(RowRef::New(index));
        }
        self.source_row(display_row).map(RowRef::Result)
    }

    /// The displayed row for a source or new row, when it is visible.
    pub fn display_row_for(&self, row_ref: RowRef) -> Option<usize> {
        match row_ref {
            RowRef::Result(source) => match &self.visible_rows {
                Some(rows) => rows.iter().position(|&row| row == source),
                None => (source < self.total_rows()).then_some(source),
            },
            RowRef::New(index) => {
                (index < self.new_rows.len()).then_some(self.visible_old_count() + index)
            }
        }
    }

    /// Sets or clears the text filter on a result column and recomputes the
    /// visible rows. Blank text removes the filter.
    pub fn set_column_filter(&mut self, col: usize, text: String) {
        if text.trim().is_empty() {
            self.column_filters.remove(&col);
        } else {
            self.column_filters.insert(col, text);
        }
        self.rebuild_visible();
    }

    /// Drops the filter of one column, and empties its header box.
    pub fn clear_column_filter(&mut self, col: usize) {
        self.column_filters.remove(&col);
        self.filter_inputs.remove(&col);
        self.rebuild_visible();
    }

    pub fn clear_column_filters(&mut self) {
        self.reset_column_filters();
    }

    pub fn column_filter(&self, col: usize) -> Option<&str> {
        self.column_filters.get(&col).map(String::as_str)
    }

    pub fn has_column_filters(&self) -> bool {
        !self.column_filters.is_empty()
    }

    fn reset_column_filters(&mut self) {
        self.column_filters.clear();
        self.filter_inputs.clear();
        self.rebuild_visible();
    }

    /// The active client-side sort: result column and whether it descends.
    pub fn sort(&self) -> Option<(usize, bool)> {
        self.sort
    }

    /// Sorts the shown rows by a column, or restores the server order with
    /// `None`. Staged new rows stay at the bottom.
    pub fn set_sort(&mut self, sort: Option<(usize, bool)>) {
        self.sort = sort.filter(|(col, _)| *col < self.schema().len());
        self.rebuild_visible();
    }

    /// Whether rows are hidden or reordered compared with the server's order.
    #[cfg(test)]
    pub fn is_reordered_or_filtered(&self) -> bool {
        self.visible_rows.is_some()
    }

    /// `(name, filter text)` of every filtered column, in column order.
    pub fn filter_summary(&self) -> Vec<(usize, String, String)> {
        let schema = self.schema();
        let mut out: Vec<(usize, String, String)> = self
            .column_filters
            .iter()
            .map(|(&col, text)| {
                let name = schema
                    .get(col)
                    .map_or_else(|| format!("column {}", col + 1), |c| c.name.clone());
                (col, name, text.clone())
            })
            .collect();
        out.sort_by_key(|(col, _, _)| *col);
        out
    }

    fn active_filters(&self) -> Vec<(usize, String, bool)> {
        let schema = self.schema();
        self.column_filters
            .iter()
            .filter_map(|(&col, text)| {
                let needle = text.trim();
                if needle.is_empty() {
                    return None;
                }
                let is_bool = schema.get(col).is_some_and(|c| c.pg_type == "bool");
                Some((col, needle.to_lowercase(), is_bool))
            })
            .collect()
    }

    fn rebuild_visible(&mut self) {
        let filters = self.active_filters();
        let sort = self.sort;
        if filters.is_empty() && sort.is_none() {
            self.visible_rows = None;
            return;
        }
        let Some(set) = self.results.get(self.active) else {
            self.visible_rows = Some(Vec::new());
            return;
        };
        let numeric = sort.is_some_and(|(col, _)| {
            set.schema
                .get(col)
                .is_some_and(|c| is_numeric_type(&c.pg_type))
        });
        let mut visible: Vec<(usize, Option<String>)> = Vec::new();
        let mut row_ix = 0usize;
        let _ = set.for_each_row(|values| {
            if values_match(values, &filters) {
                let key = sort.and_then(|(col, _)| values.get(col).cloned().flatten());
                visible.push((row_ix, key));
            }
            row_ix += 1;
            Ok(())
        });
        if let Some((_, descending)) = sort {
            visible.sort_by(|(a_row, a), (b_row, b)| {
                let order = compare_keys(a.as_deref(), b.as_deref(), numeric);
                let order = if descending { order.reverse() } else { order };
                order.then(a_row.cmp(b_row))
            });
        }
        self.visible_rows = Some(visible.into_iter().map(|(row, _)| row).collect());
    }

    pub fn value(&self, row: usize, col: usize) -> Option<Option<String>> {
        self.active()?.value(row, col)
    }

    /// Text shown for a cell, and whether it is `NULL`.
    pub fn cell_display(&self, row: usize, col: usize) -> Option<(String, bool)> {
        let value = self.value(row, col)?;
        let is_bool = self.schema().get(col).is_some_and(|c| c.pg_type == "bool");
        Some(match value {
            None => ("NULL".into(), true),
            Some(v) if is_bool => (if v == "t" { "true" } else { "false" }.into(), false),
            Some(v) => (v, false),
        })
    }

    pub fn clear_staging(&mut self) {
        self.staged_overrides.clear();
        self.deleted_rows.clear();
        self.new_rows.clear();
    }

    pub fn set_new_rows(&mut self, rows: Vec<NewRow>) {
        self.new_rows = rows;
    }

    /// The staged new row drawn at `row`. Rows that were read always come
    /// first, so staging never shifts their numbers.
    fn new_row(&self, row: usize) -> Option<&NewRow> {
        self.new_rows.get(self.new_row_index(row)?)
    }

    /// Text of a cell of a new row.
    fn new_cell_text(row: &NewRow, col: usize, first: bool) -> String {
        let text = match row.get(&col) {
            Some(Some(value)) => one_line(value),
            Some(None) => "NULL".into(),
            None => "default".into(),
        };
        if first { format!("[NEW] {text}") } else { text }
    }

    pub fn set_staged_override(&mut self, row: usize, col: usize, val: Option<Option<String>>) {
        match val {
            Some(v) => {
                self.staged_overrides.insert((row, col), v);
            }
            None => {
                self.staged_overrides.remove(&(row, col));
            }
        }
    }

    pub fn set_row_deleted(&mut self, row: usize, deleted: bool) {
        if deleted {
            self.deleted_rows.insert(row);
        } else {
            self.deleted_rows.remove(&row);
        }
    }
}

/// The text `cell_display` would show, borrowed when possible.
fn display_text<'a>(value: Option<&'a str>, is_bool: bool) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;
    match (value, is_bool) {
        (None, _) => Cow::Borrowed("NULL"),
        (Some("t"), true) => Cow::Borrowed("true"),
        (Some(_), true) => Cow::Borrowed("false"),
        (Some(v), false) => Cow::Borrowed(v),
    }
}

fn is_numeric_type(pg_type: &str) -> bool {
    matches!(
        pg_type,
        "int2" | "int4" | "int8" | "float4" | "float8" | "numeric" | "oid"
    )
}

/// Ascending order of two cells; `NULL` sorts last, as in PostgreSQL.
fn compare_keys(a: Option<&str>, b: Option<&str>, numeric: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            if numeric && let (Ok(x), Ok(y)) = (a.parse::<f64>(), b.parse::<f64>()) {
                return x.total_cmp(&y);
            }
            a.cmp(b)
        }
    }
}

fn values_match(values: &[Option<String>], filters: &[(usize, String, bool)]) -> bool {
    filters.iter().all(|(col, needle, is_bool)| {
        let Some(value) = values.get(*col) else {
            return false;
        };
        display_text(value.as_deref(), *is_bool)
            .to_lowercase()
            .contains(needle.as_str())
    })
}

fn page_row_matches(page: &ResultPage, row: usize, filters: &[(usize, String, bool)]) -> bool {
    filters.iter().all(|(col, needle, is_bool)| {
        let Some(value) = page.text_at(row, *col) else {
            return false;
        };
        display_text(value.as_deref(), *is_bool)
            .to_lowercase()
            .contains(needle.as_str())
    })
}

/// Collapses a cell to one bounded line.
pub(crate) fn one_line(text: &str) -> String {
    let mut out: String = text
        .chars()
        .take(MAX_CELL_CHARS)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if text.chars().nth(MAX_CELL_CHARS).is_some() {
        out.push('…');
    }
    out
}

impl TableDelegate for ResultGridDelegate {
    // The table counts columns as they are on screen; everything else in the
    // app counts them as they are in the result.
    fn columns_count(&self, _: &App) -> usize {
        self.layout.shown().len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.visible_rows_count()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let source = self.layout.source(col_ix).unwrap_or(usize::MAX);
        let key = format!("col-{source}");
        let Some(col) = self.schema().get(source) else {
            return Column::new(key, "").width(zpx(140.));
        };
        let label = format!("{}  {}", col.name, col.pg_type);
        let sort = match self.sort {
            Some((c, false)) if c == source => ColumnSort::Ascending,
            Some((c, true)) if c == source => ColumnSort::Descending,
            _ => ColumnSort::Default,
        };
        let width = self.col_widths.get(&source).copied().unwrap_or(170.);
        let mut c = Column::new(key, label).width(zpx(width)).sort(sort);
        if matches!(
            col.pg_type.as_str(),
            "int2" | "int4" | "int8" | "float4" | "float8" | "numeric"
        ) {
            c = c.text_right();
        }
        if self.layout.is_pinned(source) {
            c = c.fixed_left();
        }
        c
    }

    fn move_column(
        &mut self,
        col_ix: usize,
        to_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        // The table cannot be read here; the selection follows afterwards.
        let before = self.layout.clone();
        self.change_layout(|layout| layout.move_shown(col_ix, to_ix));
        let table = cx.entity();
        cx.defer(move |cx| {
            table.update(cx, |table, cx| reselect_column(table, &before, cx));
        });
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        // The table cannot be read while it sorts, so the selected row is
        // looked up with the old order and found again afterwards.
        let Some(source) = self.layout.source(col_ix) else {
            return;
        };
        let old_visible = self.visible_rows.clone();
        let old_count = self.visible_old_count();
        self.set_sort(match sort {
            ColumnSort::Ascending => Some((source, false)),
            ColumnSort::Descending => Some((source, true)),
            ColumnSort::Default => None,
        });
        let table = cx.entity();
        cx.defer(move |cx| {
            table.update(cx, |table, cx| {
                let Some((row, col)) = table.selected_cell() else {
                    return;
                };
                let row_ref = match row.checked_sub(old_count) {
                    Some(new) => Some(RowRef::New(new)),
                    None => match &old_visible {
                        Some(rows) => rows.get(row).copied().map(RowRef::Result),
                        None => Some(RowRef::Result(row)),
                    },
                };
                match row_ref {
                    Some(row_ref) => reselect(table, row_ref, col, cx),
                    None => table.clear_selection(cx),
                }
            });
        });
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let label = self.column(col_ix, cx).name;
        let name = label.clone();
        let source = self.layout.source(col_ix).unwrap_or(col_ix);
        let active = self.column_filter(source).is_some();
        let input = self.ensure_filter_input(source, window, cx);
        let highlight = active.then_some(self.accent_color);
        let mut label_el = div().text_size(tpx(13.)).truncate().child(label);
        if let Some(color) = highlight {
            label_el = label_el.text_color(color);
        }
        let mut input_el = div()
            .w_full()
            .min_w_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .id(("col-filter", source))
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                Input::new(&input)
                    .aria_label(format!("Filter {name}"))
                    .xsmall()
                    .cleanable(true),
            );
        if let Some(color) = highlight {
            input_el = input_el.border_l_2().border_color(color).pl_1();
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap_0p5()
            .min_w_0()
            .child(label_el)
            .child(input_el)
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        div().id(("res-row", row_ix))
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        let col = self.layout.source(col_ix)?;
        if let Some(row) = self.new_row(row_ix) {
            return Some(Self::new_cell_text(row, col, col_ix == 0).into());
        }
        let RowRef::Result(source) = self.row_ref(row_ix)? else {
            return None;
        };
        self.cell_display(source, col)
            .map(|(s, _)| one_line(&s).into())
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        // The table sets its own text size, which ignores zoom and the font
        // setting, so each cell sets the scaled one.
        let Some(col) = self.layout.source(col_ix) else {
            return div().into_any_element();
        };
        let cell = div()
            .text_size(tpx(13.))
            .child(self.cell(row_ix, col, col_ix == 0))
            .into_any_element();
        let drag_cell = self.source_row(row_ix).and_then(|src| {
            let schema = self.schema();
            let col_name = schema.get(col)?.name.clone();
            let value = self
                .value(src, col)
                .flatten()
                .unwrap_or_else(|| "NULL".into());
            let columns: Vec<(String, String)> = schema
                .iter()
                .map(|c| (c.name.clone(), c.pg_type.clone()))
                .collect();
            let values: Vec<Option<String>> = (0..schema.len())
                .map(|c| self.value(src, c).flatten())
                .collect();
            let row_json = crate::row_text::row_json(&columns, &values);
            Some(crate::drag_drop::ExplorerDrag::ResultCell {
                column: col_name,
                value,
                row_json,
                row_num: row_ix + 1,
            })
        });
        let preview = self.source_row(row_ix).and_then(|src| {
            let pg_type = self
                .active()
                .and_then(|r| r.schema.get(col).map(|c| c.pg_type.as_str()))?;
            let raw = self.value(src, col)??;
            cell_hover_preview(&raw, pg_type)
        });
        let accent = self.accent_color;
        let muted = self.muted_color;
        let make_drag_pill = move |drag: &crate::drag_drop::ExplorerDrag,
                                   _: gpui_kit::Point<gpui_kit::Pixels>,
                                   _: &mut Window,
                                   cx: &mut App| {
            let label: SharedString = drag.label().into();
            cx.new(|_| CellDragPreview {
                label,
                accent,
                border: muted,
            })
        };
        let mut wrap = div()
            .id(SharedString::from(format!("cell-{row_ix}-{col}")))
            .size_full()
            .child(cell);
        if let Some(drag) = drag_cell {
            wrap = wrap.on_drag(drag, make_drag_pill);
        }
        if let Some(tip) = preview {
            wrap = wrap.tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
            });
        }
        if let Some(menu) = self.cell_menu.clone() {
            return wrap
                .context_menu(move |m, window, cx| menu(row_ix, col, m, window, cx))
                .into_any_element();
        }
        wrap.into_any_element()
    }
}

struct CellDragPreview {
    label: SharedString,
    accent: Hsla,
    border: Hsla,
}

impl gpui_kit::Render for CellDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(zpx(6.))
            .bg(self.accent)
            .border_1()
            .border_color(self.border)
            .text_size(tpx(12.))
            .text_color(gpui_kit::white())
            .child(self.label.clone())
    }
}

/// Computes compact summary stats for a column's visible values (numeric:
/// count/sum/avg/min/max/nulls; non-numeric: count/unique/nulls).
pub fn column_quick_stats(values: &[Option<String>]) -> Option<String> {
    if values.is_empty() {
        return None;
    }
    let mut nulls = 0usize;
    let mut non_null = Vec::with_capacity(values.len());
    for v in values {
        match v {
            Some(s) => non_null.push(s.as_str()),
            None => nulls += 1,
        }
    }
    if non_null.is_empty() {
        return Some(format!("{nulls} nulls"));
    }
    let mut sum = 0.0f64;
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut all_numeric = true;
    for s in &non_null {
        if let Ok(n) = s.trim().parse::<f64>()
            && n.is_finite()
        {
            sum += n;
            min = min.min(n);
            max = max.max(n);
        } else {
            all_numeric = false;
            break;
        }
    }
    let null_suffix = if nulls > 0 {
        format!(" · {nulls} nulls")
    } else {
        String::new()
    };
    if all_numeric {
        let count = non_null.len();
        let avg = sum / count as f64;
        let fmt = |x: f64| {
            if (x - x.round()).abs() < 1e-9 && x.abs() < 1e15 {
                format!("{}", x.round() as i64)
            } else {
                format!("{x:.2}")
            }
        };
        Some(format!(
            "{count} vals · Sum {} · Avg {} · Min {} · Max {}{null_suffix}",
            fmt(sum),
            fmt(avg),
            fmt(min),
            fmt(max)
        ))
    } else {
        let unique: std::collections::BTreeSet<&str> = non_null.iter().copied().collect();
        Some(format!(
            "{} vals · {} unique{null_suffix}",
            non_null.len(),
            unique.len()
        ))
    }
}

/// Builds an inline hover preview for JSON/JSONB, timestamps (UTC + Local),
/// and UUID cells.
pub fn cell_hover_preview(raw: &str, pg_type: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let ty = pg_type.to_ascii_lowercase();
    if (ty.contains("json") || trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Ok(pretty) = serde_json::to_string_pretty(&val)
    {
        let truncated = if pretty.chars().count() > 400 {
            let s: String = pretty.chars().take(400).collect();
            format!("{s}…")
        } else {
            pretty
        };
        return Some(truncated);
    }
    if ty.contains("timestamp")
        && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed)
    {
        let utc = dt.with_timezone(&chrono::Utc);
        let local = dt.with_timezone(&chrono::Local);
        return Some(format!(
            "UTC: {}\nLocal: {}",
            utc.format("%Y-%m-%d %H:%M:%S UTC"),
            local.format("%Y-%m-%d %H:%M:%S %Z")
        ));
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        let utc = dt.with_timezone(&chrono::Utc);
        let local = dt.with_timezone(&chrono::Local);
        return Some(format!(
            "UTC: {}\nLocal: {}",
            utc.format("%Y-%m-%d %H:%M:%S UTC"),
            local.format("%Y-%m-%d %H:%M:%S %Z")
        ));
    }
    if ty == "uuid"
        && let Ok(id) = uuid::Uuid::parse_str(trimmed)
    {
        return Some(format!("UUID v{}: {id}", id.get_version_num()));
    }
    None
}

impl ResultGridDelegate {
    fn ensure_filter_input(
        &mut self,
        col_ix: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Entity<InputState> {
        if let Some(entry) = self.filter_inputs.get(&col_ix) {
            return entry.input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        let sub = cx.subscribe(&input, move |table, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                let text = input.read(cx).value().to_string();
                refilter(
                    table,
                    |delegate| delegate.set_column_filter(col_ix, text),
                    cx,
                );
            }
        });
        self.filter_inputs.insert(
            col_ix,
            FilterInput {
                input: input.clone(),
                _sub: sub,
            },
        );
        input
    }

    /// `first` marks the leftmost cell, which says when a row is new.
    fn cell(&self, row_ix: usize, col_ix: usize, first: bool) -> gpui_kit::AnyElement {
        if let Some(row) = self.new_row(row_ix) {
            let el = div()
                .px_1()
                .border_l_2()
                .border_color(self.ok_color)
                .child(Self::new_cell_text(row, col_ix, first));
            return match row.get(&col_ix) {
                Some(Some(_)) => el.text_color(self.ok_color),
                _ => el.text_color(self.muted_color).italic(),
            }
            .into_any_element();
        }
        let Some(RowRef::Result(source)) = self.row_ref(row_ix) else {
            return div().into_any_element();
        };
        let is_deleted = self.deleted_rows.contains(&source);
        if let Some(override_val) = self.staged_overrides.get(&(source, col_ix)) {
            let label = match override_val {
                Some(s) => format!("* {}", one_line(s)),
                None => "* NULL".to_string(),
            };
            let mut el = div()
                .px_1()
                .border_l_2()
                .border_color(self.warn_color)
                .text_color(self.warn_color);
            if is_deleted {
                el = el.italic();
            }
            return el.child(label).into_any_element();
        }
        let Some((text, is_null)) = self.cell_display(source, col_ix) else {
            return div().into_any_element();
        };
        let text = one_line(&text);
        if is_deleted {
            return div()
                .px_1()
                .text_color(self.warn_color)
                .italic()
                .child(format!("[DEL] {text}"))
                .into_any_element();
        }
        if is_null {
            return div()
                .text_color(self.muted_color)
                .italic()
                .child("NULL")
                .into_any_element();
        }
        let color = match text.as_str() {
            "true" => Some(self.ok_color),
            "false" => Some(self.warn_color),
            t if t.starts_with('{') || t.starts_with('[') => Some(self.accent_color),
            _ => None,
        };
        match color {
            Some(color) => div().text_color(color).child(text).into_any_element(),
            None => div().child(text).into_any_element(),
        }
    }
}

/// Applies a delegate change and keeps the selected cell on the same source or
/// new row, clearing it when the row is hidden.
pub(crate) fn refilter(
    table: &mut TableState<ResultGridDelegate>,
    change: impl FnOnce(&mut ResultGridDelegate),
    cx: &mut Context<TableState<ResultGridDelegate>>,
) {
    let selected = table
        .selected_cell()
        .and_then(|(row, col)| table.delegate().row_ref(row).map(|row_ref| (row_ref, col)));
    change(table.delegate_mut());
    table.refresh(cx);
    if let Some((row_ref, col)) = selected {
        reselect(table, row_ref, col, cx);
    }
    cx.notify();
}

/// Selects `row_ref` again at its new place, or clears the selection when the
/// row is no longer shown.
fn reselect(
    table: &mut TableState<ResultGridDelegate>,
    row_ref: RowRef,
    col: usize,
    cx: &mut Context<TableState<ResultGridDelegate>>,
) {
    match table.delegate().display_row_for(row_ref) {
        Some(row) => table.set_selected_cell(row, col, cx),
        None => table.clear_selection(cx),
    }
}

/// Changes which columns are shown, moved or pinned, and keeps the selected
/// cell on the same column.
pub(crate) fn change_columns(
    table: &mut TableState<ResultGridDelegate>,
    change: impl FnOnce(&mut ColumnLayout),
    cx: &mut Context<TableState<ResultGridDelegate>>,
) {
    let before = table.delegate().layout.clone();
    table.delegate_mut().change_layout(change);
    table.refresh(cx);
    reselect_column(table, &before, cx);
    cx.notify();
}

fn reselect_column(
    table: &mut TableState<ResultGridDelegate>,
    before: &ColumnLayout,
    cx: &mut Context<TableState<ResultGridDelegate>>,
) {
    let Some((row, col)) = table.selected_cell() else {
        return;
    };
    match before
        .source(col)
        .and_then(|source| table.delegate().layout.place(source))
    {
        Some(place) if place == col => {}
        Some(place) => table.set_selected_cell(row, place, cx),
        None => table.clear_selection(cx),
    }
}

/// Selects the cell of a source column, which is brought back when hidden.
pub(crate) fn select_source_cell(
    table: &mut TableState<ResultGridDelegate>,
    row: usize,
    source: usize,
    cx: &mut Context<TableState<ResultGridDelegate>>,
) {
    if table.delegate().layout.is_hidden(source) {
        change_columns(table, |layout| layout.show(source), cx);
    }
    if let Some(place) = table.delegate().layout.place(source) {
        table.set_selected_cell(row, place, cx);
    }
}

/// Exports hold query results, so only the owner may read them.
fn create_private(path: &Path) -> std::io::Result<BufWriter<File>> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let file = options.open(path)?;
    Ok(BufWriter::new(file))
}

/// Writes a result set as CSV. `NULL` is an empty field and an empty string is
/// `""`, matching PostgreSQL's `COPY ... CSV`. `columns` are the source columns
/// to write, in order.
pub fn export_csv(
    path: impl AsRef<Path>,
    set: &ResultSet,
    columns: &[usize],
) -> std::io::Result<usize> {
    let mut writer = create_private(path.as_ref())?;
    for (i, col) in columns
        .iter()
        .filter_map(|&c| set.schema.get(c))
        .enumerate()
    {
        if i > 0 {
            writer.write_all(b",")?;
        }
        write_csv_field(&mut writer, &col.name)?;
    }
    writer.write_all(b"\n")?;
    let rows = set.for_each_row(|values| {
        for (i, value) in columns.iter().filter_map(|&c| values.get(c)).enumerate() {
            if i > 0 {
                writer.write_all(b",")?;
            }
            if let Some(value) = value {
                write_csv_field(&mut writer, value)?;
            }
        }
        writer.write_all(b"\n")
    })?;
    writer.flush()?;
    Ok(rows)
}

/// Writes a result set as a JSON array. `numeric` stays a string so no digits
/// are lost.
pub fn export_json(
    path: impl AsRef<Path>,
    set: &ResultSet,
    columns: &[usize],
) -> std::io::Result<usize> {
    let mut writer = create_private(path.as_ref())?;
    // Duplicate column names (two "?column?") must not overwrite each other.
    let mut seen: HashMap<&str, usize> = HashMap::new();
    let keys: Vec<String> = set
        .schema
        .iter()
        .map(|c| {
            let n = seen.entry(c.name.as_str()).or_insert(0);
            *n += 1;
            if *n == 1 {
                c.name.clone()
            } else {
                format!("{}_{n}", c.name)
            }
        })
        .collect();

    writer.write_all(b"[\n")?;
    let mut first = true;
    let rows = set.for_each_row(|values| {
        if !first {
            writer.write_all(b",\n")?;
        }
        first = false;
        let object: serde_json::Map<String, serde_json::Value> = columns
            .iter()
            .filter_map(|&c| Some((keys.get(c)?, values.get(c)?, set.schema.get(c)?)))
            .map(|(key, value, col)| (key.clone(), json_value(&col.pg_type, value.as_deref())))
            .collect();
        serde_json::to_writer(&mut writer, &object)?;
        Ok(())
    })?;
    writer.write_all(b"\n]\n")?;
    writer.flush()?;
    Ok(rows)
}

/// Writes a result set as an `.xlsx` workbook, streaming one page at a time
/// with bounded memory. Uses private file permissions (`0o600` on Unix) and
/// respects Excel's row and cell length limits.
pub fn export_xlsx(
    path: impl AsRef<Path>,
    set: &ResultSet,
    columns: &[usize],
) -> Result<u64, String> {
    use crate::xlsx_export::SheetItem;

    let store = set.store.borrow();
    let page_count = set.page_starts.len();
    let mut stage = 0usize; // 0 = columns, 1..=page_count = pages, page_count+1 = end
    let mut page_err: Option<String> = None;

    let res = crate::xlsx_export::write_file(path.as_ref(), "Results", || {
        if page_err.is_some() {
            return None;
        }
        if stage == 0 {
            stage = 1;
            return Some(SheetItem::Columns(
                columns
                    .iter()
                    .filter_map(|&c| set.schema.get(c).cloned())
                    .collect(),
            ));
        }
        let page_ix = stage - 1;
        if page_ix < page_count {
            stage += 1;
            match store.load_page(page_ix) {
                Ok(Some(page)) => {
                    let mut rows = Vec::with_capacity(page.row_count);
                    for r in 0..page.row_count {
                        let vals: Vec<Option<String>> = columns
                            .iter()
                            .map(|&c| page.text_at(r, c).flatten())
                            .collect();
                        rows.push(vals);
                    }
                    return Some(SheetItem::Rows(rows));
                }
                Ok(None) => {
                    page_err = Some("a result page is missing".into());
                    return None;
                }
                Err(e) => {
                    page_err = Some(e.to_string());
                    return None;
                }
            }
        }
        if stage == page_count + 1 {
            stage += 1;
            return Some(SheetItem::End);
        }
        None
    });

    if let Some(err) = page_err {
        return Err(err);
    }
    res
}

fn json_value(pg_type: &str, value: Option<&str>) -> serde_json::Value {
    use serde_json::Value;
    let Some(text) = value else {
        return Value::Null;
    };
    let typed = match pg_type {
        "bool" => Some(Value::Bool(text == "t")),
        "int2" | "int4" | "int8" => text.parse::<i64>().ok().map(Value::from),
        "float4" | "float8" => text
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number),
        "json" | "jsonb" => serde_json::from_str(text).ok(),
        _ => None,
    };
    typed.unwrap_or_else(|| Value::String(text.to_string()))
}

fn write_csv_field(w: &mut impl Write, s: &str) -> std::io::Result<()> {
    if s.is_empty() || s.contains([',', '"', '\n', '\r']) {
        write!(w, "\"{}\"", s.replace('"', "\"\""))
    } else {
        w.write_all(s.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexql_theme::find_theme;

    fn grid(budget_bytes: usize, dir: &Path) -> ResultGridDelegate {
        let palette = ThemePalette::from(find_theme("nexql-sentinel-prod").unwrap());
        ResultGridDelegate::empty(
            &palette,
            SpillConfig {
                dir: dir.to_path_buf(),
                budget_bytes,
            },
        )
    }

    fn page(schema: &[ColumnSchema], rows: &[&[Option<&str>]]) -> ResultPage {
        ResultPage::from_text_rows(
            0,
            schema,
            rows.iter()
                .map(|r| r.iter().map(|v| v.map(str::to_string)).collect())
                .collect(),
        )
    }

    #[test]
    fn result_sets_stay_separate_and_read_across_spilled_pages() {
        let dir = tempfile::tempdir().unwrap();
        // A zero budget sends every page to disk.
        let mut grid = grid(0, dir.path());
        let ids = [
            ColumnSchema::new("id", "int8"),
            ColumnSchema::new("label", "text"),
        ];
        let flags = [ColumnSchema::new("ok", "bool")];
        grid.begin_result(0, "SELECT ...".into(), ids.to_vec())
            .unwrap();
        grid.push_page(
            0,
            page(&ids, &[&[Some("1"), Some("first")], &[Some("2"), None]]),
        )
        .unwrap();
        grid.push_page(0, page(&ids, &[&[Some("3"), Some("third")]]))
            .unwrap();
        grid.begin_result(1, "SELECT ok".into(), flags.to_vec())
            .unwrap();
        grid.push_page(1, page(&flags, &[&[Some("t")]])).unwrap();

        assert_eq!(grid.total_rows(), 3);
        assert_eq!(grid.active().unwrap().spilled_pages(), 2);
        assert_eq!(grid.cell_display(1, 1), Some(("NULL".into(), true)));
        assert_eq!(grid.cell_display(2, 1), Some(("third".into(), false)));
        assert_eq!(grid.cell_display(3, 0), None);

        grid.set_active(1);
        assert_eq!(grid.schema().len(), 1);
        assert_eq!(grid.cell_display(0, 0), Some(("true".into(), false)));
    }

    #[test]
    fn new_rows_come_after_spilled_rows_and_shift_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut grid = grid(0, dir.path());
        let schema = [
            ColumnSchema::new("id", "int8"),
            ColumnSchema::new("label", "text"),
        ];
        grid.begin_result(0, "SELECT ...".into(), schema.to_vec())
            .unwrap();
        grid.push_page(0, page(&schema, &[&[Some("1"), Some("a")]]))
            .unwrap();
        grid.push_page(0, page(&schema, &[&[Some("2"), Some("b")]]))
            .unwrap();
        grid.set_new_rows(vec![[(1, None)].into(), NewRow::new()]);

        assert_eq!(grid.value(1, 1), Some(Some("b".into())));
        assert!(grid.new_row(1).is_none());
        // A new row is not a row of the result.
        assert_eq!(grid.total_rows(), 2);
        assert_eq!(grid.value(2, 1), None);
        let first = grid.new_row(2).unwrap();
        assert_eq!(
            ResultGridDelegate::new_cell_text(first, 0, true),
            "[NEW] default"
        );
        assert_eq!(ResultGridDelegate::new_cell_text(first, 1, false), "NULL");
        assert!(grid.new_row(3).is_some());
        assert!(grid.new_row(4).is_none());
        grid.clear_staging();
        assert!(grid.new_row(2).is_none());
    }

    #[test]
    fn exports_keep_full_values_nulls_and_duplicate_columns() {
        let dir = tempfile::tempdir().unwrap();
        let mut grid = grid(0, &dir.path().join("spill"));
        let schema = [
            ColumnSchema::new("n", "numeric"),
            ColumnSchema::new("note", "text"),
            ColumnSchema::new("note", "text"),
        ];
        grid.begin_result(0, String::new(), schema.to_vec())
            .unwrap();
        grid.push_page(
            0,
            page(
                &schema,
                &[&[
                    Some("12345678901234567890.5"),
                    Some("hello, \"world\""),
                    None,
                ]],
            ),
        )
        .unwrap();
        grid.push_page(0, page(&schema, &[&[None, Some(""), Some("x")]]))
            .unwrap();
        let set = grid.active().unwrap();

        let csv = dir.path().join("out.csv");
        assert_eq!(export_csv(&csv, set, &[0, 1, 2]).unwrap(), 2);
        assert_eq!(
            std::fs::read_to_string(&csv).unwrap(),
            "n,note,note\n12345678901234567890.5,\"hello, \"\"world\"\"\",\n,\"\",x\n"
        );

        let json = dir.path().join("out.json");
        export_json(&json, set, &[0, 1, 2]).unwrap();
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
        assert_eq!(parsed[0]["n"], "12345678901234567890.5");
        assert_eq!(parsed[0]["note"], "hello, \"world\"");
        assert_eq!(parsed[0]["note_2"], serde_json::Value::Null);
        assert_eq!(parsed[1]["note_2"], "x");

        let xlsx = dir.path().join("out.xlsx");
        assert_eq!(export_xlsx(&xlsx, set, &[0, 1, 2]).unwrap(), 2);
        let mut book: calamine::Xlsx<_> = calamine::open_workbook(&xlsx).unwrap();
        use calamine::{Data, Reader as _};
        let range = book.worksheet_range("Results").unwrap();
        // >15-digit numeric stays text so no precision is lost.
        assert_eq!(
            range.get((1, 0)),
            Some(&Data::String("12345678901234567890.5".into()))
        );
        assert!(matches!(range.get((1, 2)), None | Some(Data::Empty)));
    }

    fn filter_grid(dir: &Path) -> (ResultGridDelegate, Vec<ColumnSchema>) {
        let mut grid = grid(0, dir);
        let schema = vec![
            ColumnSchema::new("id", "int8"),
            ColumnSchema::new("label", "text"),
            ColumnSchema::new("ok", "bool"),
        ];
        grid.begin_result(0, "SELECT ...".into(), schema.clone())
            .unwrap();
        grid.push_page(
            0,
            page(
                &schema,
                &[
                    &[Some("1"), Some("red apple"), Some("t")],
                    &[Some("2"), Some("red pear"), Some("f")],
                    &[Some("3"), Some("green apple"), Some("t")],
                    &[Some("4"), None, Some("f")],
                ],
            ),
        )
        .unwrap();
        (grid, schema)
    }

    #[test]
    fn column_filters_map_display_rows_and_clear_back_to_identity() {
        let dir = tempfile::tempdir().unwrap();
        let (mut grid, _) = filter_grid(dir.path());

        assert!(!grid.has_column_filters());
        assert_eq!(grid.visible_old_count(), 4);
        assert_eq!(grid.visible_rows_count(), 4);
        assert_eq!(grid.source_row(2), Some(2));
        assert_eq!(grid.row_ref(2), Some(RowRef::Result(2)));
        assert_eq!(grid.display_row_for(RowRef::Result(2)), Some(2));

        grid.set_column_filter(1, "APPLE".into());
        assert!(grid.has_column_filters());
        assert_eq!(grid.column_filter(1), Some("APPLE"));
        assert_eq!(grid.visible_old_count(), 2);
        assert_eq!(grid.visible_rows_count(), 2);
        assert_eq!(grid.source_row(0), Some(0));
        assert_eq!(grid.source_row(1), Some(2));
        assert_eq!(grid.source_row(2), None);
        assert_eq!(grid.row_ref(0), Some(RowRef::Result(0)));
        assert_eq!(grid.row_ref(1), Some(RowRef::Result(2)));
        assert_eq!(grid.display_row_for(RowRef::Result(2)), Some(1));
        assert_eq!(grid.display_row_for(RowRef::Result(1)), None);
        // Source-indexed values do not move when rows are hidden.
        assert_eq!(grid.cell_display(2, 1), Some(("green apple".into(), false)));
        assert_eq!(grid.cell_display(3, 1), Some(("NULL".into(), true)));

        // NULL displays as "NULL" and matches case-insensitively.
        grid.set_column_filter(1, "null".into());
        assert_eq!(grid.visible_old_count(), 1);
        assert_eq!(grid.source_row(0), Some(3));

        // Booleans filter by their displayed "true"/"false" text.
        grid.set_column_filter(1, String::new());
        assert!(!grid.has_column_filters());
        assert_eq!(grid.visible_old_count(), 4);
        grid.set_column_filter(2, "TRUE".into());
        assert_eq!(grid.visible_old_count(), 2);
        assert_eq!(grid.source_row(0), Some(0));
        assert_eq!(grid.source_row(1), Some(2));
        grid.set_column_filter(2, "false".into());
        assert_eq!(grid.visible_old_count(), 2);
        assert_eq!(grid.source_row(0), Some(1));
        assert_eq!(grid.source_row(1), Some(3));

        // Blank text is not a filter.
        grid.set_column_filter(2, "   ".into());
        assert!(!grid.has_column_filters());
        assert_eq!(grid.visible_rows_count(), 4);
        assert_eq!(grid.source_row(3), Some(3));

        grid.set_column_filter(1, "green".into());
        grid.clear_column_filter(1);
        assert!(!grid.has_column_filters());
        assert_eq!(grid.visible_rows_count(), 4);

        grid.set_column_filter(1, "red".into());
        grid.clear_column_filters();
        assert!(!grid.has_column_filters());
        assert_eq!(grid.visible_rows_count(), 4);
        assert_eq!(grid.source_row(0), Some(0));
    }

    #[test]
    fn column_filters_combine_with_and() {
        let dir = tempfile::tempdir().unwrap();
        let (mut grid, _) = filter_grid(dir.path());

        grid.set_column_filter(1, "red".into());
        grid.set_column_filter(2, "true".into());
        assert_eq!(grid.visible_old_count(), 1);
        assert_eq!(grid.source_row(0), Some(0));

        grid.set_column_filter(2, "false".into());
        assert_eq!(grid.visible_old_count(), 1);
        assert_eq!(grid.source_row(0), Some(1));

        grid.set_column_filter(1, "green".into());
        assert_eq!(grid.visible_old_count(), 0);
        assert_eq!(grid.visible_rows_count(), 0);
        assert_eq!(grid.source_row(0), None);

        grid.clear_column_filter(1);
        assert_eq!(grid.visible_old_count(), 2);
        assert_eq!(grid.source_row(0), Some(1));
        assert_eq!(grid.source_row(1), Some(3));
    }

    #[test]
    fn new_rows_stay_after_filtered_rows_and_keep_their_offset() {
        let dir = tempfile::tempdir().unwrap();
        let (mut grid, _) = filter_grid(dir.path());
        grid.set_new_rows(vec![[(1, Some("first".into()))].into(), NewRow::new()]);

        grid.set_column_filter(1, "green".into());
        assert_eq!(grid.visible_old_count(), 1);
        assert_eq!(grid.visible_rows_count(), 3);
        assert_eq!(grid.source_row(0), Some(2));
        assert_eq!(grid.row_ref(0), Some(RowRef::Result(2)));
        assert_eq!(grid.row_ref(1), Some(RowRef::New(0)));
        assert_eq!(grid.row_ref(2), Some(RowRef::New(1)));
        assert_eq!(grid.new_row_index(0), None);
        assert_eq!(grid.new_row_index(1), Some(0));
        assert_eq!(grid.new_row_index(2), Some(1));
        assert_eq!(grid.source_row(1), None);
        assert_eq!(grid.display_row_for(RowRef::New(0)), Some(1));
        assert_eq!(grid.display_row_for(RowRef::New(1)), Some(2));
        assert_eq!(grid.display_row_for(RowRef::Result(0)), None);
        assert_eq!(
            grid.new_row(1).unwrap().get(&1),
            Some(&Some("first".into()))
        );
        assert!(grid.new_row(2).is_some());

        // When no old row matches, new rows start at the top of the grid.
        grid.set_column_filter(1, "nothing matches".into());
        assert_eq!(grid.visible_old_count(), 0);
        assert_eq!(grid.visible_rows_count(), 2);
        assert_eq!(grid.row_ref(0), Some(RowRef::New(0)));
        assert_eq!(grid.row_ref(1), Some(RowRef::New(1)));
        assert_eq!(grid.new_row_index(0), Some(0));
        assert_eq!(grid.display_row_for(RowRef::New(1)), Some(1));

        grid.clear_column_filter(1);
        assert_eq!(grid.visible_old_count(), 4);
        assert_eq!(grid.visible_rows_count(), 6);
        assert_eq!(grid.row_ref(4), Some(RowRef::New(0)));
        assert_eq!(grid.new_row_index(5), Some(1));
    }

    #[test]
    fn streaming_pages_extend_filtered_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut streamed = grid(0, dir.path());
        let schema = [
            ColumnSchema::new("id", "int8"),
            ColumnSchema::new("label", "text"),
        ];
        streamed
            .begin_result(0, "SELECT ...".into(), schema.to_vec())
            .unwrap();
        streamed
            .push_page(
                0,
                page(
                    &schema,
                    &[&[Some("1"), Some("keep")], &[Some("2"), Some("drop")]],
                ),
            )
            .unwrap();
        streamed.set_column_filter(1, "KEEP".into());
        assert_eq!(streamed.visible_old_count(), 1);
        assert_eq!(streamed.source_row(0), Some(0));

        streamed
            .push_page(
                0,
                page(
                    &schema,
                    &[&[Some("3"), Some("drop")], &[Some("4"), Some("keep two")]],
                ),
            )
            .unwrap();
        assert_eq!(streamed.visible_old_count(), 2);
        assert_eq!(streamed.source_row(0), Some(0));
        assert_eq!(streamed.source_row(1), Some(3));

        // A filter set before any page arrives filters later pages too.
        let mut early = grid(0, dir.path());
        early
            .begin_result(0, "SELECT ...".into(), schema.to_vec())
            .unwrap();
        early.set_column_filter(1, "keep".into());
        early
            .push_page(
                0,
                page(
                    &schema,
                    &[&[Some("1"), Some("drop")], &[Some("2"), Some("keep")]],
                ),
            )
            .unwrap();
        assert_eq!(early.visible_old_count(), 1);
        assert_eq!(early.source_row(0), Some(1));
    }

    #[test]
    fn clearing_results_and_switching_active_drop_filters() {
        let dir = tempfile::tempdir().unwrap();
        let (mut grid, schema) = filter_grid(dir.path());
        grid.set_column_filter(1, "red".into());
        assert!(grid.has_column_filters());

        grid.begin_result(1, "SELECT ...".into(), schema.clone())
            .unwrap();
        grid.push_page(1, page(&schema, &[&[Some("9"), Some("other"), None]]))
            .unwrap();
        grid.set_active(1);
        assert!(!grid.has_column_filters());
        assert_eq!(grid.visible_rows_count(), 1);
        assert_eq!(grid.source_row(0), Some(0));

        grid.set_column_filter(1, "other".into());
        grid.set_active(0);
        assert!(!grid.has_column_filters());
        assert_eq!(grid.visible_rows_count(), 4);
        assert_eq!(grid.source_row(3), Some(3));

        grid.set_column_filter(1, "red".into());
        grid.clear();
        assert!(!grid.has_column_filters());
        assert_eq!(grid.visible_rows_count(), 0);
    }
    #[test]
    fn sorting_orders_rows_with_nulls_last_and_combines_with_filters() {
        let dir = tempfile::tempdir().unwrap();
        let mut grid = grid(0, dir.path());
        let schema = vec![
            ColumnSchema::new("n", "int4"),
            ColumnSchema::new("label", "text"),
        ];
        grid.begin_result(0, "SELECT ...".into(), schema.clone())
            .unwrap();
        grid.push_page(
            0,
            page(
                &schema,
                &[
                    &[Some("10"), Some("b")],
                    &[None, Some("a")],
                    &[Some("9"), Some("c")],
                    &[Some("-1"), Some("b")],
                ],
            ),
        )
        .unwrap();
        // Numbers compare as numbers, not text; NULL comes last.
        grid.set_sort(Some((0, false)));
        assert_eq!(grid.sort(), Some((0, false)));
        let order: Vec<_> = (0..4).map(|r| grid.source_row(r).unwrap()).collect();
        assert_eq!(order, vec![3, 2, 0, 1]);
        // Descending puts NULL first, like PostgreSQL.
        grid.set_sort(Some((0, true)));
        let order: Vec<_> = (0..4).map(|r| grid.source_row(r).unwrap()).collect();
        assert_eq!(order, vec![1, 0, 2, 3]);
        assert_eq!(grid.display_row_for(RowRef::Result(2)), Some(2));

        // Filtering keeps the sort.
        grid.set_column_filter(1, "b".into());
        assert_eq!(grid.visible_old_count(), 2);
        assert_eq!(grid.source_row(0), Some(0));
        assert_eq!(grid.source_row(1), Some(3));
        assert_eq!(
            grid.filter_summary(),
            vec![(1, "label".to_string(), "b".to_string())]
        );

        // Streamed pages land in their sorted place.
        grid.push_page(0, page(&schema, &[&[Some("100"), Some("bb")]]))
            .unwrap();
        let order: Vec<_> = (0..3).map(|r| grid.source_row(r).unwrap()).collect();
        assert_eq!(order, vec![4, 0, 3]);

        // New rows stay at the bottom.
        grid.set_new_rows(vec![NewRow::new()]);
        assert_eq!(grid.row_ref(3), Some(RowRef::New(0)));

        // Back to the server's order.
        grid.clear_column_filters();
        grid.set_sort(None);
        assert!(!grid.is_reordered_or_filtered());
        assert_eq!(grid.source_row(1), Some(1));
        // An unknown column is no sort at all.
        grid.set_sort(Some((9, false)));
        assert_eq!(grid.sort(), None);
    }

    #[test]
    fn a_new_result_drops_the_sort() {
        let dir = tempfile::tempdir().unwrap();
        let (mut grid, _) = filter_grid(dir.path());
        grid.set_sort(Some((1, false)));
        assert!(grid.is_reordered_or_filtered());
        grid.clear();
        assert_eq!(grid.sort(), None);
        assert!(!grid.is_reordered_or_filtered());
    }

    #[test]
    fn staged_edits_deletes_and_new_rows_are_tracked_and_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let mut grid = grid(usize::MAX, dir.path());
        let schema = vec![
            ColumnSchema::new("id", "int8"),
            ColumnSchema::new("ok", "bool"),
        ];
        grid.begin_result(0, "select".into(), schema.clone())
            .unwrap();
        grid.push_page(
            0,
            page(&schema, &[&[Some("1"), Some("t")], &[Some("2"), None]]),
        )
        .unwrap();

        grid.set_spill_budget(4096);
        assert_eq!(grid.spill.budget_bytes, 4096);

        grid.set_staged_override(0, 1, Some(None));
        assert_eq!(grid.staged_overrides.get(&(0, 1)), Some(&None));
        grid.set_staged_override(0, 1, None);
        assert!(!grid.staged_overrides.contains_key(&(0, 1)));

        grid.set_row_deleted(1, true);
        assert!(grid.deleted_rows.contains(&1));
        grid.set_row_deleted(1, false);
        assert!(!grid.deleted_rows.contains(&1));

        let mut new_row = NewRow::new();
        new_row.insert(0, Some("9".into()));
        new_row.insert(1, None);
        grid.set_new_rows(vec![new_row]);
        let staged = grid
            .new_row(2)
            .expect("the staged row is drawn after the read rows");
        assert_eq!(
            ResultGridDelegate::new_cell_text(staged, 0, true),
            "[NEW] 9"
        );
        assert_eq!(ResultGridDelegate::new_cell_text(staged, 1, false), "NULL");
        assert_eq!(
            ResultGridDelegate::new_cell_text(&NewRow::from([(1, Some("x".into()))]), 1, false),
            "x"
        );
        assert_eq!(
            ResultGridDelegate::new_cell_text(&NewRow::new(), 1, false),
            "default"
        );

        grid.set_staged_override(0, 0, Some(Some("5".into())));
        grid.set_row_deleted(0, true);
        grid.clear_staging();
        assert!(grid.staged_overrides.is_empty());
        assert!(grid.deleted_rows.is_empty());
        assert_eq!(grid.new_rows.len(), 0);
    }

    #[test]
    fn cells_show_null_and_booleans_as_words() {
        let dir = tempfile::tempdir().unwrap();
        let mut grid = grid(usize::MAX, dir.path());
        let schema = vec![
            ColumnSchema::new("id", "int8"),
            ColumnSchema::new("ok", "bool"),
        ];
        grid.begin_result(0, "select".into(), schema.clone())
            .unwrap();
        grid.push_page(
            0,
            page(&schema, &[&[Some("7"), Some("f")], &[None, Some("t")]]),
        )
        .unwrap();
        assert_eq!(grid.cell_display(0, 0), Some(("7".into(), false)));
        assert_eq!(grid.cell_display(0, 1), Some(("false".into(), false)));
        assert_eq!(grid.cell_display(1, 0), Some(("NULL".into(), true)));
        assert_eq!(grid.cell_display(1, 1), Some(("true".into(), false)));
        assert_eq!(grid.cell_display(9, 0), None);

        assert_eq!(display_text(None, false), "NULL");
        assert_eq!(display_text(Some("t"), true), "true");
        assert_eq!(display_text(Some("x"), true), "false");
        assert_eq!(display_text(Some("plain"), false), "plain");
    }

    #[test]
    fn sort_keys_put_nulls_last_and_compare_numbers_by_value() {
        use std::cmp::Ordering::*;
        assert_eq!(compare_keys(None, None, false), Equal);
        assert_eq!(compare_keys(None, Some("a"), false), Greater);
        assert_eq!(compare_keys(Some("a"), None, false), Less);
        assert_eq!(compare_keys(Some("10"), Some("9"), true), Greater);
        assert_eq!(compare_keys(Some("10"), Some("9"), false), Less);
        // Text that is not a number falls back to string order.
        assert_eq!(compare_keys(Some("x10"), Some("9"), true), Greater);
        assert!(is_numeric_type("numeric") && !is_numeric_type("text"));
    }

    #[test]
    fn column_filters_match_display_text_and_long_cells_are_cut() {
        let schema = vec![
            ColumnSchema::new("name", "text"),
            ColumnSchema::new("ok", "bool"),
        ];
        let rows = page(&schema, &[&[Some("Alice"), Some("t")], &[None, Some("f")]]);
        let text_filter = [(0usize, "ali".to_string(), false)];
        assert!(page_row_matches(&rows, 0, &text_filter));
        assert!(!page_row_matches(&rows, 1, &text_filter));
        let bool_filter = [(1usize, "false".to_string(), true)];
        assert!(page_row_matches(&rows, 1, &bool_filter));
        let missing_column = [(7usize, "x".to_string(), false)];
        assert!(!page_row_matches(&rows, 0, &missing_column));

        let values = vec![Some("Bob".to_string()), None];
        assert!(values_match(&values, &[(0, "o".into(), false)]));
        assert!(!values_match(&values, &[(5, "o".into(), false)]));

        let long = "x".repeat(MAX_CELL_CHARS + 3);
        let cut = one_line(&long);
        assert_eq!(cut.chars().count(), MAX_CELL_CHARS + 1);
        assert!(cut.ends_with('…'));
        assert_eq!(one_line("a\tb\nc"), "a b c");
        assert_eq!(one_line("short"), "short");
    }

    #[test]
    fn json_values_keep_numbers_booleans_and_json_typed() {
        assert_eq!(json_value("bool", Some("t")), serde_json::Value::Bool(true));
        assert_eq!(json_value("int8", Some("42")), serde_json::json!(42));
        assert_eq!(json_value("int8", Some("4x")), serde_json::json!("4x"));
        assert_eq!(json_value("float8", Some("1.5")), serde_json::json!(1.5));
        assert_eq!(json_value("float8", Some("NaN")), serde_json::json!("NaN"));
        assert_eq!(
            json_value("jsonb", Some("{\"a\":1}")),
            serde_json::json!({"a": 1})
        );
        assert_eq!(json_value("text", None), serde_json::Value::Null);
        assert_eq!(json_value("text", Some("hi")), serde_json::json!("hi"));
    }

    #[test]
    fn xlsx_export_writes_the_active_result() {
        let dir = tempfile::tempdir().unwrap();
        let mut grid = grid(usize::MAX, dir.path());
        let schema = vec![
            ColumnSchema::new("id", "int8"),
            ColumnSchema::new("label", "text"),
        ];
        grid.begin_result(0, "select".into(), schema.clone())
            .unwrap();
        grid.push_page(
            0,
            page(&schema, &[&[Some("1"), Some("one")], &[Some("2"), None]]),
        )
        .unwrap();
        let path = dir.path().join("out.xlsx");
        let written = export_xlsx(&path, &grid.results()[0], &[0, 1]).unwrap();
        assert_eq!(written, 2);
        assert!(std::fs::metadata(&path).unwrap().len() > 0);
    }
}
