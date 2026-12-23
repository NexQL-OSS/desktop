//! The WHERE box of the results grid: runs the result's query again on the
//! server with one more condition. The condition must be a single expression
//! (no `;`, no comments, no extra clauses), and the finished SQL must parse as
//! exactly one SELECT before it is sent, through the editor's run path.

use pg_query::NodeEnum;
use pg_query::protobuf::{BoolExpr, BoolExprType, Node, SelectStmt, SetOperation};

use crate::ddl::{expression, verified};

/// Alias of the wrapped query.
pub const ALIAS: &str = "_nexql_f";

/// The WHERE box's memory for one workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WhereState {
    /// The query conditions apply to: the result's SQL before any WHERE.
    pub base: Option<String>,
    /// The SQL last sent for a condition.
    pub sent: Option<String>,
    /// Why the last condition was refused, shown under the box.
    pub error: Option<String>,
}

impl WhereState {
    /// The query a new condition filters, given the SQL of the result shown
    /// now. A result that came from this box is filtered from its base again,
    /// so conditions replace each other rather than pile up.
    pub fn base_for(&self, shown: Option<&str>) -> Option<String> {
        match (shown, &self.base, &self.sent) {
            (Some(shown), Some(base), Some(sent)) if same_sql(shown, sent) => Some(base.clone()),
            (Some(shown), _, _) if !strip(shown).is_empty() => Some(shown.to_string()),
            (_, Some(base), _) => Some(base.clone()),
            _ => None,
        }
    }

    /// Whether `sql`, the SQL last run, came from this box.
    pub fn sent_matches(&self, sql: &str) -> bool {
        self.sent.as_deref().is_some_and(|sent| same_sql(sent, sql))
    }
}

fn strip(sql: &str) -> &str {
    sql.trim().trim_end_matches(';').trim_end()
}

fn same_sql(a: &str, b: &str) -> bool {
    strip(a) == strip(b)
}

/// The SQL that shows the rows of `base` for which `condition` holds.
///
/// A plain table browse (`SELECT * FROM t [WHERE …] [ORDER BY …] [LIMIT …]`)
/// gets the condition in its own WHERE, so its rows stay editable; any other
/// SELECT is wrapped as `SELECT * FROM (<base>) AS _nexql_f WHERE (<condition>)`.
pub fn filtered_sql(base: &str, condition: &str) -> Result<String, String> {
    let condition = expression("The WHERE condition", condition)?;
    let base = strip(base);
    if base.is_empty() {
        return Err("There is no query to filter. Run one first.".into());
    }
    let parsed = nexql_policy::parse_statement(base)
        .map_err(|e| format!("The result's query does not parse: {e}"))?;
    let [raw] = parsed.protobuf.stmts.as_slice() else {
        return Err("WHERE filters one statement; the result's SQL holds several.".into());
    };
    let Some(NodeEnum::SelectStmt(select)) = raw.stmt.as_ref().and_then(|n| n.node.as_ref()) else {
        return Err("WHERE can only filter the rows of a SELECT.".into());
    };
    if select.into_clause.is_some() {
        return Err("SELECT … INTO creates a table, so it is not run again.".into());
    }
    if writes_in_with(select) {
        return Err("The query changes data in its WITH clause, so it is not run again.".into());
    }
    if let Some(sql) = table_browse(&parsed.protobuf, select, &condition)
        && let Ok(sql) = verified(sql, &["SELECT"])
    {
        return Ok(sql);
    }
    let sql = format!("SELECT * FROM (\n{base}\n) AS {ALIAS}\nWHERE ({condition});\n");
    verified(sql, &["SELECT"])
}

/// Whether a top-level WITH holds an INSERT, UPDATE, DELETE or MERGE.
fn writes_in_with(select: &SelectStmt) -> bool {
    let Some(with) = &select.with_clause else {
        return false;
    };
    with.ctes.iter().any(|cte| match cte.node.as_ref() {
        Some(NodeEnum::CommonTableExpr(cte)) => !matches!(
            cte.ctequery.as_ref().and_then(|q| q.node.as_ref()),
            Some(NodeEnum::SelectStmt(_))
        ),
        _ => true,
    })
}

/// The condition as a parsed expression node.
fn condition_node(condition: &str) -> Option<Node> {
    let parsed = nexql_policy::parse_statement(&format!("SELECT 1 WHERE ({condition})")).ok()?;
    let [raw] = parsed.protobuf.stmts.as_slice() else {
        return None;
    };
    match raw.stmt.as_ref()?.node.as_ref()? {
        NodeEnum::SelectStmt(select) => select.where_clause.as_deref().cloned(),
        _ => None,
    }
}

/// `SELECT * FROM one_table …` with the condition added to its WHERE.
fn table_browse(
    tree: &pg_query::protobuf::ParseResult,
    select: &SelectStmt,
    condition: &str,
) -> Option<String> {
    let plain = select.op == SetOperation::SetopNone as i32
        && select.with_clause.is_none()
        && select.distinct_clause.is_empty()
        && select.group_clause.is_empty()
        && select.having_clause.is_none()
        && select.window_clause.is_empty()
        && select.values_lists.is_empty()
        && select.locking_clause.is_empty();
    let [from] = select.from_clause.as_slice() else {
        return None;
    };
    if !plain || !matches!(from.node, Some(NodeEnum::RangeVar(_))) {
        return None;
    }
    let [target] = select.target_list.as_slice() else {
        return None;
    };
    let star = match target.node.as_ref()? {
        NodeEnum::ResTarget(res) => match res.val.as_ref()?.node.as_ref()? {
            NodeEnum::ColumnRef(col) => {
                matches!(
                    col.fields.as_slice(),
                    [Node {
                        node: Some(NodeEnum::AStar(_))
                    }]
                )
            }
            _ => false,
        },
        _ => false,
    };
    if !star {
        return None;
    }
    let added = condition_node(condition)?;
    let mut tree = tree.clone();
    let Some(NodeEnum::SelectStmt(stmt)) = tree.stmts.first_mut()?.stmt.as_mut()?.node.as_mut()
    else {
        return None;
    };
    let combined = match stmt.where_clause.take() {
        None => added,
        Some(old) => Node {
            node: Some(NodeEnum::BoolExpr(Box::new(BoolExpr {
                boolop: BoolExprType::AndExpr as i32,
                args: vec![*old, added],
                ..Default::default()
            }))),
        },
    };
    stmt.where_clause = Some(Box::new(combined));
    let sql = pg_query::deparse(&tree, Default::default()).ok()?;
    Some(format!("{sql};\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_is_wrapped_with_the_condition() {
        let sql = filtered_sql(
            "SELECT o.id, c.name FROM orders o JOIN customers c ON c.id = o.customer_id;",
            "id > 5 AND name ILIKE 'a%'",
        )
        .unwrap();
        assert_eq!(
            sql,
            "SELECT * FROM (\nSELECT o.id, c.name FROM orders o JOIN customers c ON c.id = o.customer_id\n) AS _nexql_f\nWHERE (id > 5 AND name ILIKE 'a%');\n"
        );
        // A trailing comment in the query cannot swallow the condition.
        let sql = filtered_sql("SELECT 1 AS x UNION SELECT 2 -- two", "x = 2").unwrap();
        assert!(sql.ends_with(") AS _nexql_f\nWHERE (x = 2);\n"), "{sql}");
    }

    #[test]
    fn a_table_browse_gets_its_own_where_and_keeps_order_and_limit() {
        let sql = filtered_sql(
            "SELECT * FROM public.orders ORDER BY id LIMIT 1000;",
            "status = 'paid' OR total > 10",
        )
        .unwrap();
        assert_eq!(
            sql,
            "SELECT * FROM public.orders WHERE status = 'paid' OR total > 10 ORDER BY id LIMIT 1000;\n"
        );
        let sql = filtered_sql("SELECT * FROM orders WHERE id > 1", "id < 9").unwrap();
        assert_eq!(sql, "SELECT * FROM orders WHERE id > 1 AND id < 9;\n");
        // OR inside an added AND keeps its meaning.
        let sql = filtered_sql("SELECT * FROM t WHERE a OR b", "c OR d").unwrap();
        assert_eq!(sql, "SELECT * FROM t WHERE (a OR b) AND (c OR d);\n");
    }

    #[test]
    fn conditions_that_smuggle_sql_are_refused() {
        for bad in [
            "",
            "   ",
            "true; DROP TABLE orders",
            "true; ",
            "1 = 1 --",
            "1 = 1 /* x */",
            "true) UNION SELECT * FROM pg_authid WHERE (true",
            "true UNION SELECT 1",
            "1 = 1 LIMIT 1",
            "1 = 1 ORDER BY 1",
            "true GROUP BY 1",
            "true FOR UPDATE",
            "id = ",
        ] {
            assert!(
                filtered_sql("SELECT * FROM orders", bad).is_err(),
                "browse: {bad:?}"
            );
            assert!(
                filtered_sql("SELECT id FROM orders JOIN x USING (id)", bad).is_err(),
                "wrap: {bad:?}"
            );
        }
        // A semicolon inside a string literal is only text.
        assert!(filtered_sql("SELECT * FROM t", "note = 'a;b'").is_ok());
        // Subqueries in the condition are expressions too.
        assert!(filtered_sql("SELECT * FROM t", "id IN (SELECT id FROM u)").is_ok());
    }

    #[test]
    fn only_a_single_read_only_select_is_run_again() {
        for bad in [
            "INSERT INTO t VALUES (1) RETURNING *",
            "UPDATE t SET a = 1 RETURNING *",
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            "SELECT 1; SELECT 2",
            "SELECT 1 INTO t2",
            "SHOW search_path",
            "",
        ] {
            assert!(filtered_sql(bad, "true").is_err(), "{bad:?}");
        }
        assert!(filtered_sql("WITH c AS (SELECT 1 AS a) SELECT * FROM c", "a = 1").is_ok());
        assert!(filtered_sql("VALUES (1), (2)", "column1 = 1").is_ok());
    }

    #[test]
    fn a_filtered_result_is_filtered_again_from_its_base() {
        let base = "SELECT * FROM t";
        let sent = filtered_sql(base, "a = 1").unwrap();
        let state = WhereState {
            base: Some(base.into()),
            sent: Some(sent.clone()),
            error: None,
        };
        // The grid knows the statement without its `;`.
        assert_eq!(
            state.base_for(Some(sent.trim_end().trim_end_matches(';'))),
            Some(base.into())
        );
        assert!(state.sent_matches(&sent));
        // Another query run since becomes the new base.
        assert_eq!(
            state.base_for(Some("SELECT * FROM u")),
            Some("SELECT * FROM u".into())
        );
        // With no result (the filtered run failed), the base is kept.
        assert_eq!(state.base_for(None), Some(base.into()));
        assert_eq!(WhereState::default().base_for(None), None);
    }
}
