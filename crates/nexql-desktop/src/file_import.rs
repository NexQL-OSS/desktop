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
pub fn auto_map_columns(source_columns: &[String], table_columns: &[String]) -> Vec<ColumnMapping> {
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
    let sql = format!(
        "COPY {table} ({}) FROM STDIN WITH (FORMAT text)",
        cols.join(", ")
    );
    pg_query::parse(&sql, 0).map_err(|e| format!("Invalid COPY statement: {e}"))?;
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
            let obj: RawObject = serde_json::from_str(trimmed)
                .map_err(|e| format!("Line {} is not a valid JSON object: {e}", line_no + 1))?;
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

fn inspect_xlsx(path: &Path, sheet: Option<&str>, has_header: bool) -> Result<FilePreview, String> {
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
        .filter(|m| {
            m.target_column
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty())
        })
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

    fn raw(text: &str) -> Box<RawValue> {
        RawValue::from_string(text.to_string()).unwrap()
    }

    fn write_xlsx(path: &Path) {
        let mut items = vec![
            SheetItem::Columns(vec![
                ColumnSchema::new("id", "int8"),
                ColumnSchema::new("label", "text"),
            ]),
            SheetItem::Rows(vec![
                vec![Some("1".into()), Some("first".into())],
                vec![Some("2".into()), None],
            ]),
            SheetItem::End,
        ]
        .into_iter();
        write_file(path, "orders", move || items.next()).unwrap();
    }

    fn drain(rx: &mut mpsc::Receiver<CopyChunk>) -> (Vec<u8>, usize, bool) {
        let (mut bytes, mut chunks, mut saw_end) = (Vec::new(), 0, false);
        while let Ok(chunk) = rx.try_recv() {
            match chunk {
                CopyChunk::Data(b) => {
                    chunks += 1;
                    bytes.extend_from_slice(&b);
                }
                CopyChunk::End => saw_end = true,
            }
        }
        (bytes, chunks, saw_end)
    }

    #[test]
    fn recognises_spreadsheet_and_json_extensions() {
        for name in ["a.XLSX", "b.xls", "c.ods", "d.xlsb", "e.xlsm"] {
            assert_eq!(
                StructuredFormat::from_path(Path::new(name)),
                Some(StructuredFormat::Xlsx),
                "{name}"
            );
        }
        for name in ["a.json", "b.JSONL", "c.ndjson"] {
            assert_eq!(
                StructuredFormat::from_path(Path::new(name)),
                Some(StructuredFormat::Json),
                "{name}"
            );
        }
        assert_eq!(StructuredFormat::from_path(Path::new("notes.txt")), None);
        assert_eq!(StructuredFormat::from_path(Path::new("no_extension")), None);
        assert_eq!(StructuredFormat::Xlsx.audit_action(), "import_xlsx");
        assert_eq!(StructuredFormat::Json.audit_action(), "import_json");
    }

    #[test]
    fn spreadsheet_cells_become_postgres_text() {
        assert_eq!(xlsx_cell_to_text(&Data::Empty), Ok(None));
        assert_eq!(
            xlsx_cell_to_text(&Data::String("hi".into())),
            Ok(Some("hi".into()))
        );
        assert_eq!(xlsx_cell_to_text(&Data::Int(-7)), Ok(Some("-7".into())));
        // Whole numbers lose the ".0" Excel adds; fractions keep theirs.
        assert_eq!(xlsx_cell_to_text(&Data::Float(42.0)), Ok(Some("42".into())));
        assert_eq!(xlsx_cell_to_text(&Data::Float(2.5)), Ok(Some("2.5".into())));
        assert_eq!(
            xlsx_cell_to_text(&Data::Float(1e300)),
            Ok(Some(format!("{}", 1e300f64)))
        );
        assert_eq!(
            xlsx_cell_to_text(&Data::Float(f64::NAN)),
            Ok(Some("NaN".into()))
        );
        assert_eq!(
            xlsx_cell_to_text(&Data::Bool(true)),
            Ok(Some("true".into()))
        );
        assert_eq!(
            xlsx_cell_to_text(&Data::Bool(false)),
            Ok(Some("false".into()))
        );
        // Serial 44197 is 2021-01-01; a day with a time keeps the time.
        let day =
            calamine::ExcelDateTime::new(44197.0, calamine::ExcelDateTimeType::DateTime, false);
        assert_eq!(
            xlsx_cell_to_text(&Data::DateTime(day)),
            Ok(Some("2021-01-01".into()))
        );
        let noon =
            calamine::ExcelDateTime::new(44197.5, calamine::ExcelDateTimeType::DateTime, false);
        assert_eq!(
            xlsx_cell_to_text(&Data::DateTime(noon)),
            Ok(Some("2021-01-01 12:00:00".into()))
        );
        assert_eq!(
            xlsx_cell_to_text(&Data::DateTimeIso("2020-01-02T03:04:05".into())),
            Ok(Some("2020-01-02T03:04:05".into()))
        );
        assert_eq!(
            xlsx_cell_to_text(&Data::DurationIso("PT1H".into())),
            Ok(Some("PT1H".into()))
        );
        let err = xlsx_cell_to_text(&Data::Error(calamine::CellErrorType::Div0)).unwrap_err();
        assert!(err.starts_with("Excel formula/cell error"), "{err}");
    }

    #[test]
    fn json_values_keep_their_text_and_strings_are_decoded() {
        assert_eq!(raw_json_to_text(&raw("null")), Ok(None));
        assert_eq!(raw_json_to_text(&raw("\"a\\tb\"")), Ok(Some("a\tb".into())));
        assert_eq!(
            raw_json_to_text(&raw("12345678901234567890")),
            Ok(Some("12345678901234567890".into()))
        );
        assert_eq!(raw_json_to_text(&raw("true")), Ok(Some("true".into())));
        assert_eq!(
            raw_json_to_text(&raw("{\"k\": [1, 2]}")),
            Ok(Some("{\"k\": [1, 2]}".into()))
        );
        assert_eq!(raw_json_to_text(&raw("[1,2]")), Ok(Some("[1,2]".into())));
    }

    #[test]
    fn json_files_must_be_an_array_or_one_object_per_line() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            path
        };

        let empty = write("empty.json", "  \n ");
        assert_eq!(
            parse_json_objects(&empty, None).unwrap_err(),
            "The JSON file is empty."
        );
        let scalar = write("scalar.json", "hello");
        assert!(
            parse_json_objects(&scalar, None)
                .unwrap_err()
                .starts_with("JSON import expects")
        );
        let broken = write("broken.json", "[{\"a\":");
        assert!(
            parse_json_objects(&broken, None)
                .unwrap_err()
                .starts_with("Expected a JSON array of objects")
        );
        let bom_array = write("bom.json", "\u{feff}[{\"a\":1},{\"a\":2},{\"a\":3}]");
        assert_eq!(parse_json_objects(&bom_array, None).unwrap().len(), 3);
        assert_eq!(parse_json_objects(&bom_array, Some(2)).unwrap().len(), 2);

        let lines = write(
            "lines.ndjson",
            "\u{feff}{\"a\":1}\n\n   \n{\"a\":2}\n{\"a\":3}\n",
        );
        assert_eq!(parse_json_objects(&lines, None).unwrap().len(), 3);
        assert_eq!(parse_json_objects(&lines, Some(2)).unwrap().len(), 2);
        let bad_line = write("bad.ndjson", "{\"a\":1}\nnot json\n");
        assert!(
            parse_json_objects(&bad_line, None)
                .unwrap_err()
                .starts_with("Line 2 is not a valid JSON object")
        );

        let missing = dir.path().join("missing.json");
        assert!(
            parse_json_objects(&missing, None)
                .unwrap_err()
                .starts_with("Could not open")
        );
        // A directory opens but cannot be read.
        assert!(
            parse_json_objects(dir.path(), None)
                .unwrap_err()
                .starts_with("Could not")
        );

        let no_objects = write("none.json", "[]");
        assert!(
            inspect_json(&no_objects)
                .unwrap_err()
                .contains("contains no objects")
        );
    }

    #[test]
    fn xlsx_preview_without_a_header_reads_every_row_as_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.xlsx");
        write_xlsx(&path);

        // An unknown sheet name falls back to the first sheet.
        let preview = inspect_file(&path, StructuredFormat::Xlsx, Some("nope"), false).unwrap();
        assert_eq!(preview.active_sheet.as_deref(), Some("orders"));
        assert_eq!(preview.source_columns, ["column_1", "column_2"]);
        assert_eq!(preview.rows.len(), 3, "header row is data here");
        assert_eq!(preview.rows[0][0].as_deref(), Some("id"));
        assert_eq!(preview.rows[2][1], None);

        let not_a_book = dir.path().join("plain.xlsx");
        std::fs::write(&not_a_book, "not a spreadsheet").unwrap();
        assert!(
            inspect_file(&not_a_book, StructuredFormat::Xlsx, None, true)
                .unwrap_err()
                .starts_with("Could not open workbook")
        );
    }

    #[test]
    fn streams_selected_columns_as_copy_text_with_nulls() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.xlsx");
        write_xlsx(&path);
        let only_label = vec![ColumnMapping {
            source_index: 1,
            source_name: "label".into(),
            target_column: Some("label".into()),
        }];
        let (tx, mut rx) = mpsc::channel(8);
        let sent = stream_to_copy(
            &path,
            StructuredFormat::Xlsx,
            Some("orders"),
            true,
            &only_label,
            &tx,
        )
        .unwrap();
        assert_eq!(sent, 2);
        let (bytes, _, saw_end) = drain(&mut rx);
        assert!(saw_end);
        assert_eq!(String::from_utf8(bytes).unwrap(), "first\n\\N\n");

        // Without a header the first row is streamed too.
        let (tx, mut rx) = mpsc::channel(8);
        let sent =
            stream_to_copy(&path, StructuredFormat::Xlsx, None, false, &only_label, &tx).unwrap();
        assert_eq!(sent, 3);
        let (bytes, _, _) = drain(&mut rx);
        assert!(String::from_utf8(bytes).unwrap().starts_with("label\n"));

        // Nothing mapped: nothing to stream.
        let unmapped = vec![ColumnMapping {
            source_index: 0,
            source_name: "id".into(),
            target_column: None,
        }];
        let (tx, _rx) = mpsc::channel(8);
        assert!(
            stream_to_copy(&path, StructuredFormat::Xlsx, None, true, &unmapped, &tx)
                .unwrap_err()
                .starts_with("Map at least one")
        );
    }

    #[test]
    fn json_stream_fills_missing_keys_and_flushes_large_imports_in_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.ndjson");
        let mut body = String::new();
        for i in 0..20_000 {
            body.push_str(&format!(
                "{{\"id\": {i}, \"note\": \"padding padding padding\"}}\n"
            ));
        }
        std::fs::write(&path, body).unwrap();
        let mappings = vec![
            ColumnMapping {
                source_index: 0,
                source_name: "id".into(),
                target_column: Some("id".into()),
            },
            ColumnMapping {
                source_index: 1,
                source_name: "absent".into(),
                target_column: Some("absent".into()),
            },
        ];
        let (tx, mut rx) = mpsc::channel(256);
        let sent =
            stream_to_copy(&path, StructuredFormat::Json, None, true, &mappings, &tx).unwrap();
        assert_eq!(sent, 20_000);
        let (bytes, chunks, saw_end) = drain(&mut rx);
        assert!(saw_end);
        assert!(chunks >= 2, "more than one 64 KiB chunk");
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.starts_with("0\t\\N\n1\t\\N\n"));
        assert_eq!(text.lines().count(), 20_000);
    }

    #[test]
    fn a_closed_receiver_aborts_the_import() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows.json");
        std::fs::write(&path, "[{\"id\": 1}]").unwrap();
        let mappings = vec![ColumnMapping {
            source_index: 0,
            source_name: "id".into(),
            target_column: Some("id".into()),
        }];
        let (tx, rx) = mpsc::channel(8);
        drop(rx);
        let err =
            stream_to_copy(&path, StructuredFormat::Json, None, true, &mappings, &tx).unwrap_err();
        assert!(err.starts_with("Import was cancelled"), "{err}");
    }
}
