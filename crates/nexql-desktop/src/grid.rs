use crate::kit::{tpx, zpx};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_kit::component::table::{Column, TableDelegate, TableState};
use gpui_kit::{
    App, Context, Div, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Stateful, Styled as _, Window, div,
};
use nexql_desktop_engine::{ColumnSchema, EngineError, ResultPage, SpillStore};
use nexql_theme::{ThemePalette, rgba_to_hsla};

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

    fn for_each_row(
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

pub struct ResultGridDelegate {
    cell_menu: Option<CellMenu>,
    results: Vec<ResultSet>,
    active: usize,
    spill: SpillConfig,
    staged_overrides: HashMap<(usize, usize), Option<String>>,
    deleted_rows: HashSet<usize>,
    /// Staged new rows, drawn below the rows that were read.
    new_rows: Vec<NewRow>,
    ok_color: Hsla,
    warn_color: Hsla,
    accent_color: Hsla,
    muted_color: Hsla,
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
            spill,
            staged_overrides: HashMap::new(),
            deleted_rows: HashSet::new(),
            new_rows: Vec::new(),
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
        self.active = 0;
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
        Ok(())
    }

    pub fn push_page(
        &mut self,
        statement_index: usize,
        page: ResultPage,
    ) -> Result<(), EngineError> {
        match self
            .results
            .iter_mut()
            .find(|r| r.statement_index == statement_index)
        {
            Some(set) => set.push_page(page),
            None => Ok(()),
        }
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
            self.clear_staging();
        }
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
        self.new_rows.get(row.checked_sub(self.total_rows())?)
    }

    /// Text of a cell of a new row.
    fn new_cell_text(row: &NewRow, col: usize) -> String {
        let text = match row.get(&col) {
            Some(Some(value)) => one_line(value),
            Some(None) => "NULL".into(),
            None => "default".into(),
        };
        if col == 0 {
            format!("[NEW] {text}")
        } else {
            text
        }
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

/// Collapses a cell to one bounded line.
fn one_line(text: &str) -> String {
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
    fn columns_count(&self, _: &App) -> usize {
        self.schema().len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.total_rows() + self.new_rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let key = format!("col-{col_ix}");
        let Some(col) = self.schema().get(col_ix) else {
            return Column::new(key, "").width(zpx(140.));
        };
        let label = format!("{}  {}", col.name, col.pg_type);
        let mut c = Column::new(key, label).width(zpx(170.));
        if matches!(
            col.pg_type.as_str(),
            "int2" | "int4" | "int8" | "float4" | "float8" | "numeric"
        ) {
            c = c.text_right();
        }
        c
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .text_size(tpx(13.))
            .child(self.column(col_ix, cx).name)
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
        if let Some(row) = self.new_row(row_ix) {
            return Some(Self::new_cell_text(row, col_ix).into());
        }
        self.cell_display(row_ix, col_ix)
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
        let cell = div()
            .text_size(tpx(13.))
            .child(self.cell(row_ix, col_ix))
            .into_any_element();
        match self.cell_menu.clone() {
            // The table claims right-clicks on selectable cells, so the menu
            // sits on the cell's content, which sees the click first.
            Some(menu) => div()
                .id(SharedString::from(format!("cell-{row_ix}-{col_ix}")))
                .size_full()
                .child(cell)
                .context_menu(move |m, window, cx| menu(row_ix, col_ix, m, window, cx))
                .into_any_element(),
            None => cell,
        }
    }
}

impl ResultGridDelegate {
    fn cell(&self, row_ix: usize, col_ix: usize) -> gpui_kit::AnyElement {
        if let Some(row) = self.new_row(row_ix) {
            let el = div()
                .px_1()
                .border_l_2()
                .border_color(self.ok_color)
                .child(Self::new_cell_text(row, col_ix));
            return match row.get(&col_ix) {
                Some(Some(_)) => el.text_color(self.ok_color),
                _ => el.text_color(self.muted_color).italic(),
            }
            .into_any_element();
        }
        let is_deleted = self.deleted_rows.contains(&row_ix);
        if let Some(override_val) = self.staged_overrides.get(&(row_ix, col_ix)) {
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
        let Some((text, is_null)) = self.cell_display(row_ix, col_ix) else {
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
/// `""`, matching PostgreSQL's `COPY ... CSV`.
pub fn export_csv(path: impl AsRef<Path>, set: &ResultSet) -> std::io::Result<usize> {
    let mut writer = create_private(path.as_ref())?;
    for (i, col) in set.schema.iter().enumerate() {
        if i > 0 {
            writer.write_all(b",")?;
        }
        write_csv_field(&mut writer, &col.name)?;
    }
    writer.write_all(b"\n")?;
    let rows = set.for_each_row(|values| {
        for (i, value) in values.iter().enumerate() {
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
pub fn export_json(path: impl AsRef<Path>, set: &ResultSet) -> std::io::Result<usize> {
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
        let object: serde_json::Map<String, serde_json::Value> = keys
            .iter()
            .zip(values)
            .zip(&set.schema)
            .map(|((key, value), col)| (key.clone(), json_value(&col.pg_type, value.as_deref())))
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
pub fn export_xlsx(path: impl AsRef<Path>, set: &ResultSet) -> Result<u64, String> {
    use crate::xlsx_export::SheetItem;

    let store = set.store.borrow();
    let page_count = set.page_starts.len();
    let col_count = set.schema.len();
    let mut stage = 0usize; // 0 = columns, 1..=page_count = pages, page_count+1 = end
    let mut page_err: Option<String> = None;

    let res = crate::xlsx_export::write_file(path.as_ref(), "Results", || {
        if page_err.is_some() {
            return None;
        }
        if stage == 0 {
            stage = 1;
            return Some(SheetItem::Columns(set.schema.clone()));
        }
        let page_ix = stage - 1;
        if page_ix < page_count {
            stage += 1;
            match store.load_page(page_ix) {
                Ok(Some(page)) => {
                    let mut rows = Vec::with_capacity(page.row_count);
                    for r in 0..page.row_count {
                        let vals: Vec<Option<String>> = (0..col_count)
                            .map(|c| page.text_at(r, c).flatten())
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
        assert_eq!(ResultGridDelegate::new_cell_text(first, 0), "[NEW] default");
        assert_eq!(ResultGridDelegate::new_cell_text(first, 1), "NULL");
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
        assert_eq!(export_csv(&csv, set).unwrap(), 2);
        assert_eq!(
            std::fs::read_to_string(&csv).unwrap(),
            "n,note,note\n12345678901234567890.5,\"hello, \"\"world\"\"\",\n,\"\",x\n"
        );

        let json = dir.path().join("out.json");
        export_json(&json, set).unwrap();
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
        assert_eq!(parsed[0]["n"], "12345678901234567890.5");
        assert_eq!(parsed[0]["note"], "hello, \"world\"");
        assert_eq!(parsed[0]["note_2"], serde_json::Value::Null);
        assert_eq!(parsed[1]["note_2"], "x");

        let xlsx = dir.path().join("out.xlsx");
        assert_eq!(export_xlsx(&xlsx, set).unwrap(), 2);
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
}
