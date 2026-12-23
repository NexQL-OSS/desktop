//! Searching the rows of many tables for a text: which tables and columns to
//! look at, one read-only statement per table, and the SELECT behind a hit.
//! Every name goes through `quote_ident` and every value through
//! `quote_literal`.

use nexql_desktop_engine::{quote_ident, quote_literal};

type Rows = [Vec<Option<String>>];

/// Tables this big get a warning before they are searched.
const LARGE_BYTES: i64 = 1024 * 1024 * 1024;
const LARGE_ROWS: i64 = 5_000_000;
/// The most rows kept for one search, over all tables.
pub const MAX_HITS: usize = 5000;
/// The most characters shown of one matching value.
const SNIPPET: usize = 200;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MatchMode {
    #[default]
    Contains,
    Exact,
    Regex,
}

impl MatchMode {
    pub const ALL: [Self; 3] = [Self::Contains, Self::Exact, Self::Regex];

    pub fn label(self) -> &'static str {
        match self {
            Self::Contains => "Contains",
            Self::Exact => "Exact",
            Self::Regex => "Regular expression",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchOptions {
    pub needle: String,
    pub mode: MatchMode,
    pub match_case: bool,
    pub all_types: bool,
    /// Rows per table.
    pub limit: u32,
    /// Seconds per table.
    pub timeout: u32,
}

impl SearchOptions {
    pub fn check(&self) -> Result<(), String> {
        if self.needle.is_empty() {
            return Err("Type the text to look for.".into());
        }
        if self.needle.contains('\0') {
            return Err("PostgreSQL text cannot hold a zero byte.".into());
        }
        Ok(())
    }
}

/// A number typed in a field, kept within `1..=max`.
pub fn number(text: &str, default: u32, max: u32) -> u32 {
    text.trim().parse().unwrap_or(default).clamp(1, max)
}

/// A schema, or one table of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeItem {
    pub schema: String,
    pub table: Option<String>,
}

impl ScopeItem {
    pub fn label(&self) -> String {
        match &self.table {
            Some(table) => format!("{}.{table}", self.schema),
            None => self.schema.clone(),
        }
    }
}

/// Reads `sales, public.orders, "My Schema"."a.b"`. Names are taken as typed,
/// so capitals work without quotes; quotes are for dots and commas.
pub fn parse_scope(text: &str) -> Result<Vec<ScopeItem>, String> {
    let mut items = Vec::new();
    let mut parts = vec![String::new()];
    let mut quoted = false;
    let mut chars = text.chars().chain([',']).peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                parts.last_mut().expect("never empty").push('"');
            }
            '"' => quoted = !quoted,
            '.' if !quoted => parts.push(String::new()),
            ',' if !quoted => {
                let names: Vec<String> = std::mem::replace(&mut parts, vec![String::new()])
                    .iter()
                    .map(|p| p.trim().to_string())
                    .collect();
                match names.as_slice() {
                    [only] if only.is_empty() => {}
                    [schema] => items.push(ScopeItem {
                        schema: schema.clone(),
                        table: None,
                    }),
                    [schema, table] if !schema.is_empty() && !table.is_empty() => {
                        items.push(ScopeItem {
                            schema: schema.clone(),
                            table: Some(table.clone()),
                        });
                    }
                    _ => {
                        return Err(format!(
                            "\"{}\" is not a schema or schema.table.",
                            names.join(".")
                        ));
                    }
                }
            }
            c => parts.last_mut().expect("never empty").push(c),
        }
    }
    if quoted {
        return Err("A quote is not closed.".into());
    }
    Ok(items)
}

/// Lists the searchable columns and the primary key of every table in
/// `scope` (blank: all but the system's). Sizes come from the planner's
/// numbers, so no table is locked or read. Partitions are searched through
/// their parent.
pub fn plan_sql(scope: &[ScopeItem], all_types: bool) -> String {
    let schemas: Vec<String> = scope
        .iter()
        .filter(|i| i.table.is_none())
        .map(|i| quote_literal(&i.schema))
        .collect();
    let named: Vec<String> = scope
        .iter()
        .filter_map(|i| {
            let table = i.table.as_ref()?;
            Some(format!(
                "(n.nspname = {} AND c.relname = {})",
                quote_literal(&i.schema),
                quote_literal(table)
            ))
        })
        .collect();
    let mut wanted = Vec::new();
    if scope.is_empty() {
        wanted.push(
            "(c.relkind IN ('r', 'p', 'm') AND NOT c.relispartition \
             AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_')"
                .to_string(),
        );
    }
    if !schemas.is_empty() {
        wanted.push(format!(
            "(c.relkind IN ('r', 'p', 'm') AND NOT c.relispartition AND n.nspname IN ({}))",
            schemas.join(", ")
        ));
    }
    if !named.is_empty() {
        // Views and foreign tables only when asked for by name: reading one
        // can cost anything.
        wanted.push(format!(
            "(c.relkind IN ('r', 'p', 'm', 'v', 'f') AND ({}))",
            named.join(" OR ")
        ));
    }
    let searchable = if all_types {
        "true"
    } else {
        "(ty.typcategory IN ('S', 'E') OR ty.typname IN ('json', 'jsonb', 'xml'))"
    };
    format!(
        "SET LOCAL statement_timeout = '30s';\n\
         WITH rel AS (\n\
           SELECT c.oid, n.nspname, c.relname, s.known, s.rows, s.bytes\n\
             FROM pg_catalog.pg_class c\n\
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace\n\
            CROSS JOIN LATERAL (\n\
              WITH RECURSIVE t(oid) AS (\n\
                SELECT c.oid\n\
                UNION ALL\n\
                SELECT i.inhrelid FROM pg_catalog.pg_inherits i JOIN t ON i.inhparent = t.oid)\n\
              SELECT bool_and(p.reltuples >= 0) AS known,\n\
                     sum(greatest(p.reltuples, 0))::bigint AS rows,\n\
                     (sum(p.relpages::bigint + coalesce(o.relpages, 0))\n\
                       * current_setting('block_size')::bigint)::bigint AS bytes\n\
                FROM t JOIN pg_catalog.pg_class p ON p.oid = t.oid AND p.relkind <> 'p'\n\
                LEFT JOIN pg_catalog.pg_class o ON o.oid = p.reltoastrelid) s\n\
            WHERE ({})\n\
              AND has_schema_privilege(n.oid, 'USAGE')\n\
           OFFSET 0)\n\
         SELECT rel.oid::text, rel.nspname::text, rel.relname::text,\n\
                CASE WHEN rel.known THEN rel.rows::text END, rel.bytes::text,\n\
                a.attname::text, ({searchable})::text,\n\
                array_position(k.conkey, a.attnum)::text, cardinality(k.conkey)::text\n\
           FROM rel\n\
           JOIN pg_catalog.pg_attribute a ON a.attrelid = rel.oid AND a.attnum > 0 AND NOT a.attisdropped\n\
           JOIN pg_catalog.pg_type ty ON ty.oid = a.atttypid\n\
           LEFT JOIN pg_catalog.pg_constraint k ON k.conrelid = rel.oid AND k.contype = 'p'\n\
          WHERE has_column_privilege(rel.oid, a.attnum, 'SELECT')\n\
          ORDER BY rel.nspname, rel.relname, a.attnum",
        wanted.join(" OR ")
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TablePlan {
    pub schema: String,
    pub name: String,
    /// The planner's numbers; `None` when it has none.
    pub rows: Option<i64>,
    pub bytes: i64,
    pub columns: Vec<String>,
    /// The primary key, when the role may read all of it.
    pub key: Vec<String>,
}

impl TablePlan {
    pub fn label(&self) -> String {
        format!("{}.{}", self.schema, self.name)
    }

    fn quoted(&self) -> String {
        format!("{}.{}", quote_ident(&self.schema), quote_ident(&self.name))
    }

    pub fn is_large(&self) -> bool {
        self.bytes >= LARGE_BYTES || self.rows.is_some_and(|r| r >= LARGE_ROWS)
    }
}

/// The tables with at least one column to search.
pub fn parse_plan(rows: &Rows) -> Vec<TablePlan> {
    let mut tables: Vec<TablePlan> = Vec::new();
    let mut keys: Vec<(usize, String)> = Vec::new();
    let mut key_len = 0;
    let mut oid = String::new();
    // A key with a part the role may not read identifies nothing.
    let close = |tables: &mut Vec<TablePlan>, keys: &mut Vec<(usize, String)>, len: usize| {
        keys.sort();
        let keys = std::mem::take(keys);
        if let Some(table) = tables.last_mut()
            && keys.len() == len
        {
            table.key = keys.into_iter().map(|(_, name)| name).collect();
        }
    };
    for row in rows {
        let col = |i: usize| row.get(i).cloned().flatten();
        let this = col(0).unwrap_or_default();
        if this != oid || tables.is_empty() {
            close(&mut tables, &mut keys, key_len);
            oid = this;
            key_len = col(8).and_then(|n| n.parse().ok()).unwrap_or(0);
            tables.push(TablePlan {
                schema: col(1).unwrap_or_default(),
                name: col(2).unwrap_or_default(),
                rows: col(3).and_then(|n| n.parse().ok()),
                bytes: col(4).and_then(|n| n.parse().ok()).unwrap_or(0),
                ..TablePlan::default()
            });
        }
        let name = col(5).unwrap_or_default();
        if let Some(at) = col(7).and_then(|n| n.parse().ok()) {
            keys.push((at, name.clone()));
        }
        if col(6).as_deref() == Some("true")
            && let Some(table) = tables.last_mut()
        {
            table.columns.push(name);
        }
    }
    close(&mut tables, &mut keys, key_len);
    tables.retain(|t| !t.columns.is_empty());
    tables
}

/// The parts of `scope` that gave no table.
pub fn not_found(scope: &[ScopeItem], tables: &[TablePlan]) -> Vec<String> {
    scope
        .iter()
        .filter(|i| {
            !tables
                .iter()
                .any(|t| t.schema == i.schema && i.table.as_ref().is_none_or(|n| *n == t.name))
        })
        .map(ScopeItem::label)
        .collect()
}

/// `needle` as a LIKE pattern that finds it anywhere, with `!` as the escape
/// character so backslashes need no care.
fn like_pattern(needle: &str) -> String {
    let mut out = String::from("%");
    for c in needle.chars() {
        if matches!(c, '%' | '_' | '!') {
            out.push('!');
        }
        out.push(c);
    }
    out.push('%');
    out
}

fn condition(column: &str, o: &SearchOptions) -> String {
    let value = format!("{}::text", quote_ident(column));
    let needle = quote_literal(&o.needle);
    match (o.mode, o.match_case) {
        (MatchMode::Contains, case) => format!(
            "{value} {} {} ESCAPE '!'",
            if case { "LIKE" } else { "ILIKE" },
            quote_literal(&like_pattern(&o.needle))
        ),
        (MatchMode::Exact, true) => format!("{value} = {needle}"),
        (MatchMode::Exact, false) => format!("lower({value}) = lower({needle})"),
        (MatchMode::Regex, true) => format!("{value} ~ {needle}"),
        (MatchMode::Regex, false) => format!("{value} ~* {needle}"),
    }
}

/// The part of a matching value to show: around the match, where it is known.
fn snippet(column: &str, o: &SearchOptions) -> String {
    let value = format!("{}::text", quote_ident(column));
    if o.mode == MatchMode::Contains {
        let needle = quote_literal(&o.needle);
        format!(
            "substr({value}, greatest(1, strpos(lower({value}), lower({needle})) - 40), {SNIPPET})"
        )
    } else {
        format!("left({value}, {SNIPPET})")
    }
}

/// Finds the rows of `table`: its key, then one column per searched column
/// that is NULL where that column does not match. Run it in a READ ONLY
/// transaction; the timeout lasts as long as that does.
pub fn search_sql(table: &TablePlan, o: &SearchOptions) -> String {
    let conditions: Vec<String> = table.columns.iter().map(|c| condition(c, o)).collect();
    let fields: Vec<String> = table
        .key
        .iter()
        .map(|k| format!("{}::text", quote_ident(k)))
        .chain(
            table
                .columns
                .iter()
                .zip(&conditions)
                .map(|(c, cond)| format!("CASE WHEN {cond} THEN {} END", snippet(c, o))),
        )
        .collect();
    format!(
        "SET LOCAL statement_timeout = '{}s';\nSELECT {}\n  FROM {}\n WHERE {}\n LIMIT {}",
        o.timeout,
        fields.join(",\n       "),
        table.quoted(),
        conditions.join("\n    OR "),
        o.limit
    )
}

/// One matching row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hit {
    /// The values of the table's key, in its order.
    pub key: Vec<String>,
    /// The matching columns, as indexes into the table's, with the text.
    pub matches: Vec<(usize, String)>,
}

pub fn parse_hits(table: &TablePlan, rows: &Rows) -> Vec<Hit> {
    let keys = table.key.len();
    rows.iter()
        .map(|row| Hit {
            key: row.iter().take(keys).flatten().cloned().collect(),
            matches: row
                .iter()
                .skip(keys)
                .enumerate()
                .filter_map(|(i, v)| Some((i, v.clone()?)))
                .collect(),
        })
        .collect()
}

/// A SELECT for the row of `hit`: by its key, or without one by the search
/// itself on the columns that matched.
pub fn open_sql(table: &TablePlan, hit: &Hit, o: &SearchOptions) -> String {
    let filters: Vec<String> = if !table.key.is_empty() && hit.key.len() == table.key.len() {
        table
            .key
            .iter()
            .zip(&hit.key)
            .map(|(k, v)| format!("{} = {}", quote_ident(k), quote_literal(v)))
            .collect()
    } else {
        hit.matches
            .iter()
            .filter_map(|(i, _)| table.columns.get(*i))
            .map(|c| condition(c, o))
            .collect()
    };
    format!(
        "SELECT *\n  FROM {}\n WHERE {}\n LIMIT 100;\n",
        table.quoted(),
        filters.join("\n   AND ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(needle: &str, mode: MatchMode, match_case: bool) -> SearchOptions {
        SearchOptions {
            needle: needle.into(),
            mode,
            match_case,
            all_types: false,
            limit: 20,
            timeout: 10,
        }
    }

    fn table() -> TablePlan {
        TablePlan {
            schema: "public".into(),
            name: "a\"b".into(),
            columns: vec!["name".into(), "note".into()],
            key: vec!["id".into()],
            ..TablePlan::default()
        }
    }

    #[test]
    fn like_wildcards_are_plain_text() {
        assert_eq!(like_pattern("50%_!\\"), "%50!%!_!!\\%");
        assert_eq!(
            condition("c", &options("5%", MatchMode::Contains, true)),
            "\"c\"::text LIKE '%5!%%' ESCAPE '!'"
        );
    }

    #[test]
    fn each_mode_has_its_operator() {
        let c = |mode, case| condition("c", &options("it's", mode, case));
        assert!(c(MatchMode::Contains, false).contains(" ILIKE "));
        assert_eq!(c(MatchMode::Exact, true), "\"c\"::text = 'it''s'");
        assert_eq!(
            c(MatchMode::Exact, false),
            "lower(\"c\"::text) = lower('it''s')"
        );
        assert_eq!(c(MatchMode::Regex, true), "\"c\"::text ~ 'it''s'");
        assert_eq!(c(MatchMode::Regex, false), "\"c\"::text ~* 'it''s'");
    }

    #[test]
    fn a_table_search_is_one_bounded_select() {
        let sql = search_sql(&table(), &options("x", MatchMode::Exact, true));
        assert!(sql.starts_with("SET LOCAL statement_timeout = '10s';\nSELECT \"id\"::text"));
        assert!(sql.contains("FROM \"public\".\"a\"\"b\""));
        assert!(sql.ends_with("LIMIT 20"));
        let select = sql.split_once('\n').unwrap().1;
        assert!(nexql_desktop_engine::ensure_read_only(select).is_ok());
        for sql in [
            plan_sql(&[], false),
            plan_sql(&parse_scope("a, b.c").unwrap(), true),
        ] {
            let select = sql.split_once('\n').unwrap().1;
            assert!(pg_query::parse(select, 0).is_ok(), "{select}");
        }
    }

    #[test]
    fn reads_the_scope_as_typed() {
        let labels = |t: &str| -> Vec<String> {
            parse_scope(t)
                .unwrap()
                .iter()
                .map(ScopeItem::label)
                .collect()
        };
        assert!(labels(" , ").is_empty());
        assert_eq!(labels("sales, public.Orders"), ["sales", "public.Orders"]);
        let quoted = parse_scope("\"My, S\".\"a.b\"").unwrap();
        assert_eq!(quoted[0].schema, "My, S");
        assert_eq!(quoted[0].table.as_deref(), Some("a.b"));
        assert!(parse_scope("a.b.c").is_err());
        assert!(parse_scope("a.").is_err());
        assert!(parse_scope("\"a").is_err());
    }

    #[test]
    fn groups_columns_by_table() {
        let row = |oid: &str, name: &str, col: &str, text: bool, key: Option<&str>, len: &str| {
            vec![
                Some(oid.to_string()),
                Some("s".into()),
                Some(name.into()),
                Some("6000000".into()),
                Some("8192".into()),
                Some(col.into()),
                Some(text.to_string()),
                key.map(Into::into),
                Some(len.into()),
            ]
        };
        let rows = [
            row("1", "t", "b", true, Some("2"), "2"),
            row("1", "t", "a", false, Some("1"), "2"),
            row("2", "half_key", "x", true, Some("1"), "2"),
            row("3", "numbers", "n", false, None, "0"),
        ];
        let plan = parse_plan(&rows);
        assert_eq!(plan.len(), 2, "a table without text is left out");
        assert_eq!(plan[0].key, ["a", "b"]);
        assert_eq!(plan[0].columns, ["b"]);
        assert!(plan[0].is_large());
        assert!(plan[1].key.is_empty(), "part of the key is not readable");
        let scope = parse_scope("s, s.numbers").unwrap();
        assert_eq!(not_found(&scope, &plan), ["s.numbers"]);
    }

    #[test]
    fn opens_a_row_by_key_or_by_match() {
        let o = options("x", MatchMode::Exact, true);
        let hits = parse_hits(&table(), &[vec![Some("7".into()), None, Some("x".into())]]);
        assert_eq!(hits[0].matches, vec![(1, "x".to_string())]);
        assert!(open_sql(&table(), &hits[0], &o).contains("WHERE \"id\" = '7'"));
        let no_key = TablePlan {
            key: Vec::new(),
            ..table()
        };
        let hits = parse_hits(&no_key, &[vec![None, Some("x".into())]]);
        assert!(open_sql(&no_key, &hits[0], &o).contains("WHERE \"note\"::text = 'x'"));
    }

    #[test]
    fn numbers_stay_in_range() {
        assert_eq!(number("", 20, 200), 20);
        assert_eq!(number("0", 20, 200), 1);
        assert_eq!(number("9999", 20, 200), 200);
    }
}
