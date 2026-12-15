//! JSON in, checked [`Doc`] out. Written to be forgiving: several ways to
//! say the same thing, short series padded, long ones cut, unknown keys
//! ignored. What cannot be drawn is an error whose message says what to fix.

use std::fmt;

use serde_json::{Map, Value};

use crate::model::{
    Block, Cell, Chart, ChartKind, DataTable, Doc, Mark, Rule, Series, Stat, Tone, XAxis,
};
use crate::scale::fmt_num;
use crate::table::{Table, Tables};

const MAX_BLOCKS: usize = 12;
const MAX_POINTS: usize = 400;
const MAX_SERIES: usize = 8;
const MAX_STATS: usize = 8;
const MAX_TABLE_ROWS: usize = 50;
const MAX_TABLE_COLS: usize = 10;
const DEFAULT_TABLE_ROWS: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VizError(pub String);

impl fmt::Display for VizError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for VizError {}

type Obj = Map<String, Value>;

/// Parses the body of a `viz` fence. `tables` resolves `from` references to
/// earlier tool results.
pub fn parse(body: &str, tables: &dyn Tables) -> Result<Doc, VizError> {
    let value: Value = serde_json::from_str(body.trim())
        .map_err(|e| VizError(format!("the spec is not valid JSON: {e}")))?;
    let items: Vec<&Value> = match &value {
        Value::Array(a) => a.iter().collect(),
        Value::Object(o) => match o.get("blocks").and_then(Value::as_array) {
            Some(a) => a.iter().collect(),
            None => vec![&value],
        },
        _ => return Err(VizError("expected an object or an array of blocks.".into())),
    };
    if items.is_empty() {
        return Err(VizError("there are no blocks to draw.".into()));
    }
    let mut doc = Doc::default();
    if items.len() > MAX_BLOCKS {
        doc.warnings
            .push(format!("only the first {MAX_BLOCKS} blocks are drawn."));
    }
    for (i, item) in items.iter().take(MAX_BLOCKS).enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| VizError(format!("block {}: expected an object.", i + 1)))?;
        let mut cx = Cx {
            tables,
            warnings: &mut doc.warnings,
        };
        let block = parse_block(obj, &mut cx)
            .map_err(|why| VizError(format!("block {} ({}): {why}", i + 1, kind_name(obj))))?;
        doc.blocks.push(block);
    }
    Ok(doc)
}

struct Cx<'a> {
    tables: &'a dyn Tables,
    warnings: &'a mut Vec<String>,
}

fn get<'a>(o: &'a Obj, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| o.get(*k)).filter(|v| !v.is_null())
}

fn get_str<'a>(o: &'a Obj, keys: &[&str]) -> Option<&'a str> {
    get(o, keys)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn get_bool(o: &Obj, keys: &[&str]) -> Option<bool> {
    get(o, keys).and_then(Value::as_bool)
}

fn kind_name(o: &Obj) -> String {
    get_str(o, &["type", "kind", "t"])
        .map(str::to_string)
        .unwrap_or_else(|| "chart".into())
}

fn parse_block(o: &Obj, cx: &mut Cx) -> Result<Block, String> {
    let kind = get_str(o, &["type", "kind", "t"])
        .map(|k| k.to_ascii_lowercase())
        .unwrap_or_else(|| {
            if get(o, &["items", "tiles"]).is_some() {
                "stats".into()
            } else if get(o, &["cols", "columns"]).is_some() && o.get("x").is_none() {
                "table".into()
            } else {
                "line".into()
            }
        });
    match kind.as_str() {
        "stats" | "stat" | "kpi" | "tiles" => parse_stats(o, cx).map(Block::Stats),
        "table" => parse_table(o, cx).map(Block::Table),
        "line" | "area" | "bar" | "column" | "columns" | "hbar" | "barh" | "pie" | "donut" => {
            let (kind, donut) = match kind.as_str() {
                "line" => (ChartKind::Line, false),
                "area" => (ChartKind::Area, false),
                "bar" | "column" | "columns" => (ChartKind::Bar, false),
                "hbar" | "barh" => (ChartKind::HBar, false),
                "pie" => (ChartKind::Pie, false),
                _ => (ChartKind::Pie, true),
            };
            parse_chart(o, kind, donut, cx).map(Block::Chart)
        }
        other => Err(format!(
            "unknown type \"{other}\". Use line, area, bar, hbar, pie, donut, stats or table."
        )),
    }
}

// ----- data helpers --------------------------------------------------------

fn as_num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let t = s.trim().trim_end_matches('%').replace(',', "");
            t.parse::<f64>().ok().filter(|n| n.is_finite())
        }
        _ => None,
    }
}

fn label_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => match n.as_i64() {
            Some(i) => i.to_string(),
            None => fmt_num(n.as_f64().unwrap_or(0.0)),
        },
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn table_for<'a>(o: &Obj, cx: &'a Cx) -> Option<&'a Table> {
    let from = get_str(o, &["from", "data"]).unwrap_or("last");
    cx.tables.find(from)
}

fn need_table<'a>(o: &Obj, cx: &'a Cx, why: &str) -> Result<&'a Table, String> {
    table_for(o, cx).ok_or_else(|| {
        format!(
            "{why} but there is no result to read from. Run a query first, or put the numbers in the spec."
        )
    })
}

fn column(table: &Table, name: &str) -> Result<usize, String> {
    table.col(name).ok_or_else(|| {
        format!(
            "column \"{name}\" is not in the result (columns: {}).",
            table.columns.join(", ")
        )
    })
}

fn column_nums(table: &Table, name: &str) -> Result<Vec<Option<f64>>, String> {
    let i = column(table, name)?;
    Ok(table
        .rows
        .iter()
        .map(|r| r.get(i).and_then(as_num))
        .collect())
}

fn tone_of(v: Option<&Value>, cx: &mut Cx) -> Option<Tone> {
    let name = v?.as_str()?;
    let tone = Tone::parse(name);
    if tone.is_none() {
        cx.warnings.push(format!("unknown tone \"{name}\"."));
    }
    tone
}

// ----- x labels ------------------------------------------------------------

fn shorten_times(labels: &mut [String]) {
    let is_dt = |s: &str| {
        let b = s.as_bytes();
        b.len() >= 16
            && b[4] == b'-'
            && b[7] == b'-'
            && (b[10] == b' ' || b[10] == b'T')
            && b[13] == b':'
            && s.is_char_boundary(16)
            && s[..4].bytes().all(|c| c.is_ascii_digit())
    };
    let is_date = |s: &str| {
        let b = s.as_bytes();
        b.len() == 10 && b[4] == b'-' && b[7] == b'-' && s[..4].bytes().all(|c| c.is_ascii_digit())
    };
    if labels.is_empty() {
        return;
    }
    if labels.iter().all(|l| is_dt(l)) {
        let same_day = labels.iter().all(|l| l[..10] == labels[0][..10]);
        let all_midnight = labels.iter().all(|l| &l[11..16] == "00:00");
        for l in labels.iter_mut() {
            *l = if same_day {
                l[11..16].to_string()
            } else if all_midnight {
                l[5..10].to_string()
            } else {
                format!("{} {}", &l[5..10], &l[11..16])
            };
        }
    } else if labels.iter().all(|l| is_date(l)) {
        let one_year = labels.iter().all(|l| l[..4] == labels[0][..4]);
        for l in labels.iter_mut() {
            *l = if one_year {
                l[5..].to_string()
            } else {
                l.clone()
            };
        }
    }
}

fn read_x(o: &Obj, cx: &Cx) -> Result<Vec<String>, String> {
    let x = get(o, &["x", "labels", "categories"]).ok_or(
        "x is missing. Give x as a list of labels, or as the name of a column of the last result.",
    )?;
    let mut labels: Vec<String> = match x {
        Value::Array(a) => a.iter().map(label_of).collect(),
        Value::String(col) => {
            let table = need_table(o, cx, &format!("x names the column \"{col}\""))?;
            let i = column(table, col)?;
            table
                .rows
                .iter()
                .map(|r| r.get(i).map(label_of).unwrap_or_default())
                .collect()
        }
        _ => return Err("x must be a list of labels or a column name.".into()),
    };
    shorten_times(&mut labels);
    Ok(labels)
}

// ----- series --------------------------------------------------------------

struct RawSeries {
    name: String,
    values: Vec<Option<f64>>,
    axis2: Option<bool>,
    tone: Option<Tone>,
}

fn nums_of(a: &[Value]) -> Vec<Option<f64>> {
    a.iter().map(as_num).collect()
}

fn is_numeric_array(a: &[Value]) -> bool {
    !a.is_empty()
        && a.iter()
            .all(|v| v.is_null() || v.is_number() || as_num(v).is_some())
}

fn series_values(v: &Value, o: &Obj, cx: &Cx, name: &str) -> Result<Vec<Option<f64>>, String> {
    match v {
        Value::Array(a) => Ok(nums_of(a)),
        Value::String(col) => {
            let table = need_table(
                o,
                cx,
                &format!("series \"{name}\" names the column \"{col}\""),
            )?;
            column_nums(table, col)
        }
        _ => Err(format!(
            "series \"{name}\" must be a list of numbers or a column name."
        )),
    }
}

fn read_series(o: &Obj, cx: &mut Cx) -> Result<Vec<RawSeries>, String> {
    let default_name = get_str(o, &["name", "label"])
        .unwrap_or("value")
        .to_string();
    let Some(y) = get(o, &["y", "series", "s", "values"]) else {
        return Err(
            "y is missing. Give y as numbers, {\"name\": numbers}, or column names.".into(),
        );
    };
    let mut out = Vec::new();
    match y {
        Value::Array(a) if is_numeric_array(a) => out.push(RawSeries {
            name: default_name,
            values: nums_of(a),
            axis2: None,
            tone: None,
        }),
        Value::Array(a) if !a.is_empty() && a.iter().all(Value::is_array) => {
            let names: Vec<String> = get(o, &["names"])
                .and_then(Value::as_array)
                .map(|n| n.iter().map(label_of).collect())
                .unwrap_or_default();
            for (i, row) in a.iter().enumerate() {
                out.push(RawSeries {
                    name: names
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| format!("series {}", i + 1)),
                    values: nums_of(row.as_array().map(Vec::as_slice).unwrap_or(&[])),
                    axis2: None,
                    tone: None,
                });
            }
        }
        Value::Array(a) if !a.is_empty() && a.iter().all(Value::is_string) => {
            let table = need_table(o, cx, "y names columns")?;
            for name in a.iter().filter_map(Value::as_str) {
                out.push(RawSeries {
                    name: name.to_string(),
                    values: column_nums(table, name)?,
                    axis2: None,
                    tone: None,
                });
            }
        }
        Value::Array(a) if !a.is_empty() && a.iter().all(Value::is_object) => {
            for (i, item) in a.iter().filter_map(Value::as_object).enumerate() {
                let name = get_str(item, &["name", "label"])
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("series {}", i + 1));
                let data = get(item, &["y", "values", "col", "column"])
                    .ok_or_else(|| format!("series \"{name}\" has no y."))?;
                let tone = tone_of(item.get("tone"), cx);
                out.push(RawSeries {
                    values: series_values(data, o, cx, &name)?,
                    name,
                    axis2: get_bool(item, &["axis2", "right"]),
                    tone,
                });
            }
        }
        Value::String(col) => {
            let table = need_table(o, cx, &format!("y names the column \"{col}\""))?;
            out.push(RawSeries {
                name: if default_name == "value" {
                    col.clone()
                } else {
                    default_name
                },
                values: column_nums(table, col)?,
                axis2: None,
                tone: None,
            });
        }
        Value::Object(map) => {
            for (name, data) in map {
                out.push(RawSeries {
                    values: series_values(data, o, cx, name)?,
                    name: name.clone(),
                    axis2: None,
                    tone: None,
                });
            }
        }
        _ => return Err("y must be numbers, a {\"name\": numbers} object or column names.".into()),
    }
    if out.is_empty() {
        return Err("y has no series.".into());
    }
    Ok(out)
}

/// `by`: long rows (x, group, value) become one series per group.
fn pivot(o: &Obj, cx: &Cx, by: &str) -> Result<(Vec<String>, Vec<RawSeries>), String> {
    let table = need_table(o, cx, "by groups rows of a result")?;
    let x_col = get_str(o, &["x"]).ok_or("with by, x must be a column name.")?;
    let y_col = get_str(o, &["y"]).ok_or("with by, y must be a column name.")?;
    let (xi, bi, yi) = (
        column(table, x_col)?,
        column(table, by)?,
        column(table, y_col)?,
    );
    let mut xs: Vec<String> = Vec::new();
    let mut groups: Vec<String> = Vec::new();
    for r in &table.rows {
        let x = r.get(xi).map(label_of).unwrap_or_default();
        let g = r.get(bi).map(label_of).unwrap_or_default();
        if !xs.contains(&x) {
            xs.push(x);
        }
        if !groups.contains(&g) {
            groups.push(g);
        }
    }
    let mut series: Vec<RawSeries> = groups
        .iter()
        .map(|g| RawSeries {
            name: g.clone(),
            values: vec![None; xs.len()],
            axis2: None,
            tone: None,
        })
        .collect();
    for r in &table.rows {
        let x = r.get(xi).map(label_of).unwrap_or_default();
        let g = r.get(bi).map(label_of).unwrap_or_default();
        if let (Some(xp), Some(gp)) = (
            xs.iter().position(|v| *v == x),
            groups.iter().position(|v| *v == g),
        ) {
            series[gp].values[xp] = r.get(yi).and_then(as_num);
        }
    }
    shorten_times(&mut xs);
    Ok((xs, series))
}

// ----- chart ---------------------------------------------------------------

fn locate(axis: &XAxis, v: &Value) -> Option<f64> {
    let text = label_of(v);
    if let Some(i) = axis.labels.iter().position(|l| *l == text) {
        return Some(axis.pos(i));
    }
    if axis.values.is_some() {
        if let Some(n) = as_num(v) {
            return Some(n);
        }
        // "06:10" on an hour axis.
        if let Some((h, m)) = text.split_once(':')
            && let (Ok(h), Ok(m)) = (h.trim().parse::<f64>(), m.trim().parse::<f64>())
        {
            return Some(h + m / 60.0);
        }
    }
    None
}

fn parse_marks(o: &Obj, axis: &XAxis, cx: &mut Cx) -> Vec<Mark> {
    let Some(v) = get(o, &["mark", "marks", "band", "bands", "highlight"]) else {
        return Vec::new();
    };
    let items: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        other => vec![other],
    };
    let mut out = Vec::new();
    for item in items {
        let Some(m) = item.as_object() else { continue };
        let from = get(m, &["from", "start", "at", "x"]);
        let to = get(m, &["to", "end"]).or(from);
        let (Some(from), Some(to)) = (from, to) else {
            cx.warnings.push("a mark needs from and to (or at).".into());
            continue;
        };
        let (Some(a), Some(b)) = (locate(axis, from), locate(axis, to)) else {
            cx.warnings.push(format!(
                "a mark at {} is not on the x axis and was dropped.",
                label_of(from)
            ));
            continue;
        };
        out.push(Mark {
            from: a.min(b),
            to: a.max(b),
            label: get_str(m, &["label", "text"]).map(str::to_string),
            tone: tone_of(m.get("tone"), cx).unwrap_or(Tone::Bad),
        });
    }
    out
}

fn parse_rules(o: &Obj, axis: &XAxis, cx: &mut Cx) -> Vec<Rule> {
    let Some(v) = get(o, &["rule", "rules", "ref", "refs"]) else {
        return Vec::new();
    };
    let items: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        other => vec![other],
    };
    let mut out = Vec::new();
    for item in items {
        let Some(r) = item.as_object() else { continue };
        let label = get_str(r, &["label", "text"]).map(str::to_string);
        let tone = tone_of(r.get("tone"), cx).unwrap_or(Tone::Muted);
        if let Some(y) = get(r, &["y"]).and_then(as_num) {
            out.push(Rule {
                at: y,
                horizontal: true,
                label,
                tone,
            });
        } else if let Some(at) = get(r, &["at", "x"]) {
            match locate(axis, at) {
                Some(pos) => out.push(Rule {
                    at: pos,
                    horizontal: false,
                    label,
                    tone,
                }),
                None => cx.warnings.push(format!(
                    "a rule at {} is not on the x axis and was dropped.",
                    label_of(at)
                )),
            }
        }
    }
    out
}

fn parse_chart(o: &Obj, kind: ChartKind, donut: bool, cx: &mut Cx) -> Result<Chart, String> {
    let (mut labels, mut raw) = match get_str(o, &["by"]) {
        Some(by) => pivot(o, cx, by)?,
        None => (read_x(o, cx)?, read_series(o, cx)?),
    };
    if labels.is_empty() {
        return Err("there are no points to draw.".into());
    }
    if labels.len() > MAX_POINTS {
        cx.warnings
            .push(format!("only the first {MAX_POINTS} points are drawn."));
        labels.truncate(MAX_POINTS);
    }
    if raw.len() > MAX_SERIES {
        cx.warnings
            .push(format!("only the first {MAX_SERIES} series are drawn."));
        raw.truncate(MAX_SERIES);
    }
    let n = labels.len();
    for s in &mut raw {
        if s.values.len() != n {
            cx.warnings.push(format!(
                "series \"{}\" has {} values for {} labels; it was {}.",
                s.name,
                s.values.len(),
                n,
                if s.values.len() < n { "padded" } else { "cut" }
            ));
            s.values.resize(n, None);
        }
    }

    // Second scale, per-series colours.
    let y2: Vec<String> = match get(o, &["y2", "right"]) {
        Some(Value::Array(a)) => a.iter().map(label_of).collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    };
    let tones = get(o, &["tones", "colors"]).and_then(Value::as_object);
    let single_tone = tone_of(o.get("tone"), cx);
    let single = raw.len() == 1;
    let series: Vec<Series> = raw
        .into_iter()
        .enumerate()
        .map(|(i, s)| {
            let named = tones
                .and_then(|t| t.get(&s.name))
                .and_then(Value::as_str)
                .and_then(Tone::parse);
            Series {
                axis2: s.axis2.unwrap_or_else(|| y2.contains(&s.name)),
                tone: s
                    .tone
                    .or(named)
                    .or(if single { single_tone } else { None })
                    .unwrap_or(Tone::CYCLE[i % Tone::CYCLE.len()]),
                name: s.name,
                values: s.values,
            }
        })
        .collect();

    let numeric = matches!(kind, ChartKind::Line | ChartKind::Area)
        .then(|| {
            labels
                .iter()
                .map(|l| as_num(&Value::String(l.clone())))
                .collect::<Option<Vec<f64>>>()
        })
        .flatten();
    let x = XAxis {
        labels,
        values: numeric,
    };
    let marks = parse_marks(o, &x, cx);
    let rules = parse_rules(o, &x, cx);
    let text = get(o, &["text"])
        .and_then(Value::as_array)
        .map(|a| a.iter().map(label_of).collect());
    let default_height = match kind {
        ChartKind::Pie => 160.0,
        _ => 180.0,
    };
    Ok(Chart {
        kind,
        title: get_str(o, &["title"]).map(str::to_string),
        legend: get_bool(o, &["legend"]).unwrap_or(series.len() > 1),
        series,
        x,
        marks,
        rules,
        unit: get_str(o, &["unit"]).map(str::to_string),
        stack: get_bool(o, &["stack", "stacked"]).unwrap_or(false),
        labels: get_bool(o, &["labels", "value_labels"]).unwrap_or(matches!(kind, ChartKind::HBar)),
        text,
        donut: donut || get_bool(o, &["donut"]).unwrap_or(false),
        height: get(o, &["h", "height"])
            .and_then(as_num)
            .map_or(default_height, |h| h.clamp(80.0, 420.0) as f32),
    })
}

// ----- stats ---------------------------------------------------------------

fn parse_stats(o: &Obj, cx: &mut Cx) -> Result<Vec<Stat>, String> {
    let mut out = Vec::new();
    let one;
    let items: Vec<&Value> = match get(o, &["items", "tiles", "stats", "data"]) {
        Some(Value::Array(a)) => a.iter().collect(),
        _ => {
            one = Value::Object(o.clone());
            vec![&one]
        }
    };
    for item in items {
        let stat = match item {
            Value::Array(a) => {
                let value = a.first().map(label_of).unwrap_or_default();
                let label = a.get(1).map(label_of).unwrap_or_default();
                let tone = tone_of(a.get(2), cx);
                let note = a.get(3).map(label_of).filter(|n| !n.is_empty());
                Stat {
                    value,
                    label,
                    tone,
                    note,
                }
            }
            Value::Object(m) => {
                let mut value = m.get("value").or(m.get("v")).map(|v| match v {
                    Value::Number(n) => fmt_num(n.as_f64().unwrap_or(0.0)),
                    other => label_of(other),
                });
                if let (Some(v), Some(unit)) =
                    (value.as_mut(), m.get("unit").and_then(Value::as_str))
                {
                    v.push_str(unit);
                }
                Stat {
                    value: value.ok_or("a stat has no value.")?,
                    label: get_str(m, &["label", "name", "title"])
                        .unwrap_or_default()
                        .to_string(),
                    tone: tone_of(m.get("tone"), cx),
                    note: get_str(m, &["note", "delta"]).map(str::to_string),
                }
            }
            other => Stat {
                value: label_of(other),
                label: String::new(),
                tone: None,
                note: None,
            },
        };
        out.push(stat);
    }
    if out.is_empty() {
        return Err("there are no stats.".into());
    }
    if out.len() > MAX_STATS {
        cx.warnings
            .push(format!("only the first {MAX_STATS} stats are drawn."));
        out.truncate(MAX_STATS);
    }
    Ok(out)
}

// ----- table ---------------------------------------------------------------

fn parse_table(o: &Obj, cx: &mut Cx) -> Result<DataTable, String> {
    let limit = get(o, &["limit"])
        .and_then(as_num)
        .map_or(DEFAULT_TABLE_ROWS, |n| {
            (n as usize).clamp(1, MAX_TABLE_ROWS)
        });
    let col_tones = get(o, &["tone", "tones"]).and_then(Value::as_object);
    let wanted: Option<Vec<String>> = get(o, &["cols", "columns"])
        .and_then(Value::as_array)
        .map(|a| a.iter().map(label_of).collect());

    let (mut columns, mut source_rows, from_table): (Vec<String>, Vec<Vec<Value>>, bool) =
        match get(o, &["rows"]).and_then(Value::as_array) {
            Some(rows) => {
                let columns = wanted.clone().ok_or("an inline table needs cols.")?;
                let rows = rows
                    .iter()
                    .map(|r| r.as_array().cloned().unwrap_or_default())
                    .collect();
                (columns, rows, false)
            }
            None => {
                let table = need_table(o, cx, "the table has no rows")?;
                let names = wanted.clone().unwrap_or_else(|| table.columns.clone());
                let idx: Vec<usize> = names
                    .iter()
                    .map(|n| column(table, n))
                    .collect::<Result<_, _>>()?;
                let rows = table
                    .rows
                    .iter()
                    .map(|r| {
                        idx.iter()
                            .map(|i| r.get(*i).cloned().unwrap_or(Value::Null))
                            .collect()
                    })
                    .collect();
                (names, rows, true)
            }
        };
    if columns.len() > MAX_TABLE_COLS {
        cx.warnings.push(format!(
            "only the first {MAX_TABLE_COLS} columns are drawn."
        ));
        columns.truncate(MAX_TABLE_COLS);
        for r in &mut source_rows {
            r.truncate(MAX_TABLE_COLS);
        }
    }
    let total = source_rows.len();
    source_rows.truncate(limit);
    let numeric: Vec<bool> = (0..columns.len())
        .map(|c| {
            let cells: Vec<&Value> = source_rows
                .iter()
                .filter_map(|r| r.get(c))
                .map(|v| match v {
                    Value::Object(m) => m.get("v").unwrap_or(&Value::Null),
                    other => other,
                })
                .filter(|v| !v.is_null())
                .collect();
            !cells.is_empty()
                && cells
                    .iter()
                    .all(|v| v.is_number() || (from_table && as_num(v).is_some()))
        })
        .collect();
    let rows = source_rows
        .iter()
        .map(|r| {
            (0..columns.len())
                .map(|c| {
                    let raw = r.get(c).unwrap_or(&Value::Null);
                    let (value, own_tone) = match raw {
                        Value::Object(m) => (
                            m.get("v").unwrap_or(&Value::Null),
                            m.get("tone").and_then(Value::as_str).and_then(Tone::parse),
                        ),
                        other => (other, None),
                    };
                    let text = match value {
                        Value::Number(n) if numeric[c] => fmt_num(n.as_f64().unwrap_or(0.0)),
                        Value::String(s) if numeric[c] && from_table => {
                            as_num(value).map(fmt_num).unwrap_or_else(|| s.clone())
                        }
                        Value::Null => "–".to_string(),
                        other => label_of(other),
                    };
                    let col_tone = col_tones
                        .and_then(|t| t.get(&columns[c]))
                        .and_then(Value::as_str)
                        .and_then(Tone::parse);
                    Cell {
                        text,
                        tone: own_tone.or(col_tone),
                    }
                })
                .collect()
        })
        .collect();
    Ok(DataTable {
        title: get_str(o, &["title"]).map(str::to_string),
        columns,
        rows,
        numeric,
        more: total.saturating_sub(limit),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::NoTables;
    use serde_json::json;

    fn doc(v: Value) -> Doc {
        parse(&v.to_string(), &NoTables).unwrap()
    }

    fn chart(d: &Doc) -> &Chart {
        match &d.blocks[0] {
            Block::Chart(c) => c,
            other => panic!("not a chart: {other:?}"),
        }
    }

    #[test]
    fn a_line_chart_with_two_scales_and_a_band() {
        let d = doc(json!({
            "type": "line", "title": "Sessions and orders",
            "x": [10, 11, 12, 13, 14, 15, 16, 17],
            "y": {"sessions": [4000, 4100, 4050, 4200, 4100, 4200, 4150, 4200],
                  "orders": [240, 250, 255, 260, 40, 30, 35, 250]},
            "y2": ["orders"], "tones": {"sessions": "muted"},
            "mark": [{"from": 14, "to": 16, "label": "orders -85%"}],
        }));
        let c = chart(&d);
        assert_eq!(c.kind, ChartKind::Line);
        assert_eq!(c.series.len(), 2);
        assert!(!c.series[0].axis2 && c.series[1].axis2);
        assert_eq!(c.series[0].tone, Tone::Muted);
        assert_eq!(c.x.values.as_ref().unwrap()[0], 10.0);
        assert_eq!((c.marks[0].from, c.marks[0].to), (14.0, 16.0));
        assert_eq!(c.marks[0].tone, Tone::Bad);
        assert!(c.uses_axis2() && c.legend);
    }

    #[test]
    fn numeric_hour_axis_takes_a_clock_time_rule() {
        let d = doc(json!({
            "type": "line", "x": ["00", "01", "02", "03", "04", "05", "06", "07"],
            "y": [1, 1, 1, 1, 1, 1, 5, 8],
            "rule": [{"at": "06:10", "label": "migration 06:10"}],
        }));
        let c = chart(&d);
        assert!((c.rules[0].at - (6.0 + 10.0 / 60.0)).abs() < 1e-9);
        assert!(!c.rules[0].horizontal);
    }

    #[test]
    fn bars_match_marks_by_label() {
        let d = doc(json!({
            "type": "bar", "x": ["10", "11", "12", "13", "14"],
            "y": [0, 0, 0, 1180, 1225], "labels": true,
            "mark": [{"from": "13", "to": "14"}],
        }));
        let c = chart(&d);
        assert_eq!(c.x.values, None);
        assert_eq!((c.marks[0].from, c.marks[0].to), (3.0, 4.0));
    }

    #[test]
    fn data_comes_from_the_last_tool_result() {
        let table = Table::from_tool_output(
            "<untrusted>{\"columns\":[\"hour\",\"sessions\",\"orders\"],\"rows\":[[10,\"4000\",240],[11,4100,\"250\"]]}</untrusted>",
        )
        .unwrap();
        let tables = vec![("run_select".to_string(), table)];
        let d = parse(
            r#"{"type":"line","x":"hour","y":["sessions","orders"],"y2":["orders"]}"#,
            &tables,
        )
        .unwrap();
        let c = chart(&d);
        assert_eq!(c.series[0].values, vec![Some(4000.0), Some(4100.0)]);
        assert_eq!(c.series[1].values, vec![Some(240.0), Some(250.0)]);
        // A wrong column says what exists.
        let err = parse(r#"{"type":"bar","x":"hour","y":"nope"}"#, &tables).unwrap_err();
        assert!(
            err.0.contains("nope") && err.0.contains("sessions"),
            "{err}"
        );
        // No result to read from.
        let err = parse(r#"{"type":"bar","x":"hour","y":"orders"}"#, &NoTables).unwrap_err();
        assert!(err.0.contains("no result"), "{err}");
    }

    #[test]
    fn long_rows_pivot_into_series() {
        let table = Table {
            columns: vec!["hour".into(), "device".into(), "errors".into()],
            rows: vec![
                vec![json!("10"), json!("mobile"), json!(3)],
                vec![json!("10"), json!("desktop"), json!(1)],
                vec![json!("11"), json!("mobile"), json!(5)],
            ],
        };
        let tables = vec![("run_select".to_string(), table)];
        let d = parse(
            r#"{"type":"bar","x":"hour","y":"errors","by":"device","stack":true}"#,
            &tables,
        )
        .unwrap();
        let c = chart(&d);
        assert_eq!(c.series.len(), 2);
        assert_eq!(c.series[0].name, "mobile");
        assert_eq!(c.series[1].values, vec![Some(1.0), None]);
    }

    #[test]
    fn stats_and_tables() {
        let d = doc(json!([
            {"type": "stats", "items": [["4,150", "sessions / hour"], ["36", "orders / hour", "bad"],
                                          {"value": 7.9, "unit": " s", "label": "p95", "tone": "good"}]},
            {"type": "table", "cols": ["step", "errors"],
             "rows": [["payment", 2914], ["shipping", 47], ["x", {"v": 1, "tone": "bad"}]],
             "tone": {"step": "muted"}}
        ]));
        let Block::Stats(s) = &d.blocks[0] else {
            panic!()
        };
        assert_eq!(s[1].tone, Some(Tone::Bad));
        assert_eq!(s[2].value, "7.9 s");
        let Block::Table(t) = &d.blocks[1] else {
            panic!()
        };
        assert_eq!(t.numeric, vec![false, true]);
        assert_eq!(t.rows[0][1].text, "2,914");
        assert_eq!(t.rows[2][1].tone, Some(Tone::Bad));
        assert_eq!(t.rows[0][0].tone, Some(Tone::Muted));
    }

    #[test]
    fn time_labels_are_shortened() {
        let d = doc(
            json!({"type": "bar", "x": ["2026-12-12T14:00:00+00:00", "2026-12-12T15:00:00+00:00"], "y": [1, 2]}),
        );
        assert_eq!(chart(&d).x.labels, vec!["14:00", "15:00"]);
        let d = doc(json!({"type": "bar", "x": ["2026-12-11", "2026-12-12"], "y": [1, 2]}));
        assert_eq!(chart(&d).x.labels, vec!["12-11", "12-12"]);
    }

    #[test]
    fn mistakes_are_fixed_or_explained() {
        // Short series are padded and noted.
        let d = doc(json!({"type": "line", "x": [1, 2, 3], "y": [5, 6]}));
        assert_eq!(chart(&d).series[0].values.len(), 3);
        assert!(!d.warnings.is_empty());
        for bad in [
            "not json",
            "[]",
            r#"{"type":"radar","x":[1],"y":[1]}"#,
            r#"{"type":"line","y":[1]}"#,
            r#"{"type":"line","x":[1]}"#,
            r#"{"type":"table","cols":["a"]}"#,
        ] {
            assert!(parse(bad, &NoTables).is_err(), "{bad}");
        }
    }

    #[test]
    fn size_limits_hold() {
        let xs: Vec<usize> = (0..1000).collect();
        let d = doc(json!({"type": "line", "x": xs.clone(), "y": xs}));
        assert_eq!(chart(&d).x.len(), MAX_POINTS);
    }
}
