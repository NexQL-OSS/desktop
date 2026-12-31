//! Tool calls that a DeepSeek model wrote into its answer.
//!
//! The model writes calls in its own markup (`<｜DSML｜invoke name="...">`) and
//! the provider is meant to turn that into `tool_calls`. Sometimes the markup
//! comes through as text instead. It is read here, so that the call goes the
//! normal way, approval included, and the person never sees the markup.

use serde_json::{Map, Value};

const NAME: &str = "DSML";

/// `<｜DSML｜name attributes>`, or its closing form.
struct Tag<'a> {
    closing: bool,
    name: &'a str,
    attrs: &'a str,
    /// Bytes from `<` to `>`.
    len: usize,
}

/// Bars and spaces around the name differ between model versions.
fn is_filler(c: char) -> bool {
    c == '|' || c == '｜' || c.is_whitespace()
}

/// The tag that starts at the `<` that `s` begins with.
fn tag_at(s: &str) -> Option<Tag<'_>> {
    let rest = s.strip_prefix('<')?;
    let (closing, rest) = match rest.trim_start().strip_prefix('/') {
        Some(rest) => (true, rest),
        None => (false, rest),
    };
    let inner = rest.trim_start_matches(is_filler).strip_prefix(NAME)?;
    let named = inner.trim_start_matches(is_filler);
    if named.len() == inner.len() {
        return None;
    }
    let end = named.find('>')?;
    let body = &named[..end];
    let cut = body.find(char::is_whitespace).unwrap_or(body.len());
    Some(Tag {
        closing,
        name: &body[..cut],
        attrs: &body[cut..],
        len: s.len() - named.len() + end + 1,
    })
}

/// The next tag with this name, and where it starts.
fn next_tag<'a>(s: &'a str, closing: bool, name: &str) -> Option<(usize, Tag<'a>)> {
    s.match_indices('<').find_map(|(at, _)| {
        tag_at(&s[at..])
            .filter(|t| t.closing == closing && t.name == name)
            .map(|t| (at, t))
    })
}

fn attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let at = attrs.find(&format!("{name}=\""))? + name.len() + 2;
    attrs[at..].split_once('"').map(|(value, _)| value)
}

/// Whether `s`, which begins with `<`, is markup or may still become markup
/// when more text arrives.
fn may_open(s: &str) -> bool {
    let rest = s[1..].trim_start_matches(is_filler);
    if rest.len() >= NAME.len() {
        rest.starts_with(NAME)
    } else {
        NAME.starts_with(rest)
    }
}

/// How much of a growing answer can be shown: up to the markup, if there is
/// any. An example inside a code block is text.
pub fn visible_len(text: &str) -> usize {
    text.match_indices('<')
        .map(|(at, _)| at)
        .find(|&at| may_open(&text[at..]) && text[..at].matches("```").count().is_multiple_of(2))
        .unwrap_or(text.len())
}

/// Whether the answer holds markup, whole or not.
pub fn is_markup(text: &str) -> bool {
    tag_at(&text[visible_len(text)..]).is_some()
}

/// Splits an answer into its text and the calls written into it. `None` when it
/// holds no complete call: one that was cut off must not run.
pub fn split_calls(text: &str) -> Option<(String, Vec<(String, Value)>)> {
    let start = visible_len(text);
    let mut rest = &text[start..];
    tag_at(rest).filter(|t| !t.closing)?;
    let mut calls = Vec::new();
    while let Some((at, open)) = next_tag(rest, false, "invoke") {
        let body = &rest[at + open.len..];
        let Some((end, close)) = next_tag(body, true, "invoke") else {
            break;
        };
        if let Some(name) = attr(open.attrs, "name").filter(|n| !n.is_empty()) {
            calls.push((name.to_string(), parameters(&body[..end])));
        }
        rest = &body[end + close.len..];
    }
    (!calls.is_empty()).then(|| (text[..start].trim_end().to_string(), calls))
}

fn parameters(mut rest: &str) -> Value {
    let mut out = Map::new();
    while let Some((at, open)) = next_tag(rest, false, "parameter") {
        let body = &rest[at + open.len..];
        let Some((end, close)) = next_tag(body, true, "parameter") else {
            break;
        };
        if let Some(name) = attr(open.attrs, "name") {
            let raw = &body[..end];
            // Anything that is not marked as a string is JSON.
            let value = if attr(open.attrs, "string") == Some("false") {
                serde_json::from_str(raw.trim()).unwrap_or_else(|_| raw.into())
            } else {
                raw.into()
            };
            out.insert(name.to_string(), value);
        }
        rest = &body[end + close.len..];
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const LEAKED: &str = "Let me look.\n\n<｜DSML｜tool_calls>\n<｜DSML｜invoke name=\"run_select\">\n<｜DSML｜parameter name=\"sql\" string=\"true\">SELECT * FROM t WHERE a < 3 AND b > 1</｜DSML｜parameter>\n<｜DSML｜parameter name=\"limit\" string=\"false\">5</｜DSML｜parameter>\n</｜DSML｜invoke>\n<｜DSML｜invoke name=\"app_state\">\n</｜DSML｜invoke>\n</｜DSML｜tool_calls>";

    #[test]
    fn calls_are_taken_out_of_the_text() {
        let (text, calls) = split_calls(LEAKED).unwrap();
        assert_eq!(text, "Let me look.");
        assert_eq!(
            calls,
            [
                (
                    "run_select".to_string(),
                    json!({"sql": "SELECT * FROM t WHERE a < 3 AND b > 1", "limit": 5})
                ),
                ("app_state".to_string(), json!({})),
            ]
        );
        // Other spellings of the same tags.
        for bars in ["|DSML|", "｜｜DSML｜｜", " | DSML | "] {
            let other = LEAKED.replace("｜DSML｜", bars);
            assert_eq!(split_calls(&other).unwrap().1, calls, "{bars}");
        }
    }

    #[test]
    fn a_call_that_was_cut_off_does_not_run() {
        let cut = LEAKED.find("AND b").unwrap();
        assert!(split_calls(&LEAKED[..cut]).is_none());
        // A finished one before it does.
        let second = LEAKED.rfind("</｜DSML｜invoke>").unwrap();
        assert_eq!(split_calls(&LEAKED[..second]).unwrap().1.len(), 1);
    }

    #[test]
    fn ordinary_text_and_examples_stay_as_they_are() {
        for text in [
            "a < b and c <d>",
            "<div>",
            "DSML is a markup",
            "Like this:\n```\n<｜DSML｜tool_calls><｜DSML｜invoke name=\"x\"></｜DSML｜invoke>\n```",
        ] {
            assert_eq!(visible_len(text), text.len(), "{text}");
            assert!(split_calls(text).is_none(), "{text}");
        }
    }

    #[test]
    fn markup_is_held_back_from_its_first_character() {
        let start = LEAKED.find('<').unwrap();
        for (at, _) in LEAKED.char_indices().filter(|(at, _)| *at > start) {
            assert_eq!(visible_len(&LEAKED[..at]), start, "{at}");
        }
    }
}
