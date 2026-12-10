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

/// Splits a multi-statement SQL script using `pg_query::split_with_scanner`.
///
/// Dollar-quoted PL/pgSQL blocks (`$$...$$`, `$tag$...$tag$`), string literals,
/// and comments containing semicolons are preserved intact. Empty or
/// comment-only chunks are omitted.
pub fn split_statements(script: &str) -> Result<Vec<SqlStatement>, EngineError> {
    if script.trim().is_empty() {
        return Ok(Vec::new());
    }

    let raw_slices =
        pg_query::split_with_scanner(script).map_err(|e| EngineError::SqlSplit(e.to_string()))?;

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
}
