//! Import from `.xlsx` (via `calamine`) and JSON (array of objects or
//! newline-delimited objects) into a PostgreSQL table over `COPY ... FROM STDIN`.
//!
//! Inspection reads only the first [`PREVIEW_ROWS`] rows so the dialog can
//! show a preview and let the user map columns. Streaming encodes rows into
//! PostgreSQL `COPY` text format and pushes chunks through [`CopyChunk`] into
//! [`nexql_desktop_engine::CopyReader`]. If anything fails mid-file, the
//! sender drops without [`CopyChunk::End`], which aborts `COPY` so the import
//! is all or nothing.

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::Path;

use bytes::Bytes;
use calamine::{Data, Reader as _};
use chrono::Timelike as _;
use nexql_desktop_engine::{CopyChunk, quote_ident};
use serde_json::value::RawValue;
use tokio::sync::mpsc;

/// Number of sample rows read for the import preview.
pub const PREVIEW_ROWS: usize = 20;
/// Chunk size pushed to `COPY FROM STDIN` (64 KiB).
const CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructuredFormat {
    Xlsx,
    Json,
}

impl StructuredFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Xlsx => "Excel (.xlsx)",
            Self::Json => "JSON / NDJSON",
        }
    }

    pub fn audit_action(self) -> &'static str {
        match self {
            Self::Xlsx => "import_xlsx",
            Self::Json => "import_json",
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "xlsx" | "xls" | "xlsm" | "xlsb" | "ods" => Some(Self::Xlsx),
            "json" | "jsonl" | "ndjson" => Some(Self::Json),
            _ => None,
        }
    }
}

/// Preview of a structured file before importing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePreview {
    pub format: StructuredFormat,
    /// Sheet names (Excel only; empty for JSON).
    pub sheets: Vec<String>,
    /// Active sheet name (Excel only).
    pub active_sheet: Option<String>,
    /// Source column names discovered in the file.
    pub source_columns: Vec<String>,
    /// First [`PREVIEW_ROWS`] data rows, aligned with `source_columns`.
    pub rows: Vec<Vec<Option<String>>>,
}

/// Maps one source column to a target table column (or `None` to skip it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMapping {
    pub source_index: usize,
    pub source_name: String,
    pub target_column: Option<String>,
}

/// Auto-maps source columns to target table columns by case-insensitive exact
/// name match, avoiding duplicate target assignments.
pub fn auto_map_columns(
    source_columns: &[String],
    table_columns: &[String],
) -> Vec<ColumnMapping> {
    let mut used: HashSet<String> = HashSet::new();
    source_columns
        .iter()
        .enumerate()
        .map(|(idx, src)| {
            let matched = table_columns
                .iter()
                .find(|t| t.eq_ignore_ascii_case(src.trim()) && !used.contains(*t))
                .cloned();
            if let Some(ref m) = matched {
                used.insert(m.clone());
            }
            ColumnMapping {
                source_index: idx,
                source_name: src.clone(),
                target_column: matched,
            }
        })
        .collect()
}

/// Validates column mappings and builds `COPY table (cols...) FROM STDIN WITH (FORMAT text)`.
pub fn build_copy_in_sql(table: &str, mappings: &[ColumnMapping]) -> Result<String, String> {
    let mut seen = HashSet::new();
    let mut cols = Vec::new();
    for m in mappings {
        if let Some(ref target) = m.target_column {
            let trimmed = target.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !seen.insert(trimmed.to_string()) {
                return Err(format!(
                    "Target column \"{trimmed}\" is mapped more than once."
                ));
            }
            cols.push(quote_ident(trimmed));
        }
    }
    if cols.is_empty() {
        return Err("Map at least one source column to a table column.".into());
    }
    let sql = format!("COPY {table} ({}) FROM STDIN WITH (FORMAT text)", cols.join(", "));
    pg_query::parse(&sql).map_err(|e| format!("Invalid COPY statement: {e}"))?;
    Ok(sql)
}

/// Escapes one cell value for PostgreSQL `COPY ... WITH (FORMAT text)`.
pub fn push_copy_text_field(out: &mut Vec<u8>, value: Option<&str>) {
    let Some(s) = value else {
        out.extend_from_slice(b"\\N");
        return;
    };
    for &b in s.as_bytes() {
        match b {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            _ => out.push(b),
        }
    }
}

/// Encodes one row into PostgreSQL `COPY` text format (`tab`-separated,
/// newline-terminated).
pub fn push_copy_text_row(out: &mut Vec<u8>, row: &[Option<&str>]) {
    for (i, cell) in row.iter().enumerate() {
        if i > 0 {
            out.push(b'\t');
        }
        push_copy_text_field(out, *cell);
    }
    out.push(b'\n');
}

/// Converts a `calamine::Data` cell into PostgreSQL text (or `None` for NULL).
fn xlsx_cell_to_text(cell: &Data) -> Result<Option<String>, String> {
    match cell {
        Data::Empty => Ok(None),
        Data::String(s) => Ok(Some(s.clone())),
        Data::Int(i) => Ok(Some(i.to_string())),
        Data::Float(f) => {
            if !f.is_finite() {
                return Ok(Some(f.to_string()));
            }
            // Excel stores integers as f64; write exact integers without `.0`
            // so PostgreSQL int2/int4/int8 columns accept them.
            if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 {
                Ok(Some(format!("{}", *f as i64)))
            } else {
                Ok(Some(f.to_string()))
            }
        }
        Data::Bool(b) => Ok(Some(if *b { "true" } else { "false" }.into())),
        Data::DateTime(dt) => {
            if let Some(naive) = dt.as_datetime() {
                let time = naive.time();
                if time.hour() == 0
                    && time.minute() == 0
                    && time.second() == 0
                    && time.nanosecond() == 0
                {
                    Ok(Some(naive.date().format("%Y-%m-%d").to_string()))
                } else {
                    Ok(Some(naive.format("%Y-%m-%d %H:%M:%S%.f").to_string()))
                }
            } else {
                Ok(Some(dt.as_f64().to_string()))
            }
        }
        Data::DateTimeIso(s) | Data::DurationIso(s) => Ok(Some(s.clone())),
        Data::Error(err) => Err(format!("Excel formula/cell error: {err}")),
    }
}

/// Converts a raw JSON value into PostgreSQL text (or `None` for JSON `null`).
/// Numbers keep their exact source digits via [`RawValue`].
fn raw_json_to_text(raw: &RawValue) -> Result<Option<String>, String> {
    let s = raw.get().trim();
    if s == "null" {
        return Ok(None);
    }
    if s.starts_with('"') {
        let decoded: String =
            serde_json::from_str(s).map_err(|e| format!("Invalid JSON string: {e}"))?;
        return Ok(Some(decoded));
    }
    // Numbers, booleans, arrays, and objects pass through verbatim:
    // - numbers keep full precision (bigint/numeric)
    // - booleans are "true"/"false"
    // - nested objects/arrays work directly for json/jsonb columns
    Ok(Some(s.to_string()))
}

type RawObject = std::collections::BTreeMap<String, Box<RawValue>>;

/// Reads a JSON file that is either a JSON array of objects (`[{...}, ...]`)
/// or newline-delimited JSON objects (`{...}\n{...}\n`).
fn parse_json_objects(path: &Path, limit: Option<usize>) -> Result<Vec<RawObject>, String> {
    let file = File::open(path).map_err(|e| format!("Could not open {}: {e}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut first_non_ws = None;
    let mut buf = [0u8; 1];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {
                // Skip UTF-8 BOM if present at start.
                if buf[0] == 0xEF {
                    let mut bom_rest = [0u8; 2];
                    let _ = reader.read_exact(&mut bom_rest);
                    continue;
                }
                if !buf[0].is_ascii_whitespace() {
                    first_non_ws = Some(buf[0]);
                    break;
                }
            }
            Err(e) => return Err(format!("Could not read {}: {e}", path.display())),
        }
    }
    let Some(first) = first_non_ws else {
        return Err("The JSON file is empty.".into());
    };

    // Re-open from the beginning for clean parsing.
    let file = File::open(path).map_err(|e| format!("Could not open {}: {e}", path.display()))?;
    let mut reader = BufReader::new(file);

    if first == b'[' {
        let mut content = String::new();
        reader
            .read_to_string(&mut content)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        let trimmed = content.trim_start_matches('\u{feff}');
        let mut items: Vec<RawObject> = serde_json::from_str(trimmed)
            .map_err(|e| format!("Expected a JSON array of objects: {e}"))?;
        if let Some(cap) = limit {
            items.truncate(cap);
        }
        Ok(items)
    } else if first == b'{' {
        let mut out = Vec::new();
        for (line_no, line) in reader.lines().enumerate() {
            let line = line.map_err(|e| format!("Line {}: {e}", line_no + 1))?;
            let trimmed = line.trim_start_matches('\u{feff}').trim();
            if trimmed.is_empty() {
                continue;
            }
            let obj: RawObject = serde_json::from_str(trimmed).map_err(|e| {
                format!(
                    "Line {} is not a valid JSON object: {e}",
                    line_no + 1
                )
            })?;
            out.push(obj);
            if let Some(cap) = limit
                && out.len() >= cap
            {
                break;
            }
        }
        Ok(out)
    } else {
        Err("JSON import expects a JSON array of objects ([{...}]) or one JSON object per line ({...}).".into())
    }
}

/// Inspects an `.xlsx` or JSON/NDJSON file and returns its sheet names,
/// discovered column headers, and the first [`PREVIEW_ROWS`] rows.
pub fn inspect_file(
    path: &Path,
    format: StructuredFormat,
    sheet: Option<&str>,
    has_header: bool,
) -> Result<FilePreview, String> {
    match format {
        StructuredFormat::Xlsx => inspect_xlsx(path, sheet, has_header),
        StructuredFormat::Json => inspect_json(path),
    }
}

fn inspect_xlsx(
    path: &Path,
    sheet: Option<&str>,
    has_header: bool,
) -> Result<FilePreview, String> {
    let mut book = calamine::open_workbook_auto(path)
        .map_err(|e| format!("Could not open workbook {}: {e}", path.display()))?;
    let sheets = book.sheet_names();
    if sheets.is_empty() {
        return Err("The workbook has no worksheets.".into());
    }
    let active = sheet
        .filter(|s| sheets.iter().any(|n| n == s))
        .map(str::to_string)
        .unwrap_or_else(|| sheets[0].clone());
    let range = book
        .worksheet_range(&active)
        .map_err(|e| format!("Could not read sheet \"{active}\": {e}"))?;
    let mut iter = range.rows();
    let Some(first_row) = iter.next() else {
        return Err(format!("Sheet \"{active}\" is empty."));
    };
    let width = range.width().max(first_row.len());
    let mut preview_rows = Vec::new();
    let source_columns = if has_header {
        (0..width)
            .map(|c| {
                first_row
                    .get(c)
                    .and_then(|cell| xlsx_cell_to_text(cell).ok().flatten())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("column_{}", c + 1))
            })
            .collect()
    } else {
        let mut row_vals = Vec::with_capacity(width);
        for c in 0..width {
            let val = match first_row.get(c) {
                Some(cell) => xlsx_cell_to_text(cell)?,
                None => None,
            };
            row_vals.push(val);
        }
        preview_rows.push(row_vals);
        (0..width).map(|c| format!("column_{}", c + 1)).collect()
    };

    for row in iter {
        if preview_rows.len() >= PREVIEW_ROWS {
            break;
        }
        let mut vals = Vec::with_capacity(width);
        for c in 0..width {
            let val = match row.get(c) {
                Some(cell) => xlsx_cell_to_text(cell)?,
                None => None,
            };
            vals.push(val);
        }
        preview_rows.push(vals);
    }

    Ok(FilePreview {
        format: StructuredFormat::Xlsx,
        sheets,
        active_sheet: Some(active),
        source_columns,
        rows: preview_rows,
    })
}

fn inspect_json(path: &Path) -> Result<FilePreview, String> {
    let objects = parse_json_objects(path, Some(PREVIEW_ROWS))?;
    if objects.is_empty() {
        return Err("The JSON file contains no objects.".into());
    }
    let mut source_columns: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for obj in &objects {
        for key in obj.keys() {
            if seen.insert(key.clone()) {
                source_columns.push(key.clone());
            }
        }
    }
    let mut rows = Vec::with_capacity(objects.len());
    for obj in &objects {
        let mut vals = Vec::with_capacity(source_columns.len());
        for col in &source_columns {
            let val = match obj.get(col) {
                Some(raw) => raw_json_to_text(raw)?,
                None => None,
            };
            vals.push(val);
        }
        rows.push(vals);
    }
    Ok(FilePreview {
        format: StructuredFormat::Json,
        sheets: Vec::new(),
        active_sheet: None,
        source_columns,
        rows,
    })
}

/// Streams all rows from `path` in PostgreSQL `COPY` text format into `tx`,
/// sending [`CopyChunk::End`] only if every row succeeded. Returns the number
/// of rows sent. Run on a blocking thread.
pub fn stream_to_copy(
    path: &Path,
    format: StructuredFormat,
    sheet: Option<&str>,
    has_header: bool,
    mappings: &[ColumnMapping],
    tx: &mpsc::Sender<CopyChunk>,
) -> Result<u64, String> {
    let active: Vec<&ColumnMapping> = mappings
        .iter()
        .filter(|m| m.target_column.as_deref().is_some_and(|t| !t.trim().is_empty()))
        .collect();
    if active.is_empty() {
        return Err("Map at least one source column to a table column.".into());
    }

    let mut buf = Vec::with_capacity(CHUNK_BYTES);
    let mut rows_sent = 0u64;

    let flush = |buf: &mut Vec<u8>| -> Result<(), String> {
        if buf.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::take(buf));
        tx.blocking_send(CopyChunk::Data(chunk))
            .map_err(|_| "Import was cancelled or the server closed the COPY stream.".to_string())
    };

    match format {
        StructuredFormat::Xlsx => {
            let mut book = calamine::open_workbook_auto(path)
                .map_err(|e| format!("Could not open workbook {}: {e}", path.display()))?;
            let sheets = book.sheet_names();
            let active_sheet = sheet
                .filter(|s| sheets.iter().any(|n| n == s))
                .map(str::to_string)
                .or_else(|| sheets.into_iter().next())
                .ok_or_else(|| "The workbook has no worksheets.".to_string())?;
            let range = book
                .worksheet_range(&active_sheet)
                .map_err(|e| format!("Could not read sheet \"{active_sheet}\": {e}"))?;
            let mut iter = range.rows();
            if has_header {
                let _ = iter.next();
            }
            for (row_idx, row) in iter.enumerate() {
                let mut cells: Vec<Option<String>> = Vec::with_capacity(active.len());
                for m in &active {
                    let val = match row.get(m.source_index) {
                        Some(cell) => xlsx_cell_to_text(cell).map_err(|e| {
                            format!(
                                "Row {}, column \"{}\": {e}",
                                row_idx + if has_header { 2 } else { 1 },
                                m.source_name
                            )
                        })?,
                        None => None,
                    };
                    cells.push(val);
                }
                let refs: Vec<Option<&str>> = cells.iter().map(|v| v.as_deref()).collect();
                push_copy_text_row(&mut buf, &refs);
                rows_sent += 1;
                if buf.len() >= CHUNK_BYTES {
                    flush(&mut buf)?;
                }
            }
        }
        StructuredFormat::Json => {
            let objects = parse_json_objects(path, None)?;
            for (row_idx, obj) in objects.iter().enumerate() {
                let mut cells: Vec<Option<String>> = Vec::with_capacity(active.len());
                for m in &active {
                    let val = match obj.get(&m.source_name) {
                        Some(raw) => raw_json_to_text(raw).map_err(|e| {
                            format!("Row {}, key \"{}\": {e}", row_idx + 1, m.source_name)
                        })?,
                        None => None,
                    };
                    cells.push(val);
                }
                let refs: Vec<Option<&str>> = cells.iter().map(|v| v.as_deref()).collect();
                push_copy_text_row(&mut buf, &refs);
                rows_sent += 1;
                if buf.len() >= CHUNK_BYTES {
                    flush(&mut buf)?;
                }
            }
        }
    }

    flush(&mut buf)?;
    tx.blocking_send(CopyChunk::End)
        .map_err(|_| "Import was cancelled before finishing.".to_string())?;
    Ok(rows_sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xlsx_export::{SheetItem, write_file};
    use nexql_desktop_engine::ColumnSchema;

    #[test]
    fn escapes_copy_text_fields_and_nulls() {
        let mut out = Vec::new();
        push_copy_text_row(&mut out, &[Some("a\tb\nc\\d\re"), None, Some("")]);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "a\\tb\\nc\\\\d\\re\t\\N\t\n"
        );
    }

    #[test]
    fn auto_maps_columns_case_insensitively_and_builds_copy_sql() {
        let mappings = auto_map_columns(
            &["ID".into(), "Full Name".into(), "extra".into()],
            &["id".into(), "full name".into(), "created_at".into()],
        );
        assert_eq!(mappings[0].target_column.as_deref(), Some("id"));
        assert_eq!(mappings[1].target_column.as_deref(), Some("full name"));
        assert_eq!(mappings[2].target_column, None);
        let sql = build_copy_in_sql("public.users", &mappings).unwrap();
        assert_eq!(
            sql,
            "COPY public.users (\"id\", \"full name\") FROM STDIN WITH (FORMAT text)"
        );
    }

    #[test]
    fn refuses_duplicate_or_empty_target_mappings() {
        let dup = vec![
            ColumnMapping {
                source_index: 0,
                source_name: "a".into(),
                target_column: Some("id".into()),
            },
            ColumnMapping {
                source_index: 1,
                source_name: "b".into(),
                target_column: Some("id".into()),
            },
        ];
        assert!(build_copy_in_sql("public.t", &dup).is_err());
        let empty = vec![ColumnMapping {
            source_index: 0,
            source_name: "a".into(),
            target_column: None,
        }];
        assert!(build_copy_in_sql("public.t", &empty).is_err());
    }

    #[test]
    fn inspects_and_streams_json_array_and_ndjson_preserving_big_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let arr_path = dir.path().join("rows.json");
        std::fs::write(
            &arr_path,
            r#"[
                {"id": 9007199254740993123, "name": "Alice\tOne", "note": null},
                {"id": 2, "name": "Bob", "extra": true}
            ]"#,
        )
        .unwrap();
        let preview = inspect_file(&arr_path, StructuredFormat::Json, None, true).unwrap();
        assert_eq!(preview.source_columns, vec!["id", "name", "note", "extra"]);
        assert_eq!(preview.rows.len(), 2);
        assert_eq!(preview.rows[0][0].as_deref(), Some("9007199254740993123"));
        assert_eq!(preview.rows[0][2], None);

        let ndjson_path = dir.path().join("rows.ndjson");
        std::fs::write(
            &ndjson_path,
            "{\"id\": 10, \"name\": \"x\"}\n\n{\"id\": 20, \"name\": \"y\"}\n",
        )
        .unwrap();
        let preview2 = inspect_file(&ndjson_path, StructuredFormat::Json, None, true).unwrap();
        assert_eq!(preview2.rows.len(), 2);
        assert_eq!(preview2.rows[1][0].as_deref(), Some("20"));

        let mappings = auto_map_columns(&preview2.source_columns, &["id".into(), "name".into()]);
        let (tx, mut rx) = mpsc::channel(8);
        let n = stream_to_copy(
            &ndjson_path,
            StructuredFormat::Json,
            None,
            true,
            &mappings,
            &tx,
        )
        .unwrap();
        assert_eq!(n, 2);
        let mut bytes = Vec::new();
        let mut saw_end = false;
        while let Ok(chunk) = rx.try_recv() {
            match chunk {
                CopyChunk::Data(b) => bytes.extend_from_slice(&b),
                CopyChunk::End => saw_end = true,
            }
        }
        assert!(saw_end);
        assert_eq!(String::from_utf8(bytes).unwrap(), "10\tx\n20\ty\n");
    }

    #[test]
    fn inspects_and_streams_xlsx_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("in.xlsx");
        let mut items = vec![
            SheetItem::Columns(vec![
                ColumnSchema::new("id", "int8"),
                ColumnSchema::new("label", "text"),
            ]),
            SheetItem::Rows(vec![
                vec![Some("42".into()), Some("hello".into())],
                vec![Some("9007199254740993".into()), None],
            ]),
            SheetItem::End,
        ]
        .into_iter();
        write_file(&path, "orders", move || items.next()).unwrap();

        let preview = inspect_file(&path, StructuredFormat::Xlsx, None, true).unwrap();
        assert_eq!(preview.sheets, vec!["orders"]);
        assert_eq!(preview.source_columns, vec!["id", "label"]);
        assert_eq!(preview.rows.len(), 2);
        // 42.0 from Excel should come back as "42", not "42.0".
        assert_eq!(preview.rows[0][0].as_deref(), Some("42"));
        assert_eq!(preview.rows[0][1].as_deref(), Some("hello"));
        assert_eq!(preview.rows[1][0].as_deref(), Some("9007199254740993"));
        assert_eq!(preview.rows[1][1], None);
    }
}
