//! Text made from one result row or cell: what the grid's right-click menu
//! copies, and the filtered queries it writes.

use nexql_desktop_engine::catalog::quote_literal;

use crate::ddl::ident;

/// A value as a SQL literal. Numbers and booleans of those types stay bare;
/// everything else is a quoted literal that the server casts to the column's
/// type.
pub fn sql_literal(value: Option<&str>, pg_type: &str) -> String {
    let Some(value) = value else {
        return "NULL".into();
    };
    let numeric = matches!(
        pg_type,
        "int2" | "int4" | "int8" | "float4" | "float8" | "numeric" | "oid"
    );
    if numeric && value.parse::<f64>().is_ok_and(f64::is_finite) {
        return value.to_string();
    }
    if pg_type == "bool" && matches!(value, "true" | "false") {
        return value.to_string();
    }
    quote_literal(value)
}

/// The row as tab-separated values, with NULL as an empty field.
pub fn row_tsv(values: &[Option<String>]) -> String {
    values
        .iter()
        .map(|v| v.as_deref().unwrap_or("").replace(['\t', '\n', '\r'], " "))
        .collect::<Vec<_>>()
        .join("\t")
}

/// The row as one JSON object. Numbers and booleans of those types stay
/// typed; JSON columns are embedded as JSON when they parse.
pub fn row_json(columns: &[(String, String)], values: &[Option<String>]) -> String {
    let mut object = serde_json::Map::new();
    for ((name, pg_type), value) in columns.iter().zip(values) {
        let json = match value {
            None => serde_json::Value::Null,
            Some(v) => typed_json(v, pg_type),
        };
        object.insert(name.clone(), json);
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(object)).unwrap_or_default()
}

fn typed_json(value: &str, pg_type: &str) -> serde_json::Value {
    match pg_type {
        "int2" | "int4" | "int8" | "float4" | "float8" | "numeric" => {
            serde_json::from_str::<serde_json::Number>(value)
                .map(serde_json::Value::Number)
                .unwrap_or_else(|_| serde_json::Value::String(value.into()))
        }
        "bool" => match value {
            "true" => serde_json::Value::Bool(true),
            "false" => serde_json::Value::Bool(false),
            _ => serde_json::Value::String(value.into()),
        },
        "json" | "jsonb" => {
            serde_json::from_str(value).unwrap_or_else(|_| serde_json::Value::String(value.into()))
        }
        _ => serde_json::Value::String(value.into()),
    }
}

/// An INSERT of the row into `table_ref` (already quoted).
pub fn row_insert(
    table_ref: &str,
    columns: &[(String, String)],
    values: &[Option<String>],
) -> String {
    let names: Vec<String> = columns.iter().map(|(n, _)| ident(n)).collect();
    let literals: Vec<String> = columns
        .iter()
        .zip(values)
        .map(|((_, ty), v)| sql_literal(v.as_deref(), ty))
        .collect();
    format!(
        "INSERT INTO {table_ref} ({})\nVALUES ({});",
        names.join(", "),
        literals.join(", ")
    )
}

/// The statement that produced a result, narrowed to rows where `column`
/// equals (or, with `keep` false, differs from) `value`.
pub fn filter_sql(
    statement: &str,
    column: &str,
    pg_type: &str,
    value: Option<&str>,
    keep: bool,
) -> String {
    let inner = statement.trim().trim_end_matches(';').trim_end();
    let col = format!("q.{}", ident(column));
    let condition = match (value, keep) {
        (None, true) => format!("{col} IS NULL"),
        (None, false) => format!("{col} IS NOT NULL"),
        (Some(v), true) => format!("{col} = {}", sql_literal(Some(v), pg_type)),
        (Some(v), false) => format!("{col} IS DISTINCT FROM {}", sql_literal(Some(v), pg_type)),
    };
    format!("SELECT *\nFROM (\n{inner}\n) AS q\nWHERE {condition};")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols() -> Vec<(String, String)> {
        vec![
            ("id".into(), "int4".into()),
            ("name".into(), "text".into()),
            ("ok".into(), "bool".into()),
            ("doc".into(), "jsonb".into()),
        ]
    }

    fn row() -> Vec<Option<String>> {
        vec![
            Some("7".into()),
            Some("O'Brien".into()),
            None,
            Some(r#"{"a":1}"#.into()),
        ]
    }

    #[test]
    fn literals_keep_numbers_bare_and_quote_the_rest() {
        assert_eq!(sql_literal(Some("42"), "int8"), "42");
        assert_eq!(sql_literal(Some("NaN"), "float8"), "'NaN'");
        assert_eq!(sql_literal(Some("true"), "bool"), "true");
        assert_eq!(sql_literal(Some("it's"), "text"), "'it''s'");
        assert_eq!(sql_literal(None, "text"), "NULL");
    }

    #[test]
    fn a_row_copies_as_tsv_json_and_insert() {
        assert_eq!(row_tsv(&row()), "7\tO'Brien\t\t{\"a\":1}");
        let json: serde_json::Value = serde_json::from_str(&row_json(&cols(), &row())).unwrap();
        assert_eq!(json["id"], 7);
        assert_eq!(json["name"], "O'Brien");
        assert!(json["ok"].is_null());
        assert_eq!(json["doc"]["a"], 1);
        let insert = row_insert("\"public\".\"t\"", &cols(), &row());
        assert_eq!(
            insert,
            "INSERT INTO \"public\".\"t\" (id, name, ok, doc)\nVALUES (7, 'O''Brien', NULL, '{\"a\":1}');"
        );
        pg_query::parse(&insert, 0).expect("the insert parses");
    }

    #[test]
    fn filters_wrap_the_statement() {
        let sql = filter_sql("SELECT * FROM t;", "name", "text", Some("x"), true);
        assert!(sql.contains("WHERE q.name = 'x'"), "{sql}");
        pg_query::parse(&sql, 0).expect("parses");
        let sql = filter_sql("SELECT * FROM t", "Mixed", "text", None, false);
        assert!(sql.contains("q.\"Mixed\" IS NOT NULL"), "{sql}");
        let sql = filter_sql("SELECT 1 AS n", "n", "int4", Some("1"), false);
        assert!(sql.contains("IS DISTINCT FROM 1"), "{sql}");
        pg_query::parse(&sql, 0).expect("parses");
    }
}
