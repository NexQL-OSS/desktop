//! SQL in the conversation, coloured like the editor: the same tree-sitter
//! grammar and the theme's highlight colours.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::highlighter::{HighlightTheme, SyntaxHighlighter};
use gpui_kit::component::input::Rope;
use gpui_kit::component::{ActiveTheme as _, Theme};
use gpui_kit::{App, HighlightStyle, StyledText};

type Spans = Rc<Vec<(Range<usize>, HighlightStyle)>>;

/// Texts remembered before the memory starts over. A streaming reply adds
/// one with each piece that arrives.
const REMEMBERED: usize = 256;

struct Memory {
    /// Built once: compiling the grammar's queries is the slow part.
    highlighter: SyntaxHighlighter,
    /// The theme the remembered colours are from.
    theme: Arc<HighlightTheme>,
    spans: HashMap<String, Spans>,
}

thread_local! {
    static MEMORY: RefCell<Option<Memory>> = const { RefCell::new(None) };
}

/// Whether a fenced block tagged `lang` holds SQL.
pub(super) fn is_sql(lang: &str) -> bool {
    let tag = lang.split_whitespace().next().unwrap_or_default();
    ["sql", "pgsql", "plpgsql", "postgres", "postgresql", "psql"]
        .iter()
        .any(|name| tag.eq_ignore_ascii_case(name))
}

/// The editor's colours for `sql`, as ranges of its bytes. Half-written SQL
/// is fine: what can be read is coloured.
fn spans(sql: &str, theme: &Arc<HighlightTheme>) -> Spans {
    MEMORY.with_borrow_mut(|memory| {
        let memory = memory.get_or_insert_with(|| Memory {
            highlighter: SyntaxHighlighter::new("sql"),
            theme: theme.clone(),
            spans: HashMap::new(),
        });
        if !Arc::ptr_eq(&memory.theme, theme) {
            memory.theme = theme.clone();
            memory.spans.clear();
        }
        if let Some(found) = memory.spans.get(sql) {
            return found.clone();
        }
        memory.highlighter.update(None, &Rope::from(sql), None);
        let mut found = memory.highlighter.styles(&(0..sql.len()), &**theme);
        found.retain(|(range, style)| !range.is_empty() && *style != HighlightStyle::default());
        let found = Rc::new(found);
        if memory.spans.len() >= REMEMBERED {
            memory.spans.clear();
        }
        memory.spans.insert(sql.to_string(), found.clone());
        found
    })
}

/// `sql` as coloured text, its layout kept. `tail` follows it uncoloured,
/// for the cursor of a reply that is still arriving.
pub(super) fn sql_text(sql: &str, tail: &str, cx: &App) -> StyledText {
    let theme: &Theme = cx.theme();
    let spans = spans(sql, &theme.highlight_theme);
    StyledText::new(format!("{sql}{tail}")).with_highlights(spans.iter().cloned())
}

/// The start of `sql` for a card: at most `lines` lines and `chars`
/// characters, with `…` when something was left out.
pub(super) fn excerpt(sql: &str, lines: usize, chars: usize) -> String {
    let sql = sql.trim();
    let mut out = sql.split('\n').take(lines).collect::<Vec<_>>().join("\n");
    if let Some((end, _)) = out.char_indices().nth(chars) {
        out.truncate(end);
    }
    if out.len() < sql.len() {
        out.truncate(out.trim_end().len());
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coloured<'a>(sql: &'a str, theme: &Arc<HighlightTheme>) -> Vec<&'a str> {
        spans(sql, theme)
            .iter()
            .map(|(r, _)| &sql[r.clone()])
            .collect()
    }

    #[test]
    fn sql_fences_are_known() {
        for lang in ["sql", "SQL", "pgsql", "postgresql", "plpgsql", "sql title"] {
            assert!(is_sql(lang), "{lang}");
        }
        for lang in ["", "json", "viz", "sqlite3x", "rust"] {
            assert!(!is_sql(lang), "{lang}");
        }
    }

    #[test]
    fn colours_come_from_the_theme() {
        for theme in [
            HighlightTheme::default_dark(),
            HighlightTheme::default_light(),
        ] {
            let sql = "SELECT 'é' FROM t WHERE n = 1";
            let found = coloured(sql, &theme);
            for word in ["SELECT", "'é'", "FROM", "1"] {
                assert!(found.contains(&word), "{word} in {found:?}");
            }
            let colour = |text: &str| {
                spans(sql, &theme)
                    .iter()
                    .find(|(r, _)| &sql[r.clone()] == text)
                    .and_then(|(_, style)| style.color)
            };
            assert_eq!(
                colour("SELECT"),
                theme.style.syntax.style("keyword").and_then(|s| s.color)
            );
        }
    }

    #[test]
    fn a_reply_still_arriving_is_coloured_at_every_length() {
        let theme = HighlightTheme::default_dark();
        let sql = "-- né\nSELECT a, 'x y' FROM \"T\" WHERE b >= 10;";
        for end in (0..=sql.len()).filter(|&i| sql.is_char_boundary(i)) {
            let part = &sql[..end];
            let mut last = 0;
            for (range, _) in spans(part, &theme).iter() {
                assert!(range.start >= last && range.end <= part.len(), "{part:?}");
                assert!(part.is_char_boundary(range.start) && part.is_char_boundary(range.end));
                last = range.end;
            }
            if end >= "-- né\nSELECT ".len() {
                assert!(coloured(part, &theme).contains(&"SELECT"), "{part:?}");
            }
        }
    }

    /// One highlighter serves every block, so what it read before must not
    /// show in the next one.
    #[test]
    fn earlier_texts_leave_no_trace() {
        let theme = HighlightTheme::default_dark();
        let texts = [
            "SELECT * FROM orders WHERE total > 100 ORDER BY id;",
            "x",
            "DELETE FROM t",
            "/* open comment",
            "UPDATE t SET a = 'b' WHERE c",
            "",
            "SELECT 1",
        ];
        for sql in texts {
            let reused = spans(sql, &theme);
            let mut fresh = SyntaxHighlighter::new("sql");
            fresh.update(None, &Rope::from(sql), None);
            let mut expected = fresh.styles(&(0..sql.len()), &*theme);
            expected.retain(|(r, s)| !r.is_empty() && *s != HighlightStyle::default());
            assert_eq!(*reused, expected, "{sql:?}");
        }
    }

    #[test]
    fn a_card_shows_the_start_of_long_sql() {
        assert_eq!(excerpt("  SELECT 1\n", 6, 400), "SELECT 1");
        assert_eq!(excerpt("a\nb\nc", 2, 400), "a\nb…");
        assert_eq!(excerpt("éééé", 6, 2), "éé…");
    }
}
