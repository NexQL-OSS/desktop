//! SQL autocomplete from the live catalog, and syntax diagnostics from the
//! PostgreSQL parser.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::rc::Rc;

use crate::drag_drop::ForeignKeySide;
use crate::snippets::{Expanded, Snippet, expand, in_text};
use gpui_kit::component::input::{
    CompletionProvider, DefinitionProvider, HoverProvider, Rope, RopeExt as _,
};
use gpui_kit::{App, Task, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    Hover, HoverContents, LocationLink, MarkedString, TextEdit,
};
use nexql_desktop_engine::{
    CatalogColumn, DbObject, ForeignKeyEdge, ObjectKind, PARSER_MAJOR, TableInfo, split_statements,
};

const MAX_SUGGESTIONS: usize = 60;

const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "GROUP BY",
    "ORDER BY",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "JOIN",
    "LEFT JOIN",
    "RIGHT JOIN",
    "FULL JOIN",
    "CROSS JOIN",
    "INNER JOIN",
    "ON",
    "USING",
    "AS",
    "AND",
    "OR",
    "NOT",
    "IN",
    "EXISTS",
    "BETWEEN",
    "LIKE",
    "ILIKE",
    "IS NULL",
    "IS NOT NULL",
    "DISTINCT",
    "UNION",
    "UNION ALL",
    "INTERSECT",
    "EXCEPT",
    "WITH",
    "RECURSIVE",
    "INSERT INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE FROM",
    "RETURNING",
    "ON CONFLICT",
    "DO NOTHING",
    "DO UPDATE",
    "CREATE TABLE",
    "CREATE INDEX",
    "CREATE VIEW",
    "ALTER TABLE",
    "DROP TABLE",
    "TRUNCATE",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "EXPLAIN",
    "ANALYZE",
    "VACUUM",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "COALESCE",
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "NOW()",
    "CURRENT_TIMESTAMP",
    "OVER",
    "PARTITION BY",
    "DESC",
    "ASC",
    "NULLS LAST",
    "TRUE",
    "FALSE",
    "NULL",
];

/// What autocomplete knows about the connected database.
#[derive(Debug, Default)]
pub struct SchemaIndex {
    pub objects: Vec<DbObject>,
    pub columns: Vec<CatalogColumn>,
    pub foreign_keys: Vec<ForeignKeyEdge>,
    /// Details read for a table when it is opened, for marks the column list
    /// does not carry.
    pub table_info: BTreeMap<(String, String), TableInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    Column,
    Relation,
    Schema,
    Function,
    Keyword,
    Condition,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub text: String,
    pub detail: String,
    pub kind: CandidateKind,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Byte range of the identifier that ends at `offset`.
fn word_before(text: &str, offset: usize) -> Range<usize> {
    let start = text[..offset]
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_word(*c))
        .last()
        .map_or(offset, |(i, _)| i);
    start..offset
}

/// Writes a name so PostgreSQL reads it back unchanged.
pub(crate) fn insertable(name: &str) -> String {
    let plain = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if plain {
        name.to_string()
    } else {
        nexql_desktop_engine::quote_ident(name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SqlTokenKind {
    Word { value: String, quoted: bool },
    Dot,
    Comma,
    Other,
}

/// PostgreSQL folds unquoted identifiers to lower case; quoted ones keep
/// their case.
fn normalized_word(value: &str, quoted: bool) -> String {
    if quoted {
        value.to_string()
    } else {
        value.to_ascii_lowercase()
    }
}

#[derive(Debug, Clone)]
struct SqlToken {
    kind: SqlTokenKind,
    start: usize,
    end: usize,
}

fn dollar_string_len(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    if bytes.first() != Some(&b'$') {
        return None;
    }
    let tag_end = bytes.iter().skip(1).position(|b| *b == b'$')? + 1;
    let tag = &rest[1..tag_end];
    if !tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let open = tag_end + 1;
    Some(
        rest[open..]
            .find(&rest[..open])
            .map_or(rest.len(), |n| open + n + open),
    )
}

/// Splits SQL into words, dots and other punctuation, skipping strings and
/// comments so their contents never look like SQL.
fn tokens(sql: &str) -> Vec<SqlToken> {
    let mut out = Vec::new();
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = sql[i..].chars().next().unwrap_or_default();
        if c.is_whitespace() {
            i += c.len_utf8();
            continue;
        }
        if sql[i..].starts_with("--") {
            i = sql[i + 2..]
                .find('\n')
                .map_or(bytes.len(), |n| i + 2 + n + 1);
            continue;
        }
        if sql[i..].starts_with("/*") {
            let mut depth = 1;
            let mut j = i + 2;
            while j < bytes.len() && depth > 0 {
                if sql[j..].starts_with("/*") {
                    depth += 1;
                    j += 2;
                } else if sql[j..].starts_with("*/") {
                    depth -= 1;
                    j += 2;
                } else {
                    j += sql[j..].chars().next().map_or(1, char::len_utf8);
                }
            }
            i = j;
            continue;
        }
        if c == '\'' {
            let start = i;
            let escapes = i > 0
                && matches!(bytes[i - 1], b'e' | b'E')
                && !(i > 1
                    && (bytes[i - 2].is_ascii_alphanumeric()
                        || bytes[i - 2] == b'_'
                        || bytes[i - 2] == b'$'));
            let mut j = i + 1;
            while j < bytes.len() {
                if escapes && bytes[j] == b'\\' {
                    j += 1;
                    if let Some(ch) = sql[j..].chars().next() {
                        j += ch.len_utf8();
                    }
                } else if bytes[j] == b'\'' {
                    if bytes.get(j + 1) == Some(&b'\'') {
                        j += 2;
                    } else {
                        j += 1;
                        break;
                    }
                } else {
                    j += sql[j..].chars().next().map_or(1, char::len_utf8);
                }
            }
            let end = j.min(bytes.len());
            out.push(SqlToken {
                kind: SqlTokenKind::Other,
                start,
                end,
            });
            i = end;
            continue;
        }
        if c == '"' {
            let start = i;
            let mut value = String::new();
            let mut j = i + 1;
            while j < bytes.len() {
                if bytes[j] == b'"' {
                    if bytes.get(j + 1) == Some(&b'"') {
                        value.push('"');
                        j += 2;
                    } else {
                        j += 1;
                        break;
                    }
                } else {
                    let ch = sql[j..].chars().next().unwrap_or_default();
                    value.push(ch);
                    j += ch.len_utf8();
                }
            }
            out.push(SqlToken {
                kind: SqlTokenKind::Word {
                    value,
                    quoted: true,
                },
                start,
                end: j,
            });
            i = j;
            continue;
        }
        if c == '$'
            && let Some(len) = dollar_string_len(&sql[i..])
        {
            let start = i;
            i += len;
            out.push(SqlToken {
                kind: SqlTokenKind::Other,
                start,
                end: i,
            });
            continue;
        }
        if is_word(c) {
            let start = i;
            while i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap_or_default();
                if is_word(ch) {
                    i += ch.len_utf8();
                } else {
                    break;
                }
            }
            out.push(SqlToken {
                kind: SqlTokenKind::Word {
                    value: sql[start..i].to_string(),
                    quoted: false,
                },
                start,
                end: i,
            });
            continue;
        }
        if c == '.' {
            out.push(SqlToken {
                kind: SqlTokenKind::Dot,
                start: i,
                end: i + 1,
            });
            i += 1;
            continue;
        }
        if c == ',' {
            out.push(SqlToken {
                kind: SqlTokenKind::Comma,
                start: i,
                end: i + 1,
            });
            i += 1;
            continue;
        }
        out.push(SqlToken {
            kind: SqlTokenKind::Other,
            start: i,
            end: i + c.len_utf8(),
        });
        i += c.len_utf8();
    }
    out
}

fn keyword(token: &SqlToken) -> Option<&str> {
    match &token.kind {
        SqlTokenKind::Word {
            value,
            quoted: false,
        } => Some(value.as_str()),
        _ => None,
    }
}

fn is_keyword(token: &SqlToken, word: &str) -> bool {
    keyword(token).is_some_and(|w| w.eq_ignore_ascii_case(word))
}

fn is_clause_word(token: &SqlToken) -> bool {
    const CLAUSES: &[&str] = &[
        "LEFT",
        "RIGHT",
        "INNER",
        "FULL",
        "CROSS",
        "NATURAL",
        "ON",
        "USING",
        "WHERE",
        "GROUP",
        "ORDER",
        "HAVING",
        "LIMIT",
        "OFFSET",
        "UNION",
        "INTERSECT",
        "EXCEPT",
        "RETURNING",
        "WINDOW",
        "FETCH",
        "FOR",
        "WITH",
        "SET",
        "VALUES",
        "SELECT",
        "FROM",
        "JOIN",
        "UPDATE",
        "INTO",
        "DELETE",
        "INSERT",
        "AS",
    ];
    keyword(token).is_some_and(|w| {
        let upper = w.to_ascii_uppercase();
        CLAUSES.contains(&upper.as_str()) || KEYWORDS.contains(&upper.as_str())
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TableRef {
    schema: Option<String>,
    table: String,
    alias: Option<String>,
    join: bool,
    keyword_index: usize,
    end_token: usize,
}

impl TableRef {
    fn qualifier(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.table)
    }
}

fn parse_table_ref(
    tokens: &[SqlToken],
    start: usize,
    keyword_index: usize,
    join: bool,
) -> Option<(TableRef, usize)> {
    let mut j = start;
    let mut parts = Vec::new();
    if let Some(SqlTokenKind::Word { value, quoted }) = tokens.get(j).map(|t| &t.kind) {
        parts.push(normalized_word(value, *quoted));
        j += 1;
        while matches!(tokens.get(j).map(|t| &t.kind), Some(SqlTokenKind::Dot))
            && matches!(
                tokens.get(j + 1).map(|t| &t.kind),
                Some(SqlTokenKind::Word { .. })
            )
        {
            if let Some(SqlTokenKind::Word { value, quoted }) = tokens.get(j + 1).map(|t| &t.kind) {
                parts.push(normalized_word(value, *quoted));
            }
            j += 2;
        }
    }
    if parts.is_empty() {
        return None;
    }
    let table = parts.pop().unwrap_or_default();
    let schema = parts.pop();
    let mut end_token = j - 1;
    let mut alias = None;
    if tokens.get(j).is_some_and(|t| is_keyword(t, "AS")) {
        if let Some(SqlTokenKind::Word { value, quoted }) = tokens.get(j + 1).map(|t| &t.kind) {
            alias = Some(normalized_word(value, *quoted));
            j += 2;
            end_token = j - 1;
        }
    } else if let Some(SqlTokenKind::Word { value, quoted }) = tokens.get(j).map(|t| &t.kind)
        && (*quoted || !is_clause_word(&tokens[j]))
    {
        alias = Some(normalized_word(value, *quoted));
        j += 1;
        end_token = j - 1;
    }
    Some((
        TableRef {
            schema,
            table,
            alias,
            join,
            keyword_index,
            end_token,
        },
        j,
    ))
}

/// Relations named in `tokens` after FROM, JOIN, UPDATE or INTO, with their
/// aliases. Positions index into `tokens`.
fn parse_relations(tokens: &[SqlToken]) -> Vec<TableRef> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let Some(word) = keyword(&tokens[i]) else {
            i += 1;
            continue;
        };
        let upper = word.to_ascii_uppercase();
        if !matches!(upper.as_str(), "FROM" | "JOIN" | "UPDATE" | "INTO") {
            i += 1;
            continue;
        }
        let Some((first, mut next)) = parse_table_ref(tokens, i + 1, i, upper == "JOIN") else {
            i += 1;
            continue;
        };
        out.push(first);
        if upper == "FROM" {
            while matches!(tokens.get(next).map(|t| &t.kind), Some(SqlTokenKind::Comma)) {
                let Some((relation, after)) = parse_table_ref(tokens, next + 1, i, false) else {
                    break;
                };
                out.push(relation);
                next = after;
            }
        }
        i += 1;
    }
    out
}

/// A CROSS JOIN or NATURAL JOIN has no join condition to complete.
fn is_unconditional_join(tokens: &[SqlToken], join_index: usize) -> bool {
    let mut i = join_index;
    while i > 0
        && keyword(&tokens[i - 1]).is_some_and(|w| {
            matches!(
                w.to_ascii_lowercase().as_str(),
                "left" | "right" | "inner" | "full" | "outer"
            )
        })
    {
        i -= 1;
    }
    i > 0
        && keyword(&tokens[i - 1])
            .is_some_and(|w| matches!(w.to_ascii_lowercase().as_str(), "cross" | "natural"))
}

/// Conditions offered after `JOIN <table> [AS] [alias] ` and
/// `JOIN <table> [AS] [alias] ON `.
fn join_candidates(
    index: &SchemaIndex,
    text: &str,
    offset: usize,
    statement: &str,
    statement_start: usize,
) -> Vec<Candidate> {
    if in_text(text, offset) {
        return Vec::new();
    }
    let cursor = offset.saturating_sub(statement_start);
    if cursor == 0 || cursor > statement.len() {
        return Vec::new();
    }
    let before_cursor = &statement[..cursor];
    if !before_cursor
        .chars()
        .next_back()
        .is_some_and(char::is_whitespace)
    {
        return Vec::new();
    }
    let all = tokens(statement);
    if all
        .iter()
        .find(|t| t.start >= cursor)
        .is_some_and(|t| is_keyword(t, "ON") || is_keyword(t, "USING"))
    {
        return Vec::new();
    }
    let before: Vec<SqlToken> = all.iter().filter(|t| t.end <= cursor).cloned().collect();
    let Some(last) = before.last() else {
        return Vec::new();
    };
    let gap = &statement[last.end..cursor];
    if gap.is_empty() || !gap.chars().all(char::is_whitespace) {
        return Vec::new();
    }
    let last_idx = before.len() - 1;
    let relations = parse_relations(&before);
    let Some(joined) = relations.iter().rev().find(|r| r.join) else {
        return Vec::new();
    };
    if is_unconditional_join(&before, joined.keyword_index) {
        return Vec::new();
    }
    let after_on = if last_idx == joined.end_token {
        false
    } else if last_idx == joined.end_token + 1 && is_keyword(&before[last_idx], "ON") {
        true
    } else {
        return Vec::new();
    };
    let quote: &dyn Fn(&str) -> String = &insertable;
    let joined_side = ForeignKeySide {
        schema: joined.schema.as_deref(),
        table: &joined.table,
        qualifier: joined.qualifier(),
    };
    let mut out = Vec::new();
    for earlier in relations
        .iter()
        .filter(|r| r.keyword_index < joined.keyword_index)
    {
        let earlier_side = ForeignKeySide {
            schema: earlier.schema.as_deref(),
            table: &earlier.table,
            qualifier: earlier.qualifier(),
        };
        for (constraint, condition) in crate::drag_drop::foreign_key_conditions(
            &index.foreign_keys,
            &joined_side,
            &earlier_side,
            false,
            quote,
        ) {
            let text = if after_on {
                condition
            } else {
                format!("ON {condition}")
            };
            out.push(Candidate {
                text,
                detail: constraint,
                kind: CandidateKind::Condition,
            });
        }
    }
    out
}

/// `(alias or table name, table name)` for every relation named after FROM,
/// JOIN, UPDATE or INTO.
fn referenced_tables(statement: &str) -> Vec<(String, String)> {
    let words: Vec<String> = statement
        .split(|c: char| !(is_word(c) || c == '.' || c == '"'))
        .filter(|w| !w.is_empty())
        .map(|w| w.replace('"', ""))
        .collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let keyword = words[i].to_ascii_uppercase();
        if matches!(keyword.as_str(), "FROM" | "JOIN" | "UPDATE" | "INTO")
            && let Some(reference) = words.get(i + 1)
        {
            let table = reference
                .rsplit('.')
                .next()
                .unwrap_or(reference)
                .to_string();
            let mut alias = words.get(i + 2).cloned();
            if alias
                .as_deref()
                .is_some_and(|a| a.eq_ignore_ascii_case("AS"))
            {
                alias = words.get(i + 3).cloned();
            }
            let alias = alias.filter(|a| {
                let upper = a.to_ascii_uppercase();
                !KEYWORDS.contains(&upper.as_str())
                    && !matches!(
                        upper.as_str(),
                        "LEFT" | "RIGHT" | "INNER" | "FULL" | "CROSS"
                    )
            });
            out.push((table.clone(), table.clone()));
            if let Some(alias) = alias {
                out.push((alias, table));
            }
        }
        i += 1;
    }
    out
}

/// The statement that contains `offset`, or the whole text if it cannot be split.
fn statement_span(text: &str, offset: usize) -> Range<usize> {
    if let Ok(statements) = split_statements(text) {
        if let Some(statement) = statements
            .iter()
            .find(|s| s.start_byte <= offset && offset <= s.end_byte)
        {
            return statement.start_byte..statement.end_byte;
        }
        // Whitespace after a statement still belongs to it, not to the whole
        // script.
        if let Some(statement) = statements.iter().rev().find(|s| {
            s.end_byte <= offset
                && text
                    .get(s.end_byte..offset)
                    .is_some_and(|gap| gap.trim().is_empty())
        }) {
            return statement.start_byte..offset;
        }
    }
    0..text.len()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IdentPart {
    value: String,
}

/// The dotted identifier around `offset`, from its first to its last part.
fn ident_chain_at(tokens: &[SqlToken], offset: usize) -> Option<Vec<IdentPart>> {
    let index = tokens.iter().position(|t| {
        matches!(t.kind, SqlTokenKind::Word { .. }) && t.start <= offset && offset <= t.end
    })?;
    let mut first = index;
    while first >= 2
        && tokens[first - 1].kind == SqlTokenKind::Dot
        && matches!(tokens[first - 2].kind, SqlTokenKind::Word { .. })
    {
        first -= 2;
    }
    let mut last = index;
    while last + 2 < tokens.len()
        && tokens[last + 1].kind == SqlTokenKind::Dot
        && matches!(tokens[last + 2].kind, SqlTokenKind::Word { .. })
    {
        last += 2;
    }
    let mut parts = Vec::new();
    let mut i = first;
    loop {
        let SqlTokenKind::Word { value, quoted } = &tokens[i].kind else {
            return None;
        };
        parts.push(IdentPart {
            value: normalized_word(value, *quoted),
        });
        if i == last {
            break;
        }
        i += 2;
    }
    Some(parts)
}

/// Resolves a name to an object: `public` wins when several schemas have it,
/// else the first schema by name.
fn resolve_object<'a>(
    index: &'a SchemaIndex,
    schema: Option<&str>,
    name: &str,
) -> Option<&'a DbObject> {
    let mut found = index
        .objects
        .iter()
        .filter(|o| o.name == name && schema.is_none_or(|s| o.schema == s));
    if schema.is_some() {
        return found.next();
    }
    let found: Vec<&DbObject> = found.collect();
    if let Some(public) = found.iter().find(|o| o.schema == "public") {
        return Some(*public);
    }
    let mut best: Option<&DbObject> = None;
    for object in found {
        match best {
            None => best = Some(object),
            Some(current) if object.schema < current.schema => {
                best = Some(object);
            }
            _ => {}
        }
    }
    best
}

fn relation_for_qualifier<'a>(relations: &'a [TableRef], qualifier: &str) -> Option<&'a TableRef> {
    let alias: Vec<&TableRef> = relations
        .iter()
        .filter(|r| r.alias.as_deref().is_some_and(|a| a == qualifier))
        .collect();
    if let Some(first) = alias.first() {
        return alias
            .iter()
            .all(|r| r.table == first.table && r.schema == first.schema)
            .then_some(*first);
    }
    let tables: Vec<&TableRef> = relations.iter().filter(|r| r.table == qualifier).collect();
    let first = tables.first()?;
    tables
        .iter()
        .all(|r| r.schema == first.schema)
        .then_some(*first)
}

fn column_for<'a>(
    index: &'a SchemaIndex,
    relation: &TableRef,
    column: &str,
) -> Option<&'a CatalogColumn> {
    let schema = relation
        .schema
        .clone()
        .or_else(|| resolve_object(index, None, &relation.table).map(|o| o.schema.clone()));
    let mut found = index.columns.iter().filter(|c| {
        c.table == relation.table
            && c.name == column
            && relation.schema.as_deref().is_none_or(|s| c.schema == s)
            && schema.as_deref().is_none_or(|s| c.schema == s)
    });
    let first = found.next()?;
    found
        .all(|c| c.schema == first.schema && c.table == first.table)
        .then_some(first)
}

fn column_in_scope<'a>(
    index: &'a SchemaIndex,
    relations: &[TableRef],
    column: &str,
) -> Option<&'a CatalogColumn> {
    let mut found: Option<&CatalogColumn> = None;
    for relation in relations {
        let Some(candidate) = column_for(index, relation, column) else {
            continue;
        };
        match found {
            None => found = Some(candidate),
            Some(current)
                if current.schema == candidate.schema && current.table == candidate.table => {}
            Some(_) => return None,
        }
    }
    found
}

fn md(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if c.is_control() {
            out.push(' ');
        } else if c.is_ascii_punctuation() {
            out.push('\\');
            out.push(c);
        } else {
            out.push(c);
        }
    }
    out
}

fn qualified_md(schema: &str, table: &str) -> String {
    format!("{}.{}", md(schema), md(table))
}

fn foreign_key_targets(
    index: &SchemaIndex,
    schema: &str,
    table: &str,
    column: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    for fk in &index.foreign_keys {
        if fk.from_schema == schema && fk.from_table == table && fk.from_column == column {
            let target = format!(
                "{}.{}.{}",
                md(&fk.to_schema),
                md(&fk.to_table),
                md(&fk.to_column)
            );
            if !out.contains(&target) {
                out.push(target);
            }
        }
    }
    out
}

fn hover_for_object(index: &SchemaIndex, object: &DbObject) -> Option<String> {
    if !object.kind.is_relation() || object.kind == ObjectKind::Sequence {
        return None;
    }
    let info = index
        .table_info
        .get(&(object.schema.clone(), object.name.clone()));
    let columns: Vec<(String, String)> = if let Some(info) = info {
        info.columns
            .iter()
            .map(|c| (c.name.clone(), c.type_name.clone()))
            .collect()
    } else {
        index
            .columns
            .iter()
            .filter(|c| c.schema == object.schema && c.table == object.name)
            .map(|c| (c.name.clone(), c.type_name.clone()))
            .collect()
    };
    let primary_keys: BTreeSet<String> = info
        .map(|info| {
            info.primary_key
                .iter()
                .filter_map(|attnum| info.columns.iter().find(|c| c.attnum == *attnum))
                .map(|c| c.name.clone())
                .collect()
        })
        .unwrap_or_default();
    let mut lines = vec![format!(
        "**{}** — {}",
        qualified_md(&object.schema, &object.name),
        md(object.kind.label())
    )];
    if !columns.is_empty() {
        lines.push(String::new());
        for (name, ty) in columns.iter().take(20) {
            let mut line = format!("- {} {}", md(name), md(ty));
            if primary_keys.contains(name) {
                line.push_str(" · primary key");
            }
            let references = foreign_key_targets(index, &object.schema, &object.name, name);
            if !references.is_empty() {
                line.push_str(" · foreign key → ");
                line.push_str(&references.join(", "));
            }
            lines.push(line);
        }
        if columns.len() > 20 {
            lines.push(String::new());
            lines.push(format!("and {} more", columns.len() - 20));
        }
    }
    Some(lines.join("\n"))
}

fn hover_for_column(index: &SchemaIndex, column: &CatalogColumn) -> String {
    let qualified = format!(
        "{}.{}.{}",
        md(&column.schema),
        md(&column.table),
        md(&column.name)
    );
    let mut details = vec![md(&column.type_name)];
    if let Some(info) = index
        .table_info
        .get(&(column.schema.clone(), column.table.clone()))
        && let Some(found) = info.columns.iter().find(|c| c.name == column.name)
    {
        details.push(if found.not_null {
            "not null".to_string()
        } else {
            "nullable".to_string()
        });
    }
    let references = foreign_key_targets(index, &column.schema, &column.table, &column.name);
    if !references.is_empty() {
        details.push(format!("references {}", references.join(", ")));
    }
    format!("**{qualified}**\n\n{}", details.join(" · "))
}

/// Hover text for the name under `offset`, as Markdown safe for database names.
pub fn hover(index: &SchemaIndex, text: &str, offset: usize) -> Option<String> {
    let span = statement_span(text, offset);
    let statement = text.get(span.clone())?;
    let position = offset.saturating_sub(span.start);
    if position > statement.len() {
        return None;
    }
    let toks = tokens(statement);
    let chain = ident_chain_at(&toks, position)?;
    let relations = parse_relations(&toks);
    let parts: Vec<&str> = chain.iter().map(|p| p.value.as_str()).collect();
    match parts.as_slice() {
        [name] => {
            if let Some(relation) = relations
                .iter()
                .find(|r| r.alias.as_deref().is_some_and(|a| a == *name))
                && let Some(object) =
                    resolve_object(index, relation.schema.as_deref(), &relation.table)
            {
                return hover_for_object(index, object);
            }
            if let Some(relation) = relations.iter().find(|r| r.table == *name)
                && let Some(object) =
                    resolve_object(index, relation.schema.as_deref(), &relation.table)
            {
                return hover_for_object(index, object);
            }
            if let Some(column) = column_in_scope(index, &relations, name) {
                return Some(hover_for_column(index, column));
            }
            resolve_object(index, None, name).and_then(|object| hover_for_object(index, object))
        }
        [qualifier, name] => {
            if let Some(relation) = relation_for_qualifier(&relations, qualifier)
                && let Some(column) = column_for(index, relation, name)
            {
                return Some(hover_for_column(index, column));
            }
            resolve_object(index, Some(qualifier), name)
                .and_then(|object| hover_for_object(index, object))
        }
        [schema, table, column] => {
            let relation = TableRef {
                schema: Some((*schema).to_string()),
                table: (*table).to_string(),
                alias: None,
                join: false,
                keyword_index: 0,
                end_token: 0,
            };
            column_for(index, &relation, column).map(|c| hover_for_column(index, c))
        }
        _ => None,
    }
}

/// The object whose page a Ctrl+click at `offset` opens, if it names a table,
/// view or function.
pub fn definition(index: &SchemaIndex, text: &str, offset: usize) -> Option<DbObject> {
    let span = statement_span(text, offset);
    let statement = text.get(span.clone())?;
    let position = offset.saturating_sub(span.start);
    if position > statement.len() {
        return None;
    }
    let toks = tokens(statement);
    let chain = ident_chain_at(&toks, position)?;
    let relations = parse_relations(&toks);
    let parts: Vec<&str> = chain.iter().map(|p| p.value.as_str()).collect();
    let object = match parts.as_slice() {
        [name] => {
            if let Some(relation) = relations.iter().find(|r| r.table == *name) {
                resolve_object(index, relation.schema.as_deref(), &relation.table)?
            } else {
                if column_in_scope(index, &relations, name).is_some() {
                    return None;
                }
                resolve_object(index, None, name)?
            }
        }
        [qualifier, name] => {
            if let Some(relation) = relation_for_qualifier(&relations, qualifier)
                && column_for(index, relation, name).is_some()
            {
                return None;
            }
            resolve_object(index, Some(qualifier), name)?
        }
        _ => return None,
    };
    let opens = matches!(
        object.kind,
        ObjectKind::Table
            | ObjectKind::PartitionedTable
            | ObjectKind::ForeignTable
            | ObjectKind::View
            | ObjectKind::MaterializedView
            | ObjectKind::Function
            | ObjectKind::Procedure
    );
    opens.then(|| object.clone())
}

/// Suggestions for the cursor at byte `offset`, with the range they replace.
pub fn complete(index: &SchemaIndex, text: &str, offset: usize) -> (Range<usize>, Vec<Candidate>) {
    let word = word_before(text, offset);
    let prefix = text[word.clone()].to_ascii_lowercase();
    let matches = |name: &str| name.to_ascii_lowercase().starts_with(&prefix);
    let span = statement_span(text, word.start);
    let statement = text.get(span.clone()).unwrap_or(text);
    let join = join_candidates(index, text, offset, statement, span.start);
    if !join.is_empty() {
        return (word, join);
    }
    let tables = referenced_tables(statement);
    let mut out = Vec::new();
    let column = |c: &CatalogColumn| Candidate {
        text: insertable(&c.name),
        detail: format!("{} · {}", c.type_name, c.table),
        kind: CandidateKind::Column,
    };
    let relation = |o: &DbObject| Candidate {
        text: insertable(&o.name),
        detail: format!("{} in {}", o.kind.label(), o.schema),
        kind: if matches!(o.kind, ObjectKind::Function | ObjectKind::Procedure) {
            CandidateKind::Function
        } else {
            CandidateKind::Relation
        },
    };

    if text[..word.start].ends_with('.') {
        // `qualifier.` offers a schema's objects or a table's columns.
        let dot = word.start - 1;
        let qualifier_range = word_before(text, dot);
        let qualifier = text[qualifier_range].to_string();
        out.extend(
            index
                .objects
                .iter()
                .filter(|o| o.schema == qualifier && matches(&o.name))
                .map(relation),
        );
        if out.is_empty() {
            let table = tables
                .iter()
                .find(|(alias, _)| alias.eq_ignore_ascii_case(&qualifier))
                .map_or(qualifier.as_str(), |(_, table)| table.as_str());
            out.extend(
                index
                    .columns
                    .iter()
                    .filter(|c| c.table.eq_ignore_ascii_case(table) && matches(&c.name))
                    .map(column),
            );
        }
    } else if !prefix.is_empty() {
        let in_scope: BTreeSet<String> =
            tables.iter().map(|(_, t)| t.to_ascii_lowercase()).collect();
        out.extend(
            index
                .columns
                .iter()
                .filter(|c| in_scope.contains(&c.table.to_ascii_lowercase()) && matches(&c.name))
                .map(column),
        );
        out.extend(
            index
                .objects
                .iter()
                .filter(|o| matches(&o.name))
                .map(relation),
        );
        let schemas: BTreeSet<&str> = index.objects.iter().map(|o| o.schema.as_str()).collect();
        out.extend(
            schemas
                .into_iter()
                .filter(|s| matches(s))
                .map(|s| Candidate {
                    text: insertable(s),
                    detail: "schema".into(),
                    kind: CandidateKind::Schema,
                }),
        );
        out.extend(KEYWORDS.iter().filter(|k| matches(k)).map(|k| Candidate {
            text: (*k).to_string(),
            detail: String::new(),
            kind: CandidateKind::Keyword,
        }));
    }
    out.dedup_by(|a, b| a.text == b.text && a.detail == b.detail);
    out.truncate(MAX_SUGGESTIONS);
    (word, out)
}

/// Editor adapter for hover. The index is shared with the app, which refreshes
/// it after connecting.
pub struct SqlHover {
    pub index: Rc<RefCell<SchemaIndex>>,
}

impl HoverProvider for SqlHover {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<anyhow::Result<Option<Hover>>> {
        let source = text.to_string();
        let answer = hover(&self.index.borrow(), &source, offset).map(|text| Hover {
            contents: HoverContents::Scalar(MarkedString::String(text)),
            range: None,
        });
        Task::ready(Ok(answer))
    }
}

/// Editor adapter for Ctrl+click. The index is shared with the app.
pub struct SqlDefinition {
    pub index: Rc<RefCell<SchemaIndex>>,
}

impl DefinitionProvider for SqlDefinition {
    fn definitions(
        &self,
        text: &Rope,
        offset: usize,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<anyhow::Result<Vec<LocationLink>>> {
        let source = text.to_string();
        let links = definition(&self.index.borrow(), &source, offset)
            .and_then(|object| {
                let uri = format!("nexql://object/{}", object.oid).parse().ok()?;
                Some(LocationLink {
                    origin_selection_range: None,
                    target_uri: uri,
                    target_range: Default::default(),
                    target_selection_range: Default::default(),
                })
            })
            .into_iter()
            .collect();
        Task::ready(Ok(links))
    }
}

/// Editor adapter. The index is shared with the app, which refreshes it after
/// connecting.
pub struct SqlCompletion {
    pub index: Rc<RefCell<SchemaIndex>>,
    pub snippets: Rc<RefCell<Vec<Snippet>>>,
    /// What the last list offered, and where it would go. The app compares it
    /// with the next change to see that a snippet was chosen.
    pub offered: OfferedSnippets,
}

pub type OfferedSnippets = Rc<RefCell<Vec<(usize, Expanded)>>>;

/// The snippets whose word starts with the one at `offset`, as `(title, word,
/// expanded)`. None inside a string or a comment.
fn matching_snippets<'a>(
    snippets: &'a [Snippet],
    text: &str,
    offset: usize,
) -> Vec<(&'a Snippet, Expanded)> {
    let range = word_before(text, offset);
    let typed = text[range.clone()].to_lowercase();
    if typed.is_empty() || text[..range.start].ends_with('.') || in_text(text, range.start) {
        return Vec::new();
    }
    let mut found: Vec<_> = snippets
        .iter()
        .filter(|s| s.word.to_lowercase().starts_with(&typed))
        .map(|s| (s, expand(&s.body)))
        .collect();
    // The word itself before longer ones.
    found.sort_by_key(|(s, _)| (s.word.len(), s.word.clone()));
    found
}

impl CompletionProvider for SqlCompletion {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        let source = text.to_string();
        let (range, candidates) = complete(&self.index.borrow(), &source, offset);
        let replace = lsp_types::Range {
            start: text.offset_to_position(range.start),
            end: text.offset_to_position(range.end),
        };
        let snippets = self.snippets.borrow();
        let found = matching_snippets(&snippets, &source, offset);
        *self.offered.borrow_mut() = found
            .iter()
            .map(|(_, expanded)| (range.start, expanded.clone()))
            .collect();
        let snippet_items = found.into_iter().map(|(snippet, expanded)| CompletionItem {
            label: snippet.word.clone(),
            detail: Some(format!("snippet · {}", snippet.title)),
            kind: Some(CompletionItemKind::SNIPPET),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                range: replace,
                new_text: expanded.text,
            })),
            ..Default::default()
        });
        let items = snippet_items
            .chain(candidates.into_iter().map(|c| CompletionItem {
                label: c.text.clone(),
                detail: (!c.detail.is_empty()).then_some(c.detail),
                kind: Some(match c.kind {
                    CandidateKind::Column => CompletionItemKind::FIELD,
                    CandidateKind::Relation => CompletionItemKind::CLASS,
                    CandidateKind::Schema => CompletionItemKind::MODULE,
                    CandidateKind::Function => CompletionItemKind::FUNCTION,
                    CandidateKind::Keyword => CompletionItemKind::KEYWORD,
                    CandidateKind::Condition => CompletionItemKind::OPERATOR,
                }),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: replace,
                    new_text: c.text,
                })),
                ..Default::default()
            }))
            .collect();
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        new_text
            .chars()
            .last()
            .is_some_and(|c| is_word(c) || c == '.' || c == ' ')
    }
}

/// A syntax error located in the buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxProblem {
    pub range: Range<usize>,
    pub message: String,
    /// The server is newer than the parser and may accept it.
    pub uncertain: bool,
}

impl SyntaxProblem {
    /// The same problem for a server of version `major`: past what the parser
    /// knows, it may be new syntax instead of a mistake.
    pub fn on_server(mut self, major: Option<u32>) -> Self {
        if major.is_some_and(|major| major > PARSER_MAJOR) {
            self.uncertain = true;
            self.message = format!(
                "Newer than this parser? NexQL checks PostgreSQL {PARSER_MAJOR} syntax: {}",
                self.message
            );
        }
        self
    }
}

/// Parses each statement and reports the first one PostgreSQL rejects.
pub fn syntax_problem(sql: &str) -> Option<SyntaxProblem> {
    if sql.trim().is_empty() {
        return None;
    }
    let error = pg_query::parse(sql, 0).err()?;
    let message = error.to_string();
    let message = message
        .strip_prefix("Invalid statement: ")
        .unwrap_or(&message)
        .to_string();

    let failing = split_statements(sql).ok().and_then(|statements| {
        statements
            .into_iter()
            .find(|s| pg_query::parse(&s.sql, 0).is_err())
            .map(|s| s.start_byte..s.end_byte)
    });
    let scope = failing.unwrap_or(0..sql.len());
    let near = message
        .split_once("at or near \"")
        .and_then(|(_, rest)| rest.rsplit_once('"'))
        .map(|(token, _)| token);
    let range = near
        .filter(|token| !token.is_empty())
        .and_then(|token| {
            sql.get(scope.clone())?
                .find(token)
                .map(|at| scope.start + at..scope.start + at + token.len())
        })
        .unwrap_or_else(|| {
            // "at end of input": mark the last character of the statement.
            let end = sql[..scope.end.min(sql.len())].trim_end().len();
            let start = sql[..end].char_indices().last().map_or(0, |(i, _)| i);
            start..end
        });
    Some(SyntaxProblem {
        range,
        message,
        uncertain: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> SchemaIndex {
        let object = |schema: &str, name: &str| DbObject {
            oid: 1,
            schema: schema.into(),
            name: name.into(),
            kind: ObjectKind::Table,
            row_estimate: None,
            arguments: None,
            from_extension: false,
        };
        let column = |table: &str, name: &str| CatalogColumn {
            schema: "public".into(),
            table: table.into(),
            name: name.into(),
            type_name: "text".into(),
        };
        SchemaIndex {
            objects: vec![
                object("public", "orders"),
                object("public", "customers"),
                object("billing", "Invoices"),
            ],
            columns: vec![
                column("orders", "status"),
                column("orders", "shipped_at"),
                column("customers", "surname"),
            ],
            foreign_keys: Vec::new(),
            ..Default::default()
        }
    }

    fn at_cursor(sql: &str) -> Vec<String> {
        let offset = sql.find('|').unwrap();
        let sql = sql.replacen('|', "", 1);
        complete(&index(), &sql, offset)
            .1
            .into_iter()
            .map(|c| c.text)
            .collect()
    }

    #[test]
    fn postgres_18_syntax_is_no_problem_and_19_may_be_none() {
        for sql in [
            "UPDATE t SET a = 1 RETURNING WITH (OLD AS o, NEW AS n) o.a, n.a",
            "CREATE TABLE t (a int, b int GENERATED ALWAYS AS (a * 2) VIRTUAL)",
            "CREATE TABLE t (id int, d daterange, PRIMARY KEY (id, d WITHOUT OVERLAPS))",
            "ALTER TABLE t ADD CONSTRAINT c CHECK (a > 0) NOT ENFORCED",
            "SHOW work_mem",
        ] {
            assert_eq!(syntax_problem(sql), None, "{sql}");
        }
        let wrong = syntax_problem("SELEC 1").unwrap();
        let on = |major| wrong.clone().on_server(major);
        assert_eq!(on(None), wrong);
        assert_eq!(on(Some(18)), wrong);
        assert!(on(Some(19)).uncertain && on(Some(19)).message.contains("syntax error"));
        assert_eq!(on(Some(19)).range, wrong.range);
    }

    #[test]
    fn snippets_are_offered_for_their_word_but_not_in_text() {
        use std::slice::from_ref;
        let snippet = |word: &str, body: &str| Snippet {
            word: word.into(),
            title: "t".into(),
            body: body.into(),
        };
        let all = [
            snippet("topten", "SELECT 10"),
            snippet("top", "SELECT * FROM $1"),
        ];
        let words = |text: &str| -> Vec<String> {
            matching_snippets(&all, text, text.len())
                .iter()
                .map(|(s, _)| s.word.clone())
                .collect()
        };
        assert_eq!(words("top"), ["top", "topten"]);
        assert_eq!(words("SELECT 1; TOPT"), ["topten"]);
        assert_eq!(words("SELECT 'top"), Vec::<String>::new());
        assert_eq!(words("-- top"), Vec::<String>::new());
        assert_eq!(words("o.top"), Vec::<String>::new());
        assert_eq!(words("SELECT "), Vec::<String>::new());
        assert_eq!(
            matching_snippets(&all, "top", 3)[0].1.stops,
            from_ref(&(14..14))
        );
    }

    #[test]
    fn columns_come_from_the_tables_in_the_statement() {
        let got = at_cursor("SELECT s| FROM orders");
        assert!(got.contains(&"status".to_string()));
        assert!(got.contains(&"shipped_at".to_string()));
        assert!(!got.contains(&"surname".to_string()), "{got:?}");
        assert!(got.contains(&"SELECT".to_string()));
    }

    #[test]
    fn aliases_and_schemas_resolve_after_a_dot() {
        assert_eq!(
            at_cursor("SELECT c.| FROM orders o JOIN customers c ON true"),
            vec!["surname"]
        );
        assert_eq!(at_cursor("SELECT * FROM billing.|"), vec!["\"Invoices\""]);
    }

    #[test]
    fn syntax_errors_point_at_the_offending_token() {
        let sql = "SELECT 1;\nSELECT * FORM orders;";
        let problem = syntax_problem(sql).unwrap();
        assert!(problem.message.contains("syntax error"), "{problem:?}");
        assert!(problem.range.start >= 10, "{problem:?}");
        assert_eq!(syntax_problem("SELECT 1"), None);
    }

    fn object(oid: u32, schema: &str, name: &str, kind: ObjectKind) -> DbObject {
        DbObject {
            oid,
            schema: schema.into(),
            name: name.into(),
            kind,
            row_estimate: None,
            arguments: None,
            from_extension: false,
        }
    }

    fn column(schema: &str, table: &str, name: &str, type_name: &str) -> CatalogColumn {
        CatalogColumn {
            schema: schema.into(),
            table: table.into(),
            name: name.into(),
            type_name: type_name.into(),
        }
    }

    fn fk(constraint: &str, from: (&str, &str, &str), to: (&str, &str, &str)) -> ForeignKeyEdge {
        ForeignKeyEdge {
            constraint_name: constraint.into(),
            from_schema: from.0.into(),
            from_table: from.1.into(),
            from_column: from.2.into(),
            to_schema: to.0.into(),
            to_table: to.1.into(),
            to_column: to.2.into(),
        }
    }

    fn join_index(foreign_keys: Vec<ForeignKeyEdge>) -> SchemaIndex {
        SchemaIndex {
            objects: vec![
                object(1, "public", "orders", ObjectKind::Table),
                object(2, "public", "customers", ObjectKind::Table),
                object(3, "public", "employees", ObjectKind::Table),
                object(4, "public", "a", ObjectKind::Table),
                object(5, "public", "b", ObjectKind::Table),
                object(6, "public", "Order Items", ObjectKind::Table),
                object(7, "public", "Customers", ObjectKind::Table),
            ],
            columns: Vec::new(),
            foreign_keys,
            ..Default::default()
        }
    }

    fn join_at(index: &SchemaIndex, sql: &str) -> Vec<Candidate> {
        let offset = sql.find('|').unwrap();
        let sql = sql.replacen('|', "", 1);
        complete(index, &sql, offset).1
    }

    fn join_texts(index: &SchemaIndex, sql: &str) -> Vec<String> {
        join_at(index, sql).into_iter().map(|c| c.text).collect()
    }

    #[test]
    fn join_conditions_use_aliases_and_come_first() {
        let index = join_index(vec![fk(
            "orders_customer_id_fkey",
            ("public", "orders", "customer_id"),
            ("public", "customers", "id"),
        )]);
        let candidates = join_at(&index, "SELECT * FROM orders o JOIN customers c ON |");
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].text, "o.customer_id = c.id");
        assert_eq!(candidates[0].detail, "orders_customer_id_fkey");
        assert_eq!(candidates[0].kind, CandidateKind::Condition);
        assert_eq!(
            join_texts(&index, "SELECT * FROM orders o JOIN customers c |"),
            ["ON o.customer_id = c.id"]
        );
    }

    #[test]
    fn join_conditions_without_aliases_use_the_table_names() {
        let index = join_index(vec![fk(
            "orders_customer_id_fkey",
            ("public", "orders", "customer_id"),
            ("public", "customers", "id"),
        )]);
        assert_eq!(
            join_texts(&index, "SELECT * FROM orders JOIN customers ON |"),
            ["orders.customer_id = customers.id"]
        );
        assert_eq!(
            join_texts(&index, "SELECT * FROM orders JOIN customers |"),
            ["ON orders.customer_id = customers.id"]
        );
    }

    #[test]
    fn join_conditions_quote_awkward_names() {
        let index = join_index(vec![fk(
            "order_items_customer_fkey",
            ("public", "Order Items", "Customer ID"),
            ("public", "Customers", "id"),
        )]);
        assert_eq!(
            join_texts(
                &index,
                r#"SELECT * FROM "Order Items" JOIN "Customers" ON |"#
            ),
            [r#""Order Items"."Customer ID" = "Customers".id"#]
        );
        assert_eq!(
            join_texts(
                &index,
                r#"SELECT * FROM "Order Items" oi JOIN "Customers" c ON |"#
            ),
            [r#"oi."Customer ID" = c.id"#]
        );
    }

    #[test]
    fn composite_foreign_keys_are_one_condition() {
        let index = join_index(vec![
            fk("a_b_fkey", ("public", "a", "x"), ("public", "b", "u")),
            fk("a_b_fkey", ("public", "a", "y"), ("public", "b", "v")),
        ]);
        assert_eq!(
            join_texts(&index, "SELECT * FROM a JOIN b ON |"),
            ["a.x = b.u AND a.y = b.v"]
        );
    }

    #[test]
    fn two_foreign_keys_between_the_same_tables_give_two_entries() {
        let index = join_index(vec![
            fk(
                "orders_customer_fkey",
                ("public", "orders", "customer_id"),
                ("public", "customers", "id"),
            ),
            fk(
                "orders_billing_fkey",
                ("public", "orders", "billing_id"),
                ("public", "customers", "id"),
            ),
        ]);
        let candidates = join_at(&index, "SELECT * FROM orders JOIN customers ON |");
        assert_eq!(
            candidates
                .iter()
                .map(|c| (c.text.as_str(), c.detail.as_str()))
                .collect::<Vec<_>>(),
            [
                ("orders.customer_id = customers.id", "orders_customer_fkey"),
                ("orders.billing_id = customers.id", "orders_billing_fkey"),
            ]
        );
    }

    #[test]
    fn self_joins_use_both_aliases() {
        let index = join_index(vec![fk(
            "employees_manager_fkey",
            ("public", "employees", "manager_id"),
            ("public", "employees", "id"),
        )]);
        assert_eq!(
            join_texts(&index, "SELECT * FROM employees e JOIN employees m ON |"),
            ["m.manager_id = e.id"]
        );
    }

    #[test]
    fn join_conditions_work_in_either_direction() {
        let index = join_index(vec![fk(
            "orders_customer_fkey",
            ("public", "orders", "customer_id"),
            ("public", "customers", "id"),
        )]);
        assert_eq!(
            join_texts(&index, "SELECT * FROM customers c JOIN orders o ON |"),
            ["o.customer_id = c.id"]
        );
    }

    #[test]
    fn only_the_cursor_statement_counts() {
        let index = join_index(vec![
            fk(
                "orders_customer_fkey",
                ("public", "orders", "customer_id"),
                ("public", "customers", "id"),
            ),
            fk(
                "addresses_customer_fkey",
                ("public", "addresses", "customer_id"),
                ("public", "customers", "id"),
            ),
        ]);
        assert_eq!(
            join_texts(
                &index,
                "SELECT * FROM customers c0; SELECT * FROM customers c JOIN addresses a ON |"
            ),
            ["a.customer_id = c.id"]
        );
    }

    #[test]
    fn no_join_conditions_in_comments_strings_or_without_a_key() {
        let index = join_index(vec![fk(
            "orders_customer_fkey",
            ("public", "orders", "customer_id"),
            ("public", "customers", "id"),
        )]);
        assert!(join_at(&index, "SELECT * FROM orders o JOIN customers c ON -- |").is_empty());
        assert!(join_at(&index, "SELECT * FROM orders o JOIN customers c ON '|'").is_empty());
        assert!(join_at(&index, "SELECT * FROM orders o JOIN products p ON |").is_empty());
        assert!(join_at(&index, "SELECT * FROM orders o JOIN products p |").is_empty());
    }

    fn hover_index() -> SchemaIndex {
        use nexql_desktop_engine::ColumnInfo;
        let mut index = SchemaIndex {
            objects: vec![
                object(1, "public", "orders", ObjectKind::Table),
                object(2, "public", "customers", ObjectKind::Table),
                object(3, "public", "evil [x](https://x)", ObjectKind::Table),
            ],
            columns: vec![
                column("public", "orders", "id", "bigint"),
                column("public", "orders", "customer_id", "bigint"),
                column("public", "orders", "total", "numeric(12,2)"),
                column("public", "customers", "id", "bigint"),
                column("public", "evil [x](https://x)", "id", "int"),
            ],
            foreign_keys: vec![fk(
                "orders_customer_id_fkey",
                ("public", "orders", "customer_id"),
                ("public", "customers", "id"),
            )],
            ..Default::default()
        };
        index.table_info.insert(
            ("public".into(), "orders".into()),
            TableInfo {
                oid: 1,
                schema: "public".into(),
                name: "orders".into(),
                relkind: 'r',
                columns: vec![
                    ColumnInfo {
                        attnum: 1,
                        name: "id".into(),
                        type_name: "bigint".into(),
                        not_null: true,
                        default: None,
                        comment: String::new(),
                    },
                    ColumnInfo {
                        attnum: 2,
                        name: "customer_id".into(),
                        type_name: "bigint".into(),
                        not_null: false,
                        default: None,
                        comment: String::new(),
                    },
                    ColumnInfo {
                        attnum: 3,
                        name: "total".into(),
                        type_name: "numeric(12,2)".into(),
                        not_null: false,
                        default: None,
                        comment: String::new(),
                    },
                ],
                primary_key: vec![1],
                indexes: Vec::new(),
                constraints: Vec::new(),
                triggers: Vec::new(),
                policies: Vec::new(),
                rls_enabled: false,
                partitions: Vec::new(),
            },
        );
        index
    }

    fn hover_at(index: &SchemaIndex, sql: &str, needle: &str) -> Option<String> {
        let offset = sql.find(needle).unwrap() + needle.len() / 2;
        hover(index, sql, offset)
    }

    #[test]
    fn table_hover_lists_columns_with_key_marks() {
        let index = hover_index();
        let text = hover_at(&index, "SELECT * FROM orders", "orders").unwrap();
        assert!(text.contains("**public.orders** — table"), "{text}");
        assert!(text.contains("- id bigint · primary key"), "{text}");
        assert!(
            text.contains("- customer\\_id bigint · foreign key → public.customers.id"),
            "{text}"
        );
        assert!(text.contains("- total numeric\\(12\\,2\\)"), "{text}");
    }

    #[test]
    fn column_hover_shows_type_nullability_and_references() {
        let index = hover_index();
        let sql = "SELECT o.customer_id FROM orders o";
        let text = hover_at(&index, sql, "customer_id").unwrap();
        assert!(text.contains("**public.orders.customer\\_id**"), "{text}");
        assert!(
            text.contains("bigint · nullable · references public.customers.id"),
            "{text}"
        );

        let sql = "SELECT o.id FROM orders o";
        let text = hover_at(&index, sql, ".id").unwrap();
        assert!(text.contains("bigint · not null"), "{text}");
    }

    #[test]
    fn hover_escapes_database_names() {
        let index = hover_index();
        let sql = r#"SELECT * FROM "evil [x](https://x)""#;
        let text = hover_at(&index, sql, "evil [x]").unwrap();
        assert!(text.contains("public.evil \\[x\\]"), "{text}");
        assert!(!text.contains("](https"), "{text}");
    }

    #[test]
    fn bare_names_resolve_to_public_then_the_first_schema() {
        let mut index = SchemaIndex {
            objects: vec![
                object(1, "sales", "orders", ObjectKind::Table),
                object(2, "public", "orders", ObjectKind::Table),
                object(3, "zeta", "thing", ObjectKind::View),
                object(4, "alpha", "thing", ObjectKind::View),
                object(5, "public", "do_it", ObjectKind::Function),
                object(6, "public", "seq", ObjectKind::Sequence),
            ],
            ..Default::default()
        };
        let sql = "SELECT * FROM orders";
        let offset = sql.find("orders").unwrap() + 1;
        assert_eq!(definition(&index, sql, offset).unwrap().oid, 2);

        index.objects.retain(|o| o.oid != 2);
        assert_eq!(definition(&index, sql, offset).unwrap().oid, 1);

        let sql = "SELECT * FROM thing";
        let offset = sql.find("thing").unwrap() + 1;
        assert_eq!(definition(&index, sql, offset).unwrap().oid, 4);
        let text = hover(&index, sql, offset).unwrap();
        assert!(text.contains("**alpha.thing** — view"), "{text}");

        let sql = "SELECT * FROM zeta.thing";
        let offset = sql.find("thing").unwrap() + 1;
        assert_eq!(definition(&index, sql, offset).unwrap().oid, 3);

        let sql = "SELECT do_it()";
        assert_eq!(
            definition(&index, sql, sql.find("do_it").unwrap() + 1)
                .unwrap()
                .oid,
            5
        );
        let sql = "SELECT * FROM seq";
        assert!(definition(&index, sql, sql.find("seq").unwrap() + 1).is_none());
    }

    #[test]
    fn columns_are_not_definition_targets() {
        let index = hover_index();
        let sql = "SELECT o.customer_id FROM orders o";
        let offset = sql.find("customer_id").unwrap() + 1;
        assert!(definition(&index, sql, offset).is_none());
        let sql = "SELECT * FROM orders";
        assert!(definition(&index, sql, sql.find("FROM").unwrap() + 1).is_none());
    }

    #[test]
    fn table_hover_shows_twenty_columns_and_the_rest_count() {
        let mut index = hover_index();
        for i in 0..20 {
            index
                .columns
                .push(column("public", "customers", &format!("extra_{i}"), "text"));
        }
        let text = hover_at(&index, "SELECT * FROM customers", "customers").unwrap();
        assert_eq!(text.matches("\n- ").count(), 20, "{text}");
        assert!(text.contains("\n\nand 1 more"), "{text}");
        assert!(!text.contains("extra_19"), "{text}");
    }

    #[test]
    fn processing_never_panics_at_multibyte_character_boundaries() {
        let index = hover_index();
        for sql in [
            "SELECT E'\\é'",
            "SELECT E'\\é\\日本'",
            "SELECT E'\\😀'",
            "SELECT E'\\",
            "SELECT E'\\é",
            "SELECT $$é$$",
            "SELECT $$é",
            "SELECT $tag$é$tag$",
            "SELECT $tag$é",
            r#"SELECT "é" FROM t"#,
            r#"SELECT "é"#,
            r#"SELECT "é""é""#,
            "SELECT -- é\n1",
            "SELECT /* é /* 日 */ é */",
            "SELECT /* é",
            "SELECT -- é",
            "SELECT é FROM t",
        ] {
            let boundaries: Vec<usize> = sql
                .char_indices()
                .map(|(i, _)| i)
                .chain(std::iter::once(sql.len()))
                .collect();
            for offset in boundaries {
                let _ = tokens(sql);
                let _ = hover(&index, sql, offset);
                let _ = definition(&index, sql, offset);
                let _ = complete(&index, sql, offset);
            }
        }
    }

    #[test]
    fn completion_works_in_dollar_bodies_and_quoted_names() {
        let index = index();
        let sql = "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT ord";
        let (_, candidates) = complete(&index, sql, sql.len());
        assert!(
            candidates.iter().any(|c| c.text == "orders"),
            "{candidates:?}"
        );

        let sql = r#"SELECT * FROM "ord"#;
        let (_, candidates) = complete(&index, sql, sql.len());
        assert!(
            candidates.iter().any(|c| c.text == "orders"),
            "{candidates:?}"
        );
    }

    #[test]
    fn unquoted_names_fold_to_lowercase() {
        let index = join_index(vec![fk(
            "orders_customer_fkey",
            ("public", "orders", "customer_id"),
            ("public", "customers", "id"),
        )]);
        assert_eq!(
            join_texts(&index, "SELECT * FROM Orders O JOIN Customers C ON |"),
            ["o.customer_id = c.id"]
        );
        assert_eq!(
            join_texts(&index, "SELECT * FROM Orders O JOIN Customers C |"),
            ["ON o.customer_id = c.id"]
        );

        let sql = "SELECT * FROM Orders";
        let offset = sql.find("Orders").unwrap() + 1;
        assert_eq!(definition(&index, sql, offset).unwrap().oid, 1);
        let text = hover(&index, sql, offset).unwrap();
        assert!(text.contains("**public.orders** — table"), "{text}");
    }

    #[test]
    fn quoted_names_keep_their_case() {
        let index = SchemaIndex {
            objects: vec![
                object(1, "public", "orders", ObjectKind::Table),
                object(2, "public", "customers", ObjectKind::Table),
                object(3, "public", "Customers", ObjectKind::Table),
            ],
            foreign_keys: vec![fk(
                "orders_customer_fkey",
                ("public", "orders", "customer_id"),
                ("public", "customers", "id"),
            )],
            ..Default::default()
        };
        let sql = "SELECT * FROM Customers";
        let offset = sql.find("Customers").unwrap() + 1;
        assert_eq!(definition(&index, sql, offset).unwrap().oid, 2);
        let text = hover(&index, sql, offset).unwrap();
        assert!(text.contains("**public.customers** — table"), "{text}");

        let sql = r#"SELECT * FROM "Customers""#;
        let offset = sql.find("Customers").unwrap() + 1;
        assert_eq!(definition(&index, sql, offset).unwrap().oid, 3);
        let text = hover(&index, sql, offset).unwrap();
        assert!(text.contains("**public.Customers** — table"), "{text}");

        assert_eq!(
            join_texts(&index, "SELECT * FROM orders o JOIN Customers c ON |"),
            ["o.customer_id = c.id"]
        );
        assert!(join_at(&index, r#"SELECT * FROM orders o JOIN "Customers" c ON |"#).is_empty());
    }

    #[test]
    fn no_conditions_for_unconditional_joins_or_before_on_and_using() {
        let index = join_index(vec![fk(
            "orders_customer_fkey",
            ("public", "orders", "customer_id"),
            ("public", "customers", "id"),
        )]);
        for sql in [
            "SELECT * FROM orders o CROSS JOIN customers c ON |",
            "SELECT * FROM orders o CROSS JOIN customers c |",
            "SELECT * FROM orders o NATURAL JOIN customers c ON |",
            "SELECT * FROM orders o NATURAL LEFT JOIN customers c ON |",
            "SELECT * FROM orders o JOIN customers c | ON true",
            "SELECT * FROM orders o JOIN customers c | USING (id)",
            "SELECT * FROM orders o JOIN customers c ON | USING (id)",
        ] {
            assert!(join_at(&index, sql).is_empty(), "{sql}");
        }
    }

    #[test]
    fn comma_separated_tables_count_as_earlier() {
        let index = join_index(vec![fk(
            "addresses_customer_fkey",
            ("public", "addresses", "customer_id"),
            ("public", "customers", "id"),
        )]);
        assert_eq!(
            join_texts(
                &index,
                "SELECT * FROM orders o, customers c JOIN addresses a ON |"
            ),
            ["a.customer_id = c.id"]
        );
    }
}
