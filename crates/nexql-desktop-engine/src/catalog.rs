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
    /// Owned by an extension (PostGIS tables and functions, say), not created by a person.
    pub from_extension: bool,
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
    /// Blank when it has none.
    pub comment: String,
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
    /// `(name, definition, enabled)`; user triggers only.
    pub triggers: Vec<(String, String, bool)>,
    /// Row level security policies, `(name, clauses)`: the clauses follow
    /// `CREATE POLICY name ON table`.
    pub policies: Vec<(String, String)>,
    /// Whether row level security is on.
    pub rls_enabled: bool,
    /// Partitions of a partitioned table, `(qualified name, bound)`.
    pub partitions: Vec<(String, String)>,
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

const SYSTEM_SCHEMA_FILTER: &str = "n.nspname IN ('information_schema', 'pg_catalog')";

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
    list_objects_in(session, USER_SCHEMA_FILTER).await
}

/// What `pg_catalog` and `information_schema` hold. Large, so it is read
/// only when the System schemas group is opened.
pub async fn list_system_objects(session: &PinnedSession) -> Result<Vec<DbObject>, EngineError> {
    list_objects_in(session, SYSTEM_SCHEMA_FILTER).await
}

async fn list_objects_in(
    session: &PinnedSession,
    schema_filter: &str,
) -> Result<Vec<DbObject>, EngineError> {
    let sql = format!(
        "SELECT c.oid, n.nspname, c.relname, c.relkind::text, \
                CASE WHEN c.relkind IN ('r','p','m') THEN greatest(c.reltuples, 0)::bigint END, \
                NULL::text, \
                EXISTS (SELECT 1 FROM pg_catalog.pg_depend d \
                        WHERE d.classid = 'pg_catalog.pg_class'::regclass \
                          AND d.objid = c.oid AND d.deptype = 'e') \
         FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r','p','f','v','m','S') AND {schema_filter} \
         UNION ALL \
         SELECT p.oid, n.nspname, p.proname, \
                CASE p.prokind WHEN 'p' THEN 'P' ELSE 'F' END, \
                NULL::bigint, pg_catalog.pg_get_function_identity_arguments(p.oid), \
                EXISTS (SELECT 1 FROM pg_catalog.pg_depend d \
                        WHERE d.classid = 'pg_catalog.pg_proc'::regclass \
                          AND d.objid = p.oid AND d.deptype = 'e') \
         FROM pg_catalog.pg_proc p \
         JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
         WHERE p.prokind IN ('f','p') AND {schema_filter} \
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
                from_extension: matches!(text(row, 6).as_str(), "t" | "true"),
            })
        })
        .collect())
}

/// `(schema, table, name)` of every index, and `(schema, name, signature)`
/// of every routine, both outside the system schemas. For search.
pub async fn search_extras(
    session: &PinnedSession,
) -> Result<(Vec<(String, String, String)>, Vec<(String, String, String)>), EngineError> {
    let triples = |rows: Vec<Vec<Option<String>>>| {
        rows.iter()
            .map(|r| (text(r, 0), text(r, 1), text(r, 2)))
            .collect()
    };
    let indexes = session
        .query_rows(&format!(
            "SELECT n.nspname, t.relname, i.relname \
             FROM pg_catalog.pg_index x \
             JOIN pg_catalog.pg_class i ON i.oid = x.indexrelid \
             JOIN pg_catalog.pg_class t ON t.oid = x.indrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace \
             WHERE {USER_SCHEMA_FILTER} LIMIT 20000"
        ))
        .await?;
    let routines = session
        .query_rows(&format!(
            "SELECT n.nspname, p.proname, '(' || pg_catalog.pg_get_function_arguments(p.oid) || ')' \
                    || coalesce(' returns ' || pg_catalog.pg_get_function_result(p.oid), '') \
             FROM pg_catalog.pg_proc p \
             JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
             WHERE p.prokind IN ('f','p') AND {USER_SCHEMA_FILTER} LIMIT 20000"
        ))
        .await?;
    Ok((triples(indexes), triples(routines)))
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

/// What kind of named part of a relation a [`CatalogPart`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartKind {
    Constraint,
    Index,
    Trigger,
    Policy,
}

/// An index, constraint, trigger or policy and the relation it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogPart {
    pub schema: String,
    pub table: String,
    pub name: String,
    pub kind: PartKind,
}

/// Indexes, constraints, triggers and policies of every user relation. A name that is
/// both a constraint and its index comes as the constraint first.
pub async fn list_parts(session: &PinnedSession) -> Result<Vec<CatalogPart>, EngineError> {
    let sql = format!(
        "SELECT n.nspname, c.relname, p.name, p.kind \
         FROM ( \
           SELECT conrelid AS rel, conname::text AS name, 'k'::text AS kind \
             FROM pg_catalog.pg_constraint WHERE conrelid <> 0 AND contype <> 'n' \
           UNION ALL \
           SELECT i.indrelid, x.relname::text, 'i' FROM pg_catalog.pg_index i \
             JOIN pg_catalog.pg_class x ON x.oid = i.indexrelid \
           UNION ALL \
           SELECT tgrelid, tgname::text, 't' FROM pg_catalog.pg_trigger WHERE NOT tgisinternal \
           UNION ALL \
           SELECT polrelid, polname::text, 'p' FROM pg_catalog.pg_policy \
         ) p \
         JOIN pg_catalog.pg_class c ON c.oid = p.rel \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE {USER_SCHEMA_FILTER} \
         ORDER BY position(p.kind IN 'kitp'), 1, 2, 3 \
         LIMIT 100000"
    );
    let rows = session.query_rows(&sql).await?;
    Ok(rows
        .iter()
        .map(|row| CatalogPart {
            schema: text(row, 0),
            table: text(row, 1),
            name: text(row, 2),
            kind: match text(row, 3).as_str() {
                "i" => PartKind::Index,
                "t" => PartKind::Trigger,
                "p" => PartKind::Policy,
                _ => PartKind::Constraint,
            },
        })
        .collect())
}

/// Something a text can name that is not a relation or routine of the
/// loaded schema, nor a part of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedKind {
    Schema,
    Database,
    Type,
    Extension,
    Role,
    /// A table or view of `pg_catalog` or `information_schema`.
    SystemRelation,
    Server(ServerObjectKind),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogName {
    pub kind: NamedKind,
    /// Empty when it lives in no schema.
    pub schema: String,
    pub name: String,
}

/// The names of everything [`NamedKind`] covers. A kind that cannot be read
/// (some need privileges) is left out.
pub async fn list_names(session: &PinnedSession) -> Vec<CatalogName> {
    let sql = "SELECT 's', '', nspname::text FROM pg_catalog.pg_namespace \
                 WHERE nspname !~ '^pg_(toast|temp)' \
               UNION ALL SELECT 'd', '', datname::text FROM pg_catalog.pg_database \
               UNION ALL SELECT 'r', '', rolname::text FROM pg_catalog.pg_roles \
               UNION ALL SELECT 'e', '', name::text FROM pg_catalog.pg_available_extensions \
               UNION ALL SELECT 'v', n.nspname::text, c.relname::text FROM pg_catalog.pg_class c \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname IN ('pg_catalog','information_schema') \
                   AND c.relkind IN ('r','v','m')";
    let mut names: Vec<CatalogName> = session
        .query_rows(sql)
        .await
        .unwrap_or_default()
        .iter()
        .map(|row| CatalogName {
            kind: match text(row, 0).as_str() {
                "s" => NamedKind::Schema,
                "d" => NamedKind::Database,
                "r" => NamedKind::Role,
                "e" => NamedKind::Extension,
                _ => NamedKind::SystemRelation,
            },
            schema: text(row, 1),
            name: text(row, 2),
        })
        .collect();
    for t in list_types(session).await.unwrap_or_default() {
        names.push(CatalogName {
            kind: NamedKind::Type,
            schema: t.schema,
            name: t.name,
        });
    }
    for kind in ServerObjectKind::ALL {
        for o in list_server_objects(session, kind).await.unwrap_or_default() {
            names.push(CatalogName {
                kind: NamedKind::Server(kind),
                schema: o.schema,
                name: o.name,
            });
        }
    }
    names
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
                    a.attnotnull, pg_catalog.pg_get_expr(d.adbin, d.adrelid), \
                    coalesce(pg_catalog.col_description(a.attrelid, a.attnum), '') \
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
                comment: text(row, 5),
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

    let triggers = session
        .query_rows(&format!(
            "SELECT tgname, pg_catalog.pg_get_triggerdef(oid), tgenabled <> 'D' \
             FROM pg_catalog.pg_trigger WHERE tgrelid = {oid} AND NOT tgisinternal ORDER BY 1"
        ))
        .await?
        .iter()
        .map(|row| (text(row, 0), text(row, 1), text(row, 2) == "t"))
        .collect();

    let policies = pairs(
        session
            .query_rows(&format!(
                "SELECT p.polname, \
                        concat_ws(' ', \
                          'AS', CASE WHEN p.polpermissive THEN 'PERMISSIVE' ELSE 'RESTRICTIVE' END, \
                          'FOR', CASE p.polcmd WHEN 'r' THEN 'SELECT' WHEN 'a' THEN 'INSERT' \
                                 WHEN 'w' THEN 'UPDATE' WHEN 'd' THEN 'DELETE' ELSE 'ALL' END, \
                          'TO', CASE WHEN p.polroles = '{{0}}' THEN 'PUBLIC' ELSE \
                                 (SELECT string_agg(quote_ident(r.rolname), ', ' ORDER BY r.rolname) \
                                  FROM pg_catalog.pg_roles r WHERE r.oid = ANY (p.polroles)) END, \
                          'USING (' || pg_catalog.pg_get_expr(p.polqual, p.polrelid) || ')', \
                          'WITH CHECK (' || pg_catalog.pg_get_expr(p.polwithcheck, p.polrelid) || ')') \
                 FROM pg_catalog.pg_policy p WHERE p.polrelid = {oid} ORDER BY 1"
            ))
            .await?,
    );
    let partitions = pairs(
        session
            .query_rows(&format!(
                "SELECT format('%I.%I', n.nspname, c.relname), \
                        coalesce(pg_catalog.pg_get_expr(c.relpartbound, c.oid), '') \
                 FROM pg_catalog.pg_inherits i \
                 JOIN pg_catalog.pg_class c ON c.oid = i.inhrelid \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE i.inhparent = {oid} AND c.relispartition ORDER BY 1"
            ))
            .await?,
    );
    let rls_enabled = session
        .query_rows(&format!(
            "SELECT relrowsecurity FROM pg_catalog.pg_class WHERE oid = {oid}"
        ))
        .await?
        .first()
        .is_some_and(|row| text(row, 0) == "t");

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
        triggers,
        policies,
        rls_enabled,
        partitions,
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

/// `CREATE TABLE` for `info`, with its constraints, then the indexes that
/// no constraint creates, the way `pg_dump` lays them out.
pub fn table_ddl(info: &TableInfo) -> String {
    let qualified = format!("{}.{}", quote_ident(&info.schema), quote_ident(&info.name));
    let mut lines: Vec<String> = info
        .columns
        .iter()
        .map(|c| {
            let mut line = format!("    {} {}", quote_ident(&c.name), c.type_name);
            if let Some(default) = &c.default {
                line.push_str(&format!(" DEFAULT {default}"));
            }
            if c.not_null {
                line.push_str(" NOT NULL");
            }
            line
        })
        .collect();
    for (name, definition) in &info.constraints {
        // NOT NULL constraints (PostgreSQL 18) are already on the columns.
        if definition.starts_with("NOT NULL") {
            continue;
        }
        lines.push(format!("    CONSTRAINT {} {definition}", quote_ident(name)));
    }
    let mut out = format!("CREATE TABLE {qualified} (\n{}\n);\n", lines.join(",\n"));
    for (name, definition) in &info.indexes {
        if info.constraints.iter().any(|(c, _)| c == name) {
            continue;
        }
        out.push_str(&format!("\n{definition};\n"));
    }
    for (name, definition, enabled) in &info.triggers {
        out.push_str(&format!("\n{definition};\n"));
        if !enabled {
            out.push_str(&format!(
                "ALTER TABLE {qualified} DISABLE TRIGGER {};\n",
                quote_ident(name)
            ));
        }
    }
    if info.rls_enabled {
        out.push_str(&format!(
            "\nALTER TABLE {qualified} ENABLE ROW LEVEL SECURITY;\n"
        ));
    }
    for (name, clauses) in &info.policies {
        out.push_str(&format!(
            "CREATE POLICY {} ON {qualified} {clauses};\n",
            quote_ident(name)
        ));
    }
    let comments: Vec<&ColumnInfo> = info
        .columns
        .iter()
        .filter(|c| !c.comment.is_empty())
        .collect();
    if !comments.is_empty() {
        out.push('\n');
    }
    for column in comments {
        out.push_str(&format!(
            "COMMENT ON COLUMN {qualified}.{} IS {};\n",
            quote_ident(&column.name),
            quote_literal(&column.comment)
        ));
    }
    out
}

/// Whether `object` is still there under the same name.
pub async fn object_exists(
    session: &PinnedSession,
    object: &DbObject,
) -> Result<bool, EngineError> {
    let (table, name, schema) = match object.kind {
        ObjectKind::Function | ObjectKind::Procedure => ("pg_proc", "proname", "pronamespace"),
        _ => ("pg_class", "relname", "relnamespace"),
    };
    let rows = session
        .query_rows(&format!(
            "SELECT 1 FROM pg_catalog.{table} o \
             JOIN pg_catalog.pg_namespace n ON n.oid = o.{schema} \
             WHERE o.oid = {} AND o.{name} = {} AND n.nspname = {}",
            object.oid,
            quote_literal(&object.name),
            quote_literal(&object.schema)
        ))
        .await?;
    Ok(!rows.is_empty())
}

/// Source of a table, sequence, view, materialized view or routine. Views
/// give their query only.
pub async fn object_definition(
    session: &PinnedSession,
    object: &DbObject,
) -> Result<Option<String>, EngineError> {
    let oid = object.oid;
    match object.kind {
        ObjectKind::Table | ObjectKind::PartitionedTable => {
            return Ok(Some(table_ddl(&table_info(session, oid).await?)));
        }
        ObjectKind::Sequence => {
            let rows = session
                .query_rows(&format!(
                    "SELECT pg_catalog.format_type(s.seqtypid, NULL), s.seqstart, \
                            s.seqincrement, s.seqmin, s.seqmax, s.seqcache, s.seqcycle \
                     FROM pg_catalog.pg_sequence s WHERE s.seqrelid = {oid}"
                ))
                .await?;
            return Ok(rows.first().map(|row| {
                format!(
                    "CREATE SEQUENCE {}\n    AS {}\n    START WITH {}\n    INCREMENT BY {}\n    \
                     MINVALUE {}\n    MAXVALUE {}\n    CACHE {}{};\n",
                    object.qualified_name(),
                    text(row, 0),
                    text(row, 1),
                    text(row, 2),
                    text(row, 3),
                    text(row, 4),
                    text(row, 5),
                    if text(row, 6) == "t" {
                        "\n    CYCLE"
                    } else {
                        ""
                    },
                )
            }));
        }
        _ => {}
    }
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

/// A login or group role on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleInfo {
    pub name: String,
    pub login: bool,
    pub superuser: bool,
    pub create_db: bool,
    pub create_role: bool,
    pub replication: bool,
    pub bypass_rls: bool,
    /// -1 for no limit.
    pub connection_limit: i32,
    pub valid_until: Option<String>,
    /// Roles it is a member of.
    pub member_of: Vec<String>,
}

/// Every role except the built-in `pg_*` ones.
pub async fn list_roles(session: &PinnedSession) -> Result<Vec<RoleInfo>, EngineError> {
    let sql = "SELECT r.rolname, r.rolcanlogin, r.rolsuper, r.rolcreatedb, r.rolcreaterole, \
                      r.rolreplication, r.rolbypassrls, r.rolconnlimit, r.rolvaliduntil::text, \
                      (SELECT string_agg(g.rolname, ',' ORDER BY g.rolname) \
                       FROM pg_catalog.pg_auth_members m \
                       JOIN pg_catalog.pg_roles g ON g.oid = m.roleid \
                       WHERE m.member = r.oid) \
               FROM pg_catalog.pg_roles r \
               WHERE r.rolname !~ '^pg_' \
               ORDER BY 1";
    let rows = session.query_rows(sql).await?;
    let flag = |row: &[Option<String>], i: usize| text(row, i) == "t";
    Ok(rows
        .iter()
        .map(|row| RoleInfo {
            name: text(row, 0),
            login: flag(row, 1),
            superuser: flag(row, 2),
            create_db: flag(row, 3),
            create_role: flag(row, 4),
            replication: flag(row, 5),
            bypass_rls: flag(row, 6),
            connection_limit: number(row, 7).unwrap_or(-1),
            valid_until: row.get(8).cloned().flatten(),
            member_of: row
                .get(9)
                .cloned()
                .flatten()
                .map(|s| s.split(',').map(str::to_string).collect())
                .unwrap_or_default(),
        })
        .collect())
}

/// An extension that is installed, or could be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionInfo {
    pub name: String,
    /// The installed version, if installed.
    pub installed: Option<String>,
    /// The version `CREATE EXTENSION` or `ALTER EXTENSION UPDATE` gives.
    pub default_version: Option<String>,
    /// The schema its objects live in, if installed.
    pub schema: Option<String>,
    pub comment: String,
}

impl ExtensionInfo {
    /// Installed, and a newer default version is available.
    pub fn update_available(&self) -> bool {
        matches!((&self.installed, &self.default_version), (Some(a), Some(b)) if a != b)
    }
}

/// Installed extensions first, then the ones the server could install.
pub async fn list_extensions(session: &PinnedSession) -> Result<Vec<ExtensionInfo>, EngineError> {
    let sql = "SELECT a.name, e.extversion, a.default_version, n.nspname, coalesce(a.comment, '') \
               FROM pg_catalog.pg_available_extensions a \
               LEFT JOIN pg_catalog.pg_extension e ON e.extname = a.name \
               LEFT JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace \
               ORDER BY e.extname IS NULL, a.name";
    let rows = session.query_rows(sql).await?;
    Ok(rows
        .iter()
        .map(|row| ExtensionInfo {
            name: text(row, 0),
            installed: row.get(1).cloned().flatten(),
            default_version: row.get(2).cloned().flatten(),
            schema: row.get(3).cloned().flatten(),
            comment: text(row, 4),
        })
        .collect())
}

/// A database on the server, as the Databases group lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DatabaseInfo {
    pub name: String,
    pub owner: String,
    pub encoding: String,
    pub collate: String,
    /// `None` when the role may not connect to it.
    pub size_bytes: Option<i64>,
    /// -1 for no limit.
    pub connection_limit: i32,
    pub is_template: bool,
    pub allow_connections: bool,
    pub tablespace: String,
    pub comment: String,
}

/// Every database on the server, templates last.
pub async fn list_database_infos(
    session: &PinnedSession,
) -> Result<Vec<DatabaseInfo>, EngineError> {
    let sql = "SELECT d.datname, pg_catalog.pg_get_userbyid(d.datdba), \
                      pg_catalog.pg_encoding_to_char(d.encoding), coalesce(d.datcollate, ''), \
                      CASE WHEN pg_catalog.has_database_privilege(d.oid, 'CONNECT') \
                           THEN pg_catalog.pg_database_size(d.oid) END, \
                      d.datconnlimit, d.datistemplate, d.datallowconn, t.spcname, \
                      coalesce(pg_catalog.shobj_description(d.oid, 'pg_database'), '') \
               FROM pg_catalog.pg_database d \
               JOIN pg_catalog.pg_tablespace t ON t.oid = d.dattablespace \
               ORDER BY d.datistemplate, d.datname";
    let rows = session.query_rows(sql).await?;
    Ok(rows
        .iter()
        .map(|row| DatabaseInfo {
            name: text(row, 0),
            owner: text(row, 1),
            encoding: text(row, 2),
            collate: text(row, 3),
            size_bytes: number(row, 4),
            connection_limit: number(row, 5).unwrap_or(-1),
            is_template: text(row, 6) == "t",
            allow_connections: text(row, 7) == "t",
            tablespace: text(row, 8),
            comment: text(row, 9),
        })
        .collect())
}

/// The kind of a user-defined type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TypeKind {
    Enum,
    Domain,
    Composite,
    Range,
}

impl TypeKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Enum => "enum",
            Self::Domain => "domain",
            Self::Composite => "composite",
            Self::Range => "range",
        }
    }
}

/// A type a user created: an enum, a domain, a composite or a range type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeInfo {
    pub schema: String,
    pub name: String,
    pub kind: TypeKind,
    /// The statement that creates it again.
    pub definition: String,
    /// An enum's labels, in order.
    pub labels: Vec<String>,
}

/// User-defined enums, domains, composite and range types, without those an
/// extension owns or a table's row type.
pub async fn list_types(session: &PinnedSession) -> Result<Vec<TypeInfo>, EngineError> {
    let sql = format!(
        "SELECT n.nspname, t.typname, t.typtype::text, \
                CASE t.typtype \
                WHEN 'e' THEN format('CREATE TYPE %I.%I AS ENUM (%s);', n.nspname, t.typname, \
                     (SELECT string_agg(quote_literal(e.enumlabel), ', ' ORDER BY e.enumsortorder) \
                      FROM pg_catalog.pg_enum e WHERE e.enumtypid = t.oid)) \
                WHEN 'd' THEN format('CREATE DOMAIN %I.%I AS %s%s%s%s%s;', n.nspname, t.typname, \
                     pg_catalog.format_type(t.typbasetype, t.typtypmod), \
                     CASE WHEN t.typcollation <> 0 AND t.typcollation <> b.typcollation \
                          THEN ' COLLATE ' || (SELECT format('%I.%I', cn.nspname, co.collname) \
                               FROM pg_catalog.pg_collation co \
                               JOIN pg_catalog.pg_namespace cn ON cn.oid = co.collnamespace \
                               WHERE co.oid = t.typcollation) ELSE '' END, \
                     CASE WHEN t.typdefault IS NOT NULL THEN ' DEFAULT ' || t.typdefault ELSE '' END, \
                     CASE WHEN t.typnotnull THEN ' NOT NULL' ELSE '' END, \
                     coalesce((SELECT string_agg(' CONSTRAINT ' || quote_ident(c.conname) || ' ' \
                                   || pg_catalog.pg_get_constraintdef(c.oid), '' ORDER BY c.conname) \
                               FROM pg_catalog.pg_constraint c \
                               WHERE c.contypid = t.oid AND c.contype <> 'n'), '')) \
                WHEN 'c' THEN format('CREATE TYPE %I.%I AS (%s);', n.nspname, t.typname, \
                     (SELECT string_agg(quote_ident(a.attname) || ' ' \
                                 || pg_catalog.format_type(a.atttypid, a.atttypmod), ', ' ORDER BY a.attnum) \
                      FROM pg_catalog.pg_attribute a \
                      WHERE a.attrelid = t.typrelid AND a.attnum > 0 AND NOT a.attisdropped)) \
                WHEN 'r' THEN format('CREATE TYPE %I.%I AS RANGE (SUBTYPE = %s);', n.nspname, t.typname, \
                     (SELECT pg_catalog.format_type(r.rngsubtype, NULL) \
                      FROM pg_catalog.pg_range r WHERE r.rngtypid = t.oid)) \
                END, \
                CASE WHEN t.typtype = 'e' THEN \
                     (SELECT string_agg(e.enumlabel, E'\\n' ORDER BY e.enumsortorder) \
                      FROM pg_catalog.pg_enum e WHERE e.enumtypid = t.oid) END \
         FROM pg_catalog.pg_type t \
         JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace \
         LEFT JOIN pg_catalog.pg_type b ON b.oid = t.typbasetype \
         LEFT JOIN pg_catalog.pg_class rc ON rc.oid = t.typrelid \
         WHERE t.typtype IN ('e','d','c','r') \
           AND (t.typtype <> 'c' OR rc.relkind = 'c') \
           AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend d \
                           WHERE d.classid = 'pg_catalog.pg_type'::regclass \
                             AND d.objid = t.oid AND d.deptype = 'e') \
           AND {USER_SCHEMA_FILTER} \
         ORDER BY 1, 2 \
         LIMIT 5000"
    );
    let rows = session.query_rows(&sql).await?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let kind = match text(row, 2).as_str() {
                "e" => TypeKind::Enum,
                "d" => TypeKind::Domain,
                "c" => TypeKind::Composite,
                "r" => TypeKind::Range,
                _ => return None,
            };
            let labels = row
                .get(4)
                .cloned()
                .flatten()
                .map(|l| l.split('\n').map(str::to_string).collect())
                .unwrap_or_default();
            Some(TypeInfo {
                schema: text(row, 0),
                name: text(row, 1),
                kind,
                definition: text(row, 3),
                labels,
            })
        })
        .collect())
}

/// A server-level object pgAdmin lists beside the databases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ServerObjectKind {
    Tablespace,
    Publication,
    Subscription,
    ForeignDataWrapper,
    ForeignServer,
    UserMapping,
    EventTrigger,
    Collation,
    TextSearchConfig,
    Aggregate,
    Operator,
}

impl ServerObjectKind {
    pub const ALL: [ServerObjectKind; 11] = [
        Self::Tablespace,
        Self::Publication,
        Self::Subscription,
        Self::ForeignDataWrapper,
        Self::ForeignServer,
        Self::UserMapping,
        Self::EventTrigger,
        Self::Collation,
        Self::TextSearchConfig,
        Self::Aggregate,
        Self::Operator,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Tablespace => "tablespace",
            Self::Publication => "publication",
            Self::Subscription => "subscription",
            Self::ForeignDataWrapper => "foreign data wrapper",
            Self::ForeignServer => "foreign server",
            Self::UserMapping => "user mapping",
            Self::EventTrigger => "event trigger",
            Self::Collation => "collation",
            Self::TextSearchConfig => "text search configuration",
            Self::Aggregate => "aggregate",
            Self::Operator => "operator",
        }
    }

    /// Lives in a schema.
    pub fn in_schema(self) -> bool {
        matches!(
            self,
            Self::Collation | Self::TextSearchConfig | Self::Aggregate | Self::Operator
        )
    }

    /// One row per object: name, owner, parent, detail, items (one per
    /// line), enabled, built in, comment, and for schema objects also
    /// schema, identity and definition.
    fn sql(self) -> String {
        let not_extension = |class: &str, oid: &str| {
            format!(
                "NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend d \
                 WHERE d.classid = '{class}'::regclass AND d.objid = {oid} AND d.deptype = 'e')"
            )
        };
        match self {
            // detail: provider and locale.
            Self::Collation => format!(
                "SELECT c.collname, pg_catalog.pg_get_userbyid(c.collowner), '', \
                        concat_ws(' · ', l.provider, l.locale), NULL, true, false, \
                        pg_catalog.obj_description(c.oid, 'pg_collation'), n.nspname, \
                        format('%I.%I', n.nspname, c.collname), \
                        format('CREATE COLLATION %I.%I (provider = %s, %s%s);', n.nspname, c.collname, \
                               l.provider, \
                               CASE WHEN l.provider = 'libc' \
                                    THEN format('lc_collate = %L, lc_ctype = %L', c.collcollate, c.collctype) \
                                    ELSE format('locale = %L', l.locale) END, \
                               CASE WHEN NOT c.collisdeterministic THEN ', deterministic = false' ELSE '' END) \
                 FROM pg_catalog.pg_collation c \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.collnamespace \
                 CROSS JOIN LATERAL (SELECT \
                     CASE c.collprovider WHEN 'i' THEN 'icu' WHEN 'c' THEN 'libc' \
                          WHEN 'b' THEN 'builtin' ELSE 'default' END AS provider, \
                     coalesce(to_jsonb(c) ->> 'colllocale', to_jsonb(c) ->> 'colliculocale', \
                              c.collcollate) AS locale) l \
                 WHERE {USER_SCHEMA_FILTER} AND {} ORDER BY n.nspname, c.collname",
                not_extension("pg_catalog.pg_collation", "c.oid")
            ),
            // detail: parser; the definition adds each token mapping.
            Self::TextSearchConfig => format!(
                "SELECT c.cfgname, pg_catalog.pg_get_userbyid(c.cfgowner), '', \
                        p.parser, NULL, true, false, \
                        pg_catalog.obj_description(c.oid, 'pg_ts_config'), n.nspname, \
                        format('%I.%I', n.nspname, c.cfgname), \
                        format('CREATE TEXT SEARCH CONFIGURATION %I.%I (PARSER = %s);', \
                               n.nspname, c.cfgname, p.parser) || \
                        coalesce((SELECT string_agg(format(E'\\nALTER TEXT SEARCH CONFIGURATION %I.%I \
                                      ADD MAPPING FOR %s WITH %s;', n.nspname, c.cfgname, t.alias, m.dicts), \
                                      '' ORDER BY t.alias) \
                                  FROM (SELECT mt.maptokentype, string_agg(mt.mapdict::regdictionary::text, \
                                               ', ' ORDER BY mt.mapseqno) AS dicts \
                                        FROM pg_catalog.pg_ts_config_map mt WHERE mt.mapcfg = c.oid \
                                        GROUP BY 1) m \
                                  JOIN pg_catalog.ts_token_type(c.cfgparser) t ON t.tokid = m.maptokentype), '') \
                 FROM pg_catalog.pg_ts_config c \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.cfgnamespace \
                 CROSS JOIN LATERAL (SELECT format('%I.%I', pn.nspname, pr.prsname) AS parser \
                     FROM pg_catalog.pg_ts_parser pr \
                     JOIN pg_catalog.pg_namespace pn ON pn.oid = pr.prsnamespace \
                     WHERE pr.oid = c.cfgparser) p \
                 WHERE {USER_SCHEMA_FILTER} AND {} ORDER BY n.nspname, c.cfgname",
                not_extension("pg_catalog.pg_ts_config", "c.oid")
            ),
            // detail: argument types.
            Self::Aggregate => format!(
                "SELECT p.proname, pg_catalog.pg_get_userbyid(p.proowner), '', \
                        pg_catalog.pg_get_function_identity_arguments(p.oid), NULL, true, false, \
                        pg_catalog.obj_description(p.oid, 'pg_proc'), n.nspname, \
                        format('%I.%I(%s)', n.nspname, p.proname, \
                               pg_catalog.pg_get_function_identity_arguments(p.oid)), \
                        format('CREATE AGGREGATE %I.%I(%s) (SFUNC = %s, STYPE = %s%s%s%s%s);', \
                               n.nspname, p.proname, pg_catalog.pg_get_function_arguments(p.oid), \
                               a.aggtransfn::regproc, pg_catalog.format_type(a.aggtranstype, NULL), \
                               CASE WHEN a.aggfinalfn <> 0 THEN ', FINALFUNC = ' || a.aggfinalfn::regproc END, \
                               CASE WHEN a.aggcombinefn <> 0 THEN ', COMBINEFUNC = ' || a.aggcombinefn::regproc END, \
                               CASE WHEN a.agginitval IS NOT NULL \
                                    THEN ', INITCOND = ' || quote_literal(a.agginitval) END, \
                               CASE WHEN a.aggsortop <> 0 THEN ', SORTOP = ' || \
                                    (SELECT format('OPERATOR(%I.%s)', sn.nspname, so.oprname) \
                                     FROM pg_catalog.pg_operator so \
                                     JOIN pg_catalog.pg_namespace sn ON sn.oid = so.oprnamespace \
                                     WHERE so.oid = a.aggsortop) END) \
                 FROM pg_catalog.pg_proc p \
                 JOIN pg_catalog.pg_aggregate a ON a.aggfnoid = p.oid \
                 JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
                 WHERE a.aggkind = 'n' AND {USER_SCHEMA_FILTER} AND {} \
                 ORDER BY n.nspname, p.proname, 4",
                not_extension("pg_catalog.pg_proc", "p.oid")
            ),
            // detail: left and right argument types.
            Self::Operator => format!(
                "SELECT o.oprname, pg_catalog.pg_get_userbyid(o.oprowner), '', \
                        concat_ws(', ', coalesce(pg_catalog.format_type(nullif(o.oprleft, 0), NULL), 'NONE'), \
                                  coalesce(pg_catalog.format_type(nullif(o.oprright, 0), NULL), 'NONE')), \
                        NULL, true, false, pg_catalog.obj_description(o.oid, 'pg_operator'), n.nspname, \
                        format('%I.%s(%s, %s)', n.nspname, o.oprname, \
                               coalesce(pg_catalog.format_type(nullif(o.oprleft, 0), NULL), 'NONE'), \
                               coalesce(pg_catalog.format_type(nullif(o.oprright, 0), NULL), 'NONE')), \
                        format('CREATE OPERATOR %I.%s (FUNCTION = %s%s%s%s%s%s%s);', n.nspname, o.oprname, \
                               o.oprcode::regproc, \
                               CASE WHEN o.oprleft <> 0 \
                                    THEN ', LEFTARG = ' || pg_catalog.format_type(o.oprleft, NULL) END, \
                               CASE WHEN o.oprright <> 0 \
                                    THEN ', RIGHTARG = ' || pg_catalog.format_type(o.oprright, NULL) END, \
                               (SELECT format(', COMMUTATOR = OPERATOR(%I.%s)', cn.nspname, co.oprname) \
                                FROM pg_catalog.pg_operator co \
                                JOIN pg_catalog.pg_namespace cn ON cn.oid = co.oprnamespace \
                                WHERE co.oid = o.oprcom), \
                               (SELECT format(', NEGATOR = OPERATOR(%I.%s)', gn.nspname, go.oprname) \
                                FROM pg_catalog.pg_operator go \
                                JOIN pg_catalog.pg_namespace gn ON gn.oid = go.oprnamespace \
                                WHERE go.oid = o.oprnegate), \
                               CASE WHEN o.oprrest <> 0 THEN ', RESTRICT = ' || o.oprrest::regproc END, \
                               CASE WHEN o.oprjoin <> 0 THEN ', JOIN = ' || o.oprjoin::regproc END) \
                 FROM pg_catalog.pg_operator o \
                 JOIN pg_catalog.pg_namespace n ON n.oid = o.oprnamespace \
                 WHERE {USER_SCHEMA_FILTER} AND {} ORDER BY n.nspname, o.oprname, 4",
                not_extension("pg_catalog.pg_operator", "o.oid")
            ),
            _ => self.global_sql().to_string(),
        }
    }

    fn global_sql(self) -> &'static str {
        match self {
            // parent: location; detail: options.
            Self::Tablespace => {
                "SELECT t.spcname, pg_catalog.pg_get_userbyid(t.spcowner), \
                        pg_catalog.pg_tablespace_location(t.oid), \
                        coalesce(array_to_string(t.spcoptions, ', '), ''), NULL, true, \
                        t.spcname IN ('pg_default', 'pg_global'), \
                        pg_catalog.shobj_description(t.oid, 'pg_tablespace') \
                 FROM pg_catalog.pg_tablespace t ORDER BY 1"
            }
            // detail: published actions; items: tables, unless all tables.
            Self::Publication => {
                "SELECT p.pubname, pg_catalog.pg_get_userbyid(p.pubowner), \
                        CASE WHEN p.puballtables THEN 'all tables' ELSE '' END, \
                        concat_ws(', ', CASE WHEN p.pubinsert THEN 'insert' END, \
                                  CASE WHEN p.pubupdate THEN 'update' END, \
                                  CASE WHEN p.pubdelete THEN 'delete' END, \
                                  CASE WHEN p.pubtruncate THEN 'truncate' END), \
                        CASE WHEN NOT p.puballtables THEN \
                          (SELECT string_agg(format('%I.%I', t.schemaname, t.tablename), E'\n' \
                                             ORDER BY 1) \
                           FROM pg_catalog.pg_publication_tables t WHERE t.pubname = p.pubname) END, \
                        true, false, pg_catalog.obj_description(p.oid, 'pg_publication') \
                 FROM pg_catalog.pg_publication p ORDER BY 1"
            }
            // items: publications. The connection string is never read.
            Self::Subscription => {
                "SELECT s.subname, pg_catalog.pg_get_userbyid(s.subowner), '', \
                        coalesce(s.subslotname::text, ''), \
                        array_to_string(s.subpublications, E'\n'), s.subenabled, false, \
                        pg_catalog.shobj_description(s.oid, 'pg_subscription') \
                 FROM pg_catalog.pg_subscription s \
                 WHERE s.subdbid = (SELECT oid FROM pg_catalog.pg_database \
                                    WHERE datname = current_database()) \
                 ORDER BY 1"
            }
            // detail: handler; items: options.
            Self::ForeignDataWrapper => {
                "SELECT w.fdwname, pg_catalog.pg_get_userbyid(w.fdwowner), \
                        CASE WHEN w.fdwvalidator <> 0 THEN w.fdwvalidator::regproc::text ELSE '' END, \
                        CASE WHEN w.fdwhandler <> 0 THEN w.fdwhandler::regproc::text ELSE '' END, \
                        array_to_string(w.fdwoptions, E'\n'), true, false, \
                        pg_catalog.obj_description(w.oid, 'pg_foreign_data_wrapper') \
                 FROM pg_catalog.pg_foreign_data_wrapper w ORDER BY 1"
            }
            // parent: wrapper; detail: `TYPE '…' VERSION '…'`; items: options.
            Self::ForeignServer => {
                "SELECT s.srvname, pg_catalog.pg_get_userbyid(s.srvowner), w.fdwname, \
                        concat_ws(' ', 'TYPE ' || quote_literal(s.srvtype), \
                                  'VERSION ' || quote_literal(s.srvversion)), \
                        array_to_string(s.srvoptions, E'\n'), true, false, \
                        pg_catalog.obj_description(s.oid, 'pg_foreign_server') \
                 FROM pg_catalog.pg_foreign_server s \
                 JOIN pg_catalog.pg_foreign_data_wrapper w ON w.oid = s.srvfdw ORDER BY 1"
            }
            // name: the user; parent: the server. Options can hold a
            // password and are never read.
            Self::UserMapping => {
                "SELECT m.usename, '', m.srvname, '', NULL, true, false, NULL \
                 FROM pg_catalog.pg_user_mappings m ORDER BY 3, 1"
            }
            // parent: event; detail: function; items: tags.
            Self::EventTrigger => {
                "SELECT e.evtname, pg_catalog.pg_get_userbyid(e.evtowner), e.evtevent, \
                        e.evtfoid::regproc::text, array_to_string(e.evttags, E'\n'), \
                        e.evtenabled <> 'D', false, \
                        pg_catalog.obj_description(e.oid, 'pg_event_trigger') \
                 FROM pg_catalog.pg_event_trigger e ORDER BY 1"
            }
            _ => unreachable!("schema objects have their own query"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerObject {
    pub kind: ServerObjectKind,
    pub name: String,
    pub owner: String,
    /// Tablespace location, publication scope, wrapper validator, the
    /// server's wrapper, the mapping's server, or the trigger's event.
    pub parent: String,
    /// Tablespace options, published actions, subscription slot, wrapper
    /// handler, server type and version, or trigger function.
    pub detail: String,
    /// Publication tables, subscription publications, options, or tags.
    pub items: Vec<String>,
    pub enabled: bool,
    /// `pg_default` and `pg_global`.
    pub built_in: bool,
    pub comment: String,
    /// The schema, for schema objects.
    pub schema: String,
    /// How a statement names it, e.g. `public.agg(integer)`; blank for
    /// server objects, which their name identifies.
    pub identity: String,
    /// Its CREATE statement, built by the server; blank where the client
    /// builds it.
    pub definition: String,
}

/// Reads one kind of server object.
pub async fn list_server_objects(
    session: &PinnedSession,
    kind: ServerObjectKind,
) -> Result<Vec<ServerObject>, EngineError> {
    let rows = session.query_rows(&kind.sql()).await?;
    Ok(rows
        .iter()
        .map(|row| ServerObject {
            kind,
            name: text(row, 0),
            owner: text(row, 1),
            parent: text(row, 2),
            detail: text(row, 3),
            items: row
                .get(4)
                .cloned()
                .flatten()
                .filter(|s| !s.is_empty())
                .map(|s| s.split('\n').map(str::to_string).collect())
                .unwrap_or_default(),
            enabled: text(row, 5) == "t",
            built_in: text(row, 6) == "t",
            comment: text(row, 7),
            schema: text(row, 8),
            identity: text(row, 9),
            definition: text(row, 10),
        })
        .collect())
}

/// How strongly one object is bound to another, from `pg_depend.deptype`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DependencyType {
    /// `n`: dropping the referenced object needs CASCADE.
    Normal,
    /// `a`: dropped along with the referenced object.
    Auto,
    /// `i`: part of the referenced object's implementation.
    Internal,
    /// `e`: a member of an extension.
    Extension,
    /// `x`: needs the extension, and is dropped with it.
    AutoExtension,
    /// `P` / `S`: a partition's part of a partitioned object.
    Partition,
}

impl DependencyType {
    /// The `deptype` letter as the server stores it.
    pub fn from_code(code: &str) -> Self {
        match code {
            "a" => Self::Auto,
            "i" => Self::Internal,
            "e" => Self::Extension,
            "x" => Self::AutoExtension,
            "P" | "S" => Self::Partition,
            _ => Self::Normal,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Auto => "auto",
            Self::Internal => "internal",
            Self::Extension => "extension",
            Self::AutoExtension => "auto extension",
            Self::Partition => "partition",
        }
    }
}

/// One step on the way from the selected object to a dependency: the
/// object's identity, and the columns of this object used by the next step
/// toward the root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyPathStep {
    pub identity: String,
    pub columns: Vec<String>,
}

impl DependencyPathStep {
    /// The identity, with `.columns` when the step goes through columns.
    pub fn label(&self) -> String {
        if self.columns.is_empty() {
            self.identity.clone()
        } else {
            format!("{}.{}", self.identity, self.columns.join(", "))
        }
    }
}

/// One object on either side of a dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    /// `true`: the selected object depends on this one. `false`: this one
    /// depends on the selected object.
    pub depends_on: bool,
    /// `pg_identify_object`'s type, e.g. `table`, `view`, `index`.
    pub kind: String,
    /// Its qualified name, e.g. `public.orders` or `public.f(integer)`.
    pub identity: String,
    /// The kind of link, from `pg_depend.deptype`.
    pub deptype: DependencyType,
    /// Dropped along with the other object (`DROP` needs no CASCADE).
    pub automatic: bool,
    /// The columns the link goes through: this object's (a view reading
    /// `orders.total`), or, for a direct link, the selected object's (its
    /// column typed by this type).
    pub columns: Vec<String>,
    /// Steps from the selected object: 1 for a direct link.
    pub depth: u32,
    /// For an indirect link, the object one step nearer the selected one.
    pub via: Option<String>,
    /// The relation's oid, when it is a table, view or sequence, so the
    /// explorer can open it.
    pub relation: Option<u32>,
    /// The function or procedure's oid, so the explorer can open it.
    pub routine: Option<u32>,
    /// The full chain from the selected object to this one; direct rows
    /// have two steps (the selected object and this one).
    pub path: Vec<DependencyPathStep>,
}

impl Dependency {
    /// The oid the explorer opens on click: a relation's or a routine's.
    pub fn openable(&self) -> Option<u32> {
        self.relation.or(self.routine)
    }
}

/// The object whose dependencies to read. Tables, views, sequences and
/// routines go by oid; the rest by name, resolved on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencyTarget {
    /// A table, view, materialized view, sequence or foreign table.
    Relation(u32),
    /// A function or procedure.
    Routine(u32),
    /// A type or domain.
    Type {
        schema: String,
        name: String,
    },
    Extension(String),
    /// A trigger of the relation with this oid.
    Trigger {
        table: u32,
        name: String,
    },
    /// A constraint of the relation with this oid.
    Constraint {
        table: u32,
        name: String,
    },
}

impl From<&DbObject> for DependencyTarget {
    fn from(object: &DbObject) -> Self {
        match object.kind {
            ObjectKind::Function | ObjectKind::Procedure => Self::Routine(object.oid),
            _ => Self::Relation(object.oid),
        }
    }
}

impl DependencyTarget {
    /// `(catalog, oid expression)`: the `pg_depend` class and object id.
    fn class_and_oid(&self) -> (&'static str, String) {
        match self {
            Self::Relation(oid) => ("pg_class", format!("{oid}::oid")),
            Self::Routine(oid) => ("pg_proc", format!("{oid}::oid")),
            Self::Type { schema, name } => (
                "pg_type",
                format!(
                    "(SELECT t.oid FROM pg_catalog.pg_type t \
                     JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace \
                     WHERE n.nspname = {} AND t.typname = {})",
                    quote_literal(schema),
                    quote_literal(name)
                ),
            ),
            Self::Extension(name) => (
                "pg_extension",
                format!(
                    "(SELECT oid FROM pg_catalog.pg_extension WHERE extname = {})",
                    quote_literal(name)
                ),
            ),
            Self::Trigger { table, name } => (
                "pg_trigger",
                format!(
                    "(SELECT oid FROM pg_catalog.pg_trigger \
                     WHERE tgrelid = {table}::oid AND tgname = {})",
                    quote_literal(name)
                ),
            ),
            Self::Constraint { table, name } => (
                "pg_constraint",
                format!(
                    "(SELECT oid FROM pg_catalog.pg_constraint \
                     WHERE conrelid = {table}::oid AND conname = {})",
                    quote_literal(name)
                ),
            ),
        }
    }
}

/// The deepest a transitive walk goes.
pub const MAX_DEPENDENCY_DEPTH: u32 = 8;
/// Rows read per direction.
const DEPENDENCY_ROW_LIMIT: u32 = 500;

/// How far to follow dependencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DependencyOptions {
    /// Follow links of links, up to `max_depth` steps.
    pub transitive: bool,
    /// Steps to follow when transitive, capped at [`MAX_DEPENDENCY_DEPTH`].
    pub max_depth: u32,
}

impl Default for DependencyOptions {
    /// Direct links only.
    fn default() -> Self {
        Self {
            transitive: false,
            max_depth: 5,
        }
    }
}

impl DependencyOptions {
    pub fn transitive() -> Self {
        Self {
            transitive: true,
            ..Self::default()
        }
    }

    /// The steps the walk takes.
    pub fn depth(self) -> u32 {
        if self.transitive {
            self.max_depth.clamp(1, MAX_DEPENDENCY_DEPTH)
        } else {
            1
        }
    }
}

const PG_CLASS: &str = "'pg_catalog.pg_class'::regclass::oid";
const PG_TYPE: &str = "'pg_catalog.pg_type'::regclass::oid";
const PG_REWRITE: &str = "'pg_catalog.pg_rewrite'::regclass::oid";
const PG_ATTRDEF: &str = "'pg_catalog.pg_attrdef'::regclass::oid";

/// The `pg_depend` keys that stand for node `w`: itself, a view's rewrite
/// rules, a table's column defaults, a relation's row type and its array,
/// a composite type's relation and a type's array.
fn dependency_sources(w: &str) -> String {
    format!(
        "SELECT {w}.c AS c, {w}.o AS o \
         UNION ALL SELECT {PG_REWRITE}, r.oid FROM pg_catalog.pg_rewrite r \
           WHERE {w}.c = {PG_CLASS} AND r.ev_class = {w}.o \
         UNION ALL SELECT {PG_ATTRDEF}, ad.oid FROM pg_catalog.pg_attrdef ad \
           WHERE {w}.c = {PG_CLASS} AND ad.adrelid = {w}.o \
         UNION ALL SELECT {PG_TYPE}, k.reltype FROM pg_catalog.pg_class k \
           WHERE {w}.c = {PG_CLASS} AND k.oid = {w}.o AND k.reltype <> 0 \
         UNION ALL SELECT {PG_TYPE}, t.typarray FROM pg_catalog.pg_class k \
           JOIN pg_catalog.pg_type t ON t.oid = k.reltype \
           WHERE {w}.c = {PG_CLASS} AND k.oid = {w}.o AND t.typarray <> 0 \
         UNION ALL SELECT {PG_CLASS}, t.typrelid FROM pg_catalog.pg_type t \
           WHERE {w}.c = {PG_TYPE} AND t.oid = {w}.o AND t.typrelid <> 0 \
         UNION ALL SELECT {PG_TYPE}, t.typarray FROM pg_catalog.pg_type t \
           WHERE {w}.c = {PG_TYPE} AND t.oid = {w}.o AND t.typarray <> 0"
    )
}

/// Maps a `pg_depend` key `(c, o, sub)` to the object a person knows,
/// with the column it names: a rewrite rule to its view, a column default
/// to its table and column, a composite type's relation to the type, a
/// relation's row type to the relation and an array type to its element.
fn dependency_node(c: &str, o: &str, sub: &str) -> String {
    format!(
        "SELECT CASE WHEN rw.oid IS NOT NULL OR ad.oid IS NOT NULL THEN {PG_CLASS} \
                     WHEN kc.oid IS NOT NULL THEN {PG_TYPE} \
                     WHEN tr.oid IS NOT NULL THEN {PG_CLASS} \
                     WHEN te.oid IS NOT NULL THEN {PG_TYPE} \
                     ELSE x.c END, \
                CASE WHEN rw.oid IS NOT NULL THEN rw.ev_class \
                     WHEN ad.oid IS NOT NULL THEN ad.adrelid \
                     WHEN kc.oid IS NOT NULL THEN kc.reltype \
                     WHEN tr.oid IS NOT NULL THEN tr.oid \
                     WHEN te.oid IS NOT NULL THEN te.oid \
                     ELSE x.o END, \
                at.attname::text \
         FROM (SELECT {c} AS c, {o} AS o, {sub} AS sub) x \
         LEFT JOIN pg_catalog.pg_rewrite rw ON x.c = {PG_REWRITE} AND rw.oid = x.o \
         LEFT JOIN pg_catalog.pg_attrdef ad ON x.c = {PG_ATTRDEF} AND ad.oid = x.o \
         LEFT JOIN pg_catalog.pg_class kc \
           ON x.c = {PG_CLASS} AND kc.oid = x.o AND kc.relkind = 'c' \
         LEFT JOIN pg_catalog.pg_type t ON x.c = {PG_TYPE} AND t.oid = x.o \
         LEFT JOIN pg_catalog.pg_type te ON te.oid = t.typelem AND te.typarray = t.oid \
         LEFT JOIN pg_catalog.pg_class tr \
           ON tr.oid = COALESCE(te.typrelid, t.typrelid) AND tr.relkind <> 'c' \
         LEFT JOIN pg_catalog.pg_attribute at \
           ON at.attrelid = CASE WHEN ad.oid IS NOT NULL THEN ad.adrelid \
                                 WHEN x.c = {PG_CLASS} THEN x.o END \
          AND at.attnum = COALESCE(ad.adnum, x.sub) AND at.attnum > 0"
    )
}

/// One direction of the walk: `up` follows what a node depends on, else
/// what depends on it. `UNION` keeps one row per step, object and link,
/// so an object reached many ways is read once per step, and the depth
/// cap ends any cycle; the selected object is never stepped onto again.
fn dependency_walk(name: &str, up: bool, max_depth: u32) -> String {
    let (join, other, mine) = if up {
        (
            "d.classid = s.c AND d.objid = s.o",
            ("d.refclassid", "d.refobjid", "d.refobjsubid"),
            ("d.classid", "d.objid", "d.objsubid"),
        )
    } else {
        (
            "d.refclassid = s.c AND d.refobjid = s.o",
            ("d.classid", "d.objid", "d.objsubid"),
            ("d.refclassid", "d.refobjid", "d.refobjsubid"),
        )
    };
    let node = dependency_node(other.0, other.1, other.2);
    let sources = dependency_sources("w");
    let (mc, mo, ms) = mine;
    // Downward walks also carry the referenced parent's columns past the
    // first step; upward walks already get them from the referenced node.
    let fallback_guard = if up {
        "WHEN w.depth > 0 THEN NULL "
    } else {
        ""
    };
    format!(
        "{name}(depth, c, o, deptype, col, pc, po) AS ( \
           SELECT 0, me.c, me.o, NULL::text, NULL::text, NULL::oid, NULL::oid FROM me \
           UNION \
           SELECT w.depth + 1, n.c, n.o, d.deptype::text, \
                  COALESCE(n.col, CASE {fallback_guard}WHEN {mc} = {PG_CLASS} AND {ms} > 0 \
                       THEN (SELECT a.attname::text FROM pg_catalog.pg_attribute a \
                             WHERE a.attrelid = {mo} AND a.attnum = {ms}) \
                       WHEN {mc} = {PG_ATTRDEF} \
                       THEN (SELECT a.attname::text FROM pg_catalog.pg_attrdef ad \
                             JOIN pg_catalog.pg_attribute a \
                               ON a.attrelid = ad.adrelid AND a.attnum = ad.adnum \
                             WHERE ad.oid = {mo}) END) \
                    COLLATE \"default\", \
                  w.c, w.o \
           FROM {name} w \
           CROSS JOIN LATERAL ({sources}) s(c, o) \
           JOIN pg_catalog.pg_depend d ON {join} \
           CROSS JOIN LATERAL ({node}) n(c, o, col) \
           CROSS JOIN me \
           WHERE w.depth < {max_depth} AND d.deptype <> 'p' \
             AND NOT (n.c = me.c AND n.o = me.o) \
             AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_class k \
                 JOIN pg_catalog.pg_namespace ns ON ns.oid = k.relnamespace \
                 WHERE n.c = {PG_CLASS} AND k.oid = n.o AND ns.nspname = 'pg_toast'))"
    )
}

/// The query behind [`dependencies`]. Columns: depends on (bool), depth,
/// type, identity, deptype, columns (`, `-separated), relation oid,
/// routine oid, via.
pub fn dependencies_sql(target: &DependencyTarget, options: DependencyOptions) -> String {
    let (class, oid) = target.class_and_oid();
    let depth = options.depth();
    let up = dependency_walk("up", true, depth);
    let down = dependency_walk("down", false, depth);
    format!(
        "WITH RECURSIVE me(c, o) AS (SELECT 'pg_catalog.{class}'::regclass::oid, {oid}), \
         root AS (SELECT i.identity FROM me \
                  CROSS JOIN LATERAL pg_catalog.pg_identify_object(me.c, me.o, 0) i), \
         {up}, {down}, \
         hits AS ( \
           SELECT true AS on_it, * FROM up WHERE depth > 0 \
           UNION ALL SELECT false, * FROM down WHERE depth > 0), \
         firsts AS ( \
           SELECT h.*, min(h.depth) OVER (PARTITION BY h.on_it, h.c, h.o) AS first FROM hits h), \
         nodes AS ( \
           SELECT on_it, c, o, depth, \
                  (array_agg(deptype ORDER BY CASE deptype WHEN 'i' THEN 0 WHEN 'P' THEN 1 \
                       WHEN 'S' THEN 1 WHEN 'e' THEN 2 WHEN 'x' THEN 3 WHEN 'a' THEN 4 \
                       ELSE 5 END))[1] AS deptype, \
                  string_agg(DISTINCT col, ', ' ORDER BY col) AS cols, \
                  (array_agg(pc ORDER BY pc, po))[1] AS pc, \
                  (array_agg(po ORDER BY pc, po))[1] AS po \
           FROM firsts WHERE depth = first GROUP BY on_it, c, o, depth), \
         named AS ( \
           SELECT n.on_it, n.depth, i.type, i.identity, n.deptype, n.cols, \
                  CASE WHEN k.relkind IN ('r', 'p', 'f', 'v', 'm', 'S') THEN n.o END AS relation, \
                  CASE WHEN n.c = 'pg_catalog.pg_proc'::regclass::oid THEN n.o END AS routine, \
                  CASE WHEN n.depth > 1 THEN \
                       (SELECT v.identity FROM pg_catalog.pg_identify_object(n.pc, n.po, 0) v) \
                  END AS via, \
                  row_number() OVER (PARTITION BY n.on_it ORDER BY n.depth, i.type, i.identity) AS nr \
           FROM nodes n \
           CROSS JOIN LATERAL pg_catalog.pg_identify_object(n.c, n.o, 0) i \
           LEFT JOIN pg_catalog.pg_class k ON n.c = {PG_CLASS} AND k.oid = n.o \
           WHERE i.identity IS NOT NULL) \
         SELECT on_it AS depends_on, depth, type, identity, deptype, \
                cols AS columns, relation, routine, via, \
                (SELECT identity FROM root) AS root \
         FROM named WHERE nr <= {DEPENDENCY_ROW_LIMIT} \
         ORDER BY on_it DESC, depth, type, identity"
    )
}

/// What `target` depends on and what depends on it, from `pg_depend`,
/// named by `pg_identify_object`. A view's links go through its rewrite
/// rule, so rules are shown as their views; column defaults as their
/// tables; row and array types as what they belong to.
pub async fn dependencies(
    session: &PinnedSession,
    target: &DependencyTarget,
    options: DependencyOptions,
) -> Result<Vec<Dependency>, EngineError> {
    let rows = session
        .query_rows(&dependencies_sql(target, options))
        .await?;
    let root = rows
        .first()
        .and_then(|row| row.get(9))
        .cloned()
        .flatten()
        .unwrap_or_default();
    let mut deps: Vec<Dependency> = rows
        .iter()
        .map(|row| {
            let deptype = DependencyType::from_code(&text(row, 4));
            Dependency {
                depends_on: text(row, 0) == "t",
                depth: number(row, 1).unwrap_or(1),
                kind: text(row, 2),
                identity: text(row, 3),
                deptype,
                automatic: deptype != DependencyType::Normal,
                columns: row
                    .get(5)
                    .cloned()
                    .flatten()
                    .map(|s| s.split(", ").map(str::to_string).collect())
                    .unwrap_or_default(),
                relation: number(row, 6),
                routine: number(row, 7),
                via: row.get(8).cloned().flatten(),
                path: Vec::new(),
            }
        })
        .collect();
    attach_paths(&mut deps, &root);
    Ok(deps)
}

/// Builds each row's full path from `via`/`depth` and the columns of the
/// referenced step. A row's columns belong to the referenced object: the
/// row itself when walking up, its parent when walking down.
fn attach_paths(rows: &mut [Dependency], root: &str) {
    if root.is_empty() {
        return;
    }
    let index: std::collections::HashMap<(bool, String), usize> = rows
        .iter()
        .enumerate()
        .map(|(i, d)| ((d.depends_on, d.identity.clone()), i))
        .collect();
    let mut paths = Vec::with_capacity(rows.len());
    for ix in 0..rows.len() {
        let mut chain = vec![ix];
        let mut cur = ix;
        while rows[cur].depth > 1 {
            let Some(via) = rows[cur].via.as_deref() else {
                break;
            };
            let Some(&parent) = index.get(&(rows[cur].depends_on, via.to_string())) else {
                break;
            };
            if parent == cur || chain.contains(&parent) {
                break;
            }
            chain.push(parent);
            cur = parent;
        }
        chain.reverse();
        let up = rows[ix].depends_on;
        let mut steps = Vec::with_capacity(chain.len() + 1);
        if up {
            steps.push(DependencyPathStep {
                identity: root.to_string(),
                columns: Vec::new(),
            });
            for &idx in &chain {
                steps.push(DependencyPathStep {
                    identity: rows[idx].identity.clone(),
                    columns: rows[idx].columns.clone(),
                });
            }
        } else {
            let root_cols = chain
                .first()
                .map(|&idx| rows[idx].columns.clone())
                .unwrap_or_default();
            steps.push(DependencyPathStep {
                identity: root.to_string(),
                columns: root_cols,
            });
            for (pos, &idx) in chain.iter().enumerate() {
                let columns = chain
                    .get(pos + 1)
                    .map(|&next| rows[next].columns.clone())
                    .unwrap_or_default();
                steps.push(DependencyPathStep {
                    identity: rows[idx].identity.clone(),
                    columns,
                });
            }
        }
        paths.push(steps);
    }
    for (row, path) in rows.iter_mut().zip(paths) {
        row.path = path;
    }
}

/// Direct dependencies of an explorer object, both ways.
pub async fn object_dependencies(
    session: &PinnedSession,
    object: &DbObject,
) -> Result<Vec<Dependency>, EngineError> {
    dependencies(
        session,
        &DependencyTarget::from(object),
        DependencyOptions::default(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_sql_is_direct_by_default() {
        let sql = dependencies_sql(
            &DependencyTarget::Relation(42),
            DependencyOptions::default(),
        );
        if let Ok(path) = std::env::var("NEXQL_DUMP_DEPS_SQL") {
            std::fs::write(path, &sql).unwrap();
        }
        assert!(sql.starts_with(
            "WITH RECURSIVE me(c, o) AS (SELECT 'pg_catalog.pg_class'::regclass::oid, 42::oid)"
        ));
        // One step each way.
        assert_eq!(sql.matches("w.depth < 1 ").count(), 2);
        // Views resolve through their rewrite rules, and both ways are read.
        assert!(sql.contains("pg_catalog.pg_rewrite r"));
        assert!(sql.contains("d.classid = s.c AND d.objid = s.o"));
        assert!(sql.contains("d.refclassid = s.c AND d.refobjid = s.o"));
        assert!(sql.contains("pg_catalog.pg_identify_object(n.c, n.o, 0)"));
        assert!(sql.contains("nr <= 500"));
    }

    #[test]
    fn dependency_sql_walks_transitively_up_to_the_cap() {
        let deep = |max_depth| {
            dependencies_sql(
                &DependencyTarget::Routine(7),
                DependencyOptions {
                    transitive: true,
                    max_depth,
                },
            )
        };
        assert!(deep(3).contains("'pg_catalog.pg_proc'::regclass::oid, 7::oid"));
        assert_eq!(deep(3).matches("w.depth < 3 ").count(), 2);
        let cap = format!("w.depth < {MAX_DEPENDENCY_DEPTH} ");
        assert_eq!(deep(1000).matches(cap.as_str()).count(), 2);
        assert_eq!(deep(0).matches("w.depth < 1 ").count(), 2);
        assert_eq!(DependencyOptions::transitive().depth(), 5);
        // Cycle-safe: rows are deduplicated and the start is never revisited.
        assert!(deep(3).contains("UNION SELECT w.depth + 1"));
        assert!(deep(3).contains("NOT (n.c = me.c AND n.o = me.o)"));
    }

    #[test]
    fn dependency_targets_by_name_are_quoted() {
        let sql = |t: DependencyTarget| dependencies_sql(&t, DependencyOptions::default());
        let ty = sql(DependencyTarget::Type {
            schema: "app".into(),
            name: "it's".into(),
        });
        assert!(ty.contains("'pg_catalog.pg_type'::regclass::oid, (SELECT t.oid"));
        assert!(ty.contains("n.nspname = 'app' AND t.typname = 'it''s'"));
        let ext = sql(DependencyTarget::Extension("pgcrypto".into()));
        assert!(ext.contains("'pg_catalog.pg_extension'::regclass::oid"));
        assert!(ext.contains("WHERE extname = 'pgcrypto'"));
        let trigger = sql(DependencyTarget::Trigger {
            table: 9,
            name: "audit".into(),
        });
        assert!(trigger.contains("tgrelid = 9::oid AND tgname = 'audit'"));
        let check = sql(DependencyTarget::Constraint {
            table: 9,
            name: "positive".into(),
        });
        assert!(check.contains("conrelid = 9::oid AND conname = 'positive'"));
    }

    #[test]
    fn dependency_types_read_their_letters() {
        assert_eq!(DependencyType::from_code("n"), DependencyType::Normal);
        assert_eq!(DependencyType::from_code("a"), DependencyType::Auto);
        assert_eq!(DependencyType::from_code("i"), DependencyType::Internal);
        assert_eq!(DependencyType::from_code("e"), DependencyType::Extension);
        assert_eq!(
            DependencyType::from_code("x"),
            DependencyType::AutoExtension
        );
        assert_eq!(DependencyType::from_code("P"), DependencyType::Partition);
        assert_eq!(DependencyType::Internal.label(), "internal");
        let object = DbObject {
            oid: 3,
            schema: "public".into(),
            name: "f".into(),
            kind: ObjectKind::Procedure,
            row_estimate: None,
            arguments: None,
            from_extension: false,
        };
        assert_eq!(
            DependencyTarget::from(&object),
            DependencyTarget::Routine(3)
        );
    }

    #[test]
    fn table_ddl_lists_columns_constraints_and_other_indexes() {
        let info = TableInfo {
            oid: 1,
            schema: "public".into(),
            name: "orders".into(),
            relkind: 'r',
            columns: vec![
                ColumnInfo {
                    attnum: 1,
                    name: "id".into(),
                    type_name: "bigint".into(),
                    not_null: true,
                    default: Some("nextval('orders_id_seq'::regclass)".into()),
                    comment: String::new(),
                },
                ColumnInfo {
                    attnum: 2,
                    name: "total".into(),
                    type_name: "numeric(10,2)".into(),
                    not_null: false,
                    default: None,
                    comment: String::new(),
                },
            ],
            primary_key: vec![1],
            indexes: vec![
                (
                    "orders_pkey".into(),
                    "CREATE UNIQUE INDEX orders_pkey ON public.orders USING btree (id)".into(),
                ),
                (
                    "orders_total_idx".into(),
                    "CREATE INDEX orders_total_idx ON public.orders USING btree (total)".into(),
                ),
            ],
            constraints: vec![
                ("orders_pkey".into(), "PRIMARY KEY (id)".into()),
                ("orders_id_not_null".into(), "NOT NULL id".into()),
            ],
            triggers: Vec::new(),
            policies: Vec::new(),
            rls_enabled: false,
            partitions: Vec::new(),
        };
        assert_eq!(
            table_ddl(&info),
            "CREATE TABLE \"public\".\"orders\" (\n    \"id\" bigint DEFAULT nextval('orders_id_seq'::regclass) NOT NULL,\n    \
             \"total\" numeric(10,2),\n    CONSTRAINT \"orders_pkey\" PRIMARY KEY (id)\n);\n\n\
             CREATE INDEX orders_total_idx ON public.orders USING btree (total);\n"
        );
    }

    #[test]
    fn quoting_handles_quotes_dots_and_backslashes() {
        assert_eq!(quote_ident("weird\"name"), "\"weird\"\"name\"");
        assert_eq!(quote_ident("a.b"), "\"a.b\"");
        assert_eq!(quote_literal("O'Brien"), "'O''Brien'");
        assert_eq!(quote_literal("a\\'; DROP"), "E'a\\\\''; DROP'");
    }

    #[test]
    fn table_ddl_disables_triggers_that_are_off() {
        let info = TableInfo {
            oid: 2,
            schema: "public".into(),
            name: "orders".into(),
            relkind: 'r',
            columns: vec![ColumnInfo {
                attnum: 1,
                name: "id".into(),
                type_name: "int".into(),
                not_null: false,
                default: None,
                comment: String::new(),
            }],
            primary_key: Vec::new(),
            indexes: Vec::new(),
            constraints: Vec::new(),
            triggers: vec![
                (
                    "audit".into(),
                    "CREATE TRIGGER audit AFTER INSERT ON public.orders FOR EACH ROW EXECUTE FUNCTION log()"
                        .into(),
                    false,
                ),
                (
                    "touch".into(),
                    "CREATE TRIGGER touch BEFORE UPDATE ON public.orders FOR EACH ROW EXECUTE FUNCTION now_fn()"
                        .into(),
                    true,
                ),
            ],
            policies: Vec::new(),
            rls_enabled: false,
            partitions: Vec::new(),
        };
        let ddl = table_ddl(&info);
        assert!(ddl.contains("CREATE TRIGGER audit"));
        assert!(ddl.contains("ALTER TABLE \"public\".\"orders\" DISABLE TRIGGER \"audit\";"));
        assert!(!ddl.contains("DISABLE TRIGGER \"touch\""));
    }

    #[test]
    fn labels_and_codes_for_server_objects_and_dependencies() {
        let labels: Vec<&str> = [
            ServerObjectKind::Subscription,
            ServerObjectKind::ForeignDataWrapper,
            ServerObjectKind::ForeignServer,
            ServerObjectKind::UserMapping,
            ServerObjectKind::EventTrigger,
            ServerObjectKind::Collation,
            ServerObjectKind::TextSearchConfig,
            ServerObjectKind::Aggregate,
            ServerObjectKind::Operator,
        ]
        .into_iter()
        .map(ServerObjectKind::label)
        .collect();
        assert_eq!(
            labels,
            [
                "subscription",
                "foreign data wrapper",
                "foreign server",
                "user mapping",
                "event trigger",
                "collation",
                "text search configuration",
                "aggregate",
                "operator",
            ]
        );

        let kinds = |code: &str| DependencyType::from_code(code).label();
        assert_eq!(kinds("n"), "normal");
        assert_eq!(kinds("a"), "auto");
        assert_eq!(kinds("i"), "internal");
        assert_eq!(kinds("e"), "extension");
        assert_eq!(kinds("x"), "auto extension");
        assert_eq!(kinds("P"), "partition");
        assert_eq!(kinds("S"), "partition");
        assert_eq!(kinds("?"), "normal", "unknown codes read as normal");
    }

    fn step_dep(
        depends_on: bool,
        identity: &str,
        depth: u32,
        via: Option<&str>,
        columns: &[&str],
    ) -> Dependency {
        Dependency {
            depends_on,
            kind: "table".into(),
            identity: identity.into(),
            deptype: DependencyType::Normal,
            automatic: false,
            columns: columns.iter().map(|c| c.to_string()).collect(),
            depth,
            via: via.map(str::to_string),
            relation: None,
            routine: None,
            path: Vec::new(),
        }
    }

    fn identities(path: &[DependencyPathStep]) -> Vec<(&str, Vec<&str>)> {
        path.iter()
            .map(|s| {
                (
                    s.identity.as_str(),
                    s.columns.iter().map(String::as_str).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn dependency_paths_run_from_the_selected_object_outward() {
        // Things that depend on the root, reached through A.
        let mut rows = vec![
            step_dep(false, "A", 1, None, &["x"]),
            step_dep(false, "B", 2, Some("A"), &["y"]),
        ];
        attach_paths(&mut rows, "root");
        assert_eq!(
            identities(&rows[0].path),
            [("root", vec!["x"]), ("A", vec![])]
        );
        assert_eq!(
            identities(&rows[1].path),
            [("root", vec!["x"]), ("A", vec!["y"]), ("B", vec![])]
        );

        // Things the root depends on, reached through C.
        let mut rows = vec![
            step_dep(true, "C", 1, None, &["c"]),
            step_dep(true, "D", 2, Some("C"), &["d"]),
        ];
        attach_paths(&mut rows, "root");
        assert_eq!(
            identities(&rows[1].path),
            [("root", vec![]), ("C", vec!["c"]), ("D", vec!["d"])]
        );

        // A link that loops back does not hang the walk.
        let mut rows = vec![
            step_dep(false, "E", 2, Some("F"), &[]),
            step_dep(false, "F", 2, Some("E"), &[]),
        ];
        attach_paths(&mut rows, "root");
        assert!(!rows[0].path.is_empty() && !rows[1].path.is_empty());

        // An indirect link without its middle step keeps what it has.
        let mut rows = vec![step_dep(false, "G", 3, Some("missing"), &[])];
        attach_paths(&mut rows, "root");
        assert_eq!(identities(&rows[0].path).len(), 2);

        // Without a root name there is nothing to attach.
        let mut rows = vec![step_dep(false, "H", 1, None, &[])];
        attach_paths(&mut rows, "");
        assert!(rows[0].path.is_empty());
    }
}
