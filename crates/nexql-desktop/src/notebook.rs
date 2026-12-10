use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nexql_hub::{PgsqlCell, PgsqlNotebook};
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellRunStatus {
    Idle,
    Running,
    Ok { rows: usize, duration_ms: u128 },
    Error(String),
}

impl CellRunStatus {
    pub fn badge_text(&self) -> String {
        match self {
            Self::Idle => "IDLE".into(),
            Self::Running => "RUNNING".into(),
            Self::Ok { rows, duration_ms } => format!("OK · {rows} rows · {duration_ms} ms"),
            Self::Error(err) => format!("ERR · {err}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct NotebookCellRuntime {
    pub id: Uuid,
    pub cell: PgsqlCell,
    pub status: CellRunStatus,
}

impl NotebookCellRuntime {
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
}

impl NotebookDocument {
    /// Creates an in-memory scratch `.pgsql` notebook with Markdown + SQL cells.
    pub fn new_scratch() -> Self {
        let runtime = |cell| NotebookCellRuntime {
            id: Uuid::new_v4(),
            cell,
            status: CellRunStatus::Idle,
        };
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
        }
    }

    pub fn from_pgsql_str(title: impl Into<String>, raw: &str) -> Result<Self, String> {
        let parsed = PgsqlNotebook::from_json_str_sanitized(raw).map_err(|e| e.to_string())?;
        let cells: Vec<NotebookCellRuntime> = parsed
            .cells
            .into_iter()
            .map(|cell| NotebookCellRuntime {
                id: Uuid::new_v4(),
                cell,
                status: CellRunStatus::Idle,
            })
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

    pub fn add_cell(&mut self, cell: PgsqlCell) -> usize {
        self.cells.push(NotebookCellRuntime {
            id: Uuid::new_v4(),
            cell,
            status: CellRunStatus::Idle,
        });
        self.active_cell = self.cells.len() - 1;
        self.active_cell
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
