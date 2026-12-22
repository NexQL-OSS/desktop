//! Decides whether a result grid can be edited safely, and what identifies a row.
//!
//! Nothing is guessed from column names: the source table and column of every
//! cell come from the server, and the key is the table's real primary key.

use std::collections::{BTreeMap, BTreeSet};

use pg_query::protobuf::node::Node as NodeEnum;
use pg_query::protobuf::{RangeVar, SelectStmt, SetOperation};

use crate::catalog::{TableInfo, quote_ident};
use crate::columnar::ColumnSchema;
use crate::error::EngineError;
use crate::session::PinnedSession;

/// Where a grid edit is written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditTarget {
    /// Quoted `"schema"."table"`.
    pub table_ref: String,
    /// `schema.table` for the user interface.
    pub display: String,
    /// `(result column index, column name)` for each primary key column.
    /// Empty when rows cannot be told apart, which `rows_blocked` explains.
    pub key_columns: Vec<(usize, String)>,
    /// Result column index to table column name, for every cell that comes
    /// straight from the table.
    pub columns: BTreeMap<usize, String>,
    /// Why existing rows cannot be changed or deleted. New rows still can be
    /// added: an INSERT does not have to find a row.
    pub rows_blocked: Option<String>,
    /// Result columns only the server may set: generated columns and
    /// `GENERATED ALWAYS` identity columns.
    pub locked: BTreeSet<usize>,
    /// Result columns of the primary key that the server fills in when an
    /// INSERT leaves them out.
    pub key_defaults: BTreeSet<usize>,
}

/// What the server does on its own with one column of a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnRule {
    pub attnum: i16,
    /// Generated, or an identity column that is `GENERATED ALWAYS`.
    pub locked: bool,
    /// It has a default or is an identity column.
    pub has_default: bool,
}

/// Which columns of table `oid` the server fills in by itself.
pub async fn column_rules(
    session: &PinnedSession,
    oid: u32,
) -> Result<Vec<ColumnRule>, EngineError> {
    let rows = session
        .query_rows(&format!(
            "SELECT a.attnum, \
                    a.attgenerated <> '' OR a.attidentity = 'a', \
                    a.atthasdef OR a.attidentity <> '' \
             FROM pg_catalog.pg_attribute a \
             WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped"
        ))
        .await?;
    let is_true = |row: &[Option<String>], i: usize| {
        row.get(i)
            .is_some_and(|value| value.as_deref() == Some("t"))
    };
    Ok(rows
        .iter()
        .filter_map(|row| {
            Some(ColumnRule {
                attnum: row.first()?.as_deref()?.parse().ok()?,
                locked: is_true(row, 1),
                has_default: is_true(row, 2),
            })
        })
        .collect())
}

/// The one table a SELECT reads, as written in the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceTable {
    /// Schema written in the query, if any.
    pub schema: Option<String>,
    pub name: String,
    /// Alias given in `FROM`, which then hides the table name.
    pub alias: Option<String>,
}

/// Checks that `sql` is a plain single-table SELECT and returns its statement
/// and table.
fn single_table_select(sql: &str) -> Result<(SelectStmt, RangeVar), String> {
    let parsed = nexql_policy::parse_statement(sql)
        .map_err(|_| "the query could not be parsed".to_string())?;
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
    let range = match select.from_clause.as_slice() {
        [node] => match &node.node {
            Some(NodeEnum::RangeVar(range)) => range.clone(),
            _ => return Err("only queries on one table can be edited".into()),
        },
        _ => return Err("only queries on one table can be edited".into()),
    };
    Ok((select.as_ref().clone(), range))
}

/// Returns the OID of the single table behind `sql`, or why it is not editable.
pub fn editable_table_oid(sql: &str, schema: &[ColumnSchema]) -> Result<u32, String> {
    single_table_select(sql)?;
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

/// The table a single-table SELECT reads, for when the server does not report
/// column origins (transaction poolers).
pub fn editable_source_table(sql: &str) -> Result<SourceTable, String> {
    let (_, range) = single_table_select(sql)?;
    if !range.catalogname.is_empty() {
        return Err("queries naming a database in FROM are read-only".into());
    }
    let alias = match &range.alias {
        Some(alias) if !alias.colnames.is_empty() => {
            return Err("tables with renamed columns in FROM are read-only".into());
        }
        Some(alias) => Some(alias.aliasname.clone()),
        None => None,
    };
    Ok(SourceTable {
        schema: (!range.schemaname.is_empty()).then(|| range.schemaname.clone()),
        name: range.relname.clone(),
        alias,
    })
}

fn string_field(node: &pg_query::protobuf::Node) -> Option<&str> {
    match &node.node {
        Some(NodeEnum::String(s)) => Some(&s.sval),
        _ => None,
    }
}

/// Works out the source column of every result column from the statement
/// itself, for servers that leave it out of the result description
/// (PgBouncer and other transaction poolers).
///
/// Only plain column references (`col`, `t.col`, `schema.t.col`) and `*` of
/// the single table in `FROM` are mapped; every other expression stays
/// unmapped and therefore read-only. The result must line up exactly with
/// `table`'s current columns, by count and by name, or nothing is mapped.
pub fn infer_column_origins(
    sql: &str,
    schema: &[ColumnSchema],
    table: &TableInfo,
) -> Result<Vec<ColumnSchema>, String> {
    let (select, _) = single_table_select(sql)?;
    let source = editable_source_table(sql)?;
    let qualifier_ok = |quals: &[&str]| -> bool {
        match (quals, &source.alias) {
            ([], _) => true,
            ([rel], Some(alias)) => *rel == alias.as_str(),
            ([rel], None) => *rel == source.name,
            ([sch, rel], None) => *sch == table.schema && *rel == source.name,
            _ => false,
        }
    };

    // (expected result name, source attnum) for each result column.
    let mut expected: Vec<(Option<String>, Option<i16>)> = Vec::new();
    for target in &select.target_list {
        let Some(NodeEnum::ResTarget(res)) = &target.node else {
            return Err("the select list could not be read".into());
        };
        let alias = (!res.name.is_empty()).then(|| res.name.clone());
        let column_ref = match res.val.as_deref().and_then(|v| v.node.as_ref()) {
            Some(NodeEnum::ColumnRef(c)) if res.indirection.is_empty() => Some(c),
            _ => None,
        };
        let Some(column_ref) = column_ref else {
            expected.push((None, None));
            continue;
        };
        let Some((last, quals)) = column_ref.fields.split_last() else {
            expected.push((None, None));
            continue;
        };
        let quals: Option<Vec<&str>> = quals.iter().map(string_field).collect();
        let Some(quals) = quals else {
            expected.push((None, None));
            continue;
        };
        if !qualifier_ok(&quals) {
            return Err("a column refers to a table that is not in FROM".into());
        }
        match &last.node {
            Some(NodeEnum::AStar(_)) => {
                for column in &table.columns {
                    expected.push((Some(column.name.clone()), Some(column.attnum)));
                }
            }
            Some(NodeEnum::String(name)) => {
                // An unqualified name that is not a column is a whole-row
                // reference; it is read-only like any other expression.
                let attnum = table
                    .columns
                    .iter()
                    .find(|c| c.name == name.sval)
                    .map(|c| c.attnum);
                let shown = alias.or_else(|| Some(name.sval.clone()));
                expected.push((shown, attnum));
            }
            _ => expected.push((None, None)),
        }
    }

    if expected.len() != schema.len() {
        return Err("the result no longer matches the table's columns; re-run the query".into());
    }
    let mut out = schema.to_vec();
    for ((name, attnum), column) in expected.into_iter().zip(out.iter_mut()) {
        if attnum.is_some() && name.as_deref() != Some(column.name.as_str()) {
            return Err(
                "the result no longer matches the table's columns; re-run the query".into(),
            );
        }
        column.table_oid = attnum.map(|_| table.oid);
        column.column_id = attnum;
    }
    Ok(out)
}

/// Maps result columns onto `table`. When the primary key is missing from the
/// result, or the table has none, the target only takes new rows. `rules` come
/// from [`column_rules`].
pub fn build_edit_target(
    table: &TableInfo,
    schema: &[ColumnSchema],
    rules: &[ColumnRule],
) -> Result<EditTarget, String> {
    let display = format!("{}.{}", table.schema, table.name);
    if !matches!(table.relkind, 'r' | 'p') {
        return Err(format!("{display} is not a table"));
    }

    let mut columns = BTreeMap::new();
    let mut locked = BTreeSet::new();
    let mut key_defaults = BTreeSet::new();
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
        if let Some(rule) = rules.iter().find(|r| r.attnum == info.attnum) {
            if rule.locked {
                locked.insert(ix);
            }
            if rule.has_default && table.primary_key.contains(&info.attnum) {
                key_defaults.insert(ix);
            }
        }
    }
    if columns.is_empty() {
        return Err(format!("no column comes straight from {display}"));
    }

    let (key_columns, rows_blocked) = match key_columns(table, &display, &columns) {
        Ok(keys) => (keys, None),
        Err(why) => (Vec::new(), Some(why)),
    };
    Ok(EditTarget {
        table_ref: format!(
            "{}.{}",
            quote_ident(&table.schema),
            quote_ident(&table.name)
        ),
        display,
        key_columns,
        columns,
        rows_blocked,
        locked,
        key_defaults,
    })
}

/// Where the whole primary key of `table` is in the result, or why existing
/// rows cannot be addressed.
fn key_columns(
    table: &TableInfo,
    display: &str,
    columns: &BTreeMap<usize, String>,
) -> Result<Vec<(usize, String)>, String> {
    if table.primary_key.is_empty() {
        return Err(format!(
            "{display} has no primary key, so rows cannot be identified safely"
        ));
    }
    let mut keys = Vec::with_capacity(table.primary_key.len());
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
        keys.push((ix, name));
    }
    Ok(keys)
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
            comment: String::new(),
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
            triggers: Vec::new(),
            policies: Vec::new(),
            rls_enabled: false,
            partitions: Vec::new(),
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
        let target = build_edit_target(&table(vec![2, 3]), &schema, &[]).unwrap();
        assert_eq!(
            target.key_columns,
            vec![(1, "order_id".to_string()), (2, "line_no".to_string())]
        );
        // An aliased column is written under its real name.
        assert_eq!(target.columns[&2], "line_no");
        assert_eq!(target.table_ref, "\"public\".\"order_lines\"");
    }

    #[test]
    fn without_the_whole_key_only_new_rows_are_possible() {
        let partial = [
            col("customer_id", 42, 1),
            col("order_id", 42, 2),
            col("qty", 42, 4),
        ];
        let target = build_edit_target(&table(vec![2, 3]), &partial, &[]).unwrap();
        // Half a key must never be used to find a row.
        assert!(target.key_columns.is_empty());
        assert!(target.rows_blocked.unwrap().contains("line_no"));
        assert_eq!(target.columns.len(), 3);

        let target = build_edit_target(&table(vec![]), &partial, &[]).unwrap();
        assert!(target.key_columns.is_empty());
        assert!(target.rows_blocked.unwrap().contains("no primary key"));

        let mut view = table(vec![2, 3]);
        view.relkind = 'v';
        assert!(build_edit_target(&view, &partial, &[]).is_err());
    }

    #[test]
    fn server_filled_columns_are_marked() {
        let rule = |attnum, locked, has_default| ColumnRule {
            attnum,
            locked,
            has_default,
        };
        let schema = [
            col("qty", 42, 4),
            col("order_id", 42, 2),
            col("line_no", 42, 3),
            col("customer_id", 42, 1),
        ];
        let target = build_edit_target(
            &table(vec![2, 3]),
            &schema,
            &[
                rule(1, false, true),
                rule(2, false, true),
                rule(3, false, false),
                rule(4, true, true),
            ],
        )
        .unwrap();
        assert_eq!(target.locked, BTreeSet::from([0]));
        // customer_id has a default too, but it is not part of the key.
        assert_eq!(target.key_defaults, BTreeSet::from([1]));
        assert_eq!(target.rows_blocked, None);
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

    /// A result column as a transaction pooler reports it: name only.
    fn pooled(name: &str) -> ColumnSchema {
        ColumnSchema::new(name, "int4")
    }

    fn origins(cols: &[ColumnSchema]) -> Vec<Option<i16>> {
        cols.iter()
            .map(|c| {
                assert_eq!(c.table_oid.is_some(), c.column_id.is_some());
                c.column_id
            })
            .collect()
    }

    #[test]
    fn pooled_results_map_plain_columns_and_star() {
        let t = table(vec![2, 3]);
        let star: Vec<_> = ["customer_id", "order_id", "line_no", "qty"]
            .into_iter()
            .map(pooled)
            .collect();
        let got = infer_column_origins("SELECT * FROM order_lines", &star, &t).unwrap();
        assert_eq!(origins(&got), vec![Some(1), Some(2), Some(3), Some(4)]);
        assert!(got.iter().all(|c| c.table_oid == Some(42)));
        let target = build_edit_target(&t, &got, &[]).unwrap();
        assert_eq!(target.key_columns.len(), 2);

        let cols = [
            pooled("order_id"),
            pooled("n"),
            pooled("double"),
            pooled("qty"),
        ];
        let got = infer_column_origins(
            "SELECT o.order_id, o.line_no AS n, qty * 2 AS double, public.order_lines.qty \
             FROM public.order_lines",
            &cols,
            &t,
        );
        // `o.` refers to nothing in FROM.
        assert!(got.is_err());

        let got = infer_column_origins(
            "SELECT o.order_id, o.line_no AS n, qty * 2 AS double, o.* \
             FROM public.order_lines o WHERE qty > 0 ORDER BY 1 LIMIT 10",
            &[
                pooled("order_id"),
                pooled("n"),
                pooled("double"),
                pooled("customer_id"),
                pooled("order_id"),
                pooled("line_no"),
                pooled("qty"),
            ],
            &t,
        )
        .unwrap();
        assert_eq!(
            origins(&got),
            vec![Some(2), Some(3), None, Some(1), Some(2), Some(3), Some(4)]
        );
    }

    #[test]
    fn pooled_results_refuse_anything_that_does_not_line_up() {
        let t = table(vec![2, 3]);
        // A column was added or dropped since the query ran.
        assert!(
            infer_column_origins("SELECT * FROM order_lines", &[pooled("customer_id")], &t)
                .is_err()
        );
        // A name that does not match what came back.
        assert!(
            infer_column_origins("SELECT qty FROM order_lines", &[pooled("amount")], &t).is_err()
        );
        // The FROM alias hides the table name.
        assert!(
            infer_column_origins(
                "SELECT order_lines.qty FROM order_lines o",
                &[pooled("qty")],
                &t
            )
            .is_err()
        );
        // Column aliases in FROM rename columns: refuse.
        assert!(editable_source_table("SELECT a FROM order_lines AS o(a, b)").is_err());
        assert!(
            infer_column_origins("SELECT a FROM order_lines AS o(a, b)", &[pooled("a")], &t)
                .is_err()
        );
        // Expressions, array subscripts and whole-row references stay read-only.
        let got = infer_column_origins(
            "SELECT qty + 0 AS qty, (order_lines).qty, order_lines, upper(qty::text) \
             FROM order_lines",
            &[
                pooled("qty"),
                pooled("qty"),
                pooled("order_lines"),
                pooled("upper"),
            ],
            &t,
        )
        .unwrap();
        assert_eq!(origins(&got), vec![None, None, None, None]);
        // Nothing mapped means nothing to write to.
        assert!(build_edit_target(&t, &got, &[]).is_err());
    }

    #[test]
    fn pooled_source_table_is_read_from_from() {
        assert_eq!(
            editable_source_table("SELECT * FROM sales.\"Orders\" AS o").unwrap(),
            SourceTable {
                schema: Some("sales".into()),
                name: "Orders".into(),
                alias: Some("o".into()),
            }
        );
        assert_eq!(
            editable_source_table("select * from ORDERS").unwrap().name,
            "orders"
        );
        assert!(editable_source_table("SELECT * FROM a JOIN b ON true").is_err());
        assert!(editable_source_table("SELECT * FROM otherdb.public.t").is_err());
    }
}
