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
        Ok(slices) => slices,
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

fn is_only_sql_comments(s: &str) -> bool {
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
            return false;
        }
    }
    true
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
}
