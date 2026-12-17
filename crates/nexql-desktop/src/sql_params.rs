//! Finds the `:name` and `$1` placeholders in SQL and puts values in their
//! place. A value always becomes one quoted literal (or `NULL`), so it can
//! never add SQL of its own.

use std::collections::HashMap;
use std::ops::Range;

use nexql_desktop_engine::catalog::quote_literal;

/// Values by placeholder name; `None` is SQL's NULL.
pub type Values = HashMap<String, Option<String>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    /// As written: `:name` or `$1`.
    pub name: String,
    /// Bytes of the SQL it was found in.
    pub range: Range<usize>,
}

/// A run of the filled-in SQL and the bytes it stands for in the original.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub from: Range<usize>,
    pub to: Range<usize>,
    /// The same text in both; otherwise a literal in place of a placeholder.
    pub copied: bool,
}

/// An open bracket, which decides what a colon inside it means.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    /// `json` for `JSON_OBJECT('key': value)`, where a colon can separate.
    Paren {
        json: bool,
    },
    /// `ARRAY[...]`, which has no slices.
    Array,
    /// `a[1:n]`: the first colon is the slice.
    Subscript {
        sliced: bool,
    },
}

fn starts_name(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

fn in_name(b: u8) -> bool {
    starts_name(b) || b.is_ascii_digit()
}

fn while_from(bytes: &[u8], mut at: usize, keep: impl Fn(u8) -> bool) -> usize {
    while at < bytes.len() && keep(bytes[at]) {
        at += 1;
    }
    at
}

/// The end of a quoted run whose opening quote is just before `at`. Runs to
/// the end of the text when it is not closed.
fn after_quoted(bytes: &[u8], mut at: usize, quote: u8, escapes: bool) -> usize {
    while at < bytes.len() {
        if escapes && bytes[at] == b'\\' {
            at += 2;
        } else if bytes[at] == quote {
            if bytes.get(at + 1) != Some(&quote) {
                return at + 1;
            }
            at += 2;
        } else {
            at += 1;
        }
    }
    bytes.len()
}

/// The end of a `/* */` comment starting at `at`. They nest in PostgreSQL.
fn after_comment(bytes: &[u8], mut at: usize) -> usize {
    let mut depth = 0usize;
    while at < bytes.len() {
        if bytes[at..].starts_with(b"/*") {
            depth += 1;
            at += 2;
        } else if bytes[at..].starts_with(b"*/") {
            depth -= 1;
            at += 2;
            if depth == 0 {
                return at;
            }
        } else {
            at += 1;
        }
    }
    bytes.len()
}

/// The end of a `$tag$ ... $tag$` string starting at `at`, if one does.
fn after_dollar_quoted(sql: &str, at: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    let tag_end = while_from(bytes, at + 1, in_name);
    let digit_first = bytes.get(at + 1).is_some_and(u8::is_ascii_digit);
    if digit_first || bytes.get(tag_end) != Some(&b'$') {
        return None;
    }
    let tag = &sql[at..=tag_end];
    let body = tag_end + 1;
    Some(
        sql[body..]
            .find(tag)
            .map_or(sql.len(), |p| body + p + tag.len()),
    )
}

/// Whether `$1` belongs to the statement itself: the arguments of a function
/// body written as SQL, or of `PREPARE`.
fn owns_numbers(head: &[String]) -> bool {
    let word = |i: usize| head.get(i).map(String::as_str);
    let kind = if word(1) == Some("or") { 3 } else { 1 };
    word(0) == Some("prepare")
        || (word(0) == Some("create") && matches!(word(kind), Some("function" | "procedure")))
}

/// Every placeholder in `sql`, in order. Casts, strings, dollar quotes, quoted
/// names, comments, slices, `:=` and the arguments of function bodies are not
/// placeholders.
pub fn scan(sql: &str) -> Vec<Placeholder> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    // The first words of the statement.
    let mut head: Vec<String> = Vec::new();
    // Open `BEGIN ATOMIC` and `CASE` blocks; `;` does not end a statement there.
    let mut blocks = 0usize;
    // The last token: its word, if it was one, and whether it ended a value.
    let mut word = String::new();
    let mut value = false;

    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        let rest = &bytes[i..];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if rest.starts_with(b"--") {
            i = while_from(bytes, i, |b| b != b'\n');
            continue;
        }
        if rest.starts_with(b"/*") {
            i = after_comment(bytes, i);
            continue;
        }
        let last_word = std::mem::take(&mut word);
        let after_value = std::mem::replace(&mut value, false);
        match c {
            b'\'' | b'"' => {
                i = after_quoted(bytes, i + 1, c, false);
                value = true;
            }
            b'$' => {
                let digits = while_from(bytes, i + 1, |b| b.is_ascii_digit());
                if digits > i + 1 {
                    let whole = !bytes.get(digits).copied().is_some_and(starts_name);
                    if whole && !owns_numbers(&head) {
                        out.push(Placeholder {
                            name: sql[i..digits].to_string(),
                            range: i..digits,
                        });
                    }
                    i = digits;
                    value = true;
                } else if let Some(end) = after_dollar_quoted(sql, i) {
                    i = end;
                    value = true;
                } else {
                    i += 1;
                }
            }
            b'0'..=b'9' => {
                i = while_from(bytes, i, |b| {
                    b.is_ascii_alphanumeric() || b == b'_' || b == b'.'
                });
                value = true;
            }
            b':' => match bytes.get(i + 1) {
                Some(b':' | b'=') => i += 2,
                next => {
                    let named = next.copied().is_some_and(starts_name);
                    let separates = match open.last_mut() {
                        Some(Open::Subscript { sliced }) => !std::mem::replace(sliced, true),
                        Some(Open::Paren { json: true }) => after_value,
                        _ => false,
                    };
                    if named && !separates {
                        let end = while_from(bytes, i + 1, in_name);
                        out.push(Placeholder {
                            name: sql[i..end].to_string(),
                            range: i..end,
                        });
                        i = end;
                        value = true;
                    } else {
                        i += 1;
                    }
                }
            },
            b'(' => {
                let json = matches!(last_word.as_str(), "json_object" | "json_objectagg");
                open.push(Open::Paren { json });
                i += 1;
            }
            b'[' => {
                let array =
                    last_word == "array" || (open.last() == Some(&Open::Array) && !after_value);
                open.push(if array {
                    Open::Array
                } else {
                    Open::Subscript { sliced: false }
                });
                i += 1;
            }
            b')' | b']' => {
                open.pop();
                value = true;
                i += 1;
            }
            b';' => {
                // Also recovers from a bracket that was never closed.
                open.clear();
                if blocks == 0 {
                    head.clear();
                }
                i += 1;
            }
            _ if starts_name(c) => {
                let end = while_from(bytes, i, |b| in_name(b) || b == b'$');
                let name = sql[i..end].to_ascii_lowercase();
                i = end;
                let quoted = bytes.get(end) == Some(&b'\'');
                value = true;
                if quoted && matches!(name.as_str(), "e" | "b" | "x" | "n") {
                    i = after_quoted(bytes, end + 1, b'\'', name == "e");
                    continue;
                }
                match name.as_str() {
                    "atomic" if last_word == "begin" => blocks += 1,
                    "case" if blocks > 0 => blocks += 1,
                    "end" => blocks = blocks.saturating_sub(1),
                    // `JSON_OBJECT(KEY :k VALUE :v)`
                    "key" | "value" => value = false,
                    _ => {}
                }
                if head.len() < 4 {
                    head.push(name.clone());
                }
                word = name;
            }
            _ => i += 1,
        }
    }
    out
}

/// The different names in `found`, in the order they first appear.
pub fn names(found: &[Placeholder]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in found {
        if !out.contains(&p.name) {
            out.push(p.name.clone());
        }
    }
    out
}

/// `sql` with each `:name` hidden behind a string of the same length, so the
/// parser accepts it and every offset stays right. `$1` already parses.
pub fn masked(sql: &str) -> String {
    let mut out = sql.to_string();
    for p in scan(sql).iter().filter(|p| p.name.starts_with(':')) {
        let filler = "x".repeat(p.range.len() - 2);
        out.replace_range(p.range.clone(), &format!("'{filler}'"));
    }
    out
}

/// `sql` with its placeholders replaced by quoted literals, and which run
/// came from where. An untyped literal takes the type its place asks for, so numbers
/// and dates work without casts.
pub fn substitute(
    sql: &str,
    found: &[Placeholder],
    values: &Values,
) -> Result<(String, Vec<Piece>), String> {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut pieces = Vec::with_capacity(found.len() * 2 + 1);
    let mut done = 0;
    let copy = |out: &mut String, pieces: &mut Vec<Piece>, from: Range<usize>| {
        if !from.is_empty() {
            let start = out.len();
            out.push_str(&sql[from.clone()]);
            pieces.push(Piece {
                from,
                to: start..out.len(),
                copied: true,
            });
        }
    };
    for p in found {
        let value = values
            .get(&p.name)
            .ok_or_else(|| format!("There is no value for {}.", p.name))?;
        let literal = match value {
            None => "NULL".to_string(),
            Some(text) if text.contains('\0') => {
                return Err(format!("The value for {} holds a zero byte.", p.name));
            }
            Some(text) => quote_literal(text),
        };
        copy(&mut out, &mut pieces, done..p.range.start);
        // Glued to a word, a quote would start another kind of string
        // (`x'1'`); glued to a quote, it would join the two.
        let before = p.range.start.checked_sub(1).map(|at| bytes[at]);
        if before.is_some_and(|b| !b.is_ascii_whitespace() && !b"(,[=".contains(&b)) {
            out.push(' ');
        }
        let start = out.len();
        out.push_str(&literal);
        pieces.push(Piece {
            from: p.range.clone(),
            to: start..out.len(),
            copied: false,
        });
        let after = bytes.get(p.range.end);
        if after.is_some_and(|b| !b.is_ascii_whitespace() && !b"),];:".contains(b)) {
            out.push(' ');
        }
        done = p.range.end;
    }
    copy(&mut out, &mut pieces, done..sql.len());
    Ok((out, pieces))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(sql: &str) -> Vec<String> {
        let all = scan(sql);
        for p in &all {
            assert_eq!(&sql[p.range.clone()], p.name, "{sql}");
        }
        all.into_iter().map(|p| p.name).collect()
    }

    fn fill(sql: &str, values: &[(&str, Option<&str>)]) -> String {
        let values: Values = values
            .iter()
            .map(|(k, v)| (k.to_string(), v.map(str::to_string)))
            .collect();
        substitute(sql, &scan(sql), &values)
            .expect("values for all")
            .0
    }

    #[test]
    fn finds_named_and_numbered_placeholders() {
        assert_eq!(
            found("SELECT * FROM t WHERE id = :id AND a>:min_1 LIMIT $2"),
            [":id", ":min_1", "$2"]
        );
        assert_eq!(found("SELECT :id::int, (:a), -:b"), [":id", ":a", ":b"]);
        assert_eq!(found("SELECT $1::int + $12"), ["$1", "$12"]);
        assert_eq!(found("SELECT 'é', :naïve, 'ü' || :b"), [":naïve", ":b"]);
        assert_eq!(found("CALL p(a := :x, b =>:y)"), [":x", ":y"]);
        assert_eq!(found("CALL p(a :=:x)"), [":x"]);
        let twice = scan("SELECT :b, :a, :b");
        assert_eq!(names(&twice), [":b", ":a"]);
        assert_eq!(names(&scan("SELECT :a, :A")), [":a", ":A"]);
    }

    #[test]
    fn leaves_everything_else_alone() {
        for sql in [
            "SELECT '1'::int, a::text[], b :: date",
            "SELECT ':x', 'it''s :x', E'\\':x', e'\\\\' , U&':x', B'01', $$ :x $1 $$",
            "SELECT $fn$ :x $$ $1 $fn$, $é$ :x $é$",
            "SELECT \":x\", \"a\"\":x\"",
            "SELECT 1 -- :x $1",
            "SELECT 1 /* :x /* $1 */ :y */ + 2",
            "SELECT a[1:n], a[lo:hi], a[:n], a[1:2][2:n], a[f(1):n]",
            "SELECT foo$1, a$b$1 FROM t",
            "DO $do$ BEGIN x := 1; y := :z; END $do$",
            "SELECT 'never closed :x",
            "SELECT /* never closed :x",
            "SELECT $q$ never closed :x",
            "SELECT \"never closed :x",
            "SELECT 'ends in a backslash\\",
            "SELECT E'ends in a backslash\\",
            "SELECT :",
            "SELECT $",
            "SELECT JSON_OBJECT('a':b, 'c' :d, k:e)",
            "",
        ] {
            assert_eq!(found(sql), Vec::<String>::new(), "{sql}");
        }
    }

    #[test]
    fn brackets_decide_what_a_colon_means() {
        assert_eq!(found("SELECT ARRAY[:a, :b]"), [":a", ":b"]);
        assert_eq!(
            found("SELECT ARRAY[[:a,:b],[x[1:n], :c]]"),
            [":a", ":b", ":c"]
        );
        assert_eq!(found("SELECT a[1::n]"), Vec::<String>::new());
        assert_eq!(found("SELECT a[1: :n], a[f(:i):n]"), [":n", ":i"]);
        assert_eq!(found("SELECT a[1:n] WHERE x = :x"), [":x"]);
        assert_eq!(
            found("SELECT JSON_OBJECT('a': :b, KEY :k VALUE :v, 'c':coalesce(:d, 1))"),
            [":b", ":k", ":v", ":d"]
        );
        // An unclosed bracket does not spill into the next statement.
        assert_eq!(found("SELECT a[1; SELECT :x"), [":x"]);
    }

    #[test]
    fn a_function_keeps_its_own_numbers() {
        assert_eq!(
            found(
                "CREATE OR REPLACE FUNCTION f(int) RETURNS int LANGUAGE sql \
                 BEGIN ATOMIC SELECT CASE WHEN $1 > 0 THEN $1 END; SELECT $1; END; SELECT $2"
            ),
            ["$2"]
        );
        assert_eq!(
            found("CREATE FUNCTION f(int) RETURNS int RETURN $1 + 1; SELECT $1"),
            ["$1"]
        );
        assert_eq!(
            found("create procedure p(int) as 'select $1' language sql"),
            Vec::<String>::new()
        );
        assert_eq!(
            found("PREPARE q AS SELECT $1; EXECUTE q(:x)"),
            [":x"]
        );
        assert_eq!(found("CREATE TABLE t AS SELECT $1::int AS a"), ["$1"]);
    }

    #[test]
    fn values_become_quoted_literals() {
        let sql = fill(
            "SELECT * FROM t WHERE id = :id AND day > :day AND note = :note LIMIT $1",
            &[
                (":id", Some("42")),
                (":day", Some("2024-01-31")),
                (":note", None),
                ("$1", Some("10")),
            ],
        );
        assert_eq!(
            sql,
            "SELECT * FROM t WHERE id = '42' AND day > '2024-01-31' AND note = NULL LIMIT '10'"
        );
        pg_query::parse(&sql).expect("parses");
        assert_eq!(fill("SELECT :a::int", &[(":a", Some("1"))]), "SELECT '1'::int");
        assert!(substitute("SELECT :a", &scan("SELECT :a"), &Values::new()).is_err());
        let zero = Values::from([(":a".to_string(), Some("a\0b".to_string()))]);
        assert!(substitute("SELECT :a", &scan("SELECT :a"), &zero).is_err());
    }

    #[test]
    fn a_value_can_never_add_sql() {
        let nasty = [
            "'; DROP TABLE t; --",
            "\\'; DROP TABLE t; --",
            "\\",
            "$$; DROP TABLE t; $$",
            "*/ ; DROP TABLE t; /*",
            ":b",
            "$1",
            "é'\n; DROP TABLE t",
            "",
        ];
        for value in nasty {
            for sql in [
                "SELECT * FROM t WHERE a = :a",
                "SELECT * FROM t WHERE a=:a AND b=1",
                "SELECT 1 AS x LIMIT:a",
                "SELECT x:a",
                "SELECT 'q':a'r'",
                "SELECT E'q'\n:a",
            ] {
                let out = fill(sql, &[(":a", Some(value))]);
                let scanned = pg_query::scan(&out).expect("the literal is closed");
                let words: Vec<&str> = scanned
                    .tokens
                    .iter()
                    .map(|t| &out[t.start as usize..t.end as usize])
                    .collect();
                assert!(!words.contains(&"DROP"), "{out}");
                assert!(!words.contains(&";"), "{out}");
            }
        }
        // Spaces keep a quote from changing what is next to it.
        assert_eq!(fill("SELECT x:a", &[(":a", Some("1"))]), "SELECT x '1'");
        assert_eq!(
            fill("SELECT :a'r'", &[(":a", Some("1"))]),
            "SELECT '1' 'r'"
        );
    }

    #[test]
    fn pieces_say_where_each_run_came_from() {
        let sql = "SELECT 'é', :a, :b";
        let values = Values::from([
            (":a".to_string(), Some("ü".to_string())),
            (":b".to_string(), None),
        ]);
        let (out, pieces) = substitute(sql, &scan(sql), &values).unwrap();
        let pairs: Vec<(&str, &str)> = pieces
            .iter()
            .map(|p| (&sql[p.from.clone()], &out[p.to.clone()]))
            .collect();
        assert_eq!(
            pairs,
            [
                ("SELECT 'é', ", "SELECT 'é', "),
                (":a", "'ü'"),
                (", ", ", "),
                (":b", "NULL")
            ]
        );
    }

    #[test]
    fn masking_keeps_lengths_and_parses() {
        let sql = "SELECT 'é', :naïve FROM t WHERE a = :b AND c = $1 LIMIT :n";
        let masked = masked(sql);
        assert_eq!(masked.len(), sql.len());
        pg_query::parse(&masked).expect("parses");
        assert!(masked.contains("$1"));
    }
}
