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

    fn chart(d: &Doc) -> Chart {
        match &d.blocks[0] {
            Block::Chart(c) => c.clone(),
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

    #[test]
    fn errors_name_the_block_and_display_plainly() {
        let err = VizError("plain message".into());
        assert_eq!(err.to_string(), "plain message");
        let boxed: Box<dyn std::error::Error> = Box::new(err.clone());
        assert_eq!(boxed.to_string(), "plain message");

        let e = parse("5", &NoTables).unwrap_err();
        assert!(e.0.contains("expected an object or an array"), "{e}");
        let e = parse("[1]", &NoTables).unwrap_err();
        assert!(e.0.contains("block 1: expected an object"), "{e}");
        let e = parse(r#"{"kind":"radar","x":[1],"y":[1]}"#, &NoTables).unwrap_err();
        assert!(e.0.contains("block 1 (radar)"), "{e}");
        let e = parse(r#"{"x":[],"y":[1]}"#, &NoTables).unwrap_err();
        assert!(e.0.contains("block 1 (chart): there are no points"), "{e}");
    }

    #[test]
    fn wrapper_objects_and_block_limits() {
        let d = doc(json!({"blocks": [{"type": "stats", "items": [[1, "a"]]}]}));
        assert_eq!(d.blocks.len(), 1);
        assert!(d.warnings.is_empty());

        let many: Vec<Value> = (0..13)
            .map(|i| json!({"type": "stats", "items": [[i, "a"]]}))
            .collect();
        let d = doc(Value::Array(many));
        assert_eq!(d.blocks.len(), MAX_BLOCKS);
        assert!(d.warnings[0].contains("only the first 12 blocks"));
    }

    #[test]
    fn block_kinds_are_inferred_or_named() {
        let d = doc(json!([
            {"items": [[1, "a"]]},
            {"cols": ["a"], "rows": [["1"]]},
            {"x": [1, 2], "y": [1, 2]},
        ]));
        assert!(matches!(d.blocks[0], Block::Stats(_)));
        assert!(matches!(d.blocks[1], Block::Table(_)));
        assert!(matches!(&d.blocks[2], Block::Chart(c) if c.kind == ChartKind::Line));

        for (name, kind) in [
            ("Area", ChartKind::Area),
            ("column", ChartKind::Bar),
            ("columns", ChartKind::Bar),
            ("barh", ChartKind::HBar),
            ("hbar", ChartKind::HBar),
            ("pie", ChartKind::Pie),
            ("donut", ChartKind::Pie),
        ] {
            let c = chart(&doc(json!({"type": name, "x": ["a", "b"], "y": [1, 2]}))).clone();
            assert_eq!(c.kind, kind, "{name}");
            assert_eq!(c.donut, name == "donut", "{name}");
        }
        assert!(chart(&doc(json!({"type": "hbar", "x": ["a"], "y": [1]}))).labels);
        assert!(!chart(&doc(json!({"type": "bar", "x": ["a"], "y": [1]}))).labels);
        for name in ["kpi", "tiles", "stat"] {
            let d = doc(json!({"type": name, "items": [[1, "a"]]}));
            assert!(matches!(d.blocks[0], Block::Stats(_)), "{name}");
        }
    }

    #[test]
    fn chart_height_is_clamped_and_pies_are_shorter() {
        let h = |v: Value| chart(&doc(v)).height;
        assert_eq!(h(json!({"type": "pie", "x": ["a"], "y": [1]})), 160.0);
        assert_eq!(h(json!({"type": "bar", "x": ["a"], "y": [1]})), 180.0);
        assert_eq!(
            h(json!({"type": "bar", "x": ["a"], "y": [1], "h": 10})),
            80.0
        );
        assert_eq!(
            h(json!({"type": "bar", "x": ["a"], "y": [1], "height": 9000})),
            420.0
        );
        assert_eq!(
            h(json!({"type": "bar", "x": ["a"], "y": [1], "h": "120"})),
            120.0
        );
        let c = chart(&doc(
            json!({"type": "bar", "x": ["a"], "y": [1], "donut": true}),
        ));
        assert!(c.donut);
    }

    #[test]
    fn loose_values_are_read_as_numbers_and_labels() {
        let c = chart(&doc(json!({
            "type": "bar",
            "x": [true, 1.5, null, {"a": 1}],
            "y": ["1,200", "45%", "3", null],
        })));
        assert_eq!(c.x.labels[0], "true");
        assert_eq!(c.x.labels[2], "");
        assert_eq!(c.x.labels[3], r#"{"a":1}"#);
        assert_eq!(
            c.series[0].values,
            vec![Some(1200.0), Some(45.0), Some(3.0), None]
        );
        assert_eq!(c.series[0].name, "value");

        let c = chart(&doc(
            json!({"type": "line", "name": "Revenue", "x": [1], "y": [5]}),
        ));
        assert_eq!(c.series[0].name, "Revenue");
    }

    #[test]
    fn time_labels_depend_on_their_span() {
        let labels = |xs: Value| {
            chart(&doc(json!({"type": "bar", "x": xs, "y": [1, 2]})))
                .x
                .labels
                .clone()
        };
        assert_eq!(
            labels(json!(["2026-12-12 14:00", "2026-12-12 15:30"])),
            ["14:00", "15:30"]
        );
        assert_eq!(
            labels(json!(["2026-12-11T00:00:00", "2026-12-12T00:00:00"])),
            ["12-11", "12-12"]
        );
        assert_eq!(
            labels(json!(["2026-12-11 09:00", "2026-12-12 10:00"])),
            ["12-11 09:00", "12-12 10:00"]
        );
        assert_eq!(
            labels(json!(["2025-12-31", "2026-01-01"])),
            ["2025-12-31", "2026-01-01"]
        );
        assert_eq!(
            labels(json!(["abcd-12-12 14:00", "x"])),
            ["abcd-12-12 14:00", "x"]
        );
    }

    #[test]
    fn x_must_be_labels_or_a_known_column() {
        let e = parse(r#"{"type":"line","x":5,"y":[1]}"#, &NoTables).unwrap_err();
        assert!(e.0.contains("x must be a list"), "{e}");
        let e = parse(r#"{"type":"line","x":"hour","y":[1]}"#, &NoTables).unwrap_err();
        assert!(e.0.contains("no result"), "{e}");
        let tables = vec![(
            "q".to_string(),
            Table {
                columns: vec!["hour".into()],
                rows: vec![vec![json!("09")]],
            },
        )];
        let e = parse(r#"{"type":"line","x":"nope","y":[1]}"#, &tables).unwrap_err();
        assert!(e.0.contains("columns: hour"), "{e}");
        let c = chart(&parse(r#"{"type":"bar","x":"hour","y":[1]}"#, &tables).unwrap());
        assert_eq!(c.x.labels, ["09"]);
    }

    #[test]
    fn series_can_be_given_in_every_shape() {
        // Rows of numbers, named by "names" (the rest get numbered).
        let c = chart(&doc(json!({
            "type": "line", "x": [1, 2], "y": [[1, 2], [3, 4]], "names": ["up"],
        })));
        assert_eq!(c.series[0].name, "up");
        assert_eq!(c.series[1].name, "series 2");
        assert_eq!(c.series[1].values, vec![Some(3.0), Some(4.0)]);

        // Objects with their own name, tone, axis and values under another key.
        let c = chart(&doc(json!({
            "type": "line", "x": [1, 2],
            "y": [
                {"name": "a", "y": [1, 2], "tone": "teal", "axis2": true},
                {"values": [3, 4]},
                {"name": "b", "y": [3, 4], "tone": "chartreuse"},
            ],
        })));
        assert_eq!(c.series[0].tone, Tone::Teal);
        assert!(c.series[0].axis2);
        assert_eq!(c.series[1].name, "series 2");
        assert_eq!(c.series[2].tone, Tone::CYCLE[2]);

        let e = parse(r#"{"type":"line","x":[1],"y":[{"name":"c"}]}"#, &NoTables).unwrap_err();
        assert!(e.0.contains("series \"c\" has no y"), "{e}");
        let e = parse(
            r#"{"type":"line","x":[1],"y":[{"name":"d","y":true}]}"#,
            &NoTables,
        )
        .unwrap_err();
        assert!(e.0.contains("series \"d\" must be a list"), "{e}");
        let e = parse(r#"{"type":"line","x":[1],"y":{"e":true}}"#, &NoTables).unwrap_err();
        assert!(e.0.contains("series \"e\" must be a list"), "{e}");

        // Column names need a result to read from.
        let e = parse(r#"{"type":"bar","x":[1],"y":["a","b"]}"#, &NoTables).unwrap_err();
        assert!(e.0.contains("names columns"), "{e}");
        let e = parse(r#"{"type":"bar","x":[1],"y":"orders"}"#, &NoTables).unwrap_err();
        assert!(e.0.contains("names the column \"orders\""), "{e}");

        // Shapes that carry no series.
        for bad in [
            r#"{"type":"line","x":[1],"y":true}"#,
            r#"{"type":"line","x":[1],"y":[]}"#,
            r#"{"type":"line","x":[1],"y":{}}"#,
        ] {
            assert!(parse(bad, &NoTables).is_err(), "{bad}");
        }
        let e = parse(r#"{"type":"line","x":[1],"y":{}}"#, &NoTables).unwrap_err();
        assert!(e.0.contains("y has no series"), "{e}");
    }

    #[test]
    fn column_series_use_the_column_name_unless_named() {
        let tables = vec![(
            "q".to_string(),
            Table {
                columns: vec!["hour".into(), "orders".into(), "sessions".into()],
                rows: vec![
                    vec![json!("09"), json!(4), json!(90)],
                    vec![json!("10"), json!(6), json!(120)],
                ],
            },
        )];
        let c = chart(&parse(r#"{"type":"line","x":"hour","y":"orders"}"#, &tables).unwrap());
        assert_eq!(c.series[0].name, "orders");
        let c = chart(
            &parse(
                r#"{"type":"line","x":"hour","y":"orders","name":"Orders"}"#,
                &tables,
            )
            .unwrap(),
        );
        assert_eq!(c.series[0].name, "Orders");
        let c = chart(
            &parse(
                r#"{"type":"line","x":"hour","y":[{"name":"s","col":"sessions"}]}"#,
                &tables,
            )
            .unwrap(),
        );
        assert_eq!(c.series[0].values, vec![Some(90.0), Some(120.0)]);
    }

    #[test]
    fn too_many_or_mismatched_series_are_cut_or_padded_with_notes() {
        let nine: serde_json::Map<String, Value> =
            (0..9).map(|i| (format!("s{i}"), json!([1, 2]))).collect();
        let d = doc(json!({"type": "line", "x": [1, 2], "y": nine}));
        assert_eq!(chart(&d).series.len(), MAX_SERIES);
        assert!(
            d.warnings
                .iter()
                .any(|w| w.contains("only the first 8 series"))
        );

        let d = doc(json!({"type": "line", "x": [1, 2], "y": [1, 2, 3]}));
        assert_eq!(chart(&d).series[0].values.len(), 2);
        assert!(d.warnings.iter().any(|w| w.contains("it was cut")));

        let d = doc(json!({"type": "line", "x": [1, 2, 3], "y": [1]}));
        assert!(d.warnings.iter().any(|w| w.contains("it was padded")));

        let long: Vec<usize> = (0..(MAX_POINTS + 5)).collect();
        let d = doc(json!({"type": "line", "x": long.clone(), "y": long}));
        assert!(
            d.warnings
                .iter()
                .any(|w| w.contains("only the first 400 points"))
        );
    }

    #[test]
    fn second_scale_colours_and_text_are_read() {
        let c = chart(&doc(json!({
            "type": "line", "x": [1, 2],
            "y": {"a": [1, 2], "b": [3, 4], "c": [5, 6]},
            "y2": "b", "tones": {"a": "blue"},
        })));
        assert!(c.series[1].axis2 && !c.series[0].axis2);
        assert_eq!(c.series[0].tone, Tone::Blue);
        assert_eq!(c.series[2].tone, Tone::CYCLE[2]);
        assert!(c.legend);

        let c = chart(&doc(json!({
            "type": "line", "x": [1, 2], "y": {"a": [1, 2], "b": [3, 4]},
            "y2": ["a"], "colors": {"b": "orange"},
        })));
        assert!(c.series[0].axis2);
        assert_eq!(c.series[1].tone, Tone::Warn);

        let c = chart(&doc(json!({
            "type": "line", "x": [1, 2], "y": [1, 2], "y2": 5, "tone": "purple",
        })));
        assert!(!c.series[0].axis2);
        assert_eq!(c.series[0].tone, Tone::Purple);

        let c = chart(&doc(json!({
            "type": "bar", "x": ["a", "b"],
            "y": [{"name": "s", "y": [1, 2], "tone": "teal"}],
            "text": ["one", 2], "legend": false, "stack": true,
            "unit": "ms", "title": "T",
        })));
        assert_eq!(c.series[0].tone, Tone::Teal);
        assert_eq!(c.text, Some(vec!["one".to_string(), "2".to_string()]));
        assert!(!c.legend && c.stack);
        assert_eq!(c.unit.as_deref(), Some("ms"));
        assert_eq!(c.title.as_deref(), Some("T"));
    }

    #[test]
    fn area_charts_place_numeric_labels_by_value() {
        let c = chart(&doc(
            json!({"type": "area", "x": ["1", "2.5"], "y": [1, 2]}),
        ));
        assert_eq!(c.x.values, Some(vec![1.0, 2.5]));
        let c = chart(&doc(json!({"type": "line", "x": ["a", "2"], "y": [1, 2]})));
        assert_eq!(c.x.values, None);
    }

    #[test]
    fn marks_are_ordered_checked_and_toned() {
        let d = doc(json!({
            "type": "line", "x": [1, 2, 3, 4], "y": [1, 2, 3, 4],
            "mark": {"from": 2, "label": "spike"},
        }));
        let c = chart(&d);
        assert_eq!((c.marks[0].from, c.marks[0].to), (2.0, 2.0));
        assert_eq!(c.marks[0].label.as_deref(), Some("spike"));
        assert_eq!(c.marks[0].tone, Tone::Bad);

        let d = doc(json!({
            "type": "line", "x": [1, 2, 3, 4], "y": [1, 2, 3, 4],
            "marks": [
                "not an object",
                {"from": 3, "to": 1, "tone": "good"},
                {"from": 2.5, "to": 3.5, "tone": "nope"},
                {"label": "no bounds"},
                {"from": "nope", "to": "nope"},
            ],
        }));
        let c = chart(&d);
        assert_eq!(c.marks.len(), 2);
        assert_eq!((c.marks[0].from, c.marks[0].to), (1.0, 3.0));
        assert_eq!(c.marks[0].tone, Tone::Good);
        assert_eq!((c.marks[1].from, c.marks[1].to), (2.5, 3.5));
        assert_eq!(c.marks[1].tone, Tone::Bad);
        assert!(d.warnings.iter().any(|w| w.contains("needs from and to")));
        assert!(d.warnings.iter().any(|w| w.contains("not on the x axis")));
        assert!(
            d.warnings
                .iter()
                .any(|w| w.contains("unknown tone \"nope\""))
        );
    }

    #[test]
    fn rules_are_horizontal_values_or_vertical_positions() {
        let d = doc(json!({
            "type": "line", "x": [1, 2, 3, 4], "y": [1, 2, 3, 4],
            "rules": [
                "skip me",
                {"y": 50, "label": "target"},
                {"at": 3, "label": "deploy", "tone": "warn"},
                {"at": "nope"},
                {"label": "nothing to place"},
            ],
        }));
        let c = chart(&d);
        assert_eq!(c.rules.len(), 2);
        assert!(c.rules[0].horizontal && c.rules[0].at == 50.0);
        assert_eq!(c.rules[0].tone, Tone::Muted);
        assert!(!c.rules[1].horizontal && c.rules[1].at == 3.0);
        assert_eq!(c.rules[1].tone, Tone::Warn);
        assert!(d.warnings.iter().any(|w| w.contains("rule at nope")));

        let c = chart(&doc(json!({
            "type": "line", "x": [1, 2, 3, 4], "y": [1, 2, 3, 4],
            "ref": {"y": 2},
        })));
        assert_eq!(c.rules.len(), 1);
    }

    #[test]
    fn pivot_reports_what_is_missing() {
        let tables = vec![(
            "q".to_string(),
            Table {
                columns: vec!["hour".into(), "device".into(), "errors".into()],
                rows: vec![vec![json!("10"), json!("mobile"), json!(3)]],
            },
        )];
        let e = parse(r#"{"type":"bar","y":"errors","by":"device"}"#, &tables).unwrap_err();
        assert!(e.0.contains("x must be a column name"), "{e}");
        let e = parse(r#"{"type":"bar","x":"hour","by":"device"}"#, &tables).unwrap_err();
        assert!(e.0.contains("y must be a column name"), "{e}");
        let e = parse(
            r#"{"type":"bar","x":"hour","y":"errors","by":"nope"}"#,
            &tables,
        )
        .unwrap_err();
        assert!(e.0.contains("columns: hour"), "{e}");
        let e = parse(
            r#"{"type":"bar","x":"hour","y":"errors","by":"device"}"#,
            &NoTables,
        )
        .unwrap_err();
        assert!(e.0.contains("groups rows"), "{e}");
    }

    #[test]
    fn stat_tiles_accept_arrays_objects_and_plain_values() {
        let d = doc(json!({"type": "stats", "items": [
            "plain",
            42,
            [1, "label", "good", "up 3%"],
            {"v": "5 ms", "name": "latency", "delta": "+2"},
            {"value": 3, "unit": "%", "title": "share", "note": "of total"},
        ]}));
        let Block::Stats(s) = &d.blocks[0] else {
            panic!()
        };
        assert_eq!(s[0].value, "plain");
        assert_eq!(s[1].value, "42");
        assert_eq!(s[2].tone, Some(Tone::Good));
        assert_eq!(s[2].note.as_deref(), Some("up 3%"));
        assert_eq!(s[3].value, "5 ms");
        assert_eq!(s[3].label, "latency");
        assert_eq!(s[3].note.as_deref(), Some("+2"));
        assert!(s[4].value.starts_with('3') && s[4].value.ends_with('%'));
        assert_eq!(s[4].label, "share");

        let single = doc(json!({"type": "stat", "value": 7, "label": "n"}));
        let Block::Stats(s) = &single.blocks[0] else {
            panic!()
        };
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].label, "n");

        let e = parse(r#"{"type":"stats","items":[{"label":"x"}]}"#, &NoTables).unwrap_err();
        assert!(e.0.contains("no value"), "{e}");
        let e = parse(r#"{"type":"stats","items":[]}"#, &NoTables).unwrap_err();
        assert!(e.0.contains("no stats"), "{e}");

        let many: Vec<Value> = (0..9).map(|i| json!([i, "x"])).collect();
        let d = doc(json!({"type": "stats", "items": many}));
        let Block::Stats(s) = &d.blocks[0] else {
            panic!()
        };
        assert_eq!(s.len(), MAX_STATS);
        assert!(
            d.warnings
                .iter()
                .any(|w| w.contains("only the first 8 stats"))
        );
    }

    #[test]
    fn inline_tables_limit_rows_and_columns_and_mark_nulls() {
        let d = doc(json!({
            "type": "table", "title": "T", "cols": ["a", "b"],
            "rows": [[1, "x"], [2, "y"], [3, "z"]], "limit": 2,
        }));
        let Block::Table(t) = &d.blocks[0] else {
            panic!()
        };
        assert_eq!(t.title.as_deref(), Some("T"));
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.more, 1);
        assert_eq!(t.numeric, vec![true, false]);

        let d = doc(json!({"type": "table", "cols": ["a"], "rows": [[1], [2]], "limit": 0}));
        let Block::Table(t) = &d.blocks[0] else {
            panic!()
        };
        assert_eq!(t.rows.len(), 1);
        assert_eq!(t.more, 1);

        let d = doc(json!({
            "type": "table", "cols": ["a", "b"],
            "rows": [[null, {"v": null, "tone": "good"}]],
        }));
        let Block::Table(t) = &d.blocks[0] else {
            panic!()
        };
        assert_eq!(t.rows[0][0].text, "–");
        assert_eq!(t.rows[0][1].text, "–");
        assert_eq!(t.rows[0][1].tone, Some(Tone::Good));
        assert_eq!(t.more, 0);

        let wide: Vec<String> = (0..11).map(|i| format!("c{i}")).collect();
        let row: Vec<usize> = (0..11).collect();
        let d = doc(json!({"type": "table", "cols": wide, "rows": [row]}));
        let Block::Table(t) = &d.blocks[0] else {
            panic!()
        };
        assert_eq!(t.columns.len(), MAX_TABLE_COLS);
        assert!(
            d.warnings
                .iter()
                .any(|w| w.contains("only the first 10 columns"))
        );

        let e = parse(r#"{"type":"table","rows":[[1]]}"#, &NoTables).unwrap_err();
        assert!(e.0.contains("needs cols"), "{e}");
    }

    #[test]
    fn tables_bound_to_results_pick_columns_and_format_numbers() {
        let tables = vec![(
            "run_select".to_string(),
            Table {
                columns: vec!["step".into(), "errors".into(), "p95".into()],
                rows: vec![
                    vec![json!("payment"), json!("2914"), json!(7.9)],
                    vec![json!("shipping"), Value::Null, json!(null)],
                ],
            },
        )];
        let d = parse(
            r#"{"type":"table","from":"run_select","cols":["step","errors"],"title":"Errors","tone":{"step":"muted"},"limit":1}"#,
            &tables,
        )
        .unwrap();
        let Block::Table(t) = &d.blocks[0] else {
            panic!()
        };
        assert_eq!(t.columns, ["step", "errors"]);
        assert_eq!(t.numeric, vec![false, true]);
        assert_eq!(t.rows[0][1].text, "2,914");
        assert_eq!(t.rows[0][0].tone, Some(Tone::Muted));
        assert_eq!(t.more, 1);

        let d = parse(r##"{"type":"table","from":"#1","cols":["p95"]}"##, &tables).unwrap();
        let Block::Table(t) = &d.blocks[0] else {
            panic!()
        };
        assert!(t.rows[0][0].text.starts_with("7.9"));
        assert_eq!(t.rows[1][0].text, "–");
        assert!(t.numeric[0]);

        let e = parse(r#"{"type":"table","cols":["nope"]}"#, &tables).unwrap_err();
        assert!(e.0.contains("is not in the result"), "{e}");
        let e = parse(r#"{"type":"table","cols":["a"]}"#, &NoTables).unwrap_err();
        assert!(e.0.contains("no result"), "{e}");
    }

    #[test]
    fn unknown_tones_are_reported_not_fatal() {
        let d = doc(json!({"type": "bar", "x": [1], "y": [1], "tone": "chartreuse"}));
        assert!(d.warnings.iter().any(|w| w.contains("unknown tone")));
        assert_eq!(chart(&d).series[0].tone, Tone::CYCLE[0]);
    }
}
