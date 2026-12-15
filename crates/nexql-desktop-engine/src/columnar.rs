use std::collections::{HashMap, VecDeque};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use serde::{Deserialize, Serialize};

use crate::error::EngineError;

/// Default row batch size per columnar result page.
pub const PAGE_SIZE: usize = 1024;

/// Spilled pages kept decoded in memory while the grid scrolls over them.
const SPILL_CACHE_PAGES: usize = 4;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnSchema {
    pub name: String,
    /// PostgreSQL type name. Empty when it is unknown (transaction pooler).
    pub pg_type: String,
    /// OID of the table this column was read from, when it is a plain column.
    #[serde(default)]
    pub table_oid: Option<u32>,
    /// Attribute number of this column within `table_oid`.
    #[serde(default)]
    pub column_id: Option<i16>,
}

impl ColumnSchema {
    pub fn new(name: impl Into<String>, pg_type: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            pg_type: pg_type.into(),
            table_oid: None,
            column_id: None,
        }
    }
}

/// Typed columnar vector backing one column within a [`ResultPage`].
///
/// Every PostgreSQL type that is not listed keeps the server's text form, so no
/// value is lost or rounded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ColumnBuffer {
    Bool(Vec<Option<bool>>),
    I64(Vec<Option<i64>>),
    Text(Vec<Option<String>>),
    Jsonb(Vec<Option<String>>),
}

impl ColumnBuffer {
    pub fn len(&self) -> usize {
        match self {
            Self::Bool(v) => v.len(),
            Self::I64(v) => v.len(),
            Self::Text(v) | Self::Jsonb(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Server text form of the value at `row`. The outer `None` means the row
    /// is out of range, the inner `None` means SQL `NULL`.
    pub fn text_at(&self, row: usize) -> Option<Option<String>> {
        match self {
            Self::Bool(v) => v
                .get(row)
                .map(|b| b.map(|b| if b { "t" } else { "f" }.into())),
            Self::I64(v) => v.get(row).map(|n| n.map(|n| n.to_string())),
            Self::Text(v) | Self::Jsonb(v) => v.get(row).cloned(),
        }
    }

    pub fn approx_bytes(&self) -> usize {
        match self {
            Self::Bool(v) => v.len() * 2,
            Self::I64(v) => v.len() * 16,
            Self::Text(v) | Self::Jsonb(v) => v
                .iter()
                .map(|s| 24 + s.as_ref().map_or(0, String::len))
                .sum(),
        }
    }

    fn from_text(pg_type: &str, values: Vec<Option<String>>) -> Self {
        match pg_type {
            "bool" => {
                let parsed: Option<Vec<Option<bool>>> = values
                    .iter()
                    .map(|v| match v.as_deref() {
                        None => Some(None),
                        Some("t") => Some(Some(true)),
                        Some("f") => Some(Some(false)),
                        Some(_) => None,
                    })
                    .collect();
                parsed.map_or_else(|| Self::Text(values), Self::Bool)
            }
            "int2" | "int4" | "int8" => {
                let parsed: Option<Vec<Option<i64>>> = values
                    .iter()
                    .map(|v| match v {
                        None => Some(None),
                        Some(s) => s.parse().ok().map(Some),
                    })
                    .collect();
                parsed.map_or_else(|| Self::Text(values), Self::I64)
            }
            "json" | "jsonb" => Self::Jsonb(values),
            _ => Self::Text(values),
        }
    }
}

/// Columnar batch of up to [`PAGE_SIZE`] PostgreSQL result rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResultPage {
    pub page_index: usize,
    pub schema: Vec<ColumnSchema>,
    pub columns: Vec<ColumnBuffer>,
    pub row_count: usize,
}

impl ResultPage {
    /// Builds a page from rows of server text values.
    pub fn from_text_rows(
        page_index: usize,
        schema: &[ColumnSchema],
        rows: Vec<Vec<Option<String>>>,
    ) -> Self {
        let row_count = rows.len();
        let mut by_column: Vec<Vec<Option<String>>> = schema
            .iter()
            .map(|_| Vec::with_capacity(row_count))
            .collect();
        for row in rows {
            let mut values = row.into_iter();
            for column in &mut by_column {
                column.push(values.next().flatten());
            }
        }
        let columns = schema
            .iter()
            .zip(by_column)
            .map(|(col, values)| ColumnBuffer::from_text(&col.pg_type, values))
            .collect();
        Self {
            page_index,
            schema: schema.to_vec(),
            columns,
            row_count,
        }
    }

    /// See [`ColumnBuffer::text_at`].
    pub fn text_at(&self, row: usize, col: usize) -> Option<Option<String>> {
        self.columns.get(col)?.text_at(row)
    }

    pub fn approx_bytes(&self) -> usize {
        self.columns.iter().map(ColumnBuffer::approx_bytes).sum()
    }
}

/// Holds result pages in memory up to `memory_budget_bytes` and spills the rest
/// to disk (encrypted with ChaCha20-Poly1305 when `encrypt_spill` is set).
///
/// Each store writes into its own owner-only directory, removed on drop.
pub struct SpillStore {
    spill_dir: PathBuf,
    memory_budget_bytes: usize,
    encrypt_spill: bool,
    ephemeral_key: [u8; 32],
    resident_bytes: usize,
    in_memory: HashMap<usize, ResultPage>,
    spilled: HashMap<usize, SpillEntry>,
    cache: VecDeque<ResultPage>,
}

#[derive(Debug, Clone)]
struct SpillEntry {
    path: PathBuf,
    nonce: [u8; 12],
}

impl SpillStore {
    pub fn new(
        base_dir: impl Into<PathBuf>,
        memory_budget_bytes: usize,
        encrypt_spill: bool,
    ) -> Result<Self, EngineError> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| EngineError::Spill(e.to_string()))?;
        Ok(Self {
            spill_dir: base_dir
                .into()
                .join(format!("result-{}", uuid::Uuid::new_v4())),
            memory_budget_bytes,
            encrypt_spill,
            ephemeral_key: key,
            resident_bytes: 0,
            in_memory: HashMap::new(),
            spilled: HashMap::new(),
            cache: VecDeque::new(),
        })
    }

    pub fn push_page(&mut self, page: ResultPage) -> Result<(), EngineError> {
        let page_bytes = page.approx_bytes();
        if self.resident_bytes + page_bytes <= self.memory_budget_bytes {
            self.resident_bytes += page_bytes;
            self.in_memory.insert(page.page_index, page);
            return Ok(());
        }

        let page_index = page.page_index;
        let encoded = serde_json::to_vec(&page)?;
        let mut nonce_bytes = [0u8; 12];

        let disk_payload = if self.encrypt_spill {
            getrandom::fill(&mut nonce_bytes).map_err(|e| EngineError::Spill(e.to_string()))?;
            let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.ephemeral_key));
            cipher
                .encrypt(Nonce::from_slice(&nonce_bytes), encoded.as_ref())
                .map_err(|e| EngineError::Spill(format!("encrypt spill: {e}")))?
        } else {
            encoded
        };

        let mut dir = DirBuilder::new();
        dir.recursive(true);
        #[cfg(unix)]
        dir.mode(0o700);
        dir.create(&self.spill_dir)?;
        let path = self.spill_dir.join(format!("page_{page_index:08}.bin"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&path)?;
        file.write_all(&disk_payload)?;
        self.spilled.insert(
            page_index,
            SpillEntry {
                path,
                nonce: nonce_bytes,
            },
        );
        Ok(())
    }

    /// Borrows a page, reading it back from disk if it was spilled.
    pub fn page(&mut self, page_index: usize) -> Result<Option<&ResultPage>, EngineError> {
        if self.in_memory.contains_key(&page_index) {
            return Ok(self.in_memory.get(&page_index));
        }
        if let Some(pos) = self.cache.iter().position(|p| p.page_index == page_index) {
            return Ok(self.cache.get(pos));
        }
        let Some(page) = self.read_spilled(page_index)? else {
            return Ok(None);
        };
        if self.cache.len() == SPILL_CACHE_PAGES {
            self.cache.pop_front();
        }
        self.cache.push_back(page);
        Ok(self.cache.back())
    }

    /// Returns an owned copy of a page without touching the cache.
    pub fn load_page(&self, page_index: usize) -> Result<Option<ResultPage>, EngineError> {
        if let Some(page) = self.in_memory.get(&page_index) {
            return Ok(Some(page.clone()));
        }
        self.read_spilled(page_index)
    }

    fn read_spilled(&self, page_index: usize) -> Result<Option<ResultPage>, EngineError> {
        let Some(entry) = self.spilled.get(&page_index) else {
            return Ok(None);
        };
        let raw = fs::read(&entry.path)?;
        let plain = if self.encrypt_spill {
            let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.ephemeral_key));
            cipher
                .decrypt(Nonce::from_slice(&entry.nonce), raw.as_ref())
                .map_err(|e| EngineError::Spill(format!("decrypt spill: {e}")))?
        } else {
            raw
        };
        Ok(Some(serde_json::from_slice(&plain)?))
    }

    pub fn resident_count(&self) -> usize {
        self.in_memory.len()
    }

    pub fn spilled_count(&self) -> usize {
        self.spilled.len()
    }

    pub fn spill_dir(&self) -> &Path {
        &self.spill_dir
    }
}

impl Drop for SpillStore {
    fn drop(&mut self) {
        if !self.spilled.is_empty() {
            let _ = fs::remove_dir_all(&self.spill_dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn sample_page(page_index: usize, text_marker: &str) -> ResultPage {
        ResultPage::from_text_rows(
            page_index,
            &[
                ColumnSchema::new("id", "int8"),
                ColumnSchema::new("payload", "text"),
            ],
            vec![
                vec![Some("1".into()), Some(text_marker.into())],
                vec![Some("2".into()), None],
            ],
        )
    }

    #[test]
    fn text_values_round_trip_for_every_buffer_kind() {
        let schema = [
            ColumnSchema::new("b", "bool"),
            ColumnSchema::new("n", "int4"),
            ColumnSchema::new("price", "numeric"),
            ColumnSchema::new("doc", "jsonb"),
        ];
        let row = vec![
            Some("t".to_string()),
            Some("-7".into()),
            Some("12345678901234567890.000001".into()),
            Some("{\"a\": 1}".into()),
        ];
        let page = ResultPage::from_text_rows(0, &schema, vec![row.clone(), vec![None; 4]]);
        assert!(matches!(page.columns[0], ColumnBuffer::Bool(_)));
        assert!(matches!(page.columns[1], ColumnBuffer::I64(_)));
        for (i, expected) in row.iter().enumerate() {
            assert_eq!(page.text_at(0, i), Some(expected.clone()));
            assert_eq!(page.text_at(1, i), Some(None));
        }
        assert_eq!(page.text_at(2, 0), None);
    }

    #[test]
    fn columnar_page_and_encrypted_spill_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Budget fits page 0, forces page 1 onto encrypted disk spill.
        let p0 = sample_page(0, "in-memory-marker");
        let p1 = sample_page(1, "SECRET_SSN_123_45_6789");
        let mut store = SpillStore::new(dir.path(), p0.approx_bytes(), true).expect("spill store");

        store.push_page(p0.clone()).unwrap();
        store.push_page(p1.clone()).unwrap();

        assert_eq!(store.resident_count(), 1);
        assert_eq!(store.spilled_count(), 1);

        let spilled_path = store.spill_dir().join("page_00000001.bin");
        let raw_bytes = fs::read(&spilled_path).expect("read spill file");
        assert!(!String::from_utf8_lossy(&raw_bytes).contains("SECRET_SSN_123_45_6789"));
        let mode = fs::metadata(&spilled_path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        assert_eq!(store.load_page(0).unwrap().expect("page 0"), p0);
        assert_eq!(store.page(1).unwrap().expect("page 1"), &p1);
    }

    #[test]
    fn two_stores_sharing_a_base_dir_do_not_overwrite_each_other() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut a = SpillStore::new(dir.path(), 0, true).unwrap();
        let mut b = SpillStore::new(dir.path(), 0, true).unwrap();
        a.push_page(sample_page(0, "first")).unwrap();
        b.push_page(sample_page(0, "second")).unwrap();
        assert_eq!(a.load_page(0).unwrap(), Some(sample_page(0, "first")));
        assert_eq!(b.load_page(0).unwrap(), Some(sample_page(0, "second")));
        let a_dir = a.spill_dir().to_path_buf();
        drop(a);
        assert!(!a_dir.exists());
    }
}
