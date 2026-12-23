//! Finds statements that change every row of a table: `UPDATE` or `DELETE`
//! without a condition (or with one that is always true) and `TRUNCATE`.

use nexql_policy::parse_statement;
use pg_query::protobuf::a_const::Val;
use pg_query::protobuf::node::Node as NodeEnum;
use pg_query::protobuf::{AExprKind, BoolExprType, Node, RangeVar, WithClause};

use crate::splitter::split_statements;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WholeTableKind {
    Update,
    Delete,
    Truncate,
}

/// One table that a statement changes completely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WholeTableChange {
    pub kind: WholeTableKind,
    /// As written, `None` when the search path decides.
    pub schema: Option<String>,
    pub table: String,
}

impl WholeTableChange {
    /// `sales.orders`, or `orders` when no schema was written.
    pub fn name(&self) -> String {
        match &self.schema {
            Some(schema) => format!("{schema}.{}", self.table),
            None => self.table.clone(),
        }
    }
}

/// Every whole-table change in `script`, in the order written. SQL that does
/// not parse has none: the server reports the error when it runs.
pub fn whole_table_changes(script: &str) -> Vec<WholeTableChange> {
    let mut found = Vec::new();
    for statement in split_statements(script).unwrap_or_default() {
        let Ok(parsed) = parse_statement(&statement.sql) else {
            continue;
        };
        for raw in &parsed.protobuf.stmts {
            visit(raw.stmt.as_deref(), &mut found);
        }
    }
    found
}

fn visit(node: Option<&Node>, found: &mut Vec<WholeTableChange>) {
    let Some(node) = node.and_then(|n| n.node.as_ref()) else {
        return;
    };
    match node {
        NodeEnum::UpdateStmt(update) => {
            visit_with(update.with_clause.as_ref(), found);
            if always_true(update.where_clause.as_deref()) {
                push(WholeTableKind::Update, update.relation.as_ref(), found);
            }
        }
        NodeEnum::DeleteStmt(delete) => {
            visit_with(delete.with_clause.as_ref(), found);
            if always_true(delete.where_clause.as_deref()) {
                push(WholeTableKind::Delete, delete.relation.as_ref(), found);
            }
        }
        NodeEnum::TruncateStmt(truncate) => {
            for relation in &truncate.relations {
                if let Some(NodeEnum::RangeVar(table)) = &relation.node {
                    push(WholeTableKind::Truncate, Some(table), found);
                }
            }
        }
        NodeEnum::SelectStmt(select) => visit_with(select.with_clause.as_ref(), found),
        NodeEnum::InsertStmt(insert) => {
            visit_with(insert.with_clause.as_ref(), found);
            // `INSERT INTO log WITH d AS (DELETE ...) SELECT ...`
            visit(insert.select_stmt.as_deref(), found);
        }
        NodeEnum::MergeStmt(merge) => visit_with(merge.with_clause.as_ref(), found),
        NodeEnum::CreateTableAsStmt(create) => visit(create.query.as_deref(), found),
        NodeEnum::CopyStmt(copy) => visit(copy.query.as_deref(), found),
        // Only `ANALYZE` runs the statement.
        NodeEnum::ExplainStmt(explain) if analyzes(&explain.options) => {
            visit(explain.query.as_deref(), found);
        }
        _ => {}
    }
}

fn visit_with(with: Option<&WithClause>, found: &mut Vec<WholeTableChange>) {
    for cte in with.iter().flat_map(|w| &w.ctes) {
        if let Some(NodeEnum::CommonTableExpr(cte)) = &cte.node {
            visit(cte.ctequery.as_deref(), found);
        }
    }
}

fn push(kind: WholeTableKind, table: Option<&RangeVar>, found: &mut Vec<WholeTableChange>) {
    let Some(table) = table else { return };
    found.push(WholeTableChange {
        kind,
        schema: Some(table.schemaname.clone()).filter(|s| !s.is_empty()),
        table: table.relname.clone(),
    });
}

/// `EXPLAIN ANALYZE`, unless it is switched off again (`ANALYZE false`).
fn analyzes(options: &[Node]) -> bool {
    options.iter().any(|option| {
        let Some(NodeEnum::DefElem(option)) = &option.node else {
            return false;
        };
        if !option.defname.eq_ignore_ascii_case("analyze") {
            return false;
        }
        match option.arg.as_ref().and_then(|a| a.node.as_ref()) {
            Some(NodeEnum::String(value)) => {
                !matches!(value.sval.to_ascii_lowercase().as_str(), "false" | "off")
            }
            Some(NodeEnum::Integer(value)) => value.ival != 0,
            Some(NodeEnum::Boolean(value)) => value.boolval,
            _ => true,
        }
    })
}

/// No condition, or one that holds for every row.
fn always_true(condition: Option<&Node>) -> bool {
    condition.is_none_or(|c| constant(c) == Some(true))
}

/// The value of a condition that reads no column, `None` when it depends on
/// something.
fn constant(node: &Node) -> Option<bool> {
    match node.node.as_ref()? {
        NodeEnum::AConst(value) => match value.val.as_ref()? {
            Val::Boolval(b) => Some(b.boolval),
            _ => None,
        },
        // `'t'::bool`
        NodeEnum::TypeCast(cast) => {
            let arg = cast.arg.as_deref()?;
            let is_bool =
                cast.type_name.as_ref()?.names.last().is_some_and(
                    |n| matches!(&n.node, Some(NodeEnum::String(s)) if s.sval == "bool"),
                );
            match literal(arg)? {
                Val::Sval(text) if is_bool => {
                    match text.sval.trim().to_ascii_lowercase().as_str() {
                        "t" | "true" | "y" | "yes" | "on" | "1" => Some(true),
                        "f" | "false" | "n" | "no" | "off" | "0" => Some(false),
                        _ => None,
                    }
                }
                Val::Boolval(b) if is_bool => Some(b.boolval),
                _ => None,
            }
        }
        NodeEnum::BoolExpr(expr) => {
            let args = expr.args.iter().map(constant);
            match BoolExprType::try_from(expr.boolop).ok()? {
                BoolExprType::AndExpr => combine(args, false),
                BoolExprType::OrExpr => combine(args, true),
                BoolExprType::NotExpr => constant(expr.args.first()?).map(|v| !v),
                BoolExprType::Undefined => None,
            }
        }
        // `1 = 1` and the like.
        NodeEnum::AExpr(expr) if expr.kind == AExprKind::AexprOp as i32 => {
            let left = literal(expr.lexpr.as_deref()?)?;
            let right = literal(expr.rexpr.as_deref()?)?;
            let same = left == right;
            let operator = match &expr.name.first()?.node {
                Some(NodeEnum::String(name)) if expr.name.len() == 1 => name.sval.as_str(),
                _ => return None,
            };
            match operator {
                "=" => Some(same),
                "<>" => Some(!same),
                _ => None,
            }
        }
        _ => None,
    }
}

/// AND and OR: one argument equal to `decides` settles it, otherwise every
/// argument has to be known.
fn combine(args: impl Iterator<Item = Option<bool>>, decides: bool) -> Option<bool> {
    let mut all_known = true;
    for arg in args {
        match arg {
            Some(value) if value == decides => return Some(decides),
            Some(_) => {}
            None => all_known = false,
        }
    }
    all_known.then_some(!decides)
}

fn literal(node: &Node) -> Option<&Val> {
    match node.node.as_ref()? {
        NodeEnum::AConst(value) => value.val.as_ref(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(sql: &str) -> Vec<String> {
        whole_table_changes(sql)
            .iter()
            .map(|c| format!("{:?} {}", c.kind, c.name()))
            .collect()
    }

    #[test]
    fn a_missing_condition_is_found() {
        assert_eq!(found("UPDATE orders SET paid = true"), ["Update orders"]);
        assert_eq!(found("delete from sales.orders"), ["Delete sales.orders"]);
        assert_eq!(
            found("TRUNCATE a, \"B c\" CASCADE"),
            ["Truncate a", "Truncate B c"]
        );
        // Another table in FROM or USING limits nothing by itself.
        assert_eq!(found("UPDATE a SET x = b.x FROM b"), ["Update a"]);
        assert_eq!(found("DELETE FROM a USING b"), ["Delete a"]);
    }

    #[test]
    fn a_real_condition_is_not_reported() {
        for sql in [
            "UPDATE orders SET paid = true WHERE id = 1",
            "DELETE FROM orders WHERE created_at < now()",
            "DELETE FROM orders WHERE paid",
            "DELETE FROM orders WHERE id = 1 AND true",
            "DELETE FROM orders WHERE EXISTS (SELECT 1 FROM x WHERE x.id = orders.id)",
            "UPDATE orders SET paid = true WHERE CURRENT OF cur",
            "DELETE FROM orders WHERE id = $1",
            // Touches no row at all.
            "DELETE FROM orders WHERE false",
            "DELETE FROM orders WHERE 1 = 0",
            "SELECT * FROM orders",
            "INSERT INTO orders DEFAULT VALUES",
            "DROP TABLE orders",
        ] {
            assert_eq!(found(sql), Vec::<String>::new(), "{sql}");
        }
    }

    #[test]
    fn a_condition_that_is_always_true_counts_as_none() {
        for condition in [
            "true",
            "'t'::boolean",
            "1 = 1",
            "'a' = 'a'",
            "1 <> 2",
            "NOT false",
            "id = 7 OR true",
            "true AND 1 = 1",
        ] {
            assert_eq!(
                found(&format!("DELETE FROM orders WHERE {condition}")),
                ["Delete orders"],
                "{condition}"
            );
        }
    }

    #[test]
    fn statements_inside_others_are_found() {
        assert_eq!(
            found("WITH gone AS (DELETE FROM orders RETURNING *) SELECT count(*) FROM gone"),
            ["Delete orders"]
        );
        assert_eq!(
            found(
                "WITH a AS (UPDATE x SET n = 1 RETURNING *), b AS (DELETE FROM y WHERE id = 1) \
                 DELETE FROM z"
            ),
            ["Update x", "Delete z"]
        );
        assert_eq!(
            found("INSERT INTO log WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d"),
            ["Delete t"]
        );
        assert_eq!(found("EXPLAIN ANALYZE DELETE FROM t"), ["Delete t"]);
        assert_eq!(found("EXPLAIN (ANALYZE) DELETE FROM t"), ["Delete t"]);
        assert_eq!(found("EXPLAIN DELETE FROM t"), Vec::<String>::new());
        assert_eq!(
            found("EXPLAIN (ANALYZE false) DELETE FROM t"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn every_statement_of_a_script_is_checked() {
        assert_eq!(
            found("SELECT 1; DELETE FROM a; UPDATE b SET x = 1 WHERE id = 2; TRUNCATE c;"),
            ["Delete a", "Truncate c"]
        );
    }

    #[test]
    fn sql_that_does_not_parse_gives_no_warning() {
        assert_eq!(found("DELETE FORM orders"), Vec::<String>::new());
        assert_eq!(found("DELETE FROM 'orders"), Vec::<String>::new());
        assert_eq!(found(""), Vec::<String>::new());
    }
}
