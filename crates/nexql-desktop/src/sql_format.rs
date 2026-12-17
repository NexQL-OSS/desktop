//! The Format SQL command. The layout comes from [`crate::sql_pretty`]; here
//! the result is checked with PostgreSQL's own scanner, and thrown away unless
//! every token and comment is the same as before. Only white space and the
//! case of keywords can differ, so a statement cannot come to mean something
//! else.

use std::ops::Range;

use crate::sql_pretty::{self, Kind};

const REFUSED: &str = "Left as it was: formatting could have changed what this SQL means.";

/// The scanner's view of `sql`: keywords folded, everything else exact.
fn tokens(sql: &str) -> Result<Vec<(i32, String)>, String> {
    let scanned = pg_query::scan(sql)
        .map_err(|_| "Left as it was: this is not SQL that can be read (an unclosed quote?).")?;
    scanned
        .tokens
        .iter()
        .map(|t| {
            let text = sql
                .get(t.start as usize..t.end as usize)
                .ok_or(REFUSED)?
                .trim_end();
            // A psql command ends at its line break, which layout may move.
            if text.starts_with('\\') {
                return Err("Left as it was: psql commands are not formatted.".to_string());
            }
            let text = if t.keyword_kind == 0 {
                text.to_string()
            } else {
                text.to_ascii_lowercase()
            };
            Ok((t.token, text))
        })
        .collect()
}

/// Lays `sql` out with `indent` as one level, keeping the white space around it.
fn lay_out(sql: &str, indent: &str) -> String {
    let body = sql.trim();
    if body.is_empty() {
        return sql.to_string();
    }
    let lead = &sql[..sql.len() - sql.trim_start().len()];
    let trail = &sql[sql.trim_end().len()..];
    format!("{lead}{}{trail}", sql_pretty::layout(body, indent, true))
}

/// Formats a whole tab or cell.
pub fn format(sql: &str, indent: &str) -> Result<String, String> {
    let before = tokens(sql)?;
    let out = lay_out(sql, indent);
    if tokens(&out)? != before {
        return Err(REFUSED.into());
    }
    Ok(out)
}

/// The replacement for the selected `range` of `doc`, indented like the line it
/// starts on. Checked against the whole of `doc`.
pub fn format_selection(doc: &str, range: Range<usize>, indent: &str) -> Result<String, String> {
    let selected = doc.get(range.clone()).ok_or(REFUSED)?;
    let line = &doc[..range.start];
    let line = &line[line.rfind('\n').map_or(0, |p| p + 1)..];
    let margin = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
    // Only line breaks between tokens get the margin, never ones in a string.
    let out: String = sql_pretty::tokenize(&lay_out(selected, indent))
        .iter()
        .map(|t| match t.kind {
            Kind::Space => t.text.replace('\n', &format!("\n{margin}")),
            _ => t.text.to_string(),
        })
        .collect();
    let whole = format!("{}{out}{}", &doc[..range.start], &doc[range.end..]);
    if tokens(&whole)? != tokens(doc)? {
        return Err(REFUSED.into());
    }
    Ok(out)
}

/// Where the caret at `cursor` in `before` belongs in the formatted `after`:
/// behind the same number of visible characters.
pub fn caret_after(before: &str, cursor: usize, after: &str) -> usize {
    let visible = |c: &char| !c.is_whitespace();
    let count = before
        .get(..cursor)
        .unwrap_or(before)
        .chars()
        .filter(visible)
        .count();
    if count == 0 {
        return 0;
    }
    after
        .char_indices()
        .filter(|(_, c)| visible(c))
        .nth(count - 1)
        .map_or(after.len(), |(at, c)| at + c.len_utf8())
}

/// Comments out the lines `range` touches with `--`, or removes it when they
/// all have it. Returns the whole lines and what goes in their place.
pub fn toggle_comment(text: &str, range: Range<usize>) -> (Range<usize>, String) {
    let start = text[..range.start].rfind('\n').map_or(0, |i| i + 1);
    // A selection ending at the start of a line does not take that line.
    let end = if range.end > range.start && text[..range.end].ends_with('\n') {
        range.end - 1
    } else {
        range.end
    };
    let end = text[end..].find('\n').map_or(text.len(), |i| end + i);
    let lines: Vec<&str> = text[start..end].split('\n').collect();
    let written = || lines.iter().filter(|l| !l.trim().is_empty());
    let remove = written().count() > 0 && written().all(|l| l.trim_start().starts_with("--"));
    // One column for them all, so the block keeps its shape.
    let at = written()
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let out: Vec<String> = lines
        .iter()
        .map(|line| {
            if line.trim().is_empty() && lines.len() > 1 {
                line.to_string()
            } else if remove {
                let code = line.trim_start();
                let indent = &line[..line.len() - code.len()];
                let rest = code.strip_prefix("--").unwrap_or(code);
                format!("{indent}{}", rest.strip_prefix(' ').unwrap_or(rest))
            } else {
                let at = at.min(line.len());
                format!("{}-- {}", &line[..at], &line[at..])
            }
        })
        .collect();
    (start..end, out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Formats, and checks that a second pass changes nothing.
    fn stable(sql: &str) -> String {
        let once = format(sql, "  ").unwrap_or_else(|e| panic!("{e}: {sql}"));
        assert_eq!(format(&once, "  ").unwrap(), once, "not stable: {sql}");
        once
    }

    #[test]
    fn statements_are_laid_out_and_comments_stay_where_they_were() {
        assert_eq!(
            stable(
                "-- header\n\nselect id, -- the key\n  name from t where a = 1; -- done\n\n-- next\nselect 2\n"
            ),
            "-- header\n\nSELECT id, -- the key\n  name\nFROM t\nWHERE a = 1; -- done\n\n-- next\nSELECT 2\n"
        );
        assert_eq!(
            stable("select /* all */ t.key, u.order from t, u"),
            "SELECT /* all */ t.key, u.order\nFROM t, u"
        );
    }

    #[test]
    fn long_lists_and_table_definitions_break() {
        let long = stable(
            "select customer_identifier, customer_full_name, customer_email_address, account_created_at from customers",
        );
        assert_eq!(
            long,
            "SELECT customer_identifier,\n  customer_full_name,\n  customer_email_address,\n  account_created_at\nFROM customers"
        );
        assert_eq!(
            stable(
                "create table t (id bigint primary key, owner int references u (id) on delete set null)"
            ),
            "CREATE TABLE t (\n  id bigint PRIMARY KEY,\n  owner int REFERENCES u (id) ON DELETE SET NULL\n)"
        );
        assert_eq!(
            format("select * from (select 1) s", "\t").unwrap(),
            "SELECT *\nFROM (\n\tSELECT 1\n) s"
        );
    }

    #[test]
    fn awkward_sql_keeps_its_tokens() {
        for sql in [
            "select a::text, b->>'k', c @> '{1}', -1, 2 - -1, x <> y from t",
            "create function f() returns int language sql as $$ select  1 -- x\n $$;",
            "select e'a\\'b', u&'d', b'101', \"Weird  Name\" from \"T\"",
            "select 1 where a is distinct from b and c between 1 and 2",
            "insert into t (a) values (1) on conflict (a) do update set a = excluded.a returning *",
            "with x as (select 1) select * from x union all select 2 order by 1",
            "grant select, update on t to r",
            "select 1 /* open /* nested */ still */ from t",
        ] {
            match format(sql, "  ") {
                Ok(out) => assert_eq!(tokens(&out).unwrap(), tokens(sql).unwrap(), "{sql}"),
                // Refusing is allowed; changing the meaning is not.
                Err(why) => assert!(sql.contains("nested"), "{why}: {sql}"),
            }
        }
    }

    #[test]
    fn a_psql_variable_stays_glued_to_its_colon() {
        // Breaking `:limit` at LIMIT would leave psql a bare colon.
        assert_eq!(
            stable("select * from t limit :limit offset :from"),
            "SELECT *\nFROM t\nLIMIT :limit\nOFFSET :from"
        );
        assert_eq!(stable("and a = 1"), "AND a = 1");
    }

    #[test]
    fn what_cannot_be_kept_is_refused() {
        // Two lines make one string; one line would be a syntax error.
        assert!(format("select 'a'\n'b'", "  ").is_err());
        assert!(format("select 'open", "  ").is_err());
        assert!(format("\\d t\nselect 1", "  ").is_err());
    }

    #[test]
    fn a_selection_is_formatted_in_place() {
        let doc = "select 1;\n  select a from t where b = 'x\ny';\nselect 3";
        let start = doc.find("select a").unwrap();
        let end = doc.find("\nselect 3").unwrap() - 1;
        assert_eq!(
            format_selection(doc, start..end, "  ").unwrap(),
            "SELECT a\n  FROM t\n  WHERE b = 'x\ny'"
        );
        // Half a word selected.
        assert!(format_selection("select abc", 0..8, "  ").is_ok());
        // A selection from inside a string would lay its text out.
        let inside = "select 'a  from  b'";
        assert!(format_selection(inside, 8..inside.len(), "  ").is_err());
    }

    #[test]
    fn the_caret_stays_behind_the_same_text() {
        let (before, after) = ("select  a from t", "SELECT a\nFROM t");
        assert_eq!(caret_after(before, 9, after), 8);
        assert_eq!(caret_after(before, 0, after), 0);
        assert_eq!(caret_after(before, before.len(), after), after.len());
    }

    #[test]
    fn comments_go_on_and_come_off_whole_lines() {
        let apply = |text: &str, range: Range<usize>| {
            let (lines, new) = toggle_comment(text, range);
            let mut out = text.to_string();
            out.replace_range(lines, &new);
            out
        };
        // A caret takes its line.
        assert_eq!(
            apply("SELECT 1;\nSELECT 2;", 12..12),
            "SELECT 1;\n-- SELECT 2;"
        );
        assert_eq!(apply("-- SELECT 1;", 0..0), "SELECT 1;");
        // A block is commented at one column, blank lines left alone.
        let block = "SELECT a,\n\n  b\nFROM t;\n";
        let off = apply(block, 0..block.len());
        assert_eq!(off, "-- SELECT a,\n\n--   b\n-- FROM t;\n");
        assert_eq!(apply(&off, 0..off.len()), block);
        // Mixed lines are all commented, not flipped one by one.
        assert_eq!(apply("--a\nb", 0..5), "-- --a\n-- b");
        assert_eq!(apply("", 0..0), "-- ");
    }
}
