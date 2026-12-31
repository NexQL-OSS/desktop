use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nexql_hub::{PgsqlCell, PgsqlNotebook};
use serde_json::Value;
use uuid::Uuid;

use crate::result_analysis::{ColumnKind, column_kinds};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellRunStatus {
    Idle,
    Running,
    Ok { rows: usize, duration_ms: u128 },
    Error(String),
}

/// The first rows of a cell's last result, shown under the cell and charted,
/// transposed and summed from there. Kept in memory only: outputs are never
/// written to the `.pgsql` file (ADR-006).
#[derive(Debug, Clone, PartialEq)]
pub struct CellOutput {
    pub columns: Vec<String>,
    /// PostgreSQL type names, empty where unknown.
    pub types: Vec<String>,
    pub kinds: Vec<ColumnKind>,
    pub rows: Vec<Vec<Option<String>>>,
    /// Rows the statement returned; `rows` holds the first `OUTPUT_ROWS`.
    pub total: usize,
    /// When set, the statement stopped at this many rows.
    pub truncated_at: Option<usize>,
    /// The statement that returned the rows, for `INSERT` exports.
    pub sql: String,
}

impl CellOutput {
    pub fn new(
        columns: Vec<String>,
        types: Vec<String>,
        rows: Vec<Vec<Option<String>>>,
        total: usize,
        sql: String,
    ) -> Self {
        let kinds = column_kinds(&types, columns.len(), &rows);
        Self {
            columns,
            types,
            kinds,
            rows,
            total,
            truncated_at: None,
            sql,
        }
    }

    /// The same rows with only `columns`, in that order.
    pub fn with_columns(&self, columns: &[usize]) -> Self {
        let pick = |from: &[String]| -> Vec<String> {
            columns
                .iter()
                .map(|&c| from.get(c).cloned().unwrap_or_default())
                .collect()
        };
        Self {
            columns: pick(&self.columns),
            types: pick(&self.types),
            kinds: columns.iter().map(|&c| self.kinds[c]).collect(),
            rows: self
                .rows
                .iter()
                .map(|row| columns.iter().map(|&c| row[c].clone()).collect())
                .collect(),
            total: self.total,
            truncated_at: self.truncated_at,
            sql: self.sql.clone(),
        }
    }

    /// Not every row the statement returned is here.
    pub fn partial(&self) -> bool {
        self.rows.len() < self.total
    }
}

/// Rows kept for a cell's output: enough to chart and sum, small enough to
/// hold for every cell.
pub const OUTPUT_ROWS: usize = 2_000;

#[derive(Debug, Clone)]
pub struct NotebookCellRuntime {
    pub id: Uuid,
    pub cell: PgsqlCell,
    pub status: CellRunStatus,
    pub output: Option<CellOutput>,
    /// The order of the last run, shown as `[n]` the way VS Code does.
    pub exec: Option<u32>,
}

impl NotebookCellRuntime {
    pub fn new(cell: PgsqlCell) -> Self {
        Self {
            id: Uuid::new_v4(),
            cell,
            status: CellRunStatus::Idle,
            output: None,
            exec: None,
        }
    }

    pub fn is_markdown(&self) -> bool {
        self.cell.kind == "markdown"
    }

    pub fn is_sql(&self) -> bool {
        self.cell.kind == "sql"
    }
}

#[derive(Debug, Clone)]
pub struct NotebookDocument {
    pub title: String,
    pub path: Option<PathBuf>,
    pub cells: Vec<NotebookCellRuntime>,
    pub active_cell: usize,
    pub metadata: BTreeMap<String, Value>,
    pub nexql_desktop: Option<Value>,
    pub extra: BTreeMap<String, Value>,
    /// Runs so far, for each cell's `[n]`.
    pub runs: u32,
}

impl NotebookDocument {
    /// Creates an in-memory scratch `.pgsql` notebook with Markdown + SQL cells.
    pub fn new_scratch() -> Self {
        let runtime = NotebookCellRuntime::new;
        Self {
            title: "scratch.pgsql".into(),
            path: None,
            cells: vec![
                runtime(PgsqlCell::markdown(
                    "# NexQL Scratch Notebook\nInspect cluster health and active queries.",
                )),
                runtime(PgsqlCell::sql(
                    "SELECT current_database() AS db,\n       current_user AS role,\n       pg_postmaster_start_time() AS started_at;",
                )),
                runtime(PgsqlCell::sql(
                    "SELECT datname, numbackends, xact_commit, xact_rollback\nFROM pg_stat_database\nORDER BY numbackends DESC\nLIMIT 10;",
                )),
            ],
            active_cell: 1,
            metadata: BTreeMap::new(),
            nexql_desktop: None,
            extra: BTreeMap::new(),
            runs: 0,
        }
    }

    pub fn from_pgsql_str(title: impl Into<String>, raw: &str) -> Result<Self, String> {
        let parsed = PgsqlNotebook::from_json_str_sanitized(raw).map_err(|e| e.to_string())?;
        let cells: Vec<NotebookCellRuntime> = parsed
            .cells
            .into_iter()
            .map(NotebookCellRuntime::new)
            .collect();
        let active_cell = cells
            .iter()
            .position(NotebookCellRuntime::is_sql)
            .unwrap_or(0);
        Ok(Self {
            title: title.into(),
            path: None,
            cells,
            active_cell,
            metadata: parsed.metadata,
            nexql_desktop: parsed.nexql_desktop,
            extra: parsed.extra,
            runs: 0,
        })
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let raw =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let title = path.file_name().map_or_else(
            || "notebook.pgsql".to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let mut doc = Self::from_pgsql_str(title, &raw)?;
        doc.path = Some(path.to_path_buf());
        Ok(doc)
    }

    pub fn to_pgsql_string_sanitized(&self) -> Result<String, String> {
        let nb = PgsqlNotebook {
            cells: self.cells.iter().map(|c| c.cell.clone()).collect(),
            metadata: self.metadata.clone(),
            nexql_desktop: self.nexql_desktop.clone(),
            extra: self.extra.clone(),
        };
        nb.to_json_string_sanitized().map_err(|e| e.to_string())
    }

    pub fn active_cell(&self) -> Option<&NotebookCellRuntime> {
        self.cells.get(self.active_cell)
    }

    #[cfg(test)]
    pub fn add_cell(&mut self, cell: PgsqlCell) -> usize {
        self.insert_cell(self.cells.len(), cell)
    }

    /// Puts `cell` at `at` (clamped) and makes it the active cell.
    pub fn insert_cell(&mut self, at: usize, cell: PgsqlCell) -> usize {
        let at = at.min(self.cells.len());
        self.cells.insert(at, NotebookCellRuntime::new(cell));
        self.active_cell = at;
        at
    }

    /// Turns cell `idx` into a note or a SQL cell, keeping its text. Its
    /// output goes, since a note has none.
    pub fn set_kind(&mut self, idx: usize, markdown: bool) {
        let Some(c) = self.cells.get_mut(idx) else {
            return;
        };
        let kind = if markdown { "markdown" } else { "sql" };
        if c.cell.kind == kind {
            return;
        }
        c.cell.kind = kind.into();
        c.cell.language = kind.into();
        c.status = CellRunStatus::Idle;
        c.output = None;
        c.exec = None;
    }

    pub fn index_of(&self, id: Uuid) -> Option<usize> {
        self.cells.iter().position(|c| c.id == id)
    }

    /// The whole notebook as one SQL text (see `notebook_text`).
    pub fn to_text(&self) -> String {
        crate::notebook_text::join(
            self.cells
                .iter()
                .map(|c| (c.is_markdown(), c.cell.value.as_str())),
        )
    }

    /// Takes the cells from the plain-SQL view. A cell in the same place
    /// and of the same kind keeps its id, metadata and fields from other
    /// tools, and its output while its text is unchanged.
    pub fn apply_text(&mut self, text: &str) {
        let parsed = crate::notebook_text::split(text);
        let mut cells = Vec::with_capacity(parsed.len().max(1));
        for (i, t) in parsed.into_iter().enumerate() {
            let kind = if t.markdown { "markdown" } else { "sql" };
            match self.cells.get(i) {
                Some(old) if old.cell.kind == kind => {
                    let mut kept = old.clone();
                    if kept.cell.value != t.value {
                        kept.cell.value = t.value;
                        kept.status = CellRunStatus::Idle;
                        kept.output = None;
                    }
                    cells.push(kept);
                }
                _ => cells.push(NotebookCellRuntime::new(if t.markdown {
                    PgsqlCell::markdown(t.value)
                } else {
                    PgsqlCell::sql(t.value)
                })),
            }
        }
        if cells.is_empty() {
            cells.push(NotebookCellRuntime::new(PgsqlCell::sql("")));
        }
        self.cells = cells;
        self.active_cell = self.active_cell.min(self.cells.len() - 1);
    }

    pub fn delete_cell(&mut self, idx: usize) {
        if self.cells.len() <= 1 || idx >= self.cells.len() {
            return;
        }
        self.cells.remove(idx);
        if self.active_cell >= self.cells.len() {
            self.active_cell = self.cells.len() - 1;
        }
    }

    pub fn move_cell_up(&mut self, idx: usize) {
        if idx == 0 || idx >= self.cells.len() {
            return;
        }
        self.cells.swap(idx, idx - 1);
        if self.active_cell == idx {
            self.active_cell = idx - 1;
        } else if self.active_cell == idx - 1 {
            self.active_cell = idx;
        }
    }

    pub fn move_cell_down(&mut self, idx: usize) {
        if idx + 1 >= self.cells.len() {
            return;
        }
        self.cells.swap(idx, idx + 1);
        if self.active_cell == idx {
            self.active_cell = idx + 1;
        } else if self.active_cell == idx + 1 {
            self.active_cell = idx;
        }
    }

    pub fn update_cell_value(&mut self, idx: usize, val: String) {
        if let Some(cell) = self.cells.get_mut(idx) {
            cell.cell.value = val;
        }
    }

    pub fn sql_cells_in_order(&self) -> Vec<(usize, String)> {
        self.cells
            .iter()
            .enumerate()
            .filter(|(_, c)| c.is_sql())
            .filter(|(_, c)| !c.cell.value.trim().is_empty())
            .map(|(i, c)| (i, c.cell.value.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notebook_round_trip_preserves_cells_and_strips_secrets() {
        let fixture = include_str!("../../../interop-fixtures/sample.pgsql");
        let doc = NotebookDocument::from_pgsql_str("sample.pgsql", fixture).unwrap();
        assert_eq!(doc.cells.len(), 2);
        assert!(!doc.metadata.contains_key("password"));
        assert!(!doc.metadata.contains_key("username"));

        let serialized = doc.to_pgsql_string_sanitized().unwrap();
        assert!(!serialized.contains("SUPER_SECRET_PASSWORD"));
        assert!(!serialized.contains("SHOULD_BE_STRIPPED"));

        let reparsed = NotebookDocument::from_pgsql_str("sample.pgsql", &serialized).unwrap();
        assert_eq!(reparsed.cells.len(), 2);
        assert_eq!(reparsed.sql_cells_in_order().len(), 1);
    }

    #[test]
    fn new_cells_use_the_kinds_the_extension_reads() {
        let doc = NotebookDocument::new_scratch();
        let kinds: Vec<&str> = doc.cells.iter().map(|c| c.cell.kind.as_str()).collect();
        assert_eq!(kinds, vec!["markdown", "sql", "sql"]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("n.pgsql");
        std::fs::write(&path, doc.to_pgsql_string_sanitized().unwrap()).unwrap();
        let opened = NotebookDocument::open(&path).unwrap();
        assert_eq!(opened.title, "n.pgsql");
        assert_eq!(opened.sql_cells_in_order().len(), 2);
    }

    #[test]
    fn the_text_view_keeps_metadata_and_outputs() {
        let mut doc = NotebookDocument::new_scratch();
        doc.cells[1]
            .cell
            .metadata
            .insert("from_vscode".into(), Value::Bool(true));
        doc.cells[1].output = Some(CellOutput::new(
            vec!["db".into()],
            vec!["name".into()],
            vec![vec![Some("shop".into())]],
            1,
            "SELECT current_database()".into(),
        ));
        let id = doc.cells[1].id;
        let text = doc.to_text();
        doc.apply_text(&text);
        assert_eq!(doc.cells.len(), 3);
        assert_eq!(doc.cells[1].id, id);
        assert!(doc.cells[1].cell.metadata.contains_key("from_vscode"));
        assert!(doc.cells[1].output.is_some());

        // Edited text drops the stale output; a new cell is added.
        let edited =
            text.replace("current_user AS role", "session_user AS role") + "-- %% md\n-- Done\n";
        doc.apply_text(&edited);
        assert_eq!(doc.cells.len(), 4);
        assert_eq!(doc.cells[1].id, id);
        assert!(doc.cells[1].output.is_none());
        assert!(doc.cells[3].is_markdown());
        assert_eq!(doc.cells[3].cell.value, "Done");

        // Clearing the text leaves one empty SQL cell.
        doc.apply_text("");
        assert_eq!(doc.cells.len(), 1);
        assert!(doc.cells[0].is_sql());
        assert_eq!(doc.active_cell, 0);
    }

    #[test]
    fn cells_insert_anywhere_and_change_kind() {
        let mut doc = NotebookDocument::new_scratch();
        let at = doc.insert_cell(0, PgsqlCell::sql("SELECT 0;"));
        assert_eq!((at, doc.active_cell), (0, 0));
        assert_eq!(doc.cells[0].cell.value, "SELECT 0;");
        doc.set_kind(0, true);
        assert!(doc.cells[0].is_markdown());
        assert_eq!(doc.cells[0].cell.language, "markdown");
        assert_eq!(doc.index_of(doc.cells[2].id), Some(2));
        let saved = doc.to_pgsql_string_sanitized().unwrap();
        let back = NotebookDocument::from_pgsql_str("n.pgsql", &saved).unwrap();
        assert_eq!(back.cells[0].cell.kind, "markdown");
    }

    #[test]
    fn notebook_add_reorder_delete_updates_active_index() {
        let mut doc = NotebookDocument::new_scratch();
        let initial_len = doc.cells.len();
        let added = doc.add_cell(PgsqlCell::sql("SELECT 42;"));
        assert_eq!(doc.cells.len(), initial_len + 1);
        assert_eq!(doc.active_cell, added);

        doc.move_cell_up(added);
        assert_eq!(doc.active_cell, added - 1);
        assert_eq!(doc.cells[added - 1].cell.value, "SELECT 42;");

        doc.move_cell_down(added - 1);
        assert_eq!(doc.active_cell, added);

        doc.delete_cell(added);
        assert_eq!(doc.cells.len(), initial_len);
        assert_eq!(doc.active_cell, initial_len - 1);
    }
}
