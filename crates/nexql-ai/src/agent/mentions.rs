//! Composer helpers: finding the `/command` or `@reference` being typed, and
//! preparing attached content for the model.

use crate::privacy::redact_phi_patterns;

/// About 2.5k tokens.
pub const MAX_ITEM_CHARS: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerKind {
    Slash,
    At,
}

/// The token under the caret that opens a popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trigger {
    pub kind: TriggerKind,
    /// Byte offset of the `/` or `@`.
    pub start: usize,
    /// What has been typed after it.
    pub query: String,
}

/// The trigger at `cursor` (a byte offset), if any. `/` opens the command menu
/// only at the very start of the message; `@` opens the reference menu at the
/// start of a word anywhere.
pub fn active_trigger(text: &str, cursor: usize) -> Option<Trigger> {
    let cursor = cursor.min(text.len());
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let before = &text[..cursor];
    let word_start = before
        .rfind(|c: char| c.is_whitespace())
        .map(|i| i + before[i..].chars().next().map_or(1, char::len_utf8))
        .unwrap_or(0);
    let word = &before[word_start..];
    let first = word.chars().next()?;
    match first {
        '/' if word_start == 0 || before[..word_start].trim().is_empty() => Some(Trigger {
            kind: TriggerKind::Slash,
            start: word_start,
            query: word[1..].to_string(),
        }),
        '@' => Some(Trigger {
            kind: TriggerKind::At,
            start: word_start,
            query: word[1..].to_string(),
        }),
        _ => None,
    }
}

/// A leading `/name args` in a sent message: `(name, args)`.
pub fn parse_slash(text: &str) -> Option<(String, String)> {
    let t = text.trim_start();
    let rest = t.strip_prefix('/')?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .then(|| (name.to_lowercase(), args.trim().to_string()))
}

/// Replaces the trigger's text with `replacement` (plus a trailing space).
pub fn apply_completion(text: &str, trigger: &Trigger, cursor: usize, replacement: &str) -> String {
    let cursor = cursor.min(text.len());
    let mut out = String::with_capacity(text.len() + replacement.len() + 1);
    out.push_str(&text[..trigger.start]);
    out.push_str(replacement);
    out.push(' ');
    out.push_str(text[cursor..].trim_start_matches(' '));
    out
}

/// Which of the `@label` references still stand in `text`.
pub fn referenced<'a>(text: &str, labels: &'a [String]) -> Vec<&'a String> {
    labels
        .iter()
        .filter(|l| {
            let needle = format!("@{l}");
            text.match_indices(&needle).any(|(i, _)| {
                text[i + needle.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || ",.;:!?)".contains(c))
            })
        })
        .collect()
}

/// Caps attached content and redacts PHI patterns before it reaches a model.
pub fn prepare_item(content: &str) -> String {
    let (clean, _) = redact_phi_patterns(content);
    if clean.chars().count() <= MAX_ITEM_CHARS {
        return clean;
    }
    let mut cut: String = clean.chars().take(MAX_ITEM_CHARS).collect();
    cut.push_str("\n…[truncated]");
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_opens_only_at_the_start() {
        let t = active_trigger("/exp", 4).unwrap();
        assert_eq!(
            (t.kind, t.query.as_str(), t.start),
            (TriggerKind::Slash, "exp", 0)
        );
        assert!(active_trigger("look at /exp", 12).is_none());
        assert!(active_trigger("/explain select 1", 17).is_none());
    }

    #[test]
    fn at_opens_on_a_word_start() {
        let text = "compare @pub";
        let t = active_trigger(text, text.len()).unwrap();
        assert_eq!(
            (t.kind, t.query.as_str(), t.start),
            (TriggerKind::At, "pub", 8)
        );
        assert!(active_trigger("mail a@b", 8).is_none());
        let out = apply_completion(text, &t, text.len(), "@public.orders");
        assert_eq!(out, "compare @public.orders ");
    }

    #[test]
    fn parses_a_sent_command() {
        assert_eq!(
            parse_slash("/explain  select 1"),
            Some(("explain".into(), "select 1".into()))
        );
        assert_eq!(parse_slash("/plan"), Some(("plan".into(), String::new())));
        assert!(parse_slash("select 1").is_none());
        assert!(parse_slash("/usr/bin").is_none());
    }

    #[test]
    fn only_standing_references_count() {
        let labels = vec!["public.orders".to_string(), "public.users".to_string()];
        let hit = referenced("why is @public.orders slow?", &labels);
        assert_eq!(hit, vec![&labels[0]]);
        assert!(referenced("@public.orders_archive", &labels).is_empty());
    }

    #[test]
    fn long_items_are_capped() {
        let big = "x".repeat(MAX_ITEM_CHARS * 2);
        assert!(prepare_item(&big).chars().count() < MAX_ITEM_CHARS + 20);
    }
}
