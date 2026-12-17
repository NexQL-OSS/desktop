use std::collections::{BTreeMap, BTreeSet};

use nexql_desktop_engine::{EditTarget, quote_ident, quote_literal};

/// The cells of a staged new row that were given a value, by result column.
/// A missing column was not touched, so the server fills it in; `None` is an
/// explicit SQL `NULL`.
pub type NewRow = BTreeMap<usize, Option<String>>;

/// Buffers inline cell updates, row deletions and new rows for review before
/// they are applied in one transaction.
#[derive(Debug, Clone, Default)]
pub struct StagingBuffer {
    /// `(row, column)` to the new value; `None` is SQL `NULL`.
    edits: BTreeMap<(usize, usize), Option<String>>,
    deleted_rows: BTreeSet<usize>,
    /// Shown below the rows that were read, so those keep their row numbers.
    new_rows: Vec<NewRow>,
}

impl StagingBuffer {
    pub fn clear(&mut self) {
        self.edits.clear();
        self.deleted_rows.clear();
        self.new_rows.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.edits.is_empty() && self.deleted_rows.is_empty() && self.new_rows.is_empty()
    }

    pub fn change_count(&self) -> usize {
        self.edits.len() + self.deleted_rows.len() + self.new_rows.len()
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

    pub fn new_rows(&self) -> &[NewRow] {
        &self.new_rows
    }

    /// Adds a new row and returns its place among the new rows.
    pub fn add_row(&mut self, cells: NewRow) -> usize {
        self.new_rows.push(cells);
        self.new_rows.len() - 1
    }

    pub fn remove_new_row(&mut self, index: usize) {
        if index < self.new_rows.len() {
            self.new_rows.remove(index);
        }
    }

    /// Gives a cell of a new row a value. The outer `None` leaves it to the
    /// server again.
    pub fn set_new_cell(&mut self, index: usize, col: usize, value: Option<Option<String>>) {
        let Some(row) = self.new_rows.get_mut(index) else {
            return;
        };
        match value {
            Some(value) => {
                row.insert(col, value);
            }
            None => {
                row.remove(&col);
            }
        }
    }

    /// One statement per changed, deleted or new row. Existing rows are
    /// addressed by the table's primary key using the values they had when
    /// they were read. New rows go last, so one can take over the key of a
    /// deleted row.
    pub fn statements<F>(&self, target: &EditTarget, original: F) -> Result<Vec<String>, String>
    where
        F: Fn(usize, usize) -> Option<Option<String>>,
    {
        if self.is_empty() {
            return Err("There are no staged changes".into());
        }
        let touches_rows = !self.edits.is_empty() || !self.deleted_rows.is_empty();
        if touches_rows && target.key_columns.is_empty() {
            return Err(target
                .rows_blocked
                .clone()
                .unwrap_or_else(|| format!("{} has no primary key", target.display)));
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
            let name = writable_column(target, col)?;
            let value = sql_value(value);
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
        for row in &self.new_rows {
            out.push(insert_statement(target, row)?);
        }
        Ok(out)
    }
}

fn sql_value(value: &Option<String>) -> String {
    value
        .as_deref()
        .map_or_else(|| "NULL".into(), quote_literal)
}

/// The table column behind result column `col`, when a person may set it.
fn writable_column(target: &EditTarget, col: usize) -> Result<&str, String> {
    let name = target
        .columns
        .get(&col)
        .ok_or_else(|| format!("Column {} is computed and cannot be edited", col + 1))?;
    if target.locked.contains(&col) {
        return Err(format!("Column \"{name}\" is filled in by the server"));
    }
    Ok(name)
}

/// Columns that were not touched are left out, so their defaults apply.
fn insert_statement(target: &EditTarget, row: &NewRow) -> Result<String, String> {
    if row.is_empty() {
        return Ok(format!("INSERT INTO {} DEFAULT VALUES", target.table_ref));
    }
    let mut seen = BTreeSet::new();
    let mut names = Vec::with_capacity(row.len());
    let mut values = Vec::with_capacity(row.len());
    for (&col, value) in row {
        let name = writable_column(target, col)?;
        if !seen.insert(name) {
            return Err(format!(
                "Column \"{name}\" is shown twice and set twice in a new row"
            ));
        }
        names.push(quote_ident(name));
        values.push(sql_value(value));
    }
    Ok(format!(
        "INSERT INTO {} ({}) VALUES ({})",
        target.table_ref,
        names.join(", "),
        values.join(", ")
    ))
}

/// The cells a duplicate of a row starts with. `value` gives a result column's
/// value, or `None` when it was left to the server. Columns only the server may
/// set are left out, and so are key columns it fills in: a copied key would
/// always clash.
pub fn duplicate_cells(
    target: &EditTarget,
    value: impl Fn(usize) -> Option<Option<String>>,
) -> NewRow {
    let mut seen = BTreeSet::new();
    target
        .columns
        .iter()
        .filter(|(col, _)| !target.locked.contains(*col) && !target.key_defaults.contains(*col))
        .filter(|(_, name)| seen.insert(name.as_str()))
        .filter_map(|(&col, _)| Some((col, value(col)?)))
        .collect()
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
            ..Default::default()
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
            ..Default::default()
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

    /// `orders` with an identity `id` and a generated `amount`.
    fn orders_filled_by_server() -> EditTarget {
        EditTarget {
            locked: [2].into(),
            key_defaults: [0].into(),
            ..orders()
        }
    }

    #[test]
    fn a_new_row_names_only_the_cells_that_were_set() {
        let mut buf = StagingBuffer::default();
        let row = buf.add_row(NewRow::new());
        buf.set_new_cell(row, 1, Some(Some("it's".into())));
        buf.set_new_cell(row, 2, Some(None));
        let untouched = buf.add_row(NewRow::new());
        assert_eq!((row, untouched), (0, 1));
        assert_eq!(buf.change_count(), 2);
        let statements = buf.statements(&orders(), |_, _| None).unwrap();
        assert_eq!(
            statements,
            vec![
                "INSERT INTO \"public\".\"orders\" (\"status\", \"amount\") VALUES ('it''s', NULL)",
                "INSERT INTO \"public\".\"orders\" DEFAULT VALUES",
            ]
        );

        // Back to the default, which is not the same as NULL.
        buf.set_new_cell(row, 2, None);
        let statements = buf.statements(&orders(), |_, _| None).unwrap();
        assert!(!statements[0].contains("amount"), "{}", statements[0]);

        buf.remove_new_row(0);
        assert_eq!(buf.new_rows(), [NewRow::new()]);
        buf.remove_new_row(0);
        assert!(buf.is_empty());
    }

    #[test]
    fn edits_deletes_and_new_rows_share_one_transaction() {
        let mut buf = StagingBuffer::default();
        buf.add_row([(0, Some("102".into()))].into());
        assert!(buf.toggle_delete_row(1));
        buf.stage_cell(0, 1, &Some("a".into()), Some("b".into()));
        let statements = buf
            .statements(&orders(), |row, _| Some(Some((101 + row).to_string())))
            .unwrap();
        let verbs: Vec<&str> = statements.iter().map(|s| &s[..6]).collect();
        // The new row takes the key the deleted one had.
        assert_eq!(verbs, ["UPDATE", "DELETE", "INSERT"]);
    }

    #[test]
    fn a_table_without_a_key_takes_new_rows_only() {
        let mut keyless = orders();
        keyless.key_columns.clear();
        keyless.rows_blocked = Some("public.orders has no primary key".into());
        let mut buf = StagingBuffer::default();
        buf.add_row([(1, Some("x".into()))].into());
        assert_eq!(buf.statements(&keyless, |_, _| None).unwrap().len(), 1);
        assert!(buf.toggle_delete_row(0));
        assert!(
            buf.statements(&keyless, |_, _| Some(Some("1".into())))
                .is_err()
        );
    }

    #[test]
    fn server_filled_columns_cannot_be_set() {
        let target = orders_filled_by_server();
        let mut buf = StagingBuffer::default();
        buf.add_row([(2, Some("5".into()))].into());
        assert!(buf.statements(&target, |_, _| None).is_err());
        buf.clear();
        buf.stage_cell(0, 2, &None, Some("5".into()));
        assert!(
            buf.statements(&target, |_, _| Some(Some("1".into())))
                .is_err()
        );
    }

    #[test]
    fn a_duplicate_leaves_out_what_the_server_fills_in() {
        let shown = |col: usize| match col {
            0 => Some(Some("101".into())),
            1 => Some(None),
            _ => Some(Some("10.00".into())),
        };
        // NULL is copied as NULL.
        assert_eq!(
            duplicate_cells(&orders_filled_by_server(), shown),
            NewRow::from([(1, None)])
        );
        // A key without a default is copied, for the person to change.
        assert_eq!(duplicate_cells(&orders(), shown).len(), 3);
        // Untouched cells of a new row stay untouched.
        assert!(duplicate_cells(&orders(), |_| None).is_empty());
    }

    #[test]
    fn a_column_shown_twice_is_written_once() {
        let mut target = orders();
        target.columns.insert(3, "status".into());
        let copied = duplicate_cells(&target, |_| Some(Some("x".into())));
        assert!(!copied.contains_key(&3));
        let mut buf = StagingBuffer::default();
        buf.add_row([(1, Some("a".into())), (3, Some("b".into()))].into());
        let err = buf.statements(&target, |_, _| None).unwrap_err();
        assert!(err.contains("status"), "{err}");
    }
}
