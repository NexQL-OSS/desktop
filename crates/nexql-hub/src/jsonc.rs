//! Turns JSON with comments and trailing commas (VS Code `settings.json`, our
//! own settings files) into plain JSON, and edits such files in place without
//! losing their comments, layout or keys we do not know about.

use serde_json::{Map, Value};

/// Removes `//` and `/* */` comments and trailing commas outside strings.
pub fn strip_jsonc(raw: &str) -> String {
    let mut out: Vec<char> = Vec::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    let mut in_string = false;
    // Position of a comma that is trailing if the next token closes a scope.
    let mut pending_comma: Option<usize> = None;

    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(escaped) = chars.next() {
                    out.push(escaped);
                }
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '/' if chars.peek() == Some(&'/') => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut previous = ' ';
                for n in chars.by_ref() {
                    if previous == '*' && n == '/' {
                        break;
                    }
                    previous = n;
                }
                out.push(' ');
            }
            '}' | ']' => {
                if let Some(at) = pending_comma.take() {
                    out[at] = ' ';
                }
                out.push(c);
            }
            c if c.is_whitespace() => out.push(c),
            c => {
                pending_comma = (c == ',').then_some(out.len());
                in_string = c == '"';
                out.push(c);
            }
        }
    }
    out.into_iter().collect()
}

/// Rewrites only the values that changed in a JSONC document.
///
/// `new` is the desired value of the document's root object. For every key in
/// `new`:
/// - a key already in the file keeps its text when the value is equal; a
///   changed nested object is patched key by key, any other changed value is
///   replaced where it stands;
/// - a key missing from the file is appended to its object, indented like its
///   siblings, unless its value equals the one in `default` (so a missing key
///   that would load as the default stays missing).
///
/// Keys in the file that `new` does not mention, comments, blank lines,
/// trailing commas and key order are left as they are. Returns an error, and
/// nothing else, when `raw` is not a JSONC object.
pub fn patch_jsonc(
    raw: &str,
    new: &Map<String, Value>,
    default: &Map<String, Value>,
) -> Result<String, String> {
    let plain: Value = serde_json::from_str(&strip_jsonc(raw)).map_err(|e| e.to_string())?;
    if !plain.is_object() {
        return Err("the top level is not an object".into());
    }
    let mut parser = Parser {
        s: raw.as_bytes(),
        pos: 0,
    };
    parser.skip_trivia()?;
    let root = parser.value()?;
    parser.skip_trivia()?;
    if parser.pos != raw.len() {
        return Err(format!("unexpected text at byte {}", parser.pos));
    }
    let Some(root_object) = &root.object else {
        return Err("the top level is not an object".into());
    };
    let style = Style::detect(raw, root_object);
    let mut edits = Vec::new();
    patch_object(raw, &style, root_object, new, Some(default), &mut edits)?;
    if edits.is_empty() {
        return Ok(raw.to_string());
    }
    // Edits never overlap; at one offset they apply in the order planned.
    edits.sort_by_key(|e| e.start);
    let mut out = String::with_capacity(raw.len() + 64);
    let mut cursor = 0;
    for edit in &edits {
        out.push_str(&raw[cursor..edit.start]);
        out.push_str(&edit.text);
        cursor = edit.end;
    }
    out.push_str(&raw[cursor..]);
    // Never hand back something that would not load again.
    serde_json::from_str::<Value>(&strip_jsonc(&out))
        .map_err(|e| format!("internal error, edited text is not valid: {e}"))?;
    Ok(out)
}

/// `true` when two values are equal, counting `25` and `25.0` as the same.
fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same_value(x, y))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| same_value(v, w)))
        }
        _ => a == b,
    }
}

struct Edit {
    start: usize,
    end: usize,
    text: String,
}

struct Style {
    /// One level of indentation, taken from the file.
    unit: String,
    eol: &'static str,
}

impl Style {
    fn detect(raw: &str, root: &ObjectNode) -> Self {
        let eol = if raw.contains("\r\n") { "\r\n" } else { "\n" };
        let root_indent = line_indent(raw, root.open);
        let unit = root
            .members
            .iter()
            .find(|m| starts_line(raw, m.key_start))
            .map(|m| line_indent(raw, m.key_start))
            .and_then(|indent| indent.strip_prefix(root_indent).map(str::to_string))
            .filter(|unit| !unit.is_empty())
            .unwrap_or_else(|| "  ".to_string());
        Self { unit, eol }
    }

    /// Pretty-prints `value` for a spot whose line is indented by `indent`.
    fn render(&self, value: &Value, indent: &str) -> Result<String, String> {
        use serde::Serialize;
        let mut buf = Vec::new();
        let formatter = serde_json::ser::PrettyFormatter::with_indent(self.unit.as_bytes());
        let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
        value.serialize(&mut ser).map_err(|e| e.to_string())?;
        let text = String::from_utf8(buf).map_err(|e| e.to_string())?;
        Ok(text.replace('\n', &format!("{}{indent}", self.eol)))
    }
}

fn line_start(raw: &str, pos: usize) -> usize {
    raw[..pos].rfind('\n').map_or(0, |i| i + 1)
}

/// Leading spaces and tabs of the line holding `pos`.
fn line_indent(raw: &str, pos: usize) -> &str {
    let start = line_start(raw, pos);
    let line = &raw[start..];
    let len = line.len() - line.trim_start_matches([' ', '\t']).len();
    &line[..len.min(pos - start)]
}

/// `true` when only spaces or tabs come before `pos` on its line.
fn starts_line(raw: &str, pos: usize) -> bool {
    raw[line_start(raw, pos)..pos]
        .bytes()
        .all(|b| b == b' ' || b == b'\t')
}

/// Where a new line can go after `from`: the offset of the line break, when
/// the rest of the line holds nothing but blanks and comments.
fn clean_line_end(raw: &str, from: usize) -> Option<usize> {
    let s = raw.as_bytes();
    let mut i = from;
    loop {
        match s.get(i) {
            Some(b' ' | b'\t') => i += 1,
            Some(b'\r') if s.get(i + 1) == Some(&b'\n') => return Some(i),
            Some(b'\n') => return Some(i),
            Some(b'/') if s.get(i + 1) == Some(&b'/') => {
                let rest = &raw[i..];
                let nl = rest.find('\n')?;
                let end = i + nl;
                return Some(if end > i && s[end - 1] == b'\r' {
                    end - 1
                } else {
                    end
                });
            }
            Some(b'/') if s.get(i + 1) == Some(&b'*') => {
                let close = raw[i + 2..].find("*/")? + i + 2;
                if raw[i..close].contains('\n') {
                    return None;
                }
                i = close + 2;
            }
            _ => return None,
        }
    }
}

fn patch_object(
    raw: &str,
    style: &Style,
    node: &ObjectNode,
    new: &Map<String, Value>,
    default: Option<&Map<String, Value>>,
    edits: &mut Vec<Edit>,
) -> Result<(), String> {
    let mut missing: Vec<(&String, &Value)> = Vec::new();
    for (key, wanted) in new {
        // serde_json keeps the last of duplicate keys, so edit that one.
        let Some(member) = node.members.iter().rev().find(|m| &m.key == key) else {
            let is_default = default
                .and_then(|d| d.get(key))
                .is_some_and(|d| same_value(d, wanted));
            if !is_default {
                missing.push((key, wanted));
            }
            continue;
        };
        let span = &raw[member.value.start..member.value.end];
        let current: Value = serde_json::from_str(&strip_jsonc(span)).map_err(|e| e.to_string())?;
        if same_value(&current, wanted) {
            continue;
        }
        match (&member.value.object, wanted) {
            (Some(inner), Value::Object(wanted)) => {
                let inner_default = default.and_then(|d| d.get(key)).and_then(Value::as_object);
                patch_object(raw, style, inner, wanted, inner_default, edits)?;
            }
            _ => edits.push(Edit {
                start: member.value.start,
                end: member.value.end,
                text: style.render(wanted, line_indent(raw, member.key_start))?,
            }),
        }
    }
    if !missing.is_empty() {
        insert_members(raw, style, node, &missing, edits)?;
    }
    Ok(())
}

fn insert_members(
    raw: &str,
    style: &Style,
    node: &ObjectNode,
    missing: &[(&String, &Value)],
    edits: &mut Vec<Edit>,
) -> Result<(), String> {
    let key_text = |k: &String| serde_json::to_string(k).map_err(|e| e.to_string());
    let eol = style.eol;
    let Some(last) = node.members.last() else {
        // Empty object: open it up over several lines.
        let outer = line_indent(raw, node.open);
        let indent = format!("{outer}{}", style.unit);
        let mut block = Vec::new();
        for (k, v) in missing {
            block.push(format!(
                "{eol}{indent}{}: {}",
                key_text(k)?,
                style.render(v, &indent)?
            ));
        }
        edits.push(Edit {
            start: node.open + 1,
            end: node.open + 1,
            text: block.join(","),
        });
        if !raw[node.open..node.close].contains('\n') {
            edits.push(Edit {
                start: node.close,
                end: node.close,
                text: format!("{eol}{outer}"),
            });
        }
        return Ok(());
    };
    if !starts_line(raw, last.key_start) {
        // A one-line object stays on one line.
        let mut text = String::new();
        for (k, v) in missing {
            let compact = serde_json::to_string(v).map_err(|e| e.to_string())?;
            text.push_str(&format!(", {}: {compact}", key_text(k)?));
        }
        edits.push(Edit {
            start: last.value.end,
            end: last.value.end,
            text,
        });
        return Ok(());
    }
    let indent = line_indent(raw, last.key_start).to_string();
    let mut block = Vec::new();
    for (k, v) in missing {
        block.push(format!(
            "{eol}{indent}{}: {}",
            key_text(k)?,
            style.render(v, &indent)?
        ));
    }
    let block = block.join(",");
    let after = last.comma.map_or(last.value.end, |c| c + 1);
    match clean_line_end(raw, after) {
        // Keep a comment that ends the last line with the member it describes.
        Some(line_end) => {
            if last.comma.is_none() {
                edits.push(Edit {
                    start: last.value.end,
                    end: last.value.end,
                    text: ",".into(),
                });
            }
            let trailing = if last.comma.is_some() { "," } else { "" };
            edits.push(Edit {
                start: line_end,
                end: line_end,
                text: format!("{block}{trailing}"),
            });
        }
        // Something else follows on the same line (`1 }`): add right after
        // the value; an existing trailing comma then trails the new member.
        None => edits.push(Edit {
            start: last.value.end,
            end: last.value.end,
            text: format!(",{block}"),
        }),
    }
    Ok(())
}

struct ValueNode {
    start: usize,
    end: usize,
    object: Option<ObjectNode>,
}

struct ObjectNode {
    open: usize,
    close: usize,
    members: Vec<Member>,
}

struct Member {
    key: String,
    key_start: usize,
    value: ValueNode,
    comma: Option<usize>,
}

/// Records where each value sits in a JSONC text. The text has already been
/// checked by `serde_json`, so scalars are only scanned, not validated.
struct Parser<'a> {
    s: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }

    fn fail<T>(&self, what: &str) -> Result<T, String> {
        Err(format!("{what} at byte {}", self.pos))
    }

    fn skip_trivia(&mut self) -> Result<(), String> {
        loop {
            match self.peek() {
                Some(b) if b.is_ascii_whitespace() => self.pos += 1,
                Some(b'/') if self.s.get(self.pos + 1) == Some(&b'/') => {
                    while let Some(b) = self.peek() {
                        if b == b'\n' {
                            break;
                        }
                        self.pos += 1;
                    }
                }
                Some(b'/') if self.s.get(self.pos + 1) == Some(&b'*') => {
                    self.pos += 2;
                    loop {
                        match self.peek() {
                            None => return self.fail("unterminated comment"),
                            Some(b'*') if self.s.get(self.pos + 1) == Some(&b'/') => {
                                self.pos += 2;
                                break;
                            }
                            Some(_) => self.pos += 1,
                        }
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    fn string(&mut self) -> Result<(), String> {
        self.pos += 1;
        loop {
            match self.peek() {
                None => return self.fail("unterminated string"),
                Some(b'\\') => self.pos += 2,
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(());
                }
                Some(_) => self.pos += 1,
            }
        }
    }

    fn value(&mut self) -> Result<ValueNode, String> {
        let start = self.pos;
        let object = match self.peek() {
            Some(b'{') => Some(self.object()?),
            Some(b'[') => {
                self.array()?;
                None
            }
            Some(b'"') => {
                self.string()?;
                None
            }
            Some(_) => {
                while let Some(b) = self.peek() {
                    if b.is_ascii_whitespace() || matches!(b, b',' | b'}' | b']' | b'/') {
                        break;
                    }
                    self.pos += 1;
                }
                if self.pos == start {
                    return self.fail("expected a value");
                }
                None
            }
            None => return self.fail("expected a value"),
        };
        Ok(ValueNode {
            start,
            end: self.pos,
            object,
        })
    }

    fn array(&mut self) -> Result<(), String> {
        self.pos += 1;
        loop {
            self.skip_trivia()?;
            match self.peek() {
                Some(b']') => {
                    self.pos += 1;
                    return Ok(());
                }
                Some(b',') => self.pos += 1,
                _ => {
                    self.value()?;
                }
            }
        }
    }

    fn object(&mut self) -> Result<ObjectNode, String> {
        let open = self.pos;
        self.pos += 1;
        let mut members = Vec::new();
        loop {
            self.skip_trivia()?;
            match self.peek() {
                Some(b'}') => {
                    let close = self.pos;
                    self.pos += 1;
                    return Ok(ObjectNode {
                        open,
                        close,
                        members,
                    });
                }
                Some(b'"') => {}
                _ => return self.fail("expected a key"),
            }
            let key_start = self.pos;
            self.string()?;
            let key_text =
                std::str::from_utf8(&self.s[key_start..self.pos]).map_err(|e| e.to_string())?;
            let key: String = serde_json::from_str(key_text).map_err(|e| e.to_string())?;
            self.skip_trivia()?;
            if self.peek() != Some(b':') {
                return self.fail("expected ':'");
            }
            self.pos += 1;
            self.skip_trivia()?;
            let value = self.value()?;
            self.skip_trivia()?;
            let comma = (self.peek() == Some(b',')).then(|| {
                self.pos += 1;
                self.pos - 1
            });
            members.push(Member {
                key,
                key_start,
                value,
                comma,
            });
            if comma.is_none() && self.peek() != Some(b'}') {
                return self.fail("expected ',' or '}'");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(map) => map,
            _ => panic!("not an object"),
        }
    }

    fn parse(text: &str) -> Value {
        serde_json::from_str(&strip_jsonc(text)).unwrap()
    }

    const FIXTURE: &str = r#"// NexQL settings
/* Edited by hand. Keep the order! */
{
    // Colour theme, see themes/
    "theme": "dracula", // dark
    "results_memory_mb": 256,
    /* "privacy": "off", */
    "privacy": "hipaa_strict",

    // Unknown to this version, must survive.
    "future_option": { "a": [1, 2, 3,], },
    "ai": {
        "kind": "offline", // no cloud
        "monthly_budget_usd": 25,
        // trailing comment inside ai
    },
    "url": "postgres://h/db // not a comment, }",
}
// footer
"#;

    #[test]
    fn unchanged_values_leave_the_text_byte_for_byte() {
        let new = obj(parse(FIXTURE));
        let out = patch_jsonc(FIXTURE, &new, &Map::new()).unwrap();
        assert_eq!(out, FIXTURE);
        // 25 and 25.0 are the same number.
        let mut new = new;
        new["ai"]["monthly_budget_usd"] = serde_json::json!(25.0);
        assert_eq!(patch_jsonc(FIXTURE, &new, &Map::new()).unwrap(), FIXTURE);
    }

    #[test]
    fn a_changed_value_is_replaced_in_place_keeping_its_comment() {
        let new = obj(serde_json::json!({ "theme": "nord", "results_memory_mb": 512 }));
        let out = patch_jsonc(FIXTURE, &new, &Map::new()).unwrap();
        let expected = FIXTURE
            .replace(
                r#""theme": "dracula", // dark"#,
                r#""theme": "nord", // dark"#,
            )
            .replace(
                r#""results_memory_mb": 256,"#,
                r#""results_memory_mb": 512,"#,
            );
        assert_eq!(out, expected);
    }

    #[test]
    fn nested_objects_are_patched_key_by_key() {
        let new = obj(serde_json::json!({
            "ai": { "kind": "ollama", "monthly_budget_usd": 25.0, "model": "llama3" }
        }));
        let out = patch_jsonc(FIXTURE, &new, &Map::new()).unwrap();
        assert!(out.contains(r#""kind": "ollama", // no cloud"#), "{out}");
        assert!(out.contains("\"monthly_budget_usd\": 25,\n        \"model\": \"llama3\",\n        // trailing comment inside ai"), "{out}");
        assert!(out.contains("/* \"privacy\": \"off\", */"));
        assert!(out.starts_with("// NexQL settings\n/* Edited by hand."));
        assert!(out.ends_with("}\n// footer\n"));
        let value = parse(&out);
        assert_eq!(value["ai"]["model"], "llama3");
        assert_eq!(value["future_option"]["a"], serde_json::json!([1, 2, 3]));
    }

    #[test]
    fn new_keys_follow_the_files_indentation_and_trailing_comma_style() {
        // Listed in sorted order so the result does not depend on whether
        // serde_json's `preserve_order` feature is on.
        let new = obj(serde_json::json!({
            "nested": { "x": 1 },
            "onboarding_done": true,
            "pg_tools_dir": "/opt/pg/bin",
        }));
        let out = patch_jsonc(FIXTURE, &new, &Map::new()).unwrap();
        let tail = "    \"url\": \"postgres://h/db // not a comment, }\",\n    \"nested\": {\n        \"x\": 1\n    },\n    \"onboarding_done\": true,\n    \"pg_tools_dir\": \"/opt/pg/bin\",\n}\n// footer\n";
        assert!(out.ends_with(tail), "{out}");
        assert_eq!(parse(&out)["pg_tools_dir"], "/opt/pg/bin");
    }

    #[test]
    fn new_keys_without_a_trailing_comma_and_with_a_line_comment() {
        let raw = "{\n\t\"a\": 1 // one\n}\n";
        let new = obj(serde_json::json!({ "b": [true] }));
        let out = patch_jsonc(raw, &new, &Map::new()).unwrap();
        assert_eq!(out, "{\n\t\"a\": 1, // one\n\t\"b\": [\n\t\ttrue\n\t]\n}\n");
    }

    #[test]
    fn new_key_when_the_closing_brace_shares_the_last_line() {
        let raw = "{\n  \"a\": 1 /* x */ }";
        let new = obj(serde_json::json!({ "b": 2 }));
        let out = patch_jsonc(raw, &new, &Map::new()).unwrap();
        assert_eq!(out, "{\n  \"a\": 1,\n  \"b\": 2 /* x */ }");
    }

    #[test]
    fn keys_missing_from_the_file_stay_missing_when_they_are_defaults() {
        let raw = "{\n  // only the theme\n  \"theme\": \"x\"\n}\n";
        let new =
            obj(serde_json::json!({ "theme": "x", "autocomplete": true, "pg_tools_dir": null }));
        let defaults =
            obj(serde_json::json!({ "theme": "d", "autocomplete": true, "pg_tools_dir": null }));
        assert_eq!(patch_jsonc(raw, &new, &defaults).unwrap(), raw);
        // A present key that goes back to the default is rewritten, not removed.
        let new = obj(serde_json::json!({ "theme": "d" }));
        assert_eq!(
            patch_jsonc(raw, &new, &defaults).unwrap(),
            "{\n  // only the theme\n  \"theme\": \"d\"\n}\n"
        );
    }

    #[test]
    fn nested_defaults_apply_inside_objects() {
        let raw = "{\n  \"ai\": {\n    \"model\": \"m\" // pinned\n  }\n}";
        let new =
            obj(serde_json::json!({ "ai": { "model": "m", "kind": "offline", "budget": 30 } }));
        let defaults =
            obj(serde_json::json!({ "ai": { "model": "z", "kind": "offline", "budget": 25 } }));
        let out = patch_jsonc(raw, &new, &defaults).unwrap();
        assert_eq!(
            out,
            "{\n  \"ai\": {\n    \"model\": \"m\", // pinned\n    \"budget\": 30\n  }\n}"
        );
    }

    #[test]
    fn empty_and_one_line_objects() {
        let new = obj(serde_json::json!({ "a": 1, "b": { "c": 2 } }));
        assert_eq!(
            patch_jsonc("{}", &new, &Map::new()).unwrap(),
            "{\n  \"a\": 1,\n  \"b\": {\n    \"c\": 2\n  }\n}"
        );
        assert_eq!(
            patch_jsonc("{\n  // nothing yet\n}\n", &new, &Map::new()).unwrap(),
            "{\n  \"a\": 1,\n  \"b\": {\n    \"c\": 2\n  }\n  // nothing yet\n}\n"
        );
        assert_eq!(
            patch_jsonc(r#"{"z": 0, "b": {"c": 1}}"#, &new, &Map::new()).unwrap(),
            r#"{"z": 0, "b": {"c": 2}, "a": 1}"#
        );
    }

    #[test]
    fn crlf_files_stay_crlf() {
        let raw = "{\r\n  \"a\": 1, // c\r\n}\r\n";
        let new = obj(serde_json::json!({ "a": 2, "b": { "c": 3 } }));
        let out = patch_jsonc(raw, &new, &Map::new()).unwrap();
        assert_eq!(
            out,
            "{\r\n  \"a\": 2, // c\r\n  \"b\": {\r\n    \"c\": 3\r\n  },\r\n}\r\n"
        );
    }

    #[test]
    fn type_changes_and_duplicate_keys() {
        let raw = "{\n  \"a\": {\"x\": 1},\n  \"a\": null, // wins\n  \"s\": \"\\\"q\\\"\"\n}";
        let new = obj(serde_json::json!({ "a": { "y": 2 }, "s": "\"q\"" }));
        let out = patch_jsonc(raw, &new, &Map::new()).unwrap();
        assert_eq!(
            out,
            "{\n  \"a\": {\"x\": 1},\n  \"a\": {\n    \"y\": 2\n  }, // wins\n  \"s\": \"\\\"q\\\"\"\n}"
        );
    }

    #[test]
    fn invalid_or_non_object_documents_are_refused() {
        let new = obj(serde_json::json!({ "a": 1 }));
        for raw in [
            "{ not json",
            "[1, 2]",
            "\"text\"",
            "{\"a\": 1} trailing",
            "{ /* open",
        ] {
            assert!(patch_jsonc(raw, &new, &Map::new()).is_err(), "{raw}");
        }
    }

    #[test]
    fn comments_and_trailing_commas_are_removed_but_strings_are_kept() {
        let raw = r#"{
            // line comment
            "url": "postgres://h/db", /* block */
            "text": "a, } // not a comment \" ,]",
            "list": [1, 2, /* last */ ],
        }"#;
        let value: serde_json::Value = serde_json::from_str(&strip_jsonc(raw)).unwrap();
        assert_eq!(value["url"], "postgres://h/db");
        assert_eq!(value["text"], "a, } // not a comment \" ,]");
        assert_eq!(value["list"], serde_json::json!([1, 2]));
    }
}
