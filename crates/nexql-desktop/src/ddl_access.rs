//! SQL for the role, trigger, privilege and row security dialogs. Built the
//! same way as [`crate::ddl`]: names are quoted, free text is parsed on its
//! own, and the finished script is parsed again before it is returned.

use nexql_desktop_engine::catalog::quote_literal;

use crate::ddl::{expression, name, optional, qualified, role, single_fragment, verified};

// ------------------------------------------------------------------ roles

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateRole {
    pub name: String,
    pub login: bool,
    pub superuser: bool,
    pub create_db: bool,
    pub create_role: bool,
    pub inherit: bool,
    pub replication: bool,
    pub bypass_rls: bool,
    /// Blank or -1 for no limit.
    pub connection_limit: String,
    /// A timestamp such as `2027-01-01`, or blank.
    pub valid_until: String,
    /// Roles the new role joins.
    pub member_of: Vec<String>,
    pub comment: String,
}

impl Default for CreateRole {
    fn default() -> Self {
        Self {
            name: String::new(),
            login: true,
            superuser: false,
            create_db: false,
            create_role: false,
            inherit: true,
            replication: false,
            bypass_rls: false,
            connection_limit: String::new(),
            valid_until: String::new(),
            member_of: Vec::new(),
            comment: String::new(),
        }
    }
}

/// `CREATE ROLE` with every attribute spelled out. Passwords never go into
/// a script, where they would be saved with the tab and the history: a login
/// role gets a note saying how to set one.
pub fn create_role(spec: &CreateRole) -> Result<String, String> {
    let role_name = name("Role name", &spec.name)?;
    let flag = |on: bool, word: &str| {
        if on {
            word.to_string()
        } else {
            format!("NO{word}")
        }
    };
    let mut options = vec![
        flag(spec.login, "LOGIN"),
        flag(spec.superuser, "SUPERUSER"),
        flag(spec.create_db, "CREATEDB"),
        flag(spec.create_role, "CREATEROLE"),
        flag(spec.inherit, "INHERIT"),
        flag(spec.replication, "REPLICATION"),
        flag(spec.bypass_rls, "BYPASSRLS"),
    ];
    if let Some(limit) = optional(&spec.connection_limit) {
        let n: i32 = limit
            .parse()
            .map_err(|_| format!("Connection limit \"{limit}\" is not a whole number."))?;
        if n < -1 {
            return Err("Connection limit is -1 (no limit) or more.".into());
        }
        options.push(format!("CONNECTION LIMIT {n}"));
    }
    if let Some(until) = optional(&spec.valid_until) {
        options.push(format!("VALID UNTIL {}", quote_literal(until)));
    }
    let members: Vec<String> = spec
        .member_of
        .iter()
        .filter(|r| !r.trim().is_empty())
        .map(|r| name("Member of", r))
        .collect::<Result<_, _>>()?;
    if !members.is_empty() {
        options.push(format!("IN ROLE {}", members.join(", ")));
    }
    let mut sql = String::new();
    if spec.login {
        sql.push_str(&format!(
            "-- Set the password in psql with \\password {role_name}\n-- NexQL does not write passwords into scripts.\n"
        ));
    }
    sql.push_str(&format!(
        "CREATE ROLE {role_name} WITH\n    {};\n",
        options.join("\n    ")
    ));
    let mut kinds = vec!["CREATE ROLE"];
    if let Some(comment) = optional(&spec.comment) {
        sql.push_str(&format!(
            "COMMENT ON ROLE {role_name} IS {};\n",
            quote_literal(comment)
        ));
        kinds.push("COMMENT");
    }
    verified(sql, &kinds)
}

// --------------------------------------------------------------- triggers

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TriggerTiming {
    Before,
    #[default]
    After,
    InsteadOf,
}

impl TriggerTiming {
    pub const ALL: [Self; 3] = [Self::Before, Self::After, Self::InsteadOf];

    pub fn sql(self) -> &'static str {
        match self {
            Self::Before => "BEFORE",
            Self::After => "AFTER",
            Self::InsteadOf => "INSTEAD OF",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TriggerEvent {
    Insert,
    Update,
    Delete,
    Truncate,
}

impl TriggerEvent {
    pub const ALL: [Self; 4] = [Self::Insert, Self::Update, Self::Delete, Self::Truncate];

    pub fn sql(self) -> &'static str {
        match self {
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
            Self::Truncate => "TRUNCATE",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateTrigger {
    pub schema: String,
    pub table: String,
    pub name: String,
    pub timing: TriggerTiming,
    pub events: Vec<TriggerEvent>,
    /// `UPDATE OF` these columns; blank means any column.
    pub update_columns: Vec<String>,
    pub for_each_row: bool,
    pub when: String,
    /// The trigger function, `name` or `schema.name`.
    pub function: String,
    /// Constant arguments passed to the function.
    pub arguments: Vec<String>,
}

pub fn create_trigger(spec: &CreateTrigger) -> Result<String, String> {
    let trigger = name("Trigger name", &spec.name)?;
    let table = qualified("Table", &spec.schema, &spec.table)?;
    let mut events = spec.events.clone();
    events.sort();
    events.dedup();
    if events.is_empty() {
        return Err("Pick at least one event.".into());
    }
    let truncate = events.contains(&TriggerEvent::Truncate);
    if truncate && spec.for_each_row {
        return Err("TRUNCATE triggers run once per statement.".into());
    }
    if spec.timing == TriggerTiming::InsteadOf {
        if !spec.for_each_row {
            return Err("INSTEAD OF triggers run for each row.".into());
        }
        if truncate {
            return Err("INSTEAD OF triggers cannot fire on TRUNCATE.".into());
        }
        if optional(&spec.when).is_some() {
            return Err("INSTEAD OF triggers cannot have a WHEN condition.".into());
        }
    }
    let columns: Vec<String> = spec
        .update_columns
        .iter()
        .filter(|c| !c.trim().is_empty())
        .map(|c| name("Column", c))
        .collect::<Result<_, _>>()?;
    if !columns.is_empty() && !events.contains(&TriggerEvent::Update) {
        return Err("Columns apply to UPDATE: pick the UPDATE event.".into());
    }
    let event_list: Vec<String> = events
        .iter()
        .map(|e| match e {
            TriggerEvent::Update if !columns.is_empty() => {
                format!("UPDATE OF {}", columns.join(", "))
            }
            e => e.sql().to_string(),
        })
        .collect();
    let (fn_schema, fn_name) = match spec.function.trim().split_once('.') {
        Some((s, f)) => (s.to_string(), f.to_string()),
        None => (String::new(), spec.function.trim().to_string()),
    };
    let function = qualified("Trigger function", &fn_schema, &fn_name)?;
    let args: Vec<String> = spec
        .arguments
        .iter()
        .filter(|a| !a.trim().is_empty())
        .map(|a| quote_literal(a.trim()))
        .collect();
    let mut sql = format!(
        "CREATE TRIGGER {trigger}\n    {} {} ON {table}\n    FOR EACH {}\n",
        spec.timing.sql(),
        event_list.join(" OR "),
        if spec.for_each_row {
            "ROW"
        } else {
            "STATEMENT"
        }
    );
    if let Some(when) = optional(&spec.when) {
        sql.push_str(&format!(
            "    WHEN ({})\n",
            expression("WHEN condition", when)?
        ));
    }
    sql.push_str(&format!(
        "    EXECUTE FUNCTION {function}({});\n",
        args.join(", ")
    ));
    verified(sql, &["CREATE TRIGGER"])
}

// ------------------------------------------------------------- privileges

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GrantObject {
    #[default]
    Table,
    /// Every table in the schema.
    AllTables,
    Sequence,
    Function,
    Schema,
}

impl GrantObject {
    pub const ALL: [Self; 5] = [
        Self::Table,
        Self::AllTables,
        Self::Sequence,
        Self::Function,
        Self::Schema,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Table => "Table or view",
            Self::AllTables => "All tables in schema",
            Self::Sequence => "Sequence",
            Self::Function => "Function",
            Self::Schema => "Schema",
        }
    }

    /// The privileges that apply to this kind of object.
    pub fn privileges(self) -> &'static [&'static str] {
        match self {
            Self::Table | Self::AllTables => &[
                "SELECT",
                "INSERT",
                "UPDATE",
                "DELETE",
                "TRUNCATE",
                "REFERENCES",
                "TRIGGER",
            ],
            Self::Sequence => &["USAGE", "SELECT", "UPDATE"],
            Self::Function => &["EXECUTE"],
            Self::Schema => &["USAGE", "CREATE"],
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grant {
    pub object: GrantObject,
    pub schema: String,
    /// The object's name; unused for schemas and all-tables grants.
    pub name: String,
    /// A function's argument list, e.g. `integer, text`.
    pub arguments: String,
    /// Empty grants every privilege.
    pub privileges: Vec<String>,
    /// Roles, or `PUBLIC`.
    pub grantees: Vec<String>,
    pub with_grant_option: bool,
    /// Writes REVOKE instead of GRANT.
    pub revoke: bool,
}

fn grantee(raw: &str) -> Result<String, String> {
    if raw.trim().eq_ignore_ascii_case("public") {
        Ok("PUBLIC".into())
    } else {
        role("Grantee", raw)
    }
}

pub fn grant(spec: &Grant) -> Result<String, String> {
    let allowed = spec.object.privileges();
    let mut privileges = Vec::new();
    for p in &spec.privileges {
        let upper = p.trim().to_ascii_uppercase();
        if !allowed.contains(&upper.as_str()) {
            return Err(format!(
                "{upper} does not apply to a {}.",
                spec.object.label().to_ascii_lowercase()
            ));
        }
        if !privileges.contains(&upper) {
            privileges.push(upper);
        }
    }
    let privileges = if privileges.is_empty() || privileges.len() == allowed.len() {
        "ALL PRIVILEGES".to_string()
    } else {
        privileges.join(", ")
    };
    let target = match spec.object {
        GrantObject::Table => format!("TABLE {}", qualified("Table", &spec.schema, &spec.name)?),
        GrantObject::AllTables => {
            format!("ALL TABLES IN SCHEMA {}", name("Schema", &spec.schema)?)
        }
        GrantObject::Sequence => format!(
            "SEQUENCE {}",
            qualified("Sequence", &spec.schema, &spec.name)?
        ),
        GrantObject::Function => {
            single_fragment("Arguments", &spec.arguments)?;
            format!(
                "FUNCTION {}({})",
                qualified("Function", &spec.schema, &spec.name)?,
                spec.arguments.trim()
            )
        }
        GrantObject::Schema => format!("SCHEMA {}", name("Schema", &spec.schema)?),
    };
    let grantees: Vec<String> = spec
        .grantees
        .iter()
        .filter(|g| !g.trim().is_empty())
        .map(|g| grantee(g))
        .collect::<Result<_, _>>()?;
    if grantees.is_empty() {
        return Err("Name at least one role, or PUBLIC.".into());
    }
    let sql = if spec.revoke {
        format!(
            "REVOKE {}{privileges} ON {target} FROM {};\n",
            if spec.with_grant_option {
                "GRANT OPTION FOR "
            } else {
                ""
            },
            grantees.join(", ")
        )
    } else {
        format!(
            "GRANT {privileges} ON {target} TO {}{};\n",
            grantees.join(", "),
            if spec.with_grant_option {
                " WITH GRANT OPTION"
            } else {
                ""
            }
        )
    };
    verified(sql, &["GRANT"])
}

// ----------------------------------------------------------- row security

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PolicyCommand {
    #[default]
    All,
    Select,
    Insert,
    Update,
    Delete,
}

impl PolicyCommand {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Select,
        Self::Insert,
        Self::Update,
        Self::Delete,
    ];

    pub fn sql(self) -> &'static str {
        match self {
            Self::All => "ALL",
            Self::Select => "SELECT",
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreatePolicy {
    pub schema: String,
    pub table: String,
    pub name: String,
    pub restrictive: bool,
    pub command: PolicyCommand,
    /// Empty applies to every role.
    pub roles: Vec<String>,
    /// Which existing rows are visible.
    pub using: String,
    /// Which new rows are allowed.
    pub with_check: String,
    /// Also turns row level security on for the table.
    pub enable_rls: bool,
}

pub fn create_policy(spec: &CreatePolicy) -> Result<String, String> {
    let policy = name("Policy name", &spec.name)?;
    let table = qualified("Table", &spec.schema, &spec.table)?;
    let using = optional(&spec.using);
    let check = optional(&spec.with_check);
    if spec.command == PolicyCommand::Insert && using.is_some() {
        return Err("An INSERT policy has only a WITH CHECK condition.".into());
    }
    if matches!(spec.command, PolicyCommand::Select | PolicyCommand::Delete) && check.is_some() {
        return Err(format!(
            "A {} policy has only a USING condition.",
            spec.command.sql()
        ));
    }
    if using.is_none() && check.is_none() {
        return Err("Write a USING or a WITH CHECK condition.".into());
    }
    let roles: Vec<String> = spec
        .roles
        .iter()
        .filter(|r| !r.trim().is_empty())
        .map(|r| grantee(r))
        .collect::<Result<_, _>>()?;
    let mut sql = String::new();
    let mut kinds = Vec::new();
    if spec.enable_rls {
        sql.push_str(&format!("ALTER TABLE {table} ENABLE ROW LEVEL SECURITY;\n"));
        kinds.push("ALTER TABLE");
    }
    sql.push_str(&format!(
        "CREATE POLICY {policy} ON {table}\n    AS {}\n    FOR {}\n    TO {}\n",
        if spec.restrictive {
            "RESTRICTIVE"
        } else {
            "PERMISSIVE"
        },
        spec.command.sql(),
        if roles.is_empty() {
            "PUBLIC".to_string()
        } else {
            roles.join(", ")
        }
    ));
    if let Some(using) = using {
        sql.push_str(&format!(
            "    USING ({})\n",
            expression("USING condition", using)?
        ));
    }
    if let Some(check) = check {
        sql.push_str(&format!(
            "    WITH CHECK ({})\n",
            expression("WITH CHECK condition", check)?
        ));
    }
    let end = sql.trim_end().len();
    sql.truncate(end);
    sql.push_str(";\n");
    kinds.push("CREATE POLICY");
    verified(sql, &kinds)
}

// --------------------------------------------------------------- databases

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateDatabase {
    pub name: String,
    /// Blank: the role that runs it.
    pub owner: String,
    /// Blank: `template1`, or `template0` when an encoding or locale is set.
    pub template: String,
    /// Such as `UTF8`; blank for the template's.
    pub encoding: String,
    /// Such as `en_US.UTF-8` or `C`; sets both collation and character type.
    pub locale: String,
    pub tablespace: String,
    /// Blank or -1 for no limit.
    pub connection_limit: String,
    pub is_template: bool,
    pub comment: String,
}

fn connection_limit(raw: &str) -> Result<Option<i32>, String> {
    let Some(limit) = optional(raw) else {
        return Ok(None);
    };
    let n: i32 = limit
        .parse()
        .map_err(|_| format!("Connection limit \"{limit}\" is not a whole number."))?;
    if n < -1 {
        return Err("Connection limit is -1 (no limit) or more.".into());
    }
    Ok(Some(n))
}

/// An encoding name, such as `UTF8` or `LATIN1`.
fn encoding(raw: &str) -> Result<Option<String>, String> {
    let Some(enc) = optional(raw) else {
        return Ok(None);
    };
    if !enc
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!("\"{enc}\" is not an encoding name, e.g. UTF8."));
    }
    Ok(Some(enc.to_ascii_uppercase()))
}

/// `CREATE DATABASE` must run on its own, outside a transaction: the editor
/// runs each statement separately, so the comment follows it.
pub fn create_database(spec: &CreateDatabase) -> Result<String, String> {
    let db = name("Database name", &spec.name)?;
    let encoding = encoding(&spec.encoding)?;
    let locale = optional(&spec.locale);
    let mut options = Vec::new();
    if let Some(owner) = optional(&spec.owner) {
        options.push(format!("OWNER = {}", role("Owner", owner)?));
    }
    let template = match optional(&spec.template) {
        Some(t) => Some(name("Template", t)?),
        // Another encoding or locale needs a template that holds no data
        // in the old one.
        None if encoding.is_some() || locale.is_some() => Some("template0".to_string()),
        None => None,
    };
    if let Some(t) = template {
        options.push(format!("TEMPLATE = {t}"));
    }
    if let Some(enc) = encoding {
        options.push(format!("ENCODING = {}", quote_literal(&enc)));
    }
    if let Some(locale) = locale {
        options.push(format!("LC_COLLATE = {}", quote_literal(locale)));
        options.push(format!("LC_CTYPE = {}", quote_literal(locale)));
    }
    if let Some(ts) = optional(&spec.tablespace) {
        options.push(format!("TABLESPACE = {}", name("Tablespace", ts)?));
    }
    if let Some(n) = connection_limit(&spec.connection_limit)? {
        options.push(format!("CONNECTION LIMIT = {n}"));
    }
    if spec.is_template {
        options.push("IS_TEMPLATE = true".into());
    }
    let mut sql = format!("CREATE DATABASE {db}");
    if !options.is_empty() {
        sql.push_str(&format!("\n    WITH {}", options.join("\n    ")));
    }
    sql.push_str(";\n");
    let mut kinds = vec!["CREATE DATABASE"];
    if let Some(comment) = optional(&spec.comment) {
        sql.push_str(&format!(
            "COMMENT ON DATABASE {db} IS {};\n",
            quote_literal(comment)
        ));
        kinds.push("COMMENT");
    }
    verified(sql, &kinds)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlterDatabase {
    pub name: String,
    pub rename_to: String,
    pub owner: String,
    pub connection_limit: String,
    pub comment: String,
}

pub fn alter_database(spec: &AlterDatabase) -> Result<String, String> {
    let mut db = name("Database name", &spec.name)?;
    let mut sql = String::new();
    let mut kinds = Vec::new();
    if let Some(new) = optional(&spec.rename_to) {
        let new = name("New name", new)?;
        if new != db {
            sql.push_str(
                "-- A database cannot be renamed while anyone, you included, is connected to it.\n",
            );
            sql.push_str(&format!("ALTER DATABASE {db} RENAME TO {new};\n"));
            kinds.push("RENAME");
            db = new;
        }
    }
    if let Some(owner) = optional(&spec.owner) {
        sql.push_str(&format!(
            "ALTER DATABASE {db} OWNER TO {};\n",
            role("Owner", owner)?
        ));
        kinds.push("ALTER OWNER");
    }
    if let Some(n) = connection_limit(&spec.connection_limit)? {
        sql.push_str(&format!("ALTER DATABASE {db} WITH CONNECTION LIMIT {n};\n"));
        kinds.push("ALTER DATABASE");
    }
    if let Some(comment) = optional(&spec.comment) {
        sql.push_str(&format!(
            "COMMENT ON DATABASE {db} IS {};\n",
            quote_literal(comment)
        ));
        kinds.push("COMMENT");
    }
    if kinds.is_empty() {
        return Err("Nothing to change: set a new name, owner, limit or comment.".into());
    }
    verified(sql, &kinds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn databases_pick_template0_for_another_encoding() {
        let sql = create_database(&CreateDatabase {
            name: "Sales EU".into(),
            owner: "app_owner".into(),
            encoding: "utf8".into(),
            locale: "C".into(),
            connection_limit: "50".into(),
            comment: "it's EU data".into(),
            ..Default::default()
        })
        .unwrap();
        assert!(sql.starts_with("CREATE DATABASE \"Sales EU\"\n    WITH OWNER = app_owner"));
        assert!(sql.contains("TEMPLATE = template0"));
        assert!(sql.contains("ENCODING = 'UTF8'"));
        assert!(sql.contains("LC_COLLATE = 'C'"));
        assert!(sql.contains("CONNECTION LIMIT = 50"));
        assert!(sql.contains("IS 'it''s EU data'"));

        let plain = create_database(&CreateDatabase {
            name: "scratch".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(plain, "CREATE DATABASE scratch;\n");

        for bad in [
            CreateDatabase {
                name: String::new(),
                ..Default::default()
            },
            CreateDatabase {
                name: "x".into(),
                encoding: "UTF8; DROP".into(),
                ..Default::default()
            },
            CreateDatabase {
                name: "x".into(),
                connection_limit: "-5".into(),
                ..Default::default()
            },
        ] {
            assert!(create_database(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn database_changes_follow_a_rename() {
        let sql = alter_database(&AlterDatabase {
            name: "shop".into(),
            rename_to: "Shop 2".into(),
            owner: "CURRENT_USER".into(),
            connection_limit: "-1".into(),
            comment: "renamed".into(),
        })
        .unwrap();
        assert!(sql.contains("ALTER DATABASE shop RENAME TO \"Shop 2\";"));
        assert!(sql.contains("ALTER DATABASE \"Shop 2\" OWNER TO CURRENT_USER;"));
        assert!(sql.contains("ALTER DATABASE \"Shop 2\" WITH CONNECTION LIMIT -1;"));
        assert!(
            alter_database(&AlterDatabase {
                name: "shop".into(),
                ..Default::default()
            })
            .is_err()
        );
    }

    #[test]
    fn roles_spell_out_every_attribute_and_never_a_password() {
        let sql = create_role(&CreateRole {
            name: "Report Reader".into(),
            create_db: true,
            connection_limit: "5".into(),
            valid_until: "2027-01-01".into(),
            member_of: vec!["pg_read_all_data".into()],
            comment: "dashboards".into(),
            ..Default::default()
        })
        .unwrap();
        assert!(sql.contains("CREATE ROLE \"Report Reader\" WITH"), "{sql}");
        for part in [
            "LOGIN",
            "NOSUPERUSER",
            "CREATEDB",
            "CONNECTION LIMIT 5",
            "VALID UNTIL '2027-01-01'",
            "IN ROLE pg_read_all_data",
            "COMMENT ON ROLE",
            "\\password",
        ] {
            assert!(sql.contains(part), "{part} missing from {sql}");
        }
        assert!(!sql.contains("PASSWORD '"));
        let group = create_role(&CreateRole {
            name: "staff".into(),
            login: false,
            ..Default::default()
        })
        .unwrap();
        assert!(group.contains("NOLOGIN") && !group.contains("\\password"));
        for bad in ["-2", "lots"] {
            let spec = CreateRole {
                name: "r".into(),
                connection_limit: bad.into(),
                ..Default::default()
            };
            assert!(create_role(&spec).is_err(), "{bad}");
        }
    }

    fn trigger() -> CreateTrigger {
        CreateTrigger {
            schema: "public".into(),
            table: "orders".into(),
            name: "orders_audit".into(),
            timing: TriggerTiming::After,
            events: vec![TriggerEvent::Update, TriggerEvent::Insert],
            update_columns: vec!["status".into()],
            for_each_row: true,
            when: "NEW.status IS DISTINCT FROM 'void'".into(),
            function: "audit.log_change".into(),
            arguments: vec!["orders".into()],
        }
    }

    #[test]
    fn triggers_check_what_postgres_allows() {
        let sql = create_trigger(&trigger()).unwrap();
        assert!(
            sql.contains("AFTER INSERT OR UPDATE OF status ON public.orders"),
            "{sql}"
        );
        assert!(sql.contains("EXECUTE FUNCTION audit.log_change('orders')"));
        type Case = (&'static str, fn(&mut CreateTrigger));
        let cases: [Case; 5] = [
            ("no events", |t| t.events.clear()),
            ("row truncate", |t| t.events = vec![TriggerEvent::Truncate]),
            ("statement instead of", |t| {
                t.timing = TriggerTiming::InsteadOf;
                t.for_each_row = false;
            }),
            ("columns without update", |t| {
                t.events = vec![TriggerEvent::Insert]
            }),
            ("smuggled statement", |t| {
                t.when = "true); DROP TABLE x; (".into()
            }),
        ];
        for (what, change) in cases {
            let mut spec = trigger();
            change(&mut spec);
            assert!(create_trigger(&spec).is_err(), "{what}");
        }
        let mut statement = trigger();
        statement.events = vec![TriggerEvent::Truncate];
        statement.update_columns.clear();
        statement.for_each_row = false;
        statement.when.clear();
        assert!(
            create_trigger(&statement)
                .unwrap()
                .contains("FOR EACH STATEMENT")
        );
    }

    #[test]
    fn grants_and_revokes_name_the_object_and_roles() {
        let base = Grant {
            object: GrantObject::Table,
            schema: "sales".into(),
            name: "orders".into(),
            privileges: vec!["select".into(), "insert".into()],
            grantees: vec!["analyst".into(), "public".into()],
            ..Default::default()
        };
        assert_eq!(
            grant(&base).unwrap(),
            "GRANT SELECT, INSERT ON TABLE sales.orders TO analyst, PUBLIC;\n"
        );
        let revoke = Grant {
            revoke: true,
            with_grant_option: true,
            privileges: Vec::new(),
            ..base.clone()
        };
        assert_eq!(
            grant(&revoke).unwrap(),
            "REVOKE GRANT OPTION FOR ALL PRIVILEGES ON TABLE sales.orders FROM analyst, PUBLIC;\n"
        );
        let all = Grant {
            object: GrantObject::AllTables,
            privileges: vec!["SELECT".into()],
            ..base.clone()
        };
        assert!(
            grant(&all)
                .unwrap()
                .contains("ON ALL TABLES IN SCHEMA sales")
        );
        let function = Grant {
            object: GrantObject::Function,
            name: "total".into(),
            arguments: "amount numeric".into(),
            privileges: vec!["EXECUTE".into()],
            ..base.clone()
        };
        assert!(
            grant(&function)
                .unwrap()
                .contains("ON FUNCTION sales.total(amount numeric)")
        );
        let wrong = Grant {
            object: GrantObject::Schema,
            ..base.clone()
        };
        assert!(grant(&wrong).is_err());
        let nobody = Grant {
            grantees: Vec::new(),
            ..base.clone()
        };
        assert!(grant(&nobody).is_err());
        let smuggled = Grant {
            object: GrantObject::Function,
            arguments: "int); DROP TABLE x; --".into(),
            privileges: vec!["EXECUTE".into()],
            ..base
        };
        assert!(grant(&smuggled).is_err());
    }

    #[test]
    fn policies_hold_the_conditions_their_command_allows() {
        let spec = CreatePolicy {
            schema: "public".into(),
            table: "orders".into(),
            name: "own_rows".into(),
            command: PolicyCommand::Select,
            roles: vec!["analyst".into()],
            using: "customer_id = current_setting('app.customer')::bigint".into(),
            enable_rls: true,
            ..Default::default()
        };
        let sql = create_policy(&spec).unwrap();
        assert!(sql.starts_with("ALTER TABLE public.orders ENABLE ROW LEVEL SECURITY;"));
        assert!(
            sql.contains("FOR SELECT\n    TO analyst\n    USING ("),
            "{sql}"
        );
        let insert_using = CreatePolicy {
            command: PolicyCommand::Insert,
            ..spec.clone()
        };
        assert!(create_policy(&insert_using).is_err());
        let insert = CreatePolicy {
            command: PolicyCommand::Insert,
            using: String::new(),
            with_check: "true".into(),
            roles: Vec::new(),
            enable_rls: false,
            restrictive: true,
            ..spec.clone()
        };
        let sql = create_policy(&insert).unwrap();
        assert!(sql.contains("AS RESTRICTIVE") && sql.contains("TO PUBLIC"));
        assert!(sql.contains("WITH CHECK (true);"), "{sql}");
        let empty = CreatePolicy {
            using: String::new(),
            ..spec
        };
        assert!(create_policy(&empty).is_err());
    }
}
