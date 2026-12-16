use std::collections::{BTreeMap, BTreeSet};

use nexql_desktop_engine::{EditTarget, quote_ident, quote_literal};

/// Buffers inline cell updates and row deletions for review before they are
/// applied in one transaction.
#[derive(Debug, Clone, Default)]
pub struct StagingBuffer {
    /// `(row, column)` to the new value; `None` is SQL `NULL`.
    edits: BTreeMap<(usize, usize), Option<String>>,
    deleted_rows: BTreeSet<usize>,
}

impl StagingBuffer {
    pub fn clear(&mut self) {
        self.edits.clear();
        self.deleted_rows.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.edits.is_empty() && self.deleted_rows.is_empty()
    }

    pub fn change_count(&self) -> usize {
        self.edits.len() + self.deleted_rows.len()
    }

    /// Records a new cell value. Setting the original value again un-stages it.
    pub fn stage_cell(
        &mut self,
        row: usize,
        col: usize,
        original: &Option<String>,
        new: Option<String>,
    ) {
        if *original == new {
            self.edits.remove(&(row, col));
        } else {
            self.edits.insert((row, col), new);
        }
    }

    pub fn toggle_delete_row(&mut self, row: usize) -> bool {
        if self.deleted_rows.remove(&row) {
            false
        } else {
            self.deleted_rows.insert(row);
            true
        }
    }

    pub fn staged_value(&self, row: usize, col: usize) -> Option<&Option<String>> {
        self.edits.get(&(row, col))
    }

    /// One statement per changed or deleted row, each addressed by the table's
    /// primary key using the values the row had when it was read.
    pub fn statements<F>(&self, target: &EditTarget, original: F) -> Result<Vec<String>, String>
    where
        F: Fn(usize, usize) -> Option<Option<String>>,
    {
        if self.is_empty() {
            return Err("There are no staged changes".into());
        }
        if target.key_columns.is_empty() {
            return Err(format!("{} has no primary key", target.display));
        }
        let predicate = |row: usize| -> Result<String, String> {
            let mut parts = Vec::with_capacity(target.key_columns.len());
            for (col, name) in &target.key_columns {
                let Some(Some(value)) = original(row, *col) else {
                    return Err(format!(
                        "Row {} has no value for key column \"{name}\"",
                        row + 1
                    ));
                };
                parts.push(format!("{} = {}", quote_ident(name), quote_literal(&value)));
            }
            Ok(parts.join(" AND "))
        };

        let mut by_row: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        for (&(row, col), value) in &self.edits {
            if self.deleted_rows.contains(&row) {
                continue;
            }
            let name = target
                .columns
                .get(&col)
                .ok_or_else(|| format!("Column {} is computed and cannot be edited", col + 1))?;
            let value = value
                .as_deref()
                .map_or_else(|| "NULL".into(), quote_literal);
            by_row
                .entry(row)
                .or_default()
                .push(format!("{} = {value}", quote_ident(name)));
        }

        let mut out = Vec::new();
        for (row, assignments) in by_row {
            out.push(format!(
                "UPDATE {} SET {} WHERE {}",
                target.table_ref,
                assignments.join(", "),
                predicate(row)?
            ));
        }
        for &row in &self.deleted_rows {
            out.push(format!(
                "DELETE FROM {} WHERE {}",
                target.table_ref,
                predicate(row)?
            ));
        }
        Ok(out)
    }
}

/// How the statements are shown to the user before they are applied.
pub fn preview_sql(statements: &[String]) -> String {
    let mut out = String::from("BEGIN;\n");
    for statement in statements {
        out.push_str("  ");
        out.push_str(statement);
        out.push_str(";\n");
    }
    out.push_str("COMMIT;\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn orders() -> EditTarget {
        EditTarget {
            table_ref: "\"public\".\"orders\"".into(),
            display: "public.orders".into(),
            key_columns: vec![(0, "id".into())],
            columns: [(0, "id"), (1, "status"), (2, "amount")]
                .into_iter()
                .map(|(i, n)| (i, n.to_string()))
                .collect(),
        }
    }

    #[test]
    fn updates_and_deletes_are_addressed_by_original_key_values() {
        let mut buf = StagingBuffer::default();
        buf.stage_cell(0, 1, &Some("PENDING".into()), Some("O'PAID".into()));
        buf.stage_cell(0, 2, &Some("10.00".into()), None);
        buf.stage_cell(1, 1, &Some("PAID".into()), Some("VOID".into()));
        assert!(buf.toggle_delete_row(1));
        assert_eq!(buf.change_count(), 4);

        let statements = buf
            .statements(&orders(), |row, _| Some(Some((101 + row).to_string())))
            .unwrap();
        assert_eq!(
            preview_sql(&statements),
            "BEGIN;\n  UPDATE \"public\".\"orders\" SET \"status\" = 'O''PAID', \"amount\" = NULL WHERE \"id\" = '101';\n  DELETE FROM \"public\".\"orders\" WHERE \"id\" = '102';\nCOMMIT;\n"
        );
    }

    #[test]
    fn restoring_the_original_value_unstages_the_cell() {
        let mut buf = StagingBuffer::default();
        buf.stage_cell(0, 1, &Some("a".into()), Some("b".into()));
        buf.stage_cell(0, 1, &Some("a".into()), Some("a".into()));
        assert!(buf.is_empty());
    }

    /// `order_lines(customer_id, order_id, line_no, qty)` keyed on
    /// `(order_id, line_no)`: `customer_id` comes first but is not the key.
    fn order_lines() -> EditTarget {
        EditTarget {
            table_ref: "\"public\".\"order_lines\"".into(),
            display: "public.order_lines".into(),
            key_columns: vec![(1, "order_id".into()), (2, "line_no".into())],
            columns: [
                (0, "customer_id"),
                (1, "order_id"),
                (2, "line_no"),
                (3, "qty"),
            ]
            .into_iter()
            .map(|(i, n)| (i, n.to_string()))
            .collect(),
        }
    }

    #[test]
    fn composite_keys_address_a_row_by_every_key_column() {
        let mut buf = StagingBuffer::default();
        buf.stage_cell(0, 3, &Some("10".into()), Some("11".into()));
        assert!(buf.toggle_delete_row(1));
        let originals = [["7", "1", "1", "10"], ["7", "1", "2", "20"]];
        let statements = buf
            .statements(&order_lines(), |row, col| {
                Some(Some(originals[row][col].to_string()))
            })
            .unwrap();
        assert_eq!(
            statements,
            vec![
                "UPDATE \"public\".\"order_lines\" SET \"qty\" = '11' WHERE \"order_id\" = '1' AND \"line_no\" = '1'",
                "DELETE FROM \"public\".\"order_lines\" WHERE \"order_id\" = '1' AND \"line_no\" = '2'",
            ]
        );
    }

    #[test]
    fn a_missing_part_of_a_composite_key_refuses_the_row() {
        let mut buf = StagingBuffer::default();
        buf.stage_cell(0, 3, &None, Some("5".into()));
        // The second key column has no known value: the first alone would hit
        // every line of the order.
        let err = buf
            .statements(&order_lines(), |_, col| match col {
                1 => Some(Some("1".into())),
                _ => Some(None),
            })
            .unwrap_err();
        assert!(err.contains("line_no"), "{err}");
        let err = buf
            .statements(&order_lines(), |_, col| {
                (col == 1).then(|| Some("1".into()))
            })
            .unwrap_err();
        assert!(err.contains("line_no"), "{err}");
    }

    #[test]
    fn a_table_without_a_primary_key_is_never_addressed() {
        let mut buf = StagingBuffer::default();
        buf.stage_cell(0, 1, &None, Some("x".into()));
        assert!(buf.toggle_delete_row(1));
        let mut keyless = orders();
        keyless.key_columns.clear();
        let err = buf
            .statements(&keyless, |_, _| Some(Some("1".into())))
            .unwrap_err();
        assert!(err.contains("no primary key"), "{err}");
    }

    #[test]
    fn computed_columns_and_missing_keys_are_refused() {
        let mut buf = StagingBuffer::default();
        buf.stage_cell(0, 7, &None, Some("x".into()));
        assert!(
            buf.statements(&orders(), |_, _| Some(Some("1".into())))
                .is_err()
        );
        buf.clear();
        buf.stage_cell(0, 1, &None, Some("x".into()));
        assert!(buf.statements(&orders(), |_, _| Some(None)).is_err());
    }
}
