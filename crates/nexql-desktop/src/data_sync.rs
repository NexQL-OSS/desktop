//! Generates a reviewable SQL sync script from a [`DataComparison`].
//!
//! The script makes the target match the source: `INSERT` for rows only in
//! source, `UPDATE` for changed rows, and commented-out `DELETE` statements
//! for rows only in target (never executed automatically — opened in an editor
//! tab so the user reviews and runs it through the normal access mode, policy,
//! and audit path).

use nexql_desktop_engine::{quote_ident, quote_literal};

use crate::data_compare::{DataComparison, DiffRow, MAX_DIFF_ROWS};
use crate::table_columns::{TableColumn, is_numeric_type};

/// Formats a cell value as a SQL literal for the given column type.
fn sql_value(col: &TableColumn, value: Option<&str>) -> String {
    let Some(text) = value else {
        return "NULL".into();
    };
    let pg_type = col.pg_type.trim().to_ascii_lowercase();
    if pg_type == "bool" || pg_type == "boolean" {
        return match text {
            "t" | "true" => "TRUE".into(),
            "f" | "false" => "FALSE".into(),
            _ => quote_literal(text),
        };
    }
    if is_numeric_type(&pg_type) && is_plain_sql_number(text) {
        return text.to_string();
    }
    quote_literal(text)
}

fn is_plain_sql_number(text: &str) -> bool {
    let s = text.strip_prefix('-').unwrap_or(text);
    !s.is_empty()
        && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && s.bytes().filter(|&b| b == b'.').count() <= 1
        && s.bytes().any(|b| b.is_ascii_digit())
}

fn where_pk(columns: &[TableColumn], key_indices: &[usize], key: &[Option<String>]) -> String {
    key_indices
        .iter()
        .enumerate()
        .map(|(k_pos, &col_idx)| {
            let col = &columns[col_idx];
            let ident = quote_ident(&col.name);
            match key.get(k_pos).and_then(|v| v.as_deref()) {
                None => format!("{ident} IS NULL"),
                Some(val) => format!("{ident} = {}", sql_value(col, Some(val))),
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Builds the full SQL sync script for `comparison`.
pub fn sync_script(comparison: &DataComparison) -> String {
    let table = comparison
        .target
        .target_table
        .as_deref()
        .unwrap_or("target_table");
    let mut out = String::new();
    out.push_str(&format!(
        "-- Data sync script: {} -> {}\n",
        comparison.source.label, comparison.target.label
    ));
    out.push_str(&format!(
        "-- Source rows: {}, Target rows: {}, Identical: {}\n",
        comparison.left_total, comparison.right_total, comparison.identical
    ));
    out.push_str(&format!(
        "-- Differences: {} to insert, {} to update, {} only in target (DELETE left commented out)\n",
        comparison.only_left, comparison.changed, comparison.only_right
    ));
    if comparison.capped {
        out.push_str(&format!(
            "-- WARNING: Diff was capped at the first {MAX_DIFF_ROWS} differing rows; remaining rows are NOT included below.\n"
        ));
    }
    out.push_str("-- Review carefully before running.\n\n");

    if comparison.rows.is_empty() {
        out.push_str("-- No differences found.\n");
        return out;
    }

    let col_list = comparison
        .columns
        .iter()
        .map(|c| quote_ident(&c.name))
        .collect::<Vec<_>>()
        .join(", ");

    out.push_str("BEGIN;\n\n");

    let mut inserts = Vec::new();
    let mut updates = Vec::new();
    let mut deletes = Vec::new();

    for row in &comparison.rows {
        match row {
            DiffRow::OnlyLeft { values, .. } => {
                let vals = comparison
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(i, col)| sql_value(col, values.get(i).and_then(|v| v.as_deref())))
                    .collect::<Vec<_>>()
                    .join(", ");
                inserts.push(format!("INSERT INTO {table} ({col_list}) VALUES ({vals});"));
            }
            DiffRow::Changed {
                key,
                left,
                changed_cols,
                ..
            } => {
                let sets = changed_cols
                    .iter()
                    .filter(|&&i| !comparison.key_indices.contains(&i))
                    .map(|&i| {
                        let col = &comparison.columns[i];
                        format!(
                            "{} = {}",
                            quote_ident(&col.name),
                            sql_value(col, left.get(i).and_then(|v| v.as_deref()))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                if !sets.is_empty() {
                    let cond = where_pk(&comparison.columns, &comparison.key_indices, key);
                    updates.push(format!("UPDATE {table} SET {sets} WHERE {cond};"));
                }
            }
            DiffRow::OnlyRight { key, .. } => {
                let cond = where_pk(&comparison.columns, &comparison.key_indices, key);
                deletes.push(format!("-- DELETE FROM {table} WHERE {cond};"));
            }
        }
    }

    if !inserts.is_empty() {
        out.push_str("-- Rows only in source\n");
        for stmt in inserts {
            out.push_str(&stmt);
            out.push('\n');
        }
        out.push('\n');
    }
    if !updates.is_empty() {
        out.push_str("-- Changed rows\n");
        for stmt in updates {
            out.push_str(&stmt);
            out.push('\n');
        }
        out.push('\n');
    }
    if !deletes.is_empty() {
        out.push_str("-- Rows only in target (uncomment to delete)\n");
        for stmt in deletes {
            out.push_str(&stmt);
            out.push('\n');
        }
        out.push('\n');
    }

    out.push_str("COMMIT;\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_compare::CompareSide;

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
    fn generates_insert_update_and_commented_delete() {
        let cmp = DataComparison {
            source: CompareSide {
                label: "prod / app".into(),
                target_table: Some("public.users".into()),
            },
            target: CompareSide {
                label: "staging / app".into(),
                target_table: Some("public.users".into()),
            },
            columns: vec![
                col("id", "int8"),
                col("name", "text"),
                col("active", "bool"),
            ],
            key_indices: vec![0],
            left_total: 2,
            right_total: 2,
            identical: 0,
            only_left: 1,
            only_right: 1,
            changed: 1,
            rows: vec![
                DiffRow::OnlyLeft {
                    key: vec![Some("1".into())],
                    values: vec![Some("1".into()), Some("O'Neil".into()), Some("t".into())],
                },
                DiffRow::Changed {
                    key: vec![Some("2".into())],
                    left: vec![Some("2".into()), Some("New".into()), Some("f".into())],
                    right: vec![Some("2".into()), Some("Old".into()), Some("f".into())],
                    changed_cols: vec![1],
                },
                DiffRow::OnlyRight {
                    key: vec![Some("3".into())],
                    values: vec![Some("3".into()), Some("Gone".into()), None],
                },
            ],
            capped: true,
        };
        let sql = sync_script(&cmp);
        assert!(sql.contains("WARNING: Diff was capped"));
        assert!(sql.contains(
            "INSERT INTO public.users (\"id\", \"name\", \"active\") VALUES (1, 'O''Neil', TRUE);"
        ));
        assert!(sql.contains("UPDATE public.users SET \"name\" = 'New' WHERE \"id\" = 2;"));
        assert!(sql.contains("-- DELETE FROM public.users WHERE \"id\" = 3;"));
        assert!(sql.contains("BEGIN;") && sql.contains("COMMIT;"));
    }
}
