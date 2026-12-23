//! SQL autocomplete from the live catalog, and syntax diagnostics from the
//! PostgreSQL parser.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ops::Range;
use std::rc::Rc;

use crate::snippets::{Expanded, Snippet, expand, in_text};
use gpui_kit::component::input::{CompletionProvider, Rope, RopeExt as _};
use gpui_kit::{App, Task, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    TextEdit,
};
use nexql_desktop_engine::{
    CatalogColumn, DbObject, ForeignKeyEdge, ObjectKind, PARSER_MAJOR, split_statements,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    Column,
    Relation,
    Schema,
    Function,
    Keyword,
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
fn insertable(name: &str) -> String {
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
fn statement_at(text: &str, offset: usize) -> &str {
    split_statements(text)
        .ok()
        .and_then(|statements| {
            statements
                .iter()
                .find(|s| s.start_byte <= offset && offset <= s.end_byte)
                .and_then(|s| text.get(s.start_byte..s.end_byte))
        })
        .unwrap_or(text)
}

/// Suggestions for the cursor at byte `offset`, with the range they replace.
pub fn complete(index: &SchemaIndex, text: &str, offset: usize) -> (Range<usize>, Vec<Candidate>) {
    let word = word_before(text, offset);
    let prefix = text[word.clone()].to_ascii_lowercase();
    let matches = |name: &str| name.to_ascii_lowercase().starts_with(&prefix);
    let statement = statement_at(text, word.start);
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
            .is_some_and(|c| is_word(c) || c == '.')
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
}
