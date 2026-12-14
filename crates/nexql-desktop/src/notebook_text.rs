//! The plain-SQL view of a notebook: one text where each cell starts at a
//! marker line.
//!
//! ```text
//! -- %% md
//! -- # Orders
//! -- Paid orders by customer.
//! -- %%
//! SELECT ...
//! ```
//!
//! `-- %%` starts a SQL cell and `-- %% md` a note, whose lines are written
//! as `-- ` comments. Reading the text back gives the same cell values, so
//! switching between the two views loses nothing. A SQL line that itself
//! starts with `-- %%` would start a new cell.

/// One cell as the text holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextCell {
    pub markdown: bool,
    pub value: String,
}

const SQL_MARK: &str = "-- %%";
const MD_MARK: &str = "-- %% md";

/// The text for `cells`, in order.
pub fn join<'a>(cells: impl IntoIterator<Item = (bool, &'a str)>) -> String {
    let mut out = String::new();
    for (markdown, value) in cells {
        out.push_str(if markdown { MD_MARK } else { SQL_MARK });
        out.push('\n');
        if markdown {
            let lines: Vec<&str> = value.split('\n').collect();
            for (n, line) in lines.iter().enumerate() {
                out.push_str(if line.is_empty() { "--" } else { "-- " });
                out.push_str(line);
                if n + 1 < lines.len() {
                    out.push('\n');
                }
            }
        } else {
            out.push_str(value);
        }
        out.push('\n');
    }
    out
}

fn marker(line: &str) -> Option<bool> {
    let line = line.trim_end();
    if line == MD_MARK {
        Some(true)
    } else if line == SQL_MARK {
        Some(false)
    } else {
        None
    }
}

/// The cells in `text`. Text before the first marker becomes a SQL cell
/// unless it is blank.
pub fn split(text: &str) -> Vec<TextCell> {
    let mut cells = Vec::new();
    let mut current: Option<(bool, Vec<&str>)> = None;
    let mut lead: Vec<&str> = Vec::new();
    let mut lines: Vec<&str> = text.split('\n').collect();
    // `join` ends every cell with a newline; the last one is not a line.
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let finish = |cells: &mut Vec<TextCell>, markdown: bool, body: Vec<&str>| {
        let value = if markdown {
            body.iter()
                .map(|l| {
                    l.strip_prefix("-- ")
                        .or_else(|| l.strip_prefix("--"))
                        .unwrap_or(l)
                })
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            body.join("\n")
        };
        cells.push(TextCell { markdown, value });
    };
    for line in lines {
        if let Some(markdown) = marker(line) {
            match current.take() {
                Some((md, body)) => finish(&mut cells, md, body),
                None if lead.iter().any(|l| !l.trim().is_empty()) => {
                    finish(&mut cells, false, std::mem::take(&mut lead));
                }
                None => {}
            }
            current = Some((markdown, Vec::new()));
        } else if let Some((_, body)) = current.as_mut() {
            body.push(line);
        } else {
            lead.push(line);
        }
    }
    match current {
        Some((md, body)) => finish(&mut cells, md, body),
        None if lead.iter().any(|l| !l.trim().is_empty()) => finish(&mut cells, false, lead),
        None => {}
    }
    cells
}

/// Which cell of `split(text)` holds the byte `offset`, e.g. the cursor.
pub fn cell_at(text: &str, offset: usize) -> Option<usize> {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &text[..offset];
    let mut cell: Option<usize> = None;
    let mut lead_text = false;
    let mut seen = 0usize;
    for line in before.split('\n') {
        if marker(line).is_some() {
            if seen == 0 && lead_text {
                seen = 1;
            }
            cell = Some(seen);
            seen += 1;
        } else if seen == 0 && !line.trim().is_empty() {
            lead_text = true;
        }
    }
    let total = split(text).len();
    match cell {
        Some(c) => Some(c.min(total.saturating_sub(1))),
        None if total > 0 => Some(0),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(list: &[(bool, &str)]) -> Vec<TextCell> {
        list.iter()
            .map(|(markdown, value)| TextCell {
                markdown: *markdown,
                value: value.to_string(),
            })
            .collect()
    }

    #[test]
    fn values_survive_the_text_view() {
        let list = [
            (true, "# Orders\n\nPaid orders by customer."),
            (false, "SELECT 1;"),
            (false, "SELECT 2;\n"),
            (false, ""),
            (true, ""),
            (false, "-- a comment\nSELECT 3\n\n\nFROM t;"),
        ];
        let text = join(list.iter().copied());
        assert_eq!(split(&text), cells(&list));
        // And the text is stable once more.
        let again = join(split(&text).iter().map(|c| (c.markdown, c.value.as_str())));
        assert_eq!(again, text);
    }

    #[test]
    fn the_text_reads_like_sql() {
        let text = join([(true, "# Title\nNote"), (false, "SELECT 1;")]);
        assert_eq!(text, "-- %% md\n-- # Title\n-- Note\n-- %%\nSELECT 1;\n");
    }

    #[test]
    fn typed_text_without_markers_is_one_cell() {
        assert_eq!(
            split("SELECT 1;\nSELECT 2;"),
            cells(&[(false, "SELECT 1;\nSELECT 2;")])
        );
        assert_eq!(split("\n\n"), Vec::new());
        assert_eq!(
            split("SELECT 0;\n-- %%\nSELECT 1;"),
            cells(&[(false, "SELECT 0;"), (false, "SELECT 1;")])
        );
        // Markers may carry trailing spaces.
        assert_eq!(split("-- %% md  \n--\n-- x"), cells(&[(true, "\nx")]));
    }

    #[test]
    fn the_cursor_names_its_cell() {
        let text = join([(true, "Note"), (false, "SELECT 1;"), (false, "SELECT 2;")]);
        let at = |needle: &str| cell_at(&text, text.find(needle).unwrap());
        assert_eq!(at("Note"), Some(0));
        assert_eq!(at("SELECT 1"), Some(1));
        assert_eq!(at("SELECT 2"), Some(2));
        assert_eq!(cell_at(&text, text.len()), Some(2));
        assert_eq!(cell_at("SELECT 0;\n-- %%\nSELECT 1;", 3), Some(0));
        assert_eq!(cell_at("SELECT 0;\n-- %%\nSELECT 1;", 20), Some(1));
        assert_eq!(cell_at("", 0), None);
    }
}
