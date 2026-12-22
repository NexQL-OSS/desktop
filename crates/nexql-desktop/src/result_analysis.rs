//! What the result views compute from a result's rows: column kinds and
//! statistics, histograms, chart series, pivots, sorting and filtering, and
//! the copy formats (CSV, TSV, Markdown, JSON, SQL `INSERT`).
//!
//! Values arrive as PostgreSQL's text output. Nothing here talks to the
//! server or keeps data anywhere.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::row_export::{RowExportOptions, RowFormat};
use crate::sql_pretty::{self, Kind};

/// Distinct values are counted up to this many.
pub const DISTINCT_CAP: usize = 10_000;
/// Chart categories drawn at most.
pub const CHART_CATEGORIES: usize = 50;
/// Pivot rows and columns kept at most.
pub const PIVOT_ROWS: usize = 50;
pub const PIVOT_COLUMNS: usize = 20;

pub type Row = Vec<Option<String>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnKind {
    Numeric,
    Temporal,
    Bool,
    Text,
}

impl ColumnKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Numeric => "number",
            Self::Temporal => "date/time",
            Self::Bool => "boolean",
            Self::Text => "text",
        }
    }
}

/// A finite number in PostgreSQL's text form (`12`, `-3.5`, `1e3`).
pub fn parse_number(value: &str) -> Option<f64> {
    let v = value.trim();
    if v.is_empty()
        || !v
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.' | b'e' | b'E'))
    {
        return None;
    }
    v.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn kind_of_type(pg_type: &str) -> Option<ColumnKind> {
    let t = pg_type.trim_start_matches('_').to_ascii_lowercase();
    Some(match t.as_str() {
        "int2" | "int4" | "int8" | "float4" | "float8" | "numeric" | "oid" | "smallint"
        | "integer" | "bigint" | "real" | "double precision" | "decimal" => ColumnKind::Numeric,
        "date" | "timestamp" | "timestamptz" | "time" | "timetz" => ColumnKind::Temporal,
        "bool" | "boolean" => ColumnKind::Bool,
        "" => return None,
        _ => ColumnKind::Text,
    })
}

/// Each column's kind, from its type, or from its values when the type is
/// unknown (as behind a transaction pooler).
pub fn column_kinds(types: &[String], columns: usize, rows: &[Row]) -> Vec<ColumnKind> {
    (0..columns)
        .map(|c| {
            if let Some(kind) = types.get(c).and_then(|t| kind_of_type(t)) {
                // Arrays are text whatever their element type.
                if types[c].starts_with('_') {
                    return ColumnKind::Text;
                }
                return kind;
            }
            let mut seen = false;
            for row in rows.iter().take(200) {
                if let Some(Some(v)) = row.get(c) {
                    seen = true;
                    if parse_number(v).is_none() {
                        return ColumnKind::Text;
                    }
                }
            }
            if seen {
                ColumnKind::Numeric
            } else {
                ColumnKind::Text
            }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct NumberStats {
    pub min: f64,
    pub max: f64,
    pub sum: f64,
    pub avg: f64,
    pub median: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColumnStats {
    pub name: String,
    pub kind: ColumnKind,
    pub rows: usize,
    pub nulls: usize,
    pub distinct: usize,
    pub distinct_capped: bool,
    pub numbers: Option<NumberStats>,
    /// Shortest and longest text, in characters.
    pub min_len: usize,
    pub max_len: usize,
    /// The commonest values and how often they occur, most first.
    pub top: Vec<(String, usize)>,
}

impl ColumnStats {
    pub fn null_share(&self) -> f64 {
        if self.rows == 0 {
            0.
        } else {
            self.nulls as f64 / self.rows as f64
        }
    }
}

fn median(sorted: &[f64]) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return 0.;
    }
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.
    }
}

pub fn column_stats(columns: &[String], kinds: &[ColumnKind], rows: &[Row]) -> Vec<ColumnStats> {
    columns
        .iter()
        .enumerate()
        .map(|(c, name)| {
            let kind = kinds.get(c).copied().unwrap_or(ColumnKind::Text);
            let mut nulls = 0;
            let mut counts: HashMap<&str, usize> = HashMap::new();
            let mut capped = false;
            let mut numbers = Vec::new();
            let (mut min_len, mut max_len) = (usize::MAX, 0);
            for row in rows {
                match row.get(c).and_then(|v| v.as_deref()) {
                    None => nulls += 1,
                    Some(v) => {
                        if counts.len() < DISTINCT_CAP || counts.contains_key(v) {
                            *counts.entry(v).or_insert(0) += 1;
                        } else {
                            capped = true;
                        }
                        let len = v.chars().count();
                        min_len = min_len.min(len);
                        max_len = max_len.max(len);
                        if kind == ColumnKind::Numeric
                            && let Some(n) = parse_number(v)
                        {
                            numbers.push(n);
                        }
                    }
                }
            }
            let numbers = (!numbers.is_empty()).then(|| {
                numbers.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
                let sum: f64 = numbers.iter().sum();
                NumberStats {
                    min: numbers[0],
                    max: numbers[numbers.len() - 1],
                    sum,
                    avg: sum / numbers.len() as f64,
                    median: median(&numbers),
                }
            });
            let mut top: Vec<(String, usize)> =
                counts.iter().map(|(v, n)| ((*v).to_string(), *n)).collect();
            top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            top.truncate(5);
            ColumnStats {
                name: name.clone(),
                kind,
                rows: rows.len(),
                nulls,
                distinct: counts.len(),
                distinct_capped: capped,
                numbers,
                min_len: if min_len == usize::MAX { 0 } else { min_len },
                max_len,
                top,
            }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bin {
    pub low: f64,
    pub high: f64,
    pub count: usize,
}

/// `values` in `bins` equal-width bins from the smallest to the largest.
pub fn histogram(values: &[f64], bins: usize) -> Vec<Bin> {
    let bins = bins.max(1);
    let Some(min) = values.iter().copied().reduce(f64::min) else {
        return Vec::new();
    };
    let max = values.iter().copied().fold(min, f64::max);
    if max == min {
        return vec![Bin {
            low: min,
            high: max,
            count: values.len(),
        }];
    }
    let width = (max - min) / bins as f64;
    let mut out: Vec<Bin> = (0..bins)
        .map(|i| Bin {
            low: min + width * i as f64,
            high: min + width * (i + 1) as f64,
            count: 0,
        })
        .collect();
    for v in values {
        let i = (((v - min) / width) as usize).min(bins - 1);
        out[i].count += 1;
    }
    out
}

/// The numbers in column `c`, skipping NULLs and text.
pub fn column_numbers(rows: &[Row], c: usize) -> Vec<f64> {
    rows.iter()
        .filter_map(|r| r.get(c).and_then(|v| v.as_deref()).and_then(parse_number))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agg {
    Sum,
    Avg,
    Min,
    Max,
    Count,
}

impl Agg {
    pub const ALL: [Agg; 5] = [Agg::Sum, Agg::Avg, Agg::Min, Agg::Max, Agg::Count];

    pub fn label(self) -> &'static str {
        match self {
            Agg::Sum => "Sum",
            Agg::Avg => "Average",
            Agg::Min => "Min",
            Agg::Max => "Max",
            Agg::Count => "Count",
        }
    }
}

#[derive(Default)]
struct Acc {
    sum: f64,
    count: usize,
    min: Option<f64>,
    max: Option<f64>,
}

impl Acc {
    fn add(&mut self, v: f64) {
        self.sum += v;
        self.count += 1;
        self.min = Some(self.min.map_or(v, |m| m.min(v)));
        self.max = Some(self.max.map_or(v, |m| m.max(v)));
    }

    fn value(&self, agg: Agg) -> f64 {
        match agg {
            Agg::Sum => self.sum,
            Agg::Avg if self.count > 0 => self.sum / self.count as f64,
            Agg::Avg => 0.,
            Agg::Min => self.min.unwrap_or(0.),
            Agg::Max => self.max.unwrap_or(0.),
            Agg::Count => self.count as f64,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartKind {
    Bar,
    Line,
    Area,
    Pie,
}

impl ChartKind {
    pub const ALL: [ChartKind; 4] = [
        ChartKind::Bar,
        ChartKind::Line,
        ChartKind::Area,
        ChartKind::Pie,
    ];
}

/// What a chart draws: categories from column `x`, one series per `ys`
/// column aggregated with `agg`; with no `ys`, the count of rows.
#[derive(Debug, Clone, PartialEq)]
pub struct ChartSpec {
    pub kind: ChartKind,
    pub x: usize,
    pub ys: Vec<usize>,
    pub agg: Agg,
}

/// A first chart for a result: dates or labels across, numbers up.
pub fn default_chart(kinds: &[ColumnKind]) -> Option<ChartSpec> {
    if kinds.is_empty() {
        return None;
    }
    let x = kinds
        .iter()
        .position(|k| *k == ColumnKind::Temporal)
        .or_else(|| {
            kinds
                .iter()
                .position(|k| matches!(k, ColumnKind::Text | ColumnKind::Bool))
        })
        .unwrap_or(0);
    let ys: Vec<usize> = kinds
        .iter()
        .enumerate()
        .filter(|(i, k)| *i != x && **k == ColumnKind::Numeric)
        .map(|(i, _)| i)
        .take(3)
        .collect();
    let kind = if kinds[x] == ColumnKind::Temporal {
        ChartKind::Line
    } else {
        ChartKind::Bar
    };
    let agg = if ys.is_empty() { Agg::Count } else { Agg::Sum };
    Some(ChartSpec { kind, x, ys, agg })
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartPoint {
    pub label: String,
    pub values: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartData {
    pub points: Vec<ChartPoint>,
    /// Categories past `CHART_CATEGORIES` that were left out.
    pub hidden: usize,
}

/// The points `spec` draws: rows grouped by their `x` value, in the order
/// first seen (by value for dates and numbers).
pub fn chart_data(rows: &[Row], kinds: &[ColumnKind], spec: &ChartSpec) -> ChartData {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<Acc>> = HashMap::new();
    let series = spec.ys.len().max(1);
    for row in rows {
        let label = row
            .get(spec.x)
            .and_then(|v| v.clone())
            .unwrap_or_else(|| "NULL".into());
        let accs = groups.entry(label.clone()).or_insert_with(|| {
            order.push(label);
            (0..series).map(|_| Acc::default()).collect()
        });
        if spec.ys.is_empty() {
            accs[0].add(1.);
        } else {
            for (s, y) in spec.ys.iter().enumerate() {
                if let Some(n) = row
                    .get(*y)
                    .and_then(|v| v.as_deref())
                    .and_then(parse_number)
                {
                    accs[s].add(n);
                }
            }
        }
    }
    match kinds.get(spec.x) {
        Some(ColumnKind::Temporal) => order.sort(),
        Some(ColumnKind::Numeric) => order.sort_by(|a, b| {
            parse_number(a)
                .partial_cmp(&parse_number(b))
                .unwrap_or(Ordering::Equal)
        }),
        _ => {}
    }
    let hidden = order.len().saturating_sub(CHART_CATEGORIES);
    order.truncate(CHART_CATEGORIES);
    let agg = if spec.ys.is_empty() {
        Agg::Count
    } else {
        spec.agg
    };
    let points = order
        .into_iter()
        .map(|label| {
            let values = groups[&label].iter().map(|a| a.value(agg)).collect();
            ChartPoint { label, values }
        })
        .collect();
    ChartData { points, hidden }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pivot {
    pub row_keys: Vec<String>,
    pub column_keys: Vec<String>,
    /// `cells[row][column]`; `None` where no row has both keys.
    pub cells: Vec<Vec<Option<f64>>>,
}

/// Rows of `row_col` against columns of `col_col`, holding `agg` of
/// `value_col` (or the count of rows).
pub fn pivot(
    rows: &[Row],
    row_col: usize,
    col_col: usize,
    value_col: Option<usize>,
    agg: Agg,
) -> Pivot {
    let key = |row: &Row, c: usize| {
        row.get(c)
            .and_then(|v| v.clone())
            .unwrap_or_else(|| "NULL".into())
    };
    let mut row_keys: Vec<String> = Vec::new();
    let mut column_keys: Vec<String> = Vec::new();
    let mut seen_r: HashSet<String> = HashSet::new();
    let mut seen_c: HashSet<String> = HashSet::new();
    let mut accs: HashMap<(String, String), Acc> = HashMap::new();
    for row in rows {
        let (r, c) = (key(row, row_col), key(row, col_col));
        if !seen_r.contains(&r) {
            if row_keys.len() >= PIVOT_ROWS {
                continue;
            }
            seen_r.insert(r.clone());
            row_keys.push(r.clone());
        }
        if !seen_c.contains(&c) {
            if column_keys.len() >= PIVOT_COLUMNS {
                continue;
            }
            seen_c.insert(c.clone());
            column_keys.push(c.clone());
        }
        let acc = accs.entry((r, c)).or_default();
        match value_col {
            Some(v) => {
                if let Some(n) = row.get(v).and_then(|x| x.as_deref()).and_then(parse_number) {
                    acc.add(n);
                }
            }
            None => acc.add(1.),
        }
    }
    let agg = if value_col.is_none() { Agg::Count } else { agg };
    let cells = row_keys
        .iter()
        .map(|r| {
            column_keys
                .iter()
                .map(|c| {
                    accs.get(&(r.clone(), c.clone()))
                        .filter(|a| a.count > 0)
                        .map(|a| a.value(agg))
                })
                .collect()
        })
        .collect();
    Pivot {
        row_keys,
        column_keys,
        cells,
    }
}

fn compare(a: Option<&str>, b: Option<&str>, kind: ColumnKind) -> Ordering {
    match (a, b) {
        // NULLs last, as PostgreSQL sorts them ascending.
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            if kind == ColumnKind::Numeric
                && let (Some(x), Some(y)) = (parse_number(a), parse_number(b))
            {
                return x.partial_cmp(&y).unwrap_or(Ordering::Equal);
            }
            a.cmp(b)
        }
    }
}

/// The rows to show, as indices: those holding `filter` (any column, case
/// ignored), sorted by `sort` (column, ascending) when given.
pub fn visible_rows(
    rows: &[Row],
    kinds: &[ColumnKind],
    filter: &str,
    sort: Option<(usize, bool)>,
) -> Vec<usize> {
    let needle = filter.trim().to_lowercase();
    let mut out: Vec<usize> = (0..rows.len())
        .filter(|&i| {
            needle.is_empty()
                || rows[i].iter().any(|v| {
                    v.as_deref()
                        .is_some_and(|v| v.to_lowercase().contains(&needle))
                })
        })
        .collect();
    if let Some((c, asc)) = sort {
        let kind = kinds.get(c).copied().unwrap_or(ColumnKind::Text);
        out.sort_by(|&a, &b| {
            let va = rows[a].get(c).and_then(|v| v.as_deref());
            let vb = rows[b].get(c).and_then(|v| v.as_deref());
            let ord = compare(va, vb, kind);
            if asc {
                ord
            } else {
                // Descending still keeps NULLs last.
                match (va, vb) {
                    (None, _) | (_, None) => ord,
                    _ => ord.reverse(),
                }
            }
        });
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyFormat {
    Csv,
    Tsv,
    Markdown,
    Json,
    SqlInsert,
    Html,
}

impl CopyFormat {
    pub const ALL: [CopyFormat; 6] = [
        CopyFormat::Tsv,
        CopyFormat::Csv,
        CopyFormat::Markdown,
        CopyFormat::Json,
        CopyFormat::SqlInsert,
        CopyFormat::Html,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Tsv => "TSV (pastes into spreadsheets)",
            Self::Markdown => "Markdown table",
            Self::Json => "JSON",
            Self::SqlInsert => "SQL INSERT",
            Self::Html => "HTML table",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Markdown => "md",
            Self::Json => "json",
            Self::SqlInsert => "sql",
            Self::Html => "html",
        }
    }
}

fn delimited(columns: &[String], rows: &[&Row], sep: char) -> String {
    let field = |v: &str| {
        if v.contains(sep) || v.contains('"') || v.contains('\n') || v.contains('\r') {
            format!("\"{}\"", v.replace('"', "\"\""))
        } else {
            v.to_string()
        }
    };
    let mut out = String::new();
    let head: Vec<String> = columns.iter().map(|c| field(c)).collect();
    out.push_str(&head.join(&sep.to_string()));
    out.push('\n');
    for row in rows {
        let cells: Vec<String> = row
            .iter()
            .map(|v| v.as_deref().map(field).unwrap_or_default())
            .collect();
        out.push_str(&cells.join(&sep.to_string()));
        out.push('\n');
    }
    out
}

fn json(columns: &[String], rows: &[&Row], kinds: &[ColumnKind]) -> String {
    let list: Vec<serde_json::Value> = rows
        .iter()
        .map(|row| {
            let mut map = serde_json::Map::new();
            for (c, name) in columns.iter().enumerate() {
                let value = match row.get(c).and_then(|v| v.as_deref()) {
                    None => serde_json::Value::Null,
                    // Integers become numbers; other numbers stay text so
                    // no digits are lost.
                    Some(v) if kinds.get(c) == Some(&ColumnKind::Numeric) => v
                        .parse::<i64>()
                        .map(serde_json::Value::from)
                        .unwrap_or_else(|_| serde_json::Value::String(v.into())),
                    Some(v) if kinds.get(c) == Some(&ColumnKind::Bool) => {
                        serde_json::Value::Bool(matches!(v, "t" | "true"))
                    }
                    Some(v) => serde_json::Value::String(v.into()),
                };
                let mut key = name.clone();
                let mut n = 1;
                while map.contains_key(&key) {
                    n += 1;
                    key = format!("{name}_{n}");
                }
                map.insert(key, value);
            }
            serde_json::Value::Object(map)
        })
        .collect();
    serde_json::to_string_pretty(&list).unwrap_or_default() + "\n"
}

/// `rows` in `format` with the default options. `table` names the target
/// of SQL `INSERT`.
#[cfg(test)]
pub fn format_rows(
    format: CopyFormat,
    columns: &[String],
    kinds: &[ColumnKind],
    rows: &[&Row],
    table: &str,
) -> String {
    format_rows_with(
        format,
        columns,
        &[],
        kinds,
        rows,
        table,
        &RowExportOptions::default(),
    )
}

/// `rows` in `format`, with each column's PostgreSQL type (blank or missing
/// where unknown, when `kinds` stands in) and the SQL, Markdown and HTML
/// options.
pub fn format_rows_with(
    format: CopyFormat,
    columns: &[String],
    types: &[String],
    kinds: &[ColumnKind],
    rows: &[&Row],
    table: &str,
    options: &RowExportOptions,
) -> String {
    let row_format = match format {
        CopyFormat::Csv => return delimited(columns, rows, ','),
        CopyFormat::Tsv => return delimited(columns, rows, '\t'),
        CopyFormat::Json => return json(columns, rows, kinds),
        CopyFormat::Markdown => RowFormat::Markdown,
        CopyFormat::SqlInsert => RowFormat::SqlInsert,
        CopyFormat::Html => RowFormat::Html,
    };
    // A type the server did not name is guessed from the values.
    let types: Vec<String> = (0..columns.len())
        .map(|c| match types.get(c).map(String::as_str) {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => match kinds.get(c) {
                Some(ColumnKind::Numeric) => "numeric".into(),
                Some(ColumnKind::Bool) => "bool".into(),
                _ => String::new(),
            },
        })
        .collect();
    crate::row_export::render(row_format, options, table, columns, &types, rows)
}

/// The table a single-table query reads (`FROM a.b`), for SQL `INSERT`.
pub fn source_table(sql: &str) -> Option<String> {
    let tokens: Vec<_> = sql_pretty::tokenize(sql)
        .into_iter()
        .filter(|t| !matches!(t.kind, Kind::Space | Kind::Comment))
        .collect();
    let upper = |i: usize| tokens.get(i).map(|t| t.text.to_ascii_uppercase());
    let mut found = None;
    for (i, t) in tokens.iter().enumerate() {
        let word = t.text.to_ascii_uppercase();
        if word == "JOIN" || (word == "," && found.is_some()) {
            return None;
        }
        if word == "FROM" && found.is_none() {
            let mut name = String::new();
            let mut j = i + 1;
            while let Some(tok) = tokens.get(j) {
                match tok.kind {
                    Kind::Ident | Kind::Quoted | Kind::Keyword
                        if name.is_empty() || name.ends_with('.') =>
                    {
                        name.push_str(tok.text);
                    }
                    Kind::Punct if tok.text == "." && !name.is_empty() => name.push('.'),
                    _ => break,
                }
                j += 1;
            }
            if name.is_empty() || name.ends_with('.') || upper(i + 1).as_deref() == Some("(") {
                return None;
            }
            found = Some(name);
        }
    }
    found
}

/// A number for a chart axis or a stat: short, with thousands grouped.
pub fn fmt_number(v: f64) -> String {
    if v.fract() == 0. && v.abs() < 1e15 {
        let s = format!("{}", v as i64);
        let (sign, digits) = s.strip_prefix('-').map_or(("", s.as_str()), |d| ("-", d));
        let mut out = String::new();
        for (i, ch) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(ch);
        }
        format!("{sign}{out}")
    } else if v.abs() >= 1000. && v.abs() < 1e15 {
        // Group the whole part and keep one decimal: 1,234.6.
        let tenths = (v * 10.).round() as i64;
        let whole = fmt_number((tenths / 10) as f64);
        let sign = if tenths < 0 && !whole.starts_with('-') {
            "-"
        } else {
            ""
        };
        format!("{sign}{whole}.{}", (tenths % 10).abs())
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(values: &[Option<&str>]) -> Row {
        values.iter().map(|v| v.map(str::to_string)).collect()
    }

    fn sample() -> (Vec<String>, Vec<String>, Vec<Row>) {
        let columns = vec!["country".into(), "total".into(), "day".into()];
        let types = vec!["text".into(), "numeric".into(), "date".into()];
        let rows = vec![
            r(&[Some("DE"), Some("10.5"), Some("2026-01-02")]),
            r(&[Some("US"), Some("4"), Some("2026-01-01")]),
            r(&[Some("DE"), Some("1.5"), Some("2026-01-01")]),
            r(&[None, None, Some("2026-01-03")]),
        ];
        (columns, types, rows)
    }

    #[test]
    fn numbers_parse_only_when_whole() {
        assert_eq!(parse_number(" 12 "), Some(12.));
        assert_eq!(parse_number("-3.5e2"), Some(-350.));
        assert_eq!(parse_number("12abc"), None);
        assert_eq!(parse_number("NaN"), None);
        assert_eq!(parse_number(""), None);
    }

    #[test]
    fn kinds_come_from_types_or_values() {
        let (c, t, rows) = sample();
        assert_eq!(
            column_kinds(&t, c.len(), &rows),
            vec![ColumnKind::Text, ColumnKind::Numeric, ColumnKind::Temporal]
        );
        // Unknown types: decided by the values.
        let kinds = column_kinds(&[], 3, &rows);
        assert_eq!(
            kinds,
            vec![ColumnKind::Text, ColumnKind::Numeric, ColumnKind::Text]
        );
        assert_eq!(
            column_kinds(&["_int4".into()], 1, &[]),
            vec![ColumnKind::Text]
        );
    }

    #[test]
    fn stats_count_nulls_distincts_and_numbers() {
        let (c, t, rows) = sample();
        let kinds = column_kinds(&t, c.len(), &rows);
        let stats = column_stats(&c, &kinds, &rows);
        assert_eq!(stats[0].nulls, 1);
        assert_eq!(stats[0].distinct, 2);
        assert_eq!(stats[0].top[0], ("DE".into(), 2));
        let n = stats[1].numbers.as_ref().unwrap();
        assert_eq!((n.min, n.max, n.sum, n.median), (1.5, 10.5, 16., 4.));
        assert!((stats[1].null_share() - 0.25).abs() < 1e-9);
        assert_eq!((stats[0].min_len, stats[0].max_len), (2, 2));
    }

    #[test]
    fn histograms_cover_every_value() {
        let bins = histogram(&[1., 2., 3., 4., 10.], 3);
        assert_eq!(bins.len(), 3);
        assert_eq!(bins.iter().map(|b| b.count).sum::<usize>(), 5);
        assert_eq!(bins[2].count, 1);
        assert_eq!(histogram(&[5., 5.], 4)[0].count, 2);
        assert!(histogram(&[], 4).is_empty());
    }

    #[test]
    fn charts_group_and_order_rows() {
        let (c, t, rows) = sample();
        let kinds = column_kinds(&t, c.len(), &rows);
        let spec = default_chart(&kinds).unwrap();
        // Dates go across as a line.
        assert_eq!(
            (spec.kind, spec.x, spec.ys.clone()),
            (ChartKind::Line, 2, vec![1])
        );
        let data = chart_data(&rows, &kinds, &spec);
        let labels: Vec<&str> = data.points.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels, ["2026-01-01", "2026-01-02", "2026-01-03"]);
        assert_eq!(data.points[0].values, vec![5.5]);

        let by_country = ChartSpec {
            kind: ChartKind::Bar,
            x: 0,
            ys: vec![1],
            agg: Agg::Avg,
        };
        let data = chart_data(&rows, &kinds, &by_country);
        assert_eq!(
            data.points[0],
            ChartPoint {
                label: "DE".into(),
                values: vec![6.]
            }
        );
        assert_eq!(data.points[2].label, "NULL");
        // No numbers: count the rows.
        let counts = chart_data(
            &rows,
            &kinds,
            &ChartSpec {
                ys: vec![],
                ..by_country
            },
        );
        assert_eq!(counts.points[0].values, vec![2.]);
    }

    #[test]
    fn pivots_cross_two_columns() {
        let (_, _, rows) = sample();
        let p = pivot(&rows, 0, 2, Some(1), Agg::Sum);
        assert_eq!(p.row_keys, ["DE", "US", "NULL"]);
        assert_eq!(p.column_keys, ["2026-01-02", "2026-01-01", "2026-01-03"]);
        assert_eq!(p.cells[0], vec![Some(10.5), Some(1.5), None]);
        let counts = pivot(&rows, 0, 2, None, Agg::Sum);
        assert_eq!(counts.cells[0], vec![Some(1.), Some(1.), None]);
    }

    #[test]
    fn rows_filter_and_sort_with_nulls_last() {
        let (c, t, rows) = sample();
        let kinds = column_kinds(&t, c.len(), &rows);
        assert_eq!(visible_rows(&rows, &kinds, "de", None), vec![0, 2]);
        assert_eq!(
            visible_rows(&rows, &kinds, "", Some((1, true))),
            vec![2, 1, 0, 3]
        );
        assert_eq!(
            visible_rows(&rows, &kinds, "", Some((1, false))),
            vec![0, 1, 2, 3]
        );
    }

    #[test]
    fn copy_formats_escape_their_specials() {
        let columns = vec!["id".to_string(), "note".to_string()];
        let kinds = vec![ColumnKind::Numeric, ColumnKind::Text];
        let a = r(&[Some("1"), Some("it's, \"ok\"|")]);
        let b = r(&[Some("2"), None]);
        let rows = vec![&a, &b];
        assert_eq!(
            format_rows(CopyFormat::Csv, &columns, &kinds, &rows, "t"),
            "id,note\n1,\"it's, \"\"ok\"\"|\"\n2,\n"
        );
        assert_eq!(
            format_rows(CopyFormat::Markdown, &columns, &kinds, &rows, "t"),
            "| id | note |\n| --- | --- |\n| 1 | it's, \"ok\"\\| |\n| 2 | NULL |\n"
        );
        assert_eq!(
            format_rows(CopyFormat::SqlInsert, &columns, &kinds, &rows, "public.t"),
            "INSERT INTO public.t (id, note) VALUES\n  (1, 'it''s, \"ok\"|'),\n  (2, NULL);\n"
        );
        assert_eq!(
            format_rows(CopyFormat::Html, &columns, &kinds, &rows, "t"),
            "<table>\n<thead>\n<tr>\n<th>id</th>\n<th>note</th>\n</tr>\n</thead>\n<tbody>\n\
             <tr><td class=\"num\">1</td><td>it&#39;s, &quot;ok&quot;|</td></tr>\n\
             <tr><td class=\"num\">2</td><td class=\"null\">NULL</td></tr>\n</tbody>\n</table>\n"
        );
        let json = format_rows(CopyFormat::Json, &columns, &kinds, &rows, "t");
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed[0]["id"], 1);
        assert_eq!(parsed[1]["note"], serde_json::Value::Null);
        assert_eq!(crate::row_export::quote_ident("Mixed"), "\"Mixed\"");
    }

    #[test]
    fn the_source_table_is_found_for_one_table_only() {
        assert_eq!(
            source_table("SELECT * FROM public.orders WHERE id = 1").as_deref(),
            Some("public.orders")
        );
        assert_eq!(
            source_table("select a from \"My T\"").as_deref(),
            Some("\"My T\"")
        );
        assert_eq!(source_table("SELECT * FROM a JOIN b ON true"), None);
        assert_eq!(source_table("SELECT * FROM a, b"), None);
        assert_eq!(source_table("SELECT * FROM (SELECT 1) s"), None);
        assert_eq!(source_table("SELECT 1"), None);
    }

    #[test]
    fn numbers_read_well() {
        assert_eq!(fmt_number(1234567.), "1,234,567");
        assert_eq!(fmt_number(-1000.), "-1,000");
        assert_eq!(fmt_number(2.5), "2.5");
        assert_eq!(fmt_number(1234.5678), "1,234.6");
        assert_eq!(fmt_number(-1669406.34), "-1,669,406.3");
    }

    #[test]
    fn aggregates_skip_missing_values_and_name_themselves() {
        let labels: Vec<&str> = Agg::ALL.iter().map(|a| a.label()).collect();
        assert_eq!(labels, ["Sum", "Average", "Min", "Max", "Count"]);

        // A group with no numbers averages and extremes to zero.
        let mut acc = Acc::default();
        assert_eq!(acc.value(Agg::Avg), 0.);
        assert_eq!(acc.value(Agg::Min), 0.);
        assert_eq!(acc.value(Agg::Max), 0.);
        for v in [4., -2., 10.] {
            acc.add(v);
        }
        assert_eq!(acc.value(Agg::Sum), 12.);
        assert_eq!(acc.value(Agg::Avg), 4.);
        assert_eq!(acc.value(Agg::Min), -2.);
        assert_eq!(acc.value(Agg::Max), 10.);
        assert_eq!(acc.value(Agg::Count), 3.);
    }

    #[test]
    fn charts_order_numeric_and_date_axes_and_cap_categories() {
        let (columns, types, rows) = sample();
        let kinds = column_kinds(&types, columns.len(), &rows);
        // Numbers on the x axis sort by value, not text.
        let numeric_x = ChartSpec {
            kind: ChartKind::Line,
            x: 1,
            ys: vec![1],
            agg: Agg::Count,
        };
        let with_totals: Vec<Row> = rows.iter().filter(|r| r[1].is_some()).cloned().collect();
        let by_number = chart_data(&with_totals, &kinds, &numeric_x);
        let labels: Vec<&str> = by_number.points.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels, ["1.5", "4", "10.5"]);

        // Dates on the x axis sort chronologically.
        let by_day = ChartSpec {
            kind: ChartKind::Area,
            x: 2,
            ys: vec![],
            agg: Agg::Count,
        };
        let days = chart_data(&rows, &kinds, &by_day);
        assert_eq!(days.points[0].label, "2026-01-01");
        assert_eq!(days.points[0].values, vec![2.]);
        assert_eq!(days.hidden, 0);

        // Far more categories than the chart shows: the rest are counted as hidden.
        let many: Vec<Row> = (0..CHART_CATEGORIES + 7)
            .map(|i| r(&[Some(&format!("k{i:03}")), Some("1")]))
            .collect();
        let kinds = vec![ColumnKind::Text, ColumnKind::Numeric];
        let spec = ChartSpec {
            kind: ChartKind::Bar,
            x: 0,
            ys: vec![1],
            agg: Agg::Sum,
        };
        let capped = chart_data(&many, &kinds, &spec);
        assert_eq!(capped.points.len(), CHART_CATEGORIES);
        assert_eq!(capped.hidden, 7);
    }

    #[test]
    fn default_charts_need_something_to_plot() {
        assert!(default_chart(&[]).is_none());
        // Text across the bottom and numbers up the side.
        let spec =
            default_chart(&[ColumnKind::Numeric, ColumnKind::Text, ColumnKind::Numeric]).unwrap();
        assert_eq!(spec.x, 1);
        assert_eq!(spec.ys, vec![0, 2]);
        // Nothing numeric: the first column is the axis and no series is drawn.
        let labels_only = default_chart(&[ColumnKind::Text]).unwrap();
        assert_eq!(labels_only.x, 0);
        assert!(labels_only.ys.is_empty());
        assert_eq!(ChartKind::ALL.len(), 4);
    }
}
