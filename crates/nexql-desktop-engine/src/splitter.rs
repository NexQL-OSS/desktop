use crate::error::EngineError;

/// A single PostgreSQL statement extracted from a multi-statement script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlStatement {
    pub index: usize,
    pub sql: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
}

/// Splits a multi-statement SQL script with PostgreSQL's parser, so a
/// SQL-standard function body (`BEGIN ATOMIC ... END`) stays one statement.
/// A script that does not parse is split by the scanner instead, so the
/// server still reports each statement's own error.
///
/// Dollar-quoted PL/pgSQL blocks (`$$...$$`, `$tag$...$tag$`), string literals,
/// and comments containing semicolons are preserved intact. Empty or
/// comment-only chunks are omitted.
pub fn split_statements(script: &str) -> Result<Vec<SqlStatement>, EngineError> {
    if script.trim().is_empty() {
        return Ok(Vec::new());
    }

    let raw_slices = match pg_query::split_with_parser(script) {
        Ok(slices) => with_leading_comments(script, slices),
        Err(_) => split_by_tokens(script),
    };

    let mut out = Vec::with_capacity(raw_slices.len());
    let base_ptr = script.as_ptr() as usize;

    for slice in raw_slices {
        let trimmed = slice.trim();
        if trimmed.is_empty() || is_only_sql_comments(trimmed) {
            continue;
        }
        let slice_start = (slice.as_ptr() as usize).saturating_sub(base_ptr);
        let leading_ws = slice.len() - slice.trim_start().len();
        let start_byte = slice_start + leading_ws;
        let end_byte = start_byte + trimmed.len();
        let start_line = 1 + script[..start_byte].bytes().filter(|&b| b == b'\n').count();

        out.push(SqlStatement {
            index: out.len(),
            sql: trimmed.to_string(),
            start_byte,
            end_byte,
            start_line,
        });
    }

    Ok(out)
}

/// Since version 18 the parser leaves the comments in front of a statement out
/// of it. They belong to it: a hint in one has to reach the server, and what
/// is run is what the person sees. Puts them back.
fn with_leading_comments<'a>(script: &'a str, slices: Vec<&'a str>) -> Vec<&'a str> {
    let base = script.as_ptr() as usize;
    let mut previous_end = 0;
    slices
        .into_iter()
        .map(|slice| {
            let start = slice.as_ptr() as usize - base;
            let end = start + slice.len();
            // Between two statements are `;`, comments and space. The next one
            // begins after the last `;` that is not in a comment.
            let mut from = previous_end;
            let mut at = previous_end;
            while at < start {
                at += leading_comments_len(&script[at..start]);
                if script[at..start].starts_with(';') {
                    at += 1;
                    from = at;
                } else {
                    break;
                }
            }
            previous_end = end;
            &script[from.min(start)..end]
        })
        .collect()
}

/// Splits at every top-level `;` token, keeping every chunk, so a
/// statement with a syntax error still reaches the server and fails there.
/// (`split_with_scanner` drops a chunk that starts with an unknown word.)
/// Semicolons inside `BEGIN ATOMIC ... END` do not split. If the script
/// cannot even be scanned (an unterminated quote), it stays whole.
fn split_by_tokens(script: &str) -> Vec<&str> {
    use pg_query::protobuf::Token;
    let Ok(scanned) = pg_query::scan(script) else {
        return vec![script];
    };
    let kinds: Vec<Option<Token>> = scanned
        .tokens
        .iter()
        .map(|t| Token::try_from(t.token).ok())
        .collect();
    let mut out = Vec::new();
    let mut start = 0usize;
    // Open CASE ... END and BEGIN ATOMIC ... END blocks.
    let mut depth = 0usize;
    for (i, t) in scanned.tokens.iter().enumerate() {
        match kinds[i] {
            Some(Token::BeginP) if kinds.get(i + 1) == Some(&Some(Token::Atomic)) => depth += 1,
            Some(Token::Case) if depth > 0 => depth += 1,
            Some(Token::EndP) if depth > 0 => depth -= 1,
            Some(Token::Ascii59) if depth == 0 => {
                let at = t.start as usize;
                if let Some(chunk) = script.get(start..at) {
                    out.push(chunk);
                }
                start = t.end as usize;
            }
            _ => {}
        }
    }
    if let Some(rest) = script.get(start..) {
        out.push(rest);
    }
    out
}

/// The statement a caret at byte `offset` is on: the one it is inside, else
/// one on the caret's line, else the one before it, else the first.
///
/// The parser counts a comment after `;` as part of the next statement, but
/// `SELECT 1; -- note` still belongs to `SELECT 1` when the caret is on that
/// line.
pub fn statement_at(script: &str, offset: usize) -> Result<Option<SqlStatement>, EngineError> {
    let mut statements = split_statements(script)?;
    let offset = (0..=offset.min(script.len()))
        .rev()
        .find(|&at| script.is_char_boundary(at))
        .unwrap_or(0);
    let line_start = script[..offset].rfind('\n').map_or(0, |at| at + 1);
    let line_end = script[offset..]
        .find('\n')
        .map_or(script.len(), |at| offset + at);
    let before = statements.iter().rposition(|s| s.end_byte <= offset);
    let before_on_line = before.filter(|&i| statements[i].end_byte >= line_start);
    let inside = statements
        .iter()
        .position(|s| s.start_byte <= offset && offset <= s.end_byte);
    let in_leading_comment = inside.is_some_and(|i| {
        let s = &statements[i];
        offset < s.start_byte + leading_comments_len(&s.sql)
    });
    let next_on_line = statements
        .iter()
        .position(|s| s.start_byte >= offset && s.start_byte <= line_end);
    let found = if in_leading_comment {
        before_on_line.or(inside)
    } else {
        inside
    }
    .or(before_on_line)
    .or(next_on_line)
    .or(before)
    .unwrap_or(0);
    Ok((found < statements.len()).then(|| statements.swap_remove(found)))
}

fn is_only_sql_comments(s: &str) -> bool {
    leading_comments_len(s) == s.len()
}

/// Bytes of whitespace and comments before the first token.
fn leading_comments_len(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i..].starts_with(b"--") {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i..].starts_with(b"/*") {
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if bytes[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else {
            return i;
        }
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitter_handles_dollar_quotes_and_multi_statements() {
        let script = r#"
-- leading comment;
SELECT 1;
CREATE FUNCTION fn_test() RETURNS int LANGUAGE plpgsql AS $body$
BEGIN
    PERFORM 1;
    RETURN 42;
END;
$body$;
SELECT 'semi;colon' AS val;
/* trailing comment only */
"#;
        let stmts = split_statements(script).expect("split script");
        assert_eq!(stmts.len(), 3);
        assert!(stmts[0].sql.contains("-- leading comment;"));
        assert!(stmts[0].sql.ends_with("SELECT 1"));
        assert_eq!(stmts[0].start_line, 2);
        assert!(stmts[1].sql.contains("CREATE FUNCTION fn_test()"));
        assert!(stmts[1].sql.contains("RETURN 42;"));
        assert_eq!(stmts[2].sql, "SELECT 'semi;colon' AS val");
    }

    #[test]
    fn comments_stay_with_the_statement_below_them() {
        let script = "/*+ SeqScan(t) */ SELECT 1; ;-- a;b\n;\n-- é;\n/* x; */ SELECT 2 -- end\n;";
        let sql: Vec<String> = split_statements(script)
            .unwrap()
            .into_iter()
            .map(|s| s.sql)
            .collect();
        assert_eq!(
            sql,
            [
                "/*+ SeqScan(t) */ SELECT 1",
                "-- é;\n/* x; */ SELECT 2 -- end"
            ]
        );
    }

    #[test]
    fn a_standard_function_body_stays_one_statement() {
        let script = "CREATE FUNCTION n() RETURNS bigint LANGUAGE sql\n\
                      BEGIN ATOMIC SELECT 1; SELECT 2; END;\nSELECT n();";
        let stmts = split_statements(script).expect("split script");
        assert_eq!(stmts.len(), 2, "{stmts:?}");
        assert!(stmts[0].sql.ends_with("END"));
        assert_eq!(stmts[1].sql, "SELECT n()");
        assert_eq!(stmts[1].start_line, 3);

        // A script with a syntax error still splits, by the scanner.
        let broken = split_statements("SELECT 1; SELECT * FRM t; SELECT 3").expect("split");
        let sql: Vec<&str> = broken.iter().map(|s| s.sql.as_str()).collect();
        assert_eq!(sql, ["SELECT 1", "SELECT * FRM t", "SELECT 3"]);
    }

    #[test]
    fn a_misspelled_statement_is_kept_so_the_server_reports_it() {
        let script = "SELECT 1;\nSELEC 2;\nSELECT 'a;b'; -- note;\nSELECT 3";
        let stmts = split_statements(script).expect("split");
        let sql: Vec<&str> = stmts.iter().map(|s| s.sql.as_str()).collect();
        assert_eq!(
            sql,
            ["SELECT 1", "SELEC 2", "SELECT 'a;b'", "-- note;\nSELECT 3"]
        );
        assert_eq!(stmts[1].start_line, 2);
        assert_eq!(&script[stmts[1].start_byte..stmts[1].end_byte], "SELEC 2");

        // With an error elsewhere, a standard function body stays whole.
        let script = "CREATE FUNCTION f() RETURNS int LANGUAGE sql\n\
                      BEGIN ATOMIC SELECT CASE WHEN true THEN 1 END; SELECT 2; END;\nSELEC 3";
        let stmts = split_statements(script).expect("split");
        assert_eq!(stmts.len(), 2, "{stmts:?}");
        assert!(stmts[0].sql.ends_with("SELECT 2; END"));
        assert_eq!(stmts[1].sql, "SELEC 3");

        // An unterminated quote leaves the script whole.
        let stmts = split_statements("SELECT 'oops; SELECT 2").expect("split");
        assert_eq!(stmts.len(), 1);
    }

    #[test]
    fn statement_at_finds_the_one_under_the_caret() {
        // `|` marks the caret.
        let at = |marked: &str| {
            let offset = marked.find('|').expect("a caret");
            statement_at(&marked.replace('|', ""), offset)
                .expect("split")
                .map(|s| s.sql)
        };
        for (marked, expected) in [
            ("SELECT 1;\n\nUPDATE t SET a = 2|", "UPDATE t SET a = 2"),
            ("SEL|ECT 1;\n\nUPDATE t SET a = 2", "SELECT 1"),
            ("SELECT 1;|\n\nUPDATE t SET a = 2", "SELECT 1"),
            ("SELECT 1;\n|\nUPDATE t SET a = 2", "SELECT 1"),
            ("SELECT 1;\n\n|UPDATE t SET a = 2", "UPDATE t SET a = 2"),
            ("SELECT 1;\n | UPDATE t SET a = 2", "UPDATE t SET a = 2"),
            ("SELECT 1; |SELECT 2", "SELECT 2"),
            ("SELECT 1; SELECT 2;\n|", "SELECT 2"),
            ("|\n\nSELECT 1; SELECT 2", "SELECT 1"),
            // A note after `;` must not run the statement below it.
            ("SELECT 1; -- note|\nDELETE FROM t", "SELECT 1"),
            (
                "SELECT 1;\n-- note|\nDELETE FROM t",
                "-- note\nDELETE FROM t",
            ),
            // One that does not parse, and text that is not ASCII.
            ("SELECT 'é';\nSELEC| 2;\nSELECT 3", "SELEC 2"),
        ] {
            assert_eq!(at(marked).as_deref(), Some(expected), "{marked}");
        }
        assert_eq!(at("|"), None);
        assert_eq!(at("-- only a note|"), None);
    }
}
