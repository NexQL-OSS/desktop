//! Ready-to-edit SQL for an object, the way pgAdmin's Scripts and Maintenance
//! menus write it: SELECT, INSERT, UPDATE and DELETE templates, DROP and
//! TRUNCATE, renames, ownership, grants, comments, VACUUM and friends.
//!
//! Pure and GPUI-free. Nothing here runs SQL: every script goes to an editor
//! tab, where the normal access mode, policy and audit checks apply.
//! Destructive scripts start with a comment saying what they do.

use nexql_desktop_engine::ObjectKind;
use nexql_desktop_engine::catalog::{TypeInfo, TypeKind};

use crate::ddl::ident;

/// One column, as far as a script needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptColumn {
    pub name: String,
    pub type_name: String,
    pub not_null: bool,
    pub default: Option<String>,
}

impl ScriptColumn {
    pub fn new(name: &str, type_name: &str) -> Self {
        Self {
            name: name.into(),
            type_name: type_name.into(),
            not_null: false,
            default: None,
        }
    }

    /// Filled in by the server: identity, serial or generated.
    fn server_filled(&self) -> bool {
        self.default
            .as_deref()
            .is_some_and(|d| d.starts_with("nextval(") || d.contains("GENERATED"))
    }
}

/// The object a script is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptTarget {
    pub schema: String,
    pub name: String,
    pub kind: ObjectKind,
    /// Identity arguments of a function or procedure, e.g. `a integer, b text`.
    pub arguments: Option<String>,
    pub columns: Vec<ScriptColumn>,
    /// Primary-key column names, in key order.
    pub primary_key: Vec<String>,
}

impl ScriptTarget {
    pub fn new(schema: &str, name: &str, kind: ObjectKind) -> Self {
        Self {
            schema: schema.into(),
            name: name.into(),
            kind,
            arguments: None,
            columns: Vec::new(),
            primary_key: Vec::new(),
        }
    }

    /// `schema.name`, quoted where needed.
    pub fn qualified(&self) -> String {
        format!("{}.{}", ident(&self.schema), ident(&self.name))
    }

    /// The name with its argument types, as DROP and ALTER FUNCTION need.
    fn signature(&self) -> String {
        format!(
            "{}({})",
            self.qualified(),
            self.arguments.as_deref().unwrap_or("")
        )
    }

    fn is_table(&self) -> bool {
        matches!(
            self.kind,
            ObjectKind::Table | ObjectKind::PartitionedTable | ObjectKind::ForeignTable
        )
    }

    fn is_routine(&self) -> bool {
        matches!(self.kind, ObjectKind::Function | ObjectKind::Procedure)
    }
}

/// The SQL keyword for `kind` in DROP, ALTER and COMMENT ON.
pub fn kind_keyword(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Table | ObjectKind::PartitionedTable => "TABLE",
        ObjectKind::ForeignTable => "FOREIGN TABLE",
        ObjectKind::View => "VIEW",
        ObjectKind::MaterializedView => "MATERIALIZED VIEW",
        ObjectKind::Sequence => "SEQUENCE",
        ObjectKind::Function => "FUNCTION",
        ObjectKind::Procedure => "PROCEDURE",
    }
}

/// Every script the object menus offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Script {
    SelectAll,
    SelectColumns,
    Count,
    Insert,
    Update,
    Delete,
    Drop,
    DropCascade,
    Truncate,
    TruncateCascade,
    Rename,
    SetSchema,
    Owner,
    Comment,
    GrantSelect,
    GrantAll,
    Vacuum,
    VacuumFull,
    VacuumAnalyze,
    Analyze,
    Reindex,
    Cluster,
    Refresh,
    RefreshConcurrently,
    SequenceNext,
    SequenceReset,
    Call,
    AddColumn,
    Lock,
    Stats,
    Size,
    Dependents,
    EnableRls,
    DisableRls,
    CreatePartition,
    AttachPartition,
}

impl Script {
    #[cfg(test)]
    pub const ALL: [Script; 36] = [
        Script::SelectAll,
        Script::SelectColumns,
        Script::Count,
        Script::Insert,
        Script::Update,
        Script::Delete,
        Script::Drop,
        Script::DropCascade,
        Script::Truncate,
        Script::TruncateCascade,
        Script::Rename,
        Script::SetSchema,
        Script::Owner,
        Script::Comment,
        Script::GrantSelect,
        Script::GrantAll,
        Script::Vacuum,
        Script::VacuumFull,
        Script::VacuumAnalyze,
        Script::Analyze,
        Script::Reindex,
        Script::Cluster,
        Script::Refresh,
        Script::RefreshConcurrently,
        Script::SequenceNext,
        Script::SequenceReset,
        Script::Call,
        Script::AddColumn,
        Script::Lock,
        Script::Stats,
        Script::Size,
        Script::Dependents,
        Script::EnableRls,
        Script::DisableRls,
        Script::CreatePartition,
        Script::AttachPartition,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::SelectAll => "SELECT *",
            Self::SelectColumns => "SELECT columns",
            Self::Count => "Count rows",
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
            Self::Drop => "Drop",
            Self::DropCascade => "Drop cascade",
            Self::Truncate => "Truncate",
            Self::TruncateCascade => "Truncate cascade",
            Self::Rename => "Rename",
            Self::SetSchema => "Move to schema",
            Self::Owner => "Change owner",
            Self::Comment => "Comment",
            Self::GrantSelect => "Grant SELECT",
            Self::GrantAll => "Grant all",
            Self::Vacuum => "VACUUM",
            Self::VacuumFull => "VACUUM FULL",
            Self::VacuumAnalyze => "VACUUM ANALYZE",
            Self::Analyze => "ANALYZE",
            Self::Reindex => "REINDEX",
            Self::Cluster => "CLUSTER",
            Self::Refresh => "Refresh",
            Self::RefreshConcurrently => "Refresh concurrently",
            Self::SequenceNext => "Next value",
            Self::SequenceReset => "Reset",
            Self::Call => "Call",
            Self::AddColumn => "Add column",
            Self::Lock => "Lock",
            Self::Stats => "Statistics",
            Self::Size => "Size",
            Self::Dependents => "Dependent objects",
            Self::EnableRls => "Enable row level security",
            Self::DisableRls => "Disable row level security",
            Self::CreatePartition => "Create partition",
            Self::AttachPartition => "Attach partition",
        }
    }

    /// Removes or rewrites data or objects.
    pub fn destructive(self) -> bool {
        matches!(
            self,
            Self::Delete
                | Self::Drop
                | Self::DropCascade
                | Self::Truncate
                | Self::TruncateCascade
                | Self::VacuumFull
                | Self::SequenceReset
        )
    }

    /// Whether the menus offer it for `kind`.
    pub fn applies(self, kind: ObjectKind) -> bool {
        use ObjectKind::*;
        let table = matches!(kind, Table | PartitionedTable | ForeignTable);
        let plain_table = matches!(kind, Table | PartitionedTable);
        let readable = matches!(
            kind,
            Table | PartitionedTable | ForeignTable | View | MaterializedView
        );
        let routine = matches!(kind, Function | Procedure);
        match self {
            Self::SelectAll | Self::SelectColumns | Self::Count | Self::Stats => {
                readable || (self == Self::SelectAll && kind == Sequence)
            }
            Self::Insert | Self::Update | Self::Delete => table || kind == View,
            Self::Drop | Self::DropCascade | Self::Rename | Self::SetSchema | Self::Owner => true,
            Self::Comment => true,
            Self::GrantSelect => !routine,
            Self::GrantAll => true,
            Self::Truncate | Self::TruncateCascade | Self::Lock | Self::AddColumn => table,
            Self::Vacuum | Self::VacuumFull | Self::VacuumAnalyze | Self::Analyze => {
                plain_table || kind == MaterializedView
            }
            Self::Reindex | Self::Cluster => plain_table || kind == MaterializedView,
            Self::Refresh | Self::RefreshConcurrently => kind == MaterializedView,
            Self::SequenceNext | Self::SequenceReset => kind == Sequence,
            Self::Call => routine,
            Self::Size => readable || kind == Sequence,
            Self::Dependents => true,
            Self::EnableRls | Self::DisableRls => plain_table,
            Self::CreatePartition | Self::AttachPartition => kind == PartitionedTable,
        }
    }

    /// A file name for the editor tab.
    pub fn tab_title(self, target: &ScriptTarget) -> String {
        let verb = self
            .label()
            .to_ascii_lowercase()
            .replace(['*', ' '], "_")
            .trim_matches('_')
            .replace("__", "_");
        format!("{}_{verb}.sql", target.name)
    }
}

/// An example value of `type_name` for INSERT and UPDATE templates.
pub fn placeholder(type_name: &str) -> String {
    let t = type_name.to_ascii_lowercase();
    let base = t.split('(').next().unwrap_or(&t).trim();
    if base.ends_with("[]") {
        return "'{}'".into();
    }
    match base {
        "smallint" | "integer" | "bigint" | "int2" | "int4" | "int8" | "real"
        | "double precision" | "numeric" | "decimal" | "float4" | "float8" | "money" | "oid" => {
            "0".into()
        }
        "boolean" | "bool" => "false".into(),
        "date" => "CURRENT_DATE".into(),
        "timestamp without time zone" | "timestamp" => "LOCALTIMESTAMP".into(),
        "timestamp with time zone" | "timestamptz" => "now()".into(),
        "time without time zone" | "time" => "LOCALTIME".into(),
        "time with time zone" | "timetz" => "CURRENT_TIME".into(),
        "interval" => "'0 seconds'".into(),
        "uuid" => "gen_random_uuid()".into(),
        "json" | "jsonb" => "'{}'".into(),
        "bytea" => "'\\x'".into(),
        "inet" | "cidr" => "'127.0.0.1'".into(),
        _ => "''".into(),
    }
}

fn warning(what: &str) -> String {
    format!("-- {what}\n-- Review before running: this cannot be undone.\n")
}

/// The key columns a WHERE clause names: the primary key, or every column
/// when there is none (with a note to narrow it).
fn key_columns(target: &ScriptTarget) -> (Vec<&ScriptColumn>, bool) {
    let pk: Vec<&ScriptColumn> = target
        .primary_key
        .iter()
        .filter_map(|k| target.columns.iter().find(|c| &c.name == k))
        .collect();
    if pk.is_empty() {
        (target.columns.iter().collect(), false)
    } else {
        (pk, true)
    }
}

fn where_clause(target: &ScriptTarget) -> String {
    let (keys, is_pk) = key_columns(target);
    if keys.is_empty() {
        return "WHERE <condition>".into();
    }
    let lines: Vec<String> = keys
        .iter()
        .map(|c| format!("{} = {}", ident(&c.name), placeholder(&c.type_name)))
        .collect();
    let mut out = format!("WHERE {}", lines.join("\n  AND "));
    if !is_pk {
        out = format!("-- No primary key: narrow this to the rows you mean.\n{out}");
    }
    out
}

/// The script `script` for `target`, or a reason it does not apply.
pub fn script(script: Script, target: &ScriptTarget) -> Result<String, String> {
    if !script.applies(target.kind) {
        return Err(format!(
            "{} does not apply to a {}.",
            script.label(),
            target.kind.label()
        ));
    }
    let q = target.qualified();
    let kw = kind_keyword(target.kind);
    let column_list = |indent: &str| -> String {
        if target.columns.is_empty() {
            format!("{indent}*")
        } else {
            target
                .columns
                .iter()
                .map(|c| format!("{indent}{}", ident(&c.name)))
                .collect::<Vec<_>>()
                .join(",\n")
        }
    };
    let literal = |s: &str| format!("'{}'", s.replace('\'', "''"));
    Ok(match script {
        Script::SelectAll if target.kind == ObjectKind::Sequence => {
            format!("SELECT last_value, is_called\nFROM {q};\n")
        }
        Script::SelectAll => format!("SELECT *\nFROM {q}\nLIMIT 100;\n"),
        Script::SelectColumns => {
            format!("SELECT\n{}\nFROM {q}\nLIMIT 100;\n", column_list("  "))
        }
        Script::Count => format!("SELECT count(*)\nFROM {q};\n"),
        Script::Insert => {
            let cols: Vec<&ScriptColumn> = target
                .columns
                .iter()
                .filter(|c| !c.server_filled())
                .collect();
            if cols.is_empty() {
                format!("INSERT INTO {q} DEFAULT VALUES\nRETURNING *;\n")
            } else {
                let names: Vec<String> = cols
                    .iter()
                    .map(|c| format!("  {}", ident(&c.name)))
                    .collect();
                let values: Vec<String> = cols
                    .iter()
                    .map(|c| format!("  {} -- {}", placeholder(&c.type_name), c.type_name))
                    .collect();
                // Comments after the last value would hide the comma rule:
                // put the comma before each comment.
                let values: Vec<String> = values
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        if i + 1 < values.len() {
                            v.replacen(" --", ", --", 1)
                        } else {
                            v.clone()
                        }
                    })
                    .collect();
                format!(
                    "INSERT INTO {q} (\n{}\n) VALUES (\n{}\n)\nRETURNING *;\n",
                    names.join(",\n"),
                    values.join("\n")
                )
            }
        }
        Script::Update => {
            let (keys, is_pk) = key_columns(target);
            let key_names: Vec<&str> = if is_pk {
                keys.iter().map(|c| c.name.as_str()).collect()
            } else {
                Vec::new()
            };
            let sets: Vec<String> = target
                .columns
                .iter()
                .filter(|c| !key_names.contains(&c.name.as_str()) && !c.server_filled())
                .map(|c| format!("  {} = {}", ident(&c.name), placeholder(&c.type_name)))
                .collect();
            let sets = if sets.is_empty() {
                "  <column> = <value>".to_string()
            } else {
                sets.join(",\n")
            };
            format!(
                "UPDATE {q}\nSET\n{sets}\n{}\nRETURNING *;\n",
                where_clause(target)
            )
        }
        Script::Delete => format!(
            "{}DELETE FROM {q}\n{}\nRETURNING *;\n",
            warning(&format!("Deletes rows from {q}.")),
            where_clause(target)
        ),
        Script::Drop | Script::DropCascade => {
            let cascade = if script == Script::DropCascade {
                " CASCADE"
            } else {
                ""
            };
            let name = if target.is_routine() {
                target.signature()
            } else {
                q.clone()
            };
            let note = if cascade.is_empty() {
                format!("Drops {} {name}.", target.kind.label())
            } else {
                format!(
                    "Drops {} {name} and every object that depends on it.",
                    target.kind.label()
                )
            };
            format!("{}DROP {kw} IF EXISTS {name}{cascade};\n", warning(&note))
        }
        Script::Truncate | Script::TruncateCascade => {
            let cascade = if script == Script::TruncateCascade {
                " CASCADE"
            } else {
                ""
            };
            format!(
                "{}TRUNCATE TABLE {q} RESTART IDENTITY{cascade};\n",
                warning(&format!("Empties {q}."))
            )
        }
        Script::Rename => {
            let name = if target.is_routine() {
                target.signature()
            } else {
                q.clone()
            };
            let new = ident(&format!("{}_new", target.name));
            format!("ALTER {kw} {name}\n  RENAME TO {new};\n")
        }
        Script::SetSchema => {
            let name = if target.is_routine() {
                target.signature()
            } else {
                q.clone()
            };
            format!("ALTER {kw} {name}\n  SET SCHEMA public;\n")
        }
        Script::Owner => {
            let name = if target.is_routine() {
                target.signature()
            } else {
                q.clone()
            };
            // Materialized views and sequences take ALTER TABLE ... OWNER as
            // well, but their own keyword reads better.
            format!("ALTER {kw} {name}\n  OWNER TO CURRENT_USER;\n")
        }
        Script::Comment => {
            let name = if target.is_routine() {
                target.signature()
            } else {
                q.clone()
            };
            format!("COMMENT ON {kw} {name}\n  IS {};\n", literal("description"))
        }
        Script::GrantSelect => {
            let on = if target.kind == ObjectKind::Sequence {
                format!("SEQUENCE {q}")
            } else {
                format!("TABLE {q}")
            };
            format!("GRANT SELECT ON {on}\n  TO PUBLIC;\n")
        }
        Script::GrantAll => {
            let on = match target.kind {
                ObjectKind::Sequence => format!("SEQUENCE {q}"),
                ObjectKind::Function => format!("FUNCTION {}", target.signature()),
                ObjectKind::Procedure => format!("PROCEDURE {}", target.signature()),
                _ => format!("TABLE {q}"),
            };
            format!("GRANT ALL ON {on}\n  TO PUBLIC;\n")
        }
        Script::Vacuum => format!("VACUUM (VERBOSE) {q};\n"),
        Script::VacuumFull => format!(
            "{}VACUUM (FULL, VERBOSE) {q};\n",
            "-- Rewrites the table and holds an ACCESS EXCLUSIVE lock until done.\n"
        ),
        Script::VacuumAnalyze => format!("VACUUM (ANALYZE, VERBOSE) {q};\n"),
        Script::Analyze => format!("ANALYZE (VERBOSE) {q};\n"),
        Script::Reindex => format!("REINDEX (VERBOSE) TABLE {q};\n"),
        Script::Cluster => format!(
            "-- Rewrites the table in index order; set the index first:\n\
             -- ALTER TABLE {q} CLUSTER ON <index>;\nCLUSTER (VERBOSE) {q};\n"
        ),
        Script::Refresh => format!("REFRESH MATERIALIZED VIEW {q};\n"),
        Script::RefreshConcurrently => format!(
            "-- Needs a unique index on the view; readers are not blocked.\n\
             REFRESH MATERIALIZED VIEW CONCURRENTLY {q};\n"
        ),
        Script::SequenceNext => format!("SELECT nextval({});\n", literal(&q)),
        Script::SequenceReset => format!(
            "{}ALTER SEQUENCE {q} RESTART;\n",
            warning(&format!("Restarts {q} from its start value."))
        ),
        Script::Call => {
            let args = target
                .arguments
                .as_deref()
                .filter(|a| !a.trim().is_empty())
                .map(|a| {
                    split_args(a)
                        .iter()
                        .map(|arg| {
                            let ty = arg_type(arg);
                            format!("  {} -- {arg}", placeholder(&ty))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let args = args
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    if i + 1 < args.len() {
                        a.replacen(" --", ", --", 1)
                    } else {
                        a.clone()
                    }
                })
                .collect::<Vec<_>>();
            let body = if args.is_empty() {
                "()".to_string()
            } else {
                format!("(\n{}\n)", args.join("\n"))
            };
            if target.kind == ObjectKind::Procedure {
                format!("CALL {q}{body};\n")
            } else {
                format!("SELECT *\nFROM {q}{body};\n")
            }
        }
        Script::AddColumn => {
            format!("ALTER TABLE {q}\n  ADD COLUMN new_column text;\n")
        }
        Script::EnableRls => format!(
            "ALTER TABLE {q}\n  ENABLE ROW LEVEL SECURITY;\n\
             -- Without a policy, only the owner sees rows. Add one with Create policy.\n"
        ),
        Script::DisableRls => format!("ALTER TABLE {q}\n  DISABLE ROW LEVEL SECURITY;\n"),
        Script::CreatePartition => format!(
            "-- Set the bound to match the partition key: FOR VALUES FROM (..) TO (..),\n\
             -- FOR VALUES IN (..), FOR VALUES WITH (MODULUS m, REMAINDER r) or DEFAULT.\n\
             CREATE TABLE {}\n  PARTITION OF {q}\n  DEFAULT;\n",
            ScriptTarget::new(
                &target.schema,
                &format!("{}_part", target.name),
                ObjectKind::Table
            )
            .qualified()
        ),
        Script::AttachPartition => {
            format!("ALTER TABLE {q}\n  ATTACH PARTITION other_table\n  DEFAULT;\n")
        }
        Script::Lock => {
            format!("BEGIN;\nLOCK TABLE {q} IN ACCESS EXCLUSIVE MODE NOWAIT;\n-- ...\nCOMMIT;\n")
        }
        Script::Stats => {
            if target.is_table() || target.kind == ObjectKind::MaterializedView {
                format!(
                    "SELECT relname, n_live_tup, n_dead_tup, seq_scan, idx_scan,\n       \
                     n_tup_ins, n_tup_upd, n_tup_del,\n       \
                     last_vacuum, last_autovacuum, last_analyze, last_autoanalyze\n\
                     FROM pg_catalog.pg_stat_user_tables\n\
                     WHERE relid = {}::regclass;\n",
                    literal(&q)
                )
            } else {
                format!(
                    "SELECT attname, null_frac, n_distinct, most_common_vals\n\
                     FROM pg_catalog.pg_stats\n\
                     WHERE schemaname = {} AND tablename = {};\n",
                    literal(&target.schema),
                    literal(&target.name)
                )
            }
        }
        Script::Size => format!(
            "SELECT pg_size_pretty(pg_total_relation_size({r})) AS total,\n       \
             pg_size_pretty(pg_relation_size({r})) AS data,\n       \
             pg_size_pretty(pg_indexes_size({r})) AS indexes;\n",
            r = format!("{}::regclass", literal(&q))
        ),
        Script::Dependents => {
            let oid = if target.is_routine() {
                format!("{}::regprocedure", literal(&target.signature()))
            } else {
                format!("{}::regclass", literal(&q))
            };
            format!(
                "SELECT pg_catalog.pg_describe_object(d.classid, d.objid, d.objsubid) AS dependent,\n       \
                 d.deptype\n\
                 FROM pg_catalog.pg_depend d\n\
                 WHERE d.refobjid = {oid}\n  \
                 AND d.deptype IN ('n', 'a')\n\
                 ORDER BY 1;\n"
            )
        }
    })
}

/// Splits `a integer, b numeric(10,2)` at the top-level commas.
fn split_args(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for ch in args.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(current.trim().to_string());
                current.clear();
                continue;
            }
            _ => {}
        }
        current.push(ch);
    }
    if !current.trim().is_empty() {
        out.push(current.trim().to_string());
    }
    out
}

/// The type of one argument: `IN a integer` → `integer`.
fn arg_type(arg: &str) -> String {
    let mut words: Vec<&str> = arg.split_whitespace().collect();
    if let Some(first) = words.first()
        && matches!(
            first.to_ascii_uppercase().as_str(),
            "IN" | "OUT" | "INOUT" | "VARIADIC"
        )
    {
        words.remove(0);
    }
    // `name type` or just `type`; types such as `double precision` have
    // spaces, so drop a leading name only when more than one word is left
    // and the first does not start a known multi-word type.
    let multi = ["double", "character", "timestamp", "time", "bit"];
    if words.len() > 1 && !multi.contains(&words[0].to_ascii_lowercase().as_str()) {
        words.remove(0);
    }
    words.join(" ")
}

/// A part of a table shown under it in the explorer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChildKind {
    Column,
    Index,
    Constraint,
    Trigger,
    Policy,
    Partition,
}

impl ChildKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Column => "Columns",
            Self::Index => "Indexes",
            Self::Constraint => "Constraints",
            Self::Trigger => "Triggers",
            Self::Policy => "Policies",
            Self::Partition => "Partitions",
        }
    }
}

/// Scripts for a column, index, constraint or trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildScript {
    Definition,
    Rename,
    Drop,
    DropConcurrently,
    Reindex,
    ClusterOn,
    Validate,
    Enable,
    Disable,
    SetNotNull,
    DropNotNull,
    ChangeType,
    SetDefault,
    Comment,
    DistinctValues,
    SelectRows,
    Detach,
}

impl ChildScript {
    pub fn label(self) -> &'static str {
        match self {
            Self::Definition => "CREATE",
            Self::Rename => "Rename",
            Self::Drop => "Drop",
            Self::DropConcurrently => "Drop concurrently",
            Self::Reindex => "REINDEX",
            Self::ClusterOn => "Cluster on this index",
            Self::Validate => "Validate",
            Self::Enable => "Enable",
            Self::Disable => "Disable",
            Self::SetNotNull => "Set NOT NULL",
            Self::DropNotNull => "Drop NOT NULL",
            Self::ChangeType => "Change type",
            Self::SetDefault => "Set default",
            Self::Comment => "Comment",
            Self::DistinctValues => "Distinct values",
            Self::SelectRows => "SELECT rows",
            Self::Detach => "Detach",
        }
    }

    pub fn destructive(self) -> bool {
        matches!(self, Self::Drop | Self::DropConcurrently)
    }

    /// The scripts offered for `kind`, in menu order.
    pub fn for_kind(kind: ChildKind) -> &'static [ChildScript] {
        use ChildScript::*;
        match kind {
            ChildKind::Column => &[
                DistinctValues,
                Rename,
                ChangeType,
                SetDefault,
                SetNotNull,
                DropNotNull,
                Comment,
                Drop,
            ],
            ChildKind::Index => &[
                Definition,
                Reindex,
                ClusterOn,
                Rename,
                Comment,
                DropConcurrently,
                Drop,
            ],
            ChildKind::Constraint => &[Definition, Validate, Rename, Comment, Drop],
            ChildKind::Trigger => &[Definition, Enable, Disable, Rename, Comment, Drop],
            ChildKind::Policy => &[Definition, Rename, Drop],
            ChildKind::Partition => &[SelectRows, Definition, Detach, Drop],
        }
    }
}

/// Script `script` for child `name` of `table`. `definition` is the
/// server's definition of an index, constraint or trigger, or the type of a
/// column.
pub fn child_script(
    script: ChildScript,
    kind: ChildKind,
    table: &ScriptTarget,
    name: &str,
    definition: &str,
) -> Result<String, String> {
    if !ChildScript::for_kind(kind).contains(&script) {
        return Err(format!("{} does not apply here.", script.label()));
    }
    let t = table.qualified();
    let n = ident(name);
    let in_schema = format!("{}.{n}", ident(&table.schema));
    let new_name = ident(&format!("{name}_new"));
    let literal = "'description'";
    Ok(match (kind, script) {
        (ChildKind::Column, ChildScript::DistinctValues) => format!(
            "SELECT {n}, count(*)\nFROM {t}\nGROUP BY {n}\nORDER BY count(*) DESC\nLIMIT 100;\n"
        ),
        (ChildKind::Column, ChildScript::Rename) => {
            format!("ALTER TABLE {t}\n  RENAME COLUMN {n} TO {new_name};\n")
        }
        (ChildKind::Column, ChildScript::ChangeType) => {
            let ty = if definition.is_empty() {
                "text"
            } else {
                definition
            };
            format!(
                "-- Rewrites the table when the new type is not binary compatible.\n\
                 ALTER TABLE {t}\n  ALTER COLUMN {n} TYPE {ty}\n  USING {n}::{ty};\n"
            )
        }
        (ChildKind::Column, ChildScript::SetDefault) => format!(
            "ALTER TABLE {t}\n  ALTER COLUMN {n} SET DEFAULT {};\n",
            placeholder(definition)
        ),
        (ChildKind::Column, ChildScript::SetNotNull) => {
            format!("ALTER TABLE {t}\n  ALTER COLUMN {n} SET NOT NULL;\n")
        }
        (ChildKind::Column, ChildScript::DropNotNull) => {
            format!("ALTER TABLE {t}\n  ALTER COLUMN {n} DROP NOT NULL;\n")
        }
        (ChildKind::Column, ChildScript::Comment) => {
            format!("COMMENT ON COLUMN {t}.{n}\n  IS {literal};\n")
        }
        (ChildKind::Column, ChildScript::Drop) => format!(
            "{}ALTER TABLE {t}\n  DROP COLUMN {n};\n",
            warning(&format!("Drops column {n} and its data."))
        ),
        (ChildKind::Index, ChildScript::Definition)
        | (ChildKind::Trigger, ChildScript::Definition) => format!("{definition};\n"),
        (ChildKind::Index, ChildScript::Reindex) => {
            format!("REINDEX (VERBOSE) INDEX CONCURRENTLY {in_schema};\n")
        }
        (ChildKind::Index, ChildScript::ClusterOn) => {
            format!("ALTER TABLE {t}\n  CLUSTER ON {n};\nCLUSTER (VERBOSE) {t};\n")
        }
        (ChildKind::Index, ChildScript::Rename) => {
            format!("ALTER INDEX {in_schema}\n  RENAME TO {new_name};\n")
        }
        (ChildKind::Index, ChildScript::Comment) => {
            format!("COMMENT ON INDEX {in_schema}\n  IS {literal};\n")
        }
        (ChildKind::Index, ChildScript::DropConcurrently) => format!(
            "{}DROP INDEX CONCURRENTLY IF EXISTS {in_schema};\n",
            warning(&format!("Drops index {n} without blocking writes."))
        ),
        (ChildKind::Index, ChildScript::Drop) => format!(
            "{}DROP INDEX IF EXISTS {in_schema};\n",
            warning(&format!("Drops index {n}."))
        ),
        (ChildKind::Constraint, ChildScript::Definition) => {
            format!("ALTER TABLE {t}\n  ADD CONSTRAINT {n} {definition};\n")
        }
        (ChildKind::Constraint, ChildScript::Validate) => {
            format!("ALTER TABLE {t}\n  VALIDATE CONSTRAINT {n};\n")
        }
        (ChildKind::Constraint, ChildScript::Rename) => {
            format!("ALTER TABLE {t}\n  RENAME CONSTRAINT {n} TO {new_name};\n")
        }
        (ChildKind::Constraint, ChildScript::Comment) => {
            format!("COMMENT ON CONSTRAINT {n} ON {t}\n  IS {literal};\n")
        }
        (ChildKind::Constraint, ChildScript::Drop) => format!(
            "{}ALTER TABLE {t}\n  DROP CONSTRAINT {n};\n",
            warning(&format!("Drops constraint {n}."))
        ),
        (ChildKind::Trigger, ChildScript::Enable) => {
            format!("ALTER TABLE {t}\n  ENABLE TRIGGER {n};\n")
        }
        (ChildKind::Trigger, ChildScript::Disable) => {
            format!("ALTER TABLE {t}\n  DISABLE TRIGGER {n};\n")
        }
        (ChildKind::Trigger, ChildScript::Rename) => {
            format!("ALTER TRIGGER {n} ON {t}\n  RENAME TO {new_name};\n")
        }
        (ChildKind::Trigger, ChildScript::Comment) => {
            format!("COMMENT ON TRIGGER {n} ON {t}\n  IS {literal};\n")
        }
        (ChildKind::Trigger, ChildScript::Drop) => format!(
            "{}DROP TRIGGER IF EXISTS {n} ON {t};\n",
            warning(&format!("Drops trigger {n}."))
        ),
        (ChildKind::Policy, ChildScript::Definition) => {
            format!("CREATE POLICY {n} ON {t}\n  {definition};\n")
        }
        (ChildKind::Policy, ChildScript::Rename) => {
            format!("ALTER POLICY {n} ON {t}\n  RENAME TO {new_name};\n")
        }
        (ChildKind::Policy, ChildScript::Drop) => format!(
            "{}DROP POLICY IF EXISTS {n} ON {t};\n",
            warning(&format!("Drops policy {n}."))
        ),
        // A partition's name arrives qualified and quoted by the server.
        (ChildKind::Partition, ChildScript::SelectRows) => {
            format!("SELECT *\nFROM {name}\nLIMIT 100;\n")
        }
        (ChildKind::Partition, ChildScript::Definition) => {
            format!("CREATE TABLE {name}\n  PARTITION OF {t}\n  {definition};\n")
        }
        (ChildKind::Partition, ChildScript::Detach) => {
            format!("ALTER TABLE {t}\n  DETACH PARTITION {name};\n")
        }
        (ChildKind::Partition, ChildScript::Drop) => format!(
            "{}DROP TABLE IF EXISTS {name};\n",
            warning(&format!("Drops partition {name} and its rows."))
        ),
        _ => return Err(format!("{} does not apply here.", script.label())),
    })
}

/// Scripts for a schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaScript {
    Drop,
    DropCascade,
    Rename,
    Owner,
    GrantUsage,
    Comment,
    VacuumAnalyze,
    TableSizes,
}

impl SchemaScript {
    pub const ALL: [SchemaScript; 8] = [
        SchemaScript::Drop,
        SchemaScript::DropCascade,
        SchemaScript::Rename,
        SchemaScript::Owner,
        SchemaScript::GrantUsage,
        SchemaScript::Comment,
        SchemaScript::VacuumAnalyze,
        SchemaScript::TableSizes,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Drop => "Drop",
            Self::DropCascade => "Drop cascade",
            Self::Rename => "Rename",
            Self::Owner => "Change owner",
            Self::GrantUsage => "Grant usage",
            Self::Comment => "Comment",
            Self::VacuumAnalyze => "VACUUM ANALYZE every table",
            Self::TableSizes => "Table sizes",
        }
    }

    pub fn destructive(self) -> bool {
        matches!(self, Self::Drop | Self::DropCascade)
    }
}

pub fn schema_script(script: SchemaScript, schema: &str) -> String {
    let s = ident(schema);
    let literal = format!("'{}'", schema.replace('\'', "''"));
    match script {
        SchemaScript::Drop => format!(
            "{}DROP SCHEMA IF EXISTS {s};\n",
            warning(&format!("Drops schema {s} if it is empty."))
        ),
        SchemaScript::DropCascade => format!(
            "{}DROP SCHEMA IF EXISTS {s} CASCADE;\n",
            warning(&format!("Drops schema {s} and everything in it."))
        ),
        SchemaScript::Rename => format!(
            "ALTER SCHEMA {s}\n  RENAME TO {};\n",
            ident(&format!("{schema}_new"))
        ),
        SchemaScript::Owner => format!("ALTER SCHEMA {s}\n  OWNER TO CURRENT_USER;\n"),
        SchemaScript::GrantUsage => format!(
            "GRANT USAGE ON SCHEMA {s} TO PUBLIC;\n\
             GRANT SELECT ON ALL TABLES IN SCHEMA {s} TO PUBLIC;\n\
             ALTER DEFAULT PRIVILEGES IN SCHEMA {s}\n  GRANT SELECT ON TABLES TO PUBLIC;\n"
        ),
        SchemaScript::Comment => format!("COMMENT ON SCHEMA {s}\n  IS 'description';\n"),
        SchemaScript::VacuumAnalyze => format!(
            "-- VACUUM cannot run inside a function; this lists one statement per table.\n\
             SELECT format('VACUUM (ANALYZE) %I.%I;', schemaname, relname)\n\
             FROM pg_catalog.pg_stat_user_tables\n\
             WHERE schemaname = {literal}\n\
             ORDER BY relname;\n"
        ),
        SchemaScript::TableSizes => format!(
            "SELECT c.relname,\n       \
             pg_size_pretty(pg_total_relation_size(c.oid)) AS total,\n       \
             c.reltuples::bigint AS rows_estimate\n\
             FROM pg_catalog.pg_class c\n\
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace\n\
             WHERE n.nspname = {literal} AND c.relkind IN ('r', 'p', 'm')\n\
             ORDER BY pg_total_relation_size(c.oid) DESC;\n"
        ),
    }
}

/// Scripts for the connected database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseScript {
    Overview,
    Sizes,
    Roles,
    Extensions,
    Settings,
    VacuumAnalyze,
    CreateRole,
    CreateExtension,
}

impl DatabaseScript {
    pub const ALL: [DatabaseScript; 8] = [
        DatabaseScript::Overview,
        DatabaseScript::Sizes,
        DatabaseScript::Roles,
        DatabaseScript::Extensions,
        DatabaseScript::Settings,
        DatabaseScript::VacuumAnalyze,
        DatabaseScript::CreateRole,
        DatabaseScript::CreateExtension,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Overview => "Database overview",
            Self::Sizes => "Largest tables",
            Self::Roles => "Roles",
            Self::Extensions => "Extensions",
            Self::Settings => "Changed settings",
            Self::VacuumAnalyze => "VACUUM ANALYZE database",
            Self::CreateRole => "Create role",
            Self::CreateExtension => "Create extension",
        }
    }

    pub fn tab_title(self) -> String {
        format!(
            "{}.sql",
            self.label().to_ascii_lowercase().replace(' ', "_")
        )
    }
}

pub fn database_script(script: DatabaseScript) -> String {
    match script {
        DatabaseScript::Overview => "SELECT current_database() AS database,\n       \
             pg_size_pretty(pg_database_size(current_database())) AS size,\n       \
             current_user AS connected_as,\n       \
             version();\n"
            .into(),
        DatabaseScript::Sizes => "SELECT n.nspname AS schema, c.relname AS name,\n       \
             pg_size_pretty(pg_total_relation_size(c.oid)) AS total,\n       \
             c.reltuples::bigint AS rows_estimate\n\
             FROM pg_catalog.pg_class c\n\
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace\n\
             WHERE c.relkind IN ('r', 'p', 'm')\n  \
             AND n.nspname NOT IN ('pg_catalog', 'information_schema')\n\
             ORDER BY pg_total_relation_size(c.oid) DESC\n\
             LIMIT 50;\n"
            .into(),
        DatabaseScript::Roles => {
            "SELECT rolname, rolsuper, rolcreatedb, rolcreaterole, rolcanlogin,\n       \
             rolconnlimit, rolvaliduntil\n\
             FROM pg_catalog.pg_roles\n\
             WHERE rolname !~ '^pg_'\n\
             ORDER BY rolname;\n"
                .into()
        }
        DatabaseScript::Extensions => {
            "SELECT e.extname, e.extversion, n.nspname AS schema,\n       \
             a.default_version AS available\n\
             FROM pg_catalog.pg_extension e\n\
             JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace\n\
             LEFT JOIN pg_catalog.pg_available_extensions a ON a.name = e.extname\n\
             ORDER BY 1;\n"
                .into()
        }
        DatabaseScript::Settings => "SELECT name, setting, unit, source\n\
             FROM pg_catalog.pg_settings\n\
             WHERE source NOT IN ('default', 'override')\n\
             ORDER BY name;\n"
            .into(),
        DatabaseScript::VacuumAnalyze => "VACUUM (ANALYZE, VERBOSE);\n".into(),
        DatabaseScript::CreateRole => "CREATE ROLE new_role\n  \
             WITH LOGIN\n  \
             PASSWORD NULL -- set with \\password, never in a saved script\n  \
             NOSUPERUSER NOCREATEDB NOCREATEROLE\n  \
             CONNECTION LIMIT -1;\n"
            .into(),
        DatabaseScript::CreateExtension => "-- Available extensions:\n\
             -- SELECT name, default_version, comment FROM pg_available_extensions ORDER BY 1;\n\
             CREATE EXTENSION IF NOT EXISTS pg_stat_statements;\n"
            .into(),
    }
}

/// Scripts for a login or group role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleScript {
    Privileges,
    Members,
    Rename,
    AllowLogin,
    DenyLogin,
    ConnectionLimit,
    ValidUntil,
    GrantMembership,
    RevokeMembership,
    Comment,
    Drop,
}

impl RoleScript {
    pub const ALL: [RoleScript; 11] = [
        RoleScript::Privileges,
        RoleScript::Members,
        RoleScript::Rename,
        RoleScript::AllowLogin,
        RoleScript::DenyLogin,
        RoleScript::ConnectionLimit,
        RoleScript::ValidUntil,
        RoleScript::GrantMembership,
        RoleScript::RevokeMembership,
        RoleScript::Comment,
        RoleScript::Drop,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Privileges => "Table privileges",
            Self::Members => "Members",
            Self::Rename => "Rename",
            Self::AllowLogin => "Allow login",
            Self::DenyLogin => "Deny login",
            Self::ConnectionLimit => "Connection limit",
            Self::ValidUntil => "Valid until",
            Self::GrantMembership => "Grant to another role",
            Self::RevokeMembership => "Revoke from another role",
            Self::Comment => "Comment",
            Self::Drop => "Drop role",
        }
    }

    pub fn destructive(self) -> bool {
        self == Self::Drop
    }

    /// Reads the catalog rather than changing anything.
    pub fn is_report(self) -> bool {
        matches!(self, Self::Privileges | Self::Members)
    }
}

pub fn role_script(script: RoleScript, role: &str) -> String {
    let r = ident(role);
    let literal = format!("'{}'", role.replace('\'', "''"));
    match script {
        RoleScript::Privileges => format!(
            "SELECT table_schema, table_name,\n       \
             string_agg(privilege_type, ', ' ORDER BY privilege_type) AS privileges\n\
             FROM information_schema.role_table_grants\n\
             WHERE grantee = {literal}\n\
             GROUP BY table_schema, table_name\n\
             ORDER BY 1, 2;\n"
        ),
        RoleScript::Members => format!(
            "SELECT m.rolname AS member, r.rolname AS role, a.admin_option\n\
             FROM pg_catalog.pg_auth_members a\n\
             JOIN pg_catalog.pg_roles r ON r.oid = a.roleid\n\
             JOIN pg_catalog.pg_roles m ON m.oid = a.member\n\
             WHERE r.rolname = {literal} OR m.rolname = {literal}\n\
             ORDER BY 1, 2;\n"
        ),
        RoleScript::Rename => format!(
            "ALTER ROLE {r}\n  RENAME TO {};\n",
            ident(&format!("{role}_new"))
        ),
        RoleScript::AllowLogin => format!("ALTER ROLE {r} LOGIN;\n"),
        RoleScript::DenyLogin => format!("ALTER ROLE {r} NOLOGIN;\n"),
        RoleScript::ConnectionLimit => format!("ALTER ROLE {r}\n  CONNECTION LIMIT 10;\n"),
        RoleScript::ValidUntil => format!("ALTER ROLE {r}\n  VALID UNTIL '2030-01-01';\n"),
        RoleScript::GrantMembership => format!("GRANT {r}\n  TO other_role;\n"),
        RoleScript::RevokeMembership => format!("REVOKE {r}\n  FROM other_role;\n"),
        RoleScript::Comment => format!("COMMENT ON ROLE {r}\n  IS 'description';\n"),
        RoleScript::Drop => format!(
            "{}-- Objects it owns must move first, in every database:\n\
             -- REASSIGN OWNED BY {r} TO other_role;\n\
             -- DROP OWNED BY {r};\n\
             DROP ROLE IF EXISTS {r};\n",
            warning(&format!("Drops role {r}."))
        ),
    }
}

/// Scripts for an extension, installed or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionScript {
    Create,
    Update,
    Objects,
    SetSchema,
    Drop,
    DropCascade,
}

impl ExtensionScript {
    pub const ALL: [ExtensionScript; 6] = [
        ExtensionScript::Create,
        ExtensionScript::Update,
        ExtensionScript::Objects,
        ExtensionScript::SetSchema,
        ExtensionScript::Drop,
        ExtensionScript::DropCascade,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Create => "Install",
            Self::Update => "Update to the default version",
            Self::Objects => "Objects it owns",
            Self::SetSchema => "Move to another schema",
            Self::Drop => "Drop",
            Self::DropCascade => "Drop cascade",
        }
    }

    pub fn destructive(self) -> bool {
        matches!(self, Self::Drop | Self::DropCascade)
    }

    /// Whether the script fits an extension that is (or is not) installed.
    pub fn applies(self, installed: bool) -> bool {
        (self == Self::Create) != installed
    }
}

pub fn extension_script(script: ExtensionScript, extension: &str) -> String {
    let e = ident(extension);
    let literal = format!("'{}'", extension.replace('\'', "''"));
    match script {
        ExtensionScript::Create => format!("CREATE EXTENSION IF NOT EXISTS {e};\n"),
        ExtensionScript::Update => format!("ALTER EXTENSION {e} UPDATE;\n"),
        ExtensionScript::Objects => format!(
            "SELECT pg_catalog.pg_describe_object(d.classid, d.objid, d.objsubid) AS object\n\
             FROM pg_catalog.pg_depend d\n\
             JOIN pg_catalog.pg_extension e ON e.oid = d.refobjid\n\
             WHERE d.refclassid = 'pg_catalog.pg_extension'::regclass\n  \
             AND d.deptype = 'e'\n  \
             AND e.extname = {literal}\n\
             ORDER BY 1;\n"
        ),
        ExtensionScript::SetSchema => {
            format!("ALTER EXTENSION {e}\n  SET SCHEMA public;\n")
        }
        ExtensionScript::Drop => format!(
            "{}DROP EXTENSION IF EXISTS {e};\n",
            warning(&format!("Drops extension {e}."))
        ),
        ExtensionScript::DropCascade => format!(
            "{}DROP EXTENSION IF EXISTS {e} CASCADE;\n",
            warning(&format!("Drops extension {e} and everything that uses it."))
        ),
    }
}

/// Scripts for one database of the server, from the Databases group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerDatabaseScript {
    Sessions,
    Settings,
    TerminateSessions,
    AllowConnections,
    DisallowConnections,
    Comment,
    Drop,
    DropForce,
}

impl ServerDatabaseScript {
    pub const ALL: [ServerDatabaseScript; 8] = [
        ServerDatabaseScript::Sessions,
        ServerDatabaseScript::Settings,
        ServerDatabaseScript::TerminateSessions,
        ServerDatabaseScript::AllowConnections,
        ServerDatabaseScript::DisallowConnections,
        ServerDatabaseScript::Comment,
        ServerDatabaseScript::Drop,
        ServerDatabaseScript::DropForce,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Sessions => "Sessions",
            Self::Settings => "Role and database settings",
            Self::TerminateSessions => "Terminate its sessions",
            Self::AllowConnections => "Allow connections",
            Self::DisallowConnections => "Refuse new connections",
            Self::Comment => "Comment",
            Self::Drop => "Drop",
            Self::DropForce => "Drop, ending its sessions",
        }
    }

    pub fn is_report(self) -> bool {
        matches!(self, Self::Sessions | Self::Settings)
    }

    pub fn destructive(self) -> bool {
        matches!(self, Self::TerminateSessions | Self::Drop | Self::DropForce)
    }

    /// Whether it fits a database that does (or does not) take connections.
    pub fn applies(self, allow_connections: bool) -> bool {
        match self {
            Self::AllowConnections => !allow_connections,
            Self::DisallowConnections => allow_connections,
            _ => true,
        }
    }
}

pub fn server_database_script(script: ServerDatabaseScript, database: &str) -> String {
    let d = ident(database);
    let literal = format!("'{}'", database.replace('\'', "''"));
    match script {
        ServerDatabaseScript::Sessions => format!(
            "SELECT pid, usename, application_name, client_addr, state,\n       \
             now() - query_start AS running_for, left(query, 200) AS query\n\
             FROM pg_catalog.pg_stat_activity\n\
             WHERE datname = {literal}\n\
             ORDER BY query_start NULLS LAST;\n"
        ),
        ServerDatabaseScript::Settings => format!(
            "SELECT coalesce(r.rolname, 'every role') AS role, unnest(s.setconfig) AS setting\n\
             FROM pg_catalog.pg_db_role_setting s\n\
             JOIN pg_catalog.pg_database d ON d.oid = s.setdatabase\n\
             LEFT JOIN pg_catalog.pg_roles r ON r.oid = s.setrole\n\
             WHERE d.datname = {literal}\n\
             ORDER BY 1, 2;\n"
        ),
        ServerDatabaseScript::TerminateSessions => format!(
            "{}SELECT pid, pg_catalog.pg_terminate_backend(pid) AS terminated\n\
             FROM pg_catalog.pg_stat_activity\n\
             WHERE datname = {literal}\n  \
             AND pid <> pg_catalog.pg_backend_pid();\n",
            warning(&format!("Ends every other session connected to {d}."))
        ),
        ServerDatabaseScript::AllowConnections => {
            format!("ALTER DATABASE {d} WITH ALLOW_CONNECTIONS true;\n")
        }
        ServerDatabaseScript::DisallowConnections => format!(
            "-- Sessions already connected stay connected.\n\
             ALTER DATABASE {d} WITH ALLOW_CONNECTIONS false;\n"
        ),
        ServerDatabaseScript::Comment => {
            format!("COMMENT ON DATABASE {d} IS 'Describe this database';\n")
        }
        ServerDatabaseScript::Drop => format!(
            "{}-- Run it from another database: nobody may be connected to {d}.\n\
             DROP DATABASE IF EXISTS {d};\n",
            warning(&format!("Drops database {d} and everything in it."))
        ),
        ServerDatabaseScript::DropForce => format!(
            "{}-- PostgreSQL 13 or later. Run it from another database.\n\
             DROP DATABASE IF EXISTS {d} WITH (FORCE);\n",
            warning(&format!(
                "Ends every session on {d}, then drops it and everything in it."
            ))
        ),
    }
}

/// Scripts for a user-defined type: an enum, a domain, a composite or a range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeScript {
    Definition,
    Usage,
    AddValue,
    RenameValue,
    AddCheck,
    Rename,
    Comment,
    Drop,
    DropCascade,
}

impl TypeScript {
    pub const ALL: [TypeScript; 9] = [
        TypeScript::Definition,
        TypeScript::Usage,
        TypeScript::AddValue,
        TypeScript::RenameValue,
        TypeScript::AddCheck,
        TypeScript::Rename,
        TypeScript::Comment,
        TypeScript::Drop,
        TypeScript::DropCascade,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Definition => "CREATE script",
            Self::Usage => "Columns that use it",
            Self::AddValue => "Add a value",
            Self::RenameValue => "Rename a value",
            Self::AddCheck => "Add a CHECK constraint",
            Self::Rename => "Rename",
            Self::Comment => "Comment",
            Self::Drop => "Drop",
            Self::DropCascade => "Drop cascade",
        }
    }

    pub fn destructive(self) -> bool {
        matches!(self, Self::Drop | Self::DropCascade)
    }

    pub fn applies(self, kind: TypeKind) -> bool {
        match self {
            Self::AddValue | Self::RenameValue => kind == TypeKind::Enum,
            Self::AddCheck => kind == TypeKind::Domain,
            _ => true,
        }
    }
}

pub fn type_script(script: TypeScript, info: &TypeInfo) -> String {
    let q = format!("{}.{}", ident(&info.schema), ident(&info.name));
    let noun = if info.kind == TypeKind::Domain {
        "DOMAIN"
    } else {
        "TYPE"
    };
    let literal = |text: &str| format!("'{}'", text.replace('\'', "''"));
    match script {
        TypeScript::Definition => format!("{}\n", info.definition),
        TypeScript::Usage => format!(
            "SELECT c.oid::regclass AS relation, a.attname AS column\n\
             FROM pg_catalog.pg_attribute a\n\
             JOIN pg_catalog.pg_class c ON c.oid = a.attrelid\n\
             WHERE a.atttypid = {}::regtype\n  \
             AND a.attnum > 0\n  \
             AND NOT a.attisdropped\n\
             ORDER BY 1, a.attnum;\n",
            literal(&q)
        ),
        TypeScript::AddValue => {
            let after = info
                .labels
                .last()
                .map(|l| format!(" AFTER {}", literal(l)))
                .unwrap_or_default();
            format!(
                "-- A new value cannot be used in the transaction that adds it.\n\
                 ALTER TYPE {q} ADD VALUE IF NOT EXISTS 'new_value'{after};\n"
            )
        }
        TypeScript::RenameValue => {
            let old = info.labels.first().map(String::as_str).unwrap_or("value");
            format!(
                "ALTER TYPE {q} RENAME VALUE {} TO 'new_value';\n",
                literal(old)
            )
        }
        TypeScript::AddCheck => format!(
            "-- Existing values must pass; add NOT VALID to skip them.\n\
             ALTER DOMAIN {q}\n  ADD CONSTRAINT {} CHECK (VALUE IS NOT NULL);\n",
            ident(&format!("{}_check", info.name))
        ),
        TypeScript::Rename => format!(
            "ALTER {noun} {q} RENAME TO {};\n",
            ident(&format!("{}_new", info.name))
        ),
        TypeScript::Comment => format!("COMMENT ON {noun} {q} IS 'Describe this type';\n"),
        TypeScript::Drop => format!(
            "{}DROP {noun} IF EXISTS {q};\n",
            warning(&format!("Drops {} {q}.", info.kind.label()))
        ),
        TypeScript::DropCascade => format!(
            "{}DROP {noun} IF EXISTS {q} CASCADE;\n",
            warning(&format!(
                "Drops {} {q} and every column and object that uses it.",
                info.kind.label()
            ))
        ),
    }
}

/// A template that creates a new type of this kind in `public`.
pub fn new_type_script(kind: TypeKind) -> String {
    match kind {
        TypeKind::Enum => "CREATE TYPE public.status AS ENUM ('draft', 'active', 'archived');\n",
        TypeKind::Domain => {
            "CREATE DOMAIN public.email AS text\n  NOT NULL\n  CONSTRAINT email_check CHECK (VALUE ~ '^[^@]+@[^@]+$');\n"
        }
        TypeKind::Composite => "CREATE TYPE public.address AS (\n  street text,\n  city text,\n  zip text\n);\n",
        TypeKind::Range => "CREATE TYPE public.price_range AS RANGE (\n  SUBTYPE = numeric\n);\n",
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn orders() -> ScriptTarget {
        let mut t = ScriptTarget::new("public", "orders", ObjectKind::Table);
        t.columns = vec![
            ScriptColumn {
                default: Some("nextval('orders_id_seq'::regclass)".into()),
                not_null: true,
                ..ScriptColumn::new("id", "bigint")
            },
            ScriptColumn::new("customer_id", "bigint"),
            ScriptColumn::new("total", "numeric(10,2)"),
            ScriptColumn::new("Status", "text"),
            ScriptColumn::new("created_at", "timestamp with time zone"),
        ];
        t.primary_key = vec!["id".into()];
        t
    }

    /// Every script that applies parses as PostgreSQL.
    #[test]
    fn every_script_parses() {
        let mut targets = vec![orders()];
        for kind in [
            ObjectKind::PartitionedTable,
            ObjectKind::ForeignTable,
            ObjectKind::View,
            ObjectKind::MaterializedView,
            ObjectKind::Sequence,
        ] {
            let mut t = orders();
            t.kind = kind;
            targets.push(t);
        }
        let mut f = ScriptTarget::new("app", "add tax", ObjectKind::Function);
        f.arguments = Some("amount numeric(10,2), IN rate double precision".into());
        targets.push(f.clone());
        f.kind = ObjectKind::Procedure;
        targets.push(f);
        targets.push(ScriptTarget::new("app", "no_args", ObjectKind::Function));
        let mut checked = 0;
        for t in &targets {
            for s in Script::ALL {
                match script(s, t) {
                    Ok(sql) => {
                        pg_query::parse(&sql, 0)
                            .unwrap_or_else(|e| panic!("{s:?} for {:?}: {e}\n{sql}", t.kind));
                        checked += 1;
                    }
                    Err(_) => assert!(!s.applies(t.kind)),
                }
            }
        }
        assert!(checked > 150, "{checked}");
        for s in SchemaScript::ALL {
            pg_query::parse(&schema_script(s, "Sales Data"), 0).unwrap();
        }
        for s in DatabaseScript::ALL {
            pg_query::parse(&database_script(s), 0).unwrap();
        }
    }

    #[test]
    fn role_and_extension_scripts_parse() {
        for name in ["app_reader", "Report Reader", "o'brien"] {
            for s in RoleScript::ALL {
                let sql = role_script(s, name);
                pg_query::parse(&sql, 0).unwrap_or_else(|e| panic!("{s:?}: {e}\n{sql}"));
                assert_eq!(s.destructive(), sql.contains("cannot be undone"), "{s:?}");
            }
            for s in ExtensionScript::ALL {
                let sql = extension_script(s, name);
                pg_query::parse(&sql, 0).unwrap_or_else(|e| panic!("{s:?}: {e}\n{sql}"));
            }
        }
        assert!(ExtensionScript::Create.applies(false));
        assert!(!ExtensionScript::Create.applies(true));
        assert!(ExtensionScript::Update.applies(true));
        assert!(
            role_script(RoleScript::Drop, "Report Reader")
                .contains("DROP ROLE IF EXISTS \"Report Reader\"")
        );
    }

    #[test]
    fn server_database_scripts_parse() {
        for name in ["shop", "Sales EU", "o'brien"] {
            for s in ServerDatabaseScript::ALL {
                let sql = server_database_script(s, name);
                pg_query::parse(&sql, 0).unwrap_or_else(|e| panic!("{s:?}: {e}\n{sql}"));
                assert_eq!(s.destructive(), sql.contains("cannot be undone"), "{s:?}");
            }
        }
        assert!(ServerDatabaseScript::AllowConnections.applies(false));
        assert!(!ServerDatabaseScript::AllowConnections.applies(true));
        assert!(
            server_database_script(ServerDatabaseScript::Sessions, "o'brien")
                .contains("datname = 'o''brien'")
        );
    }

    #[test]
    fn type_scripts_parse_for_every_kind() {
        let kinds = [
            (
                TypeKind::Enum,
                "CREATE TYPE public.mood AS ENUM ('sad', 'it''s ok');",
            ),
            (
                TypeKind::Domain,
                "CREATE DOMAIN public.mood AS numeric(10,2) NOT NULL CONSTRAINT p CHECK (VALUE >= 0);",
            ),
            (
                TypeKind::Composite,
                "CREATE TYPE public.mood AS (a text, b int);",
            ),
            (
                TypeKind::Range,
                "CREATE TYPE public.mood AS RANGE (SUBTYPE = integer);",
            ),
        ];
        for (kind, definition) in kinds {
            let info = TypeInfo {
                schema: "public".into(),
                name: "mood".into(),
                kind,
                definition: definition.into(),
                labels: vec!["sad".into(), "it's ok".into()],
            };
            for s in TypeScript::ALL.into_iter().filter(|s| s.applies(kind)) {
                let sql = type_script(s, &info);
                pg_query::parse(&sql, 0).unwrap_or_else(|e| panic!("{kind:?} {s:?}: {e}\n{sql}"));
                assert_eq!(s.destructive(), sql.contains("cannot be undone"), "{s:?}");
                let domain = sql.contains("DOMAIN");
                if matches!(s, TypeScript::Rename | TypeScript::Drop) {
                    assert_eq!(domain, kind == TypeKind::Domain, "{kind:?} {s:?}");
                }
            }
        }
        assert!(TypeScript::AddValue.applies(TypeKind::Enum));
        assert!(!TypeScript::AddValue.applies(TypeKind::Domain));
        assert!(TypeScript::AddCheck.applies(TypeKind::Domain));
        for kind in [
            TypeKind::Enum,
            TypeKind::Domain,
            TypeKind::Composite,
            TypeKind::Range,
        ] {
            pg_query::parse(&new_type_script(kind), 0).unwrap();
        }
    }

    #[test]
    fn child_scripts_parse_for_every_part() {
        let t = orders();
        let parts = [
            (ChildKind::Column, "Status", "text"),
            (
                ChildKind::Index,
                "orders_total_idx",
                "CREATE INDEX orders_total_idx ON public.orders USING btree (total)",
            ),
            (
                ChildKind::Constraint,
                "orders_total_check",
                "CHECK ((total >= (0)::numeric))",
            ),
            (
                ChildKind::Trigger,
                "orders_audit",
                "CREATE TRIGGER orders_audit AFTER INSERT ON public.orders \
                 FOR EACH ROW EXECUTE FUNCTION audit()",
            ),
            (
                ChildKind::Policy,
                "own rows",
                "AS PERMISSIVE FOR SELECT TO PUBLIC USING ((owner = CURRENT_USER))",
            ),
            (
                ChildKind::Partition,
                "public.orders_2026",
                "FOR VALUES FROM ('2026-01-01') TO ('2027-01-01')",
            ),
        ];
        for (kind, name, def) in parts {
            for s in ChildScript::for_kind(kind) {
                let sql = child_script(*s, kind, &t, name, def).unwrap();
                pg_query::parse(&sql, 0).unwrap_or_else(|e| panic!("{kind:?} {s:?}: {e}\n{sql}"));
            }
        }
        assert!(child_script(ChildScript::Enable, ChildKind::Index, &t, "i", "").is_err());
        assert_eq!(
            child_script(ChildScript::Rename, ChildKind::Column, &t, "Status", "text").unwrap(),
            "ALTER TABLE public.orders\n  RENAME COLUMN \"Status\" TO \"Status_new\";\n"
        );
    }

    #[test]
    fn row_scripts_use_the_key_and_skip_server_filled_columns() {
        let t = orders();
        let insert = script(Script::Insert, &t).unwrap();
        assert!(!insert.contains("  id"), "{insert}");
        assert!(insert.contains("\"Status\""));
        assert!(insert.contains("now()"));
        let update = script(Script::Update, &t).unwrap();
        assert!(update.contains("WHERE id = 0"), "{update}");
        assert!(!update.contains("  id ="));
        let delete = script(Script::Delete, &t).unwrap();
        assert!(delete.starts_with("-- Deletes rows"));
        assert!(delete.contains("WHERE id = 0"));

        // Without a key, every column is named and the script says so.
        let mut nokey = orders();
        nokey.primary_key.clear();
        let delete = script(Script::Delete, &nokey).unwrap();
        assert!(delete.contains("No primary key"));
        assert!(delete.contains("AND total = 0"));
    }

    #[test]
    fn routines_are_named_with_their_arguments() {
        let mut f = ScriptTarget::new("app", "add_tax", ObjectKind::Function);
        f.arguments = Some("amount numeric, rate numeric".into());
        assert_eq!(
            script(Script::Drop, &f).unwrap().lines().last().unwrap(),
            "DROP FUNCTION IF EXISTS app.add_tax(amount numeric, rate numeric);"
        );
        let call = script(Script::Call, &f).unwrap();
        assert!(call.starts_with("SELECT *\nFROM app.add_tax(\n  0, -- amount numeric"));
        f.kind = ObjectKind::Procedure;
        assert!(
            script(Script::Call, &f)
                .unwrap()
                .starts_with("CALL app.add_tax(")
        );
    }

    #[test]
    fn scripts_only_offer_what_fits() {
        assert!(Script::Refresh.applies(ObjectKind::MaterializedView));
        assert!(!Script::Refresh.applies(ObjectKind::Table));
        assert!(!Script::Truncate.applies(ObjectKind::View));
        assert!(Script::SequenceReset.applies(ObjectKind::Sequence));
        assert!(
            script(
                Script::Truncate,
                &ScriptTarget::new("a", "v", ObjectKind::View)
            )
            .is_err()
        );
        assert!(Script::Drop.destructive() && !Script::SelectAll.destructive());
        assert_eq!(Script::SelectAll.tab_title(&orders()), "orders_select.sql");
        assert_eq!(placeholder("integer[]"), "'{}'");
        assert_eq!(placeholder("character varying(20)"), "''");
    }

    #[test]
    fn every_menu_entry_has_a_label_and_its_flags() {
        for s in Script::ALL {
            assert!(!s.label().is_empty(), "{s:?}");
            let _ = s.destructive();
        }
        assert!(Script::DropCascade.destructive() && Script::Truncate.destructive());
        assert!(!Script::Count.destructive() && !Script::Stats.destructive());
        assert!(Script::Refresh.applies(ObjectKind::MaterializedView));
        assert!(Script::AddColumn.applies(ObjectKind::Table));
        assert!(Script::Call.applies(ObjectKind::Procedure));
        assert!(!Script::Call.applies(ObjectKind::Table));
        assert!(Script::EnableRls.applies(ObjectKind::Table));
        assert!(Script::CreatePartition.applies(ObjectKind::PartitionedTable));
        assert!(!Script::CreatePartition.applies(ObjectKind::Table));

        for s in SchemaScript::ALL {
            assert!(!s.label().is_empty(), "{s:?}");
            let _ = s.destructive();
            pg_query::parse(&schema_script(s, "public"), 0).unwrap();
        }
        assert!(SchemaScript::Drop.destructive() && SchemaScript::DropCascade.destructive());
        assert!(!SchemaScript::TableSizes.destructive());

        for s in DatabaseScript::ALL {
            assert!(!s.label().is_empty() && !s.tab_title().is_empty(), "{s:?}");
        }

        for s in RoleScript::ALL {
            assert!(!s.label().is_empty(), "{s:?}");
            let _ = (s.destructive(), s.is_report());
        }
        assert!(RoleScript::Privileges.is_report() && RoleScript::Members.is_report());
        assert!(RoleScript::Drop.destructive() && !RoleScript::Rename.destructive());

        for s in ExtensionScript::ALL {
            assert!(!s.label().is_empty(), "{s:?}");
            let _ = s.destructive();
        }
        assert!(ExtensionScript::Create.applies(false));
        assert!(!ExtensionScript::Create.applies(true));
        assert!(ExtensionScript::Drop.applies(true) && !ExtensionScript::Drop.applies(false));
        assert!(ExtensionScript::DropCascade.destructive());

        for s in ServerDatabaseScript::ALL {
            assert!(!s.label().is_empty(), "{s:?}");
            let _ = (s.is_report(), s.destructive());
        }
        assert!(ServerDatabaseScript::Sessions.is_report());
        assert!(ServerDatabaseScript::DropForce.destructive());
        assert!(ServerDatabaseScript::AllowConnections.applies(false));
        assert!(!ServerDatabaseScript::AllowConnections.applies(true));
        assert!(ServerDatabaseScript::DisallowConnections.applies(true));

        for s in TypeScript::ALL {
            assert!(!s.label().is_empty(), "{s:?}");
            let _ = s.destructive();
        }
        assert!(TypeScript::Drop.destructive() && TypeScript::DropCascade.destructive());
        assert!(TypeScript::AddValue.applies(TypeKind::Enum));
        assert!(!TypeScript::AddValue.applies(TypeKind::Domain));
        assert!(TypeScript::AddCheck.applies(TypeKind::Domain));
        assert!(!TypeScript::AddCheck.applies(TypeKind::Enum));
        assert!(TypeScript::Comment.applies(TypeKind::Range));
    }

    #[test]
    fn child_kinds_and_child_scripts_are_labelled() {
        for kind in [
            ChildKind::Column,
            ChildKind::Index,
            ChildKind::Constraint,
            ChildKind::Trigger,
            ChildKind::Policy,
            ChildKind::Partition,
        ] {
            assert!(!kind.label().is_empty());
            for s in ChildScript::for_kind(kind) {
                assert!(!s.label().is_empty(), "{s:?}");
                let _ = s.destructive();
            }
        }
        assert!(ChildScript::Drop.destructive() && ChildScript::DropConcurrently.destructive());
        assert!(!ChildScript::Rename.destructive());
        assert_eq!(ChildKind::Index.label(), "Indexes");
        // A script that does not fit the kind is refused, not generated.
        let err = child_script(
            ChildScript::Validate,
            ChildKind::Column,
            &orders(),
            "total",
            "",
        )
        .unwrap_err();
        assert!(err.contains("does not apply here"), "{err}");
    }

    #[test]
    fn placeholders_cover_the_common_column_types() {
        let cases = [
            ("bigint", "0"),
            ("double precision", "0"),
            ("bool", "false"),
            ("date", "CURRENT_DATE"),
            ("timestamp", "LOCALTIMESTAMP"),
            ("timestamptz", "now()"),
            ("time without time zone", "LOCALTIME"),
            ("timetz", "CURRENT_TIME"),
            ("interval", "'0 seconds'"),
            ("uuid", "gen_random_uuid()"),
            ("jsonb", "'{}'"),
            ("bytea", "'\\x'"),
            ("inet", "'127.0.0.1'"),
            ("geometry", "''"),
        ];
        for (ty, expected) in cases {
            assert_eq!(placeholder(ty), expected, "{ty}");
        }
    }

    #[test]
    fn where_clauses_fall_back_to_every_column_or_a_condition() {
        // Without a key, every column is named and the note asks for a narrower filter.
        let mut no_key = orders();
        no_key.primary_key.clear();
        let clause = where_clause(&no_key);
        assert!(clause.starts_with("-- No primary key"), "{clause}");
        assert!(clause.contains("\"Status\" = ''"));

        let mut empty = ScriptTarget::new("public", "bare", ObjectKind::Table);
        empty.primary_key.clear();
        assert_eq!(where_clause(&empty), "WHERE <condition>");

        // A primary key that names a column the target does not list is ignored.
        let mut stale = orders();
        stale.primary_key = vec!["gone".into()];
        assert!(where_clause(&stale).starts_with("-- No primary key"));
    }

    #[test]
    fn argument_lists_split_on_top_level_commas_only() {
        assert_eq!(
            split_args("a numeric(10,2), IN b double precision, c text"),
            vec!["a numeric(10,2)", "IN b double precision", "c text"]
        );
        assert_eq!(split_args("  "), Vec::<String>::new());
        assert_eq!(split_args("x int,"), vec!["x int"]);

        assert_eq!(arg_type("IN rate double precision"), "double precision");
        assert_eq!(arg_type("VARIADIC items text"), "text");
        assert_eq!(arg_type("amount numeric"), "numeric");
        assert_eq!(arg_type("integer"), "integer");
        assert_eq!(
            arg_type("OUT ts timestamp with time zone"),
            "timestamp with time zone"
        );
    }
}
