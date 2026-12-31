//! Recovery and streaming suppression for leaked DeepSeek DSML tool-call markup.
//!
//! When an upstream OpenAI-compatible gateway drops `tools` from a request (or
//! fails to parse a model's native markup), DeepSeek models can emit tool calls
//! as plain text using DSML tags such as:
//!
//! ```text
//! <｜DSML｜calls><｜DSML｜invoke name="run_select">
//! <｜DSML｜parameter name="sql" string="true">SELECT 1;</｜DSML｜parameter>
//! </｜DSML｜invoke></｜DSML｜calls>
//! ```
//!
//! Both the full-width bar `｜` (`\u{FF5C}`) and ASCII `|`, with optional spaces
//! around the bars, are recognized.

use serde_json::{Map, Value};

use super::types::ToolCall;

/// A parsed DSML tag header.
struct ParsedTag<'a> {
    closing: bool,
    name: &'a str,
    attrs: &'a str,
    /// Byte offset immediately after the closing `>`.
    end: usize,
}

fn is_bar(c: char) -> bool {
    c == '|' || c == '\u{FF5C}'
}

fn skip_spaces(s: &str) -> &str {
    s.trim_start_matches([' ', '\t'])
}

/// Attempts to parse a DSML tag starting at byte offset `0` of `s`.
fn parse_dsml_tag(s: &str) -> Option<ParsedTag<'_>> {
    let rest = s.strip_prefix('<')?;
    let (closing, rest) = match rest.strip_prefix('/') {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let rest = skip_spaces(rest);
    let mut chars = rest.chars();
    if !chars.next().is_some_and(is_bar) {
        return None;
    }
    let rest = skip_spaces(chars.as_str());
    let rest = rest.strip_prefix("DSML")?;
    let rest = skip_spaces(rest);
    let mut chars = rest.chars();
    if !chars.next().is_some_and(is_bar) {
        return None;
    }
    let rest = skip_spaces(chars.as_str());
    let gt = rest.find('>')?;
    let inside = rest[..gt].trim();
    let name_end = inside
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(inside.len());
    let name = &inside[..name_end];
    if name.is_empty() {
        return None;
    }
    let attrs = inside[name_end..].trim();
    let end = s.len() - rest.len() + gt + 1;
    Some(ParsedTag {
        closing,
        name,
        attrs,
        end,
    })
}

/// Finds the next DSML tag in `s` starting at or after `from` whose `name` and
/// `closing` flag match. Returns `(start_offset, ParsedTag)`.
fn find_dsml_tag<'a>(
    s: &'a str,
    from: usize,
    closing: bool,
    names: &[&str],
) -> Option<(usize, ParsedTag<'a>)> {
    let mut cursor = from;
    while let Some(rel) = s[cursor..].find('<') {
        let start = cursor + rel;
        if let Some(tag) = parse_dsml_tag(&s[start..])
            && tag.closing == closing
            && names.contains(&tag.name)
        {
            return Some((start, tag));
        }
        cursor = start + 1;
    }
    None
}

/// Reads an HTML/XML-style attribute value (`attr="val"` or `attr='val'`).
fn attr_value<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = attrs;
    while !rest.is_empty() {
        rest = rest.trim_start();
        let eq = rest.find('=')?;
        let name = rest[..eq].trim();
        let after_eq = rest[eq + 1..].trim_start();
        let mut chars = after_eq.chars();
        let quote = chars.next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let body = chars.as_str();
        let close = body.find(quote)?;
        let val = &body[..close];
        if name == key {
            return Some(val);
        }
        rest = &body[close + quote.len_utf8()..];
    }
    None
}

fn parse_invokes(container_body: &str, out: &mut Vec<ToolCall>) {
    let mut cursor = 0;
    while let Some((inv_start, open)) = find_dsml_tag(container_body, cursor, false, &["invoke"]) {
        let body_start = inv_start + open.end;
        let Some((inv_end, close)) = find_dsml_tag(container_body, body_start, true, &["invoke"])
        else {
            break;
        };
        let inv_body = &container_body[body_start..inv_end];
        if let Some(tool_name) = attr_value(open.attrs, "name").filter(|n| !n.is_empty()) {
            let mut params = Map::new();
            let mut p_cursor = 0;
            while let Some((p_start, p_open)) =
                find_dsml_tag(inv_body, p_cursor, false, &["parameter"])
            {
                let val_start = p_start + p_open.end;
                let Some((val_end, p_close)) =
                    find_dsml_tag(inv_body, val_start, true, &["parameter"])
                else {
                    break;
                };
                if let Some(param_name) = attr_value(p_open.attrs, "name").filter(|n| !n.is_empty())
                {
                    let raw = &inv_body[val_start..val_end];
                    let value = if attr_value(p_open.attrs, "string") == Some("false") {
                        serde_json::from_str::<Value>(raw.trim())
                            .unwrap_or_else(|_| Value::String(raw.to_string()))
                    } else {
                        Value::String(raw.to_string())
                    };
                    params.insert(param_name.to_string(), value);
                }
                p_cursor = val_end + p_close.end;
            }
            let idx = out.len();
            out.push(ToolCall {
                id: format!("dsml_call_{idx}"),
                name: tool_name.to_string(),
                input: Value::Object(params),
                signature: None,
            });
        }
        cursor = inv_end + close.end;
    }
}

/// Extracts leaked DeepSeek DSML tool calls from assistant message text.
///
/// Returns `Some((cleaned_text, calls))` only when at least one valid tool call
/// was parsed; otherwise returns `None` so normal prose is left untouched.
pub(crate) fn extract_dsml_tool_calls(text: &str) -> Option<(String, Vec<ToolCall>)> {
    const CONTAINERS: &[&str] = &["calls", "function_calls"];
    let mut calls = Vec::new();
    let mut cleaned = String::new();
    let mut cursor = 0;
    let mut matched_any = false;

    while let Some((start, open)) = find_dsml_tag(text, cursor, false, CONTAINERS) {
        let body_start = start + open.end;
        let Some((end, close)) = find_dsml_tag(text, body_start, true, &[open.name]) else {
            break;
        };
        let prev_len = calls.len();
        parse_invokes(&text[body_start..end], &mut calls);
        if calls.len() > prev_len {
            matched_any = true;
            cleaned.push_str(&text[cursor..start]);
        } else {
            cleaned.push_str(&text[cursor..end + close.end]);
        }
        cursor = end + close.end;
    }

    if !matched_any {
        return None;
    }
    cleaned.push_str(&text[cursor..]);
    Some((cleaned.trim().to_string(), calls))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefixState {
    /// Confirmed DSML opening marker (`<｜DSML｜` / `< | DSML |`).
    Match,
    /// Could still become a DSML opening marker with more characters.
    Prefix,
    /// Definitely not a DSML opening marker.
    NoMatch,
}

fn classify_dsml_prefix(s: &str) -> PrefixState {
    let Some(rest) = s.strip_prefix('<') else {
        return PrefixState::NoMatch;
    };
    let rest = skip_spaces(rest);
    if rest.is_empty() {
        return PrefixState::Prefix;
    }
    let mut chars = rest.chars();
    if !chars.next().is_some_and(is_bar) {
        return PrefixState::NoMatch;
    }
    let rest = skip_spaces(chars.as_str());
    if rest.is_empty() {
        return PrefixState::Prefix;
    }
    const MARKER: &str = "DSML";
    if rest.len() < MARKER.len() {
        return if MARKER.starts_with(rest) {
            PrefixState::Prefix
        } else {
            PrefixState::NoMatch
        };
    }
    let Some(rest) = rest.strip_prefix(MARKER) else {
        return PrefixState::NoMatch;
    };
    let rest = skip_spaces(rest);
    if rest.is_empty() {
        return PrefixState::Prefix;
    }
    let mut chars = rest.chars();
    if chars.next().is_some_and(is_bar) {
        PrefixState::Match
    } else {
        PrefixState::NoMatch
    }
}

/// Suppresses streamed text once a DeepSeek DSML tool-call marker begins, so
/// raw markup never flashes in the chat UI before `into_turn` parses it.
#[derive(Default)]
pub(crate) struct DsmlStreamFilter {
    in_dsml: bool,
    pending: String,
}

impl DsmlStreamFilter {
    /// Feeds a streamed text delta and returns only the safe visible prefix.
    pub(crate) fn push(&mut self, chunk: &str) -> String {
        if self.in_dsml {
            return String::new();
        }
        let mut buf = std::mem::take(&mut self.pending);
        buf.push_str(chunk);

        let mut out = String::new();
        let mut cursor = 0;
        while let Some(rel) = buf[cursor..].find('<') {
            let start = cursor + rel;
            out.push_str(&buf[cursor..start]);
            match classify_dsml_prefix(&buf[start..]) {
                PrefixState::Match => {
                    self.in_dsml = true;
                    return out;
                }
                PrefixState::Prefix => {
                    self.pending.push_str(&buf[start..]);
                    return out;
                }
                PrefixState::NoMatch => {
                    out.push('<');
                    cursor = start + 1;
                }
            }
        }
        out.push_str(&buf[cursor..]);
        out
    }

    /// Flushes any buffered non-DSML tail at the end of a stream.
    #[cfg(test)]
    pub(crate) fn flush(&mut self) -> String {
        if self.in_dsml {
            self.pending.clear();
            String::new()
        } else {
            std::mem::take(&mut self.pending)
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_screenshot_payload_with_spaced_bars() {
        let raw = r#"< | DSML | calls> < | DSML | invoke name="run_select"> < | DSML | parameter name="sql" string="true">SELECT * FROM "catalog"."products" LIMIT 100;</ | DSML | parameter> < | DSML | parameter name="connection_id" string="true">Ecom</ | DSML | parameter> < | DSML | parameter name="database" string="true">ecommerce_core</ | DSML | parameter> </ | DSML | invoke> < | DSML | invoke name="app_state">

</ | DSML | invoke> </ | DSML | calls>"#;
        let (cleaned, calls) = extract_dsml_tool_calls(raw).expect("should parse DSML calls");
        assert_eq!(cleaned, "");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id, "dsml_call_0");
        assert_eq!(calls[0].name, "run_select");
        assert_eq!(
            calls[0].input,
            json!({
                "sql": "SELECT * FROM \"catalog\".\"products\" LIMIT 100;",
                "connection_id": "Ecom",
                "database": "ecommerce_core",
            })
        );
        assert_eq!(calls[1].id, "dsml_call_1");
        assert_eq!(calls[1].name, "app_state");
        assert_eq!(calls[1].input, json!({}));
    }

    #[test]
    fn parses_full_width_function_calls_and_ascii_variants() {
        let full_width = concat!(
            "Let me check.\n",
            "<｜DSML｜function_calls>",
            "<｜DSML｜invoke name=\"describe_object\">",
            "<｜DSML｜parameter name=\"table\" string=\"true\">orders</｜DSML｜parameter>",
            "</｜DSML｜invoke>",
            "</｜DSML｜function_calls>"
        );
        let (cleaned, calls) = extract_dsml_tool_calls(full_width).unwrap();
        assert_eq!(cleaned, "Let me check.");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "describe_object");
        assert_eq!(calls[0].input["table"], "orders");

        let ascii = "<|DSML|calls><|DSML|invoke name='app_state'></|DSML|invoke></|DSML|calls>";
        let (cleaned, calls) = extract_dsml_tool_calls(ascii).unwrap();
        assert_eq!(cleaned, "");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "app_state");
    }

    #[test]
    fn parses_typed_json_parameters_when_string_false() {
        let raw = r#"<｜DSML｜calls><｜DSML｜invoke name="inspect"><｜DSML｜parameter name="limit" string="false">25</｜DSML｜parameter><｜DSML｜parameter name="full" string="false">true</｜DSML｜parameter><｜DSML｜parameter name="cols" string="false">["a","b"]</｜DSML｜parameter><｜DSML｜parameter name="opts" string="false">{"fast":1}</｜DSML｜parameter><｜DSML｜parameter name="bad" string="false">not json</｜DSML｜parameter><｜DSML｜parameter name="text" string="true">42</｜DSML｜parameter></｜DSML｜invoke></｜DSML｜calls>"#;
        let (_, calls) = extract_dsml_tool_calls(raw).unwrap();
        assert_eq!(
            calls[0].input,
            json!({
                "limit": 25,
                "full": true,
                "cols": ["a", "b"],
                "opts": {"fast": 1},
                "bad": "not json",
                "text": "42",
            })
        );
    }

    #[test]
    fn ignores_normal_prose_and_empty_dsml_blocks() {
        assert!(extract_dsml_tool_calls("SELECT * FROM t WHERE x < 10;").is_none());
        assert!(extract_dsml_tool_calls("Mentioning DSML without tags.").is_none());
        assert!(extract_dsml_tool_calls("<｜DSML｜calls></｜DSML｜calls>").is_none());
    }

    #[test]
    fn stream_filter_suppresses_split_dsml_and_passes_sql_comparisons() {
        let mut f = DsmlStreamFilter::default();
        assert_eq!(
            f.push("SELECT * FROM t WHERE x < 10 "),
            "SELECT * FROM t WHERE x < 10 "
        );
        assert_eq!(f.push("AND y <"), "AND y ");
        assert_eq!(f.push(" 20; "), "< 20; ");
        assert_eq!(f.push("<"), "");
        assert_eq!(f.push("｜"), "");
        assert_eq!(f.push("DS"), "");
        assert_eq!(f.push("ML"), "");
        assert_eq!(f.push("｜calls><｜DSML｜invoke name=\"app_state\">"), "");
        assert_eq!(f.push("</｜DSML｜invoke></｜DSML｜calls>"), "");
        assert_eq!(f.flush(), "");
    }
}
