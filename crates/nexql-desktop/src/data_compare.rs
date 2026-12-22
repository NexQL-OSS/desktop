//! Streaming row-by-row data comparison between two PostgreSQL tables or
//! read-only queries, matched by primary key (or chosen key columns).
//!
//! Both sides stream `COPY (...) TO STDOUT WITH (FORMAT text)` in key order
//! inside a `READ ONLY` transaction with identical `DateStyle`, `TimeZone`,
//! and `extra_float_digits`, and `COLLATE "C"` on text key columns. The merge
//! keeps only one row per side in memory plus up to [`MAX_DIFF_ROWS`] differing
//! rows.

use std::cmp::Ordering;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use nexql_desktop_engine::{CopyChunk, CopyReader, PinnedSession, ensure_read_only, quote_ident};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::cancel::CancelHandle;
use crate::table_columns::{TableColumn, is_numeric_type, is_text_type};

/// Maximum number of differing rows retained in memory for display and sync
/// script generation.
pub const MAX_DIFF_ROWS: usize = 1_000;

/// Session-local formatting settings applied on both sides before `COPY TO`
/// so timestamps, dates, floats, intervals, and bytea render identically.
pub const CANONICAL_SETTINGS: &str = "\
SET LOCAL DateStyle = 'ISO, YMD'; \
SET LOCAL TimeZone = 'UTC'; \
SET LOCAL extra_float_digits = 3; \
SET LOCAL bytea_output = 'hex'; \
SET LOCAL IntervalStyle = 'iso_8601';";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareSide {
    pub label: String,
    pub target_table: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffKind {
    OnlyLeft,
    OnlyRight,
    Changed,
}

impl DiffKind {
    pub const ALL: [DiffKind; 3] = [DiffKind::Changed, DiffKind::OnlyLeft, DiffKind::OnlyRight];

    pub fn label(self) -> &'static str {
        match self {
            Self::OnlyLeft => "Only in source",
            Self::OnlyRight => "Only in target",
            Self::Changed => "Changed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffRow {
    OnlyLeft {
        key: Vec<Option<String>>,
        values: Vec<Option<String>>,
    },
    OnlyRight {
        key: Vec<Option<String>>,
        values: Vec<Option<String>>,
    },
    Changed {
        key: Vec<Option<String>>,
        left: Vec<Option<String>>,
        right: Vec<Option<String>>,
        /// Indices into `columns` where `left[i] != right[i]`.
        changed_cols: Vec<usize>,
    },
}

impl DiffRow {
    pub fn kind(&self) -> DiffKind {
        match self {
            Self::OnlyLeft { .. } => DiffKind::OnlyLeft,
            Self::OnlyRight { .. } => DiffKind::OnlyRight,
            Self::Changed { .. } => DiffKind::Changed,
        }
    }

    pub fn key(&self) -> &[Option<String>] {
        match self {
            Self::OnlyLeft { key, .. }
            | Self::OnlyRight { key, .. }
            | Self::Changed { key, .. } => key,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataComparison {
    pub source: CompareSide,
    pub target: CompareSide,
    /// Shared columns compared, in order.
    pub columns: Vec<TableColumn>,
    /// Indices into `columns` that form the comparison key, in key order.
    pub key_indices: Vec<usize>,
    pub left_total: u64,
    pub right_total: u64,
    pub identical: u64,
    pub only_left: u64,
    pub only_right: u64,
    pub changed: u64,
    /// Stored differing rows (at most [`MAX_DIFF_ROWS`]).
    pub rows: Vec<DiffRow>,
    /// `true` if there were more differing rows than [`MAX_DIFF_ROWS`].
    pub capped: bool,
}

impl DataComparison {
    pub fn count(&self, kind: DiffKind) -> u64 {
        match kind {
            DiffKind::OnlyLeft => self.only_left,
            DiffKind::OnlyRight => self.only_right,
            DiffKind::Changed => self.changed,
        }
    }

    pub fn total_diffs(&self) -> u64 {
        self.only_left + self.only_right + self.changed
    }
}

/// Builds the `ORDER BY` clause for `key_columns`, adding `COLLATE "C"` on
/// text-typed key columns so both sides sort bytewise regardless of database
/// locale.
pub fn build_order_by(key_columns: &[TableColumn]) -> Result<String, String> {
    if key_columns.is_empty() {
        return Err("At least one primary key column is required for data compare.".into());
    }
    let parts: Vec<String> = key_columns
        .iter()
        .map(|col| {
            let ident = quote_ident(&col.name);
            if is_text_type(&col.pg_type) {
                format!("{ident} COLLATE \"C\" ASC NULLS LAST")
            } else {
                format!("{ident} ASC NULLS LAST")
            }
        })
        .collect();
    Ok(parts.join(", "))
}

/// Builds `COPY (SELECT cols FROM table ORDER BY ...) TO STDOUT WITH (FORMAT text)`.
pub fn build_table_copy_sql(
    qualified_table: &str,
    columns: &[TableColumn],
    key_columns: &[TableColumn],
) -> Result<String, String> {
    if columns.is_empty() {
        return Err("No shared columns to compare.".into());
    }
    let select = columns
        .iter()
        .map(|c| quote_ident(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let order_by = build_order_by(key_columns)?;
    let sql = format!(
        "COPY (SELECT {select} FROM {qualified_table} ORDER BY {order_by}) TO STDOUT WITH (FORMAT text)"
    );
    nexql_policy::parse_statement(&sql).map_err(|e| format!("Invalid compare query: {e}"))?;
    Ok(sql)
}

/// Builds `COPY (SELECT cols FROM (<query>) AS _nexql_cmp ORDER BY ...) TO STDOUT WITH (FORMAT text)`
/// after verifying `query` is strictly read-only.
pub fn build_query_copy_sql(
    query: &str,
    columns: &[TableColumn],
    key_columns: &[TableColumn],
) -> Result<String, String> {
    let trimmed = query.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return Err("Enter a SELECT query to compare.".into());
    }
    ensure_read_only(trimmed).map_err(|e| format!("Compare query must be read-only: {e}"))?;
    let select = columns
        .iter()
        .map(|c| quote_ident(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let order_by = build_order_by(key_columns)?;
    let sql = format!(
        "COPY (SELECT {select} FROM ({trimmed}) AS _nexql_cmp ORDER BY {order_by}) TO STDOUT WITH (FORMAT text)"
    );
    nexql_policy::parse_statement(&sql).map_err(|e| format!("Invalid compare query: {e}"))?;
    Ok(sql)
}

/// Parses one line of PostgreSQL `COPY ... WITH (FORMAT text)` into cell
/// values (`None` for `\N`).
pub fn parse_copy_text_line(line: &str) -> Vec<Option<String>> {
    let line = line.trim_end_matches(['\r', '\n']);
    line.split('\t')
        .map(|field| {
            if field == "\\N" {
                None
            } else {
                Some(unescape_copy_text(field))
            }
        })
        .collect()
}

fn unescape_copy_text(field: &str) -> String {
    if !field.contains('\\') {
        return field.to_string();
    }
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 1;
            match bytes[i] {
                b'b' => out.push(0x08),
                b'f' => out.push(0x0C),
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'v' => out.push(0x0B),
                b'\\' => out.push(b'\\'),
                b'x' if i + 2 < bytes.len() => {
                    if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
                        && let Ok(val) = u8::from_str_radix(hex, 16)
                    {
                        out.push(val);
                        i += 2;
                    } else {
                        out.push(b'x');
                    }
                }
                c if (b'0'..=b'7').contains(&c) => {
                    let mut val = (c - b'0') as u16;
                    let mut consumed = 0;
                    while consumed < 2 && i + 1 < bytes.len() {
                        let next = bytes[i + 1];
                        if (b'0'..=b'7').contains(&next) {
                            val = val * 8 + (next - b'0') as u16;
                            i += 1;
                            consumed += 1;
                        } else {
                            break;
                        }
                    }
                    out.push((val & 0xFF) as u8);
                }
                other => out.push(other),
            }
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Exact comparison of two decimal number strings (handles arbitrary-precision
/// `int8` and `numeric` without float rounding).
fn cmp_decimal_str(a: &str, b: &str) -> Ordering {
    fn parse(s: &str) -> Option<(bool, &str, &str)> {
        let s = s.trim();
        let (neg, rest) = match s.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, s.strip_prefix('+').unwrap_or(s)),
        };
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return None;
        }
        let (int_part, frac_part) = rest.split_once('.').unwrap_or((rest, ""));
        let int_trim = int_part.trim_start_matches('0');
        let frac_trim = frac_part.trim_end_matches('0');
        // Normalize -0 to +0.
        let is_zero = int_trim.is_empty() && frac_trim.is_empty();
        Some((neg && !is_zero, int_trim, frac_trim))
    }
    let (Some((na, ia, fa)), Some((nb, ib, fb))) = (parse(a), parse(b)) else {
        // Fallback for NaN / Infinity / scientific notation.
        if let (Ok(fa), Ok(fb)) = (a.parse::<f64>(), b.parse::<f64>())
            && let Some(ord) = fa.partial_cmp(&fb)
        {
            return ord;
        }
        return a.as_bytes().cmp(b.as_bytes());
    };
    match (na, nb) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => ia
            .len()
            .cmp(&ib.len())
            .then_with(|| ia.cmp(ib))
            .then_with(|| fa.cmp(fb)),
        (true, true) => ib
            .len()
            .cmp(&ia.len())
            .then_with(|| ib.cmp(ia))
            .then_with(|| fb.cmp(fa)),
    }
}

/// Compares two key tuples in the same order PostgreSQL `ORDER BY ... ASC NULLS LAST`
/// produces (with `COLLATE "C"` on text columns).
pub fn cmp_keys(
    left: &[Option<String>],
    right: &[Option<String>],
    columns: &[TableColumn],
    key_indices: &[usize],
) -> Ordering {
    for &idx in key_indices {
        let a = left.get(idx).and_then(|v| v.as_deref());
        let b = right.get(idx).and_then(|v| v.as_deref());
        let ord = match (a, b) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater, // NULLS LAST
            (Some(_), None) => Ordering::Less,
            (Some(a), Some(b)) => {
                let pg_type = columns.get(idx).map(|c| c.pg_type.as_str()).unwrap_or("");
                if is_numeric_type(pg_type) {
                    cmp_decimal_str(a, b)
                } else {
                    a.as_bytes().cmp(b.as_bytes())
                }
            }
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

/// Merges two pre-sorted row streams (in memory or async) into a
/// [`DataComparison`] with bounded memory ([`MAX_DIFF_ROWS`]).
#[allow(clippy::too_many_arguments)]
pub async fn merge_copy_streams(
    source: CompareSide,
    target: CompareSide,
    columns: Vec<TableColumn>,
    key_indices: Vec<usize>,
    left_rx: mpsc::Receiver<CopyChunk>,
    right_rx: mpsc::Receiver<CopyChunk>,
    progress: Option<Arc<AtomicU64>>,
    cancel: &CancelHandle,
) -> Result<DataComparison, String> {
    let mut left_lines = BufReader::new(CopyReader::new(left_rx)).lines();
    let mut right_lines = BufReader::new(CopyReader::new(right_rx)).lines();

    let next_row = |line: Option<String>| line.map(|l| parse_copy_text_line(&l));

    let mut left = next_row(
        left_lines
            .next_line()
            .await
            .map_err(|e| format!("Source stream: {e}"))?,
    );
    let mut right = next_row(
        right_lines
            .next_line()
            .await
            .map_err(|e| format!("Target stream: {e}"))?,
    );

    let mut left_total = 0u64;
    let mut right_total = 0u64;
    let mut identical = 0u64;
    let mut only_left = 0u64;
    let mut only_right = 0u64;
    let mut changed = 0u64;
    let mut rows = Vec::new();
    let mut capped = false;

    let extract_key = |row: &[Option<String>]| -> Vec<Option<String>> {
        key_indices
            .iter()
            .map(|&i| row.get(i).cloned().flatten())
            .collect()
    };

    loop {
        if cancel.is_cancelled() {
            return Err("Data comparison cancelled.".into());
        }
        match (&left, &right) {
            (None, None) => break,
            (Some(_), None) => {
                let l = left.take().unwrap();
                left_total += 1;
                only_left += 1;
                if rows.len() < MAX_DIFF_ROWS {
                    rows.push(DiffRow::OnlyLeft {
                        key: extract_key(&l),
                        values: l,
                    });
                } else {
                    capped = true;
                }
                left = next_row(
                    left_lines
                        .next_line()
                        .await
                        .map_err(|e| format!("Source stream: {e}"))?,
                );
            }
            (None, Some(_)) => {
                let r = right.take().unwrap();
                right_total += 1;
                only_right += 1;
                if rows.len() < MAX_DIFF_ROWS {
                    rows.push(DiffRow::OnlyRight {
                        key: extract_key(&r),
                        values: r,
                    });
                } else {
                    capped = true;
                }
                right = next_row(
                    right_lines
                        .next_line()
                        .await
                        .map_err(|e| format!("Target stream: {e}"))?,
                );
            }
            (Some(l_ref), Some(r_ref)) => match cmp_keys(l_ref, r_ref, &columns, &key_indices) {
                Ordering::Less => {
                    let l = left.take().unwrap();
                    left_total += 1;
                    only_left += 1;
                    if rows.len() < MAX_DIFF_ROWS {
                        rows.push(DiffRow::OnlyLeft {
                            key: extract_key(&l),
                            values: l,
                        });
                    } else {
                        capped = true;
                    }
                    left = next_row(
                        left_lines
                            .next_line()
                            .await
                            .map_err(|e| format!("Source stream: {e}"))?,
                    );
                }
                Ordering::Greater => {
                    let r = right.take().unwrap();
                    right_total += 1;
                    only_right += 1;
                    if rows.len() < MAX_DIFF_ROWS {
                        rows.push(DiffRow::OnlyRight {
                            key: extract_key(&r),
                            values: r,
                        });
                    } else {
                        capped = true;
                    }
                    right = next_row(
                        right_lines
                            .next_line()
                            .await
                            .map_err(|e| format!("Target stream: {e}"))?,
                    );
                }
                Ordering::Equal => {
                    let l = left.take().unwrap();
                    let r = right.take().unwrap();
                    left_total += 1;
                    right_total += 1;
                    let changed_cols: Vec<usize> = (0..columns.len())
                        .filter(|&i| l.get(i) != r.get(i))
                        .collect();
                    if changed_cols.is_empty() {
                        identical += 1;
                    } else {
                        changed += 1;
                        if rows.len() < MAX_DIFF_ROWS {
                            rows.push(DiffRow::Changed {
                                key: extract_key(&l),
                                left: l,
                                right: r,
                                changed_cols,
                            });
                        } else {
                            capped = true;
                        }
                    }
                    left = next_row(
                        left_lines
                            .next_line()
                            .await
                            .map_err(|e| format!("Source stream: {e}"))?,
                    );
                    right = next_row(
                        right_lines
                            .next_line()
                            .await
                            .map_err(|e| format!("Target stream: {e}"))?,
                    );
                }
            },
        }
        if let Some(ref counter) = progress {
            counter.store(left_total + right_total, AtomicOrdering::Relaxed);
        }
    }

    Ok(DataComparison {
        source,
        target,
        columns,
        key_indices,
        left_total,
        right_total,
        identical,
        only_left,
        only_right,
        changed,
        rows,
        capped,
    })
}

/// Runs both `COPY ... TO STDOUT` streams concurrently on `left_session` and
/// `right_session` inside `READ ONLY` transactions and merges them as they arrive.
#[allow(clippy::too_many_arguments)]
pub async fn run_streaming_compare(
    left_session: Arc<PinnedSession>,
    right_session: Arc<PinnedSession>,
    source: CompareSide,
    target: CompareSide,
    columns: Vec<TableColumn>,
    key_indices: Vec<usize>,
    left_copy_sql: String,
    right_copy_sql: String,
    progress: Option<Arc<AtomicU64>>,
    cancel: CancelHandle,
) -> Result<DataComparison, String> {
    let (left_tx, left_rx) = mpsc::channel::<CopyChunk>(16);
    let (right_tx, right_rx) = mpsc::channel::<CopyChunk>(16);

    let left_id = Uuid::new_v4();
    let right_id = Uuid::new_v4();
    cancel.track(left_id);
    cancel.track(right_id);

    let left_task = tokio::spawn(async move {
        let res = left_session
            .copy_out_read_only(left_id, CANONICAL_SETTINGS, &left_copy_sql, &left_tx)
            .await;
        if res.is_ok() {
            let _ = left_tx.send(CopyChunk::End).await;
        }
        res.map_err(|e| format!("Source: {e}"))
    });

    let right_task = tokio::spawn(async move {
        let res = right_session
            .copy_out_read_only(right_id, CANONICAL_SETTINGS, &right_copy_sql, &right_tx)
            .await;
        if res.is_ok() {
            let _ = right_tx.send(CopyChunk::End).await;
        }
        res.map_err(|e| format!("Target: {e}"))
    });

    let merge_res = merge_copy_streams(
        source,
        target,
        columns,
        key_indices,
        left_rx,
        right_rx,
        progress,
        &cancel,
    )
    .await;

    let left_res = left_task
        .await
        .map_err(|e| format!("Source task failed: {e}"))?;
    let right_res = right_task
        .await
        .map_err(|e| format!("Target task failed: {e}"))?;

    // Surface server errors first if the merge failed with UnexpectedEof.
    left_res?;
    right_res?;
    merge_res
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    fn col(name: &str, pg_type: &str) -> TableColumn {
        TableColumn {
            name: name.into(),
            pg_type: pg_type.into(),
            not_null: false,
            default: None,
            pk_position: None,
            sequence: None,
        }
    }

    #[test]
    fn order_by_adds_collate_c_for_text_keys_only() {
        let sql = build_table_copy_sql(
            "public.items",
            &[
                col("code", "varchar(32)"),
                col("id", "int8"),
                col("val", "text"),
            ],
            &[col("code", "varchar(32)"), col("id", "int8")],
        )
        .unwrap();
        assert_eq!(
            sql,
            "COPY (SELECT \"code\", \"id\", \"val\" FROM public.items ORDER BY \"code\" COLLATE \"C\" ASC NULLS LAST, \"id\" ASC NULLS LAST) TO STDOUT WITH (FORMAT text)"
        );
    }

    #[test]
    fn query_compare_rejects_writes() {
        let cols = [col("id", "int4")];
        assert!(build_query_copy_sql("DELETE FROM t RETURNING id", &cols, &cols).is_err());
        assert!(build_query_copy_sql("SELECT id FROM t", &cols, &cols).is_ok());
    }

    #[test]
    fn unescapes_copy_text_lines() {
        let row = parse_copy_text_line("1\thello\\tworld\\nline2\\\\\t\\N\n");
        assert_eq!(
            row,
            vec![Some("1".into()), Some("hello\tworld\nline2\\".into()), None,]
        );
    }

    #[test]
    fn decimal_key_order_matches_postgres() {
        assert_eq!(cmp_decimal_str("-100", "-20"), Ordering::Less);
        assert_eq!(cmp_decimal_str("9", "10"), Ordering::Less);
        assert_eq!(cmp_decimal_str("1.20", "1.2"), Ordering::Equal);
        assert_eq!(
            cmp_decimal_str("9007199254740992", "9007199254740993"),
            Ordering::Less
        );
    }

    #[tokio::test]
    async fn merge_identifies_only_left_only_right_changed_and_identical() {
        let (ltx, lrx) = mpsc::channel(8);
        let (rtx, rrx) = mpsc::channel(8);
        ltx.send(CopyChunk::Data(Bytes::from_static(
            b"1\talice\n2\tbob\n3\tcarol\n10\tdave\n",
        )))
        .await
        .unwrap();
        ltx.send(CopyChunk::End).await.unwrap();
        rtx.send(CopyChunk::Data(Bytes::from_static(
            b"1\talice\n2\tBOB\n4\teve\n10\tdave\n",
        )))
        .await
        .unwrap();
        rtx.send(CopyChunk::End).await.unwrap();

        let cols = vec![col("id", "int8"), col("name", "text")];
        let cmp = merge_copy_streams(
            CompareSide {
                label: "src".into(),
                target_table: Some("public.users".into()),
            },
            CompareSide {
                label: "tgt".into(),
                target_table: Some("public.users".into()),
            },
            cols,
            vec![0],
            lrx,
            rrx,
            None,
            &CancelHandle::new(),
        )
        .await
        .unwrap();

        assert_eq!(cmp.left_total, 4);
        assert_eq!(cmp.right_total, 4);
        assert_eq!(cmp.identical, 2);
        assert_eq!(cmp.changed, 1);
        assert_eq!(cmp.only_left, 1);
        assert_eq!(cmp.only_right, 1);
        assert!(!cmp.capped);
        assert_eq!(cmp.rows.len(), 3);
        assert!(matches!(
            &cmp.rows[0],
            DiffRow::Changed { changed_cols, .. } if changed_cols == &[1]
        ));
        assert!(matches!(&cmp.rows[1], DiffRow::OnlyLeft { .. }));
        assert!(matches!(&cmp.rows[2], DiffRow::OnlyRight { .. }));
    }

    fn side(label: &str) -> CompareSide {
        CompareSide {
            label: label.into(),
            target_table: None,
        }
    }

    fn int_cols() -> Vec<TableColumn> {
        vec![col("id", "int8"), col("name", "text")]
    }

    fn stream(data: &'static [u8]) -> (mpsc::Sender<CopyChunk>, mpsc::Receiver<CopyChunk>) {
        let (tx, rx) = mpsc::channel(8);
        // Filled by the caller before the merge runs, so the channel never blocks.
        let _ = tx.try_send(CopyChunk::Data(Bytes::from_static(data)));
        let _ = tx.try_send(CopyChunk::End);
        (tx, rx)
    }

    #[test]
    fn diff_kinds_and_counts_describe_the_comparison() {
        assert_eq!(DiffKind::OnlyLeft.label(), "Only in source");
        assert_eq!(DiffKind::OnlyRight.label(), "Only in target");
        assert_eq!(DiffKind::Changed.label(), "Changed");
        assert_eq!(DiffKind::ALL.len(), 3);

        let key = vec![Some("1".to_string())];
        let only_left = DiffRow::OnlyLeft {
            key: key.clone(),
            values: key.clone(),
        };
        let only_right = DiffRow::OnlyRight {
            key: key.clone(),
            values: key.clone(),
        };
        let changed = DiffRow::Changed {
            key: key.clone(),
            left: key.clone(),
            right: key.clone(),
            changed_cols: vec![0],
        };
        assert_eq!(only_left.kind(), DiffKind::OnlyLeft);
        assert_eq!(only_right.kind(), DiffKind::OnlyRight);
        assert_eq!(changed.kind(), DiffKind::Changed);
        assert_eq!(changed.key(), key.as_slice());

        let cmp = DataComparison {
            source: side("a"),
            target: side("b"),
            columns: int_cols(),
            key_indices: vec![0],
            left_total: 3,
            right_total: 3,
            identical: 0,
            only_left: 1,
            only_right: 2,
            changed: 4,
            rows: vec![],
            capped: false,
        };
        assert_eq!(cmp.count(DiffKind::OnlyLeft), 1);
        assert_eq!(cmp.count(DiffKind::OnlyRight), 2);
        assert_eq!(cmp.count(DiffKind::Changed), 4);
        assert_eq!(cmp.total_diffs(), 7);
    }

    #[test]
    fn copy_sql_refuses_empty_inputs_and_keyless_tables() {
        assert!(build_order_by(&[]).unwrap_err().contains("primary key"));
        assert!(
            build_table_copy_sql("public.t", &[], &[col("id", "int4")])
                .unwrap_err()
                .contains("No shared columns")
        );
        assert!(
            build_query_copy_sql("   ;  ", &int_cols(), &[col("id", "int4")])
                .unwrap_err()
                .contains("Enter a SELECT")
        );
        let sql =
            build_query_copy_sql("SELECT id, name FROM t;", &int_cols(), &[col("id", "int8")])
                .unwrap();
        assert!(sql.contains("FROM (SELECT id, name FROM t) AS _nexql_cmp"));
        assert!(sql.ends_with("TO STDOUT WITH (FORMAT text)"));
    }

    #[test]
    fn copy_text_escapes_decode_to_their_characters() {
        let row = parse_copy_text_line("a\\bb\\fc\\rd\\ve\\x41\\101\\q\\\n");
        assert_eq!(row.len(), 1);
        let text = row[0].as_deref().unwrap();
        assert_eq!(text, "a\u{8}b\u{c}c\rd\u{b}eAAq\\");
        // A bad hex escape is kept as a letter x; a trailing backslash is kept.
        assert_eq!(unescape_copy_text("\\xZZ"), "xZZ");
        assert_eq!(unescape_copy_text("end\\"), "end\\");
        // Octal escapes take at most three digits and wrap to a byte.
        assert_eq!(unescape_copy_text("\\0101"), "\u{8}1");
        assert_eq!(parse_copy_text_line("x\r\n"), vec![Some("x".to_string())]);
    }

    #[test]
    fn numeric_keys_compare_by_value_and_text_keys_bytewise() {
        // Signs, leading zeros and trailing fraction zeros.
        assert_eq!(cmp_decimal_str("-0", "0"), Ordering::Equal);
        assert_eq!(cmp_decimal_str("-5", "3"), Ordering::Less);
        assert_eq!(cmp_decimal_str("3", "-5"), Ordering::Greater);
        assert_eq!(cmp_decimal_str("-9", "-10"), Ordering::Greater);
        assert_eq!(cmp_decimal_str("+007.5", "7.50"), Ordering::Equal);
        assert_eq!(cmp_decimal_str("0.5", "0.25"), Ordering::Greater);
        // Scientific notation and NaN use the float fallback.
        assert_eq!(cmp_decimal_str("1e3", "999"), Ordering::Greater);
        assert_eq!(cmp_decimal_str("abc", "abd"), Ordering::Less);

        let cols = [col("n", "numeric"), col("t", "text")];
        let nums = |n: &str, t: &str| vec![Some(n.to_string()), Some(t.to_string())];
        // A numeric key sorts 9 before 10; a text key sorts "10" before "9".
        assert_eq!(
            cmp_keys(&nums("9", "x"), &nums("10", "x"), &cols, &[0]),
            Ordering::Less
        );
        assert_eq!(
            cmp_keys(&nums("9", "10"), &nums("9", "9"), &cols, &[1]),
            Ordering::Less
        );
        // NULLS LAST on both sides of a key.
        let with_null = vec![None, Some("x".to_string())];
        assert_eq!(
            cmp_keys(&with_null, &nums("1", "x"), &cols, &[0]),
            Ordering::Greater
        );
        assert_eq!(
            cmp_keys(&nums("1", "x"), &with_null, &cols, &[0]),
            Ordering::Less
        );
        assert_eq!(
            cmp_keys(&with_null, &with_null, &cols, &[0]),
            Ordering::Equal
        );
        // An index past the row is treated as NULL.
        assert_eq!(
            cmp_keys(&nums("1", "x"), &nums("1", "x"), &cols, &[7]),
            Ordering::Equal
        );
    }

    #[tokio::test]
    async fn merge_handles_rows_that_only_exist_on_one_side_first() {
        let (_ltx, lrx) = stream_empty();
        let (_rtx, rrx) = stream(b"1\tonly-right\n2\tmore\n");
        let cmp = merge_copy_streams(
            side("src"),
            side("tgt"),
            int_cols(),
            vec![0],
            lrx,
            rrx,
            None,
            &CancelHandle::new(),
        )
        .await
        .unwrap();
        assert_eq!((cmp.left_total, cmp.right_total), (0, 2));
        assert_eq!(cmp.only_right, 2);
        assert!(
            matches!(&cmp.rows[0], DiffRow::OnlyRight { key, .. } if key == &[Some("1".to_string())])
        );
    }

    #[tokio::test]
    async fn merge_reports_right_only_rows_in_the_middle_and_counts_progress() {
        let (_ltx, lrx) = stream(b"2\tb\n");
        let (_rtx, rrx) = stream(b"1\ta\n2\tb\n3\tc\n");
        let progress = Arc::new(AtomicU64::new(0));
        let cmp = merge_copy_streams(
            side("src"),
            side("tgt"),
            int_cols(),
            vec![0],
            lrx,
            rrx,
            Some(progress.clone()),
            &CancelHandle::new(),
        )
        .await
        .unwrap();
        assert_eq!(cmp.identical, 1);
        assert_eq!(cmp.only_right, 2);
        assert_eq!(cmp.only_left, 0);
        assert_eq!(progress.load(AtomicOrdering::Relaxed), 4);
    }

    #[tokio::test]
    async fn merge_stops_when_cancelled() {
        let (_ltx, lrx) = stream(b"1\ta\n");
        let (_rtx, rrx) = stream(b"1\ta\n");
        let cancel = CancelHandle::new();
        cancel.request_cancel();
        let err = merge_copy_streams(
            side("src"),
            side("tgt"),
            int_cols(),
            vec![0],
            lrx,
            rrx,
            None,
            &cancel,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Data comparison cancelled.");
    }

    #[tokio::test]
    async fn differences_beyond_the_cap_are_counted_but_not_stored() {
        let (ltx, lrx) = mpsc::channel(4);
        let (_rtx, rrx) = stream(b"");
        let mut body = String::new();
        for i in 0..(MAX_DIFF_ROWS + 5) {
            body.push_str(&format!("{i}\tx\n"));
        }
        ltx.send(CopyChunk::Data(Bytes::from(body))).await.unwrap();
        ltx.send(CopyChunk::End).await.unwrap();
        let cmp = merge_copy_streams(
            side("src"),
            side("tgt"),
            int_cols(),
            vec![0],
            lrx,
            rrx,
            None,
            &CancelHandle::new(),
        )
        .await
        .unwrap();
        assert_eq!(cmp.only_left, (MAX_DIFF_ROWS + 5) as u64);
        assert_eq!(cmp.rows.len(), MAX_DIFF_ROWS);
        assert!(cmp.capped);
    }

    fn stream_empty() -> (mpsc::Sender<CopyChunk>, mpsc::Receiver<CopyChunk>) {
        let (tx, rx) = mpsc::channel(2);
        let _ = tx.try_send(CopyChunk::End);
        (tx, rx)
    }

    fn live_url() -> Option<String> {
        std::env::var("NEXQL_TEST_PG_URL").ok()
    }

    async fn open_live(url: &str) -> Arc<nexql_desktop_engine::PinnedSession> {
        let request = crate::profiles::ConnectRequest {
            name: "compare-test".into(),
            profile: nexql_conn::ProfileConfig {
                url: Some(url.into()),
                ..Default::default()
            },
            desktop: Default::default(),
            confirmed_fingerprints: Vec::new(),
            ssh_passphrase: None,
            database: None,
        };
        Arc::new(
            crate::profiles::open_single(
                request,
                nexql_desktop_engine::ActiveQueryRegistry::default(),
            )
            .await
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn compares_two_live_tables_end_to_end() {
        let Some(url) = live_url() else {
            eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
            return;
        };
        // Each side gets its own connection, as the window does.
        let session = open_live(&url).await;
        let other = open_live(&url).await;
        let setup = "DROP SCHEMA IF EXISTS cov_cmp_a CASCADE; \
             DROP SCHEMA IF EXISTS cov_cmp_b CASCADE; \
             CREATE SCHEMA cov_cmp_a; CREATE SCHEMA cov_cmp_b; \
             CREATE TABLE cov_cmp_a.t (id int8 PRIMARY KEY, label text); \
             CREATE TABLE cov_cmp_b.t (id int8 PRIMARY KEY, label text); \
             INSERT INTO cov_cmp_a.t VALUES (1,'same'),(2,'left-only'),(3,'changed-a'),(4,NULL); \
             INSERT INTO cov_cmp_b.t VALUES (1,'same'),(3,'changed-b'),(4,NULL),(5,'right-only');";
        let (tx, mut rx) = mpsc::channel(64);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        session
            .execute_script(Uuid::new_v4(), setup, nexql_policy::AccessMode::Admin, tx)
            .await
            .unwrap();
        drain.await.unwrap();

        let columns = vec![col("id", "int8"), col("label", "text")];
        let keys = vec![col("id", "int8")];
        let left_sql = build_table_copy_sql("cov_cmp_a.t", &columns, &keys).unwrap();
        let right_sql = build_table_copy_sql("cov_cmp_b.t", &columns, &keys).unwrap();
        let progress = Arc::new(AtomicU64::new(0));
        let cmp = run_streaming_compare(
            session.clone(),
            other.clone(),
            side("a"),
            side("b"),
            columns.clone(),
            vec![0],
            left_sql,
            right_sql,
            Some(progress.clone()),
            CancelHandle::new(),
        )
        .await
        .unwrap();
        assert_eq!(cmp.left_total, 4);
        assert_eq!(cmp.right_total, 4);
        assert_eq!(cmp.identical, 2, "NULL matches NULL");
        assert_eq!(cmp.only_left, 1);
        assert_eq!(cmp.only_right, 1);
        assert_eq!(cmp.changed, 1);
        assert_eq!(progress.load(AtomicOrdering::Relaxed), 8);

        // A broken side reports which side failed.
        let err = run_streaming_compare(
            session.clone(),
            other.clone(),
            side("a"),
            side("b"),
            columns.clone(),
            vec![0],
            "COPY (SELECT 1 FROM cov_cmp_missing) TO STDOUT WITH (FORMAT text)".into(),
            build_table_copy_sql("cov_cmp_b.t", &columns, &keys).unwrap(),
            None,
            CancelHandle::new(),
        )
        .await
        .unwrap_err();
        assert!(err.starts_with("Source:"), "{err}");

        let (tx, mut rx) = mpsc::channel(64);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        session
            .execute_script(
                Uuid::new_v4(),
                "DROP SCHEMA IF EXISTS cov_cmp_a CASCADE; DROP SCHEMA IF EXISTS cov_cmp_b CASCADE;",
                nexql_policy::AccessMode::Admin,
                tx,
            )
            .await
            .unwrap();
        drain.await.unwrap();
    }
}
