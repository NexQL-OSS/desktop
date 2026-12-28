//! Suggested follow-up actions parsed from a fenced `nexql-actions` JSON block
//! at the end of a model reply.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_ACTIONS: usize = 3;
const MAX_LABEL_CHARS: usize = 60;
const FENCE_TAG: &str = "```nexql-actions";

/// A clickable follow-up question shown below an assistant answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestedAction {
    pub label: String,
    pub prompt: String,
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn parse_action_item(raw: &Value) -> Option<SuggestedAction> {
    let obj = raw.as_object()?;
    let kind = obj.get("kind").and_then(Value::as_str).unwrap_or("ask");
    if kind != "ask" {
        return None;
    }
    let label = obj
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let prompt = obj
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(SuggestedAction {
        label: truncate_chars(label, MAX_LABEL_CHARS),
        prompt: prompt.to_string(),
    })
}

fn parse_actions_payload(body: &str) -> Vec<SuggestedAction> {
    let Ok(parsed) = serde_json::from_str::<Value>(body.trim()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |out: &mut Vec<SuggestedAction>, item: SuggestedAction| {
        let key = item.label.to_lowercase();
        if seen.insert(key) && out.len() < MAX_ACTIONS {
            out.push(item);
        }
    };

    if let Some(arr) = parsed.as_array() {
        for raw in arr {
            if let Some(action) = parse_action_item(raw) {
                push(&mut out, action);
            }
        }
        return out;
    }

    if let Some(arr) = parsed.get("actions").and_then(Value::as_array) {
        for raw in arr {
            if let Some(action) = parse_action_item(raw) {
                push(&mut out, action);
            }
        }
    }

    if out.is_empty()
        && let Some(arr) = parsed.get("next_steps").and_then(Value::as_array)
    {
        for step in arr {
            if let Some(s) = step.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                push(
                    &mut out,
                    SuggestedAction {
                        label: truncate_chars(s, MAX_LABEL_CHARS),
                        prompt: s.to_string(),
                    },
                );
            }
        }
    }

    out
}

fn collapse_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut newlines = 0usize;
    for ch in text.chars() {
        if ch == '\n' {
            newlines += 1;
            if newlines <= 2 {
                out.push(ch);
            }
        } else {
            newlines = 0;
            out.push(ch);
        }
    }
    out.trim_end().to_string()
}

/// Finds the byte index of the next case-insensitive occurrence of `needle`.
fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    h.windows(n.len())
        .position(|w| w.eq_ignore_ascii_case(n))
        .filter(|&i| haystack.is_char_boundary(i))
}

/// Extracts and strips fenced ```` ```nexql-actions ... ``` ```` blocks from an
/// answer. If none are present, also checks for a trailing fenced ```` ```json ````
/// block containing an `actions` or `next_steps` key.
pub fn extract_actions(text: &str) -> (String, Vec<SuggestedAction>) {
    if text.is_empty() {
        return (String::new(), Vec::new());
    }

    // Remove all ```nexql-actions ... ``` blocks (last block wins for actions).
    let mut cleaned = String::with_capacity(text.len());
    let mut rest = text;
    let mut last_body: Option<String> = None;

    while let Some(start) = find_ascii_ci(rest, FENCE_TAG) {
        cleaned.push_str(&rest[..start]);
        let after_tag = &rest[start + FENCE_TAG.len()..];
        let body_start = after_tag.find('\n').map_or(after_tag.len(), |i| i + 1);
        let body_and_rest = &after_tag[body_start..];
        if let Some(close) = body_and_rest.find("\n```") {
            last_body = Some(body_and_rest[..close].to_string());
            rest = &body_and_rest[close + 4..];
            // Swallow trailing characters on the closing fence line.
            if let Some(nl) = rest.find('\n') {
                rest = &rest[nl + 1..];
            } else {
                rest = "";
            }
        } else {
            // Unclosed block (truncated stream).
            last_body = Some(body_and_rest.to_string());
            rest = "";
        }
    }
    cleaned.push_str(rest);

    if let Some(body) = last_body {
        return (collapse_blank_lines(&cleaned), parse_actions_payload(&body));
    }

    // Fallback: trailing fenced ```json block with an `actions` or `next_steps` key.
    let trimmed = text.trim_end();
    if let Some(before_close) = trimmed.strip_suffix("```")
        && let Some(fence_start) = before_close.rfind("\n```")
    {
        let header_and_body = &before_close[fence_start + 1..];
        if let Some(nl) = header_and_body.find('\n') {
            let lang = header_and_body[3..nl].trim().to_ascii_lowercase();
            let body = &header_and_body[nl + 1..];
            if (lang.is_empty() || lang == "json")
                && let Ok(parsed) = serde_json::from_str::<Value>(body.trim())
                && (parsed.get("actions").is_some() || parsed.get("next_steps").is_some())
            {
                let actions = parse_actions_payload(body);
                return (collapse_blank_lines(&trimmed[..fence_start]), actions);
            }
        }
    }

    (text.to_string(), Vec::new())
}

/// Hides a ```` ```nexql-actions ```` block while an answer is still streaming.
pub fn strip_actions_for_display(text: &str) -> &str {
    match find_ascii_ci(text, FENCE_TAG) {
        Some(idx) => text[..idx].trim_end(),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_fenced_nexql_actions_and_cleans_text() {
        let raw = "Orders spiked at 14:00.\n\n```nexql-actions\n{\"actions\":[\n  {\"kind\":\"ask\",\"label\":\"Break down by region\",\"prompt\":\"Break down orders at 14:00 by region\"},\n  {\"kind\":\"chart\",\"label\":\"Chart\",\"sql\":\"SELECT 1\"},\n  {\"kind\":\"ask\",\"label\":\"Check refunds\",\"prompt\":\"Compare refunds at 14:00\"}\n]}\n```\n";
        let (clean, actions) = extract_actions(raw);
        assert_eq!(clean, "Orders spiked at 14:00.");
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].label, "Break down by region");
        assert_eq!(actions[1].label, "Check refunds");
    }

    #[test]
    fn malformed_block_is_stripped_without_actions() {
        let raw = "Answer body.\n\n```nexql-actions\n{not valid json\n```";
        let (clean, actions) = extract_actions(raw);
        assert_eq!(clean, "Answer body.");
        assert!(actions.is_empty());
    }

    #[test]
    fn caps_at_three_actions_and_deduplicates() {
        let raw = "Done.\n```nexql-actions\n{\"actions\":[\n  {\"kind\":\"ask\",\"label\":\"One\",\"prompt\":\"p1\"},\n  {\"kind\":\"ask\",\"label\":\"one\",\"prompt\":\"dup\"},\n  {\"kind\":\"ask\",\"label\":\"Two\",\"prompt\":\"p2\"},\n  {\"kind\":\"ask\",\"label\":\"Three\",\"prompt\":\"p3\"},\n  {\"kind\":\"ask\",\"label\":\"Four\",\"prompt\":\"p4\"}\n]}\n```";
        let (_, actions) = extract_actions(raw);
        assert_eq!(actions.len(), 3);
        assert_eq!(actions[2].label, "Three");
    }

    #[test]
    fn strips_partial_block_while_streaming() {
        let partial = "Here is the summary.\n\n```nexql-actions\n{\"actions\":[";
        assert_eq!(strip_actions_for_display(partial), "Here is the summary.");
        let plain = "No actions here.";
        assert_eq!(strip_actions_for_display(plain), plain);
    }

    #[test]
    fn supports_trailing_json_next_steps_fallback() {
        let raw = "Summary.\n```json\n{\"next_steps\":[\"Check indexes on orders\",\"Inspect locks\"]}\n```";
        let (clean, actions) = extract_actions(raw);
        assert_eq!(clean, "Summary.");
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].label, "Check indexes on orders");
    }
}
