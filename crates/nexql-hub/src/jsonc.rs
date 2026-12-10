//! Turns JSON with comments and trailing commas (VS Code `settings.json`, our
//! own settings files) into plain JSON.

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

#[cfg(test)]
mod tests {
    use super::*;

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
