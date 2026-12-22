//! Tells catalog look-ups from data reads.
//!
//! HipaaStrict keeps table rows away from the model. A query that only reads
//! PostgreSQL's own metadata (`information_schema`, `pg_catalog`) returns no
//! patient data, and without it the assistant cannot even list tables. So
//! `run_select` is allowed under HipaaStrict when this module can show the
//! statement touches nothing but catalog metadata. Anything it cannot prove,
//! including a parse failure, stays blocked.

use nexql_policy::{PolicyError, parse_statement, select_table_refs, sql};
use pg_query::NodeEnum;

/// Catalog relations that can hold real values (sampled column statistics,
/// query text with literals, large objects, credentials). Never allowed.
const VALUE_BEARING: &[&str] = &[
    "pg_statistic",
    "pg_statistic_ext",
    "pg_statistic_ext_data",
    "pg_stats",
    "pg_stats_ext",
    "pg_stats_ext_exprs",
    "pg_stat_statements",
    "pg_stat_statements_info",
    "pg_stat_activity",
    "pg_stat_replication",
    "pg_stat_subscription",
    "pg_stat_progress_copy",
    "pg_largeobject",
    "pg_authid",
    "pg_shadow",
    "pg_user_mapping",
    "pg_user_mappings",
    "pg_subscription",
    "pg_foreign_server",
    "pg_file_settings",
    "pg_hba_file_rules",
    "pg_prepared_statements",
    "pg_cursors",
];

/// Functions that are safe because they report metadata or are pure scalars
/// and aggregates. Matched on the bare name; a schema other than `pg_catalog`
/// is refused first.
const SAFE_FUNCTIONS: &[&str] = &[
    "count",
    "sum",
    "min",
    "max",
    "avg",
    "array_agg",
    "string_agg",
    "json_agg",
    "jsonb_agg",
    "json_build_object",
    "jsonb_build_object",
    "json_object_agg",
    "jsonb_object_agg",
    "bool_and",
    "bool_or",
    "lower",
    "upper",
    "length",
    "concat",
    "concat_ws",
    "format",
    "nullif",
    "now",
    "version",
    "current_database",
    "current_schema",
    "current_schemas",
    "current_user",
    "session_user",
    "current_setting",
    "format_type",
    "obj_description",
    "col_description",
    "shobj_description",
    "has_table_privilege",
    "has_schema_privilege",
    "has_database_privilege",
    "has_column_privilege",
    "has_function_privilege",
    "has_sequence_privilege",
    "unnest",
    "generate_series",
    "array_to_string",
    "string_to_array",
    "array_length",
    "cardinality",
    "regexp_replace",
    "replace",
    "substr",
    "substring",
    "trim",
    "btrim",
    "ltrim",
    "rtrim",
    "split_part",
    "left",
    "right",
    "to_char",
    "round",
    "floor",
    "ceil",
    "ceiling",
    "abs",
    "row_number",
    "rank",
    "dense_rank",
    "greatest",
    "least",
    "age",
    "date_trunc",
    "extract",
    "quote_ident",
    "quote_literal",
    "oidvectortypes",
    "unnest",
    "pg_typeof",
    "to_regclass",
    "to_regtype",
    "to_regproc",
    "to_regnamespace",
];

/// Prefixes of metadata functions (`pg_get_indexdef`, `pg_relation_size`...).
const SAFE_FUNCTION_PREFIXES: &[&str] = &[
    "pg_get_",
    "pg_table_",
    "pg_relation_",
    "pg_total_",
    "pg_size_",
    "pg_indexes_",
    "pg_database_",
    "pg_is_",
    "pg_has_",
    "pg_tablespace_",
    "pg_postmaster_",
    "pg_conf_",
    "pg_backend_pid",
    "pg_encoding_",
    "pg_column_",
    "pg_describe_",
    "pg_options_",
    "pg_extension_",
];

fn relation_is_catalog(schema: Option<&str>, table: &str) -> bool {
    let table = table.to_ascii_lowercase();
    if VALUE_BEARING.contains(&table.as_str()) {
        return false;
    }
    match schema.map(str::to_ascii_lowercase).as_deref() {
        Some("pg_catalog") | Some("information_schema") => true,
        Some(_) => false,
        // No schema: the search path puts pg_catalog first, so a bare `pg_class`
        // is the catalog's. Bare names that are not pg_* are the user's tables.
        None => table.starts_with("pg_"),
    }
}

fn function_is_safe(schema: Option<&str>, name: &str) -> bool {
    if let Some(s) = schema.map(str::to_ascii_lowercase).as_deref()
        && s != "pg_catalog"
        && s != "information_schema"
    {
        return false;
    }
    let f = name.to_ascii_lowercase();
    SAFE_FUNCTIONS.contains(&f.as_str()) || SAFE_FUNCTION_PREFIXES.iter().any(|p| f.starts_with(p))
}

/// True when `sql` is one or more plain SELECTs over catalog metadata only.
pub fn is_catalog_only(sql: &str) -> bool {
    catalog_only(sql).unwrap_or(false)
}

fn catalog_only(sql: &str) -> Result<bool, PolicyError> {
    let parsed = parse_statement(sql)?;
    if parsed.protobuf.stmts.is_empty() {
        return Ok(false);
    }
    for raw in &parsed.protobuf.stmts {
        match raw.stmt.as_ref().and_then(|n| n.node.as_ref()) {
            Some(NodeEnum::SelectStmt(s)) if s.into_clause.is_none() => {}
            _ => return Ok(false),
        }
    }
    // `tables` has no `WITH` names; it reports a bare name under `public`.
    let tables = select_table_refs(sql)?;
    let relations = sql::relation_refs(sql)?;
    let is_with_name = |name: &str| {
        !tables
            .iter()
            .any(|t| t.schema == "public" && t.name == name)
    };
    Ok(relations
        .iter()
        .filter(|r| r.schema.is_some() || !is_with_name(&r.name))
        .all(|r| relation_is_catalog(r.schema.as_deref(), &r.name))
        && sql::routine_refs(sql)?
            .iter()
            .all(|f| function_is_safe(f.schema.as_deref(), &f.name))
        // `x.name` can also be the call `name(x)`.
        && sql::attribute_refs(sql)?
            .iter()
            .all(|a| !a.any_type || function_is_safe(None, &a.name)))
}

/// The SQL of a tool call, when its input has one (`run_select` takes `sql`).
pub fn sql_of(input: &serde_json::Value) -> Option<&str> {
    input
        .get("sql")
        .or_else(|| input.get("query"))
        .and_then(serde_json::Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_queries_pass() {
        for sql in [
            "SELECT table_schema, table_name, table_type FROM information_schema.tables WHERE table_schema NOT IN ('pg_catalog', 'information_schema') ORDER BY 1, 2;",
            "SELECT c.relname, a.attname, format_type(a.atttypid, a.atttypmod) FROM pg_catalog.pg_class c JOIN pg_attribute a ON a.attrelid = c.oid WHERE c.relkind = 'r'",
            "SELECT schemaname, tablename, indexdef FROM pg_indexes",
            "SELECT nspname, pg_size_pretty(sum(pg_total_relation_size(c.oid))) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace GROUP BY 1",
            "WITH t AS (SELECT oid FROM pg_class) SELECT count(*) FROM t",
            "SELECT version()",
            "SELECT current_database(); SELECT 1",
            "WITH RECURSIVE t AS (SELECT oid, 1 AS n FROM pg_class UNION ALL SELECT oid, n + 1 FROM t WHERE n < 3) SELECT max(n) FROM t",
            "SELECT ARRAY(SELECT a.attname FROM pg_attribute a WHERE a.attrelid = c.oid) FROM pg_class c",
            "SELECT trim(relname), extract(epoch FROM now()), relname::text FROM pg_catalog.pg_class",
        ] {
            assert!(is_catalog_only(sql), "{sql}");
        }
    }

    #[test]
    fn data_and_value_bearing_queries_stay_blocked() {
        for sql in [
            "SELECT * FROM patients",
            "SELECT * FROM public.patients p JOIN pg_class c ON true",
            "SELECT * FROM information_schema.tables, patients",
            "SELECT (SELECT ssn FROM patients LIMIT 1)",
            "SELECT * FROM pg_stats",
            "SELECT most_common_vals FROM pg_catalog.pg_stats",
            "SELECT query FROM pg_stat_statements",
            "SELECT query FROM pg_stat_activity",
            "SELECT query_to_xml('select * from patients', true, false, '')",
            "SELECT my_func()",
            "SELECT * INTO t FROM pg_class",
            "UPDATE pg_class SET relname = 'x'",
            "DELETE FROM patients",
            "SELECT * FROM pg_class; SELECT * FROM patients",
            "SELEC nonsense",
            "",
        ] {
            assert!(!is_catalog_only(sql), "{sql}");
        }
    }
}
