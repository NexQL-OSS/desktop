//! Decides whether a result grid can be edited safely, and what identifies a row.
//!
//! Nothing is guessed from column names: the source table and column of every
//! cell come from the server, and the key is the table's real primary key.

use std::collections::BTreeMap;

use pg_query::protobuf::SetOperation;
use pg_query::protobuf::node::Node as NodeEnum;

use crate::catalog::{TableInfo, quote_ident};
use crate::columnar::ColumnSchema;

/// Where a grid edit is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditTarget {
    /// Quoted `"schema"."table"`.
    pub table_ref: String,
    /// `schema.table` for the user interface.
    pub display: String,
    /// `(result column index, column name)` for each primary key column.
    pub key_columns: Vec<(usize, String)>,
    /// Result column index to table column name, for every editable cell.
    pub columns: BTreeMap<usize, String>,
}

/// Returns the OID of the single table behind `sql`, or why it is not editable.
pub fn editable_table_oid(sql: &str, schema: &[ColumnSchema]) -> Result<u32, String> {
    let parsed = pg_query::parse(sql).map_err(|_| "the query could not be parsed".to_string())?;
    let stmts = &parsed.protobuf.stmts;
    let root = match stmts.as_slice() {
        [only] => only.stmt.as_ref().and_then(|s| s.node.as_ref()),
        _ => return Err("only a single SELECT can be edited".into()),
    };
    let Some(NodeEnum::SelectStmt(select)) = root else {
        return Err("only a SELECT can be edited".into());
    };
    if select.op != SetOperation::SetopNone as i32 {
        return Err("UNION, INTERSECT and EXCEPT results are read-only".into());
    }
    if select.with_clause.is_some() {
        return Err("queries with WITH are read-only".into());
    }
    if !select.distinct_clause.is_empty()
        || !select.group_clause.is_empty()
        || !select.window_clause.is_empty()
        || select.having_clause.is_some()
    {
        return Err("grouped or DISTINCT results are read-only".into());
    }
    let single_table = matches!(
        select.from_clause.as_slice(),
        [node] if matches!(node.node, Some(NodeEnum::RangeVar(_)))
    );
    if !single_table {
        return Err("only queries on one table can be edited".into());
    }

    let mut oids: Vec<u32> = schema.iter().filter_map(|c| c.table_oid).collect();
    oids.sort_unstable();
    oids.dedup();
    match oids.as_slice() {
        [oid] => Ok(*oid),
        [] => Err(
            "the server did not say which table these columns come from (this happens \
             behind a transaction pooler)"
                .into(),
        ),
        _ => Err("columns come from more than one table".into()),
    }
}

/// Maps result columns onto `table`. Fails unless the whole primary key is part
/// of the result.
pub fn build_edit_target(table: &TableInfo, schema: &[ColumnSchema]) -> Result<EditTarget, String> {
    let display = format!("{}.{}", table.schema, table.name);
    if !matches!(table.relkind, 'r' | 'p') {
        return Err(format!("{display} is not a table"));
    }
    if table.primary_key.is_empty() {
        return Err(format!(
            "{display} has no primary key, so rows cannot be identified safely"
        ));
    }

    let mut columns = BTreeMap::new();
    for (ix, col) in schema.iter().enumerate() {
        if col.table_oid != Some(table.oid) {
            continue;
        }
        let Some(info) = col
            .column_id
            .and_then(|id| table.columns.iter().find(|c| c.attnum == id))
        else {
            continue;
        };
        columns.insert(ix, info.name.clone());
    }

    let mut key_columns = Vec::with_capacity(table.primary_key.len());
    for attnum in &table.primary_key {
        let name = table
            .columns
            .iter()
            .find(|c| c.attnum == *attnum)
            .map(|c| c.name.clone())
            .ok_or_else(|| format!("{display} has an unreadable primary key"))?;
        let ix = columns
            .iter()
            .find(|(_, n)| **n == name)
            .map(|(ix, _)| *ix)
            .ok_or_else(|| {
                format!("add the primary key column \"{name}\" to the SELECT to edit this result")
            })?;
        key_columns.push((ix, name));
    }

    Ok(EditTarget {
        table_ref: format!(
            "{}.{}",
            quote_ident(&table.schema),
            quote_ident(&table.name)
        ),
        display,
        key_columns,
        columns,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::ColumnInfo;

    fn col(name: &str, table_oid: u32, column_id: i16) -> ColumnSchema {
        ColumnSchema {
            name: name.into(),
            pg_type: "int4".into(),
            table_oid: Some(table_oid),
            column_id: Some(column_id),
        }
    }

    fn table(primary_key: Vec<i16>) -> TableInfo {
        let column = |attnum, name: &str| ColumnInfo {
            attnum,
            name: name.into(),
            type_name: "integer".into(),
            not_null: false,
            default: None,
        };
        TableInfo {
            oid: 42,
            schema: "public".into(),
            name: "order_lines".into(),
            relkind: 'r',
            columns: vec![
                column(1, "customer_id"),
                column(2, "order_id"),
                column(3, "line_no"),
                column(4, "qty"),
            ],
            primary_key,
            indexes: Vec::new(),
            constraints: Vec::new(),
        }
    }

    #[test]
    fn composite_key_is_taken_from_the_catalog_not_from_names() {
        let schema = [
            col("customer_id", 42, 1),
            col("order_id", 42, 2),
            col("line", 42, 3),
            col("qty", 42, 4),
        ];
        let target = build_edit_target(&table(vec![2, 3]), &schema).unwrap();
        assert_eq!(
            target.key_columns,
            vec![(1, "order_id".to_string()), (2, "line_no".to_string())]
        );
        // An aliased column is written under its real name.
        assert_eq!(target.columns[&2], "line_no");
        assert_eq!(target.table_ref, "\"public\".\"order_lines\"");
    }

    #[test]
    fn refuses_when_the_key_is_missing_or_absent() {
        let partial = [col("customer_id", 42, 1), col("qty", 42, 4)];
        assert!(build_edit_target(&table(vec![2, 3]), &partial).is_err());
        assert!(build_edit_target(&table(vec![]), &partial).is_err());
    }

    #[test]
    fn only_single_table_selects_are_editable() {
        let schema = [col("id", 42, 1)];
        assert_eq!(
            editable_table_oid("SELECT * FROM t WHERE id > 1", &schema),
            Ok(42)
        );
        for sql in [
            "SELECT * FROM a JOIN b ON a.id = b.id",
            "SELECT * FROM a, b",
            "SELECT id FROM a UNION SELECT id FROM b",
            "SELECT DISTINCT id FROM t",
            "SELECT id FROM t GROUP BY id",
            "WITH x AS (SELECT 1) SELECT * FROM t",
            "SELECT * FROM (SELECT * FROM t) s",
            "UPDATE t SET id = 1 RETURNING *",
            "SELECT 1; SELECT * FROM t",
        ] {
            assert!(editable_table_oid(sql, &schema).is_err(), "editable: {sql}");
        }
    }
}
