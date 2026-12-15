//! The "Filtered rows" view of a table, as in pgAdmin: picked columns, a
//! WHERE condition, a sort order and a row limit, written as one SELECT
//! that the parser checks before it reaches an editor tab.

use crate::ddl::{expression, name, optional, verified};

/// Rows a new filtered view shows unless the limit is changed.
pub const DEFAULT_LIMIT: &str = "1000";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowFilter {
    /// Column names as the catalog spells them; empty means every column.
    pub columns: Vec<String>,
    /// A boolean expression, or blank for every row.
    pub filter: String,
    /// Sort columns in order, each with `true` for descending.
    pub order: Vec<(String, bool)>,
    /// A whole number, or blank for no limit.
    pub limit: String,
}

/// `SELECT … FROM table WHERE … ORDER BY … LIMIT …;` for the qualified,
/// quoted `table`.
pub fn filtered_rows(table: &str, f: &RowFilter) -> Result<String, String> {
    if table.trim().is_empty() {
        return Err("No table is picked.".into());
    }
    let columns = f
        .columns
        .iter()
        .map(|c| name("Column", c))
        .collect::<Result<Vec<_>, _>>()?;
    let mut sql = if columns.is_empty() {
        "SELECT *\n".to_string()
    } else {
        format!("SELECT {}\n", columns.join(", "))
    };
    sql.push_str(&format!("FROM {table}\n"));
    if let Some(filter) = optional(&f.filter) {
        sql.push_str(&format!("WHERE {}\n", expression("Filter", filter)?));
    }
    if !f.order.is_empty() {
        let keys = f
            .order
            .iter()
            .map(|(c, desc)| {
                name("Sort column", c).map(|n| if *desc { format!("{n} DESC") } else { n })
            })
            .collect::<Result<Vec<_>, _>>()?;
        sql.push_str(&format!("ORDER BY {}\n", keys.join(", ")));
    }
    if let Some(limit) = optional(&f.limit) {
        match limit.parse::<u64>() {
            Ok(n) if n > 0 => sql.push_str(&format!("LIMIT {n}\n")),
            _ => {
                return Err(
                    "Limit must be a whole number above zero, or blank for every row.".into(),
                );
            }
        }
    }
    sql.truncate(sql.trim_end().len());
    sql.push_str(";\n");
    verified(sql, &["SELECT"])
}

/// The next sort state of `column` when its chip is clicked: off, then
/// ascending (added last), then descending, then off again.
pub fn cycle_sort(order: &mut Vec<(String, bool)>, column: &str) {
    match order.iter().position(|(c, _)| c == column) {
        None => order.push((column.to_string(), false)),
        Some(at) if !order[at].1 => order[at].1 = true,
        Some(at) => {
            order.remove(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(columns: &[&str], filter: &str, order: &[(&str, bool)], limit: &str) -> RowFilter {
        RowFilter {
            columns: columns.iter().map(|c| c.to_string()).collect(),
            filter: filter.into(),
            order: order.iter().map(|(c, d)| (c.to_string(), *d)).collect(),
            limit: limit.into(),
        }
    }

    #[test]
    fn every_part_is_written_in_order() {
        let sql = filtered_rows(
            "public.orders",
            &filter(
                &["id", "Total"],
                "status = 'paid' AND total > 10",
                &[("created_at", true), ("id", false)],
                "50",
            ),
        )
        .unwrap();
        assert_eq!(
            sql,
            "SELECT id, \"Total\"\nFROM public.orders\nWHERE status = 'paid' AND total > 10\n\
             ORDER BY created_at DESC, id\nLIMIT 50;\n"
        );
    }

    #[test]
    fn blank_fields_leave_their_clause_out() {
        assert_eq!(
            filtered_rows("public.orders", &filter(&[], "  ", &[], "")).unwrap(),
            "SELECT *\nFROM public.orders;\n"
        );
    }

    #[test]
    fn a_filter_cannot_smuggle_another_statement() {
        for bad in [
            "true; DROP TABLE orders",
            "true) UNION SELECT * FROM pg_authid --",
            "1 = 1 LIMIT 1",
        ] {
            assert!(
                filtered_rows("public.orders", &filter(&[], bad, &[], "")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_bad_limit_is_refused() {
        for bad in ["0", "-1", "ten", "1.5", "1; select 1"] {
            assert!(
                filtered_rows("public.orders", &filter(&[], "", &[], bad)).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn sort_chips_cycle_ascending_descending_off() {
        let mut order = Vec::new();
        cycle_sort(&mut order, "a");
        cycle_sort(&mut order, "b");
        assert_eq!(order, vec![("a".into(), false), ("b".into(), false)]);
        cycle_sort(&mut order, "a");
        assert_eq!(order, vec![("a".into(), true), ("b".into(), false)]);
        cycle_sort(&mut order, "a");
        assert_eq!(order, vec![("b".into(), false)]);
    }
}
