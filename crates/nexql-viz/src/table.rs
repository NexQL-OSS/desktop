//! Rows a spec can point at instead of repeating them.

use serde_json::Value;

/// A result set: column names and rows of JSON values.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

/// Most rows kept from one tool result.
const MAX_ROWS: usize = 2000;

impl Table {
    /// Finds `{"columns": [...], "rows": [[...]]}` in a tool result, which may
    /// be wrapped in text. Row objects (`[{"a": 1}]`) are accepted too.
    pub fn from_tool_output(text: &str) -> Option<Table> {
        let mut rest = text;
        while let Some(at) = rest.find('{') {
            let candidate = &rest[at..];
            let mut stream = serde_json::Deserializer::from_str(candidate).into_iter::<Value>();
            // Not a table (or nested deeper): fall through and move past this brace.
            if let Some(Ok(value)) = stream.next()
                && let Some(table) = Table::from_value(&value)
            {
                return Some(table);
            }
            rest = &candidate[1..];
        }
        None
    }

    pub fn from_value(value: &Value) -> Option<Table> {
        let obj = value.as_object()?;
        let rows = obj.get("rows")?.as_array()?;
        if let Some(columns) = obj.get("columns").and_then(Value::as_array) {
            let columns: Vec<String> = columns
                .iter()
                .map(|c| match c {
                    Value::String(s) => s.clone(),
                    Value::Object(o) => o
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    other => other.to_string(),
                })
                .collect();
            if columns.is_empty() {
                return None;
            }
            let rows = rows
                .iter()
                .take(MAX_ROWS)
                .filter_map(|r| r.as_array().cloned())
                .collect();
            return Some(Table { columns, rows });
        }
        // Rows as objects.
        let first = rows.first()?.as_object()?;
        let columns: Vec<String> = first.keys().cloned().collect();
        let rows = rows
            .iter()
            .take(MAX_ROWS)
            .filter_map(|r| {
                let o = r.as_object()?;
                Some(
                    columns
                        .iter()
                        .map(|c| o.get(c).cloned().unwrap_or(Value::Null))
                        .collect(),
                )
            })
            .collect();
        Some(Table { columns, rows })
    }

    /// Case-insensitive column lookup.
    pub fn col(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c == name).or_else(|| {
            self.columns
                .iter()
                .position(|c| c.eq_ignore_ascii_case(name))
        })
    }
}

/// Where a spec's `from` finds its rows.
pub trait Tables {
    /// `from` is `last` (the newest result that has rows), a tool name
    /// (the newest result of that tool) or `#n` (the n-th result, from 1).
    fn find(&self, from: &str) -> Option<&Table>;
}

/// No tool results: specs must carry their data.
pub struct NoTables;

impl Tables for NoTables {
    fn find(&self, _: &str) -> Option<&Table> {
        None
    }
}

impl Tables for Vec<(String, Table)> {
    fn find(&self, from: &str) -> Option<&Table> {
        let from = from.trim();
        if from.is_empty() || from.eq_ignore_ascii_case("last") {
            return self.last().map(|(_, t)| t);
        }
        if let Some(n) = from.strip_prefix('#').and_then(|n| n.parse::<usize>().ok()) {
            return self.get(n.checked_sub(1)?).map(|(_, t)| t);
        }
        self.iter()
            .rev()
            .find(|(name, _)| name == from)
            .map(|(_, t)| t)
    }
}
