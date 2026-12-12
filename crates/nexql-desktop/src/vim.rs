//! Vim modal editing for the SQL editors, active with the `vim` keymap preset.
//!
//! This module is the whole state machine and has no GPUI dependency: it takes
//! one key and a snapshot of the buffer (text, cursor, selection) and returns
//! an [`Outcome`] saying which text to replace, where the cursor or selection
//! goes and which workbench command to run. `app::vim_view` feeds it keys from
//! a keystroke interceptor and applies the outcome to the editor.
//!
//! Offsets are UTF-8 byte offsets on character boundaries, as the editor uses.
//! In Normal mode the cursor sits on a character (never on the newline of a
//! non-empty line), as in Vim.

use std::ops::Range;

/// The editing mode shown in the status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Insert,
    Visual,
    VisualLine,
    /// Typing an ex command after `:`.
    Command,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Visual => "VISUAL",
            Mode::VisualLine => "V-LINE",
            Mode::Command => "COMMAND",
        }
    }
}

/// A key press, reduced to what the state machine needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A printable character, shift already applied.
    Char(char),
    /// Ctrl plus a single character, lowercased.
    Ctrl(char),
    Escape,
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    /// Keys the workbench or the editor should still see in every mode:
    /// `ctrl-enter`, `cmd-…`, `alt-…`, function keys, paging, lone modifiers.
    Passthrough,
    /// Any other named key (tab, insert, …). Swallowed outside Insert mode.
    Other,
}

impl Key {
    /// Builds a key from the parts of a GPUI keystroke: its key name, the
    /// character it types (if any) and the modifiers held.
    pub fn from_keystroke(
        key: &str,
        key_char: Option<&str>,
        ctrl: bool,
        alt: bool,
        shift: bool,
        platform: bool,
    ) -> Key {
        if alt || platform {
            return Key::Passthrough;
        }
        let single = |s: &str| {
            let mut chars = s.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Some(c),
                _ => None,
            }
        };
        if ctrl {
            return match single(key) {
                Some(c) => Key::Ctrl(c.to_ascii_lowercase()),
                None => Key::Passthrough,
            };
        }
        match key {
            "escape" => return Key::Escape,
            "enter" => return Key::Enter,
            "backspace" => return Key::Backspace,
            "delete" => return Key::Delete,
            "left" => return Key::Left,
            "right" => return Key::Right,
            "up" => return Key::Up,
            "down" => return Key::Down,
            "home" => return Key::Home,
            "end" => return Key::End,
            "space" => return Key::Char(' '),
            "pageup" | "pagedown" | "shift" | "control" | "alt" | "platform" | "function"
            | "capslock" => return Key::Passthrough,
            _ => {}
        }
        if key.len() > 1 && key.starts_with('f') && key[1..].bytes().all(|b| b.is_ascii_digit()) {
            return Key::Passthrough;
        }
        if let Some(c) = key_char.and_then(single).filter(|c| !c.is_control()) {
            return Key::Char(c);
        }
        match single(key) {
            Some(c) if shift => Key::Char(c.to_ascii_uppercase()),
            Some(c) => Key::Char(c),
            None => Key::Other,
        }
    }
}

/// What the editor holds when a key arrives.
#[derive(Clone, Debug)]
pub struct Buffer<'a> {
    pub text: &'a str,
    pub cursor: usize,
    pub selection: Range<usize>,
}

impl<'a> Buffer<'a> {
    /// A buffer with a collapsed selection at `cursor`.
    #[cfg(test)]
    pub fn at(text: &'a str, cursor: usize) -> Self {
        Self {
            text,
            cursor,
            selection: cursor..cursor,
        }
    }
}

/// Replace `range` (in the text before the edit) with `text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
}

/// A selection in the text after the edit. An empty range is a caret.
/// `reversed` puts the caret at the start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub range: Range<usize>,
    pub reversed: bool,
}

impl Selection {
    fn caret(at: usize) -> Self {
        Self {
            range: at..at,
            reversed: false,
        }
    }
}

/// Workbench commands Vim keys and ex commands map to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Save,
    Close,
    Run,
    Explain,
    Undo(usize),
    Redo(usize),
}

/// The result of one key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The key was handled here; the editor and the workbench must not see it.
    pub consumed: bool,
    pub edit: Option<Edit>,
    pub selection: Option<Selection>,
    pub commands: Vec<Command>,
}

impl Outcome {
    fn pass() -> Self {
        Self::default()
    }

    fn swallow() -> Self {
        Self {
            consumed: true,
            ..Self::default()
        }
    }

    fn caret(at: usize) -> Self {
        Self {
            consumed: true,
            selection: Some(Selection::caret(at)),
            ..Self::default()
        }
    }

    fn command(command: Command) -> Self {
        Self {
            consumed: true,
            commands: vec![command],
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operator {
    Delete,
    Change,
    Yank,
}

impl Operator {
    fn from_char(c: char) -> Option<Self> {
        match c {
            'd' => Some(Operator::Delete),
            'c' => Some(Operator::Change),
            'y' => Some(Operator::Yank),
            _ => None,
        }
    }

    fn char(self) -> char {
        match self {
            Operator::Delete => 'd',
            Operator::Change => 'c',
            Operator::Yank => 'y',
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prefix {
    /// `g`, waiting for the second `g`.
    G,
    /// `r`, waiting for the replacement character.
    Replace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    Up,
    Down,
    /// `+` / Enter: down to the first non-blank.
    NextLineStart,
    WordForward {
        big: bool,
    },
    WordBackward {
        big: bool,
    },
    WordEnd {
        big: bool,
    },
    LineStart,
    FirstNonBlank,
    LineEnd,
    /// `gg`, or line N with a count.
    FirstLine,
    /// `G`, or line N with a count.
    LastLine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MotionKind {
    Exclusive,
    Inclusive,
    Linewise,
}

impl Motion {
    fn from_char(c: char) -> Option<Self> {
        Some(match c {
            'h' => Motion::Left,
            'l' | ' ' => Motion::Right,
            'j' => Motion::Down,
            'k' => Motion::Up,
            '+' => Motion::NextLineStart,
            'w' => Motion::WordForward { big: false },
            'W' => Motion::WordForward { big: true },
            'b' => Motion::WordBackward { big: false },
            'B' => Motion::WordBackward { big: true },
            'e' => Motion::WordEnd { big: false },
            'E' => Motion::WordEnd { big: true },
            '0' => Motion::LineStart,
            '^' => Motion::FirstNonBlank,
            '$' => Motion::LineEnd,
            'G' => Motion::LastLine,
            _ => return None,
        })
    }

    fn from_key(key: Key) -> Option<Self> {
        match key {
            Key::Char(c) => Motion::from_char(c),
            Key::Left | Key::Backspace => Some(Motion::Left),
            Key::Right => Some(Motion::Right),
            Key::Up => Some(Motion::Up),
            Key::Down => Some(Motion::Down),
            Key::Enter => Some(Motion::NextLineStart),
            Key::Home => Some(Motion::LineStart),
            Key::End => Some(Motion::LineEnd),
            _ => None,
        }
    }

    fn kind(self) -> MotionKind {
        match self {
            Motion::Up
            | Motion::Down
            | Motion::NextLineStart
            | Motion::FirstLine
            | Motion::LastLine => MotionKind::Linewise,
            Motion::WordEnd { .. } | Motion::LineEnd => MotionKind::Inclusive,
            _ => MotionKind::Exclusive,
        }
    }

    fn is_vertical(self) -> bool {
        matches!(self, Motion::Up | Motion::Down)
    }
}

/// The unnamed register.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Register {
    text: String,
    linewise: bool,
}

/// Vim state for one editor.
#[derive(Clone, Debug)]
pub struct Vim {
    mode: Mode,
    /// Count typed before an operator or motion.
    count: Option<usize>,
    /// Pending operator and the count typed before it.
    operator: Option<(Operator, Option<usize>)>,
    prefix: Option<Prefix>,
    register: Register,
    command_line: String,
    anchor: usize,
    head: usize,
    /// The selection last handed to the editor in Visual mode. If the editor's
    /// selection no longer matches (a mouse click), Visual mode ends.
    shown_selection: Option<Range<usize>>,
    /// Column kept across `j`/`k`; `usize::MAX` after `$`.
    want_col: Option<usize>,
    /// Set by the key being handled when it keeps `want_col`.
    col_sticky: bool,
    message: Option<String>,
}

impl Default for Vim {
    fn default() -> Self {
        Self::new()
    }
}

impl Vim {
    pub fn new() -> Self {
        Self {
            mode: Mode::Normal,
            count: None,
            operator: None,
            prefix: None,
            register: Register::default(),
            command_line: String::new(),
            anchor: 0,
            head: 0,
            shown_selection: None,
            want_col: None,
            col_sticky: false,
            message: None,
        }
    }

    #[cfg(test)]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Back to Normal mode with nothing pending. The register is kept.
    pub fn reset(&mut self) {
        self.mode = Mode::Normal;
        self.clear_pending();
        self.command_line.clear();
        self.shown_selection = None;
        self.message = None;
    }

    /// The text for the status bar: the mode, the pending keys, the command
    /// line being typed or the last error.
    pub fn status(&self) -> String {
        if self.mode == Mode::Command {
            return format!(":{}", self.command_line);
        }
        if let Some(message) = &self.message {
            return message.clone();
        }
        let mut status = format!("-- {} --", self.mode.label());
        let pending = self.pending_keys();
        if !pending.is_empty() {
            status.push(' ');
            status.push_str(&pending);
        }
        status
    }

    fn pending_keys(&self) -> String {
        let mut keys = String::new();
        if let Some((op, count)) = self.operator {
            if let Some(n) = count {
                keys.push_str(&n.to_string());
            }
            keys.push(op.char());
        }
        if let Some(n) = self.count {
            keys.push_str(&n.to_string());
        }
        match self.prefix {
            Some(Prefix::G) => keys.push('g'),
            Some(Prefix::Replace) => keys.push('r'),
            None => {}
        }
        keys
    }

    fn clear_pending(&mut self) {
        self.count = None;
        self.operator = None;
        self.prefix = None;
    }

    /// Handles one key.
    pub fn handle(&mut self, key: Key, buf: &Buffer<'_>) -> Outcome {
        self.message = None;
        let cursor = buf.cursor.min(buf.text.len());
        if matches!(self.mode, Mode::Visual | Mode::VisualLine)
            && self.shown_selection.as_ref() != Some(&buf.selection)
        {
            // The selection was changed outside Vim.
            self.mode = Mode::Normal;
            self.clear_pending();
            self.shown_selection = None;
        }
        self.col_sticky = false;
        let outcome = match self.mode {
            Mode::Insert => self.insert_key(key, buf.text, cursor),
            Mode::Command => self.command_key(key, buf.text, cursor),
            Mode::Normal => self.normal_key(key, buf.text, cursor),
            Mode::Visual | Mode::VisualLine => self.visual_key(key, buf.text),
        };
        let moved = outcome.selection.is_some() || outcome.edit.is_some() || !outcome.consumed;
        if moved && !self.col_sticky {
            self.want_col = None;
        }
        outcome
    }

    // ----- Insert -------------------------------------------------------

    fn insert_key(&mut self, key: Key, text: &str, cursor: usize) -> Outcome {
        match key {
            Key::Escape | Key::Ctrl('[') | Key::Ctrl('c') => {
                self.mode = Mode::Normal;
                self.clear_pending();
                let at = if cursor > line_start(text, cursor) {
                    prev_char(text, cursor)
                } else {
                    cursor
                };
                Outcome {
                    // Escape still reaches the editor so it can close its
                    // completion menu.
                    consumed: key != Key::Escape,
                    selection: Some(Selection::caret(at)),
                    ..Outcome::default()
                }
            }
            _ => Outcome::pass(),
        }
    }

    // ----- Command line -------------------------------------------------

    fn command_key(&mut self, key: Key, text: &str, cursor: usize) -> Outcome {
        match key {
            Key::Char(c) => {
                self.command_line.push(c);
                Outcome::swallow()
            }
            Key::Backspace => {
                if self.command_line.pop().is_none() {
                    self.mode = Mode::Normal;
                }
                Outcome::swallow()
            }
            Key::Escape | Key::Ctrl('[') | Key::Ctrl('c') => {
                self.mode = Mode::Normal;
                self.command_line.clear();
                Outcome::caret(clamp_normal(text, cursor))
            }
            Key::Enter => {
                self.mode = Mode::Normal;
                let line = std::mem::take(&mut self.command_line);
                self.run_ex(line.trim(), text, cursor)
            }
            Key::Passthrough => Outcome::pass(),
            _ => Outcome::swallow(),
        }
    }

    fn run_ex(&mut self, command: &str, text: &str, cursor: usize) -> Outcome {
        let mut outcome = Outcome::caret(clamp_normal(text, cursor));
        match command {
            "" => {}
            "w" | "write" => outcome.commands.push(Command::Save),
            "q" | "q!" | "quit" | "quit!" | "close" | "clo" => {
                outcome.commands.push(Command::Close)
            }
            "wq" | "wq!" | "x" | "xit" | "exit" => {
                outcome.commands.extend([Command::Save, Command::Close]);
            }
            "run" | "ru" => outcome.commands.push(Command::Run),
            "explain" | "exp" => outcome.commands.push(Command::Explain),
            "u" | "undo" => outcome.commands.push(Command::Undo(1)),
            "red" | "redo" => outcome.commands.push(Command::Redo(1)),
            "$" => {
                let last = line_count(text) - 1;
                outcome.selection = Some(Selection::caret(first_non_blank(
                    text,
                    line_start_of(text, last),
                )));
            }
            _ => match command.parse::<usize>() {
                Ok(n) => {
                    let line = n.saturating_sub(1).min(line_count(text) - 1);
                    outcome.selection = Some(Selection::caret(first_non_blank(
                        text,
                        line_start_of(text, line),
                    )));
                }
                Err(_) => {
                    self.message = Some(format!("Not an editor command: {command}"));
                }
            },
        }
        outcome
    }

    // ----- Normal -------------------------------------------------------

    fn normal_key(&mut self, key: Key, text: &str, raw_cursor: usize) -> Outcome {
        let cursor = clamp_normal(text, raw_cursor);

        if let Some(prefix) = self.prefix.take() {
            return match (prefix, key) {
                (Prefix::G, Key::Char('g')) => self.motion(Motion::FirstLine, text, cursor),
                (Prefix::Replace, Key::Char(c)) => self.replace_chars(c, text, cursor),
                (_, Key::Passthrough) => Outcome::pass(),
                _ => {
                    self.clear_pending();
                    Outcome::swallow()
                }
            };
        }

        match key {
            Key::Char(c @ '1'..='9') => return self.push_count(c),
            Key::Char('0') if self.count.is_some() => return self.push_count('0'),
            Key::Escape | Key::Ctrl('[') | Key::Ctrl('c') => {
                self.clear_pending();
                return Outcome::caret(cursor);
            }
            Key::Ctrl('r') => {
                let n = self.take_count();
                self.clear_pending();
                return Outcome::command(Command::Redo(n));
            }
            Key::Passthrough | Key::Ctrl(_) => return Outcome::pass(),
            _ => {}
        }

        if let Some(motion) = Motion::from_key(key) {
            return self.motion(motion, text, cursor);
        }

        let Key::Char(c) = key else {
            // Delete is `x`; every other named key does nothing.
            if key == Key::Delete && self.operator.is_none() {
                return self.operate_motion(Operator::Delete, Motion::Right, text, cursor);
            }
            self.clear_pending();
            return Outcome::swallow();
        };

        if let Some(op) = Operator::from_char(c) {
            return match self.operator {
                Some((pending, _)) if pending == op => self.operate_lines(op, text, cursor),
                Some(_) => {
                    self.clear_pending();
                    Outcome::swallow()
                }
                None => {
                    self.operator = Some((op, self.count.take()));
                    Outcome::swallow()
                }
            };
        }

        if c == 'g' {
            self.prefix = Some(Prefix::G);
            return Outcome::swallow();
        }

        if self.operator.is_some() {
            // An operator followed by something that is not a motion.
            self.clear_pending();
            return Outcome::swallow();
        }

        match c {
            'x' => self.operate_motion(Operator::Delete, Motion::Right, text, cursor),
            'X' => self.operate_motion(Operator::Delete, Motion::Left, text, cursor),
            'D' => self.operate_motion(Operator::Delete, Motion::LineEnd, text, cursor),
            'C' => self.operate_motion(Operator::Change, Motion::LineEnd, text, cursor),
            's' => self.operate_motion(Operator::Change, Motion::Right, text, cursor),
            'S' => self.operate_lines(Operator::Change, text, cursor),
            'Y' => self.operate_lines(Operator::Yank, text, cursor),
            'r' => {
                self.prefix = Some(Prefix::Replace);
                Outcome::swallow()
            }
            'i' => self.enter_insert(raw_cursor),
            'a' => {
                let at = if cursor < line_end(text, cursor) {
                    next_char(text, cursor)
                } else {
                    cursor
                };
                self.enter_insert(at)
            }
            'I' => self.enter_insert(first_non_blank(text, cursor)),
            'A' => self.enter_insert(line_end(text, cursor)),
            'o' | 'O' => self.open_line(c == 'o', text, cursor),
            'p' | 'P' => self.paste(c == 'p', text, cursor),
            'u' => {
                let n = self.take_count();
                Outcome::command(Command::Undo(n))
            }
            'v' | 'V' => {
                self.clear_pending();
                self.mode = if c == 'v' {
                    Mode::Visual
                } else {
                    Mode::VisualLine
                };
                self.anchor = cursor;
                self.head = cursor;
                self.visual_outcome(text)
            }
            ':' => {
                self.clear_pending();
                self.mode = Mode::Command;
                self.command_line.clear();
                Outcome::swallow()
            }
            _ => {
                self.clear_pending();
                Outcome::swallow()
            }
        }
    }

    fn push_count(&mut self, digit: char) -> Outcome {
        let d = digit.to_digit(10).unwrap_or(0) as usize;
        let n = self.count.unwrap_or(0).saturating_mul(10).saturating_add(d);
        self.count = Some(n.min(999_999));
        Outcome::swallow()
    }

    fn take_count(&mut self) -> usize {
        self.count.take().unwrap_or(1).max(1)
    }

    /// The count for a motion: the one before the operator times the one
    /// after it. `None` when neither was typed.
    fn take_motion_count(&mut self) -> Option<usize> {
        let before_op = self.operator.and_then(|(_, n)| n);
        let after = self.count.take();
        match (before_op, after) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(1).saturating_mul(b.unwrap_or(1)).max(1)),
        }
    }

    fn motion(&mut self, motion: Motion, text: &str, cursor: usize) -> Outcome {
        if let Some((op, _)) = self.operator {
            return self.operate_motion(op, motion, text, cursor);
        }
        let count = self.take_motion_count();
        self.clear_pending();
        let target = self.motion_target(motion, text, cursor, count, true);
        Outcome::caret(clamp_normal(text, target))
    }

    /// Where `motion` lands from `from`. `normal` keeps a vertical motion off
    /// the end-of-line position.
    fn motion_target(
        &mut self,
        motion: Motion,
        text: &str,
        from: usize,
        count: Option<usize>,
        normal: bool,
    ) -> usize {
        let n = count.unwrap_or(1).max(1);
        if motion.is_vertical() {
            self.col_sticky = true;
        } else {
            self.want_col = None;
        }
        match motion {
            Motion::Left => {
                let start = line_start(text, from);
                let mut at = from;
                for _ in 0..n {
                    if at <= start {
                        break;
                    }
                    at = prev_char(text, at);
                }
                at
            }
            Motion::Right => {
                let end = line_end(text, from);
                let mut at = from;
                for _ in 0..n {
                    if at >= end {
                        break;
                    }
                    at = next_char(text, at);
                }
                at
            }
            Motion::Up | Motion::Down => {
                let line = line_index(text, from);
                let target = if motion == Motion::Up {
                    line.saturating_sub(n)
                } else {
                    (line + n).min(line_count(text) - 1)
                };
                let col = *self.want_col.get_or_insert_with(|| column(text, from));
                offset_for_column(text, line_start_of(text, target), col, normal)
            }
            Motion::NextLineStart => {
                let line = (line_index(text, from) + n).min(line_count(text) - 1);
                first_non_blank(text, line_start_of(text, line))
            }
            Motion::WordForward { big } => (0..n).fold(from, |at, _| word_forward(text, at, big)),
            Motion::WordBackward { big } => (0..n).fold(from, |at, _| word_backward(text, at, big)),
            Motion::WordEnd { big } => (0..n).fold(from, |at, _| word_end(text, at, big)),
            Motion::LineStart => line_start(text, from),
            Motion::FirstNonBlank => first_non_blank(text, from),
            Motion::LineEnd => {
                self.want_col = Some(usize::MAX);
                self.col_sticky = true;
                let line = (line_index(text, from) + n - 1).min(line_count(text) - 1);
                line_end(text, line_start_of(text, line))
            }
            Motion::FirstLine | Motion::LastLine => {
                let last = line_count(text) - 1;
                let line = match count {
                    Some(n) => (n - 1).min(last),
                    None if motion == Motion::FirstLine => 0,
                    None => last,
                };
                first_non_blank(text, line_start_of(text, line))
            }
        }
    }

    fn operate_motion(
        &mut self,
        op: Operator,
        motion: Motion,
        text: &str,
        cursor: usize,
    ) -> Outcome {
        let count = self.take_motion_count();
        self.clear_pending();
        // `cw` on a word changes to its end, like `ce`.
        let original = motion;
        let motion = match motion {
            Motion::WordForward { big }
                if op == Operator::Change
                    && text[cursor..]
                        .chars()
                        .next()
                        .is_some_and(|c| !c.is_whitespace()) =>
            {
                Motion::WordEnd { big }
            }
            m => m,
        };
        let mut target = match (op, motion) {
            (Operator::Change, Motion::WordEnd { big }) if motion != original => {
                // `cw` counts the word under the cursor even from its last
                // letter, so `cw` on a one-letter word changes just that letter.
                self.want_col = None;
                let n = count.unwrap_or(1).max(1);
                (1..n).fold(end_of_current_word(text, cursor, big), |at, _| {
                    word_end(text, at, big)
                })
            }
            _ => self.motion_target(motion, text, cursor, count, false),
        };
        if let Motion::WordForward { .. } = motion {
            target = word_motion_end_for_operator(text, cursor, target);
        }
        let range = match motion.kind() {
            MotionKind::Linewise => {
                let (a, b) = (cursor.min(target), cursor.max(target));
                return self.apply_lines(op, text, a, b, cursor.min(target));
            }
            MotionKind::Exclusive => cursor.min(target)..cursor.max(target),
            MotionKind::Inclusive => {
                let (a, b) = (cursor.min(target), cursor.max(target));
                a..next_char(text, b).min(line_end(text, b).max(b))
            }
        };
        if range.is_empty() && op != Operator::Change {
            return Outcome::caret(cursor);
        }
        self.apply_chars(op, text, range)
    }

    /// `dd`, `cc`, `yy` (and `S`, `Y`) with a count.
    fn operate_lines(&mut self, op: Operator, text: &str, cursor: usize) -> Outcome {
        let n = self.take_motion_count().unwrap_or(1);
        self.clear_pending();
        let line = line_index(text, cursor);
        let last = (line + n - 1).min(line_count(text) - 1);
        self.apply_lines(op, text, cursor, line_start_of(text, last), cursor)
    }

    fn apply_chars(&mut self, op: Operator, text: &str, range: Range<usize>) -> Outcome {
        self.register = Register {
            text: text[range.clone()].to_string(),
            linewise: false,
        };
        match op {
            Operator::Yank => Outcome::caret(range.start),
            Operator::Delete => {
                let after = splice(text, &range, "");
                let at = clamp_normal(&after, range.start);
                Outcome {
                    consumed: true,
                    edit: Some(Edit {
                        range,
                        text: String::new(),
                    }),
                    selection: Some(Selection::caret(at)),
                    commands: Vec::new(),
                }
            }
            Operator::Change => {
                self.mode = Mode::Insert;
                let at = range.start;
                Outcome {
                    consumed: true,
                    edit: Some(Edit {
                        range,
                        text: String::new(),
                    }),
                    selection: Some(Selection::caret(at)),
                    commands: Vec::new(),
                }
            }
        }
    }

    /// Applies `op` to the whole lines from the one holding `a` to the one
    /// holding `b`. A yank leaves the cursor on `yank_cursor`.
    fn apply_lines(
        &mut self,
        op: Operator,
        text: &str,
        a: usize,
        b: usize,
        yank_cursor: usize,
    ) -> Outcome {
        let start = line_start(text, a);
        let end = line_end(text, b);
        let mut lines = text[start..end].to_string();
        lines.push('\n');
        self.register = Register {
            text: lines,
            linewise: true,
        };
        match op {
            Operator::Yank => Outcome::caret(clamp_normal(text, yank_cursor)),
            Operator::Delete => {
                // Take the newline after the lines, or before them on the last line.
                let range = if end < text.len() {
                    start..end + 1
                } else if start > 0 {
                    start - 1..end
                } else {
                    start..end
                };
                let after = splice(text, &range, "");
                let at = first_non_blank(&after, line_start(&after, range.start.min(after.len())));
                Outcome {
                    consumed: true,
                    edit: Some(Edit {
                        range,
                        text: String::new(),
                    }),
                    selection: Some(Selection::caret(at)),
                    commands: Vec::new(),
                }
            }
            Operator::Change => {
                self.mode = Mode::Insert;
                // Keep the first line's indentation, as `autoindent` would.
                let indent = leading_whitespace(&text[start..end]);
                let range = start + indent.len()..end;
                let at = range.start;
                Outcome {
                    consumed: true,
                    edit: Some(Edit {
                        range,
                        text: String::new(),
                    }),
                    selection: Some(Selection::caret(at)),
                    commands: Vec::new(),
                }
            }
        }
    }

    fn replace_chars(&mut self, c: char, text: &str, cursor: usize) -> Outcome {
        let n = self.take_count();
        self.clear_pending();
        let end = line_end(text, cursor);
        let mut at = cursor;
        for _ in 0..n {
            if at >= end {
                // Not enough characters: Vim does nothing.
                return Outcome::caret(cursor);
            }
            at = next_char(text, at);
        }
        let replacement: String = std::iter::repeat_n(c, n).collect();
        let last = cursor + replacement.len() - c.len_utf8();
        Outcome {
            consumed: true,
            edit: Some(Edit {
                range: cursor..at,
                text: replacement,
            }),
            selection: Some(Selection::caret(last)),
            commands: Vec::new(),
        }
    }

    fn enter_insert(&mut self, at: usize) -> Outcome {
        self.clear_pending();
        self.mode = Mode::Insert;
        Outcome::caret(at)
    }

    fn open_line(&mut self, below: bool, text: &str, cursor: usize) -> Outcome {
        self.clear_pending();
        self.mode = Mode::Insert;
        let start = line_start(text, cursor);
        let end = line_end(text, cursor);
        let indent = leading_whitespace(&text[start..end]).to_string();
        let (at, inserted, caret) = if below {
            (end, format!("\n{indent}"), end + 1 + indent.len())
        } else {
            (start, format!("{indent}\n"), start + indent.len())
        };
        Outcome {
            consumed: true,
            edit: Some(Edit {
                range: at..at,
                text: inserted,
            }),
            selection: Some(Selection::caret(caret)),
            commands: Vec::new(),
        }
    }

    fn paste(&mut self, after: bool, text: &str, cursor: usize) -> Outcome {
        let n = self.take_count();
        self.clear_pending();
        if self.register.text.is_empty() {
            return Outcome::caret(cursor);
        }
        let content = self.register.text.repeat(n);
        let (at, inserted, line_at) = if self.register.linewise {
            if after {
                let end = line_end(text, cursor);
                if end < text.len() {
                    (end + 1, content, end + 1)
                } else {
                    // Last line: there is no newline to insert after.
                    let body = content.strip_suffix('\n').unwrap_or(&content);
                    (end, format!("\n{body}"), end + 1)
                }
            } else {
                let start = line_start(text, cursor);
                (start, content, start)
            }
        } else {
            let at = if after && cursor < line_end(text, cursor) {
                next_char(text, cursor)
            } else {
                cursor
            };
            (at, content, at)
        };
        let result = splice(text, &(at..at), &inserted);
        let caret = if self.register.linewise {
            first_non_blank(&result, line_at)
        } else {
            prev_char(&result, at + inserted.len()).max(at)
        };
        Outcome {
            consumed: true,
            edit: Some(Edit {
                range: at..at,
                text: inserted,
            }),
            selection: Some(Selection::caret(clamp_normal(&result, caret))),
            commands: Vec::new(),
        }
    }

    // ----- Visual -------------------------------------------------------

    fn visual_range(&self, text: &str) -> Range<usize> {
        let (a, b) = (self.anchor.min(self.head), self.anchor.max(self.head));
        if self.mode == Mode::VisualLine {
            line_start(text, a)..line_end(text, b)
        } else {
            a..next_char(text, b).min(text.len())
        }
    }

    fn visual_outcome(&mut self, text: &str) -> Outcome {
        let range = self.visual_range(text);
        self.shown_selection = Some(range.clone());
        Outcome {
            consumed: true,
            selection: Some(Selection {
                range,
                reversed: self.head < self.anchor,
            }),
            ..Outcome::default()
        }
    }

    fn leave_visual(&mut self) {
        self.mode = Mode::Normal;
        self.clear_pending();
        self.shown_selection = None;
    }

    fn visual_key(&mut self, key: Key, text: &str) -> Outcome {
        if let Some(prefix) = self.prefix.take() {
            if prefix == Prefix::G && key == Key::Char('g') {
                let count = self.take_motion_count();
                self.head = self.motion_target(Motion::FirstLine, text, self.head, count, true);
                self.head = clamp_normal(text, self.head);
            }
            self.count = None;
            return self.visual_outcome(text);
        }

        match key {
            Key::Char(c @ '1'..='9') => return self.push_count(c),
            Key::Char('0') if self.count.is_some() => return self.push_count('0'),
            Key::Escape | Key::Ctrl('[') | Key::Ctrl('c') => {
                let head = clamp_normal(text, self.head);
                self.leave_visual();
                return Outcome::caret(head);
            }
            Key::Passthrough | Key::Ctrl(_) => return Outcome::pass(),
            _ => {}
        }

        if let Some(motion) = Motion::from_key(key) {
            let count = self.take_motion_count();
            self.head = clamp_normal(
                text,
                self.motion_target(motion, text, self.head, count, true),
            );
            return self.visual_outcome(text);
        }

        let Key::Char(c) = key else {
            if key == Key::Delete {
                return self.visual_operate(Operator::Delete, false, text);
            }
            return Outcome::swallow();
        };
        self.count = None;
        match c {
            'g' => {
                self.prefix = Some(Prefix::G);
                Outcome::swallow()
            }
            'o' => {
                std::mem::swap(&mut self.anchor, &mut self.head);
                self.visual_outcome(text)
            }
            'v' | 'V' => {
                let wanted = if c == 'v' {
                    Mode::Visual
                } else {
                    Mode::VisualLine
                };
                if self.mode == wanted {
                    let head = clamp_normal(text, self.head);
                    self.leave_visual();
                    Outcome::caret(head)
                } else {
                    self.mode = wanted;
                    self.visual_outcome(text)
                }
            }
            'd' | 'x' => self.visual_operate(Operator::Delete, false, text),
            'c' | 's' => self.visual_operate(Operator::Change, false, text),
            'y' => self.visual_operate(Operator::Yank, false, text),
            'D' | 'X' => self.visual_operate(Operator::Delete, true, text),
            'C' | 'S' | 'R' => self.visual_operate(Operator::Change, true, text),
            'Y' => self.visual_operate(Operator::Yank, true, text),
            'p' | 'P' => self.visual_put(text),
            ':' => {
                self.leave_visual();
                self.mode = Mode::Command;
                self.command_line.clear();
                Outcome::caret(clamp_normal(text, self.head))
            }
            _ => Outcome::swallow(),
        }
    }

    fn visual_operate(&mut self, op: Operator, force_lines: bool, text: &str) -> Outcome {
        let linewise = force_lines || self.mode == Mode::VisualLine;
        let (a, b) = (self.anchor.min(self.head), self.anchor.max(self.head));
        self.leave_visual();
        if linewise {
            self.apply_lines(op, text, a, b, a)
        } else {
            let range = a..next_char(text, b).min(text.len());
            self.apply_chars(op, text, range)
        }
    }

    /// `p` in Visual mode: the selection is replaced by the register, and the
    /// register then holds what was selected.
    fn visual_put(&mut self, text: &str) -> Outcome {
        let range = self.visual_range(text);
        let linewise = self.mode == Mode::VisualLine;
        self.leave_visual();
        let replacement = if linewise {
            self.register
                .text
                .strip_suffix('\n')
                .unwrap_or(&self.register.text)
                .to_string()
        } else {
            self.register.text.clone()
        };
        let mut removed = text[range.clone()].to_string();
        if linewise {
            removed.push('\n');
        }
        self.register = Register {
            text: removed,
            linewise,
        };
        let result = splice(text, &range, &replacement);
        let caret = if replacement.is_empty() {
            range.start
        } else {
            prev_char(&result, range.start + replacement.len()).max(range.start)
        };
        Outcome {
            consumed: true,
            edit: Some(Edit {
                range,
                text: replacement,
            }),
            selection: Some(Selection::caret(clamp_normal(&result, caret))),
            commands: Vec::new(),
        }
    }
}

// ----- Text helpers (byte offsets on char boundaries) ---------------------

fn splice(text: &str, range: &Range<usize>, with: &str) -> String {
    let mut out = String::with_capacity(text.len() + with.len());
    out.push_str(&text[..range.start]);
    out.push_str(with);
    out.push_str(&text[range.end..]);
    out
}

fn char_at(text: &str, at: usize) -> Option<char> {
    text.get(at..).and_then(|s| s.chars().next())
}

fn next_char(text: &str, at: usize) -> usize {
    char_at(text, at).map_or(text.len(), |c| at + c.len_utf8())
}

fn prev_char(text: &str, at: usize) -> usize {
    text[..at]
        .chars()
        .next_back()
        .map_or(0, |c| at - c.len_utf8())
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| at + i)
}

fn line_index(text: &str, at: usize) -> usize {
    text.as_bytes()[..at]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
}

fn line_count(text: &str) -> usize {
    text.bytes().filter(|&b| b == b'\n').count() + 1
}

fn line_start_of(text: &str, line: usize) -> usize {
    if line == 0 {
        return 0;
    }
    text.match_indices('\n')
        .nth(line - 1)
        .map_or(text.len(), |(i, _)| i + 1)
}

fn column(text: &str, at: usize) -> usize {
    text[line_start(text, at)..at].chars().count()
}

/// The offset `col` characters into the line starting at `start`, kept on
/// the line. With `normal`, never on the newline of a non-empty line.
fn offset_for_column(text: &str, start: usize, col: usize, normal: bool) -> usize {
    let end = line_end(text, start);
    let at = text[start..end]
        .char_indices()
        .nth(col)
        .map_or(end, |(i, _)| start + i);
    if normal { clamp_normal(text, at) } else { at }
}

/// Moves an offset off the end of a non-empty line, as Normal mode requires.
pub fn clamp_normal(text: &str, at: usize) -> usize {
    let at = at.min(text.len());
    if at == line_end(text, at) && at > line_start(text, at) {
        prev_char(text, at)
    } else {
        at
    }
}

fn first_non_blank(text: &str, at: usize) -> usize {
    let start = line_start(text, at);
    let end = line_end(text, start);
    let blank = text[start..end]
        .char_indices()
        .find(|(_, c)| *c != ' ' && *c != '\t')
        .map_or(end, |(i, _)| start + i);
    clamp_normal(text, blank)
}

fn leading_whitespace(line: &str) -> &str {
    let end = line
        .char_indices()
        .find(|(_, c)| *c != ' ' && *c != '\t')
        .map_or(line.len(), |(i, _)| i);
    &line[..end]
}

/// 0 for whitespace, 1 for word characters, 2 for punctuation. `big` words
/// are any run of non-whitespace.
fn class(c: char, big: bool) -> u8 {
    if c.is_whitespace() {
        0
    } else if big || c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

/// An empty line starts at `at`.
fn is_empty_line(text: &str, at: usize) -> bool {
    char_at(text, at) == Some('\n') && (at == 0 || text.as_bytes()[at - 1] == b'\n')
}

fn word_forward(text: &str, from: usize, big: bool) -> usize {
    let Some(first) = char_at(text, from) else {
        return text.len();
    };
    let start_class = class(first, big);
    let mut at = from;
    if start_class != 0 {
        while let Some(c) = char_at(text, at) {
            if class(c, big) != start_class {
                break;
            }
            at += c.len_utf8();
        }
    }
    while let Some(c) = char_at(text, at) {
        if class(c, big) != 0 {
            break;
        }
        if at != from && is_empty_line(text, at) {
            break;
        }
        at += c.len_utf8();
    }
    at
}

fn word_backward(text: &str, from: usize, big: bool) -> usize {
    let mut at = from;
    while at > 0 {
        let before = prev_char(text, at);
        let c = char_at(text, before).unwrap_or(' ');
        if class(c, big) != 0 {
            break;
        }
        at = before;
        if is_empty_line(text, at) && at < from {
            return at;
        }
    }
    if at == 0 {
        return 0;
    }
    let word_class = class(char_at(text, prev_char(text, at)).unwrap_or(' '), big);
    while at > 0 {
        let before = prev_char(text, at);
        if class(char_at(text, before).unwrap_or(' '), big) != word_class {
            break;
        }
        at = before;
    }
    at
}

fn word_end(text: &str, from: usize, big: bool) -> usize {
    let mut at = next_char(text, from);
    while let Some(c) = char_at(text, at) {
        if class(c, big) != 0 {
            break;
        }
        at += c.len_utf8();
    }
    let Some(c) = char_at(text, at) else {
        return prev_char(text, text.len());
    };
    let word_class = class(c, big);
    loop {
        let next = next_char(text, at);
        match char_at(text, next) {
            Some(n) if class(n, big) == word_class => at = next,
            _ => return at,
        }
    }
}

/// The last character of the word under `at`.
fn end_of_current_word(text: &str, at: usize, big: bool) -> usize {
    let Some(c) = char_at(text, at) else {
        return at;
    };
    let word_class = class(c, big);
    let mut end = at;
    loop {
        let next = next_char(text, end);
        match char_at(text, next) {
            Some(n) if class(n, big) == word_class => end = next,
            _ => return end,
        }
    }
}

/// `dw` on the last word of a line stops at the end of that line instead of
/// eating the newline and the next line's indentation.
fn word_motion_end_for_operator(text: &str, from: usize, target: usize) -> usize {
    if line_index(text, target) == line_index(text, from) || target == from {
        return target;
    }
    let mut end = target;
    while end > from {
        let before = prev_char(text, end);
        if char_at(text, before).is_some_and(char::is_whitespace) {
            end = before;
        } else {
            break;
        }
    }
    if end == from {
        line_end(text, from)
    } else {
        end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `keys` (Vim notation: `<esc>`, `<cr>`, `<bs>`, `<c-r>`) against
    /// `text` with the cursor at `cursor`, applying every outcome. Returns
    /// the final text, cursor and the commands that were emitted.
    struct Harness {
        vim: Vim,
        text: String,
        selection: Range<usize>,
        reversed: bool,
        commands: Vec<Command>,
        passed: Vec<Key>,
    }

    impl Harness {
        fn new(text: &str, cursor: usize) -> Self {
            Self {
                vim: Vim::new(),
                text: text.to_string(),
                selection: cursor..cursor,
                reversed: false,
                commands: Vec::new(),
                passed: Vec::new(),
            }
        }

        fn cursor(&self) -> usize {
            if self.reversed {
                self.selection.start
            } else {
                self.selection.end
            }
        }

        fn key(&mut self, key: Key) -> &mut Self {
            let text = self.text.clone();
            let buf = Buffer {
                text: &text,
                cursor: self.cursor(),
                selection: self.selection.clone(),
            };
            let outcome = self.vim.handle(key, &buf);
            if let Some(edit) = &outcome.edit {
                self.text = splice(&text, &edit.range, &edit.text);
                let at = edit.range.start + edit.text.len();
                self.selection = at..at;
            }
            if let Some(sel) = &outcome.selection {
                self.selection = sel.range.clone();
                self.reversed = sel.reversed;
            }
            self.commands.extend(outcome.commands.iter().copied());
            if !outcome.consumed {
                self.passed.push(key);
                // What the editor would do with a typed character.
                if let Key::Char(c) = key {
                    let at = self.cursor();
                    self.text.insert(at, c);
                    let at = at + c.len_utf8();
                    self.selection = at..at;
                    self.reversed = false;
                }
            }
            self
        }

        fn keys(&mut self, keys: &str) -> &mut Self {
            let mut rest = keys;
            while !rest.is_empty() {
                let (key, len) = if let Some(stripped) = rest.strip_prefix('<') {
                    let close = stripped.find('>').expect("unclosed <");
                    let name = &stripped[..close];
                    let key = match name {
                        "esc" => Key::Escape,
                        "cr" => Key::Enter,
                        "bs" => Key::Backspace,
                        "del" => Key::Delete,
                        "lt" => Key::Char('<'),
                        "left" => Key::Left,
                        "right" => Key::Right,
                        "up" => Key::Up,
                        "down" => Key::Down,
                        "c-enter" => Key::Passthrough,
                        n if n.starts_with("c-") => Key::Ctrl(n[2..].chars().next().unwrap()),
                        other => panic!("unknown key <{other}>"),
                    };
                    (key, close + 2)
                } else {
                    let c = rest.chars().next().unwrap();
                    (Key::Char(c), c.len_utf8())
                };
                self.key(key);
                rest = &rest[len..];
            }
            self
        }

        fn mode(&self) -> Mode {
            self.vim.mode()
        }
    }

    fn run(text: &str, cursor: usize, keys: &str) -> (String, usize) {
        let mut h = Harness::new(text, cursor);
        h.keys(keys);
        (h.text.clone(), h.cursor())
    }

    // --- Key conversion ---

    #[test]
    fn keystrokes_become_keys() {
        assert_eq!(
            Key::from_keystroke("a", Some("a"), false, false, false, false),
            Key::Char('a')
        );
        assert_eq!(
            Key::from_keystroke("a", Some("A"), false, false, true, false),
            Key::Char('A')
        );
        assert_eq!(
            Key::from_keystroke("a", None, false, false, true, false),
            Key::Char('A')
        );
        assert_eq!(
            Key::from_keystroke("4", Some("$"), false, false, true, false),
            Key::Char('$')
        );
        assert_eq!(
            Key::from_keystroke("r", None, true, false, false, false),
            Key::Ctrl('r')
        );
        assert_eq!(
            Key::from_keystroke("enter", None, true, false, false, false),
            Key::Passthrough
        );
        assert_eq!(
            Key::from_keystroke("s", Some("s"), false, false, false, true),
            Key::Passthrough
        );
        assert_eq!(
            Key::from_keystroke("enter", Some("\n"), false, false, false, false),
            Key::Enter
        );
        assert_eq!(
            Key::from_keystroke("escape", None, false, false, false, false),
            Key::Escape
        );
        assert_eq!(
            Key::from_keystroke("space", Some(" "), false, false, false, false),
            Key::Char(' ')
        );
        assert_eq!(
            Key::from_keystroke("f5", None, false, false, false, false),
            Key::Passthrough
        );
        assert_eq!(
            Key::from_keystroke("shift", None, false, false, false, false),
            Key::Passthrough
        );
        assert_eq!(
            Key::from_keystroke("tab", None, false, false, false, false),
            Key::Other
        );
    }

    // --- Modes ---

    #[test]
    fn starts_in_normal_mode_and_swallows_text() {
        let mut h = Harness::new("select 1", 0);
        h.keys("zq");
        assert_eq!(h.text, "select 1");
        assert_eq!(h.mode(), Mode::Normal);
        assert_eq!(h.vim.status(), "-- NORMAL --");
    }

    #[test]
    fn insert_mode_passes_keys_to_the_editor_and_escape_steps_back() {
        let mut h = Harness::new("", 0);
        h.keys("iselect 1");
        assert_eq!(h.mode(), Mode::Insert);
        assert_eq!(h.vim.status(), "-- INSERT --");
        assert_eq!(h.text, "select 1");
        h.keys("<esc>");
        assert_eq!(h.mode(), Mode::Normal);
        assert_eq!(h.cursor(), 7);
        // Escape still reaches the editor (to close completion menus).
        assert_eq!(h.passed.last(), Some(&Key::Escape));
    }

    #[test]
    fn ctrl_bracket_leaves_insert_mode_without_passing_through() {
        let mut h = Harness::new("", 0);
        h.keys("iab<c-[>");
        assert_eq!(h.mode(), Mode::Normal);
        assert_eq!(h.cursor(), 1);
        assert!(!h.passed.contains(&Key::Ctrl('[')));
    }

    #[test]
    fn workbench_shortcuts_pass_through_in_normal_mode() {
        let mut h = Harness::new("select 1", 0);
        h.keys("<c-enter><c-s><c-k>");
        assert_eq!(
            h.passed,
            vec![Key::Passthrough, Key::Ctrl('s'), Key::Ctrl('k')]
        );
        assert_eq!(h.text, "select 1");
    }

    #[test]
    fn insert_entry_points() {
        assert_eq!(run("abc", 1, "iX<esc>"), ("aXbc".into(), 1));
        assert_eq!(run("abc", 1, "aX<esc>"), ("abXc".into(), 2));
        assert_eq!(run("  abc", 4, "IX<esc>"), ("  Xabc".into(), 2));
        assert_eq!(run("abc\ndef", 0, "AX<esc>"), ("abcX\ndef".into(), 3));
        assert_eq!(run("abc\ndef", 0, "oX<esc>"), ("abc\nX\ndef".into(), 4));
        assert_eq!(run("abc\ndef", 5, "OX<esc>"), ("abc\nX\ndef".into(), 4));
    }

    #[test]
    fn open_line_keeps_indentation() {
        assert_eq!(
            run("select\n  a,\nfrom t", 9, "ob,<esc>"),
            ("select\n  a,\n  b,\nfrom t".into(), 15)
        );
    }

    #[test]
    fn append_on_an_empty_line_stays_on_it() {
        assert_eq!(run("a\n\nb", 2, "aX<esc>"), ("a\nX\nb".into(), 2));
    }

    // --- Motions ---

    #[test]
    fn hjkl_stay_on_the_line_and_keep_the_column() {
        let text = "abcdef\nab\nabcdef";
        assert_eq!(run(text, 0, "lll").1, 3);
        assert_eq!(run(text, 3, "hhhhhh").1, 0);
        assert_eq!(run(text, 0, "llllllllll").1, 5);
        // Down onto a short line clamps, then back to the long line restores.
        assert_eq!(run(text, 4, "j").1, 8);
        assert_eq!(run(text, 4, "jj").1, 14);
        assert_eq!(run(text, 14, "kk").1, 4);
        assert_eq!(run(text, 0, "kkk").1, 0);
        assert_eq!(run(text, 0, "jjjjj").1, 10);
    }

    #[test]
    fn arrows_backspace_and_enter_move_in_normal_mode() {
        let text = "ab\n  cd";
        assert_eq!(run(text, 0, "<right>").1, 1);
        assert_eq!(run(text, 1, "<left>").1, 0);
        assert_eq!(run(text, 1, "<bs>").1, 0);
        assert_eq!(run(text, 0, "<down>").1, 3);
        assert_eq!(run(text, 0, "<cr>").1, 5);
        assert_eq!(run(text, 5, "<up>").1, 1);
    }

    #[test]
    fn counts_repeat_motions() {
        let text = "a b c d e f";
        assert_eq!(run(text, 0, "3w").1, 6);
        assert_eq!(run(text, 0, "10l").1, 10);
        assert_eq!(run("1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12", 0, "10j").1, 21);
    }

    #[test]
    fn word_motions() {
        let text = "select foo.bar, baz\nfrom t";
        assert_eq!(run(text, 0, "w").1, 7);
        assert_eq!(run(text, 7, "w").1, 10); // punctuation is its own word
        assert_eq!(run(text, 7, "W").1, 16);
        assert_eq!(run(text, 16, "w").1, 20); // across the newline
        assert_eq!(run(text, 20, "b").1, 16);
        assert_eq!(run(text, 16, "b").1, 14);
        assert_eq!(run(text, 16, "B").1, 7);
        assert_eq!(run(text, 0, "e").1, 5);
        assert_eq!(run(text, 5, "e").1, 9);
        assert_eq!(run(text, 7, "E").1, 14);
        assert_eq!(run(text, 0, "b").1, 0);
        assert_eq!(run(text, 25, "w").1, 25);
    }

    #[test]
    fn w_stops_on_empty_lines() {
        assert_eq!(run("a\n\nb", 0, "w").1, 2);
        assert_eq!(run("a\n\nb", 2, "w").1, 3);
        assert_eq!(run("a\n\nb", 3, "b").1, 2);
    }

    #[test]
    fn line_motions() {
        let text = "  select 1;\nselect 2;";
        assert_eq!(run(text, 5, "0").1, 0);
        assert_eq!(run(text, 0, "^").1, 2);
        assert_eq!(run(text, 0, "$").1, 10);
        assert_eq!(run(text, 0, "2$").1, 20);
        // After `$`, `j` sticks to the end of the next line.
        assert_eq!(run("abc\nabcdef", 0, "$j").1, 9);
    }

    #[test]
    fn gg_and_g_jump_to_lines() {
        let text = "one\n  two\nthree";
        assert_eq!(run(text, 12, "gg").1, 0);
        assert_eq!(run(text, 0, "G").1, 10);
        assert_eq!(run(text, 0, "2G").1, 6);
        assert_eq!(run(text, 0, "2gg").1, 6);
        assert_eq!(run(text, 0, "99G").1, 10);
    }

    #[test]
    fn motions_handle_multibyte_text() {
        let text = "héllo wörld";
        assert_eq!(run(text, 0, "l").1, 1);
        assert_eq!(run(text, 0, "ll").1, 3);
        assert_eq!(run(text, 0, "w").1, 7);
        assert_eq!(run(text, 0, "$").1, text.len() - 1);
        assert_eq!(run(text, 0, "x").0, "éllo wörld");
        assert_eq!(run(text, 1, "x").0, "hllo wörld");
    }

    #[test]
    fn empty_buffer_is_safe() {
        for keys in [
            "h", "j", "k", "l", "w", "b", "e", "$", "0", "gg", "G", "x", "dd", "yyp", "u",
        ] {
            let (text, cursor) = run("", 0, keys);
            if keys == "yyp" {
                assert_eq!((text.as_str(), cursor), ("\n", 1));
            } else {
                assert_eq!((text.as_str(), cursor), ("", 0), "{keys}");
            }
        }
    }

    // --- Operators ---

    #[test]
    fn delete_with_motions() {
        let text = "select foo, bar from t";
        assert_eq!(run(text, 0, "dw"), ("foo, bar from t".into(), 0));
        assert_eq!(run(text, 7, "de"), ("select , bar from t".into(), 7));
        assert_eq!(run(text, 7, "d$"), ("select ".into(), 6));
        assert_eq!(run(text, 7, "D"), ("select ".into(), 6));
        assert_eq!(run(text, 7, "d0"), ("foo, bar from t".into(), 0));
        assert_eq!(
            run(text, 12, "db"),
            ("select foo, bar from t".replace("foo, ", "foo"), 10)
        );
        assert_eq!(
            run(text, 0, "2dw"),
            ("foo, bar from t".replace("foo", ""), 0)
        );
        assert_eq!(run(text, 0, "d2w"), (", bar from t".into(), 0));
    }

    #[test]
    fn dw_on_the_last_word_keeps_the_newline() {
        assert_eq!(
            run("select a\nfrom t", 7, "dw"),
            ("select \nfrom t".into(), 6)
        );
        assert_eq!(run("a   \nb", 1, "dw"), ("a\nb".into(), 0));
    }

    #[test]
    fn x_and_counts() {
        assert_eq!(run("abcdef", 1, "x"), ("acdef".into(), 1));
        assert_eq!(run("abcdef", 1, "3x"), ("aef".into(), 1));
        assert_eq!(run("abcdef", 4, "5x"), ("abcd".into(), 3));
        assert_eq!(run("abcdef", 3, "X"), ("abdef".into(), 2));
        assert_eq!(run("abc", 2, "<del>"), ("ab".into(), 1));
    }

    #[test]
    fn dd_deletes_lines_with_counts() {
        let text = "one\ntwo\nthree\nfour";
        assert_eq!(run(text, 5, "dd"), ("one\nthree\nfour".into(), 4));
        assert_eq!(run(text, 5, "2dd"), ("one\nfour".into(), 4));
        assert_eq!(run(text, 5, "d2d"), ("one\nfour".into(), 4));
        assert_eq!(run(text, 15, "dd"), ("one\ntwo\nthree".into(), 8));
        assert_eq!(run(text, 0, "9dd"), ("".into(), 0));
        assert_eq!(run(text, 0, "dj"), ("three\nfour".into(), 0));
        assert_eq!(run(text, 9, "dk"), ("one\nfour".into(), 4));
        assert_eq!(run(text, 5, "dG"), ("one".into(), 0));
        assert_eq!(run(text, 5, "dgg"), ("three\nfour".into(), 0));
    }

    #[test]
    fn change_enters_insert_mode() {
        let mut h = Harness::new("select foo from t", 7);
        h.keys("cwbar");
        assert_eq!(h.mode(), Mode::Insert);
        h.keys("<esc>");
        assert_eq!(h.text, "select bar from t");
        assert_eq!(h.cursor(), 9);

        assert_eq!(run("select foo from t", 7, "c$x<esc>").0, "select x");
        assert_eq!(run("select foo from t", 7, "Cx<esc>").0, "select x");
        assert_eq!(run("abc", 1, "sX<esc>").0, "aXc");
        assert_eq!(run("a b c", 0, "c2wX<esc>").0, "X c");
        assert_eq!(run("a b c", 0, "cwX<esc>").0, "X b c");
        assert_eq!(run("ab  cd", 2, "cwX<esc>").0, "abXcd");
    }

    #[test]
    fn cc_keeps_indentation_and_the_line() {
        assert_eq!(
            run("select\n  a,\nfrom t", 9, "ccb,<esc>"),
            ("select\n  b,\nfrom t".into(), 10)
        );
        assert_eq!(run("one\ntwo", 0, "SX<esc>").0, "X\ntwo");
        assert_eq!(run("one\ntwo\nthree", 0, "2ccX<esc>").0, "X\nthree");
    }

    #[test]
    fn yank_and_paste_characters() {
        assert_eq!(run("select foo", 0, "ywP"), ("select select foo".into(), 6));
        assert_eq!(run("select foo", 7, "yep"), ("select ffoooo".into(), 10));
        assert_eq!(run("ab", 0, "x2p"), ("baa".into(), 2));
        assert_eq!(run("abc", 0, "xp"), ("bac".into(), 1));
        // Yanking backwards leaves the cursor at the start.
        assert_eq!(run("one two", 4, "yb").1, 0);
    }

    #[test]
    fn yank_and_paste_lines() {
        let text = "one\ntwo\nthree";
        assert_eq!(run(text, 0, "yyp"), ("one\none\ntwo\nthree".into(), 4));
        assert_eq!(run(text, 4, "yyP"), ("one\ntwo\ntwo\nthree".into(), 4));
        assert_eq!(run(text, 8, "yyp"), ("one\ntwo\nthree\nthree".into(), 14));
        assert_eq!(run(text, 0, "Yjp"), ("one\ntwo\none\nthree".into(), 8));
        assert_eq!(
            run(text, 0, "2yyGp"),
            ("one\ntwo\nthree\none\ntwo".into(), 14)
        );
        assert_eq!(run(text, 0, "dd2p"), ("two\none\none\nthree".into(), 4));
        // Yanking upward moves the cursor to the first line.
        assert_eq!(run(text, 5, "yk").1, 1);
        assert_eq!(run(text, 5, "yj").1, 5);
    }

    #[test]
    fn paste_with_an_empty_register_does_nothing() {
        assert_eq!(run("abc", 1, "p"), ("abc".into(), 1));
    }

    #[test]
    fn replace_characters() {
        assert_eq!(run("abcd", 1, "rX"), ("aXcd".into(), 1));
        assert_eq!(run("abcd", 1, "2rX"), ("aXXd".into(), 2));
        assert_eq!(run("abcd", 1, "9rX"), ("abcd".into(), 1));
        assert_eq!(run("abcd", 1, "r<esc>"), ("abcd".into(), 1));
    }

    #[test]
    fn a_stray_key_cancels_a_pending_operator() {
        let mut h = Harness::new("abc def", 0);
        h.keys("dz");
        assert_eq!(h.vim.status(), "-- NORMAL --");
        h.keys("w");
        assert_eq!(h.text, "abc def");
        assert_eq!(h.cursor(), 4);
        h.keys("dy");
        h.keys("<esc>");
        assert_eq!(h.text, "abc def");
    }

    #[test]
    fn status_shows_pending_keys() {
        let mut h = Harness::new("abc", 0);
        h.keys("2d3");
        assert_eq!(h.vim.status(), "-- NORMAL -- 2d3");
        h.keys("<esc>g");
        assert_eq!(h.vim.status(), "-- NORMAL -- g");
    }

    // --- Undo / redo ---

    #[test]
    fn undo_and_redo_are_commands_with_counts() {
        let mut h = Harness::new("abc", 0);
        h.keys("u3u<c-r>2<c-r>");
        assert_eq!(
            h.commands,
            vec![
                Command::Undo(1),
                Command::Undo(3),
                Command::Redo(1),
                Command::Redo(2)
            ]
        );
    }

    // --- Visual ---

    #[test]
    fn visual_mode_selects_characters() {
        let mut h = Harness::new("select foo from t", 7);
        h.keys("v");
        assert_eq!(h.mode(), Mode::Visual);
        assert_eq!(h.vim.status(), "-- VISUAL --");
        assert_eq!(h.selection, 7..8);
        h.keys("e");
        assert_eq!(h.selection, 7..10);
        h.keys("d");
        assert_eq!(h.text, "select  from t");
        assert_eq!(h.mode(), Mode::Normal);
        assert_eq!(h.cursor(), 7);
    }

    #[test]
    fn visual_mode_backwards_and_swap() {
        let mut h = Harness::new("abcdef", 3);
        h.keys("vhh");
        assert_eq!(h.selection, 1..4);
        assert!(h.reversed);
        h.keys("o");
        assert!(!h.reversed);
        h.keys("l");
        assert_eq!(h.selection, 1..5);
        h.keys("y");
        assert_eq!(h.mode(), Mode::Normal);
        assert_eq!(h.cursor(), 1);
        h.keys("$p");
        assert_eq!(h.text, "abcdefbcde");
    }

    #[test]
    fn visual_line_mode() {
        let mut h = Harness::new("one\ntwo\nthree", 5);
        h.keys("V");
        assert_eq!(h.vim.status(), "-- V-LINE --");
        assert_eq!(h.selection, 4..7);
        h.keys("j");
        assert_eq!(h.selection, 4..13);
        h.keys("d");
        assert_eq!(h.text, "one");
        assert_eq!(h.cursor(), 0);

        assert_eq!(run("one\ntwo\nthree", 0, "Vjc<esc>").0, "\nthree");
        assert_eq!(run("one\ntwo\nthree", 0, "VyGp").0, "one\ntwo\nthree\none");
    }

    #[test]
    fn visual_toggles_and_escape() {
        let mut h = Harness::new("abc\ndef", 1);
        h.keys("vV");
        assert_eq!(h.mode(), Mode::VisualLine);
        assert_eq!(h.selection, 0..3);
        h.keys("v");
        assert_eq!(h.mode(), Mode::Visual);
        h.keys("v");
        assert_eq!(h.mode(), Mode::Normal);
        h.keys("vl<esc>");
        assert_eq!(h.mode(), Mode::Normal);
        assert_eq!(h.selection, 2..2);
    }

    #[test]
    fn visual_counts_and_gg() {
        let mut h = Harness::new("a b c d\ne f", 0);
        h.keys("v2w");
        assert_eq!(h.selection, 0..5);
        h.keys("G");
        assert_eq!(h.selection, 0..9);
        h.keys("gg");
        assert_eq!(h.selection, 0..1);
    }

    #[test]
    fn visual_put_replaces_the_selection() {
        let mut h = Harness::new("foo bar", 0);
        h.keys("yew");
        assert_eq!(h.cursor(), 4);
        h.keys("vep");
        assert_eq!(h.text, "foo foo");
        assert_eq!(h.cursor(), 6);
        // The register now holds what was replaced.
        h.keys("0P");
        assert_eq!(h.text, "barfoo foo");
    }

    #[test]
    fn a_mouse_selection_ends_visual_mode() {
        let mut vim = Vim::new();
        let text = "abcdef";
        let out = vim.handle(Key::Char('v'), &Buffer::at(text, 0));
        assert_eq!(out.selection.unwrap().range, 0..1);
        assert_eq!(vim.mode(), Mode::Visual);
        // The editor now shows something else.
        let moved = Buffer {
            text,
            cursor: 4,
            selection: 4..4,
        };
        let out = vim.handle(Key::Char('l'), &moved);
        assert_eq!(vim.mode(), Mode::Normal);
        assert_eq!(out.selection.unwrap().range, 5..5);
    }

    // --- Ex commands ---

    #[test]
    fn ex_commands_map_to_workbench_commands() {
        let cases = [
            (":w<cr>", vec![Command::Save]),
            (":write<cr>", vec![Command::Save]),
            (":q<cr>", vec![Command::Close]),
            (":q!<cr>", vec![Command::Close]),
            (":wq<cr>", vec![Command::Save, Command::Close]),
            (":x<cr>", vec![Command::Save, Command::Close]),
            (":run<cr>", vec![Command::Run]),
            (":explain<cr>", vec![Command::Explain]),
            (": w <cr>", vec![Command::Save]),
        ];
        for (keys, expected) in cases {
            let mut h = Harness::new("select 1", 0);
            h.keys(keys);
            assert_eq!(h.commands, expected, "{keys}");
            assert_eq!(h.mode(), Mode::Normal, "{keys}");
            assert_eq!(h.text, "select 1", "{keys}");
        }
    }

    #[test]
    fn command_line_editing_and_status() {
        let mut h = Harness::new("a\nb\nc", 0);
        h.keys(":wx");
        assert_eq!(h.mode(), Mode::Command);
        assert_eq!(h.vim.status(), ":wx");
        h.keys("<bs>");
        assert_eq!(h.vim.status(), ":w");
        h.keys("<esc>");
        assert_eq!(h.mode(), Mode::Normal);
        assert!(h.commands.is_empty());
        h.keys(":<bs>");
        assert_eq!(h.mode(), Mode::Normal);
        h.keys(":3<cr>");
        assert_eq!(h.cursor(), 4);
        h.keys(":1<cr>");
        assert_eq!(h.cursor(), 0);
        h.keys(":$<cr>");
        assert_eq!(h.cursor(), 4);
    }

    #[test]
    fn unknown_ex_commands_report_an_error() {
        let mut h = Harness::new("a", 0);
        h.keys(":frobnicate<cr>");
        assert!(h.commands.is_empty());
        assert_eq!(h.vim.status(), "Not an editor command: frobnicate");
        h.keys("l");
        assert_eq!(h.vim.status(), "-- NORMAL --");
    }

    #[test]
    fn colon_from_visual_mode_opens_the_command_line() {
        let mut h = Harness::new("abc", 0);
        h.keys("vl:w<cr>");
        assert_eq!(h.commands, vec![Command::Save]);
        assert_eq!(h.mode(), Mode::Normal);
    }

    #[test]
    fn reset_returns_to_normal() {
        let mut vim = Vim::new();
        let _ = vim.handle(Key::Char('i'), &Buffer::at("", 0));
        assert_eq!(vim.mode(), Mode::Insert);
        vim.reset();
        assert_eq!(vim.mode(), Mode::Normal);
    }
}
