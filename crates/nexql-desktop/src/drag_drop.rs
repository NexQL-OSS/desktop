//! Pure payload and formatting logic for dragging objects from the Explorer
//! into the SQL / Notebook editors or NexQL Bot chat.

use nexql_desktop_engine::{DbObject, ForeignKeyEdge, catalog};

use crate::scripts::ChildKind;

/// One side of a foreign-key join: its relation and the name that qualifies
/// its columns in the statement.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ForeignKeySide<'a> {
    pub schema: Option<&'a str>,
    pub table: &'a str,
    pub qualifier: &'a str,
}

/// The conditions of every foreign key between `a` and `b`, as
/// `(constraint name, condition)`, in the order they appear in `fks`.
///
/// A composite key's column pairs are joined with `AND`. `a_first` puts `a`'s
/// column on the left of each equality; otherwise the referencing (from) side
/// is on the left. `quote` writes each qualifier and column name.
pub(crate) fn foreign_key_conditions(
    fks: &[ForeignKeyEdge],
    a: &ForeignKeySide<'_>,
    b: &ForeignKeySide<'_>,
    a_first: bool,
    quote: &dyn Fn(&str) -> String,
) -> Vec<(String, String)> {
    struct Group {
        key: (String, String, String, String, String),
        constraint: String,
        condition: String,
    }
    let matches = |side: &ForeignKeySide<'_>, schema: &str, table: &str| {
        side.table == table && side.schema.is_none_or(|s| s == schema)
    };
    let mut groups: Vec<Group> = Vec::new();
    for fk in fks {
        let a_is_from =
            matches(a, &fk.from_schema, &fk.from_table) && matches(b, &fk.to_schema, &fk.to_table);
        let b_is_from =
            matches(b, &fk.from_schema, &fk.from_table) && matches(a, &fk.to_schema, &fk.to_table);
        // On a self-join both hold; taking the first names `a` the from side.
        let a_is_from = if a_is_from {
            true
        } else if b_is_from {
            false
        } else {
            continue;
        };
        let (a_col, b_col) = if a_is_from {
            (&fk.from_column, &fk.to_column)
        } else {
            (&fk.to_column, &fk.from_column)
        };
        let left_is_a = a_first || a_is_from;
        let (left, right) = if left_is_a {
            ((a.qualifier, a_col), (b.qualifier, b_col))
        } else {
            ((b.qualifier, b_col), (a.qualifier, a_col))
        };
        let piece = format!(
            "{}.{} = {}.{}",
            quote(left.0),
            quote(left.1),
            quote(right.0),
            quote(right.1)
        );
        let key = (
            fk.constraint_name.clone(),
            fk.from_schema.clone(),
            fk.from_table.clone(),
            fk.to_schema.clone(),
            fk.to_table.clone(),
        );
        if let Some(group) = groups.iter_mut().find(|g| g.key == key) {
            group.condition.push_str(" AND ");
            group.condition.push_str(&piece);
        } else {
            groups.push(Group {
                key,
                constraint: fk.constraint_name.clone(),
                condition: piece,
            });
        }
    }
    groups
        .into_iter()
        .map(|g| (g.constraint, g.condition))
        .collect()
}

/// Something dragged out of the Explorer sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExplorerDrag {
    Object(DbObject),
    Part {
        object: DbObject,
        kind: ChildKind,
        name: String,
        detail: String,
    },
    Schema {
        name: String,
    },
    SavedQuery {
        title: String,
        sql: String,
    },
    QueryError {
        message: String,
        sql: String,
    },
    ResultCell {
        column: String,
        value: String,
        row_json: String,
        row_num: usize,
    },
}

impl ExplorerDrag {
    /// Short display label for the floating drag preview pill.
    pub fn label(&self) -> String {
        match self {
            Self::Object(o) => format!("{}.{}", o.schema, o.name),
            Self::Part { object, name, .. } => format!("{}.{name}", object.name),
            Self::Schema { name } => name.clone(),
            Self::SavedQuery { title, .. } => title.clone(),
            Self::QueryError { .. } => "Query error".into(),
            Self::ResultCell {
                column, row_num, ..
            } => format!("row {row_num} · {column}"),
        }
    }

    /// Raw SQL snippet inserted into an editor when this item is dropped.
    pub fn sql_text(&self) -> String {
        match self {
            Self::Object(o) => o.qualified_name(),
            Self::Part { name, .. } => catalog::quote_ident(name),
            Self::Schema { name } => catalog::quote_ident(name),
            Self::SavedQuery { sql, .. } => sql.clone(),
            Self::QueryError { sql, .. } => sql.clone(),
            Self::ResultCell { value, .. } => {
                if value.eq_ignore_ascii_case("NULL") {
                    "NULL".into()
                } else if value.parse::<f64>().is_ok_and(f64::is_finite) {
                    value.clone()
                } else {
                    format!("'{}'", value.replace('\'', "''"))
                }
            }
        }
    }

    /// SQL snippet with smart leading whitespace relative to `existing[..cursor]`.
    pub fn sql_insert_text(&self, existing: &str, cursor: usize) -> String {
        let raw = self.sql_text();
        if matches!(self, Self::SavedQuery { .. }) && existing.trim().is_empty() {
            return raw;
        }
        let cursor = cursor.min(existing.len());
        let before = existing.get(..cursor).unwrap_or("");
        let needs_space = before.chars().next_back().is_some_and(|c| {
            !c.is_whitespace()
                && !matches!(c, '(' | ',' | '.')
                && (c.is_alphanumeric() || matches!(c, '_' | ')' | '"' | '\''))
        });
        if needs_space { format!(" {raw}") } else { raw }
    }

    /// Ready-to-run `SELECT ... FROM ... LIMIT 100;` snippet for `Shift+Drop` on
    /// a table/view/materialized view.
    #[allow(dead_code)]
    pub fn sql_select_snippet(&self) -> Option<String> {
        self.sql_select_snippet_with_columns(&[])
    }

    /// Like [`Self::sql_select_snippet`], listing explicit quoted column names
    /// when `columns` has 1..=12 entries.
    pub fn sql_select_snippet_with_columns(&self, columns: &[String]) -> Option<String> {
        match self {
            Self::Object(o)
                if o.kind.is_relation() && o.kind != nexql_desktop_engine::ObjectKind::Sequence =>
            {
                let select_list = if !columns.is_empty() && columns.len() <= 12 {
                    columns
                        .iter()
                        .map(|c| catalog::quote_ident(c))
                        .collect::<Vec<_>>()
                        .join(", ")
                } else {
                    "*".to_string()
                };
                Some(format!(
                    "SELECT {select_list}\nFROM {}\nLIMIT 100;\n",
                    o.qualified_name()
                ))
            }
            _ => None,
        }
    }

    /// Returns a `JOIN ... ON ...` clause if `existing_sql` already mentions a
    /// table linked to `self` by a foreign key in `fks`.
    pub fn sql_join_snippet(&self, existing_sql: &str, fks: &[ForeignKeyEdge]) -> Option<String> {
        let Self::Object(target) = self else {
            return None;
        };
        if existing_sql.trim().is_empty() {
            return None;
        }
        let target_side = ForeignKeySide {
            schema: Some(&target.schema),
            table: &target.name,
            qualifier: &target.name,
        };
        for fk in fks {
            let other = if fk.from_schema == target.schema
                && fk.from_table == target.name
                && sql_mentions_table(existing_sql, &fk.to_table)
            {
                (&fk.to_schema, &fk.to_table)
            } else if fk.to_schema == target.schema
                && fk.to_table == target.name
                && sql_mentions_table(existing_sql, &fk.from_table)
            {
                (&fk.from_schema, &fk.from_table)
            } else {
                continue;
            };
            let other_side = ForeignKeySide {
                schema: Some(other.0),
                table: other.1,
                qualifier: other.1,
            };
            let conditions =
                foreign_key_conditions(fks, &target_side, &other_side, true, &catalog::quote_ident);
            if let Some((_, condition)) = conditions.first() {
                return Some(format!("\nJOIN {} ON {condition}", target.qualified_name()));
            }
        }
        None
    }

    /// `@`-mention label used when this item is dropped into NexQL Bot chat.
    pub fn mention_label(&self, conn_prefix: Option<&str>) -> String {
        let prefix = match conn_prefix {
            Some(p) if !p.is_empty() => format!("{p}:"),
            _ => String::new(),
        };
        match self {
            Self::Object(o) => format!("{prefix}{}.{}", o.schema, o.name),
            Self::Part { object, name, .. } => {
                format!("{prefix}{}.{}.{}", object.schema, object.name, name)
            }
            Self::Schema { name } => format!("{prefix}{name}"),
            Self::SavedQuery { title, .. } => format!("query:{}", title.replace(' ', "_")),
            Self::QueryError { .. } => "query-error".into(),
            Self::ResultCell {
                column, row_num, ..
            } => format!("row-{row_num}.{column}"),
        }
    }

    /// Human-readable kind label (e.g. `"Table"`, `"Column"`, `"Schema"`).
    #[allow(dead_code)]
    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::Object(o) => o.kind.label(),
            Self::Part { kind, .. } => kind.label(),
            Self::Schema { .. } => "Schema",
            Self::SavedQuery { .. } => "Saved query",
            Self::QueryError { .. } => "Query error",
            Self::ResultCell { .. } => "Result cell",
        }
    }
}

fn sql_mentions_table(sql: &str, table: &str) -> bool {
    let haystack = sql.to_ascii_lowercase();
    let needle = table.to_ascii_lowercase();
    if needle.is_empty() {
        return false;
    }
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut from = 0;
    while let Some(rel) = haystack[from..].find(&needle) {
        let start = from + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || !is_ident(haystack.as_bytes()[start - 1]);
        let right_ok = end == haystack.len() || !is_ident(haystack.as_bytes()[end]);
        if left_ok && right_ok {
            return true;
        }
        from = end;
    }
    false
}

#[cfg(test)]
mod tests {
    use nexql_desktop_engine::ObjectKind;

    use super::*;

    fn sample_table(schema: &str, name: &str) -> DbObject {
        DbObject {
            oid: 42,
            schema: schema.to_string(),
            name: name.to_string(),
            kind: ObjectKind::Table,
            row_estimate: Some(10),
            arguments: None,
            from_extension: false,
        }
    }

    #[test]
    fn sql_text_quotes_identifiers_when_needed() {
        let table = ExplorerDrag::Object(sample_table("public", "order items"));
        assert_eq!(table.sql_text(), r#""public"."order items""#);

        let col = ExplorerDrag::Part {
            object: sample_table("public", "orders"),
            kind: ChildKind::Column,
            name: "user_id".into(),
            detail: "bigint".into(),
        };
        assert_eq!(col.sql_text(), r#""user_id""#);

        let quoted_col = ExplorerDrag::Part {
            object: sample_table("public", "orders"),
            kind: ChildKind::Column,
            name: "Order Total".into(),
            detail: "numeric".into(),
        };
        assert_eq!(quoted_col.sql_text(), r#""Order Total""#);

        let schema = ExplorerDrag::Schema {
            name: "analytics".into(),
        };
        assert_eq!(schema.sql_text(), r#""analytics""#);

        let saved = ExplorerDrag::SavedQuery {
            title: "Active users".into(),
            sql: "SELECT * FROM users;".into(),
        };
        assert_eq!(saved.sql_text(), "SELECT * FROM users;");
    }

    #[test]
    fn sql_insert_text_applies_smart_spacing() {
        let table = ExplorerDrag::Object(sample_table("public", "orders"));
        assert_eq!(table.sql_insert_text("", 0), r#""public"."orders""#);
        assert_eq!(table.sql_insert_text("FROM ", 5), r#""public"."orders""#);
        assert_eq!(table.sql_insert_text("SELECT", 6), r#" "public"."orders""#);
        assert_eq!(table.sql_insert_text("public.", 7), r#""public"."orders""#);
        assert_eq!(table.sql_insert_text("SELECT (", 8), r#""public"."orders""#);
        assert_eq!(table.sql_insert_text("a,", 2), r#""public"."orders""#);
        assert_eq!(table.sql_insert_text("func()", 6), r#" "public"."orders""#);

        let saved = ExplorerDrag::SavedQuery {
            title: "All".into(),
            sql: "SELECT 1;".into(),
        };
        assert_eq!(saved.sql_insert_text("   ", 3), "SELECT 1;");
        assert_eq!(saved.sql_insert_text("SELECT 0;", 9), "SELECT 1;");
    }

    #[test]
    fn mention_label_formats_with_and_without_connection_prefix() {
        let table = ExplorerDrag::Object(sample_table("public", "orders"));
        assert_eq!(table.mention_label(None), "public.orders");
        assert_eq!(table.mention_label(Some("prod")), "prod:public.orders");

        let col = ExplorerDrag::Part {
            object: sample_table("public", "orders"),
            kind: ChildKind::Column,
            name: "total".into(),
            detail: "numeric".into(),
        };
        assert_eq!(col.mention_label(None), "public.orders.total");
        assert_eq!(col.mention_label(Some("prod")), "prod:public.orders.total");

        let schema = ExplorerDrag::Schema {
            name: "sales".into(),
        };
        assert_eq!(schema.mention_label(None), "sales");
        assert_eq!(schema.mention_label(Some("prod")), "prod:sales");

        let saved = ExplorerDrag::SavedQuery {
            title: "Top buyers".into(),
            sql: "SELECT 1".into(),
        };
        assert_eq!(saved.mention_label(None), "query:Top_buyers");
        assert_eq!(saved.mention_label(Some("prod")), "query:Top_buyers");
    }

    #[test]
    fn sql_select_snippet_only_applies_to_relations() {
        let table = ExplorerDrag::Object(sample_table("public", "orders"));
        assert_eq!(
            table.sql_select_snippet().as_deref(),
            Some("SELECT *\nFROM \"public\".\"orders\"\nLIMIT 100;\n")
        );

        let schema = ExplorerDrag::Schema {
            name: "public".into(),
        };
        assert!(schema.sql_select_snippet().is_none());

        let with_cols = table
            .sql_select_snippet_with_columns(&["id".into(), "total".into()])
            .unwrap();
        assert_eq!(
            with_cols,
            "SELECT \"id\", \"total\"\nFROM \"public\".\"orders\"\nLIMIT 100;\n"
        );

        let err = ExplorerDrag::QueryError {
            message: "syntax error".into(),
            sql: "SELEC 1".into(),
        };
        assert_eq!(err.mention_label(None), "query-error");
        assert_eq!(err.kind_label(), "Query error");
    }

    #[test]
    fn sql_join_snippet_matches_both_fk_directions() {
        let fks = vec![nexql_desktop_engine::ForeignKeyEdge {
            constraint_name: "orders_user_id_fkey".into(),
            from_schema: "public".into(),
            from_table: "orders".into(),
            from_column: "user_id".into(),
            to_schema: "public".into(),
            to_table: "users".into(),
            to_column: "id".into(),
        }];
        let orders = ExplorerDrag::Object(sample_table("public", "orders"));
        let users = ExplorerDrag::Object(sample_table("public", "users"));

        assert_eq!(
            orders
                .sql_join_snippet("SELECT * FROM users", &fks)
                .as_deref(),
            Some("\nJOIN \"public\".\"orders\" ON \"orders\".\"user_id\" = \"users\".\"id\"")
        );
        assert_eq!(
            users
                .sql_join_snippet("SELECT * FROM orders", &fks)
                .as_deref(),
            Some("\nJOIN \"public\".\"users\" ON \"users\".\"id\" = \"orders\".\"user_id\"")
        );
        assert!(
            orders
                .sql_join_snippet("SELECT * FROM products", &fks)
                .is_none()
        );
    }

    #[test]
    fn result_cell_formats_sql_and_mention() {
        let cell_num = ExplorerDrag::ResultCell {
            column: "total".into(),
            value: "42.5".into(),
            row_json: r#"{"total":42.5}"#.into(),
            row_num: 3,
        };
        assert_eq!(cell_num.sql_text(), "42.5");
        assert_eq!(cell_num.mention_label(None), "row-3.total");

        let cell_txt = ExplorerDrag::ResultCell {
            column: "name".into(),
            value: "O'Brien".into(),
            row_json: r#"{"name":"O'Brien"}"#.into(),
            row_num: 1,
        };
        assert_eq!(cell_txt.sql_text(), "'O''Brien'");
    }
}
