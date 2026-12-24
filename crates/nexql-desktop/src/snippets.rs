//! Snippets: a short word that completes to a piece of SQL. They come from
//! saved queries that were given a word, and from `*.code-snippets` files in
//! the format VS Code uses, in `~/.config/nexql/snippets`.

use std::ops::Range;
use std::path::Path;

use nexql_hub::strip_jsonc;
use nexql_state::SavedQuery;

/// The tag of a saved query that holds its word. Versions before 0.3 leave
/// tags they do not know alone.
const WORD_TAG: &str = "snippet:";
const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    pub word: String,
    pub title: String,
    pub body: String,
}

/// The text a snippet inserts and the places the cursor visits in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Expanded {
    pub text: String,
    /// `$1`, `$2`, ... in order, then `$0`.
    pub stops: Vec<Range<usize>>,
}

/// The word of a saved query, if it has one.
pub fn word_of(query: &SavedQuery) -> Option<String> {
    let tags: Vec<String> = serde_json::from_str(&query.tags_json).ok()?;
    tags.iter()
        .find_map(|tag| tag.strip_prefix(WORD_TAG))
        .map(str::to_string)
        .filter(|word| !word.is_empty())
}

/// `tags_json` with `word`, or without one when it is empty.
pub fn with_word(tags_json: &str, word: &str) -> String {
    let mut tags: Vec<String> = serde_json::from_str(tags_json).unwrap_or_default();
    tags.retain(|tag| !tag.starts_with(WORD_TAG));
    if !word.is_empty() {
        tags.push(format!("{WORD_TAG}{word}"));
    }
    serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into())
}

/// Completion works on words, so a snippet's word has to be one.
pub fn check_word(word: &str) -> Result<(), String> {
    if word.chars().all(|c| c.is_alphanumeric() || c == '_') {
        Ok(())
    } else {
        Err("Use letters, digits and _ only.".into())
    }
}

pub fn from_saved(queries: &[SavedQuery]) -> Vec<Snippet> {
    queries
        .iter()
        .filter_map(|query| {
            Some(Snippet {
                word: word_of(query)?,
                title: query.title.clone(),
                body: query.sql_text.trim_end().to_string(),
            })
        })
        .collect()
}

/// Reads every `*.code-snippets` file in `dir`, and says what it could not use.
pub fn load(dir: &Path) -> (Vec<Snippet>, Vec<String>) {
    let mut found = Vec::new();
    let mut problems = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (found, problems);
    };
    let mut paths: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "code-snippets"))
        .collect();
    paths.sort();
    for path in paths {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let too_big = std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_FILE_BYTES);
        let parsed = if too_big {
            Err("the file is larger than 1 MiB".to_string())
        } else {
            std::fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|raw| parse(&raw))
        };
        match parsed {
            Ok(snippets) => found.extend(snippets),
            Err(why) => problems.push(format!("snippets/{name}: {why}")),
        }
    }
    (found, problems)
}

fn parse(raw: &str) -> Result<Vec<Snippet>, String> {
    let file: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&strip_jsonc(raw)).map_err(|e| format!("not valid: {e}"))?;
    // A text, or a list of them.
    let texts = |value: Option<&serde_json::Value>| -> Vec<String> {
        match value {
            Some(serde_json::Value::String(text)) => vec![text.clone()],
            Some(serde_json::Value::Array(all)) => all
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        }
    };
    let mut out = Vec::new();
    for (title, entry) in &file {
        let scope = entry.get("scope").and_then(|s| s.as_str()).unwrap_or("");
        let for_sql = scope.trim().is_empty()
            || scope
                .split(',')
                .any(|language| matches!(language.trim(), "sql" | "pgsql" | "postgres"));
        let body = texts(entry.get("body")).join("\n");
        if !for_sql || body.is_empty() {
            continue;
        }
        for word in texts(entry.get("prefix")) {
            if !word.is_empty() {
                out.push(Snippet {
                    word,
                    title: title.clone(),
                    body: body.clone(),
                });
            }
        }
    }
    Ok(out)
}

/// Turns `$1`, `${1}`, `${1:text}` and `${1|a,b|}` into places to stop at.
/// Every other `$` is SQL (`$$`, `$body$`) and stays; `\$` is a plain `$`.
pub fn expand(body: &str) -> Expanded {
    let mut text = String::with_capacity(body.len());
    let mut stops: Vec<(u32, Range<usize>)> = Vec::new();
    expand_into(body, &mut text, &mut stops, 0);
    // The same number twice is one stop here: there is a single cursor.
    stops.sort_by_key(|(n, range)| (if *n == 0 { u32::MAX } else { *n }, range.start));
    stops.dedup_by_key(|(n, _)| *n);
    Expanded {
        text,
        stops: stops.into_iter().map(|(_, range)| range).collect(),
    }
}

fn expand_into(body: &str, text: &mut String, stops: &mut Vec<(u32, Range<usize>)>, depth: u8) {
    let mut rest = body;
    while let Some(at) = rest.find(['$', '\\']) {
        text.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix('\\') {
            match after.chars().next() {
                Some(c @ ('$' | '}' | '\\')) => {
                    text.push(c);
                    rest = &after[1..];
                }
                _ => {
                    text.push('\\');
                    rest = after;
                }
            }
            continue;
        }
        let after = &rest[1..];
        if let Some((number, length)) = number_at(after) {
            let here = text.len();
            stops.push((number, here..here));
            rest = &after[length..];
            continue;
        }
        if let Some((number, inner, length)) = braces_at(after) {
            let start = text.len();
            if let Some(choices) = inner.strip_prefix('|') {
                let first = choices.split([',', '|']).next().unwrap_or_default();
                text.push_str(first);
            } else if let Some(default) = inner.strip_prefix(':') {
                if depth < 8 {
                    expand_into(default, text, stops, depth + 1);
                } else {
                    text.push_str(default);
                }
            }
            stops.push((number, start..text.len()));
            rest = &after[length..];
            continue;
        }
        text.push('$');
        rest = after;
    }
    text.push_str(rest);
}

/// The number at the start of `text` and its length.
fn number_at(text: &str) -> Option<(u32, usize)> {
    let length = text.bytes().take_while(u8::is_ascii_digit).count();
    Some((text[..length].parse().ok()?, length))
}

/// `{1...}` at the start of `text`: the number, what follows it, the length.
fn braces_at(text: &str) -> Option<(u32, &str, usize)> {
    let inner = text.strip_prefix('{')?;
    let (number, digits) = number_at(inner)?;
    let body = &inner[digits..];
    if !body.starts_with([':', '|', '}']) {
        return None;
    }
    let mut depth = 1;
    let mut escaped = false;
    for (i, c) in body.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((number, &body[..i], 1 + digits + i + 1));
                }
            }
            _ => {}
        }
    }
    None
}

/// True inside a string, a quoted name or a comment, where a snippet's word is
/// only text. Counts what is open, so it also works in unfinished SQL.
pub fn in_text(sql: &str, offset: usize) -> bool {
    let bytes = sql.as_bytes();
    let end = offset.min(bytes.len());
    let mut i = 0;
    while i < end {
        let rest = &bytes[i..];
        // Where the text that starts here ends, `None` when it is still open.
        let close = |from: usize, mark: &[u8]| {
            bytes[from..]
                .windows(mark.len())
                .position(|w| w == mark)
                .map(|n| from + n + mark.len())
        };
        let ended = if rest.starts_with(b"--") {
            // The end of the line is still in the comment.
            close(i + 2, b"\n")
        } else if rest.starts_with(b"/*") {
            let mut depth = 1;
            let mut j = i + 2;
            while j < bytes.len() && depth > 0 {
                if bytes[j..].starts_with(b"/*") {
                    depth += 1;
                    j += 2;
                } else if bytes[j..].starts_with(b"*/") {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            (depth == 0).then_some(j)
        } else if rest[0] == b'\'' || rest[0] == b'"' {
            let quote = rest[0];
            let before = |n: usize| i.checked_sub(n).map(|at| bytes[at]);
            let escapes = quote == b'\''
                && matches!(before(1), Some(b'e' | b'E'))
                && !before(2).is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_');
            let mut j = i + 1;
            let mut found = None;
            while j < bytes.len() {
                if escapes && bytes[j] == b'\\' {
                    j += 2;
                } else if bytes[j] == quote {
                    if bytes.get(j + 1) == Some(&quote) {
                        j += 2;
                    } else {
                        found = Some(j + 1);
                        break;
                    }
                } else {
                    j += 1;
                }
            }
            found
        } else if rest[0] == b'$' {
            match dollar_tag(rest) {
                // The body of a function is SQL, so words count in it.
                Some(length) => {
                    i += length;
                    continue;
                }
                None => {
                    i += 1;
                    continue;
                }
            }
        } else {
            i += 1;
            continue;
        };
        match ended {
            Some(after) if after <= end => i = after,
            _ => return true,
        }
    }
    false
}

/// The length of `$$` or `$tag$` at the start of `bytes`.
fn dollar_tag(bytes: &[u8]) -> Option<usize> {
    let name = bytes[1..]
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
        .count();
    let digit = bytes.get(1).is_some_and(u8::is_ascii_digit);
    (!digit && bytes.get(1 + name) == Some(&b'$')).then_some(name + 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(stop: Range<usize>) -> Vec<Range<usize>> {
        std::iter::once(stop).collect()
    }

    fn expanded(body: &str) -> (String, Vec<Range<usize>>) {
        let out = expand(body);
        (out.text, out.stops)
    }

    #[test]
    fn stops_are_visited_in_order_and_sql_dollars_stay() {
        assert_eq!(
            expanded("SELECT ${2:*} FROM $1 LIMIT ${3:10};$0"),
            (
                "SELECT * FROM  LIMIT 10;".into(),
                vec![14..14, 7..8, 21..23, 24..24]
            )
        );
        assert_eq!(expanded("a ${1|x,y|} b"), ("a x b".into(), one(2..3)));
        assert_eq!(expanded("${1:a ${2:b}}"), ("a b".into(), vec![0..3, 2..3]));
        assert_eq!(expanded("$1 = $1"), (" = ".into(), one(0..0)));
        for sql in [
            "DO $$ BEGIN END $$",
            "$body$ x $body$",
            "a $ b",
            "${name}",
            "${1x}",
            "${1:open",
            "é \\d",
        ] {
            assert_eq!(expanded(sql), (sql.into(), vec![]), "{sql}");
        }
        assert_eq!(expanded("\\$1 \\\\ \\}"), ("$1 \\ }".into(), vec![]));
    }

    #[test]
    fn strings_names_and_comments_are_text() {
        let inside = |sql: &str| {
            let at = sql.find('|').unwrap();
            in_text(&sql.replace('|', ""), at)
        };
        for sql in [
            "SELECT 'sel|",
            "SELECT 'sel|' FROM t",
            "SELECT 'it''s |'",
            "SELECT E'a\\' |'",
            "SELECT \"col|\"",
            "-- note |",
            "-- note |\nSELECT 1",
            "/* a /* b */ |",
        ] {
            assert!(inside(sql), "{sql}");
        }
        for sql in [
            "sel|",
            "SELECT 'x' |",
            "SELECT 'it''s' |",
            "SELECT 'a\\' |",
            "SELECT E'a\\'' |",
            "-- note\nsel|",
            "/* a /* b */ */ |",
            "DO $$ BEGIN sel| END $$",
            "SELECT \"col\" |",
        ] {
            assert!(!inside(sql), "{sql}");
        }
        assert!(in_text("SELECT 'é", 10));
    }

    #[test]
    fn files_in_the_vs_code_format_are_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mine.code-snippets"),
            r#"{
                // Comments and trailing commas are fine.
                "Select all": {
                    "prefix": ["sela", "all"],
                    "body": ["SELECT *", "FROM $1;"],
                    "description": "x",
                },
                "For SQL": { "prefix": "one", "scope": "python, sql", "body": "SELECT 1" },
                "Not for SQL": { "prefix": "py", "scope": "python", "body": "pass" },
                "Empty": { "prefix": "e" },
            }"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("broken.code-snippets"), "{ nope").unwrap();
        std::fs::write(dir.path().join("other.json"), "{}").unwrap();
        let (snippets, problems) = load(dir.path());
        let mut words: Vec<_> = snippets.iter().map(|s| s.word.as_str()).collect();
        words.sort_unstable();
        assert_eq!(words, ["all", "one", "sela"]);
        assert!(snippets.iter().any(|s| s.body == "SELECT *\nFROM $1;"));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("snippets/broken.code-snippets"));
        assert_eq!(load(&dir.path().join("none")), (vec![], vec![]));
    }

    #[test]
    fn a_saved_query_keeps_its_word_among_its_tags() {
        let mut query = SavedQuery {
            id: "1".into(),
            title: "Top orders".into(),
            profile_id: None,
            database_name: None,
            sql_text: "SELECT 1\n".into(),
            tags_json: r#"["mine"]"#.into(),
            updated_at: 0,
        };
        assert_eq!(word_of(&query), None);
        assert!(from_saved(std::slice::from_ref(&query)).is_empty());
        query.tags_json = with_word(&query.tags_json, "top");
        query.tags_json = with_word(&query.tags_json, "top2");
        assert_eq!(query.tags_json, r#"["mine","snippet:top2"]"#);
        assert_eq!(word_of(&query).as_deref(), Some("top2"));
        let snippets = from_saved(std::slice::from_ref(&query));
        assert_eq!(snippets[0].body, "SELECT 1");
        assert_eq!(with_word(&query.tags_json, ""), r#"["mine"]"#);
        assert_eq!(with_word("junk", "a"), r#"["snippet:a"]"#);
        assert!(check_word("top_10").is_ok());
        assert!(check_word("top 10").is_err());
    }
}
