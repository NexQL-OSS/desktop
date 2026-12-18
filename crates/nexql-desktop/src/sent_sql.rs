//! Remembers where the SQL sent to the server came from in an editor tab, so
//! an error position leads back to the text the person wrote. What was sent
//! can be part of the tab, have values in place of parameters, and start with
//! an added `EXPLAIN`.

use std::ops::Range;

use nexql_desktop_engine::split_statements;
use uuid::Uuid;

use crate::sql_params::{self, Placeholder, Values};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Piece {
    /// Bytes of the SQL that was sent.
    sent: Range<usize>,
    /// Bytes of the tab they came from.
    text: Range<usize>,
    /// Copied from the tab; otherwise a value in place of a parameter.
    copied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentSql {
    pub tab: Uuid,
    /// The whole tab when it ran.
    pub text: String,
    pieces: Vec<Piece>,
}

impl SentSql {
    /// `range` of the tab, sent as it is.
    pub fn copied(tab: Uuid, text: String, range: Range<usize>) -> Self {
        Self {
            tab,
            text,
            pieces: vec![Piece {
                sent: 0..range.len(),
                text: range,
                copied: true,
            }],
        }
    }

    /// `range` of the tab with `values` in place of the parameters `found` in
    /// it. Also returns the SQL to send.
    pub fn with_values(
        tab: Uuid,
        text: String,
        range: Range<usize>,
        found: &[Placeholder],
        values: &Values,
    ) -> Result<(String, Self), String> {
        let written = text.get(range.clone()).unwrap_or_default();
        let (sql, pieces) = sql_params::substitute(written, found, values)?;
        let pieces = pieces
            .into_iter()
            .map(|p| Piece {
                sent: p.to,
                text: range.start + p.from.start..range.start + p.from.end,
                copied: p.copied,
            })
            .collect();
        Ok((sql, Self { tab, text, pieces }))
    }

    /// The part `body` of what was sent, now sent with `prefix` bytes of other
    /// SQL in front.
    pub fn cut(&self, body: Range<usize>, prefix: usize) -> Self {
        let pieces = self
            .pieces
            .iter()
            .filter_map(|p| {
                let start = p.sent.start.max(body.start);
                let end = p.sent.end.min(body.end);
                (start < end).then(|| Piece {
                    sent: start - body.start + prefix..end - body.start + prefix,
                    text: if p.copied {
                        let from = p.text.start + (start - p.sent.start);
                        from..from + (end - start)
                    } else {
                        p.text.clone()
                    },
                    copied: p.copied,
                })
            })
            .collect();
        Self {
            tab: self.tab,
            text: self.text.clone(),
            pieces,
        }
    }

    /// For `explain`, which is the one statement of `sql` with an `EXPLAIN`
    /// in front.
    pub fn explained(&self, sql: &str, explain: &str) -> Self {
        let body = split_statements(sql)
            .ok()
            .and_then(|s| s.into_iter().next())
            .and_then(|s| {
                let body = s.sql.trim_end_matches(';').trim_end();
                explain
                    .ends_with(body)
                    .then_some((s.start_byte..s.start_byte + body.len(), body.len()))
            });
        match body {
            Some((range, len)) => self.cut(range, explain.len() - len),
            None => self.cut(0..0, 0),
        }
    }

    /// `sent` with the parameters back in place of their values, which is what
    /// history and the audit log keep.
    pub fn recorded(&self, sent: &str) -> String {
        if self.pieces.iter().all(|p| p.copied) && !self.pieces.is_empty() {
            return sent.to_string();
        }
        let Some((first, last)) = self.pieces.first().zip(self.pieces.last()) else {
            // Not known which part was sent, so keep all of it, unfilled.
            return self.text.clone();
        };
        let mut out = sent.get(..first.sent.start).unwrap_or_default().to_string();
        for piece in &self.pieces {
            out.push_str(self.text.get(piece.text.clone()).unwrap_or_default());
        }
        out.push_str(sent.get(last.sent.end..).unwrap_or_default());
        out
    }

    /// The bytes of the tab at `position` (1-based, in characters) of
    /// statement `statement` of `sent`. `None` when the position is not in
    /// anything the person wrote.
    pub fn locate(&self, sent: &str, statement: usize, position: u32) -> Option<Range<usize>> {
        let statement = split_statements(sent).ok()?.into_iter().nth(statement)?;
        let skip = usize::try_from(position).ok()?.checked_sub(1)?;
        let mut chars = statement.sql.char_indices();
        let at_end = skip == statement.sql.chars().count();
        // "At end of input" is one past the statement: show its last character.
        let (byte, _) = if at_end {
            chars.next_back()?
        } else {
            chars.nth(skip)?
        };
        let at = statement.start_byte + byte;
        let piece = self.pieces.iter().find(|p| p.sent.contains(&at))?;
        if !piece.copied {
            return Some(piece.text.clone());
        }
        let start = piece.text.start + (at - piece.sent.start);
        let rest = self.text.get(start..)?;
        let first = rest.chars().next()?;
        let len = if at_end {
            first.len_utf8()
        } else {
            token_len(rest, first)
        };
        Some(start..start + len)
    }
}

/// The length of the word or quoted run `rest` starts with, else of its
/// `first` character.
fn token_len(rest: &str, first: char) -> usize {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    if word(first) {
        return rest.find(|c| !word(c)).unwrap_or(rest.len());
    }
    if matches!(first, '"' | '\'') {
        let line = rest.lines().next().unwrap_or(rest);
        if let Some(end) = line[1..].find(first) {
            return end + 2;
        }
    }
    first.len_utf8()
}

/// The 1-based line and column, in characters, of a byte offset.
pub fn line_and_column(text: &str, offset: usize) -> (usize, usize) {
    let before = text.get(..offset).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    (line, column)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What PostgreSQL reports for `needle` in `statement`.
    fn position(statement: &str, needle: &str) -> u32 {
        let at = statement.find(needle).expect("the needle is there");
        statement[..at].chars().count() as u32 + 1
    }

    fn values(list: &[(&str, Option<&str>)]) -> Values {
        list.iter()
            .map(|(k, v)| (k.to_string(), v.map(str::to_string)))
            .collect()
    }

    fn filled(text: &str, range: Range<usize>, list: &[(&str, Option<&str>)]) -> (String, SentSql) {
        let found = sql_params::scan(&text[range.clone()]);
        SentSql::with_values(Uuid::nil(), text.into(), range, &found, &values(list)).unwrap()
    }

    #[test]
    fn a_position_is_found_in_a_selection_and_in_one_of_many_statements() {
        let text = "-- prüfung\nSELECT 'é', 1;\n\nSELECT 'ü', nope FROM t;\n";
        let whole = SentSql::copied(Uuid::nil(), text.into(), 0..text.len());
        let second = "SELECT 'ü', nope FROM t";
        let at = whole.locate(text, 1, position(second, "nope")).unwrap();
        assert_eq!(&text[at.clone()], "nope");
        assert_eq!(line_and_column(text, at.start), (4, 13));

        let start = text.find(" nope").unwrap() - "SELECT 'ü',".len();
        let range = start..text.len();
        let part = SentSql::copied(Uuid::nil(), text.into(), range.clone());
        let again = part
            .locate(&text[range], 0, position(second, "nope"))
            .unwrap();
        assert_eq!(again, at);
    }

    #[test]
    fn a_selection_that_starts_with_space_still_lines_up() {
        let text = "SELECT 1;\n  \n  SELECT bad";
        let range = 9..text.len();
        let sent = SentSql::copied(Uuid::nil(), text.into(), range.clone());
        let at = sent.locate(&text[range], 0, 8).unwrap();
        assert_eq!(&text[at], "bad");
    }

    #[test]
    fn values_of_other_lengths_do_not_move_the_mark() {
        let text = "SELECT 'é';\nSELECT * FROM t WHERE a=:a AND b>:b+1 AND nöpe = :a";
        let range = text.find("SELECT *").unwrap()..text.len();
        let (sql, sent) = filled(
            text,
            range,
            &[(":a", Some("a much lönger välue")), (":b", None)],
        );
        assert!(sql.contains("b> NULL +1"), "{sql}");
        for needle in ["nöpe", "t", "AND b", "+"] {
            let at = sent.locate(&sql, 0, position(&sql, needle)).unwrap();
            let line = text.find("SELECT *").unwrap();
            assert_eq!(at.start, line + text[line..].find(needle).unwrap());
            assert!(needle.starts_with(&text[at]), "{needle}");
        }
        // An error in a value points at its parameter.
        let at = sent.locate(&sql, 0, position(&sql, "'a much")).unwrap();
        assert_eq!(&text[at.clone()], ":a");
        assert_eq!(at.start, text.find(":a").unwrap());
        let at = sent.locate(&sql, 0, position(&sql, "NULL")).unwrap();
        assert_eq!(&text[at], ":b");
        assert_eq!(sent.recorded(&sql), text[text.find("SELECT *").unwrap()..]);
    }

    #[test]
    fn explain_is_not_counted() {
        let text = "SELECT 1;\n-- nöte\nSELECT nope, :x ;";
        let range = text.find("-- n").unwrap()..text.len();
        let (sql, sent) = filled(text, range, &[(":x", Some("secret"))]);
        let body = sql.trim_end_matches(';').trim_end();
        let explain = format!("EXPLAIN (FORMAT JSON) {body}");
        let sent = sent.explained(&sql, &explain);
        let at = sent
            .locate(&explain, 0, position(&explain, "nope"))
            .unwrap();
        assert_eq!(&text[at], "nope");
        assert_eq!(sent.locate(&explain, 0, 3), None, "in the added EXPLAIN");
        assert_eq!(
            sent.recorded(&explain),
            "EXPLAIN (FORMAT JSON) -- nöte\nSELECT nope, :x"
        );
        // Something unexpected still never records a value.
        let odd = sent.explained("SELECT 1", "EXPLAIN SELECT 2");
        assert!(!odd.recorded(&explain).contains("secret"));
    }

    #[test]
    fn the_end_of_the_statement_and_beyond() {
        let text = "SELECT (1 + é ;";
        let sent = SentSql::copied(Uuid::nil(), text.into(), 0..text.len());
        let count = "SELECT (1 + é".chars().count() as u32;
        let at = sent.locate(text, 0, count + 1).unwrap();
        assert_eq!(&text[at], "é");
        assert_eq!(sent.locate(text, 0, count + 2), None);
        assert_eq!(sent.locate(text, 0, 0), None);
        assert_eq!(sent.locate(text, 5, 1), None);
    }

    #[test]
    fn the_mark_covers_the_token() {
        let text = "SELECT \"no col\", 'x y', a.b, ( FROM";
        let sent = SentSql::copied(Uuid::nil(), text.into(), 0..text.len());
        let mark = |needle: &str| &text[sent.locate(text, 0, position(text, needle)).unwrap()];
        assert_eq!(mark("\"no"), "\"no col\"");
        assert_eq!(mark("'x"), "'x y'");
        assert_eq!(mark("a.b"), "a");
        assert_eq!(mark("("), "(");
    }

    #[test]
    fn recorded_sql_holds_no_values() {
        let text = ":a::int + $1:b";
        let (sql, sent) = filled(
            text,
            0..text.len(),
            &[
                (":a", Some("it's secret")),
                ("$1", Some("hidden")),
                (":b", Some("")),
            ],
        );
        assert_eq!(sent.recorded(&sql), text);
        // One statement of several, as when a result is read again.
        let text = "SELECT :a; SELECT :b + 1";
        let (sql, sent) = filled(
            text,
            0..text.len(),
            &[(":a", Some("1")), (":b", Some("22"))],
        );
        let second = split_statements(&sql).unwrap().swap_remove(1);
        let part = sent.cut(second.start_byte..second.end_byte, 0);
        assert_eq!(part.recorded(&second.sql), "SELECT :b + 1");
    }
}
