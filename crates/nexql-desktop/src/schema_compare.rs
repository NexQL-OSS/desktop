//! Schema Diff, as in pgAdmin: a **source** schema (the reference) compared
//! with a **target** schema (the one to change). The snapshots, the diff and
//! the migration statements come from the shared `nexql_tools::schema_diff`;
//! this module only orients them, orders them for display and wraps the
//! script.
//!
//! The shared diff runs from "current" to "desired", so the target is passed
//! as current and the source as desired: `Added` there means only in the
//! source, `Removed` only in the target.

use nexql_tools::schema_diff::{
    ColumnSnapshot, DiffStatus, SchemaSnapshot, TableDiff, build_migration_statements,
    compute_schema_diff,
};

/// How a table, column, constraint or index compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Presence {
    Different,
    SourceOnly,
    TargetOnly,
    Identical,
}

impl Presence {
    pub const ALL: [Presence; 4] = [
        Self::Different,
        Self::SourceOnly,
        Self::TargetOnly,
        Self::Identical,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Different => "Different",
            Self::SourceOnly => "Only in source",
            Self::TargetOnly => "Only in target",
            Self::Identical => "Identical",
        }
    }

    fn of(status: DiffStatus) -> Self {
        match status {
            DiffStatus::Changed => Self::Different,
            DiffStatus::Added => Self::SourceOnly,
            DiffStatus::Removed => Self::TargetOnly,
            DiffStatus::Unchanged => Self::Identical,
        }
    }
}

/// One side of the comparison: where it was read, for the header, and the
/// schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Side {
    /// `profile / database`.
    pub place: String,
    pub schema: String,
}

impl Side {
    pub fn label(&self) -> String {
        format!("{} · {}", self.place, self.schema)
    }
}

#[derive(Debug, Clone)]
pub struct Comparison {
    pub source: Side,
    pub target: Side,
    pub tables: Vec<TableDiff>,
}

impl Comparison {
    pub fn new(
        source: Side,
        source_snapshot: &SchemaSnapshot,
        target: Side,
        target_snapshot: &SchemaSnapshot,
    ) -> Self {
        let mut tables = compute_schema_diff(target_snapshot, source_snapshot);
        for table in &mut tables {
            // The shared diff walks hash maps: put the parts back in the
            // order the tables declare them, so the script is stable.
            // Ties (a column on each side at the same place) put the
            // source's first, then go by name.
            table.column_diffs.sort_by(|a, b| {
                let key = |c: &nexql_tools::schema_diff::ColumnDiff| {
                    (
                        c.after
                            .as_ref()
                            .or(c.before.as_ref())
                            .map_or(i32::MAX, |col| col.ordinal),
                        c.after.is_none(),
                    )
                };
                key(a).cmp(&key(b)).then_with(|| a.name.cmp(&b.name))
            });
            table.constraint_diffs.sort_by(|a, b| a.name.cmp(&b.name));
            // A primary key, unique or exclusion constraint brings an index
            // of the same name. It is the constraint's: listing it again
            // would show it twice and make the script create it twice.
            let backing: std::collections::HashSet<&str> = table
                .constraint_diffs
                .iter()
                .map(|c| c.name.as_str())
                .collect();
            table
                .index_diffs
                .retain(|i| !backing.contains(i.name.as_str()));
            if table.status == DiffStatus::Changed
                && table
                    .column_diffs
                    .iter()
                    .map(|c| c.status)
                    .chain(table.constraint_diffs.iter().map(|c| c.status))
                    .chain(table.index_diffs.iter().map(|i| i.status))
                    .all(|s| s == DiffStatus::Unchanged)
            {
                table.status = DiffStatus::Unchanged;
            }
            table.index_diffs.sort_by(|a, b| a.name.cmp(&b.name));
        }
        Self {
            source,
            target,
            tables,
        }
    }

    /// How many tables fall in each [`Presence`], in [`Presence::ALL`] order.
    pub fn counts(&self) -> [usize; 4] {
        let mut counts = [0; 4];
        for table in &self.tables {
            let at = Presence::ALL
                .iter()
                .position(|p| *p == Presence::of(table.status))
                .unwrap_or(0);
            counts[at] += 1;
        }
        counts
    }

    pub fn presence(table: &TableDiff) -> Presence {
        Presence::of(table.status)
    }

    /// SQL that makes the target match the source. Drops stay commented
    /// out, as the shared builder writes them; a script that does not parse
    /// says so at the top rather than being hidden.
    pub fn script(&self) -> String {
        let statements =
            build_migration_statements(&self.target.schema, &self.source.schema, &self.tables);
        let mut out = format!(
            "-- Schema diff: make {} match {}.\n\
             -- Review before running. Drops are left commented out.\n",
            self.target.label(),
            self.source.label()
        );
        if statements.is_empty() {
            out.push_str("-- The schemas match: nothing to change.\n");
            return out;
        }
        let body = statements.join("\n\n");
        if let Err(e) = pg_query::parse(&body, 0) {
            out.push_str(&format!("-- Warning: this script does not parse: {e}\n"));
        }
        out.push('\n');
        out.push_str(&body);
        out.push('\n');
        out
    }
}

/// A column, constraint or index of a compared table, with how it reads on
/// each side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub kind: &'static str,
    pub name: String,
    pub presence: Presence,
    pub source: Option<String>,
    pub target: Option<String>,
}

fn column_text(c: &ColumnSnapshot) -> String {
    let mut text = c.data_type.clone();
    if c.not_null {
        text.push_str(" NOT NULL");
    }
    if let Some(default) = &c.default_value {
        text.push_str(" DEFAULT ");
        text.push_str(default);
    }
    text
}

/// Every part of `table`: columns in declared order, then constraints and
/// indexes by name. `after` is the source side, `before` the target.
pub fn parts(table: &TableDiff) -> Vec<Part> {
    let mut out = Vec::new();
    for c in &table.column_diffs {
        out.push(Part {
            kind: "column",
            name: c.name.clone(),
            presence: Presence::of(c.status),
            source: c.after.as_ref().map(column_text),
            target: c.before.as_ref().map(column_text),
        });
    }
    for c in &table.constraint_diffs {
        out.push(Part {
            kind: "constraint",
            name: c.name.clone(),
            presence: Presence::of(c.status),
            source: c.after.as_ref().map(|s| s.definition.clone()),
            target: c.before.as_ref().map(|s| s.definition.clone()),
        });
    }
    for i in &table.index_diffs {
        out.push(Part {
            kind: "index",
            name: i.name.clone(),
            presence: Presence::of(i.status),
            source: i.after.as_ref().map(|s| s.definition.clone()),
            target: i.before.as_ref().map(|s| s.definition.clone()),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexql_tools::schema_diff::{ConstraintSnapshot, TableSnapshot};

    fn col(name: &str, ty: &str, ordinal: i32) -> ColumnSnapshot {
        ColumnSnapshot {
            column_name: name.into(),
            data_type: ty.into(),
            not_null: false,
            default_value: None,
            ordinal,
        }
    }

    fn table(name: &str, columns: Vec<ColumnSnapshot>) -> TableSnapshot {
        TableSnapshot {
            name: name.into(),
            schema: "s".into(),
            columns,
            constraints: vec![],
            indexes: vec![],
        }
    }

    fn side(schema: &str) -> Side {
        Side {
            place: "demo / shop".into(),
            schema: schema.into(),
        }
    }

    fn compare() -> Comparison {
        let mut id = col("id", "bigint", 1);
        id.not_null = true;
        let mut orders = table(
            "orders",
            vec![
                id.clone(),
                col("total", "numeric(12,2)", 2),
                col("note", "text", 3),
                col("placed_at", "timestamp with time zone", 4),
            ],
        );
        orders.constraints.push(ConstraintSnapshot {
            name: "orders_pkey".into(),
            type_: "p".into(),
            definition: "PRIMARY KEY (id)".into(),
        });
        orders
            .indexes
            .push(nexql_tools::schema_diff::IndexSnapshot {
                name: "orders_pkey".into(),
                definition: "CREATE UNIQUE INDEX orders_pkey ON app.orders USING btree (id)".into(),
                is_unique: true,
                is_primary: true,
            });
        let source = SchemaSnapshot {
            tables: vec![
                orders,
                table("audit", vec![col("at", "date", 1)]),
                table("same", vec![col("x", "int", 1)]),
            ],
        };
        let target = SchemaSnapshot {
            tables: vec![
                table(
                    "orders",
                    vec![
                        id,
                        col("total", "numeric(10,2)", 2),
                        col("legacy", "text", 3),
                    ],
                ),
                table("old_stuff", vec![col("x", "int", 1)]),
                table("same", vec![col("x", "int", 1)]),
            ],
        };
        Comparison::new(side("app"), &source, side("app_v2"), &target)
    }

    #[test]
    fn presence_reads_from_the_source_toward_the_target() {
        let c = compare();
        let of =
            |name: &str| Comparison::presence(c.tables.iter().find(|t| t.name == name).unwrap());
        assert_eq!(of("orders"), Presence::Different);
        assert_eq!(of("audit"), Presence::SourceOnly);
        assert_eq!(of("old_stuff"), Presence::TargetOnly);
        assert_eq!(of("same"), Presence::Identical);
        assert_eq!(c.counts(), [1, 1, 1, 1]);
    }

    #[test]
    fn parts_keep_declared_order_and_say_which_side_holds_what() {
        let c = compare();
        let orders = c.tables.iter().find(|t| t.name == "orders").unwrap();
        let parts = parts(orders);
        let names: Vec<_> = parts.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            ["id", "total", "note", "legacy", "placed_at", "orders_pkey"]
        );
        let total = &parts[1];
        assert_eq!(total.presence, Presence::Different);
        assert_eq!(total.source.as_deref(), Some("numeric(12,2)"));
        assert_eq!(total.target.as_deref(), Some("numeric(10,2)"));
        assert_eq!(parts[3].presence, Presence::TargetOnly);
        assert_eq!(parts[5].presence, Presence::SourceOnly);
    }

    #[test]
    fn the_script_changes_the_target_schema_and_keeps_drops_commented() {
        let script = compare().script();
        assert!(
            script.starts_with(
                "-- Schema diff: make demo / shop · app_v2 match demo / shop · app.\n"
            )
        );
        assert!(!script.contains("does not parse"), "{script}");
        assert!(
            script.contains("CREATE TABLE \"app_v2\".\"audit\""),
            "{script}"
        );
        assert!(script.contains(
            "ALTER TABLE \"app_v2\".\"orders\"\n  ALTER COLUMN \"total\" TYPE numeric(12,2);"
        ));
        assert!(script.contains("ADD CONSTRAINT \"orders_pkey\" PRIMARY KEY (id);"));
        // The key's own index is not created a second time.
        assert!(
            !script.contains("CREATE UNIQUE INDEX orders_pkey"),
            "{script}"
        );
        // Added columns come in declared order.
        let note = script.find("ADD COLUMN \"note\"").unwrap();
        let placed = script.find("ADD COLUMN \"placed_at\"").unwrap();
        assert!(note < placed);
        assert!(script.contains("-- DROP TABLE \"app_v2\".\"old_stuff\";"));
        assert!(script.contains("--   DROP COLUMN \"legacy\";"));
        assert!(!script.contains("\nDROP "));
    }

    #[test]
    fn matching_schemas_need_no_script() {
        let snap = SchemaSnapshot {
            tables: vec![table("t", vec![col("x", "int", 1)])],
        };
        let c = Comparison::new(side("a"), &snap, side("b"), &snap);
        assert_eq!(c.counts(), [0, 0, 0, 1]);
        assert!(
            c.script()
                .ends_with("-- The schemas match: nothing to change.\n")
        );
    }
}
