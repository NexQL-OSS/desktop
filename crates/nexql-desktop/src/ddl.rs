//! SQL for the guided create/alter dialogs. Pure and GPUI-free: each builder
//! takes plain values from a dialog and returns SQL for the editor, or a
//! message saying which field is wrong.
//!
//! Names are quoted the way PostgreSQL's `quote_ident` does. Free-text
//! fragments (data types, default expressions, view queries, index
//! predicates) are parsed with `pg_query` on their own, so they can never add
//! a statement or swallow the rest of the line, and every finished script is
//! parsed again before it is returned. Nothing here runs SQL: the dialogs
//! hand it to the editor, where the normal access mode, policy and audit
//! checks apply.

use pg_query::NodeEnum;
use pg_query::protobuf::{KeywordKind, SelectStmt, SetOperation, Token};

/// PostgreSQL truncates longer names (NAMEDATALEN - 1).
const MAX_IDENT_BYTES: usize = 63;

/// Quotes `name` only when PostgreSQL needs it: anything other than a
/// lower-case identifier, and keywords that are not unreserved.
pub fn ident(name: &str) -> String {
    let simple = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '$');
    if simple && !is_restricted_keyword(name) {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

fn is_restricted_keyword(word: &str) -> bool {
    let Ok(scan) = pg_query::scan(word) else {
        return true;
    };
    match scan.tokens.as_slice() {
        [only] => !matches!(
            KeywordKind::try_from(only.keyword_kind),
            Ok(KeywordKind::NoKeyword | KeywordKind::UnreservedKeyword)
        ),
        _ => true,
    }
}

/// A name typed already in double quotes, as people do out of habit, is
/// read as that quoted identifier: `"Order Lines"` is `Order Lines`.
fn unquoted(text: &str) -> Option<String> {
    let inner = text.strip_prefix('"')?.strip_suffix('"')?;
    let single = inner.replace("\"\"", "");
    (!single.contains('"')).then(|| inner.replace("\"\"", "\""))
}

/// Checks a name typed into `field` and returns it quoted.
fn name(field: &str, raw: &str) -> Result<String, String> {
    let unquoted = unquoted(raw.trim());
    let trimmed = unquoted.as_deref().unwrap_or(raw.trim());
    if trimmed.is_empty() {
        return Err(format!("{field} is empty."));
    }
    if trimmed.contains('\0') {
        return Err(format!("{field} contains a NUL character."));
    }
    if trimmed.len() > MAX_IDENT_BYTES {
        return Err(format!(
            "{field} is longer than {MAX_IDENT_BYTES} bytes; PostgreSQL would truncate it."
        ));
    }
    Ok(ident(trimmed))
}

/// `schema.name`, or just `name` when the schema is blank.
fn qualified(field: &str, schema: &str, object: &str) -> Result<String, String> {
    let object = name(field, object)?;
    if schema.trim().is_empty() {
        Ok(object)
    } else {
        Ok(format!("{}.{object}", name("Schema", schema)?))
    }
}

/// A role name, allowing the special role keywords.
fn role(field: &str, raw: &str) -> Result<String, String> {
    let upper = raw.trim().to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CURRENT_USER" | "CURRENT_ROLE" | "SESSION_USER"
    ) {
        return Ok(upper);
    }
    name(field, raw)
}

/// Rejects text that holds a comment or a statement separator, which could
/// hide the rest of the generated line or start a new statement.
fn single_fragment(field: &str, text: &str) -> Result<(), String> {
    let scan = pg_query::scan(text).map_err(|e| format!("{field}: {e}"))?;
    for token in &scan.tokens {
        match Token::try_from(token.token) {
            Ok(Token::SqlComment | Token::CComment) => {
                return Err(format!("{field} cannot contain a comment."));
            }
            Ok(Token::Ascii59) => return Err(format!("{field} cannot contain ';'.")),
            _ => {}
        }
    }
    Ok(())
}

fn the_select(sql: &str) -> Option<SelectStmt> {
    let parsed = pg_query::parse(sql).ok()?;
    let [raw] = parsed.protobuf.stmts.as_slice() else {
        return None;
    };
    match raw.stmt.as_ref()?.node.as_ref()? {
        NodeEnum::SelectStmt(select) => Some((**select).clone()),
        _ => None,
    }
}

/// `SELECT <one target>` with no other clause.
fn bare_target(select: &SelectStmt) -> Option<&NodeEnum> {
    let bare = select.distinct_clause.is_empty()
        && select.into_clause.is_none()
        && select.from_clause.is_empty()
        && select.where_clause.is_none()
        && select.group_clause.is_empty()
        && select.having_clause.is_none()
        && select.window_clause.is_empty()
        && select.values_lists.is_empty()
        && select.sort_clause.is_empty()
        && select.limit_offset.is_none()
        && select.limit_count.is_none()
        && select.locking_clause.is_empty()
        && select.with_clause.is_none()
        && select.op == SetOperation::SetopNone as i32;
    let [target] = select.target_list.as_slice() else {
        return None;
    };
    if !bare {
        return None;
    }
    match target.node.as_ref()? {
        NodeEnum::ResTarget(res) => res.val.as_ref()?.node.as_ref(),
        _ => None,
    }
}

/// Checks a data type such as `numeric(10,2)` or `text[]`.
fn data_type(field: &str, raw: &str) -> Result<String, String> {
    let ty = raw.trim();
    if ty.is_empty() {
        return Err(format!("{field} is empty."));
    }
    single_fragment(field, ty)?;
    let ok = the_select(&format!("SELECT NULL::{ty}"))
        .as_ref()
        .and_then(bare_target)
        .is_some_and(|node| matches!(node, NodeEnum::TypeCast(_)));
    if ok {
        Ok(ty.to_string())
    } else {
        Err(format!("{field} \"{ty}\" is not a data type."))
    }
}

/// Checks one scalar expression such as `now()` or `'draft'`.
fn expression(field: &str, raw: &str) -> Result<String, String> {
    let expr = raw.trim();
    if expr.is_empty() {
        return Err(format!("{field} is empty."));
    }
    single_fragment(field, expr)?;
    let ok = the_select(&format!("SELECT ({expr})"))
        .as_ref()
        .and_then(bare_target)
        .is_some();
    if ok {
        Ok(expr.to_string())
    } else {
        Err(format!("{field} \"{expr}\" is not a single expression."))
    }
}

/// Blank text means "not set".
fn optional(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Parses the finished script and checks it holds exactly the statements the
/// builder meant to write.
fn verified(sql: String, expected: &[&str]) -> Result<String, String> {
    let parsed =
        pg_query::parse(&sql).map_err(|e| format!("The generated SQL does not parse: {e}"))?;
    let kinds: Vec<&str> = parsed
        .protobuf
        .stmts
        .iter()
        .map(|raw| {
            raw.stmt
                .as_ref()
                .and_then(|n| n.node.as_ref())
                .map_or("none", statement_kind)
        })
        .collect();
    if kinds == expected {
        Ok(sql)
    } else {
        Err(format!(
            "The generated SQL has unexpected statements ({}).",
            kinds.join(", ")
        ))
    }
}

fn statement_kind(node: &NodeEnum) -> &'static str {
    match node {
        NodeEnum::CreateStmt(_) => "CREATE TABLE",
        NodeEnum::AlterTableStmt(_) => "ALTER TABLE",
        NodeEnum::RenameStmt(_) => "RENAME",
        NodeEnum::IndexStmt(_) => "CREATE INDEX",
        NodeEnum::CreateSchemaStmt(_) => "CREATE SCHEMA",
        NodeEnum::AlterOwnerStmt(_) => "ALTER OWNER",
        NodeEnum::ViewStmt(_) => "CREATE VIEW",
        NodeEnum::CreateTableAsStmt(_) => "CREATE TABLE AS",
        _ => "other",
    }
}

// ---------------------------------------------------------------- tables

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColumnSpec {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    /// Blank for no default.
    pub default: String,
    pub primary_key: bool,
    /// `GENERATED ALWAYS AS IDENTITY`; excludes a default.
    pub identity: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FkAction {
    #[default]
    NoAction,
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

impl FkAction {
    pub const ALL: [FkAction; 5] = [
        Self::NoAction,
        Self::Restrict,
        Self::Cascade,
        Self::SetNull,
        Self::SetDefault,
    ];

    pub fn sql(self) -> &'static str {
        match self {
            Self::NoAction => "NO ACTION",
            Self::Restrict => "RESTRICT",
            Self::Cascade => "CASCADE",
            Self::SetNull => "SET NULL",
            Self::SetDefault => "SET DEFAULT",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForeignKeySpec {
    /// Blank lets PostgreSQL name the constraint.
    pub name: String,
    pub columns: Vec<String>,
    pub ref_schema: String,
    pub ref_table: String,
    /// Empty references the primary key of `ref_table`.
    pub ref_columns: Vec<String>,
    pub on_delete: FkAction,
    pub on_update: FkAction,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateTable {
    pub schema: String,
    pub name: String,
    pub if_not_exists: bool,
    pub columns: Vec<ColumnSpec>,
    pub foreign_keys: Vec<ForeignKeySpec>,
}

/// `name type [NOT NULL] [DEFAULT expr]`, with the column's position in
/// error messages.
fn column_definition(n: usize, column: &ColumnSpec) -> Result<String, String> {
    let mut out = format!(
        "{} {}",
        name(&format!("Column {n} name"), &column.name)?,
        data_type(&format!("Column {n} type"), &column.data_type)?
    );
    if column.identity {
        if optional(&column.default).is_some() {
            return Err(format!(
                "Column {n} cannot have both a default and an identity."
            ));
        }
        out.push_str(" GENERATED ALWAYS AS IDENTITY");
    }
    if let Some(default) = optional(&column.default) {
        out.push_str(" DEFAULT ");
        out.push_str(&expression(&format!("Column {n} default"), default)?);
    }
    if !column.nullable {
        out.push_str(" NOT NULL");
    }
    Ok(out)
}

fn name_list(field: &str, names: &[String]) -> Result<String, String> {
    let quoted = names
        .iter()
        .filter(|n| !n.trim().is_empty())
        .map(|n| name(field, n))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(quoted.join(", "))
}

fn foreign_key(n: usize, fk: &ForeignKeySpec) -> Result<String, String> {
    let field = format!("Foreign key {n}");
    let columns = name_list(&format!("{field} column"), &fk.columns)?;
    if columns.is_empty() {
        return Err(format!("{field} has no columns."));
    }
    let ref_columns = name_list(&format!("{field} referenced column"), &fk.ref_columns)?;
    let local = columns.split(", ").count();
    if !ref_columns.is_empty() && ref_columns.split(", ").count() != local {
        return Err(format!(
            "{field} lists {local} column(s) but references {}.",
            ref_columns.split(", ").count()
        ));
    }
    let mut out = String::new();
    if let Some(constraint) = optional(&fk.name) {
        out.push_str(&format!(
            "CONSTRAINT {} ",
            name(&format!("{field} name"), constraint)?
        ));
    }
    out.push_str(&format!(
        "FOREIGN KEY ({columns}) REFERENCES {}",
        qualified(
            &format!("{field} referenced table"),
            &fk.ref_schema,
            &fk.ref_table
        )?
    ));
    if !ref_columns.is_empty() {
        out.push_str(&format!(" ({ref_columns})"));
    }
    if fk.on_update != FkAction::NoAction {
        out.push_str(&format!(" ON UPDATE {}", fk.on_update.sql()));
    }
    if fk.on_delete != FkAction::NoAction {
        out.push_str(&format!(" ON DELETE {}", fk.on_delete.sql()));
    }
    Ok(out)
}

pub fn create_table(spec: &CreateTable) -> Result<String, String> {
    let table = qualified("Table name", &spec.schema, &spec.name)?;
    let columns: Vec<&ColumnSpec> = spec
        .columns
        .iter()
        // Rows without a name are unfinished dialog rows.
        .filter(|c| !c.name.trim().is_empty())
        .collect();
    if columns.is_empty() {
        return Err("Add at least one column.".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for (i, column) in columns.iter().enumerate() {
        if !seen.insert(name(&format!("Column {} name", i + 1), &column.name)?) {
            return Err(format!(
                "Column \"{}\" is listed twice.",
                column.name.trim()
            ));
        }
    }

    let primary: Vec<&&ColumnSpec> = columns.iter().filter(|c| c.primary_key).collect();
    let mut lines = Vec::new();
    for (i, column) in columns.iter().enumerate() {
        let mut line = column_definition(i + 1, column)?;
        if primary.len() == 1 && column.primary_key {
            line.push_str(" PRIMARY KEY");
        }
        lines.push(line);
    }
    if primary.len() > 1 {
        let keys = primary
            .iter()
            .map(|c| name("Primary key column", &c.name))
            .collect::<Result<Vec<_>, _>>()?;
        lines.push(format!("PRIMARY KEY ({})", keys.join(", ")));
    }
    for (i, fk) in spec.foreign_keys.iter().enumerate() {
        lines.push(foreign_key(i + 1, fk)?);
    }

    let sql = format!(
        "CREATE TABLE {}{table} (\n    {}\n);\n",
        if spec.if_not_exists {
            "IF NOT EXISTS "
        } else {
            ""
        },
        lines.join(",\n    ")
    );
    verified(sql, &["CREATE TABLE"])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlterAction {
    AddColumn(ColumnSpec),
    DropColumn {
        column: String,
        cascade: bool,
    },
    RenameColumn {
        column: String,
        to: String,
    },
    /// `using` is blank for a plain cast.
    ChangeType {
        column: String,
        data_type: String,
        using: String,
    },
    SetNotNull(String),
    DropNotNull(String),
    SetDefault {
        column: String,
        expr: String,
    },
    DropDefault(String),
    AddForeignKey(ForeignKeySpec),
    RenameTable(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlterTable {
    pub schema: String,
    pub name: String,
    pub actions: Vec<AlterAction>,
}

/// One `ALTER TABLE` sub-command, or `None` for a rename, which PostgreSQL
/// only accepts as a statement of its own.
fn alter_clause(n: usize, action: &AlterAction) -> Result<Option<String>, String> {
    let col = |raw: &str| name(&format!("Change {n} column"), raw);
    Ok(Some(match action {
        AlterAction::AddColumn(column) => {
            let mut def = column_definition(n, column)?;
            if column.primary_key {
                def.push_str(" PRIMARY KEY");
            }
            format!("ADD COLUMN {def}")
        }
        AlterAction::DropColumn { column, cascade } => format!(
            "DROP COLUMN {}{}",
            col(column)?,
            if *cascade { " CASCADE" } else { "" }
        ),
        AlterAction::ChangeType {
            column,
            data_type: ty,
            using,
        } => {
            let mut out = format!(
                "ALTER COLUMN {} TYPE {}",
                col(column)?,
                data_type(&format!("Change {n} type"), ty)?
            );
            if let Some(using) = optional(using) {
                out.push_str(" USING ");
                out.push_str(&expression(&format!("Change {n} USING"), using)?);
            }
            out
        }
        AlterAction::SetNotNull(column) => format!("ALTER COLUMN {} SET NOT NULL", col(column)?),
        AlterAction::DropNotNull(column) => format!("ALTER COLUMN {} DROP NOT NULL", col(column)?),
        AlterAction::SetDefault { column, expr } => format!(
            "ALTER COLUMN {} SET DEFAULT {}",
            col(column)?,
            expression(&format!("Change {n} default"), expr)?
        ),
        AlterAction::DropDefault(column) => format!("ALTER COLUMN {} DROP DEFAULT", col(column)?),
        AlterAction::AddForeignKey(fk) => format!("ADD {}", foreign_key(n, fk)?),
        AlterAction::RenameColumn { .. } | AlterAction::RenameTable(_) => return Ok(None),
    }))
}

/// Writes the changes in order. Consecutive changes share one `ALTER TABLE`;
/// renames get their own statement, and later statements use the new table
/// name.
pub fn alter_table(spec: &AlterTable) -> Result<String, String> {
    if spec.actions.is_empty() {
        return Err("Add at least one change.".into());
    }
    let schema = optional(&spec.schema)
        .map(|s| name("Schema", s))
        .transpose()?;
    let mut table = name("Table name", &spec.name)?;
    let target = |table: &str| match &schema {
        Some(schema) => format!("{schema}.{table}"),
        None => table.to_string(),
    };

    let mut statements: Vec<String> = Vec::new();
    let mut kinds: Vec<&str> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let flush = |pending: &mut Vec<String>,
                 statements: &mut Vec<String>,
                 kinds: &mut Vec<&str>,
                 table: &str| {
        if !pending.is_empty() {
            statements.push(format!(
                "ALTER TABLE {}\n    {};\n",
                target(table),
                pending.join(",\n    ")
            ));
            kinds.push("ALTER TABLE");
            pending.clear();
        }
    };
    for (i, action) in spec.actions.iter().enumerate() {
        let n = i + 1;
        if let Some(clause) = alter_clause(n, action)? {
            pending.push(clause);
            continue;
        }
        flush(&mut pending, &mut statements, &mut kinds, &table);
        match action {
            AlterAction::RenameColumn { column, to } => {
                statements.push(format!(
                    "ALTER TABLE {} RENAME COLUMN {} TO {};\n",
                    target(&table),
                    name(&format!("Change {n} column"), column)?,
                    name(&format!("Change {n} new name"), to)?
                ));
            }
            AlterAction::RenameTable(to) => {
                let to = name(&format!("Change {n} new table name"), to)?;
                statements.push(format!("ALTER TABLE {} RENAME TO {to};\n", target(&table)));
                table = to;
            }
            _ => unreachable!("only renames have no clause"),
        }
        kinds.push("RENAME");
    }
    flush(&mut pending, &mut statements, &mut kinds, &table);
    verified(statements.concat(), &kinds)
}

// --------------------------------------------------------------- indexes

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IndexMethod {
    #[default]
    Btree,
    Hash,
    Gist,
    SpGist,
    Gin,
    Brin,
}

impl IndexMethod {
    pub const ALL: [IndexMethod; 6] = [
        Self::Btree,
        Self::Hash,
        Self::Gist,
        Self::SpGist,
        Self::Gin,
        Self::Brin,
    ];

    pub fn sql(self) -> &'static str {
        match self {
            Self::Btree => "btree",
            Self::Hash => "hash",
            Self::Gist => "gist",
            Self::SpGist => "spgist",
            Self::Gin => "gin",
            Self::Brin => "brin",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexColumn {
    pub name: String,
    pub descending: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateIndex {
    /// Blank lets PostgreSQL name the index.
    pub name: String,
    pub schema: String,
    pub table: String,
    pub columns: Vec<IndexColumn>,
    pub unique: bool,
    pub method: IndexMethod,
    pub concurrently: bool,
    pub if_not_exists: bool,
    /// Blank for a full index.
    pub predicate: String,
}

pub fn create_index(spec: &CreateIndex) -> Result<String, String> {
    let table = qualified("Table", &spec.schema, &spec.table)?;
    let columns: Vec<&IndexColumn> = spec
        .columns
        .iter()
        .filter(|c| !c.name.trim().is_empty())
        .collect();
    if columns.is_empty() {
        return Err("Choose at least one column.".into());
    }
    if spec.unique && spec.method != IndexMethod::Btree {
        return Err("Only B-tree indexes can be unique.".into());
    }
    if spec.method != IndexMethod::Btree && columns.iter().any(|c| c.descending) {
        return Err(format!(
            "{} indexes have no sort order; clear DESC.",
            spec.method.sql()
        ));
    }
    let index_name = optional(&spec.name)
        .map(|n| name("Index name", n))
        .transpose()?;
    if spec.if_not_exists && index_name.is_none() {
        return Err("IF NOT EXISTS needs an index name.".into());
    }
    let keys = columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            Ok(format!(
                "{}{}",
                name(&format!("Index column {}", i + 1), &c.name)?,
                if c.descending { " DESC" } else { "" }
            ))
        })
        .collect::<Result<Vec<String>, String>>()?;

    let mut sql = String::from("CREATE ");
    if spec.unique {
        sql.push_str("UNIQUE ");
    }
    sql.push_str("INDEX ");
    if spec.concurrently {
        sql.push_str("CONCURRENTLY ");
    }
    if spec.if_not_exists {
        sql.push_str("IF NOT EXISTS ");
    }
    if let Some(index_name) = index_name {
        sql.push_str(&index_name);
        sql.push(' ');
    }
    sql.push_str(&format!("ON {table}"));
    if spec.method != IndexMethod::Btree {
        sql.push_str(&format!(" USING {}", spec.method.sql()));
    }
    sql.push_str(&format!(" ({})", keys.join(", ")));
    if let Some(predicate) = optional(&spec.predicate) {
        sql.push_str(&format!(
            "\n    WHERE {}",
            expression("Index condition", predicate)?
        ));
    }
    sql.push_str(";\n");
    verified(sql, &["CREATE INDEX"])
}

// ------------------------------------------------------- schemas & views

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateSchema {
    pub name: String,
    pub if_not_exists: bool,
    /// Blank for the current user.
    pub owner: String,
}

pub fn create_schema(spec: &CreateSchema) -> Result<String, String> {
    let mut sql = String::from("CREATE SCHEMA ");
    if spec.if_not_exists {
        sql.push_str("IF NOT EXISTS ");
    }
    sql.push_str(&name("Schema name", &spec.name)?);
    if let Some(owner) = optional(&spec.owner) {
        sql.push_str(&format!(" AUTHORIZATION {}", role("Owner", owner)?));
    }
    sql.push_str(";\n");
    verified(sql, &["CREATE SCHEMA"])
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlterSchema {
    pub name: String,
    /// Blank keeps the name.
    pub rename_to: String,
    /// Blank keeps the owner.
    pub owner: String,
}

/// Changes the owner first, then the name, so both statements address a
/// schema that exists.
pub fn alter_schema(spec: &AlterSchema) -> Result<String, String> {
    let schema = name("Schema name", &spec.name)?;
    let mut sql = String::new();
    let mut kinds = Vec::new();
    if let Some(owner) = optional(&spec.owner) {
        sql.push_str(&format!(
            "ALTER SCHEMA {schema} OWNER TO {};\n",
            role("New owner", owner)?
        ));
        kinds.push("ALTER OWNER");
    }
    if let Some(to) = optional(&spec.rename_to) {
        sql.push_str(&format!(
            "ALTER SCHEMA {schema} RENAME TO {};\n",
            name("New name", to)?
        ));
        kinds.push("RENAME");
    }
    if kinds.is_empty() {
        return Err("Enter a new name or a new owner.".into());
    }
    verified(sql, &kinds)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateView {
    pub schema: String,
    pub name: String,
    pub or_replace: bool,
    pub materialized: bool,
    pub query: String,
}

pub fn create_view(spec: &CreateView) -> Result<String, String> {
    if spec.or_replace && spec.materialized {
        return Err("Materialized views cannot use OR REPLACE.".into());
    }
    let view = qualified("View name", &spec.schema, &spec.name)?;
    let query = spec.query.trim().trim_end_matches(';').trim_end();
    if query.is_empty() {
        return Err("Enter the view's query.".into());
    }
    let scan = pg_query::scan(query).map_err(|e| format!("Query: {e}"))?;
    if scan
        .tokens
        .iter()
        .any(|t| Token::try_from(t.token) == Ok(Token::Ascii59))
    {
        return Err("The query must be a single statement.".into());
    }
    if the_select(query).is_none() {
        return Err("The query must be one SELECT (or VALUES) statement.".into());
    }
    // A trailing line comment would swallow the semicolon.
    let ends_in_comment = scan
        .tokens
        .last()
        .is_some_and(|t| Token::try_from(t.token) == Ok(Token::SqlComment));
    let head = match (spec.materialized, spec.or_replace) {
        (true, _) => "CREATE MATERIALIZED VIEW",
        (false, true) => "CREATE OR REPLACE VIEW",
        (false, false) => "CREATE VIEW",
    };
    let sql = format!(
        "{head} {view} AS\n{query}{};\n",
        if ends_in_comment { "\n" } else { "" }
    );
    verified(
        sql,
        &[if spec.materialized {
            "CREATE TABLE AS"
        } else {
            "CREATE VIEW"
        }],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, ty: &str) -> ColumnSpec {
        ColumnSpec {
            name: name.into(),
            data_type: ty.into(),
            nullable: true,
            ..Default::default()
        }
    }

    fn statements(sql: &str) -> usize {
        pg_query::parse(sql)
            .expect("generated SQL parses")
            .protobuf
            .stmts
            .len()
    }

    #[test]
    fn identifiers_are_quoted_only_when_needed() {
        assert_eq!(ident("orders"), "orders");
        assert_eq!(ident("_tmp$1"), "_tmp$1");
        assert_eq!(ident("Orders"), "\"Orders\"");
        assert_eq!(ident("order"), "\"order\"");
        assert_eq!(ident("user"), "\"user\"");
        assert_eq!(ident("select"), "\"select\"");
        // Unreserved keywords need no quotes, like quote_ident().
        assert_eq!(ident("name"), "name");
        assert_eq!(ident("comment"), "comment");
        assert_eq!(ident("1st"), "\"1st\"");
        assert_eq!(ident("my table"), "\"my table\"");
        assert_eq!(ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(ident("x;drop"), "\"x;drop\"");
        assert_eq!(ident("a.b"), "\"a.b\"");
        assert_eq!(ident("ü"), "\"ü\"");
        assert_eq!(ident("$x"), "\"$x\"");
    }

    #[test]
    fn names_are_checked() {
        assert!(name("Table name", "  ").is_err());
        assert!(name("Table name", "a\0b").is_err());
        assert!(name("Table name", &"x".repeat(64)).is_err());
        assert_eq!(name("Table name", &"x".repeat(63)).unwrap(), "x".repeat(63));
        assert_eq!(name("Table name", " spaced ").unwrap(), "spaced");
        // Already-quoted input is read as a quoted identifier.
        assert_eq!(
            name("Table name", "\"Order Lines\"").unwrap(),
            "\"Order Lines\""
        );
        assert_eq!(name("Table name", "\"orders\"").unwrap(), "orders");
        assert_eq!(name("Table name", "\"a\"\"b\"").unwrap(), "\"a\"\"b\"");
        // Anything else with quotes is a literal name.
        assert_eq!(
            name("Table name", "\"a\"b\"").unwrap(),
            "\"\"\"a\"\"b\"\"\""
        );
        assert_eq!(name("Table name", "\"").unwrap(), "\"\"\"\"");
        assert!(name("Table name", "\"\"").is_err());
    }

    #[test]
    fn create_table_with_columns_keys_and_defaults() {
        let sql = create_table(&CreateTable {
            schema: "public".into(),
            name: "orders".into(),
            if_not_exists: false,
            columns: vec![ColumnSpec {
                name: "id".into(),
                data_type: "bigint GENERATED ALWAYS AS IDENTITY".into(),
                nullable: false,
                default: String::new(),
                primary_key: true,
                identity: false,
            }],
            foreign_keys: vec![],
        });
        // An identity column is not a plain data type.
        assert!(sql.unwrap_err().contains("Column 1 type"));

        let sql = create_table(&CreateTable {
            schema: "public".into(),
            name: "orders".into(),
            if_not_exists: true,
            columns: vec![
                ColumnSpec {
                    name: "id".into(),
                    data_type: "bigint".into(),
                    nullable: false,
                    default: String::new(),
                    primary_key: true,
                    identity: true,
                },
                ColumnSpec {
                    name: "status".into(),
                    data_type: "text".into(),
                    nullable: false,
                    default: "'new'".into(),
                    primary_key: false,
                    identity: false,
                },
                col("Amount", "numeric(10,2)"),
                ColumnSpec {
                    default: "now()".into(),
                    ..col("created_at", "timestamptz")
                },
                col("tags", "text[]"),
            ],
            foreign_keys: vec![],
        })
        .unwrap();
        assert_eq!(
            sql,
            "CREATE TABLE IF NOT EXISTS public.orders (\n    \
             id bigint GENERATED ALWAYS AS IDENTITY NOT NULL PRIMARY KEY,\n    \
             status text DEFAULT 'new' NOT NULL,\n    \
             \"Amount\" numeric(10,2),\n    \
             created_at timestamptz DEFAULT now(),\n    \
             tags text[]\n);\n"
        );
        assert_eq!(statements(&sql), 1);
    }

    #[test]
    fn composite_primary_keys_and_foreign_keys() {
        let sql = create_table(&CreateTable {
            schema: "Sales Data".into(),
            name: "order".into(),
            if_not_exists: false,
            columns: vec![
                ColumnSpec {
                    primary_key: true,
                    nullable: false,
                    ..col("order_id", "int")
                },
                ColumnSpec {
                    primary_key: true,
                    nullable: false,
                    ..col("line", "int")
                },
                col("customer_id", "int"),
                // Unnamed rows from the dialog are skipped.
                col("", ""),
                col(" ", "text"),
            ],
            foreign_keys: vec![
                ForeignKeySpec {
                    name: "order_customer_fk".into(),
                    columns: vec!["customer_id".into()],
                    ref_schema: "public".into(),
                    ref_table: "Customers".into(),
                    ref_columns: vec!["id".into()],
                    on_delete: FkAction::Cascade,
                    on_update: FkAction::NoAction,
                },
                ForeignKeySpec {
                    columns: vec!["order_id".into()],
                    ref_table: "orders".into(),
                    on_delete: FkAction::SetNull,
                    on_update: FkAction::Restrict,
                    ..Default::default()
                },
            ],
        })
        .unwrap();
        assert_eq!(
            sql,
            "CREATE TABLE \"Sales Data\".\"order\" (\n    \
             order_id int NOT NULL,\n    \
             line int NOT NULL,\n    \
             customer_id int,\n    \
             PRIMARY KEY (order_id, line),\n    \
             CONSTRAINT order_customer_fk FOREIGN KEY (customer_id) REFERENCES public.\"Customers\" (id) ON DELETE CASCADE,\n    \
             FOREIGN KEY (order_id) REFERENCES orders ON UPDATE RESTRICT ON DELETE SET NULL\n);\n"
        );
        assert_eq!(statements(&sql), 1);
    }

    #[test]
    fn create_table_rejects_bad_input() {
        let table = |columns: Vec<ColumnSpec>| CreateTable {
            name: "t".into(),
            columns,
            ..Default::default()
        };
        assert!(create_table(&table(vec![])).is_err());
        assert!(create_table(&table(vec![col("a", "int"), col("a", "text")])).is_err());
        assert!(create_table(&table(vec![col("a", "")])).is_err());
        assert!(create_table(&table(vec![col("", "int")])).is_err());
        let both = ColumnSpec {
            identity: true,
            default: "1".into(),
            ..col("a", "int")
        };
        assert!(create_table(&table(vec![both])).is_err());
        assert!(create_table(&table(vec![col("a", "nosuch type here")])).is_err());
        // Injection through the type, default or comment tricks.
        for ty in [
            "int); DROP TABLE users; --",
            "int, evil int",
            "int -- trailing",
            "int /* c */",
            "int PRIMARY KEY",
            "int REFERENCES users",
        ] {
            assert!(
                create_table(&table(vec![col("a", ty)])).is_err(),
                "type {ty:?} must be refused"
            );
        }
        for default in [
            "1); DROP TABLE users; --",
            "1, b int",
            "1 -- x",
            "1) FROM pg_class WHERE (true",
            "(SELECT 1); SELECT 2",
        ] {
            let column = ColumnSpec {
                default: default.into(),
                ..col("a", "int")
            };
            assert!(
                create_table(&table(vec![column])).is_err(),
                "default {default:?} must be refused"
            );
        }
        // Names are quoted, never interpreted.
        let sql = create_table(&table(vec![col("a\"); DROP TABLE x; --", "int")])).unwrap();
        assert_eq!(statements(&sql), 1);
        assert!(sql.contains("\"a\"\"); DROP TABLE x; --\" int"));
    }

    #[test]
    fn foreign_keys_need_matching_columns() {
        let spec = CreateTable {
            name: "t".into(),
            columns: vec![col("a", "int"), col("b", "int")],
            foreign_keys: vec![ForeignKeySpec {
                columns: vec!["a".into(), "b".into()],
                ref_table: "p".into(),
                ref_columns: vec!["x".into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(create_table(&spec).unwrap_err().contains("references 1"));
        let mut empty = spec.clone();
        empty.foreign_keys[0].columns.clear();
        assert!(create_table(&empty).unwrap_err().contains("no columns"));
        let mut no_table = spec;
        no_table.foreign_keys[0].ref_columns = vec!["x".into(), "y".into()];
        no_table.foreign_keys[0].ref_table = " ".into();
        assert!(create_table(&no_table).is_err());
    }

    #[test]
    fn alter_table_groups_changes_and_splits_renames() {
        let sql = alter_table(&AlterTable {
            schema: "public".into(),
            name: "Orders".into(),
            actions: vec![
                AlterAction::AddColumn(ColumnSpec {
                    nullable: false,
                    default: "0".into(),
                    ..col("qty", "integer")
                }),
                AlterAction::DropColumn {
                    column: "legacy".into(),
                    cascade: true,
                },
                AlterAction::ChangeType {
                    column: "amount".into(),
                    data_type: "numeric(12,2)".into(),
                    using: "amount::numeric".into(),
                },
                AlterAction::SetNotNull("status".into()),
                AlterAction::DropNotNull("note".into()),
                AlterAction::SetDefault {
                    column: "status".into(),
                    expr: "'new'".into(),
                },
                AlterAction::DropDefault("note".into()),
                AlterAction::RenameColumn {
                    column: "note".into(),
                    to: "Note Text".into(),
                },
                AlterAction::RenameTable("order".into()),
                AlterAction::AddForeignKey(ForeignKeySpec {
                    columns: vec!["customer_id".into()],
                    ref_table: "customers".into(),
                    ..Default::default()
                }),
            ],
        })
        .unwrap();
        assert_eq!(
            sql,
            "ALTER TABLE public.\"Orders\"\n    \
             ADD COLUMN qty integer DEFAULT 0 NOT NULL,\n    \
             DROP COLUMN legacy CASCADE,\n    \
             ALTER COLUMN amount TYPE numeric(12,2) USING amount::numeric,\n    \
             ALTER COLUMN status SET NOT NULL,\n    \
             ALTER COLUMN note DROP NOT NULL,\n    \
             ALTER COLUMN status SET DEFAULT 'new',\n    \
             ALTER COLUMN note DROP DEFAULT;\n\
             ALTER TABLE public.\"Orders\" RENAME COLUMN note TO \"Note Text\";\n\
             ALTER TABLE public.\"Orders\" RENAME TO \"order\";\n\
             ALTER TABLE public.\"order\"\n    \
             ADD FOREIGN KEY (customer_id) REFERENCES customers;\n"
        );
        assert_eq!(statements(&sql), 4);
    }

    #[test]
    fn alter_table_rejects_bad_input() {
        let alter = |action: AlterAction| AlterTable {
            name: "t".into(),
            actions: vec![action],
            ..Default::default()
        };
        assert!(
            alter_table(&AlterTable {
                name: "t".into(),
                ..Default::default()
            })
            .is_err()
        );
        assert!(alter_table(&alter(AlterAction::SetNotNull(String::new()))).is_err());
        assert!(
            alter_table(&alter(AlterAction::SetDefault {
                column: "a".into(),
                expr: "1; DROP TABLE t".into(),
            }))
            .is_err()
        );
        assert!(
            alter_table(&alter(AlterAction::ChangeType {
                column: "a".into(),
                data_type: "int USING 1".into(),
                using: String::new(),
            }))
            .is_err()
        );
        assert!(
            alter_table(&alter(AlterAction::RenameColumn {
                column: "a".into(),
                to: String::new(),
            }))
            .is_err()
        );
        let sql = alter_table(&alter(AlterAction::DropColumn {
            column: "select".into(),
            cascade: false,
        }))
        .unwrap();
        assert_eq!(sql, "ALTER TABLE t\n    DROP COLUMN \"select\";\n");
    }

    #[test]
    fn create_index_variants() {
        let base = CreateIndex {
            schema: "public".into(),
            table: "orders".into(),
            columns: vec![
                IndexColumn {
                    name: "customer_id".into(),
                    descending: false,
                },
                IndexColumn {
                    name: "Created At".into(),
                    descending: true,
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            create_index(&base).unwrap(),
            "CREATE INDEX ON public.orders (customer_id, \"Created At\" DESC);\n"
        );
        let full = CreateIndex {
            name: "orders_open_idx".into(),
            unique: true,
            concurrently: true,
            if_not_exists: true,
            predicate: "status <> 'closed'".into(),
            ..base.clone()
        };
        let sql = create_index(&full).unwrap();
        assert_eq!(
            sql,
            "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS orders_open_idx ON public.orders (customer_id, \"Created At\" DESC)\n    WHERE status <> 'closed';\n"
        );
        assert_eq!(statements(&sql), 1);

        let gin = CreateIndex {
            method: IndexMethod::Gin,
            columns: vec![IndexColumn {
                name: "tags".into(),
                descending: false,
            }],
            ..base.clone()
        };
        assert_eq!(
            create_index(&gin).unwrap(),
            "CREATE INDEX ON public.orders USING gin (tags);\n"
        );
        for method in IndexMethod::ALL {
            let spec = CreateIndex {
                method,
                columns: gin.columns.clone(),
                ..base.clone()
            };
            assert_eq!(statements(&create_index(&spec).unwrap()), 1);
        }
    }

    #[test]
    fn create_index_rejects_bad_input() {
        let base = CreateIndex {
            table: "t".into(),
            columns: vec![IndexColumn {
                name: "a".into(),
                descending: false,
            }],
            ..Default::default()
        };
        assert!(
            create_index(&CreateIndex {
                columns: vec![],
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            create_index(&CreateIndex {
                unique: true,
                method: IndexMethod::Hash,
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            create_index(&CreateIndex {
                method: IndexMethod::Gin,
                columns: vec![IndexColumn {
                    name: "a".into(),
                    descending: true,
                }],
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            create_index(&CreateIndex {
                if_not_exists: true,
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            create_index(&CreateIndex {
                predicate: "true; DROP TABLE t".into(),
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            create_index(&CreateIndex {
                predicate: "a > 1 -- x".into(),
                ..base
            })
            .is_err()
        );
    }

    #[test]
    fn schemas() {
        assert_eq!(
            create_schema(&CreateSchema {
                name: "Reporting".into(),
                if_not_exists: true,
                owner: "analyst".into(),
            })
            .unwrap(),
            "CREATE SCHEMA IF NOT EXISTS \"Reporting\" AUTHORIZATION analyst;\n"
        );
        assert_eq!(
            create_schema(&CreateSchema {
                name: "app".into(),
                owner: "current_user".into(),
                ..Default::default()
            })
            .unwrap(),
            "CREATE SCHEMA app AUTHORIZATION CURRENT_USER;\n"
        );
        assert!(create_schema(&CreateSchema::default()).is_err());

        let sql = alter_schema(&AlterSchema {
            name: "app".into(),
            rename_to: "App v2".into(),
            owner: "Admin".into(),
        })
        .unwrap();
        assert_eq!(
            sql,
            "ALTER SCHEMA app OWNER TO \"Admin\";\nALTER SCHEMA app RENAME TO \"App v2\";\n"
        );
        assert_eq!(statements(&sql), 2);
        assert!(
            alter_schema(&AlterSchema {
                name: "app".into(),
                ..Default::default()
            })
            .is_err()
        );
    }

    #[test]
    fn views() {
        let spec = CreateView {
            schema: "public".into(),
            name: "open_orders".into(),
            or_replace: true,
            materialized: false,
            query: "SELECT id, status\nFROM orders\nWHERE status = 'open';\n".into(),
        };
        assert_eq!(
            create_view(&spec).unwrap(),
            "CREATE OR REPLACE VIEW public.open_orders AS\nSELECT id, status\nFROM orders\nWHERE status = 'open';\n"
        );
        let commented = CreateView {
            query: "SELECT 1 -- one".into(),
            ..spec.clone()
        };
        let sql = create_view(&commented).unwrap();
        assert_eq!(statements(&sql), 1);
        assert!(sql.ends_with("-- one\n;\n"));
        let materialized = CreateView {
            materialized: true,
            or_replace: false,
            query: "VALUES (1)".into(),
            ..spec.clone()
        };
        assert_eq!(
            create_view(&materialized).unwrap(),
            "CREATE MATERIALIZED VIEW public.open_orders AS\nVALUES (1);\n"
        );
        for query in [
            "",
            "SELECT 1; DROP TABLE orders",
            "DELETE FROM orders",
            "SELECT 1; SELECT 2",
        ] {
            assert!(
                create_view(&CreateView {
                    query: query.into(),
                    ..spec.clone()
                })
                .is_err(),
                "query {query:?} must be refused"
            );
        }
        assert!(
            create_view(&CreateView {
                materialized: true,
                ..spec
            })
            .is_err()
        );
    }
}
