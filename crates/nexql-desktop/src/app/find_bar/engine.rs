//! Find and replace over a plain string, with no GPUI code. Every offset is a
//! UTF-8 byte offset into the searched text, as the editor uses.
//!
//! A query is matched as typed, or as a regular expression (`regex` crate
//! syntax, `^` and `$` per line). Whole word uses the same word characters as
//! the Vim mode's `*`: letters, digits and `_`.

use std::ops::Range;

use regex::{Regex, RegexBuilder};

use crate::vim::is_keyword;

/// More matches than this are not highlighted or counted one by one.
pub(super) const MATCH_LIMIT: usize = 10_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app) struct FindOptions {
    pub match_case: bool,
    pub whole_word: bool,
    pub regex: bool,
}

/// A compiled query.
#[derive(Debug)]
pub(super) struct Matcher {
    regex: Regex,
    whole_word: bool,
    /// `$1` and `${name}` in the replacement name groups.
    expand: bool,
}

/// Compiles `query`. An empty query matches nothing and gives `Ok(None)`; an
/// invalid regular expression gives a one-line reason.
pub(super) fn compile(query: &str, options: FindOptions) -> Result<Option<Matcher>, String> {
    if query.is_empty() {
        return Ok(None);
    }
    let source = if options.regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    let regex = RegexBuilder::new(&source)
        .case_insensitive(!options.match_case)
        .multi_line(true)
        .size_limit(1 << 20)
        .build()
        .map_err(|e| short_error(&e.to_string()))?;
    Ok(Some(Matcher {
        regex,
        whole_word: options.whole_word,
        expand: options.regex,
    }))
}

/// The last line of the `regex` crate's message, which says what is wrong.
fn short_error(message: &str) -> String {
    let line = message
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("invalid pattern");
    let line = line.strip_prefix("error: ").unwrap_or(line);
    format!("Invalid regular expression: {line}")
}

impl Matcher {
    /// Every match in order, at most `limit` of them, and whether more were
    /// left out. Empty matches (`^`, `x*`) are skipped: there is nothing to
    /// highlight or replace.
    pub fn find(&self, text: &str, limit: usize) -> (Vec<Range<usize>>, bool) {
        let mut out = Vec::new();
        let mut at = 0;
        while at <= text.len() {
            let Some(m) = self.regex.find_at(text, at) else {
                break;
            };
            let range = m.range();
            if range.is_empty() {
                at = after_char(text, range.end);
                continue;
            }
            if self.whole_word && !is_whole_word(text, &range) {
                // A later start may still be a whole word, e.g. `ab` in `aab`.
                at = after_char(text, range.start);
                continue;
            }
            if out.len() == limit {
                return (out, true);
            }
            at = range.end;
            out.push(range);
        }
        (out, false)
    }

    /// Whether `text` has at least one match, without collecting them.
    pub fn is_match(&self, text: &str) -> bool {
        let mut at = 0;
        while at <= text.len() {
            let Some(m) = self.regex.find_at(text, at) else {
                return false;
            };
            let range = m.range();
            if range.is_empty() {
                at = after_char(text, range.end);
                continue;
            }
            if self.whole_word && !is_whole_word(text, &range) {
                at = after_char(text, range.start);
                continue;
            }
            return true;
        }
        false
    }

    /// What `range`, one of [`Self::find`]'s matches, becomes: `replacement`
    /// as typed, or with its groups filled in for a regular expression.
    pub fn replacement_for(&self, text: &str, range: &Range<usize>, replacement: &str) -> String {
        if !self.expand {
            return replacement.to_string();
        }
        match self.regex.captures_at(text, range.start) {
            Some(caps) if caps.get(0).is_some_and(|m| m.range() == *range) => {
                let mut out = String::new();
                caps.expand(replacement, &mut out);
                out
            }
            _ => replacement.to_string(),
        }
    }

    /// The text with every match replaced, and how many there were.
    pub fn replace_all(&self, text: &str, replacement: &str) -> (String, usize) {
        let (matches, _) = self.find(text, usize::MAX);
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for range in &matches {
            out.push_str(&text[last..range.start]);
            out.push_str(&self.replacement_for(text, range, replacement));
            last = range.end;
        }
        out.push_str(&text[last..]);
        (out, matches.len())
    }
}

/// The offset just past the character at `at`, or past the end.
fn after_char(text: &str, at: usize) -> usize {
    text[at..]
        .chars()
        .next()
        .map_or(text.len() + 1, |c| at + c.len_utf8())
}

/// Whether `range` starts and ends at word edges. An edge that is itself
/// punctuation or space always counts, so `-x` is found in `a-x`.
fn is_whole_word(text: &str, range: &Range<usize>) -> bool {
    let first = text[range.clone()].chars().next();
    let last = text[range.clone()].chars().next_back();
    let before = text[..range.start].chars().next_back();
    let after = text[range.end..].chars().next();
    let joined =
        |a: Option<char>, b: Option<char>| a.is_some_and(is_keyword) && b.is_some_and(is_keyword);
    !joined(before, first) && !joined(last, after)
}

/// The match to go to from the editor's selection: forward, the first that
/// starts at or after its end; backward, the last that starts before its
/// start. Both wrap around. The selected match itself is skipped either way.
pub(super) fn step(
    matches: &[Range<usize>],
    selection: &Range<usize>,
    forward: bool,
) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    if forward {
        Some(
            matches
                .iter()
                .position(|m| m.start >= selection.end)
                .unwrap_or(0),
        )
    } else {
        Some(
            matches
                .iter()
                .rposition(|m| m.start < selection.start)
                .unwrap_or(matches.len() - 1),
        )
    }
}

/// The first match that starts at or after `offset`, wrapping to the first.
pub(super) fn at_or_after(matches: &[Range<usize>], offset: usize) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    Some(matches.iter().position(|m| m.start >= offset).unwrap_or(0))
}

/// `3 of 12`, or a count when no match is the current one.
pub(super) fn count_label(current: Option<usize>, total: usize, truncated: bool) -> String {
    let more = if truncated { "+" } else { "" };
    match (current, total) {
        (_, 0) => "No results".to_string(),
        (Some(i), _) => format!("{} of {total}{more}", i + 1),
        (None, 1) => "1 result".to_string(),
        (None, _) => format!("{total}{more} results"),
    }
}

/// The selection as a starting query: one line of text, escaped when the
/// query is a regular expression.
pub(super) fn seed_query(selected: &str, regex: bool) -> Option<String> {
    if selected.is_empty() || selected.contains('\n') {
        return None;
    }
    Some(if regex {
        regex::escape(selected)
    } else {
        selected.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: FindOptions = FindOptions {
        match_case: false,
        whole_word: false,
        regex: false,
    };

    fn find(text: &str, query: &str, options: FindOptions) -> Vec<Range<usize>> {
        compile(query, options)
            .unwrap()
            .map(|m| m.find(text, MATCH_LIMIT).0)
            .unwrap_or_default()
    }

    fn found<'a>(text: &'a str, query: &str, options: FindOptions) -> Vec<&'a str> {
        find(text, query, options)
            .into_iter()
            .map(|r| &text[r])
            .collect()
    }

    #[test]
    fn find_ignores_case_unless_asked() {
        let text = "SELECT id FROM t; select 1; Select";
        assert_eq!(found(text, "select", PLAIN).len(), 3);
        let case = FindOptions {
            match_case: true,
            ..PLAIN
        };
        assert_eq!(found(text, "select", case), vec!["select"]);
        assert_eq!(find(text, "SELECT", case), vec![0..6]);
    }

    #[test]
    fn find_treats_the_query_as_text_unless_regex() {
        let text = "a.b axb (x) a.b";
        assert_eq!(found(text, "a.b", PLAIN), vec!["a.b", "a.b"]);
        assert_eq!(found(text, "(x)", PLAIN), vec!["(x)"]);
        let regex = FindOptions {
            regex: true,
            ..PLAIN
        };
        assert_eq!(found(text, "a.b", regex), vec!["a.b", "axb", "a.b"]);
        assert_eq!(found("id1 id22 x", r"id\d+", regex), vec!["id1", "id22"]);
    }

    #[test]
    fn whole_word_needs_word_edges() {
        let word = FindOptions {
            whole_word: true,
            ..PLAIN
        };
        let text = "id user_id idx id; (id)";
        assert_eq!(find(text, "id", word), vec![0..2, 15..17, 20..22]);
        // A later start can still be a word after a rejected one.
        assert_eq!(found("aab ab", "ab", word), vec!["ab"]);
        // Punctuation at the edge of the query is its own boundary.
        assert_eq!(found("a-x", "-x", word), vec!["-x"]);
        // Unicode letters are word characters.
        assert!(find("éid", "id", word).is_empty());
        let regex_word = FindOptions {
            regex: true,
            whole_word: true,
            ..PLAIN
        };
        assert_eq!(found("t1 t22 xt3", r"t\d+", regex_word), vec!["t1", "t22"]);
    }

    #[test]
    fn regex_lines_and_multi_line_matches() {
        let regex = FindOptions {
            regex: true,
            ..PLAIN
        };
        let text = "select 1\nfrom a;\nselect 2\n  from b;";
        assert_eq!(found(text, "^select", regex).len(), 2);
        assert_eq!(found(text, r";$", regex).len(), 2);
        assert_eq!(
            found(text, r"\d\n\s*from", regex),
            vec!["1\nfrom", "2\n  from"]
        );
        // A plain query matches across a newline too.
        assert_eq!(find("a\nb a\nb", "a\nb", PLAIN), vec![0..3, 4..7]);
    }

    #[test]
    fn offsets_are_utf8_bytes() {
        let text = "café → CAFÉ 東京 café";
        let hits = find(text, "café", PLAIN);
        assert_eq!(hits.len(), 3, "case folding covers É");
        for r in &hits {
            assert!(text.is_char_boundary(r.start) && text.is_char_boundary(r.end));
        }
        assert_eq!(&text[hits[2].clone()], "café");
        let tokyo = find(text, "東京", PLAIN);
        assert_eq!(&text[tokyo[0].clone()], "東京");
        assert_eq!(tokyo[0].len(), 6);
    }

    #[test]
    fn empty_query_and_empty_matches_find_nothing() {
        assert!(compile("", PLAIN).unwrap().is_none());
        let regex = FindOptions {
            regex: true,
            ..PLAIN
        };
        assert!(find("abc\ndef", "^", regex).is_empty());
        assert_eq!(found("baab", "a*", regex), vec!["aa"]);
        let m = compile("x*", regex).unwrap().unwrap();
        assert_eq!(m.replace_all("abc", "-"), ("abc".to_string(), 0));
    }

    #[test]
    fn an_invalid_regex_is_an_error_not_a_panic() {
        let regex = FindOptions {
            regex: true,
            ..PLAIN
        };
        for bad in ["(", "[a-", "a{2,1}", "*"] {
            let why = compile(bad, regex).unwrap_err();
            assert!(why.starts_with("Invalid regular expression"), "{why}");
            assert!(!why.contains('\n'), "{why}");
        }
        // The same text is fine when it is not a regex.
        assert_eq!(found("f(x", "(", PLAIN), vec!["("]);
    }

    #[test]
    fn replace_all_counts_and_keeps_the_rest() {
        let m = compile("id", PLAIN).unwrap().unwrap();
        let (out, n) = m.replace_all("ID, id, user_id", "key");
        assert_eq!((out.as_str(), n), ("key, key, user_key", 3));

        let word = FindOptions {
            whole_word: true,
            ..PLAIN
        };
        let m = compile("id", word).unwrap().unwrap();
        assert_eq!(
            m.replace_all("ID, id, user_id", "key"),
            ("key, key, user_id".to_string(), 2)
        );

        let none = compile("zzz", PLAIN).unwrap().unwrap();
        assert_eq!(none.replace_all("abc", "x"), ("abc".to_string(), 0));

        // Multi-byte text around and in the matches.
        let m = compile("é", PLAIN).unwrap().unwrap();
        assert_eq!(m.replace_all("été Été", "e"), ("ete ete".to_string(), 4));
    }

    #[test]
    fn regex_replacements_fill_in_groups_and_text_ones_do_not() {
        let regex = FindOptions {
            regex: true,
            ..PLAIN
        };
        let m = compile(r"(\w+)\s*=\s*(\d+)", regex).unwrap().unwrap();
        assert_eq!(
            m.replace_all("a = 1 and b=22", "$2 = ${1}"),
            ("1 = a and 22 = b".to_string(), 2)
        );
        let text = "x=1";
        let (hits, _) = m.find(text, MATCH_LIMIT);
        assert_eq!(m.replacement_for(text, &hits[0], "[$1]"), "[x]");

        let plain = compile("a", PLAIN).unwrap().unwrap();
        assert_eq!(plain.replace_all("a b", "$1"), ("$1 b".to_string(), 1));
    }

    #[test]
    fn the_match_limit_reports_truncation() {
        let m = compile("a", PLAIN).unwrap().unwrap();
        let (hits, more) = m.find("aaaa", 3);
        assert_eq!((hits.len(), more), (3, true));
        let (hits, more) = m.find("aaa", 3);
        assert_eq!((hits.len(), more), (3, false));
    }

    #[test]
    fn step_moves_from_the_selection_and_wraps() {
        let matches = vec![0..2, 5..7, 10..12];
        // From a caret.
        assert_eq!(step(&matches, &(3..3), true), Some(1));
        assert_eq!(step(&matches, &(3..3), false), Some(0));
        // From a selected match, to its neighbours.
        assert_eq!(step(&matches, &(5..7), true), Some(2));
        assert_eq!(step(&matches, &(5..7), false), Some(0));
        // Around the ends.
        assert_eq!(step(&matches, &(10..12), true), Some(0));
        assert_eq!(step(&matches, &(0..2), false), Some(2));
        assert_eq!(step(&[], &(0..0), true), None);

        assert_eq!(at_or_after(&matches, 5), Some(1));
        assert_eq!(at_or_after(&matches, 11), Some(0));
        assert_eq!(at_or_after(&[], 0), None);
    }

    #[test]
    fn labels_and_seeds() {
        assert_eq!(count_label(Some(2), 12, false), "3 of 12");
        assert_eq!(count_label(None, 12, false), "12 results");
        assert_eq!(count_label(None, 1, false), "1 result");
        assert_eq!(count_label(None, 0, false), "No results");
        assert_eq!(count_label(Some(0), 10_000, true), "1 of 10000+");

        assert_eq!(seed_query("a.b", false).as_deref(), Some("a.b"));
        assert_eq!(seed_query("a.b", true).as_deref(), Some(r"a\.b"));
        assert_eq!(seed_query("", false), None);
        assert_eq!(seed_query("a\nb", false), None);
    }
}
