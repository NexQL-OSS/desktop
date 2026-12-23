//! Scripts for server-level objects (tablespaces, publications,
//! subscriptions, foreign data wrappers, foreign servers, user mappings,
//! event triggers) and for collations, text search configurations,
//! aggregates and operators. They open in a tab; nothing here runs.
//!
//! Subscription connection strings and user mapping options can hold
//! passwords: they are never read, and scripts carry placeholders instead.

use nexql_desktop_engine::catalog::{ServerObject, ServerObjectKind, quote_literal};

use crate::ddl::ident;

/// A script for one server object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerObjectScript {
    Create,
    AlterOptions,
    AddTable,
    MoveTablesHere,
    Refresh,
    Enable,
    Disable,
    Rename,
    AlterOwner,
    Comment,
    Drop,
    DropCascade,
}

impl ServerObjectScript {
    pub const ALL: [ServerObjectScript; 12] = [
        Self::Create,
        Self::AlterOptions,
        Self::AddTable,
        Self::MoveTablesHere,
        Self::Refresh,
        Self::Enable,
        Self::Disable,
        Self::Rename,
        Self::AlterOwner,
        Self::Comment,
        Self::Drop,
        Self::DropCascade,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Create => "CREATE script",
            Self::AlterOptions => "Alter options",
            Self::AddTable => "Add a table",
            Self::MoveTablesHere => "Move tables here",
            Self::Refresh => "Refresh publication",
            Self::Enable => "Enable",
            Self::Disable => "Disable",
            Self::Rename => "Rename",
            Self::AlterOwner => "Change owner",
            Self::Comment => "Comment",
            Self::Drop => "Drop",
            Self::DropCascade => "Drop cascade",
        }
    }

    pub fn destructive(self) -> bool {
        matches!(self, Self::Drop | Self::DropCascade)
    }

    /// Whether the script makes sense for `o`.
    pub fn applies(self, o: &ServerObject) -> bool {
        use ServerObjectKind as K;
        if o.built_in {
            return matches!(self, Self::Comment);
        }
        match self {
            Self::Create | Self::Drop => true,
            Self::AlterOptions => matches!(
                o.kind,
                K::ForeignDataWrapper | K::ForeignServer | K::UserMapping
            ),
            Self::AddTable => o.kind == K::Publication && o.parent.is_empty(),
            Self::MoveTablesHere => o.kind == K::Tablespace,
            Self::Refresh => o.kind == K::Subscription,
            Self::Enable => matches!(o.kind, K::Subscription | K::EventTrigger) && !o.enabled,
            Self::Disable => matches!(o.kind, K::Subscription | K::EventTrigger) && o.enabled,
            Self::Rename => !matches!(o.kind, K::UserMapping | K::Operator),
            Self::AlterOwner | Self::Comment => o.kind != K::UserMapping,
            Self::DropCascade => {
                matches!(o.kind, K::ForeignDataWrapper | K::ForeignServer) || o.kind.in_schema()
            }
        }
    }
}

/// The SQL keywords that name the kind.
fn keyword(kind: ServerObjectKind) -> &'static str {
    match kind {
        ServerObjectKind::Tablespace => "TABLESPACE",
        ServerObjectKind::Publication => "PUBLICATION",
        ServerObjectKind::Subscription => "SUBSCRIPTION",
        ServerObjectKind::ForeignDataWrapper => "FOREIGN DATA WRAPPER",
        ServerObjectKind::ForeignServer => "SERVER",
        ServerObjectKind::UserMapping => "USER MAPPING",
        ServerObjectKind::EventTrigger => "EVENT TRIGGER",
        ServerObjectKind::Collation => "COLLATION",
        ServerObjectKind::TextSearchConfig => "TEXT SEARCH CONFIGURATION",
        ServerObjectKind::Aggregate => "AGGREGATE",
        ServerObjectKind::Operator => "OPERATOR",
    }
}

/// `FOR user SERVER server`; the `public` mapping is `FOR PUBLIC`.
fn mapping_target(o: &ServerObject) -> String {
    let user = if o.name == "public" {
        "PUBLIC".to_string()
    } else {
        ident(&o.name)
    };
    format!("FOR {user} SERVER {}", ident(&o.parent))
}

/// `OPTIONS (key 'value', …)` from `key=value` items, or nothing.
fn options(items: &[String], prefix: &str) -> String {
    if items.is_empty() {
        return String::new();
    }
    let list: Vec<String> = items
        .iter()
        .map(|item| {
            let (key, value) = item.split_once('=').unwrap_or((item, ""));
            format!("{prefix}{} {}", ident(key), quote_literal(value))
        })
        .collect();
    format!(" OPTIONS ({})", list.join(", "))
}

/// Parses `sql` and checks it holds `count` statements, so a name cannot
/// smuggle another statement in.
fn checked(sql: String, count: usize) -> Result<String, String> {
    let parsed =
        pg_query::parse(&sql, 0).map_err(|e| format!("The generated SQL does not parse: {e}"))?;
    let found = parsed.protobuf.stmts.len();
    if found == count {
        Ok(sql)
    } else {
        Err(format!(
            "The generated SQL has {found} statements, expected {count}."
        ))
    }
}

fn create(o: &ServerObject) -> String {
    let name = ident(&o.name);
    if !o.definition.is_empty() {
        return o.definition.clone();
    }
    match o.kind {
        ServerObjectKind::Tablespace => {
            let with = if o.detail.is_empty() {
                String::new()
            } else {
                format!(" WITH ({})", o.detail)
            };
            format!(
                "CREATE TABLESPACE {name} OWNER {} LOCATION {}{with};",
                ident(&o.owner),
                quote_literal(&o.parent)
            )
        }
        ServerObjectKind::Publication => {
            let scope = if !o.parent.is_empty() {
                " FOR ALL TABLES".to_string()
            } else if o.items.is_empty() {
                String::new()
            } else {
                // The server already quoted each schema.table.
                format!(" FOR TABLE {}", o.items.join(", "))
            };
            format!(
                "CREATE PUBLICATION {name}{scope} WITH (publish = {});",
                quote_literal(&o.detail)
            )
        }
        ServerObjectKind::Subscription => {
            let publications: Vec<String> = o.items.iter().map(|p| ident(p)).collect();
            format!(
                "-- The connection string is not read from the server; fill it in.\n\
                 CREATE SUBSCRIPTION {name}\n    CONNECTION 'host=… port=5432 dbname=… user=…'\n    \
                 PUBLICATION {}\n    WITH (enabled = {});",
                publications.join(", "),
                o.enabled
            )
        }
        ServerObjectKind::ForeignDataWrapper => {
            let mut sql = format!("CREATE FOREIGN DATA WRAPPER {name}");
            if !o.detail.is_empty() {
                sql.push_str(&format!(" HANDLER {}", o.detail));
            }
            if !o.parent.is_empty() {
                sql.push_str(&format!(" VALIDATOR {}", o.parent));
            }
            format!("{sql}{};", options(&o.items, ""))
        }
        ServerObjectKind::ForeignServer => {
            let detail = if o.detail.is_empty() {
                String::new()
            } else {
                format!(" {}", o.detail)
            };
            format!(
                "CREATE SERVER {name}{detail} FOREIGN DATA WRAPPER {}{};",
                ident(&o.parent),
                options(&o.items, "")
            )
        }
        ServerObjectKind::UserMapping => format!(
            "-- Its options are not read from the server; fill them in.\n\
             CREATE USER MAPPING {} OPTIONS (user '…', password '…');",
            mapping_target(o)
        ),
        ServerObjectKind::EventTrigger => {
            let when = if o.items.is_empty() {
                String::new()
            } else {
                let tags: Vec<String> = o.items.iter().map(|t| quote_literal(t)).collect();
                format!("\n    WHEN TAG IN ({})", tags.join(", "))
            };
            format!(
                "CREATE EVENT TRIGGER {name} ON {}{when}\n    EXECUTE FUNCTION {}();",
                o.parent, o.detail
            )
        }
        // The server writes these; without it there is nothing to rebuild.
        _ => format!(
            "-- The server gave no definition for {} {}.",
            o.kind.label(),
            o.name
        ),
    }
}

/// The script `s` for object `o`.
pub fn server_object_script(s: ServerObjectScript, o: &ServerObject) -> Result<String, String> {
    use ServerObjectScript as S;
    if !s.applies(o) {
        return Err(format!(
            "{} does not apply to {} {}.",
            s.label(),
            o.kind.label(),
            o.name
        ));
    }
    let kw = keyword(o.kind);
    let name = ident(&o.name);
    let target = if o.kind == ServerObjectKind::UserMapping {
        mapping_target(o)
    } else if !o.identity.is_empty() {
        // The server quoted it, e.g. `public.total(integer)`.
        o.identity.clone()
    } else {
        name.clone()
    };
    let (sql, count) = match s {
        S::Create => {
            let mut sql = create(o);
            // A server-built definition may hold several statements.
            let statements = if o.definition.is_empty() {
                1
            } else {
                pg_query::parse(&o.definition, 0)
                    .map_err(|e| format!("The definition does not parse: {e}"))?
                    .protobuf
                    .stmts
                    .len()
            };
            let commented = !o.comment.is_empty() && o.kind != ServerObjectKind::UserMapping;
            if commented {
                sql.push_str(&format!(
                    "\nCOMMENT ON {kw} {target} IS {};",
                    quote_literal(&o.comment)
                ));
            }
            (sql, statements + usize::from(commented))
        }
        S::AlterOptions => {
            let body = if o.items.is_empty() || o.kind == ServerObjectKind::UserMapping {
                " OPTIONS (ADD option_name '…')".to_string()
            } else {
                options(&o.items, "SET ")
            };
            (format!("ALTER {kw} {target}{body};"), 1)
        }
        S::AddTable => (
            format!("ALTER PUBLICATION {name} ADD TABLE public.table_name;"),
            1,
        ),
        S::MoveTablesHere => (
            format!(
                "-- Moves every table of the database in pg_default; it locks and rewrites them.\n\
                 ALTER TABLE ALL IN TABLESPACE pg_default SET TABLESPACE {name};"
            ),
            1,
        ),
        S::Refresh => (format!("ALTER SUBSCRIPTION {name} REFRESH PUBLICATION;"), 1),
        S::Enable => (format!("ALTER {kw} {name} ENABLE;"), 1),
        S::Disable => (format!("ALTER {kw} {name} DISABLE;"), 1),
        S::Rename => (
            format!(
                "ALTER {kw} {target} RENAME TO {};",
                ident(&format!("{}_new", o.name))
            ),
            1,
        ),
        S::AlterOwner => (format!("ALTER {kw} {target} OWNER TO CURRENT_USER;"), 1),
        S::Comment => (
            format!(
                "COMMENT ON {kw} {target} IS {};",
                quote_literal(if o.comment.is_empty() {
                    "…"
                } else {
                    &o.comment
                })
            ),
            1,
        ),
        S::Drop => (format!("DROP {kw} {target};"), 1),
        S::DropCascade => (format!("DROP {kw} {target} CASCADE;"), 1),
    };
    checked(sql, count)
}

/// A template that creates a new object of `kind`.
pub fn new_server_object_script(kind: ServerObjectKind) -> String {
    match kind {
        ServerObjectKind::Tablespace => "-- The directory must exist, be empty and belong to the postgres OS user.\n\
             CREATE TABLESPACE new_tablespace\n    OWNER CURRENT_USER\n    LOCATION '/var/lib/postgresql/tablespaces/new_tablespace';\n"
            .into(),
        ServerObjectKind::Publication => "-- Logical replication needs wal_level = logical.\n\
             CREATE PUBLICATION new_publication\n    FOR TABLE public.table_name\n    WITH (publish = 'insert, update, delete, truncate');\n"
            .into(),
        ServerObjectKind::Subscription => "-- Run on the subscriber. It creates a slot on the publisher unless create_slot = false.\n\
             CREATE SUBSCRIPTION new_subscription\n    CONNECTION 'host=… port=5432 dbname=… user=…'\n    PUBLICATION publication_name\n    WITH (enabled = true, copy_data = true);\n"
            .into(),
        ServerObjectKind::ForeignDataWrapper => "-- Wrappers usually come from an extension, e.g. CREATE EXTENSION postgres_fdw;\n\
             CREATE FOREIGN DATA WRAPPER new_wrapper;\n"
            .into(),
        ServerObjectKind::ForeignServer => "CREATE SERVER new_server\n    FOREIGN DATA WRAPPER postgres_fdw\n    OPTIONS (host '…', port '5432', dbname '…');\n"
            .into(),
        ServerObjectKind::UserMapping => "CREATE USER MAPPING FOR CURRENT_USER\n    SERVER server_name\n    OPTIONS (user '…', password '…');\n"
            .into(),
        ServerObjectKind::EventTrigger => "CREATE OR REPLACE FUNCTION public.log_ddl() RETURNS event_trigger\nLANGUAGE plpgsql AS $$\nBEGIN\n    RAISE NOTICE 'DDL: % %', tg_event, tg_tag;\nEND\n$$;\n\n\
             CREATE EVENT TRIGGER log_ddl ON ddl_command_end\n    EXECUTE FUNCTION public.log_ddl();\n"
            .into(),
        ServerObjectKind::Collation => "-- ICU collations work on every platform; deterministic = false allows case-insensitive ones.\n\
             CREATE COLLATION public.case_insensitive (provider = icu, locale = 'und-u-ks-level2', deterministic = false);\n"
            .into(),
        ServerObjectKind::TextSearchConfig => "CREATE TEXT SEARCH CONFIGURATION public.my_english (COPY = pg_catalog.english);\n\
             ALTER TEXT SEARCH CONFIGURATION public.my_english\n    ALTER MAPPING FOR asciiword, word WITH english_stem;\n"
            .into(),
        ServerObjectKind::Aggregate => "-- The product of a column, as sum() is its total.\n\
             CREATE AGGREGATE public.product(numeric) (SFUNC = numeric_mul, STYPE = numeric, INITCOND = '1');\n"
            .into(),
        ServerObjectKind::Operator => "CREATE FUNCTION public.approx_equal(a float8, b float8) RETURNS boolean\n\
             LANGUAGE sql IMMUTABLE AS $$ SELECT abs(a - b) < 1e-9 $$;\n\n\
             CREATE OPERATOR public.~= (FUNCTION = public.approx_equal, LEFTARG = float8, RIGHTARG = float8, COMMUTATOR = ~=);\n"
            .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(kind: ServerObjectKind, name: &str) -> ServerObject {
        ServerObject {
            kind,
            name: name.into(),
            owner: "nexql".into(),
            parent: String::new(),
            detail: String::new(),
            items: Vec::new(),
            enabled: true,
            built_in: false,
            comment: String::new(),
            schema: String::new(),
            identity: String::new(),
            definition: String::new(),
        }
    }

    #[test]
    fn every_applicable_script_parses_for_every_kind() {
        for kind in ServerObjectKind::ALL {
            let mut o = object(kind, "My Obj");
            match kind {
                ServerObjectKind::Tablespace => o.parent = "/srv/ts".into(),
                ServerObjectKind::Publication => {
                    o.detail = "insert, update".into();
                    o.items = vec!["public.orders".into(), "\"S\".t".into()];
                }
                ServerObjectKind::Subscription => o.items = vec!["pub_a".into()],
                ServerObjectKind::ForeignDataWrapper => {
                    o.detail = "postgres_fdw_handler".into();
                    o.items = vec!["debug=true".into()];
                }
                ServerObjectKind::ForeignServer => {
                    o.parent = "postgres_fdw".into();
                    o.detail = "TYPE 'pg' VERSION '16'".into();
                    o.items = vec!["host=db.local".into(), "port=5432".into()];
                }
                ServerObjectKind::UserMapping => o.parent = "remote".into(),
                ServerObjectKind::EventTrigger => {
                    o.parent = "ddl_command_end".into();
                    o.detail = "public.log_ddl".into();
                    o.items = vec!["CREATE TABLE".into()];
                }
                ServerObjectKind::Collation => {
                    o.identity = "public.\"My Obj\"".into();
                    o.definition =
                        "CREATE COLLATION public.\"My Obj\" (provider = icu, locale = 'und');"
                            .into();
                }
                ServerObjectKind::TextSearchConfig => {
                    o.identity = "public.\"My Obj\"".into();
                    o.definition = "CREATE TEXT SEARCH CONFIGURATION public.\"My Obj\" (PARSER = pg_catalog.\"default\");\n\
                         ALTER TEXT SEARCH CONFIGURATION public.\"My Obj\" ADD MAPPING FOR word WITH simple;"
                        .into();
                }
                ServerObjectKind::Aggregate => {
                    o.identity = "public.\"My Obj\"(numeric)".into();
                    o.definition = "CREATE AGGREGATE public.\"My Obj\"(numeric) (SFUNC = numeric_mul, STYPE = numeric);".into();
                }
                ServerObjectKind::Operator => {
                    o.name = "~=".into();
                    o.identity = "public.~=(double precision, double precision)".into();
                    o.definition = "CREATE OPERATOR public.~= (FUNCTION = public.f, LEFTARG = float8, RIGHTARG = float8);".into();
                }
            }
            o.comment = "it's ours".into();
            for s in ServerObjectScript::ALL {
                if s.applies(&o) {
                    server_object_script(s, &o).unwrap_or_else(|e| panic!("{kind:?} {s:?}: {e}"));
                }
            }
            assert!(!new_server_object_script(kind).is_empty());
            pg_query::parse(&new_server_object_script(kind), 0).unwrap();
        }
    }

    #[test]
    fn create_scripts_rebuild_the_object() {
        let mut ts = object(ServerObjectKind::Tablespace, "fast");
        ts.parent = "/srv/o'k".into();
        ts.detail = "random_page_cost=1.1".into();
        assert_eq!(
            server_object_script(ServerObjectScript::Create, &ts).unwrap(),
            "CREATE TABLESPACE fast OWNER nexql LOCATION '/srv/o''k' WITH (random_page_cost=1.1);"
        );

        let mut srv = object(ServerObjectKind::ForeignServer, "remote");
        srv.parent = "postgres_fdw".into();
        srv.items = vec!["host=db".into()];
        assert_eq!(
            server_object_script(ServerObjectScript::Create, &srv).unwrap(),
            "CREATE SERVER remote FOREIGN DATA WRAPPER postgres_fdw OPTIONS (host 'db');"
        );
        assert_eq!(
            server_object_script(ServerObjectScript::AlterOptions, &srv).unwrap(),
            "ALTER SERVER remote OPTIONS (SET host 'db');"
        );

        let mut map = object(ServerObjectKind::UserMapping, "public");
        map.parent = "remote".into();
        assert_eq!(
            server_object_script(ServerObjectScript::Drop, &map).unwrap(),
            "DROP USER MAPPING FOR PUBLIC SERVER remote;"
        );
        let create = server_object_script(ServerObjectScript::Create, &map).unwrap();
        assert!(create.contains("password '…'"));

        let mut all = object(ServerObjectKind::Publication, "everything");
        all.parent = "all tables".into();
        all.detail = "insert".into();
        assert_eq!(
            server_object_script(ServerObjectScript::Create, &all).unwrap(),
            "CREATE PUBLICATION everything FOR ALL TABLES WITH (publish = 'insert');"
        );
        assert!(!ServerObjectScript::AddTable.applies(&all));
    }

    #[test]
    fn scripts_follow_the_state() {
        let mut sub = object(ServerObjectKind::Subscription, "s");
        assert!(ServerObjectScript::Disable.applies(&sub));
        assert!(!ServerObjectScript::Enable.applies(&sub));
        sub.enabled = false;
        assert_eq!(
            server_object_script(ServerObjectScript::Enable, &sub).unwrap(),
            "ALTER SUBSCRIPTION s ENABLE;"
        );

        let mut builtin = object(ServerObjectKind::Tablespace, "pg_default");
        builtin.built_in = true;
        assert!(server_object_script(ServerObjectScript::Drop, &builtin).is_err());
        assert!(ServerObjectScript::Comment.applies(&builtin));

        // A name with a quote stays one statement.
        let mut agg = object(ServerObjectKind::Aggregate, "total");
        agg.identity = "public.total(integer)".into();
        assert_eq!(
            server_object_script(ServerObjectScript::Drop, &agg).unwrap(),
            "DROP AGGREGATE public.total(integer);"
        );
        assert_eq!(
            server_object_script(ServerObjectScript::Rename, &agg).unwrap(),
            "ALTER AGGREGATE public.total(integer) RENAME TO total_new;"
        );
        let mut op = object(ServerObjectKind::Operator, "~=");
        op.identity = "public.~=(double precision, double precision)".into();
        assert!(!ServerObjectScript::Rename.applies(&op));

        let evil = object(ServerObjectKind::Publication, "x\"; DROP TABLE t; --");
        let sql = server_object_script(ServerObjectScript::Drop, &evil).unwrap();
        assert_eq!(sql, "DROP PUBLICATION \"x\"\"; DROP TABLE t; --\";");
    }
}
