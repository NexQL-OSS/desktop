//! Lays out and colours a SQL statement for reading, as in the Activity and
//! Locks details. Display only: it never changes what runs, and anything it
//! does not understand is passed through unchanged.

use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Keyword,
    Ident,
    /// `'text'`, `E'text'` and `$tag$ body $tag$`.
    String,
    /// `"Quoted Identifier"`.
    Quoted,
    Number,
    /// `$1`, `:name`.
    Param,
    Comment,
    Punct,
    Space,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token<'a> {
    pub kind: Kind,
    pub text: &'a str,
}

const KEYWORDS: &[&str] = &[
    "ABORT",
    "ALL",
    "ALTER",
    "ANALYZE",
    "AND",
    "ANY",
    "ARRAY",
    "AS",
    "ASC",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASE",
    "CAST",
    "CHECK",
    "COMMIT",
    "CONFLICT",
    "CONSTRAINT",
    "COPY",
    "CREATE",
    "CROSS",
    "CURRENT_DATE",
    "CURRENT_TIMESTAMP",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DO",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FETCH",
    "FILTER",
    "FIRST",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "FUNCTION",
    "GRANT",
    "GROUP",
    "HAVING",
    "ILIKE",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTERVAL",
    "INTO",
    "IS",
    "JOIN",
    "KEY",
    "LAST",
    "LATERAL",
    "LEFT",
    "LIKE",
    "LIMIT",
    "LOCK",
    "MATERIALIZED",
    "MODE",
    "NOT",
    "NOTHING",
    "NOWAIT",
    "NULL",
    "NULLS",
    "OFFSET",
    "ON",
    "ONLY",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PARTITION",
    "PRIMARY",
    "RECURSIVE",
    "REFERENCES",
    "REFRESH",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "ROW",
    "ROWS",
    "SAVEPOINT",
    "SELECT",
    "SET",
    "SHARE",
    "SHOW",
    "SKIP",
    "TABLE",
    "THEN",
    "TO",
    "TRANSACTION",
    "TRUE",
    "TRUNCATE",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VACUUM",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
];

fn is_keyword(word: &str) -> bool {
    KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(word))
}

/// Splits `sql` into tokens that, joined, give back `sql` exactly.
pub fn tokenize<'a>(sql: &'a str) -> Vec<Token<'a>> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let push = |out: &mut Vec<Token<'a>>, kind, start: usize, end: usize| {
        out.push(Token {
            kind,
            text: &sql[start..end],
        })
    };
    while i < bytes.len() {
        let start = i;
        let c = bytes[i];
        let rest = &sql[i..];
        let kind = if c.is_ascii_whitespace() {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            Kind::Space
        } else if rest.starts_with("--") {
            i += rest.find('\n').unwrap_or(rest.len());
            Kind::Comment
        } else if let Some(body) = rest.strip_prefix("/*") {
            i += body.find("*/").map_or(rest.len(), |p| p + 4);
            Kind::Comment
        } else if c == b'\'' || ((c == b'E' || c == b'e') && rest[1..].starts_with('\'')) {
            i += if c == b'\'' { 1 } else { 2 };
            let escapes = c != b'\'';
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' if escapes => i += 2,
                    b'\'' if bytes.get(i + 1) == Some(&b'\'') => i += 2,
                    b'\'' => {
                        i += 1;
                        break;
                    }
                    _ => i += 1,
                }
            }
            i = i.min(bytes.len());
            Kind::String
        } else if c == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    if bytes.get(i + 1) == Some(&b'"') {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            Kind::Quoted
        } else if c == b'$' && rest[1..].starts_with(|ch: char| ch.is_ascii_digit()) {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            Kind::Param
        } else if let Some(tag) = dollar_tag(rest) {
            i += tag.len();
            i += sql[i..].find(tag).map_or(sql.len() - i, |p| p + tag.len());
            Kind::String
        } else if c.is_ascii_digit()
            || (c == b'.' && rest[1..].starts_with(|ch: char| ch.is_ascii_digit()))
        {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.') {
                i += 1;
            }
            Kind::Number
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'_'
                    || bytes[i] == b'$'
                    || bytes[i] >= 0x80)
            {
                i += 1;
            }
            if is_keyword(&sql[start..i]) {
                Kind::Keyword
            } else {
                Kind::Ident
            }
        } else {
            // One character, kept whole.
            i += rest.chars().next().map_or(1, char::len_utf8);
            Kind::Punct
        };
        push(&mut out, kind, start, i);
    }
    out
}

/// `$tag$` or `$$` at the start of `s`.
fn dollar_tag(s: &str) -> Option<&str> {
    let body = s.strip_prefix('$')?;
    let end = body.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
    (body[end..].starts_with('$') && !body[..end].starts_with(|c: char| c.is_ascii_digit()))
        .then(|| &s[..end + 2])
}

/// Words that start a clause on its own line.
const CLAUSES: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "GROUP",
    "ORDER",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "UNION",
    "INTERSECT",
    "EXCEPT",
    "VALUES",
    "SET",
    "RETURNING",
    "WINDOW",
    "UPDATE",
    "DELETE",
    "INSERT",
    "WITH",
    "JOIN",
    "LEFT",
    "RIGHT",
    "INNER",
    "FULL",
    "CROSS",
    "FETCH",
    "FOR",
];

const INDENT: &str = "  ";

/// Lays `sql` out one clause per line, with subqueries indented and AND/OR
/// conditions on lines of their own. Literals and comments are kept as they
/// are; runs of whitespace elsewhere become one space. For display; use
/// [`crate::sql_format`] to rewrite what someone typed.
pub fn format(sql: &str) -> String {
    layout(sql, INDENT, false)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Paren {
    Call,
    Subquery,
    /// A long `CREATE TABLE` column list, one item per line.
    Block,
}

/// Lists longer than this are written one item per line.
const LIST_WIDTH: usize = 80;

/// Width of the comma list around `at`: up to the parentheses, clause words or
/// semicolons that bound it.
fn list_width(tokens: &[Token<'_>], at: usize) -> usize {
    let side = |range: &mut dyn Iterator<Item = &Token<'_>>, open: &str, close: &str| {
        let (mut depth, mut width) = (0usize, 0usize);
        for t in range {
            if depth == 0
                && (t.text == open
                    || t.text == ";"
                    || (t.kind == Kind::Keyword
                        && CLAUSES.iter().any(|c| c.eq_ignore_ascii_case(t.text))))
            {
                break;
            }
            if t.text == close {
                depth += 1;
            } else if t.text == open {
                depth = depth.saturating_sub(1);
            }
            width += if t.kind == Kind::Space {
                1
            } else {
                t.text.len()
            };
        }
        width
    };
    side(&mut tokens[..at].iter().rev(), "(", ")") + side(&mut tokens[at..].iter(), ")", "(")
}

/// Whether nothing but indentation follows the last line break.
fn at_line_start(out: &str) -> bool {
    let trimmed = out.trim_end_matches([' ', '\t']);
    trimmed.is_empty() || trimmed.ends_with('\n')
}

/// [`format`] with `unit` as one level of indentation. `tidy` is for source
/// text people keep: it also keeps comments on their own or the same line and
/// blank lines around them, leaves names after a dot alone and breaks long
/// lists.
pub(crate) fn layout(sql: &str, unit: &str, tidy: bool) -> String {
    let tokens = tokenize(sql.trim());
    let mut out = String::with_capacity(sql.len() + 32);
    // One entry per open parenthesis.
    let mut parens: Vec<Paren> = Vec::new();
    let mut prev_word = String::new();
    let mut between = false;
    let mut space = false;
    // A line comment ends at the line break, which must be kept.
    let mut line_comment = false;
    // The statement's first word and whether it has said TABLE.
    let mut first_word = String::new();
    let mut table = false;
    // The last token that was neither space nor comment was a comma.
    let mut after_comma = false;
    let depth = |parens: &[Paren]| parens.iter().filter(|p| **p != Paren::Call).count();
    let newline = |out: &mut String, depth: usize| {
        while out.ends_with([' ', '\t']) {
            out.pop();
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        for _ in 0..depth {
            out.push_str(unit);
        }
    };
    let breaks = |t: &Token<'_>| t.text.matches('\n').count();
    for (n, t) in tokens.iter().enumerate() {
        let next_word = tokens[n + 1..]
            .iter()
            .find(|t| t.kind != Kind::Space)
            .map(|t| t.text.to_ascii_uppercase())
            .unwrap_or_default();
        // A name beside a dot is not a keyword to upper-case, and neither is
        // one glued to a colon: psql's `:limit` must stay as it is.
        let kind = if tidy
            && t.kind == Kind::Keyword
            && (next_word == "."
                || n.checked_sub(1)
                    .is_some_and(|p| matches!(tokens[p].text, "." | ":")))
        {
            Kind::Ident
        } else {
            t.kind
        };
        let listed = usize::from(tidy && after_comma && parens.last() != Some(&Paren::Block));
        match kind {
            Kind::Space => {
                let after_comment = tidy && n > 0 && tokens[n - 1].kind == Kind::Comment;
                // Keep the line break that ends a line comment.
                if out.ends_with('\n') || line_comment || (after_comment && breaks(t) > 0) {
                    if after_comment && breaks(t) > 1 && !out.ends_with("\n\n") {
                        while out.ends_with([' ', '\t', '\n']) {
                            out.pop();
                        }
                        out.push_str("\n\n");
                    }
                    newline(&mut out, depth(&parens) + listed);
                } else if !(tidy && at_line_start(&out)) {
                    space = true;
                }
                continue;
            }
            Kind::Keyword => {
                let word = t.text.to_ascii_uppercase();
                let joins = ["LEFT", "RIGHT", "INNER", "FULL", "CROSS"];
                let fixed = tidy
                    && (matches!(first_word.as_str(), "GRANT" | "REVOKE")
                        || (word == "FROM" && prev_word == "DISTINCT")
                        || (matches!(word.as_str(), "DELETE" | "UPDATE") && prev_word == "ON")
                        || (word == "SET" && matches!(prev_word.as_str(), "DELETE" | "UPDATE")));
                let clause = !fixed
                    && CLAUSES.contains(&word.as_str())
                    // `LEFT JOIN` breaks at LEFT, not again at JOIN.
                    && !(word == "JOIN" && joins.contains(&prev_word.as_str()))
                    && !(joins.contains(&word.as_str())
                        && !matches!(next_word.as_str(), "JOIN" | "OUTER"))
                    // `FOR UPDATE`, `DO UPDATE` and `NO KEY UPDATE` stay together.
                    && !(word == "UPDATE" && matches!(prev_word.as_str(), "FOR" | "DO" | "KEY"))
                    && !(word == "FOR"
                        && !matches!(next_word.as_str(), "UPDATE" | "SHARE" | "NO" | "KEY"))
                    && !(word == "ORDER" && prev_word == "WITHIN");
                let in_call = parens.last().is_some_and(|p| *p != Paren::Subquery);
                if first_word.is_empty() {
                    first_word = word.clone();
                }
                table |= word == "TABLE";
                if word == "SELECT" && out.trim_end_matches([' ', '\t', '\n']).ends_with('(') {
                    if let Some(last) = parens.last_mut() {
                        *last = Paren::Subquery;
                    }
                    newline(&mut out, depth(&parens));
                } else if clause && !in_call {
                    newline(&mut out, depth(&parens));
                } else if matches!(word.as_str(), "AND" | "OR")
                    && !in_call
                    && !between
                    // A selection may start with one; indenting it would grow
                    // with every run.
                    && !out.is_empty()
                {
                    newline(&mut out, depth(&parens) + 1);
                } else if space && !out.ends_with('(') && !(tidy && at_line_start(&out)) {
                    out.push(' ');
                }
                if word == "AND" {
                    between = false;
                }
                if word == "BETWEEN" {
                    between = true;
                }
                out.push_str(&word);
                prev_word = word;
            }
            Kind::Punct if t.text == "(" => {
                if space && !out.is_empty() && !at_line_start(&out) {
                    out.push(' ');
                }
                out.push('(');
                let block = tidy
                    && parens.is_empty()
                    && first_word == "CREATE"
                    && table
                    && list_width(&tokens, n + 1) > LIST_WIDTH / 2;
                if block {
                    parens.push(Paren::Block);
                    table = false;
                    newline(&mut out, depth(&parens));
                } else {
                    parens.push(Paren::Call);
                }
            }
            Kind::Punct if t.text == ")" => {
                if matches!(parens.pop(), Some(Paren::Subquery | Paren::Block)) {
                    newline(&mut out, depth(&parens));
                }
                out.push(')');
            }
            Kind::Punct if t.text == ";" => {
                out.push(';');
                if n + 1 < tokens.len() {
                    out.push_str("\n\n");
                }
                parens.clear();
                prev_word.clear();
                first_word.clear();
                table = false;
                between = false;
            }
            Kind::Punct if t.text == "," => {
                out.push(',');
                if tidy
                    && parens.last() != Some(&Paren::Call)
                    && !matches!(first_word.as_str(), "GRANT" | "REVOKE")
                    && (parens.last() == Some(&Paren::Block) || list_width(&tokens, n) > LIST_WIDTH)
                {
                    let extra = usize::from(parens.last() != Some(&Paren::Block));
                    newline(&mut out, depth(&parens) + extra);
                }
            }
            Kind::Comment if tidy => {
                let before = n.checked_sub(1).map(|p| &tokens[p]);
                let own_line = before.is_none_or(|p| p.kind == Kind::Space && breaks(p) > 0);
                if own_line {
                    if before.is_some_and(|p| breaks(p) > 1) && !out.ends_with("\n\n") {
                        while out.ends_with([' ', '\t', '\n']) {
                            out.pop();
                        }
                        out.push_str("\n\n");
                    }
                    newline(&mut out, depth(&parens) + listed);
                    out.push_str(t.text);
                } else if !out.is_empty() && at_line_start(&out) {
                    // It was at the end of a line that has been broken since.
                    let end = out.trim_end_matches([' ', '\t', '\n']).len();
                    let rest = out.split_off(end);
                    out.push(' ');
                    out.push_str(t.text);
                    out.push_str(&rest);
                    space = false;
                    continue;
                } else {
                    if space && !out.ends_with('(') {
                        out.push(' ');
                    }
                    out.push_str(t.text);
                }
            }
            _ => {
                if space && !out.is_empty() && !at_line_start(&out) && !out.ends_with('(') {
                    out.push(' ');
                }
                out.push_str(t.text);
                if t.kind != Kind::Comment {
                    prev_word = t.text.to_ascii_uppercase();
                }
            }
        }
        if t.kind != Kind::Comment {
            after_comma = t.text == ",";
        }
        space = false;
        line_comment = t.kind == Kind::Comment && t.text.starts_with("--");
    }
    out.trim_end().to_string()
}

/// Byte ranges of `sql` to colour, in order and not overlapping.
pub fn highlights(sql: &str) -> Vec<(Range<usize>, Kind)> {
    let mut at = 0;
    let mut out = Vec::new();
    for t in tokenize(sql) {
        let range = at..at + t.text.len();
        at = range.end;
        if !matches!(t.kind, Kind::Space | Kind::Ident | Kind::Punct) {
            out.push((range, t.kind));
        }
    }
    out
}

/// `sql` on one line, for a table cell.
pub fn one_line(sql: &str) -> String {
    sql.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_join_back_to_the_input() {
        for sql in [
            "SELECT 'it''s', E'a\\'b', \"Odd \"\"name\"\"\", $1, $$x$$, $f$ body $f$ -- c\n/* b */ 1.5e3",
            "unterminated 'string",
            "naïve_ident = 'café'",
            "",
        ] {
            let joined: String = tokenize(sql).iter().map(|t| t.text).collect();
            assert_eq!(joined, sql);
        }
        let kinds: Vec<Kind> = tokenize("select 'a' $1 $$b$$ \"C\" 2")
            .into_iter()
            .filter(|t| t.kind != Kind::Space)
            .map(|t| t.kind)
            .collect();
        assert_eq!(
            kinds,
            [
                Kind::Keyword,
                Kind::String,
                Kind::Param,
                Kind::String,
                Kind::Quoted,
                Kind::Number
            ]
        );
    }

    #[test]
    fn clauses_go_on_their_own_lines() {
        assert_eq!(
            format(
                "select a, count(*) from t left join u on u.id = t.id where a > 1 and b between 1 and 2 or c is null group by a order by 2 desc limit 5"
            ),
            "SELECT a, count(*)\nFROM t\nLEFT JOIN u ON u.id = t.id\nWHERE a > 1\n  AND b BETWEEN 1 AND 2\n  OR c IS NULL\nGROUP BY a\nORDER BY 2 DESC\nLIMIT 5"
        );
        assert_eq!(
            format("update orders set status=status where id=1;"),
            "UPDATE orders\nSET status=status\nWHERE id=1;"
        );
        assert_eq!(format("SELECT 1"), "SELECT 1");
    }

    #[test]
    fn subqueries_are_indented() {
        assert_eq!(
            format("select * from (select id from t where x in (1, 2)) s for update"),
            "SELECT *\nFROM (\n  SELECT id\n  FROM t\n  WHERE x IN (1, 2)\n) s\nFOR UPDATE"
        );
    }

    #[test]
    fn literals_and_comments_are_left_alone() {
        let sql = "select 'from  where' -- keep select\n, $q$ select  1 $q$ from t";
        let f = format(sql);
        assert!(f.contains("'from  where' -- keep select\n"), "{f}");
        assert!(f.contains("$q$ select  1 $q$"), "{f}");
        assert!(f.ends_with("\nFROM t"), "{f}");
    }

    #[test]
    fn statements_are_split() {
        assert_eq!(
            format("begin; lock table orders in share mode; select 1;"),
            "BEGIN;\n\nLOCK TABLE orders IN SHARE MODE;\n\nSELECT 1;"
        );
    }

    #[test]
    fn highlights_cover_keywords_and_literals() {
        let sql = "SELECT 'x', 1";
        let h = highlights(sql);
        assert_eq!(
            h.iter()
                .map(|(r, k)| (&sql[r.clone()], *k))
                .collect::<Vec<_>>(),
            [
                ("SELECT", Kind::Keyword),
                ("'x'", Kind::String),
                ("1", Kind::Number)
            ]
        );
    }

    #[test]
    fn one_line_collapses_whitespace() {
        assert_eq!(one_line("select\n  1\tfrom t"), "select 1 from t");
    }
}
