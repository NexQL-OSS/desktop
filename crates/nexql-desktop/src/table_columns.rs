//! Shared table column metadata, primary-key lookup, and type classification
//! used by import, data compare, and table transfer.

use nexql_desktop_engine::{EngineError, PinnedSession, quote_ident, quote_literal};

/// One column of a table, with its PostgreSQL type name and primary-key
/// position (if part of the primary key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableColumn {
    pub name: String,
    pub pg_type: String,
    pub not_null: bool,
    pub default: Option<String>,
    /// 1-based position in the primary key, or `None`.
    pub pk_position: Option<usize>,
    /// Sequence name owned by or referenced by `nextval(...)` on this column,
    /// if any.
    pub sequence: Option<String>,
}

/// Complete column and primary-key metadata for one table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableLayout {
    pub schema: String,
    pub table: String,
    pub columns: Vec<TableColumn>,
    /// Primary-key column names in key order.
    pub primary_key: Vec<String>,
}

impl TableLayout {
    pub fn qualified_name(&self) -> String {
        format!("{}.{}", quote_ident(&self.schema), quote_ident(&self.table))
    }

    /// Columns backed by a sequence (`serial`, `bigserial`, `IDENTITY`, or
    /// `nextval(...)` default).
    pub fn sequence_columns(&self) -> Vec<(&str, &str)> {
        self.columns
            .iter()
            .filter_map(|c| c.sequence.as_deref().map(|seq| (c.name.as_str(), seq)))
            .collect()
    }
}

/// Whether `pg_type` is a text/character type that needs `COLLATE "C"` so
/// different databases and OS locales sort identically.
pub fn is_text_type(pg_type: &str) -> bool {
    let base = pg_type.trim().to_ascii_lowercase();
    let base = base.split('(').next().unwrap_or(&base).trim();
    matches!(
        base,
        "text"
            | "varchar"
            | "character varying"
            | "bpchar"
            | "char"
            | "character"
            | "citext"
            | "name"
    )
}

/// Whether `pg_type` is an integer or numeric type whose values sort
/// numerically rather than lexicographically.
pub fn is_numeric_type(pg_type: &str) -> bool {
    let base = pg_type.trim().to_ascii_lowercase();
    let base = base.split('(').next().unwrap_or(&base).trim();
    matches!(
        base,
        "int2"
            | "int4"
            | "int8"
            | "smallint"
            | "integer"
            | "bigint"
            | "oid"
            | "numeric"
            | "decimal"
            | "float4"
            | "float8"
            | "real"
            | "double precision"
    )
}

/// Parses a `schema.table` or `table` specification, defaulting the schema to
/// `"public"` when omitted.
pub fn parse_table_spec(spec: &str) -> Result<(String, String), String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("Enter a table name (e.g. public.orders).".into());
    }
    let unquote = |s: &str| -> String {
        let s = s.trim();
        if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
            s[1..s.len() - 1].replace("\"\"", "\"")
        } else {
            s.to_string()
        }
    };
    if let Some((schema, table)) = split_qualified(trimmed) {
        let schema = unquote(schema);
        let table = unquote(table);
        if schema.is_empty() || table.is_empty() {
            return Err(format!("Invalid table name: \"{trimmed}\"."));
        }
        Ok((schema, table))
    } else {
        let table = unquote(trimmed);
        if table.is_empty() {
            return Err(format!("Invalid table name: \"{trimmed}\"."));
        }
        Ok(("public".into(), table))
    }
}

/// Splits `a.b` on the first dot outside double quotes.
fn split_qualified(s: &str) -> Option<(&str, &str)> {
    let mut in_quotes = false;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                if in_quotes && bytes.get(i + 1) == Some(&b'"') {
                    i += 2;
                    continue;
                }
                in_quotes = !in_quotes;
            }
            b'.' if !in_quotes => {
                return Some((&s[..i], &s[i + 1..]));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Reads columns, primary key, and sequence ownership for `schema.table`.
pub async fn load_table_layout(
    session: &PinnedSession,
    schema: &str,
    table: &str,
) -> Result<TableLayout, EngineError> {
    let sql = format!(
        "SELECT \
            a.attname, \
            format_type(a.atttypid, a.atttypmod), \
            a.attnotnull, \
            pg_get_expr(d.adbin, d.adrelid), \
            array_position(pk.conkey, a.attnum), \
            pg_get_serial_sequence(format('%I.%I', n.nspname, c.relname), a.attname) \
         FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid \
         LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
         LEFT JOIN pg_catalog.pg_constraint pk ON pk.conrelid = c.oid AND pk.contype = 'p' \
         WHERE n.nspname = {schema_lit} \
           AND c.relname = {table_lit} \
           AND a.attnum > 0 \
           AND NOT a.attisdropped \
         ORDER BY a.attnum",
        schema_lit = quote_literal(schema),
        table_lit = quote_literal(table),
    );
    let rows = session.query_rows(&sql).await?;
    if rows.is_empty() {
        return Err(EngineError::Unsupported(format!(
            "Table {}.{table} was not found or has no columns.",
            schema
        )));
    }
    let mut columns = Vec::with_capacity(rows.len());
    let mut pk_pairs: Vec<(usize, String)> = Vec::new();
    for row in rows {
        let name = row.first().cloned().flatten().unwrap_or_default();
        let pg_type = row
            .get(1)
            .cloned()
            .flatten()
            .unwrap_or_else(|| "text".into());
        let not_null = row.get(2).and_then(|v| v.as_deref()) == Some("t");
        let default = row.get(3).cloned().flatten();
        let pk_pos = row
            .get(4)
            .and_then(|v| v.as_deref())
            .and_then(|s| s.parse::<usize>().ok());
        let sequence = row.get(5).cloned().flatten().filter(|s| !s.is_empty());
        if let Some(pos) = pk_pos {
            pk_pairs.push((pos, name.clone()));
        }
        columns.push(TableColumn {
            name,
            pg_type,
            not_null,
            default,
            pk_position: pk_pos,
            sequence,
        });
    }
    pk_pairs.sort_by_key(|(pos, _)| *pos);
    let primary_key = pk_pairs.into_iter().map(|(_, name)| name).collect();
    Ok(TableLayout {
        schema: schema.to_string(),
        table: table.to_string(),
        columns,
        primary_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_qualified_and_quoted_table_specs() {
        assert_eq!(
            parse_table_spec("orders").unwrap(),
            ("public".into(), "orders".into())
        );
        assert_eq!(
            parse_table_spec("sales.orders").unwrap(),
            ("sales".into(), "orders".into())
        );
        assert_eq!(
            parse_table_spec("\"My.Schema\".\"Order Items\"").unwrap(),
            ("My.Schema".into(), "Order Items".into())
        );
        assert!(parse_table_spec("   ").is_err());
        assert!(parse_table_spec("public.").is_err());
    }

    #[test]
    fn classifies_text_and_numeric_types() {
        assert!(is_text_type("text"));
        assert!(is_text_type("character varying(255)"));
        assert!(is_text_type("varchar(50)"));
        assert!(!is_text_type("integer"));

        assert!(is_numeric_type("bigint"));
        assert!(is_numeric_type("numeric(18,2)"));
        assert!(is_numeric_type("int4"));
        assert!(!is_numeric_type("text"));
    }
    #[test]
    fn doubled_quotes_stay_inside_quoted_identifiers() {
        assert_eq!(
            parse_table_spec("\"a\"\"b\".\"x.y\"").unwrap(),
            ("a\"b".into(), "x.y".into())
        );
        // A dot inside quotes does not split the name.
        assert_eq!(
            parse_table_spec("\"odd.name\"").unwrap(),
            ("public".into(), "odd.name".into())
        );
        assert!(parse_table_spec("\"\"").is_err());
        // Surrounding whitespace is trimmed from both parts.
        assert_eq!(
            parse_table_spec("  sales . orders ").unwrap(),
            ("sales".into(), "orders".into())
        );
    }

    #[test]
    fn layout_helpers_name_and_list_sequence_columns() {
        let layout = TableLayout {
            schema: "shop".into(),
            table: "order items".into(),
            columns: vec![
                TableColumn {
                    name: "id".into(),
                    pg_type: "bigint".into(),
                    not_null: true,
                    default: Some("nextval('shop.items_id_seq'::regclass)".into()),
                    pk_position: Some(1),
                    sequence: Some("shop.items_id_seq".into()),
                },
                TableColumn {
                    name: "qty".into(),
                    pg_type: "integer".into(),
                    not_null: false,
                    default: None,
                    pk_position: None,
                    sequence: None,
                },
            ],
            primary_key: vec!["id".into()],
        };
        assert_eq!(layout.qualified_name(), "\"shop\".\"order items\"");
        assert_eq!(layout.sequence_columns(), vec![("id", "shop.items_id_seq")]);
    }

    /// A session on `NEXQL_TEST_PG_URL`, or `None` so the test skips.
    async fn live_session() -> Option<PinnedSession> {
        let url = std::env::var("NEXQL_TEST_PG_URL").ok()?;
        let request = crate::profiles::ConnectRequest {
            name: "table-columns-test".into(),
            profile: nexql_conn::ProfileConfig {
                url: Some(url),
                ..Default::default()
            },
            desktop: Default::default(),
            confirmed_fingerprints: Vec::new(),
            ssh_passphrase: None,
            database: None,
        };
        crate::profiles::open_single(
            request,
            nexql_desktop_engine::ActiveQueryRegistry::default(),
        )
        .await
        .ok()
    }

    async fn exec(session: &PinnedSession, sql: &str) {
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        session
            .execute_script(
                uuid::Uuid::new_v4(),
                sql,
                nexql_policy::AccessMode::Admin,
                tx,
            )
            .await
            .unwrap();
        drain.await.unwrap();
    }

    #[tokio::test]
    async fn loads_columns_key_order_and_sequences_from_a_live_server() {
        let Some(session) = live_session().await else {
            eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
            return;
        };
        exec(
            &session,
            "DROP SCHEMA IF EXISTS cov_table_columns CASCADE; \
             CREATE SCHEMA cov_table_columns; \
             CREATE TABLE cov_table_columns.items (\
                id bigserial, \
                code varchar(20) NOT NULL DEFAULT 'x', \
                qty int, \
                note text, \
                PRIMARY KEY (code, id));",
        )
        .await;

        let layout = load_table_layout(&session, "cov_table_columns", "items")
            .await
            .unwrap();
        let names: Vec<&str> = layout.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "code", "qty", "note"]);
        let code = &layout.columns[1];
        assert_eq!(code.pg_type, "character varying(20)");
        assert!(code.not_null);
        assert!(code.default.is_some());
        assert_eq!(code.pk_position, Some(1));
        assert_eq!(layout.columns[0].pk_position, Some(2));
        assert_eq!(layout.columns[2].pk_position, None);
        assert!(!layout.columns[2].not_null);
        assert_eq!(layout.primary_key, ["code", "id"]);
        let seq = layout.columns[0].sequence.clone().expect("serial sequence");
        assert!(seq.ends_with("items_id_seq"), "{seq}");
        assert_eq!(layout.sequence_columns(), vec![("id", seq.as_str())]);
        assert!(is_text_type(&layout.columns[1].pg_type));
        assert!(is_numeric_type(&layout.columns[2].pg_type));

        let missing = load_table_layout(&session, "cov_table_columns", "nope").await;
        assert!(matches!(missing, Err(EngineError::Unsupported(_))));

        exec(&session, "DROP SCHEMA cov_table_columns CASCADE;").await;
    }
}
