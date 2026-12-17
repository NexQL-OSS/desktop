//! Foreign keys seen from a result grid: which rows another table holds for
//! the key under a cell.
//!
//! Columns are matched by the table and attribute numbers the server reports,
//! never by name, so a renamed or computed column is not mistaken for a key.

use crate::catalog::{quote_ident, quote_literal};
use crate::columnar::ColumnSchema;
use crate::error::EngineError;
use crate::session::PinnedSession;

/// Rows asked for when many may reference one key.
const REFERENCING_LIMIT: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkDirection {
    /// The cell is in a foreign key column; the link leads to the referenced row.
    Referenced,
    /// The cell is in a referenced key; the link leads to the referencing rows.
    Referencing,
}

/// One column pair of a foreign key, seen from the table in the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPair {
    /// Attribute number in the table shown in the result.
    pub attnum: i16,
    /// The matching column of the other table.
    pub other_column: String,
}

/// A foreign key that touches a table in the result, seen from that table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyLink {
    pub constraint: String,
    pub direction: LinkDirection,
    /// The table in the result.
    pub table_oid: u32,
    pub other_schema: String,
    pub other_table: String,
    /// Every column of the key, in key order.
    pub pairs: Vec<KeyPair>,
}

impl KeyLink {
    /// The result column that holds each part of the key, for a link followed
    /// from result column `col`. `None` when `col` is not part of the key, or
    /// when another part is missing or shown twice: a self-join shows the same
    /// table column once per copy, and guessing could mix two rows.
    pub fn result_columns(&self, schema: &[ColumnSchema], col: usize) -> Option<Vec<usize>> {
        let clicked = schema
            .get(col)
            .filter(|c| c.table_oid == Some(self.table_oid))?
            .column_id?;
        if !self.pairs.iter().any(|p| p.attnum == clicked) {
            return None;
        }
        self.pairs
            .iter()
            .map(|pair| {
                if pair.attnum == clicked {
                    return Some(col);
                }
                let mut found = schema.iter().enumerate().filter(|(_, c)| {
                    c.table_oid == Some(self.table_oid) && c.column_id == Some(pair.attnum)
                });
                match (found.next(), found.next()) {
                    (Some((ix, _)), None) => Some(ix),
                    _ => None,
                }
            })
            .collect()
    }

    /// The SELECT that opens the rows at the other end, given the value of
    /// each part of the key. `None` when a part is `NULL`, which matches
    /// nothing.
    pub fn select_sql(&self, values: &[Option<String>]) -> Option<String> {
        if self.pairs.is_empty() || values.len() != self.pairs.len() {
            return None;
        }
        let conditions: Option<Vec<String>> = self
            .pairs
            .iter()
            .zip(values)
            .map(|(pair, value)| {
                Some(format!(
                    "{} = {}",
                    quote_ident(&pair.other_column),
                    quote_literal(value.as_deref()?)
                ))
            })
            .collect();
        let limit = match self.direction {
            LinkDirection::Referenced => String::new(),
            LinkDirection::Referencing => format!("\nLIMIT {REFERENCING_LIMIT}"),
        };
        Some(format!(
            "SELECT *\nFROM {}.{}\nWHERE {}{limit};\n",
            quote_ident(&self.other_schema),
            quote_ident(&self.other_table),
            conditions?.join("\n  AND ")
        ))
    }

    /// `schema.table (column, column)` of the other end.
    pub fn label(&self) -> String {
        let columns: Vec<&str> = self.pairs.iter().map(|p| p.other_column.as_str()).collect();
        format!(
            "{}.{} ({})",
            self.other_schema,
            self.other_table,
            columns.join(", ")
        )
    }
}

/// The foreign keys from and to the tables that `schema`'s columns come from.
pub async fn key_links(
    session: &PinnedSession,
    schema: &[ColumnSchema],
) -> Result<Vec<KeyLink>, EngineError> {
    let mut oids: Vec<u32> = schema
        .iter()
        .filter(|c| c.column_id.is_some_and(|id| id > 0))
        .filter_map(|c| c.table_oid)
        .collect();
    oids.sort_unstable();
    oids.dedup();
    if oids.is_empty() {
        return Ok(Vec::new());
    }
    let oids = oids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    // A foreign key on a partitioned table is copied to every partition.
    // `parent` leaves out the copies that start (or end) at the same table as
    // the key they were copied from; the key itself is listed already.
    let side = |from: &str, to: &str, key: &str, other_key: &str, direction: &str| {
        format!(
            "SELECT '{direction}' AS direction, c.{from} AS here, c.oid AS constraint_oid, \
                    c.conname, n.nspname, t.relname, k.n, k.here_att, a.attname \
             FROM pg_catalog.pg_constraint c \
             LEFT JOIN pg_catalog.pg_constraint parent ON parent.oid = c.conparentid \
             JOIN pg_catalog.pg_class t ON t.oid = c.{to} \
             JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace \
             JOIN LATERAL unnest(c.{key}, c.{other_key}) \
                  WITH ORDINALITY AS k(here_att, other_att, n) ON true \
             JOIN pg_catalog.pg_attribute a ON a.attrelid = t.oid AND a.attnum = k.other_att \
             WHERE c.contype = 'f' AND c.{from} IN ({oids}) \
               AND (parent.oid IS NULL OR parent.{from} <> c.{from})"
        )
    };
    let sql = format!(
        "{} UNION ALL {} ORDER BY direction, nspname, relname, conname, constraint_oid, here, n",
        side("conrelid", "confrelid", "conkey", "confkey", "out"),
        side("confrelid", "conrelid", "confkey", "conkey", "in"),
    );
    Ok(links_from_rows(&session.query_rows(&sql).await?))
}

/// Groups one row per key column into one link per foreign key.
fn links_from_rows(rows: &[Vec<Option<String>>]) -> Vec<KeyLink> {
    let text = |row: &[Option<String>], i: usize| row.get(i).cloned().flatten().unwrap_or_default();
    let mut links: Vec<KeyLink> = Vec::new();
    let mut last = None;
    for row in rows {
        let (Ok(table_oid), Ok(attnum)) = (text(row, 1).parse(), text(row, 7).parse()) else {
            continue;
        };
        let id = (text(row, 0), table_oid, text(row, 2));
        let pair = KeyPair {
            attnum,
            other_column: text(row, 8),
        };
        if last.as_ref() == Some(&id)
            && let Some(link) = links.last_mut()
        {
            link.pairs.push(pair);
            continue;
        }
        links.push(KeyLink {
            constraint: text(row, 3),
            direction: if id.0 == "out" {
                LinkDirection::Referenced
            } else {
                LinkDirection::Referencing
            },
            table_oid,
            other_schema: text(row, 4),
            other_table: text(row, 5),
            pairs: vec![pair],
        });
        last = Some(id);
    }
    links
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, table_oid: u32, column_id: i16) -> ColumnSchema {
        ColumnSchema {
            table_oid: Some(table_oid),
            column_id: Some(column_id),
            ..ColumnSchema::new(name, "int4")
        }
    }

    fn row(values: [&str; 9]) -> Vec<Option<String>> {
        values.iter().map(|v| Some(v.to_string())).collect()
    }

    /// `shipments(order_id, line_no)` references `order_lines(order_id, line_no)`,
    /// and `audit(shipment)` references `shipments(id)`.
    fn links() -> Vec<KeyLink> {
        links_from_rows(&[
            row([
                "in", "10", "7", "audit_fk", "public", "audit", "1", "1", "shipment",
            ]),
            row([
                "out",
                "10",
                "8",
                "line_fk",
                "Sales",
                "order_lines",
                "1",
                "2",
                "order_id",
            ]),
            row([
                "out",
                "10",
                "8",
                "line_fk",
                "Sales",
                "order_lines",
                "2",
                "3",
                "line\"no",
            ]),
        ])
    }

    #[test]
    fn rows_are_grouped_by_foreign_key() {
        let links = links();
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].direction, LinkDirection::Referencing);
        assert_eq!(links[0].label(), "public.audit (shipment)");
        assert_eq!(links[1].direction, LinkDirection::Referenced);
        assert_eq!(links[1].pairs.len(), 2);
    }

    #[test]
    fn a_composite_key_needs_every_column_in_the_result() {
        let link = &links()[1];
        let schema = [
            col("line", 10, 3),
            ColumnSchema::new("total", "int4"),
            col("order_id", 10, 2),
            col("id", 10, 1),
        ];
        // In key order, from either column of the key.
        assert_eq!(link.result_columns(&schema, 0), Some(vec![2, 0]));
        assert_eq!(link.result_columns(&schema, 2), Some(vec![2, 0]));
        // Computed, or not part of the key.
        assert_eq!(link.result_columns(&schema, 1), None);
        assert_eq!(link.result_columns(&schema, 3), None);
        assert_eq!(link.result_columns(&schema, 9), None);
        assert_eq!(link.result_columns(&schema[..1], 0), None);
        // The same attribute number of another table is another column.
        assert_eq!(link.result_columns(&[col("line", 11, 3)], 0), None);
    }

    #[test]
    fn a_self_join_never_mixes_two_rows() {
        let links = links();
        let schema = [
            col("order_id", 10, 2),
            col("line_no", 10, 3),
            col("order_id", 10, 2),
            col("line_no", 10, 3),
            col("id", 10, 1),
            col("id", 10, 1),
        ];
        assert_eq!(links[1].result_columns(&schema, 0), None);
        // One column is always the one that was clicked.
        assert_eq!(links[0].result_columns(&schema, 5), Some(vec![5]));
    }

    #[test]
    fn the_select_quotes_names_and_values() {
        let links = links();
        let sql = links[1]
            .select_sql(&[Some("7".into()), Some("O'1".into())])
            .unwrap();
        assert_eq!(
            sql,
            "SELECT *\nFROM \"Sales\".\"order_lines\"\nWHERE \"order_id\" = '7'\n  \
             AND \"line\"\"no\" = 'O''1';\n"
        );
        crate::session::ensure_read_only(&sql).expect("allowed in READ mode");
        let sql = links[0].select_sql(&[Some("7".into())]).unwrap();
        assert!(sql.ends_with("LIMIT 1000;\n"), "{sql}");
        crate::session::ensure_read_only(&sql).expect("allowed in READ mode");
        // NULL references nothing.
        assert_eq!(links[1].select_sql(&[Some("7".into()), None]), None);
        assert_eq!(links[1].select_sql(&[Some("7".into())]), None);
    }
}
