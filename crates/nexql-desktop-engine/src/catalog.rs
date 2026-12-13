//! Live catalog reads that back the object explorer, autocomplete, object
//! properties and safe grid editing.

use crate::error::EngineError;
use crate::session::PinnedSession;

/// Quotes one identifier. A dot inside `name` stays part of the name.
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Quotes a string literal independently of `standard_conforming_strings`.
pub fn quote_literal(value: &str) -> String {
    let doubled = value.replace('\'', "''");
    if doubled.contains('\\') {
        format!("E'{}'", doubled.replace('\\', "\\\\"))
    } else {
        format!("'{doubled}'")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ObjectKind {
    Table,
    PartitionedTable,
    ForeignTable,
    View,
    MaterializedView,
    Sequence,
    Function,
    Procedure,
}

impl ObjectKind {
    pub fn is_relation(self) -> bool {
        !matches!(self, Self::Function | Self::Procedure)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::PartitionedTable => "partitioned table",
            Self::ForeignTable => "foreign table",
            Self::View => "view",
            Self::MaterializedView => "materialized view",
            Self::Sequence => "sequence",
            Self::Function => "function",
            Self::Procedure => "procedure",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbObject {
    pub oid: u32,
    pub schema: String,
    pub name: String,
    pub kind: ObjectKind,
    /// Planner row estimate for tables.
    pub row_estimate: Option<i64>,
    /// Argument list for functions and procedures.
    pub arguments: Option<String>,
}

impl DbObject {
    pub fn qualified_name(&self) -> String {
        format!("{}.{}", quote_ident(&self.schema), quote_ident(&self.name))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnInfo {
    pub attnum: i16,
    pub name: String,
    pub type_name: String,
    pub not_null: bool,
    pub default: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableInfo {
    pub oid: u32,
    pub schema: String,
    pub name: String,
    pub relkind: char,
    pub columns: Vec<ColumnInfo>,
    /// Attribute numbers of the primary key, in key order.
    pub primary_key: Vec<i16>,
    /// `(name, definition)`.
    pub indexes: Vec<(String, String)>,
    /// `(name, definition)`.
    pub constraints: Vec<(String, String)>,
}

/// One column of a user relation, used for autocomplete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogColumn {
    pub schema: String,
    pub table: String,
    pub name: String,
    pub type_name: String,
}

const USER_SCHEMA_FILTER: &str = "n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'";

fn text(row: &[Option<String>], i: usize) -> String {
    row.get(i).cloned().flatten().unwrap_or_default()
}

fn number<T: std::str::FromStr>(row: &[Option<String>], i: usize) -> Option<T> {
    row.get(i)?.as_deref()?.parse().ok()
}

/// Non-template, connectable databases on the server.
pub async fn list_databases(session: &PinnedSession) -> Result<Vec<String>, EngineError> {
    let sql = "SELECT datname \
               FROM pg_catalog.pg_database \
               WHERE NOT datistemplate AND datallowconn \
               ORDER BY datname";
    let rows = session.query_rows(sql).await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| row.into_iter().next().flatten())
        .filter(|name| !name.is_empty())
        .collect())
}

/// Every table, view, sequence and routine outside the system schemas.
pub async fn list_objects(session: &PinnedSession) -> Result<Vec<DbObject>, EngineError> {
    let sql = format!(
        "SELECT c.oid, n.nspname, c.relname, c.relkind::text, \
                CASE WHEN c.relkind IN ('r','p','m') THEN greatest(c.reltuples, 0)::bigint END, \
                NULL::text \
         FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r','p','f','v','m','S') AND {USER_SCHEMA_FILTER} \
         UNION ALL \
         SELECT p.oid, n.nspname, p.proname, \
                CASE p.prokind WHEN 'p' THEN 'P' ELSE 'F' END, \
                NULL::bigint, pg_catalog.pg_get_function_identity_arguments(p.oid) \
         FROM pg_catalog.pg_proc p \
         JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
         WHERE p.prokind IN ('f','p') AND {USER_SCHEMA_FILTER} \
         ORDER BY 2, 3 \
         LIMIT 20000"
    );
    let rows = session.query_rows(&sql).await?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let kind = match text(row, 3).as_str() {
                "r" => ObjectKind::Table,
                "p" => ObjectKind::PartitionedTable,
                "f" => ObjectKind::ForeignTable,
                "v" => ObjectKind::View,
                "m" => ObjectKind::MaterializedView,
                "S" => ObjectKind::Sequence,
                "F" => ObjectKind::Function,
                "P" => ObjectKind::Procedure,
                _ => return None,
            };
            Some(DbObject {
                oid: number(row, 0)?,
                schema: text(row, 1),
                name: text(row, 2),
                kind,
                row_estimate: number(row, 4),
                arguments: row.get(5).cloned().flatten(),
            })
        })
        .collect())
}

/// Columns of every user relation.
pub async fn list_columns(session: &PinnedSession) -> Result<Vec<CatalogColumn>, EngineError> {
    let sql = format!(
        "SELECT n.nspname, c.relname, a.attname, \
                pg_catalog.format_type(a.atttypid, a.atttypmod) \
         FROM pg_catalog.pg_attribute a \
         JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE a.attnum > 0 AND NOT a.attisdropped \
           AND c.relkind IN ('r','p','f','v','m') AND {USER_SCHEMA_FILTER} \
         ORDER BY 1, 2, a.attnum \
         LIMIT 100000"
    );
    let rows = session.query_rows(&sql).await?;
    Ok(rows
        .iter()
        .map(|row| CatalogColumn {
            schema: text(row, 0),
            table: text(row, 1),
            name: text(row, 2),
            type_name: text(row, 3),
        })
        .collect())
}

/// Foreign-key edge between two user relations, used by the ERD view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKeyEdge {
    pub constraint_name: String,
    pub from_schema: String,
    pub from_table: String,
    pub from_column: String,
    pub to_schema: String,
    pub to_table: String,
    pub to_column: String,
}

/// Foreign-key relationships across user schemas.
pub async fn list_foreign_keys(
    session: &PinnedSession,
) -> Result<Vec<ForeignKeyEdge>, EngineError> {
    let sql = "SELECT c.conname, \
                      sn.nspname, sc.relname, sa.attname, \
                      tn.nspname, tc.relname, ta.attname \
               FROM pg_catalog.pg_constraint c \
               JOIN pg_catalog.pg_class sc ON sc.oid = c.conrelid \
               JOIN pg_catalog.pg_namespace sn ON sn.oid = sc.relnamespace \
               JOIN pg_catalog.pg_class tc ON tc.oid = c.confrelid \
               JOIN pg_catalog.pg_namespace tn ON tn.oid = tc.relnamespace \
               JOIN LATERAL unnest(c.conkey, c.confkey) AS k(sk, tk) ON true \
               JOIN pg_catalog.pg_attribute sa ON sa.attrelid = sc.oid AND sa.attnum = k.sk \
               JOIN pg_catalog.pg_attribute ta ON ta.attrelid = tc.oid AND ta.attnum = k.tk \
               WHERE c.contype = 'f' \
                 AND sn.nspname <> 'information_schema' AND sn.nspname !~ '^pg_' \
                 AND tn.nspname <> 'information_schema' AND tn.nspname !~ '^pg_' \
               ORDER BY 2, 3, 1 \
               LIMIT 10000";
    let rows = session.query_rows(sql).await?;
    Ok(rows
        .iter()
        .map(|row| ForeignKeyEdge {
            constraint_name: text(row, 0),
            from_schema: text(row, 1),
            from_table: text(row, 2),
            from_column: text(row, 3),
            to_schema: text(row, 4),
            to_table: text(row, 5),
            to_column: text(row, 6),
        })
        .collect())
}

/// Columns, primary key, indexes and constraints of one relation.
pub async fn table_info(session: &PinnedSession, oid: u32) -> Result<TableInfo, EngineError> {
    let head = session
        .query_rows(&format!(
            "SELECT n.nspname, c.relname, c.relkind::text, \
                    (SELECT array_to_string(i.indkey::int2[], ' ') \
                     FROM pg_catalog.pg_index i \
                     WHERE i.indrelid = c.oid AND i.indisprimary) \
             FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.oid = {oid}"
        ))
        .await?;
    let head = head
        .first()
        .ok_or_else(|| EngineError::Edit(format!("relation {oid} no longer exists")))?;

    let columns = session
        .query_rows(&format!(
            "SELECT a.attnum, a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), \
                    a.attnotnull, pg_catalog.pg_get_expr(d.adbin, d.adrelid) \
             FROM pg_catalog.pg_attribute a \
             LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped \
             ORDER BY a.attnum"
        ))
        .await?
        .iter()
        .filter_map(|row| {
            Some(ColumnInfo {
                attnum: number(row, 0)?,
                name: text(row, 1),
                type_name: text(row, 2),
                not_null: text(row, 3) == "t",
                default: row.get(4).cloned().flatten(),
            })
        })
        .collect();

    let pairs = |rows: Vec<Vec<Option<String>>>| {
        rows.iter()
            .map(|row| (text(row, 0), text(row, 1)))
            .collect::<Vec<_>>()
    };
    let indexes = pairs(
        session
            .query_rows(&format!(
                "SELECT c.relname, pg_catalog.pg_get_indexdef(i.indexrelid) \
                 FROM pg_catalog.pg_index i \
                 JOIN pg_catalog.pg_class c ON c.oid = i.indexrelid \
                 WHERE i.indrelid = {oid} ORDER BY 1"
            ))
            .await?,
    );
    let constraints = pairs(
        session
            .query_rows(&format!(
                "SELECT conname, pg_catalog.pg_get_constraintdef(oid) \
                 FROM pg_catalog.pg_constraint WHERE conrelid = {oid} ORDER BY 1"
            ))
            .await?,
    );

    Ok(TableInfo {
        oid,
        schema: text(head, 0),
        name: text(head, 1),
        relkind: text(head, 2).chars().next().unwrap_or('?'),
        columns,
        primary_key: text(head, 3)
            .split_whitespace()
            .filter_map(|n| n.parse().ok())
            .collect(),
        indexes,
        constraints,
    })
}

/// OID of the relation a query names in `FROM`, resolved with this
/// connection's `search_path`. `None` when there is no such relation.
pub async fn resolve_relation_oid(
    session: &PinnedSession,
    schema: Option<&str>,
    name: &str,
) -> Result<Option<u32>, EngineError> {
    let qualified = match schema {
        Some(schema) => format!("{}.{}", quote_ident(schema), quote_ident(name)),
        None => quote_ident(name),
    };
    let rows = session
        .query_rows(&format!(
            "SELECT pg_catalog.to_regclass({})::oid",
            quote_literal(&qualified)
        ))
        .await?;
    Ok(rows.first().and_then(|row| number(row, 0)))
}

/// Source of a view, materialized view or routine.
pub async fn object_definition(
    session: &PinnedSession,
    object: &DbObject,
) -> Result<Option<String>, EngineError> {
    let oid = object.oid;
    let sql = match object.kind {
        ObjectKind::View | ObjectKind::MaterializedView => {
            format!("SELECT pg_catalog.pg_get_viewdef({oid}::oid, true)")
        }
        ObjectKind::Function | ObjectKind::Procedure => {
            format!("SELECT pg_catalog.pg_get_functiondef({oid}::oid)")
        }
        _ => return Ok(None),
    };
    Ok(session
        .query_rows(&sql)
        .await?
        .first()
        .and_then(|row| row.first().cloned().flatten()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_handles_quotes_dots_and_backslashes() {
        assert_eq!(quote_ident("weird\"name"), "\"weird\"\"name\"");
        assert_eq!(quote_ident("a.b"), "\"a.b\"");
        assert_eq!(quote_literal("O'Brien"), "'O''Brien'");
        assert_eq!(quote_literal("a\\'; DROP"), "E'a\\\\''; DROP'");
    }
}
