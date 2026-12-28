//! Pure text/selection operations implementing VS Code-style editor behaviors:
//! - Up/Down edge jump on first/last line
//! - Surround selection with quotes or brackets
//! - Smart Home (toggle between first non-whitespace and column 0)
//! - Move lines up/down (Alt+Up/Down)
//! - Duplicate lines up/down (Shift+Alt+Up/Down)
//! - Toggle block comment (Shift+Alt+A)
//! - Select next / all occurrences (Ctrl+D / Ctrl+Shift+L)
//! - Delete lines

use std::ops::Range;

/// On the first line, plain Up jumps to offset `0` if the caret is not already
/// there (or if there is an active selection to collapse).
pub fn first_line_up_target(text: &str, cursor: usize, has_selection: bool) -> Option<usize> {
    let cursor = cursor.min(text.len());
    let before = text.get(..cursor)?;
    if !before.contains('\n') && (cursor > 0 || has_selection) {
        Some(0)
    } else {
        None
    }
}

/// On the last line, plain Down jumps to `text.len()` if the caret is not
/// already there (or if there is an active selection to collapse).
pub fn last_line_down_target(text: &str, cursor: usize, has_selection: bool) -> Option<usize> {
    let cursor = cursor.min(text.len());
    let after = text.get(cursor..)?;
    if !after.contains('\n') && (cursor < text.len() || has_selection) {
        Some(text.len())
    } else {
        None
    }
}

/// Opening/closing delimiter pair when wrapping a non-empty selection.
pub fn surround_pair(ch: &str) -> Option<(&'static str, &'static str)> {
    match ch {
        "\"" => Some(("\"", "\"")),
        "'" => Some(("'", "'")),
        "`" => Some(("`", "`")),
        "(" => Some(("(", ")")),
        "[" => Some(("[", "]")),
        "{" => Some(("{", "}")),
        _ => None,
    }
}

/// A selection range (UTF-8 byte offsets) paired with its `reversed` flag.
pub type SelectionSpan = (Range<usize>, bool);

/// Wraps every non-empty selection in `open` / `close`, preserving the inner
/// selection range and direction (matching VS Code). Returns `None` if no
/// selection is non-empty.
pub fn surround_selections(
    text: &str,
    selections: &[SelectionSpan],
    open: &str,
    close: &str,
) -> Option<(String, Vec<SelectionSpan>)> {
    if selections.is_empty() || selections.iter().all(|(r, _)| r.is_empty()) {
        return None;
    }

    // Tag each selection with its original index so we preserve active-first order.
    let mut indexed: Vec<(usize, Range<usize>, bool)> = selections
        .iter()
        .enumerate()
        .map(|(i, (r, rev))| (i, r.start.min(text.len())..r.end.min(text.len()), *rev))
        .collect();
    indexed.sort_by_key(|(_, r, _)| (r.start, r.end));

    let mut out = String::with_capacity(text.len() + indexed.len() * (open.len() + close.len()));
    let mut pos = 0;
    let mut new_indexed: Vec<(usize, Range<usize>, bool)> = Vec::with_capacity(indexed.len());

    for (orig_idx, range, reversed) in indexed {
        if range.start < pos {
            // Overlapping selection: keep unchanged.
            continue;
        }
        out.push_str(&text[pos..range.start]);
        if range.is_empty() {
            let at = out.len();
            new_indexed.push((orig_idx, at..at, false));
        } else {
            out.push_str(open);
            let inner_start = out.len();
            out.push_str(&text[range.clone()]);
            let inner_end = out.len();
            out.push_str(close);
            new_indexed.push((orig_idx, inner_start..inner_end, reversed));
        }
        pos = range.end;
    }
    out.push_str(&text[pos..]);

    new_indexed.sort_by_key(|(orig_idx, _, _)| *orig_idx);
    let new_selections = new_indexed
        .into_iter()
        .map(|(_, r, rev)| (r, rev))
        .collect();
    Some((out, new_selections))
}

/// VS Code Smart Home: toggles between the first non-whitespace character on
/// the current line and column 0.
pub fn smart_home_offset(text: &str, cursor: usize) -> usize {
    let cursor = cursor.min(text.len());
    let line_start = text[..cursor].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[line_start..]
        .find('\n')
        .map_or(text.len(), |i| line_start + i);
    let line = &text[line_start..line_end];
    let indent_len = line
        .char_indices()
        .find(|(_, c)| !c.is_whitespace())
        .map_or(0, |(i, _)| i);
    let first_non_ws = line_start + indent_len;
    if cursor == first_non_ws || indent_len == 0 {
        line_start
    } else {
        first_non_ws
    }
}

/// Expands `selection` to full line bounds `[start, end]` without the trailing
/// newline. A non-empty selection ending at column 0 does not include that line.
fn line_block(text: &str, selection: &Range<usize>) -> Range<usize> {
    let sel_start = selection.start.min(text.len());
    let sel_end = selection.end.min(text.len());
    let start = text[..sel_start].rfind('\n').map_or(0, |i| i + 1);
    let end_probe = if sel_end > sel_start && text[..sel_end].ends_with('\n') {
        sel_end - 1
    } else {
        sel_end
    };
    let end = text[end_probe..]
        .find('\n')
        .map_or(text.len(), |i| end_probe + i);
    start..end
}

/// Moves the line(s) touched by `selection` up or down by one line.
/// Returns `(replace_range, replacement_text, new_selection_range)`.
pub fn move_lines(
    text: &str,
    selection: Range<usize>,
    up: bool,
) -> Option<(Range<usize>, String, Range<usize>)> {
    let block = line_block(text, &selection);
    let sel_start_rel = selection.start.saturating_sub(block.start);
    let sel_end_rel = selection.end.saturating_sub(block.start);

    if up {
        if block.start == 0 {
            return None;
        }
        let prev_end = block.start - 1; // points to '\n' before block
        let prev_start = text[..prev_end].rfind('\n').map_or(0, |i| i + 1);
        let prev_line = &text[prev_start..prev_end];
        let curr_block = &text[block.clone()];
        let replacement = format!("{curr_block}\n{prev_line}");
        let new_start = prev_start + sel_start_rel;
        let new_end = prev_start + sel_end_rel;
        Some((prev_start..block.end, replacement, new_start..new_end))
    } else {
        if block.end >= text.len() {
            return None;
        }
        let next_start = block.end + 1; // past '\n' after block
        let next_end = text[next_start..]
            .find('\n')
            .map_or(text.len(), |i| next_start + i);
        let curr_block = &text[block.clone()];
        let next_line = &text[next_start..next_end];
        let replacement = format!("{next_line}\n{curr_block}");
        let shift = next_line.len() + 1;
        let new_start = block.start + shift + sel_start_rel;
        let new_end = block.start + shift + sel_end_rel;
        Some((block.start..next_end, replacement, new_start..new_end))
    }
}

/// Duplicates the line(s) touched by `selection` above (`up = true`) or below
/// (`up = false`).
pub fn duplicate_lines(
    text: &str,
    selection: Range<usize>,
    up: bool,
) -> (Range<usize>, String, Range<usize>) {
    let block = line_block(text, &selection);
    let sel_start_rel = selection.start.saturating_sub(block.start);
    let sel_end_rel = selection.end.saturating_sub(block.start);
    let curr_block = &text[block.clone()];
    let replacement = format!("{curr_block}\n{curr_block}");
    let new_range = if up {
        block.start + sel_start_rel..block.start + sel_end_rel
    } else {
        let shift = curr_block.len() + 1;
        block.start + shift + sel_start_rel..block.start + shift + sel_end_rel
    };
    (block, replacement, new_range)
}

/// Toggles a SQL block comment (`/* ... */`) around `selection`.
pub fn toggle_block_comment(
    text: &str,
    selection: Range<usize>,
) -> (Range<usize>, String, Range<usize>) {
    let start = selection.start.min(text.len());
    let end = selection.end.min(text.len());
    if start == end {
        return (start..end, "/*  */".to_string(), start + 3..start + 3);
    }
    let selected = &text[start..end];
    if let Some(inner) = selected
        .strip_prefix("/*")
        .and_then(|s| s.strip_suffix("*/"))
    {
        let unwrapped = inner
            .strip_prefix(' ')
            .and_then(|s| s.strip_suffix(' '))
            .unwrap_or(inner);
        let new_text = unwrapped.to_string();
        let new_end = start + new_text.len();
        (start..end, new_text, start..new_end)
    } else {
        let wrapped = format!("/* {selected} */");
        let new_end = start + wrapped.len();
        (start..end, wrapped, start..new_end)
    }
}

/// SQL identifier word boundaries (`alphanumeric` or `_`) around `offset`.
pub fn word_bounds_at(text: &str, offset: usize) -> Option<Range<usize>> {
    if text.is_empty() {
        return None;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let offset = offset.min(text.len());

    // Prefer character at cursor, else character just before cursor.
    let probe = if text[offset..].chars().next().is_some_and(is_word) {
        offset
    } else if let Some((idx, c)) = text[..offset].char_indices().next_back()
        && is_word(c)
    {
        idx
    } else {
        return None;
    };

    let start = text[..probe]
        .char_indices()
        .rev()
        .find(|(_, c)| !is_word(*c))
        .map_or(0, |(i, c)| i + c.len_utf8());
    let end = text[probe..]
        .char_indices()
        .find(|(_, c)| !is_word(*c))
        .map_or(text.len(), |(i, _)| probe + i);
    (start < end).then_some(start..end)
}

/// VS Code `Ctrl+D` / `Cmd+D`:
/// - If there is a single empty cursor, selects the word at the cursor.
/// - Otherwise finds the next occurrence of the active selection text (wrapping
///   around) not already selected, and adds it as the new active selection.
pub fn select_next_occurrence(
    text: &str,
    selections: &[(Range<usize>, bool)],
) -> Option<Vec<(Range<usize>, bool)>> {
    let (active, _) = selections.first()?;
    if selections.len() == 1 && active.is_empty() {
        let word = word_bounds_at(text, active.start)?;
        return Some(vec![(word, false)]);
    }
    if active.is_empty() {
        return None;
    }
    let needle = text.get(active.clone())?;
    if needle.is_empty() {
        return None;
    }

    let already = |start: usize, end: usize| {
        selections
            .iter()
            .any(|(r, _)| r.start == start && r.end == end)
    };

    let search_from = active.end.min(text.len());
    let found = find_from(text, needle, search_from, already)
        .or_else(|| find_from(text, needle, 0, already))?;

    let mut next = Vec::with_capacity(selections.len() + 1);
    next.push((found, false));
    next.extend(selections.iter().cloned());
    Some(next)
}

fn find_from(
    text: &str,
    needle: &str,
    from: usize,
    already: impl Fn(usize, usize) -> bool,
) -> Option<Range<usize>> {
    let mut pos = from;
    while pos <= text.len() {
        let rel = text.get(pos..)?.find(needle)?;
        let start = pos + rel;
        let end = start + needle.len();
        if !already(start, end) {
            return Some(start..end);
        }
        pos = end;
    }
    None
}

/// VS Code `Ctrl+Shift+L` / `Cmd+Shift+L`: selects every non-overlapping
/// occurrence of the active selection (or word at cursor if empty).
pub fn select_all_occurrences(
    text: &str,
    selections: &[(Range<usize>, bool)],
) -> Option<Vec<(Range<usize>, bool)>> {
    let (active, _) = selections.first()?;
    let active_range = if active.is_empty() {
        word_bounds_at(text, active.start)?
    } else {
        active.clone()
    };
    let needle = text.get(active_range.clone())?;
    if needle.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel) = text.get(pos..).and_then(|s| s.find(needle)) {
        let start = pos + rel;
        let end = start + needle.len();
        out.push((start..end, false));
        pos = end;
    }
    if out.is_empty() {
        return None;
    }
    // Keep the original/first-matched range as the active selection first.
    if let Some(active_pos) = out.iter().position(|(r, _)| r == &active_range) {
        let item = out.remove(active_pos);
        out.insert(0, item);
    }
    Some(out)
}

/// Removes all lines touched by `selection`, including the joining newline.
#[allow(dead_code)]
pub fn delete_lines(text: &str, selection: Range<usize>) -> (Range<usize>, String, usize) {
    let block = line_block(text, &selection);
    if block.end < text.len() {
        (block.start..block.end + 1, String::new(), block.start)
    } else if block.start > 0 {
        (block.start - 1..block.end, String::new(), block.start - 1)
    } else {
        (0..text.len(), String::new(), 0)
    }
}

/// Finds the balanced matching bracket (`()`, `[]`, `{}`) for the bracket at
/// `cursor` (or immediately before `cursor`), skipping single-quoted SQL strings.
pub fn matching_bracket(text: &str, cursor: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let is_bracket = |b: u8| matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}');
    let cursor = cursor.min(bytes.len());
    let pos = if cursor < bytes.len() && is_bracket(bytes[cursor]) {
        cursor
    } else if cursor > 0 && is_bracket(bytes[cursor - 1]) {
        cursor - 1
    } else {
        return None;
    };
    let (target, forward) = match bytes[pos] {
        b'(' => (b')', true),
        b'[' => (b']', true),
        b'{' => (b'}', true),
        b')' => (b'(', false),
        b']' => (b'[', false),
        b'}' => (b'{', false),
        _ => return None,
    };
    let open = bytes[pos];

    // Precompute which byte indices lie inside single-quoted SQL string literals.
    let mut in_str = vec![false; bytes.len()];
    let mut i = 0;
    let mut inside = false;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            if inside && i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                in_str[i] = true;
                in_str[i + 1] = true;
                i += 2;
                continue;
            }
            inside = !inside;
            in_str[i] = true;
        } else {
            in_str[i] = inside;
        }
        i += 1;
    }
    if in_str[pos] {
        return None;
    }

    let mut depth = 0isize;
    if forward {
        for j in (pos + 1)..bytes.len() {
            if in_str[j] {
                continue;
            }
            if bytes[j] == open {
                depth += 1;
            } else if bytes[j] == target {
                if depth == 0 {
                    return Some(j);
                }
                depth -= 1;
            }
        }
    } else {
        for j in (0..pos).rev() {
            if in_str[j] {
                continue;
            }
            if bytes[j] == open {
                depth += 1;
            } else if bytes[j] == target {
                if depth == 0 {
                    return Some(j);
                }
                depth -= 1;
            }
        }
    }
    None
}

/// Transforms `range` (or the word at `range.start` when empty) to upper or
/// lower case. Returns `(target_range, replacement, new_range)`.
pub fn transform_case(
    text: &str,
    range: Range<usize>,
    upper: bool,
) -> Option<(Range<usize>, String, Range<usize>)> {
    let target = if range.is_empty() {
        word_bounds_at(text, range.start)?
    } else {
        range.start.min(text.len())..range.end.min(text.len())
    };
    let src = text.get(target.clone())?;
    if src.is_empty() {
        return None;
    }
    let out = if upper {
        src.to_uppercase()
    } else {
        src.to_lowercase()
    };
    if out == src {
        return None;
    }
    let new_end = target.start + out.len();
    Some((target.clone(), out, target.start..new_end))
}

/// Formats newline-, comma-, or whitespace-separated clipboard values as a SQL
/// `IN (...)` list. Numeric lists stay unquoted; text items are single-quoted
/// with `'` escaped as `''`.
pub fn format_as_sql_in_list(raw: &str) -> Option<String> {
    let items: Vec<&str> = if raw.contains('\n') {
        raw.lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    } else if raw.contains(',') {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        raw.split_whitespace().collect()
    };
    if items.is_empty() {
        return None;
    }
    let all_numeric = items.iter().all(|s| {
        let stripped = s.strip_prefix('-').unwrap_or(s);
        let leading_zero =
            stripped.len() > 1 && stripped.starts_with('0') && !stripped.starts_with("0.");
        !leading_zero && (s.parse::<i64>().is_ok() || s.parse::<f64>().is_ok_and(f64::is_finite))
    });
    if all_numeric {
        Some(format!("({})", items.join(", ")))
    } else {
        let quoted: Vec<String> = items
            .iter()
            .map(|s| format!("'{}'", s.replace('\'', "''")))
            .collect();
        Some(format!("({})", quoted.join(", ")))
    }
}

/// Sorts the lines touched by `range`, optionally deduplicating adjacent lines.
/// Returns `None` if the text would not change.
#[allow(dead_code)]
pub fn sort_lines(
    text: &str,
    range: Range<usize>,
    dedup: bool,
) -> Option<(Range<usize>, String, Range<usize>)> {
    let block = line_block(text, &range);
    let mut lines: Vec<&str> = text[block.clone()].split('\n').collect();
    if lines.len() <= 1 && !dedup {
        return None;
    }
    lines.sort_unstable();
    if dedup {
        lines.dedup();
    }
    let out = lines.join("\n");
    if out == text[block.clone()] {
        return None;
    }
    let new_end = block.start + out.len();
    Some((block.clone(), out, block.start..new_end))
}

/// Expands `range` to the smallest enclosing syntactic unit:
/// word → balanced delimiter inner/outer (`()`, `[]`, `{}`, `'...'`, `"..."`) →
/// line → SQL statement (`split_statements`) → whole document.
pub fn expand_selection(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    if text.is_empty() {
        return None;
    }
    let start = range.start.min(text.len());
    let end = range.end.min(text.len());
    let cur = start..end;
    let strictly_encloses = |cand: &Range<usize>| {
        cand.start <= cur.start
            && cand.end >= cur.end
            && (cand.start < cur.start || cand.end > cur.end)
    };
    let mut best: Option<Range<usize>> = None;
    let mut consider = |cand: Range<usize>| {
        if strictly_encloses(&cand)
            && best
                .as_ref()
                .is_none_or(|b| (cand.end - cand.start) < (b.end - b.start))
        {
            best = Some(cand);
        }
    };

    // 1. Word at cursor.
    if let Some(word) = word_bounds_at(text, start) {
        consider(word);
    }

    // 2. Enclosing balanced brackets/parens/braces (inner then outer).
    let bytes = text.as_bytes();
    for (open, close) in [(b'(', b')'), (b'[', b']'), (b'{', b'}')] {
        let mut depth = 0isize;
        let mut open_pos = None;
        for i in (0..start).rev() {
            let b = bytes[i];
            if b == close {
                depth += 1;
            } else if b == open {
                if depth == 0 {
                    open_pos = Some(i);
                    break;
                }
                depth -= 1;
            }
        }
        if let Some(op) = open_pos {
            let mut depth = 0isize;
            let mut close_pos = None;
            for (j, &b) in bytes.iter().enumerate().skip(op + 1) {
                if b == open {
                    depth += 1;
                } else if b == close {
                    if depth == 0 {
                        close_pos = Some(j);
                        break;
                    }
                    depth -= 1;
                }
            }
            if let Some(cl) = close_pos
                && cl >= end
            {
                consider(op + 1..cl);
                consider(op..cl + 1);
            }
        }
    }

    // 3. Current line (without newline).
    let line = line_block(text, &cur);
    consider(line);

    // 4. Enclosing SQL statement via pg_query splitter.
    if let Ok(stmts) = nexql_desktop_engine::split_statements(text) {
        for stmt in stmts {
            let stmt_range = stmt.start_byte..stmt.end_byte;
            let raw = text.get(stmt_range.clone()).unwrap_or("");
            let lead = raw.len() - raw.trim_start().len();
            let trail = raw.len() - raw.trim_end().len();
            let s = stmt_range.start + lead;
            let e = stmt_range.end.saturating_sub(trail);
            if s < e {
                consider(s..e);
            }
        }
    }

    // 5. Whole document.
    consider(0..text.len());
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str, range: Range<usize>, replacement: &str) -> String {
        let mut out = text.to_string();
        out.replace_range(range, replacement);
        out
    }

    #[test]
    fn edge_arrow_targets() {
        let text = "SELECT *\nFROM users\nWHERE id = 1";
        assert_eq!(first_line_up_target(text, 0, false), None);
        assert_eq!(first_line_up_target(text, 0, true), Some(0));
        assert_eq!(first_line_up_target(text, 5, false), Some(0));
        assert_eq!(first_line_up_target(text, 9, false), None); // second line

        assert_eq!(last_line_down_target(text, text.len(), false), None);
        assert_eq!(
            last_line_down_target(text, text.len(), true),
            Some(text.len())
        );
        assert_eq!(
            last_line_down_target(text, text.len() - 5, false),
            Some(text.len())
        );
        assert_eq!(last_line_down_target(text, 10, false), None); // middle line
    }

    #[test]
    fn surround_selections_wraps_and_preserves_inner_range() {
        let (out, sels) = surround_selections("SELECT name FROM t", &[(7..11, false)], "'", "'")
            .expect("should wrap");
        assert_eq!(out, "SELECT 'name' FROM t");
        assert_eq!(sels, vec![(8..12, false)]);

        let (out, sels) = surround_selections("a + b", &[(0..5, true)], "(", ")").unwrap();
        assert_eq!(out, "(a + b)");
        assert_eq!(sels, vec![(1..6, true)]);

        // Multiple selections.
        let (out, sels) =
            surround_selections("foo bar", &[(4..7, false), (0..3, false)], "\"", "\"").unwrap();
        assert_eq!(out, "\"foo\" \"bar\"");
        assert_eq!(sels, vec![(7..10, false), (1..4, false)]);

        // Empty selection does nothing.
        assert!(surround_selections("abc", &[(1..1, false)], "'", "'").is_none());
    }

    #[test]
    fn smart_home_toggles_between_indent_and_col_zero() {
        let text = "SELECT\n    id,\nname";
        assert_eq!(smart_home_offset(text, 13), 11); // end of `    id,` -> `id`
        assert_eq!(smart_home_offset(text, 11), 7); // at `id` -> col 0
        assert_eq!(smart_home_offset(text, 8), 11); // inside indent -> `id`
        assert_eq!(smart_home_offset(text, 19), 15); // unindented line -> col 0
    }

    #[test]
    fn move_and_duplicate_lines() {
        let text = "one\ntwo\nthree";
        let (r, rep, sel) = move_lines(text, 4..7, true).unwrap();
        assert_eq!(apply(text, r, &rep), "two\none\nthree");
        assert_eq!(sel, 0..3);
        assert!(move_lines(text, 0..2, true).is_none());

        let (r, rep, sel) = move_lines(text, 4..7, false).unwrap();
        assert_eq!(apply(text, r, &rep), "one\nthree\ntwo");
        assert_eq!(sel, 10..13);
        assert!(move_lines(text, 9..13, false).is_none());

        let (r, rep, sel) = duplicate_lines(text, 4..7, false);
        assert_eq!(apply(text, r, &rep), "one\ntwo\ntwo\nthree");
        assert_eq!(sel, 8..11);

        let (r, rep, sel) = duplicate_lines(text, 4..7, true);
        assert_eq!(apply(text, r, &rep), "one\ntwo\ntwo\nthree");
        assert_eq!(sel, 4..7);
    }

    #[test]
    fn toggle_block_comment_wraps_and_unwraps() {
        let (r, rep, sel) = toggle_block_comment("SELECT a FROM t", 7..8);
        let wrapped = apply("SELECT a FROM t", r, &rep);
        assert_eq!(wrapped, "SELECT /* a */ FROM t");
        assert_eq!(sel, 7..14);

        let (r, rep, sel) = toggle_block_comment(&wrapped, sel);
        assert_eq!(apply(&wrapped, r, &rep), "SELECT a FROM t");
        assert_eq!(sel, 7..8);

        let (r, rep, sel) = toggle_block_comment("SELECT 1", 7..7);
        assert_eq!(apply("SELECT 1", r, &rep), "SELECT /*  */1");
        assert_eq!(sel, 10..10);
    }

    #[test]
    fn select_next_and_all_occurrences() {
        let text = "SELECT user_id, user_id FROM orders WHERE user_id = 1";
        let first = select_next_occurrence(text, &[(9..9, false)]).unwrap();
        assert_eq!(first, vec![(7..14, false)]);

        let second = select_next_occurrence(text, &first).unwrap();
        assert_eq!(second, vec![(16..23, false), (7..14, false)]);

        let third = select_next_occurrence(text, &second).unwrap();
        assert_eq!(
            third,
            vec![(42..49, false), (16..23, false), (7..14, false)]
        );
        // No more occurrences left.
        assert!(select_next_occurrence(text, &third).is_none());

        let all = select_all_occurrences(text, &[(16..23, false)]).unwrap();
        assert_eq!(all, vec![(16..23, false), (7..14, false), (42..49, false)]);
    }

    #[test]
    fn delete_lines_removes_full_line_and_newline() {
        let text = "one\ntwo\nthree";
        let (r, rep, cursor) = delete_lines(text, 5..5);
        assert_eq!(apply(text, r, &rep), "one\nthree");
        assert_eq!(cursor, 4);

        let (r, rep, cursor) = delete_lines(text, 10..10);
        assert_eq!(apply(text, r, &rep), "one\ntwo");
        assert_eq!(cursor, 7);
    }

    #[test]
    fn matching_bracket_skips_sql_strings() {
        let sql = "SELECT coalesce(a, ')') FROM t";
        assert_eq!(matching_bracket(sql, 15), Some(22));
        assert_eq!(matching_bracket(sql, 22), Some(15));
        assert_eq!(matching_bracket(sql, 20), None); // inside string literal
    }

    #[test]
    fn transform_case_selection_and_word() {
        let (r, rep, sel) = transform_case("select name", 0..6, true).unwrap();
        assert_eq!(apply("select name", r, &rep), "SELECT name");
        assert_eq!(sel, 0..6);

        let (r, rep, sel) = transform_case("SELECT NAME", 8..8, false).unwrap();
        assert_eq!(apply("SELECT NAME", r, &rep), "SELECT name");
        assert_eq!(sel, 7..11);
    }

    #[test]
    fn format_as_sql_in_list_handles_numbers_and_text() {
        assert_eq!(
            format_as_sql_in_list("1\n2\n3").as_deref(),
            Some("(1, 2, 3)")
        );
        assert_eq!(
            format_as_sql_in_list("alice, bob, O'Brien").as_deref(),
            Some("('alice', 'bob', 'O''Brien')")
        );
        assert_eq!(
            format_as_sql_in_list("007\n008").as_deref(),
            Some("('007', '008')")
        );
        assert_eq!(format_as_sql_in_list("   "), None);
    }

    #[test]
    fn sort_lines_sorts_and_dedups() {
        let text = "c\na\nb\na";
        let (r, rep, _) = sort_lines(text, 0..text.len(), true).unwrap();
        assert_eq!(apply(text, r, &rep), "a\nb\nc");
        assert!(sort_lines("a\nb\nc", 0..5, false).is_none());
    }

    #[test]
    fn expand_selection_grows_word_parens_statement_doc() {
        let text = "SELECT (foo + bar) FROM t;\nSELECT 2;";
        // Inside `foo` -> `foo`
        let r1 = expand_selection(text, 9..9).unwrap();
        assert_eq!(&text[r1.clone()], "foo");
        // `foo` -> `foo + bar`
        let r2 = expand_selection(text, r1).unwrap();
        assert_eq!(&text[r2.clone()], "foo + bar");
        // `foo + bar` -> `(foo + bar)`
        let r3 = expand_selection(text, r2).unwrap();
        assert_eq!(&text[r3.clone()], "(foo + bar)");
        // `(foo + bar)` -> SQL statement (without trailing semicolon)
        let r4 = expand_selection(text, r3).unwrap();
        assert_eq!(&text[r4.clone()], "SELECT (foo + bar) FROM t");
        // statement -> full line (with semicolon)
        let r5 = expand_selection(text, r4).unwrap();
        assert_eq!(&text[r5.clone()], "SELECT (foo + bar) FROM t;");
        // line -> whole doc
        let r6 = expand_selection(text, r5).unwrap();
        assert_eq!(r6, 0..text.len());
    }
}
