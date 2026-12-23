//! Lock forecast: which lock a schema change or maintenance statement takes,
//! whether it rewrites the table and whether it reads all of it, worked out
//! from the SQL alone.
//!
//! Only what `tests/lock_forecast.rs` measures on PostgreSQL 15 to 19 has a
//! rule. Everything else is "not known", never "safe". Statements that only
//! read or change rows, session settings and statements that only create new
//! objects have no entry.

use nexql_desktop_engine::split_statements;
use nexql_policy::parse_statement;
use pg_query::protobuf::node::Node as NodeEnum;
use pg_query::protobuf::{
    AlterTableCmd, AlterTableType, ColumnDef, ConstrType, Constraint, CreateStmt, DropBehavior,
    DropStmt, Node, ObjectType, RangeVar, ReindexObjectType, RenameStmt, TypeName,
};

/// The oldest and newest server the rules were measured on.
pub const FORECAST_MAJORS: std::ops::RangeInclusive<u32> = 15..=19;

/// PostgreSQL's table-level lock modes, weakest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LockMode {
    AccessShare,
    RowShare,
    RowExclusive,
    ShareUpdateExclusive,
    Share,
    ShareRowExclusive,
    Exclusive,
    AccessExclusive,
}

impl LockMode {
    /// In the order of `LOCK TABLE`'s mode numbers, which start at 1.
    pub const ALL: [Self; 8] = [
        Self::AccessShare,
        Self::RowShare,
        Self::RowExclusive,
        Self::ShareUpdateExclusive,
        Self::Share,
        Self::ShareRowExclusive,
        Self::Exclusive,
        Self::AccessExclusive,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::AccessShare => "ACCESS SHARE",
            Self::RowShare => "ROW SHARE",
            Self::RowExclusive => "ROW EXCLUSIVE",
            Self::ShareUpdateExclusive => "SHARE UPDATE EXCLUSIVE",
            Self::Share => "SHARE",
            Self::ShareRowExclusive => "SHARE ROW EXCLUSIVE",
            Self::Exclusive => "EXCLUSIVE",
            Self::AccessExclusive => "ACCESS EXCLUSIVE",
        }
    }

    /// The name `pg_locks.mode` uses.
    pub fn pg_name(self) -> &'static str {
        match self {
            Self::AccessShare => "AccessShareLock",
            Self::RowShare => "RowShareLock",
            Self::RowExclusive => "RowExclusiveLock",
            Self::ShareUpdateExclusive => "ShareUpdateExclusiveLock",
            Self::Share => "ShareLock",
            Self::ShareRowExclusive => "ShareRowExclusiveLock",
            Self::Exclusive => "ExclusiveLock",
            Self::AccessExclusive => "AccessExclusiveLock",
        }
    }

    pub fn from_pg_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.pg_name() == name)
    }

    /// What has to wait while this lock is held.
    pub fn waits(self) -> &'static str {
        match self {
            Self::AccessShare | Self::RowShare => "Only schema changes wait.",
            Self::RowExclusive => "Index builds and schema changes wait.",
            Self::ShareUpdateExclusive => {
                "Reads and writes go on. Vacuum, analyze and schema changes wait."
            }
            Self::Share | Self::ShareRowExclusive => "Reads go on. Writes wait.",
            Self::Exclusive => "Plain reads go on. Writes and locking reads wait.",
            Self::AccessExclusive => "Reads and writes wait.",
        }
    }

    /// PostgreSQL's lock conflict table.
    pub fn conflicts_with(self, other: Self) -> bool {
        use LockMode::*;
        let (weak, strong) = (self.min(other), self.max(other));
        match strong {
            AccessShare | RowShare | RowExclusive => false,
            ShareUpdateExclusive => weak == ShareUpdateExclusive,
            // SHARE does not conflict with itself.
            Share => matches!(weak, RowExclusive | ShareUpdateExclusive),
            ShareRowExclusive => weak >= RowExclusive,
            Exclusive => weak >= RowShare,
            AccessExclusive => true,
        }
    }
}

/// Whether the table's data is written anew.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rewrite {
    No,
    Yes(String),
    Depends(String),
    NotKnown,
}

/// Whether every row is read while the lock is held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scan {
    No,
    Yes,
    Depends(String),
    NotKnown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Known,
    /// Why there is no rule.
    NotKnown(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationKind {
    Table,
    Index,
    View,
    MaterializedView,
}

/// What a forecast is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Relation {
        /// As written, `None` when the search path decides.
        schema: Option<String>,
        name: String,
        kind: RelationKind,
    },
    /// The tables of a schema that goes away.
    Schema(String),
    /// Tables the text does not name.
    Unnamed,
    /// Text that does not parse.
    Unparsed,
    /// A statement on another kind of object.
    NotATable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockForecast {
    /// `ALTER TABLE ADD COLUMN` and the like.
    pub statement: String,
    pub target: Target,
    /// `None` only when the outcome is not known.
    pub lock: Option<LockMode>,
    pub rewrite: Rewrite,
    pub scan: Scan,
    pub outcome: Outcome,
    /// What else the person should know.
    pub note: Option<String>,
}

impl LockForecast {
    pub fn schema(&self) -> Option<&str> {
        match &self.target {
            Target::Relation { schema, .. } => schema.as_deref(),
            Target::Schema(schema) => Some(schema),
            _ => None,
        }
    }

    pub fn relation(&self) -> Option<&str> {
        match &self.target {
            Target::Relation { name, .. } => Some(name),
            _ => None,
        }
    }

    /// `sales.orders`, or `orders` when no schema was written.
    pub fn target_name(&self) -> Option<String> {
        match &self.target {
            Target::Relation {
                schema: Some(schema),
                name,
                ..
            } => Some(format!("{schema}.{name}")),
            Target::Relation { name, .. } => Some(name.clone()),
            Target::Schema(schema) => Some(format!("schema {schema}")),
            _ => None,
        }
    }

    pub fn is_known(&self) -> bool {
        self.outcome == Outcome::Known
    }

    /// Not known, SHARE or stronger, or the table may be rewritten.
    pub fn is_risky(&self) -> bool {
        !self.is_known()
            || self.lock.is_some_and(|l| l >= LockMode::Share)
            || self.rewrite != Rewrite::No
    }

    /// One line, for a preview.
    pub fn summary(&self) -> String {
        let mut text = self.statement.clone();
        if let Some(target) = self.target_name() {
            text.push_str(&format!(" on {target}"));
        }
        let Some(lock) = self.lock else {
            return format!("{text}: lock not known.");
        };
        let rewrite = match &self.rewrite {
            Rewrite::No => "No rewrite.",
            Rewrite::Yes(_) => "Rewrites the table.",
            Rewrite::Depends(_) => "May rewrite the table.",
            Rewrite::NotKnown => "Rewrite not known.",
        };
        format!("{text}: {} lock. {} {rewrite}", lock.name(), lock.waits())
    }
}

/// One entry per statement and relation it locks, in the order written.
pub fn forecast(sql: &str, server_major: u32) -> Vec<LockForecast> {
    let mut out = Vec::new();
    match split_statements(sql) {
        Ok(statements) => {
            for statement in statements {
                match parse_statement(&statement.sql) {
                    Ok(parsed) => {
                        for raw in &parsed.protobuf.stmts {
                            let node = raw.stmt.as_deref().and_then(|n| n.node.as_ref());
                            if let Some(node) = node {
                                visit(node, server_major, &mut out);
                            }
                        }
                    }
                    Err(_) => out.push(unparsed(&statement.sql)),
                }
            }
        }
        Err(_) => out.push(unparsed(sql)),
    }
    if !FORECAST_MAJORS.contains(&server_major) {
        for entry in &mut out {
            let why = format!("There are no rules for PostgreSQL {server_major}.");
            *entry = LockForecast {
                note: None,
                ..not_known(entry.statement.clone(), entry.target.clone(), why)
            };
        }
    }
    out
}

fn not_known(statement: impl Into<String>, target: Target, why: impl Into<String>) -> LockForecast {
    LockForecast {
        statement: statement.into(),
        target,
        lock: None,
        rewrite: Rewrite::NotKnown,
        scan: Scan::NotKnown,
        outcome: Outcome::NotKnown(why.into()),
        note: None,
    }
}

fn unparsed(sql: &str) -> LockForecast {
    let first = sql.split_whitespace().next().unwrap_or_default();
    not_known(
        first.to_ascii_uppercase(),
        Target::Unparsed,
        "This text does not parse.",
    )
}

fn known(
    statement: impl Into<String>,
    target: Target,
    lock: LockMode,
    rewrite: Rewrite,
    scan: Scan,
) -> LockForecast {
    LockForecast {
        statement: statement.into(),
        target,
        lock: Some(lock),
        rewrite,
        scan,
        outcome: Outcome::Known,
        note: None,
    }
}

/// A lock and nothing else: no rewrite and no read of the rows.
fn lock_only(statement: impl Into<String>, target: Target, lock: LockMode) -> LockForecast {
    known(statement, target, lock, Rewrite::No, Scan::No)
}

fn noted(mut entry: LockForecast, note: &str) -> LockForecast {
    entry.note = Some(note.into());
    entry
}

fn relation(range: Option<&RangeVar>, kind: RelationKind) -> Target {
    match range {
        Some(range) => Target::Relation {
            schema: Some(range.schemaname.clone()).filter(|s| !s.is_empty()),
            name: range.relname.clone(),
            kind,
        },
        None => Target::Unnamed,
    }
}

fn table(range: Option<&RangeVar>) -> Target {
    relation(range, RelationKind::Table)
}

/// The strings of a name list.
fn names(nodes: &[Node]) -> Vec<String> {
    nodes
        .iter()
        .filter_map(|n| match &n.node {
            Some(NodeEnum::String(s)) => Some(s.sval.clone()),
            _ => None,
        })
        .collect()
}

fn named(parts: &[String], kind: RelationKind) -> Target {
    match parts {
        [.., schema, name] => Target::Relation {
            schema: Some(schema.clone()),
            name: name.clone(),
            kind,
        },
        [name] => Target::Relation {
            schema: None,
            name: name.clone(),
            kind,
        },
        [] => Target::Unnamed,
    }
}

fn relation_kind(object: i32) -> Option<RelationKind> {
    match ObjectType::try_from(object).ok()? {
        ObjectType::ObjectTable => Some(RelationKind::Table),
        ObjectType::ObjectIndex => Some(RelationKind::Index),
        ObjectType::ObjectView => Some(RelationKind::View),
        ObjectType::ObjectMatview => Some(RelationKind::MaterializedView),
        _ => None,
    }
}

/// An option such as `FULL` or `CONCURRENTLY`, unless switched off again.
fn has_option(options: &[Node], name: &str) -> bool {
    options.iter().any(|option| {
        let Some(NodeEnum::DefElem(option)) = &option.node else {
            return false;
        };
        option.defname == name
            && match option.arg.as_ref().and_then(|a| a.node.as_ref()) {
                Some(NodeEnum::String(v)) => {
                    !matches!(v.sval.to_ascii_lowercase().as_str(), "false" | "off")
                }
                Some(NodeEnum::Integer(v)) => v.ival != 0,
                Some(NodeEnum::Boolean(v)) => v.boolval,
                _ => true,
            }
    })
}

const INDEXES_WAIT: &str =
    "Queries that use the table's indexes wait too: the indexes are locked ACCESS EXCLUSIVE.";
const EVERY_TABLE: &str = "There is no rule for every table at once.";
const NO_TRANSACTION: &str = "Waits for transactions that are already open.";
const FK_ELSEWHERE: &str =
    "Tables joined to it by a foreign key that goes away are locked ACCESS EXCLUSIVE too.";

fn visit(node: &NodeEnum, major: u32, out: &mut Vec<LockForecast>) {
    use LockMode::*;
    let full = || Rewrite::Yes("the table is written anew".into());
    match node {
        NodeEnum::AlterTableStmt(alter) => {
            let range = alter.relation.as_ref();
            match ObjectType::try_from(alter.objtype) {
                Ok(ObjectType::ObjectTable) => {
                    alter_table(range, &alter.cmds, major, out);
                }
                Ok(ObjectType::ObjectType) => out.push(not_known(
                    "ALTER TYPE",
                    Target::Unnamed,
                    "There is no rule for changing a type.",
                )),
                _ => {
                    let target = relation_kind(alter.objtype)
                        .map_or(Target::Unnamed, |kind| relation(range, kind));
                    out.push(not_known(
                        "ALTER",
                        target,
                        "There is no rule for this kind of ALTER.",
                    ));
                }
            }
        }
        NodeEnum::IndexStmt(index) => {
            let target = table(index.relation.as_ref());
            let entry = if index.concurrent {
                noted(
                    known(
                        "CREATE INDEX CONCURRENTLY",
                        target,
                        ShareUpdateExclusive,
                        Rewrite::No,
                        Scan::Yes,
                    ),
                    NO_TRANSACTION,
                )
            } else {
                known("CREATE INDEX", target, Share, Rewrite::No, Scan::Yes)
            };
            out.push(entry);
        }
        NodeEnum::ReindexStmt(reindex) => {
            let concurrent = has_option(&reindex.params, "concurrently");
            let label = if concurrent {
                "REINDEX CONCURRENTLY"
            } else {
                "REINDEX"
            };
            let range = reindex.relation.as_ref();
            let entry = match ReindexObjectType::try_from(reindex.kind) {
                Ok(ReindexObjectType::ReindexObjectTable) => {
                    let (lock, note) = if concurrent {
                        (ShareUpdateExclusive, NO_TRANSACTION)
                    } else {
                        (Share, INDEXES_WAIT)
                    };
                    noted(
                        known(label, table(range), lock, Rewrite::No, Scan::Yes),
                        note,
                    )
                }
                Ok(ReindexObjectType::ReindexObjectIndex) => {
                    let target = relation(range, RelationKind::Index);
                    let (lock, note) = if concurrent {
                        (ShareUpdateExclusive, NO_TRANSACTION)
                    } else {
                        (
                            AccessExclusive,
                            "The lock is on the index. Its table takes SHARE: writes wait.",
                        )
                    };
                    noted(known(label, target, lock, Rewrite::No, Scan::Yes), note)
                }
                _ => not_known(
                    label,
                    Target::Unnamed,
                    "There is no rule for reindexing a schema or database.",
                ),
            };
            out.push(entry);
        }
        NodeEnum::VacuumStmt(vacuum) => {
            let is_full = vacuum.is_vacuumcmd && has_option(&vacuum.options, "full");
            let (label, lock, rewrite, scan, note) = if is_full {
                ("VACUUM FULL", AccessExclusive, full(), Scan::Yes, None)
            } else if vacuum.is_vacuumcmd {
                (
                    "VACUUM",
                    ShareUpdateExclusive,
                    Rewrite::No,
                    Scan::Depends("it reads the pages that need cleaning".into()),
                    Some(
                        "It may take ACCESS EXCLUSIVE for a moment to give back empty pages \
                         at the end of the table.",
                    ),
                )
            } else {
                (
                    "ANALYZE",
                    ShareUpdateExclusive,
                    Rewrite::No,
                    Scan::Depends("it reads a sample of the rows".into()),
                    None,
                )
            };
            let targets: Vec<Target> = vacuum
                .rels
                .iter()
                .filter_map(|r| match &r.node {
                    Some(NodeEnum::VacuumRelation(r)) => Some(table(r.relation.as_ref())),
                    _ => None,
                })
                .collect();
            if targets.is_empty() {
                out.push(not_known(label, Target::Unnamed, EVERY_TABLE));
            }
            for target in targets {
                let mut entry = known(label, target, lock, rewrite.clone(), scan.clone());
                entry.note = note.map(str::to_string);
                out.push(entry);
            }
        }
        NodeEnum::ClusterStmt(cluster) => out.push(match cluster.relation.as_ref() {
            Some(range) => {
                let target = table(Some(range));
                known("CLUSTER", target, AccessExclusive, full(), Scan::Yes)
            }
            None => not_known("CLUSTER", Target::Unnamed, EVERY_TABLE),
        }),
        NodeEnum::RefreshMatViewStmt(refresh) => {
            let target = relation(refresh.relation.as_ref(), RelationKind::MaterializedView);
            let scan = Scan::Depends("the view's query runs while the lock is held".into());
            out.push(if refresh.concurrent {
                known(
                    "REFRESH MATERIALIZED VIEW CONCURRENTLY",
                    target,
                    Exclusive,
                    Rewrite::No,
                    scan,
                )
            } else {
                let rewrite = Rewrite::Yes("the view's rows are built anew".into());
                known(
                    "REFRESH MATERIALIZED VIEW",
                    target,
                    AccessExclusive,
                    rewrite,
                    scan,
                )
            });
        }
        NodeEnum::TruncateStmt(truncate) => {
            for range in &truncate.relations {
                if let Some(NodeEnum::RangeVar(range)) = &range.node {
                    let rewrite = Rewrite::Yes("the table gets new, empty files".into());
                    out.push(known(
                        "TRUNCATE",
                        table(Some(range)),
                        AccessExclusive,
                        rewrite,
                        Scan::No,
                    ));
                }
            }
            cascade(truncate.behavior, "TRUNCATE CASCADE", out);
        }
        NodeEnum::DropStmt(drop) => drop_statement(drop, out),
        NodeEnum::CreateTrigStmt(trigger) => out.push(lock_only(
            "CREATE TRIGGER",
            table(trigger.relation.as_ref()),
            ShareRowExclusive,
        )),
        NodeEnum::CreatePolicyStmt(policy) => out.push(lock_only(
            "CREATE POLICY",
            table(policy.table.as_ref()),
            AccessExclusive,
        )),
        NodeEnum::AlterPolicyStmt(policy) => out.push(lock_only(
            "ALTER POLICY",
            table(policy.table.as_ref()),
            AccessExclusive,
        )),
        NodeEnum::LockStmt(lock) => {
            let mode = usize::try_from(lock.mode - 1)
                .ok()
                .and_then(|i| LockMode::ALL.get(i));
            for range in &lock.relations {
                if let Some(NodeEnum::RangeVar(range)) = &range.node {
                    let target = table(Some(range));
                    out.push(match mode {
                        Some(mode) => lock_only("LOCK TABLE", target, *mode),
                        None => not_known("LOCK TABLE", target, "The lock mode is not known."),
                    });
                }
            }
        }
        NodeEnum::CommentStmt(comment) => out.extend(comment_statement(comment)),
        NodeEnum::RenameStmt(rename) => out.push(rename_statement(rename)),
        NodeEnum::AlterObjectSchemaStmt(moved) => {
            let entry = match relation_kind(moved.object_type) {
                Some(kind) if kind != RelationKind::Index => lock_only(
                    "SET SCHEMA",
                    relation(moved.relation.as_ref(), kind),
                    AccessExclusive,
                ),
                _ => not_known(
                    "SET SCHEMA",
                    Target::NotATable,
                    "There is no rule for moving this object.",
                ),
            };
            out.push(entry);
        }
        NodeEnum::CreateStmt(create) => create_table(create, out),
        NodeEnum::ViewStmt(view) => {
            if view.replace {
                out.push(lock_only(
                    "CREATE OR REPLACE VIEW",
                    relation(view.view.as_ref(), RelationKind::View),
                    AccessExclusive,
                ));
            }
        }
        NodeEnum::CreateSchemaStmt(schema) if schema.schema_elts.is_empty() => {
            out.push(other_object("CREATE SCHEMA"));
        }
        NodeEnum::CreateSeqStmt(sequence) => {
            let owned = sequence
                .options
                .iter()
                .any(|o| matches!(&o.node, Some(NodeEnum::DefElem(d)) if d.defname == "owned_by"));
            out.push(if owned {
                not_known(
                    "CREATE SEQUENCE OWNED BY",
                    Target::Unnamed,
                    "There is no rule for a sequence owned by a column.",
                )
            } else {
                other_object("CREATE SEQUENCE")
            });
        }
        NodeEnum::CreateFunctionStmt(_) => out.push(other_object("CREATE FUNCTION")),
        NodeEnum::AlterFunctionStmt(_) => out.push(other_object("ALTER FUNCTION")),
        NodeEnum::CompositeTypeStmt(_)
        | NodeEnum::CreateEnumStmt(_)
        | NodeEnum::CreateRangeStmt(_)
        | NodeEnum::DefineStmt(_) => out.push(other_object("CREATE TYPE")),
        NodeEnum::AlterEnumStmt(_) => out.push(other_object("ALTER TYPE")),
        NodeEnum::CreateDomainStmt(_) => out.push(other_object("CREATE DOMAIN")),
        NodeEnum::AlterSeqStmt(_) => out.push(other_object("ALTER SEQUENCE")),
        NodeEnum::AlterOwnerStmt(_) => out.push(other_object("ALTER OWNER")),
        NodeEnum::GrantStmt(_) | NodeEnum::GrantRoleStmt(_) => out.push(other_object("GRANT")),
        NodeEnum::AlterDefaultPrivilegesStmt(_) => {
            out.push(other_object("ALTER DEFAULT PRIVILEGES"));
        }
        NodeEnum::CreateRoleStmt(_)
        | NodeEnum::AlterRoleStmt(_)
        | NodeEnum::AlterRoleSetStmt(_)
        | NodeEnum::DropRoleStmt(_) => out.push(other_object("ROLE")),
        NodeEnum::CreatedbStmt(_) | NodeEnum::DropdbStmt(_) => {
            out.push(other_object("DATABASE"));
        }
        NodeEnum::CreateExtensionStmt(_) => out.push(other_object("CREATE EXTENSION")),
        NodeEnum::CreateEventTrigStmt(_) => out.push(other_object("CREATE EVENT TRIGGER")),
        NodeEnum::CreateForeignServerStmt(_) => out.push(other_object("CREATE SERVER")),
        NodeEnum::CreateUserMappingStmt(_) => out.push(other_object("CREATE USER MAPPING")),
        NodeEnum::AlterDatabaseStmt(_) | NodeEnum::AlterDatabaseSetStmt(_) => {
            out.push(other_object("ALTER DATABASE"));
        }
        NodeEnum::RuleStmt(rule) => out.push(not_known(
            "CREATE RULE",
            table(rule.relation.as_ref()),
            "There is no rule for rewrite rules.",
        )),
        NodeEnum::AlterDomainStmt(_) => out.push(not_known(
            "ALTER DOMAIN",
            Target::Unnamed,
            "It can read and lock every table that uses the domain.",
        )),

        // Rows, session settings, and statements that only make new relations.
        NodeEnum::SelectStmt(_)
        | NodeEnum::InsertStmt(_)
        | NodeEnum::UpdateStmt(_)
        | NodeEnum::DeleteStmt(_)
        | NodeEnum::MergeStmt(_)
        | NodeEnum::CopyStmt(_)
        | NodeEnum::ExplainStmt(_)
        | NodeEnum::CreateTableAsStmt(_)
        | NodeEnum::DeclareCursorStmt(_)
        | NodeEnum::FetchStmt(_)
        | NodeEnum::ClosePortalStmt(_)
        | NodeEnum::PrepareStmt(_)
        | NodeEnum::ExecuteStmt(_)
        | NodeEnum::DeallocateStmt(_)
        | NodeEnum::TransactionStmt(_)
        | NodeEnum::VariableSetStmt(_)
        | NodeEnum::VariableShowStmt(_)
        | NodeEnum::ConstraintsSetStmt(_)
        | NodeEnum::ListenStmt(_)
        | NodeEnum::UnlistenStmt(_)
        | NodeEnum::NotifyStmt(_)
        | NodeEnum::CheckPointStmt(_)
        | NodeEnum::DiscardStmt(_) => {}
        NodeEnum::DoStmt(_) => out.push(not_known(
            "DO block",
            Target::Unnamed,
            "What the block runs is not in the statement.",
        )),
        NodeEnum::CallStmt(_) => out.push(not_known(
            "CALL",
            Target::Unnamed,
            "What the procedure runs is not in the statement.",
        )),
        _ => out.push(not_known(
            "Statement",
            Target::Unnamed,
            "There is no rule for this statement.",
        )),
    }
}

fn other_object(label: &str) -> LockForecast {
    not_known(
        label,
        Target::NotATable,
        "There is no rule for this kind of object.",
    )
}

fn cascade(behavior: i32, label: &str, out: &mut Vec<LockForecast>) {
    if behavior == DropBehavior::DropCascade as i32 {
        out.push(not_known(
            label,
            Target::Unnamed,
            "CASCADE also reaches objects the statement does not name.",
        ));
    }
}

fn drop_statement(drop: &DropStmt, out: &mut Vec<LockForecast>) {
    use LockMode::*;
    let kind = ObjectType::try_from(drop.remove_type).unwrap_or(ObjectType::Undefined);
    let cascades = drop.behavior == DropBehavior::DropCascade as i32;
    for object in &drop.objects {
        let parts = match &object.node {
            Some(NodeEnum::List(list)) => names(&list.items),
            Some(NodeEnum::String(s)) => vec![s.sval.clone()],
            _ => Vec::new(),
        };
        let entry = match kind {
            ObjectType::ObjectTable => noted(
                lock_only(
                    "DROP TABLE",
                    named(&parts, RelationKind::Table),
                    AccessExclusive,
                ),
                "Tables joined to it by a foreign key, and the parent of a partition, \
                 are locked ACCESS EXCLUSIVE too.",
            ),
            ObjectType::ObjectView => lock_only(
                "DROP VIEW",
                named(&parts, RelationKind::View),
                AccessExclusive,
            ),
            ObjectType::ObjectMatview => lock_only(
                "DROP MATERIALIZED VIEW",
                named(&parts, RelationKind::MaterializedView),
                AccessExclusive,
            ),
            ObjectType::ObjectIndex if drop.concurrent => noted(
                lock_only(
                    "DROP INDEX CONCURRENTLY",
                    named(&parts, RelationKind::Index),
                    ShareUpdateExclusive,
                ),
                NO_TRANSACTION,
            ),
            ObjectType::ObjectIndex => noted(
                lock_only(
                    "DROP INDEX",
                    named(&parts, RelationKind::Index),
                    AccessExclusive,
                ),
                "The index's table is locked ACCESS EXCLUSIVE too.",
            ),
            // The table comes before the trigger's or policy's own name.
            ObjectType::ObjectTrigger | ObjectType::ObjectPolicy => {
                let label = if kind == ObjectType::ObjectTrigger {
                    "DROP TRIGGER"
                } else {
                    "DROP POLICY"
                };
                let owner = &parts[..parts.len().saturating_sub(1)];
                lock_only(label, named(owner, RelationKind::Table), AccessExclusive)
            }
            ObjectType::ObjectSchema if cascades => not_known(
                "DROP SCHEMA CASCADE",
                Target::Schema(parts.first().cloned().unwrap_or_default()),
                "Everything in the schema is dropped.",
            ),
            ObjectType::ObjectForeignTable => not_known(
                "DROP FOREIGN TABLE",
                named(&parts, RelationKind::Table),
                "There is no rule for foreign tables.",
            ),
            ObjectType::ObjectRule => not_known(
                "DROP RULE",
                Target::Unnamed,
                "There is no rule for dropping a rule.",
            ),
            _ if cascades => not_known(
                "DROP CASCADE",
                Target::Unnamed,
                "CASCADE also reaches objects the statement does not name.",
            ),
            _ => other_object("DROP"),
        };
        out.push(entry);
    }
    if matches!(
        kind,
        ObjectType::ObjectTable
            | ObjectType::ObjectView
            | ObjectType::ObjectMatview
            | ObjectType::ObjectIndex
    ) {
        cascade(drop.behavior, "DROP CASCADE", out);
    }
}

fn comment_statement(comment: &pg_query::protobuf::CommentStmt) -> Option<LockForecast> {
    let parts = match comment.object.as_ref().and_then(|o| o.node.as_ref()) {
        Some(NodeEnum::List(list)) => names(&list.items),
        _ => Vec::new(),
    };
    let owner = &parts[..parts.len().saturating_sub(1)];
    let kind = ObjectType::try_from(comment.objtype).ok()?;
    // A table's constraint, trigger or policy only reads its definition.
    let (target, lock) = match kind {
        ObjectType::ObjectColumn => (
            named(owner, RelationKind::Table),
            LockMode::ShareUpdateExclusive,
        ),
        ObjectType::ObjectTabconstraint | ObjectType::ObjectTrigger | ObjectType::ObjectPolicy => {
            (named(owner, RelationKind::Table), LockMode::AccessShare)
        }
        _ => match relation_kind(comment.objtype) {
            Some(kind) => (named(&parts, kind), LockMode::ShareUpdateExclusive),
            None => return Some(other_object("COMMENT ON")),
        },
    };
    Some(lock_only("COMMENT ON", target, lock))
}

fn rename_statement(rename: &RenameStmt) -> LockForecast {
    let kind = ObjectType::try_from(rename.rename_type).unwrap_or(ObjectType::Undefined);
    let owner = match kind {
        ObjectType::ObjectColumn => relation_kind(rename.relation_type),
        ObjectType::ObjectTabconstraint | ObjectType::ObjectTrigger | ObjectType::ObjectPolicy => {
            Some(RelationKind::Table)
        }
        _ => relation_kind(rename.rename_type),
    };
    let Some(owner) = owner else {
        return not_known(
            "RENAME",
            Target::NotATable,
            "There is no rule for renaming this object.",
        );
    };
    let lock = if kind == ObjectType::ObjectIndex {
        LockMode::ShareUpdateExclusive
    } else {
        LockMode::AccessExclusive
    };
    lock_only("RENAME", relation(rename.relation.as_ref(), owner), lock)
}

fn create_table(create: &CreateStmt, out: &mut Vec<LockForecast>) {
    use LockMode::*;
    for parent in &create.inh_relations {
        if let Some(NodeEnum::RangeVar(parent)) = &parent.node {
            out.push(if create.partbound.is_some() {
                noted(
                    lock_only(
                        "CREATE TABLE PARTITION OF",
                        table(Some(parent)),
                        AccessExclusive,
                    ),
                    "A default partition is locked and read too.",
                )
            } else {
                lock_only(
                    "CREATE TABLE INHERITS",
                    table(Some(parent)),
                    ShareUpdateExclusive,
                )
            });
        }
    }
    let new = create.relation.as_ref();
    let mut referenced = Vec::new();
    for element in &create.table_elts {
        match &element.node {
            Some(NodeEnum::Constraint(c)) => referenced.extend(references(c)),
            Some(NodeEnum::ColumnDef(column)) => {
                for c in &column.constraints {
                    if let Some(NodeEnum::Constraint(c)) = &c.node {
                        referenced.extend(references(c));
                    }
                }
            }
            Some(NodeEnum::TableLikeClause(like)) => out.push(lock_only(
                "CREATE TABLE LIKE",
                table(like.relation.as_ref()),
                AccessShare,
            )),
            _ => {}
        }
    }
    for constraint in &create.constraints {
        if let Some(NodeEnum::Constraint(c)) = &constraint.node {
            referenced.extend(references(c));
        }
    }
    for range in referenced {
        let own =
            new.is_some_and(|n| n.relname == range.relname && n.schemaname == range.schemaname);
        if !own {
            out.push(lock_only(
                "CREATE TABLE REFERENCES",
                table(Some(range)),
                ShareRowExclusive,
            ));
        }
    }
}

/// The table a foreign key points at.
fn references(constraint: &Constraint) -> Option<&RangeVar> {
    (constraint.contype == ConstrType::ConstrForeign as i32)
        .then_some(constraint.pktable.as_ref())
        .flatten()
}

/// What one `ALTER TABLE` subcommand does.
struct Effect<'a> {
    label: &'static str,
    lock: LockMode,
    rewrite: Rewrite,
    scan: Scan,
    note: Option<&'static str>,
    /// Other tables it locks.
    also: Vec<(&'a RangeVar, LockMode, Scan)>,
}

impl Effect<'_> {
    fn new(label: &'static str, lock: LockMode) -> Self {
        Self {
            label,
            lock,
            rewrite: Rewrite::No,
            scan: Scan::No,
            note: None,
            also: Vec::new(),
        }
    }
}

/// Yes wins over Depends, which wins over No.
fn worse_rewrite(a: Rewrite, b: Rewrite) -> Rewrite {
    let rank = |r: &Rewrite| match r {
        Rewrite::No => 0,
        Rewrite::Depends(_) => 1,
        Rewrite::NotKnown => 2,
        Rewrite::Yes(_) => 3,
    };
    if rank(&b) > rank(&a) { b } else { a }
}

fn worse_scan(a: Scan, b: Scan) -> Scan {
    let rank = |s: &Scan| match s {
        Scan::No => 0,
        Scan::Depends(_) => 1,
        Scan::NotKnown => 2,
        Scan::Yes => 3,
    };
    if rank(&b) > rank(&a) { b } else { a }
}

fn alter_table(range: Option<&RangeVar>, cmds: &[Node], major: u32, out: &mut Vec<LockForecast>) {
    let mut effects = Vec::new();
    let mut unknown = false;
    for cmd in cmds {
        let effect = match &cmd.node {
            Some(NodeEnum::AlterTableCmd(cmd)) => subcommand(cmd, major),
            _ => None,
        };
        match effect {
            Some(effect) => effects.push(effect),
            None => unknown = true,
        }
    }
    if unknown || effects.is_empty() {
        out.push(not_known(
            "ALTER TABLE",
            table(range),
            "There is no rule for part of this statement.",
        ));
        return;
    }

    let mut labels: Vec<&str> = Vec::new();
    let mut lock = LockMode::AccessShare;
    let mut rewrite = Rewrite::No;
    let mut scan = Scan::No;
    let mut notes: Vec<&str> = Vec::new();
    let mut also = Vec::new();
    for effect in effects {
        if !labels.contains(&effect.label) {
            labels.push(effect.label);
        }
        lock = lock.max(effect.lock);
        rewrite = worse_rewrite(rewrite, effect.rewrite);
        scan = worse_scan(scan, effect.scan);
        notes.extend(effect.note.filter(|n| !notes.contains(n)));
        also.extend(effect.also);
    }
    let statement = format!("ALTER TABLE {}", labels.join(", "));
    let mut entry = known(statement.clone(), table(range), lock, rewrite, scan);
    entry.note = (!notes.is_empty()).then(|| notes.join(" "));
    out.push(entry);
    for (other, lock, scan) in also {
        out.push(known(
            statement.clone(),
            table(Some(other)),
            lock,
            Rewrite::No,
            scan,
        ));
    }
}

/// `None` when there is no rule.
fn subcommand(cmd: &AlterTableCmd, major: u32) -> Option<Effect<'_>> {
    use AlterTableType::*;
    use LockMode::{AccessExclusive, ShareRowExclusive, ShareUpdateExclusive};
    let def = cmd.def.as_ref().and_then(|d| d.node.as_ref());
    let exclusive = |label| Some(Effect::new(label, AccessExclusive));
    match AlterTableType::try_from(cmd.subtype).ok()? {
        AtAddColumn => match def? {
            NodeEnum::ColumnDef(column) => add_column(column, major),
            _ => None,
        },
        AtColumnDefault if def.is_some() => exclusive("SET DEFAULT"),
        AtColumnDefault => exclusive("DROP DEFAULT"),
        AtDropNotNull => exclusive("DROP NOT NULL"),
        AtSetNotNull => Some(Effect {
            scan: Scan::Depends(
                "skipped when the column is already NOT NULL or a valid CHECK proves it".into(),
            ),
            ..Effect::new("SET NOT NULL", AccessExclusive)
        }),
        AtSetExpression if major >= 17 => Some(Effect {
            rewrite: Rewrite::Depends("a stored column is computed again".into()),
            scan: Scan::Depends("a stored column or a constraint is checked".into()),
            ..Effect::new("SET EXPRESSION", AccessExclusive)
        }),
        AtDropExpression => exclusive("DROP EXPRESSION"),
        AtSetStatistics => Some(Effect::new("SET STATISTICS", ShareUpdateExclusive)),
        AtSetOptions | AtResetOptions => Some(Effect::new("column options", ShareUpdateExclusive)),
        AtSetStorage => exclusive("SET STORAGE"),
        AtSetCompression => exclusive("SET COMPRESSION"),
        AtDropColumn => Some(Effect {
            note: Some(FK_ELSEWHERE),
            ..Effect::new("DROP COLUMN", AccessExclusive)
        }),
        AtAddConstraint => match def? {
            NodeEnum::Constraint(constraint) => add_constraint(constraint, major),
            _ => None,
        },
        AtValidateConstraint => Some(Effect {
            scan: Scan::Depends("read unless the constraint is already valid".into()),
            note: Some("For a foreign key, the referenced table takes ROW SHARE."),
            ..Effect::new("VALIDATE CONSTRAINT", ShareUpdateExclusive)
        }),
        AtDropConstraint => Some(Effect {
            note: Some("For a foreign key, the other table is locked ACCESS EXCLUSIVE too."),
            ..Effect::new("DROP CONSTRAINT", AccessExclusive)
        }),
        AtAlterColumnType => Some(Effect {
            rewrite: Rewrite::Depends(
                "no rewrite when the old values can be kept as they are, \
                 such as a wider varchar"
                    .into(),
            ),
            scan: Scan::Depends("read when the table or an index is built again".into()),
            note: Some("Foreign keys on the column are checked again and lock the other table."),
            ..Effect::new("ALTER TYPE", AccessExclusive)
        }),
        AtChangeOwner => exclusive("OWNER TO"),
        AtClusterOn => Some(Effect::new("CLUSTER ON", ShareUpdateExclusive)),
        AtDropCluster => Some(Effect::new("SET WITHOUT CLUSTER", ShareUpdateExclusive)),
        AtSetLogged => Some(persistence("SET LOGGED", "logged")),
        AtSetUnLogged => Some(persistence("SET UNLOGGED", "unlogged")),
        AtSetAccessMethod => Some(Effect {
            rewrite: Rewrite::Depends("rewritten unless it already uses this method".into()),
            scan: Scan::Depends("read when rewritten".into()),
            ..Effect::new("SET ACCESS METHOD", AccessExclusive)
        }),
        AtSetTableSpace => Some(Effect {
            rewrite: Rewrite::Depends("copied unless it is already in that tablespace".into()),
            // The files are copied block by block, not read as rows.
            scan: Scan::Depends("the files are copied when the table moves".into()),
            ..Effect::new("SET TABLESPACE", AccessExclusive)
        }),
        AtSetRelOptions | AtResetRelOptions => {
            let NodeEnum::List(options) = def? else {
                return None;
            };
            let light = !options.items.is_empty()
                && options.items.iter().all(|o| {
                    matches!(&o.node, Some(NodeEnum::DefElem(d)) if light_parameter(&d.defname))
                });
            light.then(|| Effect::new("storage parameters", ShareUpdateExclusive))
        }
        AtEnableTrig | AtEnableAlwaysTrig | AtEnableReplicaTrig | AtEnableTrigAll
        | AtEnableTrigUser => Some(Effect::new("ENABLE TRIGGER", ShareRowExclusive)),
        AtDisableTrig | AtDisableTrigAll | AtDisableTrigUser => {
            Some(Effect::new("DISABLE TRIGGER", ShareRowExclusive))
        }
        AtReplicaIdentity => exclusive("REPLICA IDENTITY"),
        AtEnableRowSecurity => exclusive("ENABLE ROW LEVEL SECURITY"),
        AtDisableRowSecurity => exclusive("DISABLE ROW LEVEL SECURITY"),
        AtForceRowSecurity => exclusive("FORCE ROW LEVEL SECURITY"),
        AtNoForceRowSecurity => exclusive("NO FORCE ROW LEVEL SECURITY"),
        AtAddIdentity => exclusive("ADD IDENTITY"),
        AtSetIdentity => exclusive("SET IDENTITY"),
        AtDropIdentity => exclusive("DROP IDENTITY"),
        AtAttachPartition => {
            let NodeEnum::PartitionCmd(partition) = def? else {
                return None;
            };
            let scan = Scan::Depends(
                "read unless a valid CHECK constraint already proves the bounds".into(),
            );
            Some(Effect {
                also: vec![(partition.name.as_ref()?, AccessExclusive, scan)],
                note: Some("A default partition is locked ACCESS EXCLUSIVE and read too."),
                ..Effect::new("ATTACH PARTITION", ShareUpdateExclusive)
            })
        }
        AtDetachPartition => {
            let NodeEnum::PartitionCmd(partition) = def? else {
                return None;
            };
            let name = partition.name.as_ref()?;
            Some(if partition.concurrent {
                Effect {
                    also: vec![(name, AccessExclusive, Scan::No)],
                    note: Some(NO_TRANSACTION),
                    ..Effect::new("DETACH PARTITION CONCURRENTLY", ShareUpdateExclusive)
                }
            } else {
                Effect {
                    also: vec![(name, AccessExclusive, Scan::No)],
                    ..Effect::new("DETACH PARTITION", AccessExclusive)
                }
            })
        }
        _ => None,
    }
}

fn persistence(label: &'static str, state: &str) -> Effect<'static> {
    Effect {
        rewrite: Rewrite::Depends(format!("rewritten unless the table is already {state}")),
        scan: Scan::Depends("read when rewritten".into()),
        ..Effect::new(label, LockMode::AccessExclusive)
    }
}

/// Storage parameters that only need SHARE UPDATE EXCLUSIVE.
fn light_parameter(name: &str) -> bool {
    name.starts_with("autovacuum_")
        || matches!(
            name,
            "fillfactor"
                | "toast_tuple_target"
                | "parallel_workers"
                | "vacuum_index_cleanup"
                | "vacuum_truncate"
                | "log_autovacuum_min_duration"
        )
}

fn add_constraint(constraint: &Constraint, major: u32) -> Option<Effect<'_>> {
    use LockMode::{AccessExclusive, ShareRowExclusive};
    let kind = ConstrType::try_from(constraint.contype).ok()?;
    if constraint.without_overlaps || constraint.fk_with_period {
        return None;
    }
    // `NOT ENFORCED` arrived with PostgreSQL 18 and has no rule.
    let enforceable = matches!(kind, ConstrType::ConstrCheck | ConstrType::ConstrForeign);
    if enforceable && !constraint.is_enforced {
        return None;
    }
    let checked = if constraint.skip_validation {
        Scan::No
    } else {
        Scan::Yes
    };
    let using_index = !constraint.indexname.is_empty();
    let effect = match kind {
        ConstrType::ConstrCheck => Effect {
            scan: checked,
            ..Effect::new("ADD CHECK", AccessExclusive)
        },
        ConstrType::ConstrNotnull if major >= 18 => Effect {
            scan: checked,
            ..Effect::new("ADD NOT NULL", AccessExclusive)
        },
        ConstrType::ConstrPrimary if using_index => Effect {
            scan: Scan::Depends("read when a key column may still hold NULL".into()),
            ..Effect::new("ADD PRIMARY KEY USING INDEX", AccessExclusive)
        },
        ConstrType::ConstrUnique if using_index => {
            Effect::new("ADD UNIQUE USING INDEX", AccessExclusive)
        }
        ConstrType::ConstrPrimary => Effect {
            scan: Scan::Yes,
            ..Effect::new("ADD PRIMARY KEY", AccessExclusive)
        },
        ConstrType::ConstrUnique => Effect {
            scan: Scan::Yes,
            ..Effect::new("ADD UNIQUE", AccessExclusive)
        },
        ConstrType::ConstrExclusion => Effect {
            scan: Scan::Yes,
            ..Effect::new("ADD EXCLUDE", AccessExclusive)
        },
        ConstrType::ConstrForeign => Effect {
            scan: checked.clone(),
            also: vec![(constraint.pktable.as_ref()?, ShareRowExclusive, checked)],
            ..Effect::new("ADD FOREIGN KEY", ShareRowExclusive)
        },
        _ => return None,
    };
    Some(effect)
}

enum Default {
    /// Computed once: existing rows are not touched.
    Once,
    /// Computed for every row.
    PerRow(String),
    Unsure(String),
}

fn worse_default(a: Default, b: Default) -> Default {
    match (a, b) {
        (a @ Default::PerRow(_), _) | (_, a @ Default::PerRow(_)) => a,
        (a @ Default::Unsure(_), _) | (_, a @ Default::Unsure(_)) => a,
        _ => Default::Once,
    }
}

/// Whether PostgreSQL has to compute a default row by row, which it does for
/// volatile expressions only.
fn default_cost(node: &Node, major: u32) -> Default {
    let unsure = || Default::Unsure("the default may be volatile".into());
    let all = |nodes: &[Node]| {
        nodes.iter().fold(Default::Once, |sum, n| {
            worse_default(sum, default_cost(n, major))
        })
    };
    let Some(inner) = node.node.as_ref() else {
        return unsure();
    };
    match inner {
        NodeEnum::AConst(_) | NodeEnum::SqlvalueFunction(_) => Default::Once,
        NodeEnum::TypeCast(cast) => match (&cast.arg, &cast.type_name) {
            (Some(arg), Some(to)) if builtin_type(to) => default_cost(arg, major),
            _ => unsure(),
        },
        NodeEnum::AArrayExpr(array) => all(&array.elements),
        NodeEnum::CoalesceExpr(coalesce) => all(&coalesce.args),
        NodeEnum::AExpr(expr) => {
            let operator = names(&expr.name);
            let plain = matches!(operator.as_slice(), [o] if ["+", "-", "*", "/", "||"].contains(&o.as_str()));
            if !plain {
                return unsure();
            }
            [&expr.lexpr, &expr.rexpr]
                .into_iter()
                .flatten()
                .fold(Default::Once, |sum, n| {
                    worse_default(sum, default_cost(n, major))
                })
        }
        NodeEnum::FuncCall(call) => {
            let name = names(&call.funcname);
            let function = match name.as_slice() {
                [f] => f.as_str(),
                [schema, f] if schema == "pg_catalog" => f.as_str(),
                _ => return unsure(),
            };
            let volatile = matches!(
                function,
                "random" | "clock_timestamp" | "timeofday" | "gen_random_uuid" | "nextval"
            ) || (major >= 18 && matches!(function, "uuidv4" | "uuidv7"));
            let stable = matches!(
                function,
                "now" | "statement_timestamp" | "transaction_timestamp"
            );
            if volatile {
                Default::PerRow(format!("{function}() is volatile"))
            } else if stable {
                all(&call.args)
            } else {
                Default::Unsure(format!("{function}() may be volatile"))
            }
        }
        _ => unsure(),
    }
}

/// A type from `pg_catalog`, which is never a domain.
fn builtin_type(name: &TypeName) -> bool {
    let parts = names(&name.names);
    let bare = match parts.as_slice() {
        [t] => t.as_str(),
        [schema, t] if schema == "pg_catalog" => t.as_str(),
        _ => return false,
    };
    matches!(
        bare,
        "bool"
            | "bytea"
            | "int2"
            | "int4"
            | "int8"
            | "float4"
            | "float8"
            | "numeric"
            | "money"
            | "text"
            | "varchar"
            | "bpchar"
            | "bit"
            | "varbit"
            | "date"
            | "time"
            | "timetz"
            | "timestamp"
            | "timestamptz"
            | "interval"
            | "uuid"
            | "json"
            | "jsonb"
            | "xml"
            | "inet"
            | "cidr"
            | "macaddr"
            | "tsvector"
    )
}

fn serial_type(name: &TypeName) -> bool {
    matches!(
        names(&name.names).as_slice(),
        [t] if ["serial", "serial2", "serial4", "serial8", "smallserial", "bigserial"]
            .contains(&t.as_str())
    )
}

fn add_column(column: &ColumnDef, major: u32) -> Option<Effect<'_>> {
    use LockMode::{AccessExclusive, ShareRowExclusive};
    let mut effect = Effect::new("ADD COLUMN", AccessExclusive);
    let type_name = column.type_name.as_ref()?;
    let serial = serial_type(type_name);
    let mut default = None;
    let mut computed = false;
    let mut not_null = false;
    let mut checked = false;
    let mut referenced = None;
    for node in &column.constraints {
        let Some(NodeEnum::Constraint(c)) = &node.node else {
            return None;
        };
        match ConstrType::try_from(c.contype).ok()? {
            ConstrType::ConstrDefault => default = c.raw_expr.as_deref(),
            ConstrType::ConstrNull => {}
            ConstrType::ConstrNotnull => not_null = true,
            ConstrType::ConstrCheck => {
                if !c.is_enforced {
                    return None;
                }
                checked = true;
            }
            ConstrType::ConstrPrimary | ConstrType::ConstrUnique => checked = true,
            ConstrType::ConstrForeign => referenced = Some(c.pktable.as_ref()?),
            ConstrType::ConstrIdentity => {
                computed = true;
                effect.rewrite = Rewrite::Yes("every row gets an identity value".into());
            }
            ConstrType::ConstrGenerated => {
                computed = true;
                match c.generated_kind.as_str() {
                    "s" => {
                        effect.rewrite =
                            Rewrite::Yes("a stored generated column is computed".into());
                    }
                    "v" if major >= 18 => {}
                    _ => return None,
                }
            }
            ConstrType::ConstrAttrDeferrable
            | ConstrType::ConstrAttrNotDeferrable
            | ConstrType::ConstrAttrDeferred
            | ConstrType::ConstrAttrImmediate
            | ConstrType::ConstrAttrEnforced => {}
            _ => return None,
        }
    }

    if serial {
        effect.rewrite = Rewrite::Yes("every row gets a sequence number".into());
    } else if !computed {
        let cost = default.map(|d| default_cost(d, major));
        effect.rewrite = match cost {
            Some(Default::PerRow(why)) => Rewrite::Yes(why),
            Some(Default::Unsure(why)) => Rewrite::Depends(why),
            _ if !builtin_type(type_name) => {
                Rewrite::Depends("a domain with constraints rewrites the table".into())
            }
            _ => Rewrite::No,
        };
    }

    effect.scan = match &effect.rewrite {
        Rewrite::Yes(_) => Scan::Yes,
        _ if checked || (not_null && default.is_none() && !computed) => Scan::Yes,
        _ if not_null && computed => Scan::Yes,
        Rewrite::Depends(_) => Scan::Depends("read when rewritten".into()),
        _ => Scan::No,
    };
    if let Some(other) = referenced {
        // The existing rows are checked only when they can hold a value.
        let read = if default.is_some() || computed || serial {
            Scan::Yes
        } else {
            Scan::Depends("there is nothing to check in a new, empty column".into())
        };
        effect.also.push((other, ShareRowExclusive, read.clone()));
        effect.scan = worse_scan(effect.scan, read);
    }
    Some(effect)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(sql: &str, major: u32) -> LockForecast {
        let mut all = forecast(sql, major);
        assert_eq!(all.len(), 1, "{sql}: {all:?}");
        all.remove(0)
    }

    /// The subcommand kinds that have a rule.
    const RULED: &[AlterTableType] = &[
        AlterTableType::AtAddColumn,
        AlterTableType::AtColumnDefault,
        AlterTableType::AtDropNotNull,
        AlterTableType::AtSetNotNull,
        AlterTableType::AtSetExpression,
        AlterTableType::AtDropExpression,
        AlterTableType::AtSetStatistics,
        AlterTableType::AtSetOptions,
        AlterTableType::AtResetOptions,
        AlterTableType::AtSetStorage,
        AlterTableType::AtSetCompression,
        AlterTableType::AtDropColumn,
        AlterTableType::AtAddConstraint,
        AlterTableType::AtValidateConstraint,
        AlterTableType::AtDropConstraint,
        AlterTableType::AtAlterColumnType,
        AlterTableType::AtChangeOwner,
        AlterTableType::AtClusterOn,
        AlterTableType::AtDropCluster,
        AlterTableType::AtSetLogged,
        AlterTableType::AtSetUnLogged,
        AlterTableType::AtSetAccessMethod,
        AlterTableType::AtSetTableSpace,
        AlterTableType::AtSetRelOptions,
        AlterTableType::AtResetRelOptions,
        AlterTableType::AtEnableTrig,
        AlterTableType::AtEnableAlwaysTrig,
        AlterTableType::AtEnableReplicaTrig,
        AlterTableType::AtDisableTrig,
        AlterTableType::AtEnableTrigAll,
        AlterTableType::AtDisableTrigAll,
        AlterTableType::AtEnableTrigUser,
        AlterTableType::AtDisableTrigUser,
        AlterTableType::AtReplicaIdentity,
        AlterTableType::AtEnableRowSecurity,
        AlterTableType::AtDisableRowSecurity,
        AlterTableType::AtForceRowSecurity,
        AlterTableType::AtNoForceRowSecurity,
        AlterTableType::AtAttachPartition,
        AlterTableType::AtDetachPartition,
        AlterTableType::AtAddIdentity,
        AlterTableType::AtSetIdentity,
        AlterTableType::AtDropIdentity,
    ];

    #[test]
    fn every_subcommand_without_a_rule_is_not_known() {
        let mut without = 0;
        for subtype in 0..200 {
            let Ok(kind) = AlterTableType::try_from(subtype) else {
                continue;
            };
            if RULED.contains(&kind) {
                continue;
            }
            without += 1;
            let cmd = AlterTableCmd {
                subtype,
                ..AlterTableCmd::default()
            };
            assert!(subcommand(&cmd, 19).is_none(), "{kind:?}");
        }
        assert!(without > 15, "{without}");
    }

    #[test]
    fn a_statement_with_an_unknown_part_is_not_known() {
        for sql in [
            "ALTER TABLE t INHERIT p",
            "ALTER TABLE t NO INHERIT p",
            "ALTER TABLE t ENABLE RULE r",
            "ALTER TABLE t OF some_type",
            "ALTER TABLE t ALTER CONSTRAINT c DEFERRABLE",
            "ALTER TABLE t DETACH PARTITION p FINALIZE",
            "ALTER TABLE t SET (user_catalog_table = true)",
            "ALTER TABLE t ADD COLUMN x int, INHERIT p",
            "ALTER TABLE t DROP COLUMN x, ENABLE RULE r",
        ] {
            let entry = one(sql, 17);
            assert!(!entry.is_known(), "{sql}: {entry:?}");
            assert_eq!(entry.lock, None);
            assert_eq!(entry.relation(), Some("t"));
        }
    }

    #[test]
    fn what_cannot_be_read_is_not_known() {
        for (sql, target) in [
            ("DO $$ BEGIN DROP TABLE t; END $$", Target::Unnamed),
            ("CALL cleanup()", Target::Unnamed),
            ("ALTER TABLE t FROBNICATE", Target::Unparsed),
            ("ALTER TABLE 'oops", Target::Unparsed),
            ("DROP OWNED BY someone", Target::Unnamed),
            ("REINDEX SCHEMA public", Target::Unnamed),
            ("VACUUM", Target::Unnamed),
            ("ANALYZE", Target::Unnamed),
            ("CLUSTER", Target::Unnamed),
        ] {
            let entry = one(sql, 17);
            assert!(!entry.is_known(), "{sql}: {entry:?}");
            assert_eq!(entry.target, target, "{sql}");
            assert!(entry.is_risky());
        }
        let outside = one("ALTER TABLE t ADD COLUMN x int", 20);
        assert!(!outside.is_known());
        assert!(!one("ALTER TABLE t ADD COLUMN x int", 14).is_known());
    }

    #[test]
    fn rows_settings_and_new_tables_have_no_entry() {
        for sql in [
            "SELECT * FROM t",
            "INSERT INTO t VALUES (1)",
            "UPDATE t SET a = 1",
            "DELETE FROM t",
            "BEGIN; SET lock_timeout = '1s'; COMMIT",
            "CREATE TABLE fresh (id int PRIMARY KEY)",
            "CREATE TABLE fresh AS SELECT 1",
            "CREATE VIEW v AS SELECT 1",
            "",
        ] {
            assert_eq!(forecast(sql, 17), [], "{sql}");
        }
    }

    #[test]
    fn the_strongest_lock_and_the_worst_rewrite_win() {
        let entry = one(
            "ALTER TABLE t ALTER COLUMN a SET STATISTICS 100, ADD COLUMN b float8 DEFAULT random()",
            17,
        );
        assert_eq!(entry.lock, Some(LockMode::AccessExclusive));
        assert!(matches!(entry.rewrite, Rewrite::Yes(_)));
        assert_eq!(entry.scan, Scan::Yes);
        assert_eq!(entry.statement, "ALTER TABLE SET STATISTICS, ADD COLUMN");
        assert_eq!(
            entry.summary(),
            "ALTER TABLE SET STATISTICS, ADD COLUMN on t: ACCESS EXCLUSIVE lock. \
             Reads and writes wait. Rewrites the table."
        );
    }

    #[test]
    fn defaults_are_judged_by_volatility() {
        let rewrite = |default: &str| {
            one(
                &format!("ALTER TABLE t ADD COLUMN c timestamptz DEFAULT {default}"),
                17,
            )
            .rewrite
        };
        for once in [
            "now()",
            "'2020-01-01'",
            "now() + '1 day'::interval",
            "CURRENT_TIMESTAMP",
        ] {
            assert_eq!(rewrite(once), Rewrite::No, "{once}");
        }
        assert!(matches!(rewrite("clock_timestamp()"), Rewrite::Yes(_)));
        assert!(matches!(rewrite("my_clock()"), Rewrite::Depends(_)));
        assert!(matches!(rewrite("public.now()"), Rewrite::Depends(_)));
    }

    #[test]
    fn a_foreign_key_locks_both_tables() {
        let entries = forecast(
            "ALTER TABLE a.child ADD FOREIGN KEY (p) REFERENCES a.parent (id) NOT VALID",
            17,
        );
        let tables: Vec<_> = entries.iter().map(|e| e.target_name().unwrap()).collect();
        assert_eq!(tables, ["a.child", "a.parent"]);
        assert!(
            entries
                .iter()
                .all(|e| e.lock == Some(LockMode::ShareRowExclusive) && e.scan == Scan::No)
        );
    }

    #[test]
    fn newer_syntax_is_not_known_on_an_older_server() {
        for (sql, since) in [
            (
                "ALTER TABLE t ADD COLUMN c int GENERATED ALWAYS AS (1) VIRTUAL",
                18,
            ),
            ("ALTER TABLE t ADD CONSTRAINT n NOT NULL c", 18),
            ("ALTER TABLE t ALTER COLUMN c SET EXPRESSION AS (2)", 17),
        ] {
            assert!(!one(sql, since - 1).is_known(), "{sql}");
            assert!(one(sql, since).is_known(), "{sql}");
        }
    }

    #[test]
    fn conflicts_follow_the_server_table() {
        use LockMode::*;
        assert!(!Share.conflicts_with(Share));
        assert!(Share.conflicts_with(RowExclusive));
        assert!(!RowExclusive.conflicts_with(RowExclusive));
        assert!(!ShareUpdateExclusive.conflicts_with(RowExclusive));
        assert!(AccessExclusive.conflicts_with(AccessShare));
        assert!(!Exclusive.conflicts_with(AccessShare));
        assert!(Exclusive.conflicts_with(RowShare));
        for a in LockMode::ALL {
            for b in LockMode::ALL {
                assert_eq!(a.conflicts_with(b), b.conflicts_with(a));
            }
        }
    }
}
