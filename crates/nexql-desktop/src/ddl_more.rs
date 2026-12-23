//! SQL for the domain, rule, event trigger, extension and foreign data
//! dialogs. Built the same way as [`crate::ddl`]: names are quoted, free text
//! is parsed on its own, and the finished script is parsed again before it
//! is returned.

use nexql_desktop_engine::catalog::quote_literal;
use pg_query::NodeEnum;
use pg_query::protobuf::{ConstrType, Token};

use crate::ddl::{data_type, expression, name, optional, qualified, role, split_dotted, verified};

/// A qualified name typed into one field, such as `audit.log_ddl`.
fn dotted(field: &str, raw: &str) -> Result<String, String> {
    match split_dotted(raw).as_slice() {
        [object] => name(field, object),
        [schema, object] => qualified(field, schema, object),
        _ => Err(format!("{field} must be name or schema.name.")),
    }
}

/// Adds `COMMENT ON …` when there is a comment.
fn push_comment(sql: &mut String, kinds: &mut Vec<&str>, target: &str, comment: &str) {
    if let Some(comment) = optional(comment) {
        sql.push_str(&format!(
            "COMMENT ON {target} IS {};\n",
            quote_literal(comment)
        ));
        kinds.push("COMMENT");
    }
}

// ---------------------------------------------------------------- domains

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DomainCheck {
    /// Blank lets PostgreSQL pick a name.
    pub name: String,
    /// A condition on `VALUE`.
    pub condition: String,
}

/// `[CONSTRAINT name] CHECK (condition)` for every filled row.
fn checks(rows: &[DomainCheck]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let n = i + 1;
        let constraint = optional(&row.name);
        if optional(&row.condition).is_none() && constraint.is_none() {
            continue;
        }
        let condition = expression(&format!("Check {n}"), &row.condition)?;
        let prefix = match constraint {
            Some(c) => format!("CONSTRAINT {} ", name(&format!("Check {n} name"), c)?),
            None => String::new(),
        };
        out.push(format!("{prefix}CHECK ({condition})"));
    }
    Ok(out)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateDomain {
    pub schema: String,
    pub name: String,
    pub data_type: String,
    /// `name` or `schema.name`; blank for the type's own.
    pub collation: String,
    pub default: String,
    pub not_null: bool,
    pub checks: Vec<DomainCheck>,
    pub comment: String,
}

pub fn create_domain(spec: &CreateDomain) -> Result<String, String> {
    let domain = qualified("Domain name", &spec.schema, &spec.name)?;
    let mut sql = format!(
        "CREATE DOMAIN {domain} AS {}",
        data_type("Base type", &spec.data_type)?
    );
    if let Some(collation) = optional(&spec.collation) {
        sql.push_str(&format!(
            "\n    COLLATE {}",
            dotted("Collation", collation)?
        ));
    }
    if let Some(default) = optional(&spec.default) {
        sql.push_str(&format!(
            "\n    DEFAULT {}",
            expression("Default", default)?
        ));
    }
    if spec.not_null {
        sql.push_str("\n    NOT NULL");
    }
    for check in checks(&spec.checks)? {
        sql.push_str(&format!("\n    {check}"));
    }
    sql.push_str(";\n");
    let mut kinds = vec!["CREATE DOMAIN"];
    push_comment(
        &mut sql,
        &mut kinds,
        &format!("DOMAIN {domain}"),
        &spec.comment,
    );
    verified(sql, &kinds)
}

/// What a domain is now, read from its `CREATE DOMAIN` statement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DomainState {
    pub data_type: String,
    pub default: String,
    pub not_null: bool,
    /// `(name, CHECK (…))`.
    pub checks: Vec<(String, String)>,
}

/// Reads the server's `CREATE DOMAIN` statement back into its parts.
pub fn domain_state(definition: &str) -> Option<DomainState> {
    let parsed = pg_query::parse(definition, 0).ok()?;
    let [raw] = parsed.protobuf.stmts.as_slice() else {
        return None;
    };
    let NodeEnum::CreateDomainStmt(stmt) = raw.stmt.as_ref()?.node.as_ref()? else {
        return None;
    };
    let body_end = definition.trim_end().trim_end_matches(';').len();
    let constraints: Vec<_> = stmt
        .constraints
        .iter()
        .filter_map(|node| match node.node.as_ref()? {
            NodeEnum::Constraint(c) => Some(c),
            _ => None,
        })
        .collect();
    // Each clause runs up to where the next one starts.
    let mut starts: Vec<usize> = constraints
        .iter()
        .filter_map(|c| usize::try_from(c.location).ok())
        .collect();
    if let Some(collate) = &stmt.coll_clause {
        starts.extend(usize::try_from(collate.location).ok());
    }
    starts.push(body_end);
    starts.sort_unstable();
    let slice = |from: usize| {
        let to = starts.iter().copied().find(|s| *s > from)?;
        definition.get(from..to).map(str::trim)
    };
    let type_start = usize::try_from(stmt.type_name.as_ref()?.location).ok()?;
    let mut state = DomainState {
        data_type: slice(type_start)?.to_string(),
        ..Default::default()
    };
    for c in constraints {
        let text = slice(usize::try_from(c.location).ok()?)?;
        match ConstrType::try_from(c.contype) {
            Ok(ConstrType::ConstrNotnull) => state.not_null = true,
            Ok(ConstrType::ConstrDefault) => {
                // `DEFAULT` is seven letters, whatever their case.
                state.default = text.get(7..)?.trim().to_string();
            }
            Ok(ConstrType::ConstrCheck) => {
                let at = text.to_ascii_uppercase().find("CHECK").unwrap_or(0);
                // A name may itself hold the word, so prefer the last part
                // after the quoted name.
                let after_name = text
                    .find(&c.conname)
                    .map_or(at, |i| i + c.conname.len())
                    .min(text.len());
                let clause = text
                    .get(after_name..)
                    .unwrap_or(text)
                    .trim_start_matches('"')
                    .trim();
                state.checks.push((c.conname.clone(), clause.to_string()));
            }
            _ => {}
        }
    }
    Some(state)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlterDomain {
    pub schema: String,
    pub name: String,
    pub before: DomainState,
    pub default: String,
    pub not_null: bool,
    /// Names of checks to drop.
    pub drop_checks: Vec<String>,
    pub add_checks: Vec<DomainCheck>,
    /// Adds checks without testing the rows already stored.
    pub not_valid: bool,
    pub rename_to: String,
}

/// Writes only what changed. The rename comes last, so every statement
/// before it can use the current name.
pub fn alter_domain(spec: &AlterDomain) -> Result<String, String> {
    let domain = qualified("Domain name", &spec.schema, &spec.name)?;
    let mut sql = String::new();
    let mut kinds = Vec::new();
    let mut change = |clause: String| {
        sql.push_str(&format!("ALTER DOMAIN {domain} {clause};\n"));
        kinds.push("ALTER DOMAIN");
    };
    if spec.default.trim() != spec.before.default.trim() {
        change(match optional(&spec.default) {
            Some(default) => format!("SET DEFAULT {}", expression("Default", default)?),
            None => "DROP DEFAULT".into(),
        });
    }
    if spec.not_null != spec.before.not_null {
        change(format!(
            "{} NOT NULL",
            if spec.not_null { "SET" } else { "DROP" }
        ));
    }
    for check in &spec.drop_checks {
        change(format!("DROP CONSTRAINT {}", name("Check name", check)?));
    }
    for check in checks(&spec.add_checks)? {
        let late = if spec.not_valid { " NOT VALID" } else { "" };
        change(format!("ADD {check}{late}"));
    }
    if let Some(new) = optional(&spec.rename_to)
        && new != spec.name.trim()
    {
        sql.push_str(&format!(
            "ALTER DOMAIN {domain} RENAME TO {};\n",
            name("New name", new)?
        ));
        kinds.push("RENAME");
    }
    if kinds.is_empty() {
        return Err("Nothing to change yet.".into());
    }
    verified(sql, &kinds)
}

// ------------------------------------------------------------------ rules

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RuleEvent {
    #[default]
    Insert,
    Update,
    Delete,
}

impl RuleEvent {
    /// `ON SELECT` is left out: PostgreSQL keeps it for views, which have
    /// their own dialog.
    pub const ALL: [Self; 3] = [Self::Insert, Self::Update, Self::Delete];

    pub fn sql(self) -> &'static str {
        match self {
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateRule {
    pub schema: String,
    pub table: String,
    pub name: String,
    pub or_replace: bool,
    pub event: RuleEvent,
    pub condition: String,
    /// `DO INSTEAD` rather than `DO ALSO`.
    pub instead: bool,
    /// Commands separated by `;`. Blank is `NOTHING`.
    pub action: String,
}

/// Checks the commands a rule runs, and returns them with how many there are.
fn rule_action(raw: &str) -> Result<(String, usize), String> {
    let text = raw.trim().trim_end_matches(';').trim_end();
    let scan = pg_query::scan(text).map_err(|e| format!("Action: {e}"))?;
    let comment = scan.tokens.iter().any(|t| {
        matches!(
            Token::try_from(t.token),
            Ok(Token::SqlComment | Token::CComment)
        )
    });
    if comment {
        return Err("Action cannot contain a comment.".into());
    }
    let parsed = pg_query::parse(text, 0).map_err(|e| format!("Action: {e}"))?;
    let stmts = &parsed.protobuf.stmts;
    let allowed = stmts.iter().all(|raw| {
        matches!(
            raw.stmt.as_ref().and_then(|s| s.node.as_ref()),
            Some(
                NodeEnum::SelectStmt(_)
                    | NodeEnum::InsertStmt(_)
                    | NodeEnum::UpdateStmt(_)
                    | NodeEnum::DeleteStmt(_)
                    | NodeEnum::NotifyStmt(_)
            )
        )
    });
    if !allowed || stmts.is_empty() {
        return Err("A rule runs SELECT, INSERT, UPDATE, DELETE or NOTIFY.".into());
    }
    Ok((text.to_string(), stmts.len()))
}

pub fn create_rule(spec: &CreateRule) -> Result<String, String> {
    let rule = name("Rule name", &spec.name)?;
    let table = qualified("Table", &spec.schema, &spec.table)?;
    let mut sql = format!(
        "CREATE {}RULE {rule} AS\n    ON {} TO {table}\n",
        if spec.or_replace { "OR REPLACE " } else { "" },
        spec.event.sql()
    );
    if let Some(condition) = optional(&spec.condition) {
        sql.push_str(&format!(
            "    WHERE ({})\n",
            expression("WHERE condition", condition)?
        ));
    }
    let (action, count) = match optional(&spec.action) {
        Some(action) => {
            let (text, count) = rule_action(action)?;
            (format!("(\n{text}\n)"), count)
        }
        None => ("NOTHING".to_string(), 0),
    };
    sql.push_str(&format!(
        "    DO {} {action};\n",
        if spec.instead { "INSTEAD" } else { "ALSO" }
    ));
    let sql = verified(sql, &["CREATE RULE"])?;
    // The same commands must come out of the finished rule.
    let parsed = pg_query::parse(&sql, 0).map_err(|e| e.to_string())?;
    let actions = match parsed
        .protobuf
        .stmts
        .first()
        .and_then(|s| s.stmt.as_ref())
        .and_then(|s| s.node.as_ref())
    {
        Some(NodeEnum::RuleStmt(r)) => r.actions.len(),
        _ => 0,
    };
    if actions != count {
        return Err("The action does not fit in a rule.".into());
    }
    Ok(sql)
}

// --------------------------------------------------------- event triggers

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EventTriggerEvent {
    CommandStart,
    #[default]
    CommandEnd,
    SqlDrop,
    TableRewrite,
    Login,
}

impl EventTriggerEvent {
    pub const ALL: [Self; 5] = [
        Self::CommandStart,
        Self::CommandEnd,
        Self::SqlDrop,
        Self::TableRewrite,
        Self::Login,
    ];

    pub fn sql(self) -> &'static str {
        match self {
            Self::CommandStart => "ddl_command_start",
            Self::CommandEnd => "ddl_command_end",
            Self::SqlDrop => "sql_drop",
            Self::TableRewrite => "table_rewrite",
            Self::Login => "login",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateEventTrigger {
    pub name: String,
    pub event: EventTriggerEvent,
    /// Command tags such as `CREATE TABLE`; empty means every command.
    pub tags: Vec<String>,
    /// `name` or `schema.name`; it must return `event_trigger`.
    pub function: String,
    pub comment: String,
}

pub fn create_event_trigger(spec: &CreateEventTrigger) -> Result<String, String> {
    let trigger = name("Event trigger name", &spec.name)?;
    let mut tags = Vec::new();
    for tag in spec.tags.iter().filter_map(|t| optional(t)) {
        if !tag.chars().all(|c| c.is_ascii_alphabetic() || c == ' ') {
            return Err(format!(
                "\"{tag}\" is not a command tag, e.g. CREATE TABLE."
            ));
        }
        tags.push(quote_literal(&tag.to_ascii_uppercase()));
    }
    if spec.event == EventTriggerEvent::Login && !tags.is_empty() {
        return Err("The login event has no command tags.".into());
    }
    let mut sql = format!("CREATE EVENT TRIGGER {trigger} ON {}\n", spec.event.sql());
    if !tags.is_empty() {
        sql.push_str(&format!("    WHEN TAG IN ({})\n", tags.join(", ")));
    }
    sql.push_str(&format!(
        "    EXECUTE FUNCTION {}();\n",
        dotted("Function", &spec.function)?
    ));
    let mut kinds = vec!["CREATE EVENT TRIGGER"];
    push_comment(
        &mut sql,
        &mut kinds,
        &format!("EVENT TRIGGER {trigger}"),
        &spec.comment,
    );
    verified(sql, &kinds)
}

// ------------------------------------------------------------- extensions

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateExtension {
    pub name: String,
    /// Blank: the first schema in the search path.
    pub schema: String,
    /// Blank: the default version.
    pub version: String,
    pub if_not_exists: bool,
    /// Also installs the extensions it needs.
    pub cascade: bool,
}

pub fn create_extension(spec: &CreateExtension) -> Result<String, String> {
    let mut sql = format!(
        "CREATE EXTENSION {}{}",
        if spec.if_not_exists {
            "IF NOT EXISTS "
        } else {
            ""
        },
        name("Extension", &spec.name)?
    );
    if let Some(schema) = optional(&spec.schema) {
        sql.push_str(&format!("\n    SCHEMA {}", name("Schema", schema)?));
    }
    if let Some(version) = optional(&spec.version) {
        sql.push_str(&format!("\n    VERSION {}", quote_literal(version)));
    }
    if spec.cascade {
        sql.push_str("\n    CASCADE");
    }
    sql.push_str(";\n");
    verified(sql, &["CREATE EXTENSION"])
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateExtension {
    pub name: String,
    /// Blank: the default version, unless it only moves to a schema.
    pub version: String,
    /// Moves its objects to this schema.
    pub schema: String,
}

pub fn update_extension(spec: &UpdateExtension) -> Result<String, String> {
    let extension = name("Extension", &spec.name)?;
    let (version, schema) = (optional(&spec.version), optional(&spec.schema));
    let mut sql = String::new();
    let mut kinds = Vec::new();
    if let Some(version) = version {
        sql.push_str(&format!(
            "ALTER EXTENSION {extension} UPDATE TO {};\n",
            quote_literal(version)
        ));
        kinds.push("ALTER EXTENSION");
    } else if schema.is_none() {
        sql.push_str(&format!("ALTER EXTENSION {extension} UPDATE;\n"));
        kinds.push("ALTER EXTENSION");
    }
    if let Some(schema) = schema {
        sql.push_str(&format!(
            "ALTER EXTENSION {extension} SET SCHEMA {};\n",
            name("Schema", schema)?
        ));
        kinds.push("SET SCHEMA");
    }
    verified(sql, &kinds)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DropExtension {
    pub name: String,
    /// Also drops everything that uses it.
    pub cascade: bool,
}

pub fn drop_extension(spec: &DropExtension) -> Result<String, String> {
    verified(
        format!(
            "DROP EXTENSION {}{};\n",
            name("Extension", &spec.name)?,
            if spec.cascade { " CASCADE" } else { "" }
        ),
        &["DROP"],
    )
}

// ----------------------------------------------------------- foreign data

/// One `key 'value'` of an `OPTIONS` list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FdwOption {
    pub key: String,
    pub value: String,
}

/// Whether an option of this name holds a password or a key.
fn is_secret(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "access_key",
    ]
    .iter()
    .any(|s| key.contains(s))
}

/// `(key 'value', …)`, or nothing. Secrets are refused: the SQL is kept with
/// the tab, in the history and in the audit log.
fn options(rows: &[FdwOption]) -> Result<String, String> {
    let mut seen: Vec<String> = Vec::new();
    let mut list = Vec::new();
    for row in rows {
        let key = row.key.trim();
        if key.is_empty() {
            if row.value.trim().is_empty() {
                continue;
            }
            return Err("An option has a value but no name.".into());
        }
        if is_secret(key) {
            return Err(format!(
                "Remove the option {key}: scripts are saved with the tab and in the history, so NexQL keeps passwords and keys out of them."
            ));
        }
        if seen.iter().any(|s| s == key) {
            return Err(format!("The option {key} is there twice."));
        }
        seen.push(key.to_string());
        list.push(format!(
            "{} {}",
            name("Option", key)?,
            quote_literal(&row.value)
        ));
    }
    Ok(if list.is_empty() {
        String::new()
    } else {
        format!("OPTIONS ({})", list.join(", "))
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateServer {
    pub name: String,
    pub wrapper: String,
    pub server_type: String,
    pub version: String,
    pub if_not_exists: bool,
    pub options: Vec<FdwOption>,
    pub comment: String,
}

pub fn create_server(spec: &CreateServer) -> Result<String, String> {
    let server = name("Server name", &spec.name)?;
    let mut sql = format!(
        "CREATE SERVER {}{server}",
        if spec.if_not_exists {
            "IF NOT EXISTS "
        } else {
            ""
        }
    );
    if let Some(kind) = optional(&spec.server_type) {
        sql.push_str(&format!("\n    TYPE {}", quote_literal(kind)));
    }
    if let Some(version) = optional(&spec.version) {
        sql.push_str(&format!("\n    VERSION {}", quote_literal(version)));
    }
    sql.push_str(&format!(
        "\n    FOREIGN DATA WRAPPER {}",
        name("Foreign data wrapper", &spec.wrapper)?
    ));
    let options = options(&spec.options)?;
    if !options.is_empty() {
        sql.push_str(&format!("\n    {options}"));
    }
    sql.push_str(";\n");
    let mut kinds = vec!["CREATE SERVER"];
    push_comment(
        &mut sql,
        &mut kinds,
        &format!("SERVER {server}"),
        &spec.comment,
    );
    verified(sql, &kinds)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateUserMapping {
    /// A role, `CURRENT_USER`, or `PUBLIC` for everyone.
    pub user: String,
    pub server: String,
    pub if_not_exists: bool,
    /// The name to sign in with on the other server.
    pub remote_user: String,
    /// Adds how to set a password, which is never written here.
    pub password: bool,
    pub options: Vec<FdwOption>,
}

/// Running a script stores it verbatim in the tab, the history and the audit
/// log, so a password cannot be part of one. The mapping is created without
/// it, and the script says how to add it where nothing is kept.
pub fn create_user_mapping(spec: &CreateUserMapping) -> Result<String, String> {
    let user = if spec.user.trim().eq_ignore_ascii_case("public") {
        "PUBLIC".to_string()
    } else {
        role("User", &spec.user)?
    };
    let server = name("Server", &spec.server)?;
    // They also go into comments, which end with the line.
    if user.contains(['\n', '\r']) || server.contains(['\n', '\r']) {
        return Err("A name cannot hold a line break here.".into());
    }
    let mut rows = Vec::new();
    if let Some(remote) = optional(&spec.remote_user) {
        rows.push(FdwOption {
            key: "user".into(),
            value: remote.to_string(),
        });
    }
    rows.extend(spec.options.iter().cloned());
    let options = options(&rows)?;
    let mut sql = format!(
        "CREATE USER MAPPING {}FOR {user}\n    SERVER {server}",
        if spec.if_not_exists {
            "IF NOT EXISTS "
        } else {
            ""
        }
    );
    if !options.is_empty() {
        sql.push_str(&format!("\n    {options}"));
    }
    sql.push_str(";\n");
    if spec.password {
        sql.push_str(&format!(
            "-- The password is left out: what runs here is saved with the tab, in the history\n\
             -- and in the audit log. Fill it in and run these two lines in psql instead:\n\
             --   \\set HISTSIZE 0\n\
             --   ALTER USER MAPPING FOR {user} SERVER {server} OPTIONS (ADD password '<password>');\n"
        ));
    }
    verified(sql, &["CREATE USER MAPPING"])
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForeignColumn {
    pub name: String,
    pub data_type: String,
    /// Its name on the other server, when it differs.
    pub remote_name: String,
    pub default: String,
    pub nullable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateForeignTable {
    pub schema: String,
    pub name: String,
    pub server: String,
    pub if_not_exists: bool,
    pub columns: Vec<ForeignColumn>,
    pub options: Vec<FdwOption>,
    pub comment: String,
}

pub fn create_foreign_table(spec: &CreateForeignTable) -> Result<String, String> {
    let table = qualified("Table name", &spec.schema, &spec.name)?;
    let mut columns = Vec::new();
    for column in &spec.columns {
        if optional(&column.name).is_none() && optional(&column.default).is_none() {
            continue;
        }
        let n = columns.len() + 1;
        let mut out = format!(
            "{} {}",
            name(&format!("Column {n} name"), &column.name)?,
            data_type(&format!("Column {n} type"), &column.data_type)?
        );
        if let Some(remote) = optional(&column.remote_name) {
            out.push_str(&format!(" OPTIONS (column_name {})", quote_literal(remote)));
        }
        if let Some(default) = optional(&column.default) {
            out.push_str(&format!(
                " DEFAULT {}",
                expression(&format!("Column {n} default"), default)?
            ));
        }
        if !column.nullable {
            out.push_str(" NOT NULL");
        }
        columns.push(out);
    }
    if columns.is_empty() {
        return Err("Add at least one column.".into());
    }
    let mut sql = format!(
        "CREATE FOREIGN TABLE {}{table} (\n    {}\n)\nSERVER {}",
        if spec.if_not_exists {
            "IF NOT EXISTS "
        } else {
            ""
        },
        columns.join(",\n    "),
        name("Server", &spec.server)?
    );
    let options = options(&spec.options)?;
    if !options.is_empty() {
        sql.push_str(&format!("\n{options}"));
    }
    sql.push_str(";\n");
    let mut kinds = vec!["CREATE FOREIGN TABLE"];
    push_comment(
        &mut sql,
        &mut kinds,
        &format!("FOREIGN TABLE {table}"),
        &spec.comment,
    );
    verified(sql, &kinds)
}

// ---------------------------------------------------------------- refresh

/// Whether running `sql` may have changed the schema, so the diagram and the
/// tree should be read again. Reads, row changes and session commands do not.
pub fn changes_schema(sql: &str) -> bool {
    let Ok(parsed) = pg_query::parse(sql, 0) else {
        return false;
    };
    parsed.protobuf.stmts.iter().any(|raw| {
        let Some(node) = raw.stmt.as_ref().and_then(|s| s.node.as_ref()) else {
            return false;
        };
        !matches!(
            node,
            NodeEnum::SelectStmt(_)
                | NodeEnum::InsertStmt(_)
                | NodeEnum::UpdateStmt(_)
                | NodeEnum::DeleteStmt(_)
                | NodeEnum::MergeStmt(_)
                | NodeEnum::CopyStmt(_)
                | NodeEnum::ExplainStmt(_)
                | NodeEnum::VacuumStmt(_)
                | NodeEnum::TransactionStmt(_)
                | NodeEnum::VariableSetStmt(_)
                | NodeEnum::VariableShowStmt(_)
                | NodeEnum::NotifyStmt(_)
                | NodeEnum::ListenStmt(_)
                | NodeEnum::UnlistenStmt(_)
                | NodeEnum::LockStmt(_)
                | NodeEnum::DiscardStmt(_)
                | NodeEnum::CheckPointStmt(_)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMUGGLED: &str = "x\"; DROP TABLE t; --";

    fn check(name: &str, condition: &str) -> DomainCheck {
        DomainCheck {
            name: name.into(),
            condition: condition.into(),
        }
    }

    fn option(key: &str, value: &str) -> FdwOption {
        FdwOption {
            key: key.into(),
            value: value.into(),
        }
    }

    #[test]
    fn domains_hold_a_default_and_checks() {
        let spec = CreateDomain {
            schema: "public".into(),
            name: "Email".into(),
            data_type: "text".into(),
            collation: "pg_catalog.\"C\"".into(),
            default: "'none'".into(),
            not_null: true,
            checks: vec![check("has_at", "VALUE LIKE '%@%'"), check("", "")],
            comment: "it's mail".into(),
        };
        assert_eq!(
            create_domain(&spec).unwrap(),
            "CREATE DOMAIN public.\"Email\" AS text\n    COLLATE pg_catalog.\"C\"\n    DEFAULT 'none'\n    NOT NULL\n    CONSTRAINT has_at CHECK (VALUE LIKE '%@%');\nCOMMENT ON DOMAIN public.\"Email\" IS 'it''s mail';\n"
        );
        for bad in [
            CreateDomain {
                data_type: "text; DROP TABLE t".into(),
                ..spec.clone()
            },
            CreateDomain {
                default: "1) ; DROP TABLE t; --".into(),
                ..spec.clone()
            },
            CreateDomain {
                checks: vec![check("c", "true); DROP TABLE t; SELECT (1")],
                ..spec.clone()
            },
            // A named check with no condition is unfinished, not skipped.
            CreateDomain {
                checks: vec![check("c", "")],
                ..spec.clone()
            },
        ] {
            assert!(create_domain(&bad).is_err(), "{bad:?}");
        }
        let odd = create_domain(&CreateDomain {
            name: SMUGGLED.into(),
            ..spec
        })
        .unwrap();
        assert!(odd.contains("public.\"x\"\"; DROP TABLE t; --\""), "{odd}");
    }

    #[test]
    fn a_domain_is_read_back_from_its_definition() {
        let state = domain_state(
            "CREATE DOMAIN public.email AS character varying(200) COLLATE pg_catalog.\"C\" DEFAULT 'a'::character varying NOT NULL CONSTRAINT \"Check it\" CHECK (VALUE::text <> ''::text) CONSTRAINT short CHECK (length(VALUE::text) < 100);",
        )
        .unwrap();
        assert_eq!(state.data_type, "character varying(200)");
        assert_eq!(state.default, "'a'::character varying");
        assert!(state.not_null);
        assert_eq!(
            state.checks,
            vec![
                (
                    "Check it".to_string(),
                    "CHECK (VALUE::text <> ''::text)".to_string()
                ),
                (
                    "short".to_string(),
                    "CHECK (length(VALUE::text) < 100)".to_string()
                ),
            ]
        );
        let plain = domain_state("CREATE DOMAIN s.d AS integer;").unwrap();
        assert_eq!(plain.data_type, "integer");
        assert_eq!(plain.default, "");
        assert!(!plain.not_null && plain.checks.is_empty());
        assert!(domain_state("SELECT 1").is_none());
    }

    #[test]
    fn altering_a_domain_writes_only_what_changed() {
        let before = DomainState {
            data_type: "text".into(),
            default: "'a'".into(),
            not_null: true,
            checks: vec![("old".into(), "CHECK (true)".into())],
        };
        let same = AlterDomain {
            schema: "s".into(),
            name: "d".into(),
            default: "'a'".into(),
            not_null: true,
            before,
            ..Default::default()
        };
        assert!(alter_domain(&same).is_err());
        let sql = alter_domain(&AlterDomain {
            default: String::new(),
            not_null: false,
            drop_checks: vec!["old".into()],
            add_checks: vec![check("new", "VALUE <> ''")],
            not_valid: true,
            rename_to: "D2".into(),
            ..same
        })
        .unwrap();
        assert_eq!(
            sql,
            "ALTER DOMAIN s.d DROP DEFAULT;\nALTER DOMAIN s.d DROP NOT NULL;\nALTER DOMAIN s.d DROP CONSTRAINT old;\nALTER DOMAIN s.d ADD CONSTRAINT new CHECK (VALUE <> '') NOT VALID;\nALTER DOMAIN s.d RENAME TO \"D2\";\n"
                .replace("CONSTRAINT new ", &format!("CONSTRAINT {} ", crate::ddl::ident("new")))
        );
    }

    #[test]
    fn rules_hold_only_row_commands() {
        let spec = CreateRule {
            schema: "public".into(),
            table: "orders".into(),
            name: "keep".into(),
            event: RuleEvent::Delete,
            condition: "OLD.status = 'paid'".into(),
            instead: true,
            ..Default::default()
        };
        assert_eq!(
            create_rule(&spec).unwrap(),
            "CREATE RULE keep AS\n    ON DELETE TO public.orders\n    WHERE (OLD.status = 'paid')\n    DO INSTEAD NOTHING;\n"
        );
        let two = create_rule(&CreateRule {
            or_replace: true,
            action: "INSERT INTO log VALUES (OLD.id); NOTIFY orders;".into(),
            ..spec.clone()
        })
        .unwrap();
        assert!(two.starts_with("CREATE OR REPLACE RULE"), "{two}");
        assert!(two.contains("NOTIFY orders\n);"), "{two}");
        for bad in [
            "DROP TABLE orders",
            "DELETE FROM a); DROP TABLE b; SELECT (1",
            "SELECT 1 -- note",
            "nonsense",
        ] {
            let spec = CreateRule {
                action: bad.into(),
                ..spec.clone()
            };
            assert!(create_rule(&spec).is_err(), "{bad}");
        }
    }

    #[test]
    fn event_triggers_filter_by_command_tag() {
        let spec = CreateEventTrigger {
            name: "log_ddl".into(),
            tags: vec!["create table".into(), "DROP TABLE".into()],
            function: "audit.log_ddl".into(),
            ..Default::default()
        };
        assert_eq!(
            create_event_trigger(&spec).unwrap(),
            "CREATE EVENT TRIGGER log_ddl ON ddl_command_end\n    WHEN TAG IN ('CREATE TABLE', 'DROP TABLE')\n    EXECUTE FUNCTION audit.log_ddl();\n"
        );
        for bad in [
            CreateEventTrigger {
                tags: vec!["x') EXECUTE".into()],
                ..spec.clone()
            },
            CreateEventTrigger {
                event: EventTriggerEvent::Login,
                ..spec.clone()
            },
            CreateEventTrigger {
                function: String::new(),
                ..spec.clone()
            },
        ] {
            assert!(create_event_trigger(&bad).is_err(), "{bad:?}");
        }
        for event in EventTriggerEvent::ALL {
            let spec = CreateEventTrigger {
                event,
                tags: Vec::new(),
                ..spec.clone()
            };
            create_event_trigger(&spec).unwrap();
        }
    }

    #[test]
    fn extensions_are_created_updated_and_dropped() {
        assert_eq!(
            create_extension(&CreateExtension {
                name: "uuid-ossp".into(),
                schema: "ext".into(),
                version: "1.1".into(),
                if_not_exists: true,
                cascade: true,
            })
            .unwrap(),
            "CREATE EXTENSION IF NOT EXISTS \"uuid-ossp\"\n    SCHEMA ext\n    VERSION '1.1'\n    CASCADE;\n"
        );
        let update = |version: &str, schema: &str| {
            update_extension(&UpdateExtension {
                name: "hstore".into(),
                version: version.into(),
                schema: schema.into(),
            })
            .unwrap()
        };
        assert_eq!(update("", ""), "ALTER EXTENSION hstore UPDATE;\n");
        assert_eq!(
            update("", "ext"),
            "ALTER EXTENSION hstore SET SCHEMA ext;\n"
        );
        assert_eq!(
            update("1.8", "ext"),
            "ALTER EXTENSION hstore UPDATE TO '1.8';\nALTER EXTENSION hstore SET SCHEMA ext;\n"
        );
        assert_eq!(
            drop_extension(&DropExtension {
                name: SMUGGLED.into(),
                cascade: true
            })
            .unwrap(),
            "DROP EXTENSION \"x\"\"; DROP TABLE t; --\" CASCADE;\n"
        );
    }

    #[test]
    fn servers_and_foreign_tables_carry_their_options() {
        let server = CreateServer {
            name: "remote".into(),
            wrapper: "postgres_fdw".into(),
            server_type: "pg".into(),
            version: "16".into(),
            options: vec![
                option("host", "o'k"),
                option("", ""),
                option("port", "5432"),
            ],
            ..Default::default()
        };
        assert_eq!(
            create_server(&server).unwrap(),
            "CREATE SERVER remote\n    TYPE 'pg'\n    VERSION '16'\n    FOREIGN DATA WRAPPER postgres_fdw\n    OPTIONS (host 'o''k', port '5432');\n"
        );
        for bad in [
            option("password", "hunter2"),
            option("", "value"),
            option("host", "again"),
        ] {
            let mut spec = server.clone();
            spec.options.push(bad.clone());
            let err = create_server(&spec).unwrap_err();
            assert!(!err.contains("hunter2"), "{err}");
        }
        let table = CreateForeignTable {
            schema: "public".into(),
            name: "orders".into(),
            server: "remote".into(),
            columns: vec![
                ForeignColumn {
                    name: "id".into(),
                    data_type: "bigint".into(),
                    remote_name: "order_id".into(),
                    ..Default::default()
                },
                ForeignColumn {
                    name: "note".into(),
                    data_type: "text".into(),
                    default: "'x'".into(),
                    nullable: true,
                    ..Default::default()
                },
            ],
            options: vec![option("table_name", "orders")],
            ..Default::default()
        };
        assert_eq!(
            create_foreign_table(&table).unwrap(),
            "CREATE FOREIGN TABLE public.orders (\n    id bigint OPTIONS (column_name 'order_id') NOT NULL,\n    note text DEFAULT 'x'\n)\nSERVER remote\nOPTIONS (table_name 'orders');\n"
        );
        assert!(
            create_foreign_table(&CreateForeignTable {
                columns: Vec::new(),
                ..table
            })
            .is_err()
        );
    }

    #[test]
    fn a_user_mapping_never_holds_a_password() {
        let spec = CreateUserMapping {
            user: "public".into(),
            server: "remote".into(),
            remote_user: "reader".into(),
            password: true,
            ..Default::default()
        };
        let sql = create_user_mapping(&spec).unwrap();
        assert!(
            sql.starts_with("CREATE USER MAPPING FOR PUBLIC\n    SERVER remote\n"),
            "{sql}"
        );
        assert!(sql.contains("'reader'"));
        // Only in a comment, and only as something to fill in.
        for line in sql.lines().filter(|l| l.contains("password")) {
            assert!(line.starts_with("--"), "{line}");
        }
        assert!(sql.contains("'<password>'"));
        let typed = CreateUserMapping {
            options: vec![option("password", "hunter2")],
            ..spec.clone()
        };
        let err = create_user_mapping(&typed).unwrap_err();
        assert!(!err.contains("hunter2"));
        let broken = CreateUserMapping {
            user: "a\nDROP TABLE t".into(),
            ..spec
        };
        assert!(create_user_mapping(&broken).is_err());
    }

    #[test]
    fn only_schema_changes_ask_for_a_refresh() {
        for sql in [
            "ALTER TABLE a ADD b int",
            "SELECT 1; CREATE TABLE t (id int)",
            "DO $$ BEGIN END $$",
        ] {
            assert!(changes_schema(sql), "{sql}");
        }
        for sql in [
            "SELECT 1",
            "INSERT INTO a VALUES (1)",
            "BEGIN",
            "SET x = 1",
            "not sql",
        ] {
            assert!(!changes_schema(sql), "{sql}");
        }
    }
}
