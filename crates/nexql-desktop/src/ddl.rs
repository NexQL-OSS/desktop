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

use nexql_desktop_engine::catalog::quote_literal;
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
pub(crate) fn name(field: &str, raw: &str) -> Result<String, String> {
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
pub(crate) fn qualified(field: &str, schema: &str, object: &str) -> Result<String, String> {
    let object = name(field, object)?;
    if schema.trim().is_empty() {
        Ok(object)
    } else {
        Ok(format!("{}.{object}", name("Schema", schema)?))
    }
}

/// A role name, allowing the special role keywords.
pub(crate) fn role(field: &str, raw: &str) -> Result<String, String> {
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
pub(crate) fn single_fragment(field: &str, text: &str) -> Result<(), String> {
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
    let parsed = pg_query::parse(sql, 0).ok()?;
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
pub(crate) fn data_type(field: &str, raw: &str) -> Result<String, String> {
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
pub(crate) fn expression(field: &str, raw: &str) -> Result<String, String> {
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
pub(crate) fn optional(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Parses the finished script and checks it holds exactly the statements the
/// builder meant to write.
pub(crate) fn verified(sql: String, expected: &[&str]) -> Result<String, String> {
    let parsed =
        pg_query::parse(&sql, 0).map_err(|e| format!("The generated SQL does not parse: {e}"))?;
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
        NodeEnum::CreateSeqStmt(_) => "CREATE SEQUENCE",
        NodeEnum::AlterSeqStmt(_) => "ALTER SEQUENCE",
        NodeEnum::CreateFunctionStmt(f) if f.is_procedure => "CREATE PROCEDURE",
        NodeEnum::CreateFunctionStmt(_) => "CREATE FUNCTION",
        NodeEnum::CreateEnumStmt(_)
        | NodeEnum::CompositeTypeStmt(_)
        | NodeEnum::CreateRangeStmt(_) => "CREATE TYPE",
        NodeEnum::CreateDomainStmt(_) => "CREATE DOMAIN",
        NodeEnum::AlterDomainStmt(_) => "ALTER DOMAIN",
        NodeEnum::RuleStmt(_) => "CREATE RULE",
        NodeEnum::CreateEventTrigStmt(_) => "CREATE EVENT TRIGGER",
        NodeEnum::CreateExtensionStmt(_) => "CREATE EXTENSION",
        NodeEnum::AlterExtensionStmt(_) => "ALTER EXTENSION",
        NodeEnum::AlterObjectSchemaStmt(_) => "SET SCHEMA",
        NodeEnum::DropStmt(_) => "DROP",
        NodeEnum::CreateForeignServerStmt(_) => "CREATE SERVER",
        NodeEnum::CreateUserMappingStmt(_) => "CREATE USER MAPPING",
        NodeEnum::CreateForeignTableStmt(_) => "CREATE FOREIGN TABLE",
        NodeEnum::CreateRoleStmt(_) => "CREATE ROLE",
        NodeEnum::CreateTrigStmt(_) => "CREATE TRIGGER",
        NodeEnum::GrantStmt(_) => "GRANT",
        NodeEnum::CreatePolicyStmt(_) => "CREATE POLICY",
        NodeEnum::CommentStmt(_) => "COMMENT",
        NodeEnum::CreatedbStmt(_) => "CREATE DATABASE",
        NodeEnum::AlterDatabaseStmt(_) => "ALTER DATABASE",
        NodeEnum::AlterSystemStmt(_) => "ALTER SYSTEM",
        NodeEnum::AlterDatabaseSetStmt(_) => "ALTER DATABASE SET",
        NodeEnum::AlterRoleSetStmt(_) => "ALTER ROLE SET",
        NodeEnum::VariableSetStmt(_) => "SET",
        NodeEnum::VariableShowStmt(_) => "SHOW",
        NodeEnum::SelectStmt(_) => "SELECT",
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

// ---------------------------------------------------------------- columns

/// What a column is, or is to become.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColumnState {
    pub data_type: String,
    pub not_null: bool,
    /// Blank for no default.
    pub default: String,
    /// Blank for no comment.
    pub comment: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlterColumn {
    pub schema: String,
    pub table: String,
    pub column: String,
    pub before: ColumnState,
    pub after: ColumnState,
    /// Blank or the same name: keep it.
    pub rename_to: String,
    /// How old values become the new type, e.g. `total::numeric`.
    pub using: String,
}

/// Only what differs between `before` and `after`: type, default and NULL
/// changes in one statement, then a rename, then the comment.
pub fn alter_column(spec: &AlterColumn) -> Result<String, String> {
    let column = name("Column", &spec.column)?;
    let mut actions = Vec::new();
    let (before, after) = (&spec.before, &spec.after);
    let same = |a: &str, b: &str| a.trim() == b.trim();
    if !same(&before.data_type, &after.data_type) {
        actions.push(AlterAction::ChangeType {
            column: spec.column.clone(),
            data_type: after.data_type.clone(),
            using: spec.using.clone(),
        });
    } else if optional(&spec.using).is_some() {
        return Err("USING only applies when the type changes.".into());
    }
    if !same(&before.default, &after.default) {
        actions.push(match optional(&after.default) {
            Some(expr) => AlterAction::SetDefault {
                column: spec.column.clone(),
                expr: expr.to_string(),
            },
            None => AlterAction::DropDefault(spec.column.clone()),
        });
    }
    if before.not_null != after.not_null {
        actions.push(if after.not_null {
            AlterAction::SetNotNull(spec.column.clone())
        } else {
            AlterAction::DropNotNull(spec.column.clone())
        });
    }
    let mut final_name = column.clone();
    if let Some(to) = optional(&spec.rename_to) {
        let to_quoted = name("New name", to)?;
        if to_quoted != column {
            actions.push(AlterAction::RenameColumn {
                column: spec.column.clone(),
                to: to.to_string(),
            });
            final_name = to_quoted;
        }
    }
    let mut sql = String::new();
    let mut kinds = Vec::new();
    if !actions.is_empty() {
        let altered = alter_table(&AlterTable {
            schema: spec.schema.clone(),
            name: spec.table.clone(),
            actions: actions.clone(),
        })?;
        if actions
            .iter()
            .any(|a| !matches!(a, AlterAction::RenameColumn { .. }))
        {
            kinds.push("ALTER TABLE");
        }
        if actions
            .iter()
            .any(|a| matches!(a, AlterAction::RenameColumn { .. }))
        {
            kinds.push("RENAME");
        }
        if after.not_null && !before.not_null {
            sql.push_str("-- SET NOT NULL fails while any row holds NULL in it.\n");
        }
        sql.push_str(&altered);
    }
    if !same(&before.comment, &after.comment) {
        let table = qualified("Table", &spec.schema, &spec.table)?;
        let value = match optional(&after.comment) {
            Some(text) => quote_literal(text),
            None => "NULL".into(),
        };
        sql.push_str(&format!(
            "COMMENT ON COLUMN {table}.{final_name} IS {value};\n"
        ));
        kinds.push("COMMENT");
    }
    if kinds.is_empty() {
        return Err("Nothing changed.".into());
    }
    verified(sql, &kinds)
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
    /// Materialized only: `WITH NO DATA`, populated by a later REFRESH.
    pub no_data: bool,
    /// Materialized only; blank for the default.
    pub tablespace: String,
    /// Materialized only.
    pub if_not_exists: bool,
}

pub fn create_view(spec: &CreateView) -> Result<String, String> {
    if spec.or_replace && spec.materialized {
        return Err("Materialized views cannot use OR REPLACE.".into());
    }
    let tablespace = optional(&spec.tablespace)
        .map(|t| name("Tablespace", t))
        .transpose()?;
    if !spec.materialized && (spec.no_data || spec.if_not_exists || tablespace.is_some()) {
        return Err(
            "WITH NO DATA, IF NOT EXISTS and a tablespace need a materialized view.".into(),
        );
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
    let head = match (spec.materialized, spec.or_replace, spec.if_not_exists) {
        (true, _, true) => "CREATE MATERIALIZED VIEW IF NOT EXISTS",
        (true, _, false) => "CREATE MATERIALIZED VIEW",
        (false, true, _) => "CREATE OR REPLACE VIEW",
        (false, false, _) => "CREATE VIEW",
    };
    let space = tablespace
        .map(|t| format!(" TABLESPACE {t}"))
        .unwrap_or_default();
    let tail = if spec.no_data {
        "\nWITH NO DATA"
    } else if ends_in_comment {
        "\n"
    } else {
        ""
    };
    let sql = format!("{head} {view}{space} AS\n{query}{tail};\n");
    verified(
        sql,
        &[if spec.materialized {
            "CREATE TABLE AS"
        } else {
            "CREATE VIEW"
        }],
    )
}

// ------------------------------------------------------------- sequences

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SequenceType {
    SmallInt,
    Integer,
    #[default]
    BigInt,
}

impl SequenceType {
    pub const ALL: [SequenceType; 3] = [Self::SmallInt, Self::Integer, Self::BigInt];

    pub fn sql(self) -> &'static str {
        match self {
            Self::SmallInt => "smallint",
            Self::Integer => "integer",
            Self::BigInt => "bigint",
        }
    }

    fn range(self) -> (i64, i64) {
        match self {
            Self::SmallInt => (i16::MIN.into(), i16::MAX.into()),
            Self::Integer => (i32::MIN.into(), i32::MAX.into()),
            Self::BigInt => (i64::MIN, i64::MAX),
        }
    }
}

/// Blank numbers use PostgreSQL's defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateSequence {
    pub schema: String,
    pub name: String,
    pub if_not_exists: bool,
    pub data_type: SequenceType,
    pub start: String,
    pub increment: String,
    pub min_value: String,
    pub max_value: String,
    pub cache: String,
    pub cycle: bool,
    /// `table.column` or `schema.table.column`; blank for none.
    pub owned_by: String,
}

/// A whole number typed into `field`, or `None` when blank.
fn integer(field: &str, raw: &str) -> Result<Option<i64>, String> {
    let Some(text) = optional(raw) else {
        return Ok(None);
    };
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{field} \"{text}\" is not a whole number."));
    }
    text.parse::<i64>()
        .map(Some)
        .map_err(|_| format!("{field} \"{text}\" is out of range."))
}

/// Splits `a.b.c` on dots outside double quotes.
pub(crate) fn split_dotted(raw: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut quoted = false;
    for c in raw.trim().chars() {
        if c == '.' && !quoted {
            parts.push(String::new());
            continue;
        }
        if c == '"' {
            quoted = !quoted;
        }
        if let Some(part) = parts.last_mut() {
            part.push(c);
        }
    }
    parts.into_iter().map(|p| p.trim().to_string()).collect()
}

/// `OWNED BY` target: `NONE`, `table.column` or `schema.table.column`.
fn owned_by(raw: &str) -> Result<String, String> {
    if raw.trim().eq_ignore_ascii_case("none") {
        return Ok("NONE".into());
    }
    let parts = split_dotted(raw);
    if !(2..=3).contains(&parts.len()) {
        return Err("Owned by must be table.column or schema.table.column.".into());
    }
    let fields = if parts.len() == 3 {
        &["Owned by schema", "Owned by table", "Owned by column"][..]
    } else {
        &["Owned by table", "Owned by column"][..]
    };
    let quoted = parts
        .iter()
        .zip(fields)
        .map(|(part, field)| name(field, part))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(quoted.join("."))
}

pub fn create_sequence(spec: &CreateSequence) -> Result<String, String> {
    let sequence = qualified("Sequence name", &spec.schema, &spec.name)?;
    let ty = spec.data_type;
    let (type_min, type_max) = ty.range();
    let in_range = |field: &str, value: Option<i64>| -> Result<Option<i64>, String> {
        match value {
            Some(n) if n < type_min || n > type_max => {
                Err(format!("{field} {n} is out of range for {}.", ty.sql()))
            }
            other => Ok(other),
        }
    };
    let start = in_range("Start", integer("Start", &spec.start)?)?;
    let increment = integer("Increment", &spec.increment)?;
    let min_value = in_range("Min value", integer("Min value", &spec.min_value)?)?;
    let max_value = in_range("Max value", integer("Max value", &spec.max_value)?)?;
    let cache = integer("Cache", &spec.cache)?;

    let step = increment.unwrap_or(1);
    if step == 0 {
        return Err("Increment cannot be zero.".into());
    }
    let low = min_value.unwrap_or(if step > 0 { 1 } else { type_min });
    let high = max_value.unwrap_or(if step > 0 { type_max } else { -1 });
    if low >= high {
        return Err(format!(
            "Min value ({low}) must be less than max value ({high})."
        ));
    }
    let first = start.unwrap_or(if step > 0 { low } else { high });
    if first < low || first > high {
        return Err(format!(
            "Start ({first}) must be between min value ({low}) and max value ({high})."
        ));
    }
    if cache.is_some_and(|c| c < 1) {
        return Err("Cache must be at least 1.".into());
    }

    let mut lines = vec![format!("AS {}", ty.sql())];
    if let Some(n) = increment {
        lines.push(format!("INCREMENT BY {n}"));
    }
    if let Some(n) = min_value {
        lines.push(format!("MINVALUE {n}"));
    }
    if let Some(n) = max_value {
        lines.push(format!("MAXVALUE {n}"));
    }
    if let Some(n) = start {
        lines.push(format!("START WITH {n}"));
    }
    if let Some(n) = cache {
        lines.push(format!("CACHE {n}"));
    }
    if spec.cycle {
        lines.push("CYCLE".into());
    }
    if optional(&spec.owned_by).is_some() {
        lines.push(format!("OWNED BY {}", owned_by(&spec.owned_by)?));
    }
    let sql = format!(
        "CREATE SEQUENCE {}{sequence}\n    {};\n",
        if spec.if_not_exists {
            "IF NOT EXISTS "
        } else {
            ""
        },
        lines.join("\n    ")
    );
    verified(sql, &["CREATE SEQUENCE"])
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlterSequence {
    pub schema: String,
    pub name: String,
    /// `RESTART`, at `restart_with` or (blank) the start value.
    pub restart: bool,
    pub restart_with: String,
    /// Blank keeps the increment.
    pub increment: String,
    /// `table.column`, `schema.table.column` or `NONE`; blank keeps it.
    pub owned_by: String,
    /// Owning role; blank keeps it.
    pub owner: String,
}

/// The sequence options first, then the owner, each a statement of its own
/// (PostgreSQL takes `OWNER TO` only in a separate `ALTER SEQUENCE`).
pub fn alter_sequence(spec: &AlterSequence) -> Result<String, String> {
    let sequence = qualified("Sequence name", &spec.schema, &spec.name)?;
    let mut options = Vec::new();
    if let Some(n) = integer("Increment", &spec.increment)? {
        if n == 0 {
            return Err("Increment cannot be zero.".into());
        }
        options.push(format!("INCREMENT BY {n}"));
    }
    let restart_with = integer("Restart value", &spec.restart_with)?;
    if restart_with.is_some() && !spec.restart {
        return Err("Turn on RESTART to restart at a value.".into());
    }
    if spec.restart {
        options.push(match restart_with {
            Some(n) => format!("RESTART WITH {n}"),
            None => "RESTART".into(),
        });
    }
    if optional(&spec.owned_by).is_some() {
        options.push(format!("OWNED BY {}", owned_by(&spec.owned_by)?));
    }
    let mut sql = String::new();
    let mut kinds = Vec::new();
    if !options.is_empty() {
        sql.push_str(&format!(
            "ALTER SEQUENCE {sequence}\n    {};\n",
            options.join("\n    ")
        ));
        kinds.push("ALTER SEQUENCE");
    }
    if let Some(owner) = optional(&spec.owner) {
        sql.push_str(&format!(
            "ALTER SEQUENCE {sequence} OWNER TO {};\n",
            role("New owner", owner)?
        ));
        kinds.push("ALTER TABLE");
    }
    if kinds.is_empty() {
        return Err("Choose a change: restart, increment, owned by or owner.".into());
    }
    verified(sql, &kinds)
}

// ------------------------------------------------------------- functions

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ArgMode {
    #[default]
    In,
    Out,
    InOut,
    Variadic,
}

impl ArgMode {
    pub const ALL: [ArgMode; 4] = [Self::In, Self::Out, Self::InOut, Self::Variadic];

    pub fn sql(self) -> &'static str {
        match self {
            Self::In => "IN",
            Self::Out => "OUT",
            Self::InOut => "INOUT",
            Self::Variadic => "VARIADIC",
        }
    }

    fn is_input(self) -> bool {
        self != Self::Out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FunctionArg {
    pub mode: ArgMode,
    /// Blank for an unnamed argument.
    pub name: String,
    pub data_type: String,
    /// Blank for no default.
    pub default: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReturnColumn {
    pub name: String,
    pub data_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FunctionReturns {
    /// A type, `SETOF type`, or blank when OUT arguments give the result.
    Type(String),
    Table(Vec<ReturnColumn>),
}

impl Default for FunctionReturns {
    fn default() -> Self {
        Self::Type(String::new())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FunctionLanguage {
    #[default]
    Sql,
    PlPgSql,
}

impl FunctionLanguage {
    pub const ALL: [FunctionLanguage; 2] = [Self::Sql, Self::PlPgSql];

    pub fn sql(self) -> &'static str {
        match self {
            Self::Sql => "sql",
            Self::PlPgSql => "plpgsql",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Volatility {
    #[default]
    Volatile,
    Stable,
    Immutable,
}

impl Volatility {
    pub const ALL: [Volatility; 3] = [Self::Volatile, Self::Stable, Self::Immutable];

    pub fn sql(self) -> &'static str {
        match self {
            Self::Volatile => "VOLATILE",
            Self::Stable => "STABLE",
            Self::Immutable => "IMMUTABLE",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateFunction {
    pub schema: String,
    pub name: String,
    pub or_replace: bool,
    pub args: Vec<FunctionArg>,
    pub returns: FunctionReturns,
    pub language: FunctionLanguage,
    pub volatility: Volatility,
    pub strict: bool,
    pub security_definer: bool,
    pub body: String,
}

fn function_args(args: &[FunctionArg]) -> Result<Vec<String>, String> {
    // Rows with neither a name nor a type are unfinished dialog rows.
    let args: Vec<&FunctionArg> = args
        .iter()
        .filter(|a| !a.name.trim().is_empty() || !a.data_type.trim().is_empty())
        .collect();
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut defaults_started = false;
    let last_input = args.iter().rposition(|a| a.mode.is_input());
    for (i, arg) in args.iter().enumerate() {
        let n = i + 1;
        let mut line = String::new();
        if arg.mode != ArgMode::In {
            line.push_str(arg.mode.sql());
            line.push(' ');
        }
        if let Some(arg_name) = optional(&arg.name) {
            let quoted = name(&format!("Argument {n} name"), arg_name)?;
            if !seen.insert(quoted.clone()) {
                return Err(format!("Argument \"{arg_name}\" is listed twice."));
            }
            line.push_str(&quoted);
            line.push(' ');
        }
        line.push_str(&data_type(&format!("Argument {n} type"), &arg.data_type)?);
        if arg.mode == ArgMode::Variadic && Some(i) != last_input {
            return Err(format!(
                "Argument {n}: VARIADIC must be the last input argument."
            ));
        }
        match optional(&arg.default) {
            Some(_) if !arg.mode.is_input() => {
                return Err(format!(
                    "Argument {n}: OUT arguments cannot have a default."
                ));
            }
            Some(default) => {
                defaults_started = true;
                line.push_str(" DEFAULT ");
                line.push_str(&expression(&format!("Argument {n} default"), default)?);
            }
            None if defaults_started && arg.mode.is_input() => {
                return Err(format!(
                    "Argument {n} needs a default: it follows an argument that has one."
                ));
            }
            None => {}
        }
        out.push(line);
    }
    Ok(out)
}

/// The first dollar-quote tag that cannot end the body early.
fn dollar_tag(body: &str) -> String {
    (0..)
        .map(|i| match i {
            0 => "$$".to_string(),
            1 => "$body$".to_string(),
            n => format!("$body{n}$"),
        })
        .find(|tag| {
            let quoted = format!("{tag}{body}{tag}");
            quoted[tag.len()..].find(tag.as_str()) == Some(body.len())
        })
        .expect("some tag is not in the body")
}

/// The `AS` string of the single `CREATE FUNCTION` in `sql`.
fn function_body(sql: &str) -> Option<String> {
    let parsed = pg_query::parse(sql, 0).ok()?;
    let [raw] = parsed.protobuf.stmts.as_slice() else {
        return None;
    };
    let NodeEnum::CreateFunctionStmt(stmt) = raw.stmt.as_ref()?.node.as_ref()? else {
        return None;
    };
    stmt.options.iter().find_map(|option| {
        let NodeEnum::DefElem(def) = option.node.as_ref()? else {
            return None;
        };
        if def.defname != "as" {
            return None;
        }
        let NodeEnum::List(list) = def.arg.as_ref()?.node.as_ref()? else {
            return None;
        };
        match list.items.as_slice() {
            [item] => match item.node.as_ref()? {
                NodeEnum::String(s) => Some(s.sval.clone()),
                _ => None,
            },
            _ => None,
        }
    })
}

pub fn create_function(spec: &CreateFunction) -> Result<String, String> {
    let function = qualified("Function name", &spec.schema, &spec.name)?;
    let args = function_args(&spec.args)?;
    let has_out = spec.args.iter().any(|a| {
        matches!(a.mode, ArgMode::Out | ArgMode::InOut) && optional(&a.data_type).is_some()
    });
    let returns = match &spec.returns {
        FunctionReturns::Type(ty) => match optional(ty) {
            None if has_out => None,
            None => return Err("Enter a return type.".into()),
            Some(ty) => {
                let setof = ty
                    .get(..6)
                    .filter(|head| head.eq_ignore_ascii_case("setof "))
                    .map(|_| ty[6..].trim_start());
                Some(match setof {
                    Some(inner) => format!("SETOF {}", data_type("Return type", inner)?),
                    None => data_type("Return type", ty)?,
                })
            }
        },
        FunctionReturns::Table(columns) => {
            if has_out {
                return Err("RETURNS TABLE cannot be combined with OUT arguments.".into());
            }
            let columns: Vec<&ReturnColumn> = columns
                .iter()
                .filter(|c| !c.name.trim().is_empty() || !c.data_type.trim().is_empty())
                .collect();
            if columns.is_empty() {
                return Err("Add at least one result column.".into());
            }
            let defs = columns
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    Ok(format!(
                        "{} {}",
                        name(&format!("Result column {} name", i + 1), &c.name)?,
                        data_type(&format!("Result column {} type", i + 1), &c.data_type)?
                    ))
                })
                .collect::<Result<Vec<_>, String>>()?;
            Some(format!("TABLE ({})", defs.join(", ")))
        }
    };

    let body = spec.body.trim_end();
    let body = body.trim_start_matches(['\n', '\r']);
    if body.trim().is_empty() {
        return Err("Enter the function body.".into());
    }
    if spec.language == FunctionLanguage::Sql {
        pg_query::parse(body, 0).map_err(|e| format!("Body: {e}"))?;
    }
    let content = format!("\n{body}\n");
    let tag = dollar_tag(&content);

    let mut sql = format!(
        "CREATE {}FUNCTION {function}({})\n",
        if spec.or_replace { "OR REPLACE " } else { "" },
        args.join(", ")
    );
    if let Some(returns) = returns {
        sql.push_str(&format!("RETURNS {returns}\n"));
    }
    sql.push_str(&format!("LANGUAGE {}\n", spec.language.sql()));
    if spec.volatility != Volatility::Volatile {
        sql.push_str(&format!("{}\n", spec.volatility.sql()));
    }
    if spec.strict {
        sql.push_str("STRICT\n");
    }
    if spec.security_definer {
        sql.push_str("SECURITY DEFINER\n");
    }
    sql.push_str(&format!("AS {tag}{content}{tag};\n"));
    let sql = verified(sql, &["CREATE FUNCTION"])?;
    if function_body(&sql).as_deref() != Some(content.as_str()) {
        return Err("The body did not survive quoting; check its dollar signs.".into());
    }
    if spec.language == FunctionLanguage::PlPgSql {
        pg_query::parse_plpgsql(&sql).map_err(|e| format!("Body: {e}"))?;
    }
    Ok(sql)
}

// ----------------------------------------------------------- procedures

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateProcedure {
    pub schema: String,
    pub name: String,
    pub or_replace: bool,
    /// Procedures take IN, INOUT, VARIADIC and (PostgreSQL 14+) OUT arguments.
    pub args: Vec<FunctionArg>,
    pub language: FunctionLanguage,
    pub security_definer: bool,
    pub body: String,
}

pub fn create_procedure(spec: &CreateProcedure) -> Result<String, String> {
    let procedure = qualified("Procedure name", &spec.schema, &spec.name)?;
    let args = function_args(&spec.args)?;

    let body = spec.body.trim_end();
    let body = body.trim_start_matches(['\n', '\r']);
    if body.trim().is_empty() {
        return Err("Enter the procedure body.".into());
    }
    if spec.language == FunctionLanguage::Sql {
        pg_query::parse(body, 0).map_err(|e| format!("Body: {e}"))?;
    }
    let content = format!("\n{body}\n");
    let tag = dollar_tag(&content);

    let mut sql = format!(
        "CREATE {}PROCEDURE {procedure}({})\n",
        if spec.or_replace { "OR REPLACE " } else { "" },
        args.join(", ")
    );
    sql.push_str(&format!("LANGUAGE {}\n", spec.language.sql()));
    if spec.security_definer {
        sql.push_str("SECURITY DEFINER\n");
    }
    sql.push_str(&format!("AS {tag}{content}{tag};\n"));
    let sql = verified(sql, &["CREATE PROCEDURE"])?;
    if function_body(&sql).as_deref() != Some(content.as_str()) {
        return Err("The body did not survive quoting; check its dollar signs.".into());
    }
    if spec.language == FunctionLanguage::PlPgSql {
        pg_query::parse_plpgsql(&sql).map_err(|e| format!("Body: {e}"))?;
    }
    Ok(sql)
}

// ---------------------------------------------------------------- types

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypeAttribute {
    pub name: String,
    pub data_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeKind {
    /// Labels in sort order.
    Enum(Vec<String>),
    Composite(Vec<TypeAttribute>),
    /// A range over this subtype.
    Range(String),
}

impl Default for TypeKind {
    fn default() -> Self {
        Self::Enum(Vec::new())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateType {
    pub schema: String,
    pub name: String,
    pub kind: TypeKind,
}

pub fn create_type(spec: &CreateType) -> Result<String, String> {
    let ty = qualified("Type name", &spec.schema, &spec.name)?;
    let sql = match &spec.kind {
        TypeKind::Enum(labels) => {
            let labels: Vec<&String> = labels.iter().filter(|l| !l.trim().is_empty()).collect();
            if labels.is_empty() {
                return Err("Add at least one label.".into());
            }
            let mut seen = std::collections::BTreeSet::new();
            let mut quoted = Vec::new();
            for (i, label) in labels.iter().enumerate() {
                if label.contains('\0') {
                    return Err(format!("Label {} contains a NUL character.", i + 1));
                }
                if label.len() > MAX_IDENT_BYTES {
                    return Err(format!(
                        "Label {} is longer than {MAX_IDENT_BYTES} bytes.",
                        i + 1
                    ));
                }
                if !seen.insert(label.as_str()) {
                    return Err(format!("Label \"{label}\" is listed twice."));
                }
                quoted.push(quote_literal(label));
            }
            format!("CREATE TYPE {ty} AS ENUM ({});\n", quoted.join(", "))
        }
        TypeKind::Composite(attributes) => {
            let attributes: Vec<&TypeAttribute> = attributes
                .iter()
                .filter(|a| !a.name.trim().is_empty() || !a.data_type.trim().is_empty())
                .collect();
            if attributes.is_empty() {
                return Err("Add at least one attribute.".into());
            }
            let mut seen = std::collections::BTreeSet::new();
            let mut defs = Vec::new();
            for (i, attribute) in attributes.iter().enumerate() {
                let n = i + 1;
                let attr_name = name(&format!("Attribute {n} name"), &attribute.name)?;
                if !seen.insert(attr_name.clone()) {
                    return Err(format!(
                        "Attribute \"{}\" is listed twice.",
                        attribute.name.trim()
                    ));
                }
                let attr_type = data_type(&format!("Attribute {n} type"), &attribute.data_type)?;
                defs.push(format!("{attr_name} {attr_type}"));
            }
            format!("CREATE TYPE {ty} AS (\n    {}\n);\n", defs.join(",\n    "))
        }
        TypeKind::Range(subtype) => {
            let subtype = data_type("Subtype", subtype)?;
            format!("CREATE TYPE {ty} AS RANGE (SUBTYPE = {subtype});\n")
        }
    };
    verified(sql, &["CREATE TYPE"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_changes_write_only_what_differs() {
        let before = ColumnState {
            data_type: "integer".into(),
            not_null: false,
            default: "0".into(),
            comment: "old".into(),
        };
        let base = AlterColumn {
            schema: "sales".into(),
            table: "orders".into(),
            column: "total".into(),
            before: before.clone(),
            after: before.clone(),
            ..Default::default()
        };
        assert!(alter_column(&base).is_err(), "nothing changed");

        let sql = alter_column(&AlterColumn {
            after: ColumnState {
                data_type: "numeric(10,2)".into(),
                not_null: true,
                default: String::new(),
                comment: String::new(),
            },
            using: "total::numeric(10,2)".into(),
            rename_to: "Amount".into(),
            ..base.clone()
        })
        .unwrap();
        assert!(sql.starts_with("-- SET NOT NULL fails"));
        assert!(sql.contains("ALTER COLUMN total TYPE numeric(10,2) USING total::numeric(10,2)"));
        assert!(sql.contains("ALTER COLUMN total DROP DEFAULT"));
        assert!(sql.contains("ALTER COLUMN total SET NOT NULL"));
        assert!(sql.contains("RENAME COLUMN total TO \"Amount\""));
        assert!(sql.ends_with("COMMENT ON COLUMN sales.orders.\"Amount\" IS NULL;\n"));

        let comment_only = alter_column(&AlterColumn {
            after: ColumnState {
                comment: "it's new".into(),
                ..before.clone()
            },
            ..base.clone()
        })
        .unwrap();
        assert_eq!(
            comment_only,
            "COMMENT ON COLUMN sales.orders.total IS 'it''s new';\n"
        );
        assert!(
            alter_column(&AlterColumn {
                using: "total::text".into(),
                after: ColumnState {
                    comment: "x".into(),
                    ..before
                },
                ..base
            })
            .is_err(),
            "USING without a type change"
        );
    }

    fn col(name: &str, ty: &str) -> ColumnSpec {
        ColumnSpec {
            name: name.into(),
            data_type: ty.into(),
            nullable: true,
            ..Default::default()
        }
    }

    fn statements(sql: &str) -> usize {
        pg_query::parse(sql, 0)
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
            ..Default::default()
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
        let empty = CreateView {
            no_data: true,
            if_not_exists: true,
            tablespace: "fast disk".into(),
            query: "SELECT 1 -- one".into(),
            ..materialized.clone()
        };
        assert_eq!(
            create_view(&empty).unwrap(),
            "CREATE MATERIALIZED VIEW IF NOT EXISTS public.open_orders TABLESPACE \"fast disk\" AS\nSELECT 1 -- one\nWITH NO DATA;\n"
        );
        assert!(
            create_view(&CreateView {
                no_data: true,
                ..spec.clone()
            })
            .is_err()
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

    #[test]
    fn create_sequence_with_options() {
        assert_eq!(
            create_sequence(&CreateSequence {
                schema: "public".into(),
                name: "order_seq".into(),
                ..Default::default()
            })
            .unwrap(),
            "CREATE SEQUENCE public.order_seq\n    AS bigint;\n"
        );
        let sql = create_sequence(&CreateSequence {
            schema: "Sales".into(),
            name: "Order Seq".into(),
            if_not_exists: true,
            data_type: SequenceType::Integer,
            start: "100".into(),
            increment: " 5 ".into(),
            min_value: "100".into(),
            max_value: "100000".into(),
            cache: "10".into(),
            cycle: true,
            owned_by: "orders.\"Order Id\"".into(),
        })
        .unwrap();
        assert_eq!(
            sql,
            "CREATE SEQUENCE IF NOT EXISTS \"Sales\".\"Order Seq\"\n    \
             AS integer\n    \
             INCREMENT BY 5\n    \
             MINVALUE 100\n    \
             MAXVALUE 100000\n    \
             START WITH 100\n    \
             CACHE 10\n    \
             CYCLE\n    \
             OWNED BY orders.\"Order Id\";\n"
        );
        assert_eq!(statements(&sql), 1);
        // Descending sequences default to the top of their range.
        let down = create_sequence(&CreateSequence {
            name: "countdown".into(),
            data_type: SequenceType::SmallInt,
            increment: "-1".into(),
            owned_by: "public.t.c".into(),
            ..Default::default()
        })
        .unwrap();
        assert!(down.contains("INCREMENT BY -1"));
        assert!(down.contains("OWNED BY public.t.c"));
    }

    #[test]
    fn create_sequence_rejects_bad_input() {
        let seq = |f: fn(&mut CreateSequence)| {
            let mut spec = CreateSequence {
                name: "s".into(),
                ..Default::default()
            };
            f(&mut spec);
            create_sequence(&spec)
        };
        assert!(seq(|s| s.name.clear()).is_err());
        assert!(
            seq(|s| s.start = "1; DROP TABLE t".into())
                .unwrap_err()
                .contains("whole number")
        );
        assert!(seq(|s| s.start = "1.5".into()).is_err());
        assert!(seq(|s| s.start = "-".into()).is_err());
        assert!(
            seq(|s| s.increment = "0".into())
                .unwrap_err()
                .contains("zero")
        );
        assert!(seq(|s| s.cache = "0".into()).unwrap_err().contains("Cache"));
        assert!(
            seq(|s| s.max_value = "99999999999999999999".into())
                .unwrap_err()
                .contains("out of range")
        );
        assert!(
            seq(|s| {
                s.data_type = SequenceType::SmallInt;
                s.max_value = "40000".into();
            })
            .unwrap_err()
            .contains("smallint")
        );
        assert!(
            seq(|s| {
                s.min_value = "10".into();
                s.max_value = "5".into();
            })
            .unwrap_err()
            .contains("less than")
        );
        assert!(
            seq(|s| {
                s.min_value = "10".into();
                s.start = "5".into();
            })
            .unwrap_err()
            .contains("between")
        );
        assert!(
            seq(|s| s.owned_by = "orders".into())
                .unwrap_err()
                .contains("table.column")
        );
        assert!(seq(|s| s.owned_by = "a.b.c.d".into()).is_err());
        assert!(
            seq(|s| s.owned_by = "t.".into())
                .unwrap_err()
                .contains("column")
        );
        // A dotted name in quotes is one identifier.
        assert!(
            seq(|s| s.owned_by = "\"a.b\".c".into())
                .unwrap()
                .contains("OWNED BY \"a.b\".c")
        );
    }

    #[test]
    fn alter_sequence_changes() {
        let sql = alter_sequence(&AlterSequence {
            schema: "public".into(),
            name: "order_seq".into(),
            restart: true,
            restart_with: "1000".into(),
            increment: "2".into(),
            owned_by: "none".into(),
            owner: "app_owner".into(),
        })
        .unwrap();
        assert_eq!(
            sql,
            "ALTER SEQUENCE public.order_seq\n    \
             INCREMENT BY 2\n    \
             RESTART WITH 1000\n    \
             OWNED BY NONE;\n\
             ALTER SEQUENCE public.order_seq OWNER TO app_owner;\n"
        );
        assert_eq!(statements(&sql), 2);
        assert_eq!(
            alter_sequence(&AlterSequence {
                name: "s".into(),
                restart: true,
                ..Default::default()
            })
            .unwrap(),
            "ALTER SEQUENCE s\n    RESTART;\n"
        );
        assert_eq!(
            alter_sequence(&AlterSequence {
                name: "s".into(),
                owner: "current_user".into(),
                ..Default::default()
            })
            .unwrap(),
            "ALTER SEQUENCE s OWNER TO CURRENT_USER;\n"
        );
        let alter = |f: fn(&mut AlterSequence)| {
            let mut spec = AlterSequence {
                name: "s".into(),
                ..Default::default()
            };
            f(&mut spec);
            alter_sequence(&spec)
        };
        assert!(alter(|_| {}).unwrap_err().contains("Choose a change"));
        assert!(
            alter(|s| s.restart_with = "5".into())
                .unwrap_err()
                .contains("RESTART")
        );
        assert!(alter(|s| s.increment = "0".into()).is_err());
        assert!(alter(|s| s.increment = "1 CYCLE".into()).is_err());
        assert!(
            alter(|s| s.owner = "x; drop".into())
                .unwrap()
                .contains("\"x; drop\"")
        );
    }

    fn arg(mode: ArgMode, name: &str, ty: &str, default: &str) -> FunctionArg {
        FunctionArg {
            mode,
            name: name.into(),
            data_type: ty.into(),
            default: default.into(),
        }
    }

    fn function(body: &str) -> CreateFunction {
        CreateFunction {
            schema: "public".into(),
            name: "add_one".into(),
            args: vec![arg(ArgMode::In, "x", "integer", "")],
            returns: FunctionReturns::Type("integer".into()),
            body: body.into(),
            ..Default::default()
        }
    }

    #[test]
    fn create_sql_function() {
        let sql = create_function(&CreateFunction {
            or_replace: true,
            volatility: Volatility::Immutable,
            strict: true,
            security_definer: true,
            args: vec![
                arg(ArgMode::In, "x", "integer", ""),
                arg(ArgMode::In, "Step", "numeric(10,2)", "1"),
                arg(ArgMode::Variadic, "", "text[]", "'{}'"),
            ],
            ..function("\n  SELECT x + 1;  \n\n")
        })
        .unwrap();
        assert_eq!(
            sql,
            "CREATE OR REPLACE FUNCTION public.add_one(x integer, \"Step\" numeric(10,2) DEFAULT 1, VARIADIC text[] DEFAULT '{}')\n\
             RETURNS integer\n\
             LANGUAGE sql\n\
             IMMUTABLE\n\
             STRICT\n\
             SECURITY DEFINER\n\
             AS $$\n  SELECT x + 1;\n$$;\n"
        );
        assert_eq!(statements(&sql), 1);
    }

    #[test]
    fn create_function_returns_variants() {
        let table = create_function(&CreateFunction {
            returns: FunctionReturns::Table(vec![
                ReturnColumn {
                    name: "id".into(),
                    data_type: "bigint".into(),
                },
                ReturnColumn::default(),
                ReturnColumn {
                    name: "Label".into(),
                    data_type: "text".into(),
                },
            ]),
            volatility: Volatility::Stable,
            ..function("SELECT id, name FROM t WHERE id > x")
        })
        .unwrap();
        assert!(table.contains("RETURNS TABLE (id bigint, \"Label\" text)\n"));
        assert!(table.contains("STABLE\n"));

        let setof = create_function(&CreateFunction {
            returns: FunctionReturns::Type("setof text".into()),
            ..function("SELECT 'a'")
        })
        .unwrap();
        assert!(setof.contains("RETURNS SETOF text\n"));

        // OUT arguments give the result type.
        let out = create_function(&CreateFunction {
            args: vec![
                arg(ArgMode::In, "x", "int", ""),
                arg(ArgMode::Out, "doubled", "int", ""),
                arg(ArgMode::InOut, "label", "text", ""),
            ],
            returns: FunctionReturns::Type(String::new()),
            ..function("SELECT x * 2, label")
        })
        .unwrap();
        assert!(out.contains("(x int, OUT doubled int, INOUT label text)\nLANGUAGE sql\n"));
        assert!(!out.contains("RETURNS"));
    }

    #[test]
    fn create_plpgsql_function_is_checked_by_the_plpgsql_parser() {
        let sql = create_function(&CreateFunction {
            language: FunctionLanguage::PlPgSql,
            ..function("BEGIN\n    RETURN x + 1;\nEND;")
        })
        .unwrap();
        assert!(sql.ends_with("LANGUAGE plpgsql\nAS $$\nBEGIN\n    RETURN x + 1;\nEND;\n$$;\n"));
        let broken = create_function(&CreateFunction {
            language: FunctionLanguage::PlPgSql,
            ..function("BEGIN\n    RETURN x + ;\nEND;")
        });
        assert!(broken.unwrap_err().starts_with("Body:"));
        let no_end = create_function(&CreateFunction {
            language: FunctionLanguage::PlPgSql,
            ..function("BEGIN RETURN 1;")
        });
        assert!(no_end.is_err());
    }

    #[test]
    fn function_bodies_get_a_dollar_tag_they_do_not_contain() {
        assert_eq!(dollar_tag("\nSELECT 1\n"), "$$");
        assert_eq!(dollar_tag("\nSELECT $$a$$\n"), "$body$");
        assert_eq!(dollar_tag("\nSELECT $$a$$, $body$b$body$\n"), "$body2$");
        // A trailing `$` would merge with the closing tag.
        assert_eq!(dollar_tag("\nSELECT 1$"), "$body$");
        // A leading `$` is fine: the opening tag is read first.
        assert_eq!(dollar_tag("$\nSELECT 1\n"), "$$");

        let sql = create_function(&function("SELECT $$x$$::text || $body$y$body$;")).unwrap();
        assert!(sql.contains("AS $body2$\nSELECT $$x$$::text || $body$y$body$;\n$body2$;\n"));
        assert_eq!(statements(&sql), 1);
        // A body trying to close the quote and add a statement stays inside
        // the string.
        let sneaky = create_function(&CreateFunction {
            language: FunctionLanguage::PlPgSql,
            ..function("BEGIN RETURN 1; END;\n$$; DROP TABLE users; --")
        });
        match sneaky {
            Ok(sql) => {
                assert_eq!(statements(&sql), 1);
                assert!(sql.contains("$body$"));
            }
            Err(why) => assert!(why.starts_with("Body:"), "{why}"),
        }
        let sneaky_sql = create_function(&function("SELECT 1;\n$$; DROP TABLE users; --"));
        // The SQL body itself has a dollar-quoted string that never ends.
        assert!(sneaky_sql.unwrap_err().starts_with("Body:"));
    }

    #[test]
    fn create_function_rejects_bad_input() {
        let bad = |f: fn(&mut CreateFunction)| {
            let mut spec = function("SELECT x + 1");
            f(&mut spec);
            create_function(&spec)
        };
        assert!(
            bad(|f| f.name.clear())
                .unwrap_err()
                .contains("Function name")
        );
        assert!(
            bad(|f| f.body = "  \n ".into())
                .unwrap_err()
                .contains("body")
        );
        assert!(
            bad(|f| f.body = "SELEC 1".into())
                .unwrap_err()
                .starts_with("Body:")
        );
        assert!(
            bad(|f| f.returns = FunctionReturns::Type(String::new()))
                .unwrap_err()
                .contains("return type")
        );
        assert!(
            bad(|f| f.returns = FunctionReturns::Type("integer; DROP TABLE t".into()))
                .unwrap_err()
                .contains("';'")
        );
        assert!(
            bad(|f| f.returns = FunctionReturns::Type("int -- x".into()))
                .unwrap_err()
                .contains("comment")
        );
        assert!(bad(|f| f.returns = FunctionReturns::Table(vec![])).is_err());
        assert!(
            bad(|f| {
                f.args.push(arg(ArgMode::Out, "y", "int", ""));
                f.returns = FunctionReturns::Table(vec![ReturnColumn {
                    name: "a".into(),
                    data_type: "int".into(),
                }]);
            })
            .unwrap_err()
            .contains("OUT")
        );
        assert!(bad(|f| f.args[0].data_type = "integer) RETURNS int AS 'x'; --".into()).is_err());
        assert!(
            bad(|f| f.args[0].data_type = String::new())
                .unwrap_err()
                .contains("type")
        );
        assert!(bad(|f| f.args[0].default = "1); DROP TABLE t; --".into()).is_err());
        assert!(bad(|f| f.args[0].default = "1, 2".into()).is_err());
        assert!(
            bad(|f| f.args.push(arg(ArgMode::In, "x", "int", "")))
                .unwrap_err()
                .contains("twice")
        );
        assert!(
            bad(|f| f.args.push(arg(ArgMode::Out, "y", "int", "0")))
                .unwrap_err()
                .contains("OUT arguments cannot have a default")
        );
        assert!(
            bad(|f| {
                f.args[0].default = "0".into();
                f.args.push(arg(ArgMode::In, "y", "int", ""));
            })
            .unwrap_err()
            .contains("needs a default")
        );
        assert!(
            bad(|f| f.args.insert(0, arg(ArgMode::Variadic, "v", "int[]", "")))
                .unwrap_err()
                .contains("VARIADIC")
        );
        // Unfinished argument rows are skipped.
        assert!(bad(|f| f.args.push(FunctionArg::default())).is_ok());
    }

    fn procedure(body: &str) -> CreateProcedure {
        CreateProcedure {
            schema: "public".into(),
            name: "archive_orders".into(),
            args: vec![arg(ArgMode::In, "cutoff", "date", "")],
            body: body.into(),
            ..Default::default()
        }
    }

    #[test]
    fn create_sql_procedure() {
        let sql = create_procedure(&CreateProcedure {
            or_replace: true,
            security_definer: true,
            args: vec![
                arg(ArgMode::In, "cutoff", "date", ""),
                arg(ArgMode::InOut, "moved", "bigint", ""),
                arg(ArgMode::In, "Label", "text", "'old'"),
            ],
            ..procedure("\n  DELETE FROM orders WHERE created < $1;\n\n")
        })
        .unwrap();
        assert_eq!(
            sql,
            "CREATE OR REPLACE PROCEDURE public.archive_orders(cutoff date, INOUT moved bigint, \"Label\" text DEFAULT 'old')\n\
             LANGUAGE sql\n\
             SECURITY DEFINER\n\
             AS $$\n  DELETE FROM orders WHERE created < $1;\n$$;\n"
        );
        assert_eq!(statements(&sql), 1);
        // No arguments at all is fine.
        let none = create_procedure(&CreateProcedure {
            args: vec![],
            ..procedure("SELECT 1")
        })
        .unwrap();
        assert!(none.starts_with("CREATE PROCEDURE public.archive_orders()\n"));
    }

    #[test]
    fn create_plpgsql_procedure_is_checked_by_the_plpgsql_parser() {
        let sql = create_procedure(&CreateProcedure {
            language: FunctionLanguage::PlPgSql,
            ..procedure("BEGIN\n    COMMIT;\nEND;")
        })
        .unwrap();
        assert!(sql.contains("LANGUAGE plpgsql\nAS $$\nBEGIN\n    COMMIT;\nEND;\n$$;\n"));
        let broken = create_procedure(&CreateProcedure {
            language: FunctionLanguage::PlPgSql,
            ..procedure("BEGIN\n    COMMIT;\n")
        });
        assert!(broken.unwrap_err().starts_with("Body:"));
    }

    #[test]
    fn procedure_bodies_get_a_dollar_tag_they_do_not_contain() {
        let sql = create_procedure(&procedure("SELECT $$x$$::text, $body$y$body$;")).unwrap();
        assert!(sql.contains("AS $body2$\nSELECT $$x$$::text, $body$y$body$;\n$body2$;\n"));
        assert_eq!(statements(&sql), 1);
        // A body that tries to close the quote and add a statement is refused
        // or stays inside the string.
        let sneaky = create_procedure(&CreateProcedure {
            language: FunctionLanguage::PlPgSql,
            ..procedure("BEGIN NULL; END;\n$$; DROP TABLE users; --")
        });
        match sneaky {
            Ok(sql) => assert_eq!(statements(&sql), 1),
            Err(why) => assert!(why.starts_with("Body:"), "{why}"),
        }
    }

    #[test]
    fn create_procedure_rejects_bad_input() {
        let bad = |f: fn(&mut CreateProcedure)| {
            let mut spec = procedure("SELECT 1");
            f(&mut spec);
            create_procedure(&spec)
        };
        assert!(
            bad(|p| p.name.clear())
                .unwrap_err()
                .contains("Procedure name")
        );
        assert!(bad(|p| p.body = " \n".into()).unwrap_err().contains("body"));
        assert!(
            bad(|p| p.body = "SELEC 1".into())
                .unwrap_err()
                .starts_with("Body:")
        );
        assert!(bad(|p| p.args[0].data_type = "date) AS 'x'; --".into()).is_err());
        assert!(bad(|p| p.args[0].default = "1); DROP TABLE t; --".into()).is_err());
        assert!(
            bad(|p| p.args.push(arg(ArgMode::In, "cutoff", "date", "")))
                .unwrap_err()
                .contains("twice")
        );
        assert!(
            bad(|p| p.schema = "a b; drop".into())
                .unwrap()
                .contains("\"a b; drop\".")
        );
        assert!(
            bad(|p| p.name = "x".repeat(64))
                .unwrap_err()
                .contains("63 bytes")
        );
    }

    #[test]
    fn create_enum_type() {
        let sql = create_type(&CreateType {
            schema: "sales".into(),
            name: "Mood".into(),
            kind: TypeKind::Enum(vec!["low".into(), "it's high".into(), "  ".into()]),
        })
        .unwrap();
        assert_eq!(
            sql,
            "CREATE TYPE sales.\"Mood\" AS ENUM ('low', 'it''s high');\n"
        );
        assert_eq!(statements(&sql), 1);
    }

    #[test]
    fn create_composite_and_range_types() {
        let composite = create_type(&CreateType {
            name: "address".into(),
            kind: TypeKind::Composite(vec![
                TypeAttribute {
                    name: "street".into(),
                    data_type: "text".into(),
                },
                TypeAttribute::default(),
                TypeAttribute {
                    name: "Zip".into(),
                    data_type: "numeric(5,0)".into(),
                },
            ]),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            composite,
            "CREATE TYPE address AS (\n    street text,\n    \"Zip\" numeric(5,0)\n);\n"
        );
        assert_eq!(statements(&composite), 1);

        let range = create_type(&CreateType {
            schema: "public".into(),
            name: "floatrange".into(),
            kind: TypeKind::Range("double precision".into()),
        })
        .unwrap();
        assert_eq!(
            range,
            "CREATE TYPE public.floatrange AS RANGE (SUBTYPE = double precision);\n"
        );
        assert_eq!(statements(&range), 1);
    }

    #[test]
    fn create_type_rejects_bad_input() {
        let make = |kind: TypeKind| {
            create_type(&CreateType {
                name: "t".into(),
                kind,
                ..Default::default()
            })
        };
        assert!(
            create_type(&CreateType::default())
                .unwrap_err()
                .contains("Type name")
        );
        assert!(
            make(TypeKind::Enum(vec![]))
                .unwrap_err()
                .contains("at least one label")
        );
        assert!(
            make(TypeKind::Enum(vec!["a".into(), "a".into()]))
                .unwrap_err()
                .contains("twice")
        );
        assert!(
            make(TypeKind::Enum(vec!["x".repeat(64)]))
                .unwrap_err()
                .contains("63 bytes")
        );
        assert!(
            make(TypeKind::Enum(vec!["a\0b".into()]))
                .unwrap_err()
                .contains("NUL")
        );
        // A label with quotes cannot end the literal early.
        let sneaky = make(TypeKind::Enum(vec!["a'); DROP TABLE t; --".into()])).unwrap();
        assert_eq!(statements(&sneaky), 1);
        assert!(
            make(TypeKind::Composite(vec![]))
                .unwrap_err()
                .contains("at least one attribute")
        );
        assert!(
            make(TypeKind::Composite(vec![
                TypeAttribute {
                    name: "a".into(),
                    data_type: "int".into()
                },
                TypeAttribute {
                    name: "A".into(),
                    data_type: "int".into()
                },
            ]))
            .is_ok()
        );
        assert!(
            make(TypeKind::Composite(vec![
                TypeAttribute {
                    name: "a".into(),
                    data_type: "int".into()
                },
                TypeAttribute {
                    name: "a".into(),
                    data_type: "text".into()
                },
            ]))
            .unwrap_err()
            .contains("twice")
        );
        assert!(
            make(TypeKind::Composite(vec![TypeAttribute {
                name: "a".into(),
                data_type: "int); DROP TABLE t; --".into(),
            }]))
            .is_err()
        );
        assert!(
            make(TypeKind::Composite(vec![TypeAttribute {
                name: "a".into(),
                data_type: String::new(),
            }]))
            .unwrap_err()
            .contains("Attribute 1 type")
        );
        assert!(make(TypeKind::Range("int4) ; DROP TABLE t; --".into())).is_err());
        assert!(
            make(TypeKind::Range(String::new()))
                .unwrap_err()
                .contains("Subtype")
        );
    }
    #[test]
    fn restricted_words_and_unscannable_names_are_quoted() {
        assert!(is_restricted_keyword("select"));
        assert!(is_restricted_keyword("two words"));
        assert!(is_restricted_keyword("'unclosed"));
        assert!(!is_restricted_keyword("orders"));
        assert_eq!(ident("user"), "\"user\"");
        assert_eq!(ident("9lives"), "\"9lives\"");
        assert_eq!(ident("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(ident("plain_1$"), "plain_1$");
    }

    #[test]
    fn only_a_bare_one_column_select_counts_as_a_plain_expression() {
        assert!(the_select("SELECT 1").is_some());
        assert!(the_select("SELECT 1; SELECT 2").is_none());
        assert!(the_select("DELETE FROM t").is_none());
        assert!(bare_target(&the_select("SELECT now()").unwrap()).is_some());
        assert!(bare_target(&the_select("SELECT 1, 2").unwrap()).is_none());
        assert!(bare_target(&the_select("SELECT 1 FROM t").unwrap()).is_none());
        assert!(bare_target(&the_select("SELECT 1 WHERE true").unwrap()).is_none());
        assert!(bare_target(&the_select("SELECT 1 LIMIT 1").unwrap()).is_none());
    }

    #[test]
    fn foreign_key_actions_spell_out_their_sql() {
        let spelled: Vec<&str> = [
            FkAction::NoAction,
            FkAction::Restrict,
            FkAction::Cascade,
            FkAction::SetNull,
            FkAction::SetDefault,
        ]
        .iter()
        .map(|a| a.sql())
        .collect();
        assert_eq!(
            spelled,
            [
                "NO ACTION",
                "RESTRICT",
                "CASCADE",
                "SET NULL",
                "SET DEFAULT"
            ]
        );
    }

    #[test]
    fn column_edits_emit_only_the_changed_parts() {
        let before = ColumnState {
            data_type: "integer".into(),
            not_null: false,
            default: "0".into(),
            comment: String::new(),
        };
        let base = AlterColumn {
            schema: "sales".into(),
            table: "orders".into(),
            column: "total".into(),
            before: before.clone(),
            after: before.clone(),
            ..Default::default()
        };

        let mut set_default = base.clone();
        set_default.after.default = "5".into();
        let sql = alter_column(&set_default).unwrap();
        assert!(sql.contains("SET DEFAULT 5"), "{sql}");

        let mut drop_default = base.clone();
        drop_default.after.default = String::new();
        assert!(
            alter_column(&drop_default)
                .unwrap()
                .contains("DROP DEFAULT")
        );

        let mut not_null = base.clone();
        not_null.after.not_null = true;
        assert!(alter_column(&not_null).unwrap().contains("SET NOT NULL"));

        let mut nullable = base.clone();
        nullable.before.not_null = true;
        assert!(alter_column(&nullable).unwrap().contains("DROP NOT NULL"));

        // USING is only meaningful when the type changes.
        let mut stray_using = base.clone();
        stray_using.using = "total::numeric".into();
        assert!(alter_column(&stray_using).is_err());

        let mut retyped = base.clone();
        retyped.after.data_type = "numeric".into();
        retyped.using = "total::numeric".into();
        assert!(
            alter_column(&retyped)
                .unwrap()
                .contains("USING total::numeric")
        );

        // Renaming to the same name is not a change.
        let mut same_name = base.clone();
        same_name.after.default = "9".into();
        same_name.rename_to = "total".into();
        let sql = alter_column(&same_name).unwrap();
        assert!(!sql.contains("RENAME"), "{sql}");
    }

    #[test]
    fn views_pick_their_create_statement_from_the_flags() {
        let view = |materialized: bool, or_replace: bool, if_not_exists: bool| CreateView {
            schema: "public".into(),
            name: "v".into(),
            or_replace,
            materialized,
            query: "SELECT 1".into(),
            no_data: false,
            tablespace: String::new(),
            if_not_exists,
        };
        assert!(
            create_view(&view(false, false, false))
                .unwrap()
                .starts_with("CREATE VIEW")
        );
        assert!(
            create_view(&view(false, true, false))
                .unwrap()
                .starts_with("CREATE OR REPLACE VIEW")
        );
        assert!(
            create_view(&view(true, false, true))
                .unwrap()
                .starts_with("CREATE MATERIALIZED VIEW IF NOT EXISTS")
        );
        assert!(
            create_view(&view(true, false, false))
                .unwrap()
                .starts_with("CREATE MATERIALIZED VIEW")
        );
        // A materialized view cannot be replaced in place.
        assert!(create_view(&view(true, true, false)).is_err());
    }

    #[test]
    fn function_bodies_come_from_a_single_as_clause() {
        assert_eq!(
            function_body("CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$SELECT 1$$")
                .as_deref(),
            Some("SELECT 1")
        );
        assert_eq!(
            function_body("CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 2'").as_deref(),
            Some("SELECT 2")
        );
        // C functions name a library and a symbol instead of a body.
        assert_eq!(
            function_body("CREATE FUNCTION f() RETURNS int AS 'lib', 'sym' LANGUAGE c"),
            None
        );
        assert_eq!(function_body("SELECT 1"), None);
        assert_eq!(function_body("CREATE FUNCTION ("), None);
    }
}
