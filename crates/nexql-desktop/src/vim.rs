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
                // Vim has no Ctrl+Shift keys; the workbench does.
                _ if shift => Key::Passthrough,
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
    /// `f` `F` `t` `T`, waiting for the character to find.
    Find { forward: bool, till: bool },
    /// `"`, waiting for the register name.
    Register,
    /// `m`, waiting for the mark name.
    SetMark,
    /// `` ` `` (exact position) or `'` (line), waiting for the mark name.
    GotoMark { exact: bool },
    /// `i` or `a` after an operator or in Visual mode, waiting for the
    /// object (`w`, `"`, `(`, ...).
    TextObject { inner: bool },
}

impl Prefix {
    fn char(self) -> char {
        match self {
            Prefix::G => 'g',
            Prefix::Replace => 'r',
            Prefix::Find {
                forward: true,
                till: false,
            } => 'f',
            Prefix::Find {
                forward: false,
                till: false,
            } => 'F',
            Prefix::Find {
                forward: true,
                till: true,
            } => 't',
            Prefix::Find {
                forward: false,
                till: true,
            } => 'T',
            Prefix::Register => '"',
            Prefix::SetMark => 'm',
            Prefix::GotoMark { exact: true } => '`',
            Prefix::GotoMark { exact: false } => '\'',
            Prefix::TextObject { inner: true } => 'i',
            Prefix::TextObject { inner: false } => 'a',
        }
    }
}

/// The last `f` `F` `t` `T`, for `;` and `,`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Find {
    forward: bool,
    till: bool,
    ch: char,
}

/// The last search, for `n` and `N`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Search {
    pattern: String,
    forward: bool,
    /// `*` and `#` match whole words only.
    whole_word: bool,
}

/// What the command line after `:`, `/` or `?` is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommandLine {
    Ex,
    Search { forward: bool },
}

/// The keys of the last change, for `.`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Change {
    keys: Vec<Key>,
    /// The text typed in Insert mode, when the change entered it.
    inserted: Option<String>,
}

/// What Insert mode needs to know when it ends.
#[derive(Clone, Debug)]
struct InsertSession {
    /// The buffer when Insert mode started.
    before: String,
    /// `3i`: the typed text goes in this many times.
    count: usize,
    /// `o` / `O`: each repeat starts a new line with this (`\n` + indent).
    line_break: Option<String>,
    /// The Normal-mode keys that started the change, while recording.
    keys: Option<Vec<Key>>,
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
    /// `f` `F` `t` `T` on the current line. `repeat` is `;` / `,`, where `t`
    /// skips a match right next to the cursor.
    Find {
        forward: bool,
        till: bool,
        ch: char,
        repeat: bool,
    },
    /// `` `a `` (exact) or `'a` (first non-blank of the line).
    Mark {
        name: char,
        exact: bool,
    },
    /// `n` (same direction as the search) or `N` (`reverse`).
    SearchNext {
        reverse: bool,
    },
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
            | Motion::LastLine
            | Motion::Mark { exact: false, .. } => MotionKind::Linewise,
            Motion::WordEnd { .. } | Motion::LineEnd | Motion::Find { forward: true, .. } => {
                MotionKind::Inclusive
            }
            _ => MotionKind::Exclusive,
        }
    }

    fn is_vertical(self) -> bool {
        matches!(self, Motion::Up | Motion::Down)
    }
}

/// The contents of a register.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Register {
    text: String,
    linewise: bool,
}

/// A register name after `"`: `a`-`z`, `A`-`Z` (append), `"` (unnamed) or
/// `_` (black hole).
fn is_register_name(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '"' || c == '_'
}

fn letter_index(c: char) -> Option<usize> {
    c.is_ascii_alphabetic()
        .then(|| (c.to_ascii_lowercase() as u8 - b'a') as usize)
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
    /// The unnamed register.
    register: Register,
    /// Registers `a` to `z`.
    named: [Register; 26],
    /// The register chosen with `"x` for the next command.
    register_name: Option<char>,
    /// Set by the key being handled when it chose a register.
    keep_register: bool,
    /// Marks `a` to `z` as (line, character column).
    marks: [Option<(usize, usize)>; 26],
    last_find: Option<Find>,
    last_search: Option<Search>,
    command_line: String,
    command_kind: CommandLine,
    /// The mode a search returns to (Normal or Visual).
    command_return: Mode,
    /// Keys of the change being typed, from the first Normal-mode key.
    recording: Vec<Key>,
    /// The keys in `recording` started in Normal mode.
    recording_valid: bool,
    last_change: Option<Change>,
    insert: Option<InsertSession>,
    /// `3i` / `3o`: the count, kept until Insert mode starts.
    insert_count: usize,
    insert_line_break: Option<String>,
    /// Set while `.` feeds the last change back in.
    replaying: bool,
    /// Set by the key being handled when it was `.`.
    repeated: bool,
    /// Set by a Visual-mode operator: the Normal-mode keys that redo it on
    /// the same amount of text (`v3ld`), for `.`.
    visual_change: Option<Vec<Key>>,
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
            named: Default::default(),
            register_name: None,
            keep_register: false,
            marks: [None; 26],
            last_find: None,
            last_search: None,
            command_line: String::new(),
            command_kind: CommandLine::Ex,
            command_return: Mode::Normal,
            recording: Vec::new(),
            recording_valid: false,
            last_change: None,
            insert: None,
            insert_count: 1,
            insert_line_break: None,
            replaying: false,
            repeated: false,
            visual_change: None,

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

    /// Back to Normal mode with nothing pending. Registers, marks and the
    /// last change are kept.
    pub fn reset(&mut self) {
        self.mode = Mode::Normal;
        self.clear_pending();
        self.register_name = None;
        self.insert = None;
        self.command_line.clear();
        self.shown_selection = None;
        self.message = None;
    }

    /// The text for the status bar: the mode, the pending keys, the command
    /// line being typed or the last error.
    pub fn status(&self) -> String {
        if self.mode == Mode::Command {
            let lead = match self.command_kind {
                CommandLine::Ex => ':',
                CommandLine::Search { forward: true } => '/',
                CommandLine::Search { forward: false } => '?',
            };
            return format!("{lead}{}", self.command_line);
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
        if let Some(name) = self.register_name {
            keys.push('"');
            keys.push(name);
        }
        if let Some((op, count)) = self.operator {
            if let Some(n) = count {
                keys.push_str(&n.to_string());
            }
            keys.push(op.char());
        }
        if let Some(n) = self.count {
            keys.push_str(&n.to_string());
        }
        if let Some(prefix) = self.prefix {
            keys.push(prefix.char());
        }
        keys
    }

    /// Something typed in Normal mode still waits for more keys.
    /// In Normal mode with no keys pending, where Esc has nothing to undo.
    pub fn is_idle(&self) -> bool {
        self.mode == Mode::Normal && !self.has_pending() && self.command_line.is_empty()
    }

    fn has_pending(&self) -> bool {
        self.count.is_some()
            || self.operator.is_some()
            || self.prefix.is_some()
            || self.register_name.is_some()
            || self.mode == Mode::Command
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
        self.keep_register = false;
        self.repeated = false;
        self.visual_change = None;
        let start_mode = self.mode;
        if !self.replaying {
            match start_mode {
                Mode::Normal if !self.has_pending() => {
                    self.recording.clear();
                    self.recording_valid = true;
                }
                Mode::Visual | Mode::VisualLine => self.recording_valid = false,
                _ => {}
            }
            if start_mode != Mode::Insert {
                self.recording.push(key);
            }
        }
        let outcome = match self.mode {
            Mode::Insert => self.insert_key(key, buf.text, cursor),
            Mode::Command => self.command_key(key, buf.text, cursor),
            Mode::Normal => self.normal_key(key, buf.text, cursor),
            Mode::Visual | Mode::VisualLine => self.visual_key(key, buf.text),
        };
        if start_mode != Mode::Insert && self.mode == Mode::Insert {
            let before = match &outcome.edit {
                Some(edit) => splice(buf.text, &edit.range, &edit.text),
                None => buf.text.to_string(),
            };
            let keys = match self.visual_change.take() {
                Some(keys) if !self.replaying => Some(keys),
                _ => (!self.replaying && self.recording_valid).then(|| self.recording.clone()),
            };
            self.insert = Some(InsertSession {
                before,
                count: std::mem::replace(&mut self.insert_count, 1),
                line_break: self.insert_line_break.take(),
                keys,
            });
        } else if let Some(keys) = self.visual_change.take()
            && !self.replaying
            && self.mode == Mode::Normal
            && outcome.edit.is_some()
        {
            self.last_change = Some(Change {
                keys,
                inserted: None,
            });
        } else if !self.replaying
            && !self.repeated
            && self.recording_valid
            && start_mode != Mode::Insert
            && self.mode == Mode::Normal
            && !self.has_pending()
            && outcome.edit.is_some()
        {
            self.last_change = Some(Change {
                keys: self.recording.clone(),
                inserted: None,
            });
        }
        if !self.keep_register
            && self.count.is_none()
            && self.operator.is_none()
            && self.prefix.is_none()
            && self.mode != Mode::Command
        {
            self.register_name = None;
        }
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
                let mut edit = None;
                let mut end = cursor;
                if let Some(session) = self.insert.take() {
                    let typed = inserted_text(&session.before, text, cursor);
                    if session.count > 1 && !typed.is_empty() {
                        let unit = format!("{}{typed}", session.line_break.unwrap_or_default());
                        let more = unit.repeat(session.count - 1);
                        end = cursor + more.len();
                        edit = Some(Edit {
                            range: cursor..cursor,
                            text: more,
                        });
                    }
                    if let Some(keys) = session.keys {
                        self.last_change = Some(Change {
                            keys,
                            inserted: Some(typed),
                        });
                    }
                }
                let after = match &edit {
                    Some(e) => splice(text, &e.range, &e.text),
                    None => text.to_string(),
                };
                let at = if end > line_start(&after, end) {
                    prev_char(&after, end)
                } else {
                    end
                };
                Outcome {
                    // Escape still reaches the editor so it can close its
                    // completion menu.
                    consumed: key != Key::Escape,
                    edit,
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
            Key::Backspace if !self.command_line.is_empty() => {
                self.command_line.pop();
                Outcome::swallow()
            }
            Key::Backspace | Key::Escape | Key::Ctrl('[') | Key::Ctrl('c') => {
                self.command_line.clear();
                self.clear_pending();
                self.mode = self.command_return;
                if self.command_kind == CommandLine::Ex {
                    return if key == Key::Backspace {
                        Outcome::swallow()
                    } else {
                        Outcome::caret(clamp_normal(text, cursor))
                    };
                }
                if self.mode == Mode::Normal {
                    Outcome::caret(clamp_normal(text, cursor))
                } else {
                    self.visual_outcome(text)
                }
            }
            Key::Enter => {
                self.mode = self.command_return;
                let line = std::mem::take(&mut self.command_line);
                match self.command_kind {
                    CommandLine::Ex => self.run_ex(line.trim(), text, cursor),
                    CommandLine::Search { forward } => self.run_search(line, forward, text, cursor),
                }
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

    /// Opens the command line for `/` (`forward`) or `?`. A pending operator
    /// and count stay pending until Enter.
    fn start_search(&mut self, forward: bool) -> Outcome {
        self.command_return = self.mode;
        self.mode = Mode::Command;
        self.command_kind = CommandLine::Search { forward };
        self.command_line.clear();
        Outcome::swallow()
    }

    fn run_search(&mut self, pattern: String, forward: bool, text: &str, cursor: usize) -> Outcome {
        if !pattern.is_empty()
            && let Err(why) = compile_pattern(&pattern)
        {
            self.clear_pending();
            let first = why.lines().last().unwrap_or("").trim().to_string();
            self.message = Some(format!("E486: Invalid pattern: {pattern} ({first})"));
            return self.after_command(text, cursor);
        }
        if !pattern.is_empty() {
            self.last_search = Some(Search {
                pattern,
                forward,
                whole_word: false,
            });
        } else if let Some(last) = &mut self.last_search {
            // An empty pattern repeats the last one in the new direction.
            last.forward = forward;
        } else {
            self.clear_pending();
            self.message = Some("E35: No previous search pattern".into());
            return self.after_command(text, cursor);
        }
        let motion = Motion::SearchNext { reverse: false };
        if self.mode == Mode::Normal {
            self.motion(motion, text, clamp_normal(text, cursor))
        } else {
            self.visual_move(motion, text)
        }
    }

    /// Where the cursor or selection goes after a command line that did
    /// nothing.
    fn after_command(&mut self, text: &str, cursor: usize) -> Outcome {
        if self.mode == Mode::Normal {
            Outcome::caret(clamp_normal(text, cursor))
        } else {
            self.visual_outcome(text)
        }
    }

    /// `*` (`forward`) or `#`: searches for the whole word under or after
    /// the cursor.
    fn search_word(&mut self, forward: bool, text: &str, cursor: usize) -> Outcome {
        let Some(word) = keyword_at(text, cursor) else {
            self.clear_pending();
            self.message = Some("E348: No string under cursor".into());
            return Outcome::caret(cursor);
        };
        self.last_search = Some(Search {
            pattern: text[word.clone()].to_string(),
            forward,
            whole_word: true,
        });
        self.motion(Motion::SearchNext { reverse: false }, text, word.start)
    }

    /// `;` `,` `n` `N`: motions that repeat the last find or search.
    fn repeat_motion(&self, c: char) -> Option<Motion> {
        match c {
            ';' | ',' => self.last_find.map(|f| Motion::Find {
                forward: f.forward == (c == ';'),
                till: f.till,
                ch: f.ch,
                repeat: true,
            }),
            'n' | 'N' => self
                .last_search
                .as_ref()
                .map(|_| Motion::SearchNext { reverse: c == 'N' }),
            _ => None,
        }
    }

    // ----- Registers and marks -----------------------------------------

    /// Puts yanked or deleted text in the chosen register (`"a`, `"A`
    /// appends, `"_` discards) and in the unnamed one.
    fn store_register(&mut self, register: Register) {
        match self.register_name.take() {
            Some('_') => {}
            Some(c) if c.is_ascii_uppercase() => {
                let slot = &mut self.named[letter_index(c).unwrap_or(0)];
                if register.linewise && !slot.linewise && !slot.text.is_empty() {
                    slot.text.push('\n');
                }
                slot.linewise |= register.linewise;
                slot.text.push_str(&register.text);
                self.register = slot.clone();
            }
            Some(c) if c.is_ascii_lowercase() => {
                self.named[letter_index(c).unwrap_or(0)] = register.clone();
                self.register = register;
            }
            _ => self.register = register,
        }
    }

    /// The register to put from: the chosen one, else the unnamed one.
    fn read_register(&mut self) -> Register {
        match self.register_name.take() {
            Some('_') => Register::default(),
            Some(c) => match letter_index(c) {
                Some(i) => self.named[i].clone(),
                None => self.register.clone(),
            },
            None => self.register.clone(),
        }
    }

    fn mark_position(&self, name: char, exact: bool, text: &str) -> Option<usize> {
        let (line, col) = self.marks[letter_index(name)?]?;
        let start = line_start_of(text, line.min(line_count(text) - 1));
        Some(if exact {
            offset_for_column(text, start, col, true)
        } else {
            first_non_blank(text, start)
        })
    }

    // ----- Repeat -------------------------------------------------------

    /// `.`: feeds the keys of the last change back in, typing the same text
    /// in Insert mode, and returns the result as one edit. A count replaces
    /// the change's own count.
    fn repeat_change(&mut self, text: &str, cursor: usize) -> Outcome {
        let count = self.count.take();
        self.clear_pending();
        self.repeated = true;
        let Some(change) = self.last_change.clone() else {
            return Outcome::caret(cursor);
        };
        let keys = if matches!(change.keys.first(), Some(Key::Char('v' | 'V'))) {
            // A Visual change repeats on the same amount of text; a count
            // has nothing to replace.
            change.keys.clone()
        } else {
            with_count(&change.keys, count)
        };
        let mut sim = Simulated::new(text, cursor);
        self.replaying = true;
        for key in keys {
            let outcome = self.handle(key, &sim.buffer());
            sim.apply(&outcome);
        }
        if self.mode == Mode::Insert {
            if let Some(typed) = &change.inserted {
                sim.type_text(typed);
            }
            let outcome = self.handle(Key::Escape, &sim.buffer());
            sim.apply(&outcome);
        }
        self.replaying = false;
        self.repeated = true;
        if self.mode != Mode::Normal {
            self.mode = Mode::Normal;
            self.shown_selection = None;
        }
        self.clear_pending();
        let caret = clamp_normal(&sim.text, sim.cursor());
        let edit = diff_edit(text, &sim.text);
        Outcome {
            consumed: true,
            edit,
            selection: Some(Selection::caret(caret)),
            commands: Vec::new(),
        }
    }

    // ----- Normal -------------------------------------------------------

    fn normal_key(&mut self, key: Key, text: &str, raw_cursor: usize) -> Outcome {
        let cursor = clamp_normal(text, raw_cursor);

        if let Some(prefix) = self.prefix.take() {
            return match (prefix, key) {
                (Prefix::G, Key::Char('g')) => self.motion(Motion::FirstLine, text, cursor),
                (Prefix::Replace, Key::Char(c)) => self.replace_chars(c, text, cursor),
                (Prefix::Find { forward, till }, Key::Char(ch)) => {
                    self.last_find = Some(Find { forward, till, ch });
                    let motion = Motion::Find {
                        forward,
                        till,
                        ch,
                        repeat: false,
                    };
                    self.motion(motion, text, cursor)
                }
                (Prefix::Register, Key::Char(c)) if is_register_name(c) => {
                    self.register_name = Some(c);
                    self.keep_register = true;
                    Outcome::swallow()
                }
                (Prefix::SetMark, Key::Char(c)) if c.is_ascii_lowercase() => {
                    self.clear_pending();
                    if let Some(i) = letter_index(c) {
                        self.marks[i] = Some((line_index(text, cursor), column(text, cursor)));
                    }
                    Outcome::caret(cursor)
                }
                (Prefix::GotoMark { exact }, Key::Char(name)) => {
                    if self.mark_position(name, exact, text).is_none() {
                        self.clear_pending();
                        self.message = Some("E20: Mark not set".into());
                        return Outcome::caret(cursor);
                    }
                    self.motion(Motion::Mark { name, exact }, text, cursor)
                }
                (Prefix::TextObject { inner }, Key::Char(c)) => {
                    self.operate_text_object(inner, c, text, cursor)
                }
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
        if let Key::Char(c) = key
            && let Some(motion) = self.repeat_motion(c)
        {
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

        let prefix = match c {
            'g' => Some(Prefix::G),
            'f' | 'F' | 't' | 'T' => Some(Prefix::Find {
                forward: c.is_ascii_lowercase(),
                till: c.eq_ignore_ascii_case(&'t'),
            }),
            '`' | '\'' => Some(Prefix::GotoMark { exact: c == '`' }),
            'i' | 'a' if self.operator.is_some() => Some(Prefix::TextObject { inner: c == 'i' }),
            '"' if self.operator.is_none() && self.count.is_none() => Some(Prefix::Register),
            'm' if self.operator.is_none() => Some(Prefix::SetMark),
            _ => None,
        };
        if let Some(prefix) = prefix {
            self.prefix = Some(prefix);
            return Outcome::swallow();
        }
        match c {
            '/' | '?' => return self.start_search(c == '/'),
            '*' | '#' => return self.search_word(c == '*', text, cursor),
            _ => {}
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
            '.' => self.repeat_change(text, cursor),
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
                self.open_ex();
                Outcome::swallow()
            }
            _ => {
                self.clear_pending();
                Outcome::swallow()
            }
        }
    }

    fn open_ex(&mut self) {
        self.mode = Mode::Command;
        self.command_kind = CommandLine::Ex;
        self.command_return = Mode::Normal;
        self.command_line.clear();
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
        let target = self
            .motion_target(motion, text, cursor, count, true)
            .unwrap_or(cursor);
        Outcome::caret(clamp_normal(text, target))
    }

    /// Where `motion` lands from `from`, or `None` when it fails (no match,
    /// no mark). `normal` keeps a vertical motion off the end-of-line
    /// position.
    fn motion_target(
        &mut self,
        motion: Motion,
        text: &str,
        from: usize,
        count: Option<usize>,
        normal: bool,
    ) -> Option<usize> {
        let n = count.unwrap_or(1).max(1);
        if motion.is_vertical() {
            self.col_sticky = true;
        } else {
            self.want_col = None;
        }
        Some(match motion {
            Motion::Find {
                forward,
                till,
                ch,
                repeat,
            } => {
                // `;` after `t` must not stop on the match it is already
                // next to.
                let mut at = if till && repeat {
                    if forward {
                        next_char(text, from).min(line_end(text, from))
                    } else {
                        prev_char(text, from).max(line_start(text, from))
                    }
                } else {
                    from
                };
                for _ in 0..n {
                    at = find_in_line(text, at, forward, ch)?;
                }
                match (till, forward) {
                    (false, _) => at,
                    (true, true) => prev_char(text, at),
                    (true, false) => next_char(text, at),
                }
            }
            Motion::Mark { name, exact } => self.mark_position(name, exact, text)?,
            Motion::SearchNext { reverse } => {
                let search = self.last_search.clone()?;
                let forward = search.forward != reverse;
                let mut at = from;
                let mut wrapped = false;
                for _ in 0..n {
                    match search_from(text, at, &search.pattern, forward, search.whole_word) {
                        Some((found, wrap)) => {
                            at = found;
                            wrapped |= wrap;
                        }
                        None => {
                            self.message = Some(format!("Pattern not found: {}", search.pattern));
                            return None;
                        }
                    }
                }
                if wrapped {
                    self.message = Some(
                        if forward {
                            "search hit BOTTOM, continuing at TOP"
                        } else {
                            "search hit TOP, continuing at BOTTOM"
                        }
                        .into(),
                    );
                }
                at
            }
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
        })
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
            _ => match self.motion_target(motion, text, cursor, count, false) {
                Some(target) => target,
                None => return Outcome::caret(cursor),
            },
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

    /// `diw`, `ca(`, `yi"` and the like.
    fn operate_text_object(&mut self, inner: bool, c: char, text: &str, cursor: usize) -> Outcome {
        let Some((op, _)) = self.operator else {
            self.clear_pending();
            return Outcome::swallow();
        };
        let count = self.take_motion_count().unwrap_or(1);
        self.clear_pending();
        match text_object(text, cursor, inner, c, count) {
            Some(range) if !range.is_empty() || op == Operator::Change => {
                self.apply_chars(op, text, range)
            }
            _ => {
                self.register_name = None;
                Outcome::caret(cursor)
            }
        }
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
        self.store_register(Register {
            text: text[range.clone()].to_string(),
            linewise: false,
        });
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
        self.store_register(Register {
            text: lines,
            linewise: true,
        });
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

    /// Starts Insert mode at `at`. A count (`3i`) types the text that many
    /// times when Insert mode ends.
    fn enter_insert(&mut self, at: usize) -> Outcome {
        self.insert_count = self.take_count();
        self.clear_pending();
        self.mode = Mode::Insert;
        Outcome::caret(at)
    }

    fn open_line(&mut self, below: bool, text: &str, cursor: usize) -> Outcome {
        self.insert_count = self.take_count();
        self.clear_pending();
        self.mode = Mode::Insert;
        let start = line_start(text, cursor);
        let end = line_end(text, cursor);
        let indent = leading_whitespace(&text[start..end]).to_string();
        self.insert_line_break = Some(format!("\n{indent}"));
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
        let register = self.read_register();
        if register.text.is_empty() {
            return Outcome::caret(cursor);
        }
        let content = register.text.repeat(n);
        let (at, inserted, line_at) = if register.linewise {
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
        let caret = if register.linewise {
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
            return match (prefix, key) {
                (Prefix::G, Key::Char('g')) => self.visual_move(Motion::FirstLine, text),
                (Prefix::Find { forward, till }, Key::Char(ch)) => {
                    self.last_find = Some(Find { forward, till, ch });
                    let motion = Motion::Find {
                        forward,
                        till,
                        ch,
                        repeat: false,
                    };
                    self.visual_move(motion, text)
                }
                (Prefix::GotoMark { exact }, Key::Char(name)) => {
                    self.visual_move(Motion::Mark { name, exact }, text)
                }
                (Prefix::Register, Key::Char(c)) if is_register_name(c) => {
                    self.register_name = Some(c);
                    self.keep_register = true;
                    self.count = None;
                    self.visual_outcome(text)
                }
                (Prefix::TextObject { inner }, Key::Char(c)) => {
                    let count = self.take_count();
                    if let Some(range) = text_object(text, self.head, inner, c, count)
                        && !range.is_empty()
                    {
                        if self.mode == Mode::VisualLine {
                            self.mode = Mode::Visual;
                        }
                        self.anchor = range.start;
                        self.head = prev_char(text, range.end);
                    }
                    self.visual_outcome(text)
                }
                _ => {
                    self.count = None;
                    self.visual_outcome(text)
                }
            };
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
            return self.visual_move(motion, text);
        }
        if let Key::Char(c) = key
            && let Some(motion) = self.repeat_motion(c)
        {
            return self.visual_move(motion, text);
        }

        let Key::Char(c) = key else {
            if key == Key::Delete {
                return self.visual_operate(Operator::Delete, false, text);
            }
            return Outcome::swallow();
        };
        let prefix = match c {
            'g' => Some(Prefix::G),
            'f' | 'F' | 't' | 'T' => Some(Prefix::Find {
                forward: c.is_ascii_lowercase(),
                till: c.eq_ignore_ascii_case(&'t'),
            }),
            '`' | '\'' => Some(Prefix::GotoMark { exact: c == '`' }),
            'i' | 'a' => Some(Prefix::TextObject { inner: c == 'i' }),
            '"' => Some(Prefix::Register),
            _ => None,
        };
        if let Some(prefix) = prefix {
            self.prefix = Some(prefix);
            return Outcome::swallow();
        }
        if c == '/' || c == '?' {
            self.count = None;
            return self.start_search(c == '/');
        }
        self.count = None;
        match c {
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
                self.open_ex();
                Outcome::caret(clamp_normal(text, self.head))
            }
            _ => Outcome::swallow(),
        }
    }

    /// Moves the Visual-mode head by `motion`; a failed motion stays put.
    fn visual_move(&mut self, motion: Motion, text: &str) -> Outcome {
        let count = self.take_motion_count();
        if let Some(target) = self.motion_target(motion, text, self.head, count, true) {
            self.head = clamp_normal(text, target);
        }
        self.visual_outcome(text)
    }

    fn visual_operate(&mut self, op: Operator, force_lines: bool, text: &str) -> Outcome {
        let linewise = force_lines || self.mode == Mode::VisualLine;
        let (a, b) = (self.anchor.min(self.head), self.anchor.max(self.head));
        if op != Operator::Yank {
            self.visual_change = Some(visual_repeat_keys(text, a, b, linewise, op));
        }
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
        let register = self.read_register();
        let replacement = if linewise {
            register
                .text
                .strip_suffix('\n')
                .unwrap_or(&register.text)
                .to_string()
        } else {
            register.text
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

// ----- Repeat helpers ------------------------------------------------------

/// The text typed in one Insert session: what `after` (the buffer when
/// Insert mode ends, with the caret at `cursor`) has in place of `before`.
/// Text deleted with Backspace is not part of it.
fn inserted_text(before: &str, after: &str, cursor: usize) -> String {
    let cursor = cursor.min(after.len());
    let tail = &after[cursor..];
    if before.ends_with(tail) && after.is_char_boundary(cursor) {
        // Typing ends at the caret: compare what comes before it.
        let head_before = &before[..before.len() - tail.len()];
        let head_after = &after[..cursor];
        let common = common_prefix(head_before, head_after);
        return head_after[common..].to_string();
    }
    let prefix = common_prefix(before, after);
    let suffix = common_suffix(&before[prefix..], &after[prefix..]);
    after[prefix..after.len() - suffix].to_string()
}

fn common_prefix(a: &str, b: &str) -> usize {
    a.char_indices()
        .zip(b.chars())
        .find(|((_, x), y)| x != y)
        .map_or(a.len().min(b.len()), |((i, _), _)| i)
        .min(b.len())
}

fn common_suffix(a: &str, b: &str) -> usize {
    a.chars()
        .rev()
        .zip(b.chars().rev())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x.len_utf8())
        .sum()
}

/// One edit that turns `before` into `after`, or `None` when they match.
fn diff_edit(before: &str, after: &str) -> Option<Edit> {
    if before == after {
        return None;
    }
    let prefix = common_prefix(before, after);
    let suffix = common_suffix(&before[prefix..], &after[prefix..]);
    Some(Edit {
        range: prefix..before.len() - suffix,
        text: after[prefix..after.len() - suffix].to_string(),
    })
}

/// The keys of a change with the count typed before it replaced by `count`.
/// A register choice (`"a`) stays in front.
/// The Normal-mode keys that select the same amount of text as the Visual
/// selection `a..=b` from wherever the cursor is, then apply `op`: the same
/// number of lines for line selections; for a selection inside one line the
/// same number of characters; for several lines the same number of lines, and
/// in the last line the same number of characters (as Vim's `.` does).
fn visual_repeat_keys(text: &str, a: usize, b: usize, linewise: bool, op: Operator) -> Vec<Key> {
    let lines = line_index(text, b) - line_index(text, a);
    let mut keys = vec![Key::Char(if linewise { 'V' } else { 'v' })];
    if linewise {
        keys.extend(std::iter::repeat_n(Key::Char('j'), lines));
    } else if lines == 0 {
        let chars = text[a..next_char(text, b).min(text.len())].chars().count();
        keys.extend(std::iter::repeat_n(Key::Char('l'), chars.saturating_sub(1)));
    } else {
        let last = text[line_start(text, b)..next_char(text, b).min(text.len())]
            .chars()
            .count();
        keys.extend(std::iter::repeat_n(Key::Char('j'), lines));
        keys.push(Key::Char('0'));
        keys.extend(std::iter::repeat_n(Key::Char('l'), last.saturating_sub(1)));
    }
    keys.push(Key::Char(op.char()));
    keys
}

fn with_count(keys: &[Key], count: Option<usize>) -> Vec<Key> {
    let Some(count) = count else {
        return keys.to_vec();
    };
    let mut out = Vec::with_capacity(keys.len() + 6);
    let mut rest = keys;
    if let [Key::Char('"'), name, tail @ ..] = rest {
        out.extend([Key::Char('"'), *name]);
        rest = tail;
    }
    if let [Key::Char('1'..='9'), ..] = rest {
        let digits = rest
            .iter()
            .take_while(|k| matches!(k, Key::Char('0'..='9')))
            .count();
        rest = &rest[digits..];
    }
    out.extend(count.to_string().chars().map(Key::Char));
    out.extend_from_slice(rest);
    out
}

/// A copy of the buffer that `.` edits while it replays keys, applying
/// outcomes the way the editor does.
struct Simulated {
    text: String,
    selection: Range<usize>,
    reversed: bool,
}

impl Simulated {
    fn new(text: &str, cursor: usize) -> Self {
        Self {
            text: text.to_string(),
            selection: cursor..cursor,
            reversed: false,
        }
    }

    fn cursor(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    fn buffer(&self) -> Buffer<'_> {
        Buffer {
            text: &self.text,
            cursor: self.cursor(),
            selection: self.selection.clone(),
        }
    }

    fn apply(&mut self, outcome: &Outcome) {
        if let Some(edit) = &outcome.edit {
            self.text = splice(&self.text, &edit.range, &edit.text);
            let at = edit.range.start + edit.text.len();
            self.selection = at..at;
            self.reversed = false;
        }
        if let Some(sel) = &outcome.selection {
            self.selection = sel.range.clone();
            self.reversed = sel.reversed;
        }
    }

    fn type_text(&mut self, typed: &str) {
        let at = self.cursor();
        self.text.insert_str(at, typed);
        let at = at + typed.len();
        self.selection = at..at;
        self.reversed = false;
    }
}

// ----- Find and search -----------------------------------------------------

/// The next (`forward`) or previous `ch` on the line of `from`, not
/// counting `from` itself.
fn find_in_line(text: &str, from: usize, forward: bool, ch: char) -> Option<usize> {
    if forward {
        let start = next_char(text, from).min(line_end(text, from));
        let end = line_end(text, from);
        text[start..end].find(ch).map(|i| start + i)
    } else {
        let start = line_start(text, from);
        text[start..from].rfind(ch).map(|i| start + i)
    }
}

pub(crate) fn is_keyword(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The keyword under the cursor or, failing that, the next one on the line.
fn keyword_at(text: &str, at: usize) -> Option<Range<usize>> {
    let end = line_end(text, at);
    let mut start = at;
    while start < end && !char_at(text, start).is_some_and(is_keyword) {
        start = next_char(text, start);
    }
    if start >= end {
        return None;
    }
    while start > line_start(text, start)
        && char_at(text, prev_char(text, start)).is_some_and(is_keyword)
    {
        start = prev_char(text, start);
    }
    let mut stop = start;
    while char_at(text, stop).is_some_and(is_keyword) {
        stop = next_char(text, stop);
    }
    Some(start..stop)
}

/// The next match of `pattern` after `from` (or before it, backwards),
/// wrapping around the buffer. Returns the match and whether it wrapped.
/// The pattern is plain text, matched case-sensitively.
fn search_from(
    text: &str,
    from: usize,
    pattern: &str,
    forward: bool,
    whole_word: bool,
) -> Option<(usize, bool)> {
    if pattern.is_empty() {
        return None;
    }
    let matches: Vec<usize> = if whole_word {
        // `*` and `#` search for the word itself, not a pattern.
        text.match_indices(pattern)
            .map(|(i, _)| i)
            .filter(|&i| {
                !text[..i].chars().next_back().is_some_and(is_keyword)
                    && !text[i + pattern.len()..]
                        .chars()
                        .next()
                        .is_some_and(is_keyword)
            })
            .collect()
    } else {
        compile_pattern(pattern)
            .ok()?
            .find_iter(text)
            .map(|m| m.start())
            .collect()
    };
    if forward {
        matches
            .iter()
            .find(|&&i| i > from)
            .map(|&i| (i, false))
            .or_else(|| matches.first().map(|&i| (i, true)))
    } else {
        matches
            .iter()
            .rev()
            .find(|&&i| i < from)
            .map(|&i| (i, false))
            .or_else(|| matches.last().map(|&i| (i, true)))
    }
}

/// Translates a Vim search pattern (magic mode, or `\v` very magic) to the
/// `regex` crate's syntax and compiles it. Lines are separate for `^` and `$`;
/// `\c` ignores case. Not supported: back-references, `\{-}`, `\zs`, `\%`
/// atoms and look-around; those fail to compile and the search says so.
fn compile_pattern(pattern: &str) -> Result<regex::Regex, String> {
    let mut chars = pattern.chars().peekable();
    let mut very_magic = false;
    let mut ignore_case = false;
    let mut out = String::new();
    let mut first = true;
    let mut in_braces = false;
    let total = pattern.chars().count();
    let mut index = 0usize;
    while let Some(c) = chars.next() {
        index += 1;
        let last = index == total;
        let at_start = first;
        first = false;
        match c {
            '\\' => {
                let Some(n) = chars.next() else {
                    out.push_str("\\\\");
                    break;
                };
                index += 1;
                match n {
                    'v' if at_start => {
                        very_magic = true;
                        first = true;
                    }
                    'c' => ignore_case = true,
                    'C' => ignore_case = false,
                    '<' | '>' => out.push_str("\\b"),
                    'n' => out.push_str("\\n"),
                    't' => out.push_str("\\t"),
                    's' | 'S' | 'd' | 'D' | 'w' | 'W' => {
                        out.push('\\');
                        out.push(n);
                    }
                    'a' => out.push_str("[A-Za-z]"),
                    'l' => out.push_str("[a-z]"),
                    'u' => out.push_str("[A-Z]"),
                    'h' => out.push_str("[A-Za-z_]"),
                    '=' if !very_magic => out.push('?'),
                    '(' | ')' | '|' | '+' | '?' | '{' | '}' => {
                        if very_magic {
                            out.push_str(&regex::escape(&n.to_string()));
                        } else {
                            out.push(n);
                            if n == '{' {
                                in_braces = true;
                            }
                        }
                    }
                    other => out.push_str(&regex::escape(&other.to_string())),
                }
            }
            '{' if very_magic => {
                in_braces = true;
                out.push('{');
            }
            '}' if in_braces => {
                in_braces = false;
                out.push('}');
            }
            _ if in_braces => out.push(c),
            '(' | ')' | '|' | '+' | '?' | '{' | '}' => {
                if very_magic {
                    out.push(c);
                } else {
                    out.push_str(&regex::escape(&c.to_string()));
                }
            }
            '=' if very_magic => out.push('?'),
            '<' | '>' if very_magic => out.push_str("\\b"),
            '*' if at_start => out.push_str("\\*"),
            '^' if !at_start => out.push_str("\\^"),
            '$' if !last => out.push_str("\\$"),
            '[' => {
                // A bracket expression runs to its `]`; without one the `[`
                // is a plain character.
                let rest: String = chars.clone().collect();
                let body_start = usize::from(rest.starts_with('^'));
                match rest[body_start..].find(']') {
                    Some(close) => {
                        let upto = body_start + close + 1;
                        out.push('[');
                        let body: String =
                            chars.by_ref().take(rest[..upto].chars().count()).collect();
                        index += body.chars().count();
                        out.push_str(&body.replace('\\', "\\\\"));
                    }
                    None => out.push_str("\\["),
                }
            }
            _ => out.push(c),
        }
    }
    let source = format!("(?m){}{out}", if ignore_case { "(?i)" } else { "" });
    regex::RegexBuilder::new(&source)
        .size_limit(1 << 20)
        .build()
        .map_err(|e| e.to_string())
}

// ----- Text objects --------------------------------------------------------

/// The range of the text object `c` (`w`, `W`, a quote or a bracket) around
/// `at`: `inner` for `i`, else `a`.
fn text_object(text: &str, at: usize, inner: bool, c: char, count: usize) -> Option<Range<usize>> {
    let count = count.max(1);
    match c {
        'w' | 'W' => word_object(text, at, inner, c == 'W', count),
        '"' | '\'' | '`' => quote_object(text, at, inner, c),
        '(' | ')' | 'b' => bracket_object(text, at, inner, '(', ')', count),
        '[' | ']' => bracket_object(text, at, inner, '[', ']', count),
        '{' | '}' | 'B' => bracket_object(text, at, inner, '{', '}', count),
        '<' | '>' => bracket_object(text, at, inner, '<', '>', count),
        _ => None,
    }
}

/// The run of characters of one class around `at`, on its line.
fn class_run(text: &str, at: usize, big: bool) -> Range<usize> {
    let (start_line, end_line) = (line_start(text, at), line_end(text, at));
    let Some(c) = char_at(text, at).filter(|_| at < end_line) else {
        return at..at;
    };
    let class_of = class(c, big);
    let mut start = at;
    while start > start_line {
        let before = prev_char(text, start);
        if char_at(text, before).is_some_and(|b| class(b, big) == class_of) {
            start = before;
        } else {
            break;
        }
    }
    let mut end = next_char(text, at);
    while end < end_line && char_at(text, end).is_some_and(|n| class(n, big) == class_of) {
        end = next_char(text, end);
    }
    start..end
}

fn word_object(
    text: &str,
    at: usize,
    inner: bool,
    big: bool,
    count: usize,
) -> Option<Range<usize>> {
    let (start_line, end_line) = (line_start(text, at), line_end(text, at));
    if start_line == end_line {
        return None;
    }
    let at = at.min(prev_char(text, end_line));
    let blank_at = |i: usize| i < end_line && char_at(text, i).is_some_and(char::is_whitespace);
    let first = class_run(text, at, big);
    let (mut start, mut end) = (first.start, first.end);
    if inner {
        for _ in 1..count {
            if end >= end_line {
                break;
            }
            end = class_run(text, end, big).end;
        }
        return Some(start..end);
    }
    if blank_at(at) {
        // Blanks plus the word after them.
        for i in 0..count {
            if i > 0 && blank_at(end) {
                end = class_run(text, end, big).end;
            }
            if end < end_line {
                end = class_run(text, end, big).end;
            }
        }
        return Some(start..end);
    }
    for _ in 1..count {
        if blank_at(end) {
            end = class_run(text, end, big).end;
        }
        if end < end_line {
            end = class_run(text, end, big).end;
        }
    }
    if blank_at(end) {
        end = class_run(text, end, big).end;
    } else if start > start_line && blank_at(prev_char(text, start)) {
        start = class_run(text, prev_char(text, start), big).start;
    }
    Some(start..end)
}

/// Quotes pair up from the start of the line, as in Vim.
fn quote_object(text: &str, at: usize, inner: bool, quote: char) -> Option<Range<usize>> {
    let (start_line, end_line) = (line_start(text, at), line_end(text, at));
    let quotes: Vec<usize> = text[start_line..end_line]
        .match_indices(quote)
        .map(|(i, _)| start_line + i)
        .collect();
    let (open, close) = match quotes.iter().position(|&q| q == at) {
        Some(i) if i % 2 == 0 => (quotes[i], *quotes.get(i + 1)?),
        Some(i) => (quotes[i - 1], quotes[i]),
        None => {
            let pairs: Vec<(usize, usize)> = quotes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|[open, close]| (*open, *close))
                .collect();
            pairs
                .iter()
                .find(|(a, b)| *a < at && at < *b)
                .or_else(|| pairs.iter().find(|(a, _)| *a > at))
                .copied()?
        }
    };
    if inner {
        return Some(open + quote.len_utf8()..close);
    }
    let mut start = open;
    let mut end = close + quote.len_utf8();
    let blank = |i: usize| char_at(text, i).is_some_and(|c| c == ' ' || c == '\t');
    if end < end_line && blank(end) {
        while end < end_line && blank(end) {
            end = next_char(text, end);
        }
    } else {
        while start > start_line && blank(prev_char(text, start)) {
            start = prev_char(text, start);
        }
    }
    Some(start..end)
}

/// The nearest `open` before `pos` that is not closed before it.
fn unclosed_open_before(text: &str, pos: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    let mut at = pos;
    while at > 0 {
        at = prev_char(text, at);
        match char_at(text, at) {
            Some(c) if c == close => depth += 1,
            Some(c) if c == open => {
                if depth == 0 {
                    return Some(at);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

fn matching_close(text: &str, open_at: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    let mut at = next_char(text, open_at);
    while let Some(c) = char_at(text, at) {
        if c == open {
            depth += 1;
        } else if c == close {
            if depth == 0 {
                return Some(at);
            }
            depth -= 1;
        }
        at = next_char(text, at);
    }
    None
}

/// Brackets may span lines. `count` goes out that many levels.
fn bracket_object(
    text: &str,
    at: usize,
    inner: bool,
    open: char,
    close: char,
    count: usize,
) -> Option<Range<usize>> {
    let mut open_at = if char_at(text, at) == Some(open) {
        at
    } else {
        unclosed_open_before(text, at, open, close)?
    };
    for _ in 1..count {
        open_at = unclosed_open_before(text, open_at, open, close)?;
    }
    let close_at = matching_close(text, open_at, open, close)?;
    if !inner {
        return Some(open_at..close_at + close.len_utf8());
    }
    let mut start = open_at + open.len_utf8();
    let mut end = close_at;
    // `(` ending its line and `)` on a line of its own: the inner object is
    // the whole lines in between, as in Vim.
    if char_at(text, start) == Some('\n') {
        start += 1;
        let close_line = line_start(text, close_at);
        if close_line >= start && text[close_line..close_at].trim().is_empty() {
            end = close_line;
        }
    }
    Some(start..end.max(start))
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
                if key == Key::Backspace && self.cursor() > 0 {
                    let at = prev_char(&self.text, self.cursor());
                    self.text.remove(at);
                    self.selection = at..at;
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

    // --- Repeat ---

    #[test]
    fn dot_repeats_the_last_change() {
        assert_eq!(run("a b c d", 0, "dw."), ("c d".into(), 0));
        assert_eq!(run("abcdef", 0, "x.."), ("def".into(), 0));
        assert_eq!(run("abcdef", 0, "2x."), ("ef".into(), 0));
        // A count on `.` replaces the change's own count.
        assert_eq!(run("abcdefgh", 0, "2x3."), ("fgh".into(), 0));
        assert_eq!(
            run("one\ntwo\nthree\nfour", 0, "dd."),
            ("three\nfour".into(), 0)
        );
        assert_eq!(run("abc", 0, "rXll."), ("XbX".into(), 2));
        // Motions and yanks are not changes.
        assert_eq!(run("a b c d", 0, "dwwyw."), ("b d".into(), 2));
    }

    #[test]
    fn dot_repeats_inserted_text() {
        assert_eq!(run("a\nb", 0, "Ax<esc>j."), ("ax\nbx".into(), 4));
        assert_eq!(run("foo bar", 0, "cwbaz<esc>w."), ("baz baz".into(), 6));
        assert_eq!(run("one", 0, "oadd<esc>."), ("one\nadd\nadd".into(), 10));
        assert_eq!(run("x", 0, "ia<bs>b<esc>."), ("bbx".into(), 0));
        let mut h = Harness::new("a b", 0);
        h.keys("ciwfoo<esc>w.");
        assert_eq!(h.text, "foo foo");
        // One `.` is one edit, so one undo.
        let mut vim = Vim::new();
        let _ = vim.handle(Key::Char('x'), &Buffer::at("ab", 0));
        let out = vim.handle(Key::Char('.'), &Buffer::at("b", 0));
        assert_eq!(
            out.edit,
            Some(Edit {
                range: 0..1,
                text: String::new()
            })
        );
    }

    #[test]
    fn dot_repeats_a_visual_delete_on_the_same_number_of_characters() {
        assert_eq!(run("abcdefgh", 0, "vld.").0, "efgh");
        assert_eq!(run("abcdefgh", 0, "vlld").0, "defgh");
        assert_eq!(run("abcdefgh", 0, "vlld.").0, "gh");
        // A single character.
        assert_eq!(run("abcdef", 0, "vd.").0, "cdef");
        // `x` and the selection made backwards count the same.
        assert_eq!(run("abcdefgh", 3, "vhx0.").0, "efgh");
    }

    #[test]
    fn dot_repeats_a_visual_change_with_its_text() {
        assert_eq!(run("foo bar baz", 0, "vecX<esc>w.").0, "X X baz");
        // From another place, and again.
        assert_eq!(run("foo bar baz", 0, "vecX<esc>w.w.").0, "X X X");
        // A change with nothing typed deletes and still repeats.
        assert_eq!(run("abcdef", 0, "vlc<esc>.").0, "ef");
    }

    #[test]
    fn dot_repeats_a_linewise_visual_change() {
        assert_eq!(run("a\nb\nc\nd\ne", 0, "Vjd.").0, "e");
        assert_eq!(run("a\nb\nc\nd\ne", 0, "Vd.").0, "c\nd\ne");
        assert_eq!(run("a\nb\nc\nd", 0, "Vjcx<esc>j.").0, "x\nx");
        // `D` on a character selection works on whole lines, so `.` does too.
        assert_eq!(run("ab\ncd\nef\ngh", 1, "vD.").0, "ef\ngh");
    }

    #[test]
    fn dot_repeats_a_multi_line_visual_change_by_lines_and_last_line_width() {
        // `b` through the `f` of the second line: two lines, three characters in the last.
        let (text, _) = run("abc\ndef\nghi\njkl", 1, "vjld");
        assert_eq!(text, "a\nghi\njkl");
        // Repeated from `a`: `a\nghi` goes (the last line's first three characters).
        assert_eq!(run("abc\ndef\nghi\njkl", 1, "vjld.").0, "\njkl");
    }

    #[test]
    fn a_visual_yank_is_not_a_change_and_a_count_does_not_apply_to_a_visual_repeat() {
        // `vly` does not replace the `x` that `.` repeats.
        assert_eq!(run("abcdef", 0, "xvly.").0, "cdef");
        // A count before `.` leaves a Visual repeat as it was.
        assert_eq!(run("abcdefgh", 0, "vld3.").0, "efgh");
    }

    #[test]
    fn dot_with_nothing_to_repeat_does_nothing() {
        assert_eq!(run("abc", 1, "."), ("abc".into(), 1));
        // A Visual-mode change is repeated on the same amount of text.
        assert_eq!(run("abc", 1, "vd."), ("a".into(), 0));
    }

    #[test]
    fn counted_inserts_repeat_the_text() {
        assert_eq!(run("", 0, "3ihi<esc>"), ("hihihi".into(), 5));
        assert_eq!(run("x", 0, "2ab<esc>"), ("xbb".into(), 2));
        assert_eq!(run("x", 0, "2Ayz<esc>"), ("xyzyz".into(), 4));
        assert_eq!(run("  x", 2, "3o-<esc>"), ("  x\n  -\n  -\n  -".into(), 14));
        assert_eq!(run("x", 0, "2Oa<esc>"), ("a\na\nx".into(), 2));
        assert_eq!(run("x", 0, "3i<esc>"), ("x".into(), 0));
        // `.` types the text that many times again.
        assert_eq!(run("", 0, "2ia<esc>."), ("aaaa".into(), 2));
    }

    // --- Find ---

    #[test]
    fn find_motions_and_repeats() {
        let text = "select a, b, c from t";
        assert_eq!(run(text, 0, "f,").1, 8);
        assert_eq!(run(text, 0, "2f,").1, 11);
        assert_eq!(run(text, 0, "f,;").1, 11);
        assert_eq!(run(text, 0, "f,;,").1, 8);
        assert_eq!(run(text, 0, "t,").1, 7);
        // `;` after `t` skips the match it already stands next to.
        assert_eq!(run(text, 0, "t,;").1, 10);
        assert_eq!(run(text, 20, "F,").1, 11);
        assert_eq!(run(text, 20, "T,").1, 12);
        assert_eq!(run(text, 20, "T,;").1, 9);
        // No match: the cursor stays; finds never leave the line.
        assert_eq!(run("ab\nx", 0, "fx").1, 0);
        assert_eq!(run(text, 0, "fz").1, 0);
        assert_eq!(run(text, 0, ";").1, 0);
    }

    #[test]
    fn find_motions_with_operators() {
        let text = "select a, b from t";
        assert_eq!(run(text, 0, "df,"), (" b from t".into(), 0));
        assert_eq!(run(text, 0, "dt,"), (", b from t".into(), 0));
        assert_eq!(run(text, 10, "dF,"), ("select ab from t".into(), 8));
        assert_eq!(run(text, 0, "dfz"), (text.into(), 0));
        assert_eq!(run(text, 0, "ct,x<esc>").0, "x, b from t");
        assert_eq!(run("a,b,c,d", 0, "df,.").0, "c,d");
        let mut h = Harness::new("abc", 0);
        h.keys("dt");
        assert_eq!(h.vim.status(), "-- NORMAL -- dt");
    }

    // --- Text objects ---

    #[test]
    fn word_text_objects() {
        let text = "select foo.bar, baz";
        assert_eq!(run(text, 8, "diw"), ("select .bar, baz".into(), 7));
        assert_eq!(run(text, 8, "daw"), ("select.bar, baz".into(), 6));
        assert_eq!(run(text, 8, "diW"), ("select  baz".into(), 7));
        assert_eq!(run(text, 8, "daW"), ("select baz".into(), 7));
        // At the end of the line `aw` takes the blanks before the word.
        assert_eq!(run(text, 17, "daw"), ("select foo.bar,".into(), 14));
        // On blanks `aw` takes them and the next word.
        assert_eq!(run("a   b c", 2, "daw"), ("a c".into(), 1));
        assert_eq!(run("a b c d", 0, "d2aw"), ("c d".into(), 0));
        assert_eq!(run("a b c d", 0, "d3iw"), (" c d".into(), 0));
        assert_eq!(run("foo bar", 5, "ciwqux<esc>").0, "foo qux");
        assert_eq!(run("foo bar", 1, "yiwP").0, "foofoo bar");
        assert_eq!(run("", 0, "diw"), ("".into(), 0));
    }

    #[test]
    fn quote_text_objects() {
        let text = "where a = 'it' and b = \"Col\"";
        assert_eq!(run(text, 12, "di'").0, "where a = '' and b = \"Col\"");
        assert_eq!(run(text, 25, "di\"").0, "where a = 'it' and b = \"\"");
        assert_eq!(run(text, 25, "da\"").0, "where a = 'it' and b =");
        // Before the first quote: the first pair on the line.
        assert_eq!(run("x = 'a' y", 0, "ci'b<esc>").0, "x = 'b' y");
        assert_eq!(run("x = 'a' y", 4, "da'").0, "x = y");
        assert_eq!(run("no quotes", 0, "di'"), ("no quotes".into(), 0));
        assert_eq!(run("a `b` c", 3, "di`").0, "a `` c");
    }

    #[test]
    fn bracket_text_objects() {
        let text = "f(a, g(b), c)";
        assert_eq!(run(text, 7, "di(").0, "f(a, g(), c)");
        assert_eq!(run(text, 7, "da(").0, "f(a, g, c)");
        assert_eq!(run(text, 7, "d2i(").0, "f()");
        assert_eq!(run(text, 2, "dib").0, "f()");
        assert_eq!(run(text, 1, "di)").0, "f()");
        assert_eq!(run(text, 12, "dab").0, "f");
        assert_eq!(run("a[1] {x}", 2, "di[").0, "a[] {x}");
        assert_eq!(run("a[1] {x}", 6, "daB").0, "a[1] ");
        assert_eq!(run("a[1] {x}", 6, "ci}y<esc>").0, "a[1] {y}");
        assert_eq!(run("()", 0, "ci(x<esc>").0, "(x)");
        assert_eq!(run("no parens", 3, "di("), ("no parens".into(), 3));
        // Across lines, `i{` keeps the brackets on their own lines.
        assert_eq!(run("{\n    a\n}", 6, "di{").0, "{\n}");
        assert_eq!(
            run("f(\n  a,\n  b\n)", 5, "yi(P").0,
            "f(\n  a,\n  b\n  a,\n  b\n)"
        );
    }

    #[test]
    fn text_objects_in_visual_mode() {
        let mut h = Harness::new("select foo(a, b)", 11);
        h.keys("vi(");
        assert_eq!(h.selection, 11..15);
        h.keys("d");
        assert_eq!(h.text, "select foo()");
        let mut h = Harness::new("one two", 5);
        h.keys("vaw");
        assert_eq!(h.selection, 3..7);
        let mut h = Harness::new("x", 0);
        h.keys("vi");
        assert_eq!(h.vim.status(), "-- VISUAL -- i");
    }

    // --- Search ---

    #[test]
    fn search_forward_and_backward() {
        let text = "select id from t;\nselect name from t;";
        let mut h = Harness::new(text, 0);
        h.keys("/fro");
        assert_eq!(h.mode(), Mode::Command);
        assert_eq!(h.vim.status(), "/fro");
        h.keys("<cr>");
        assert_eq!(h.mode(), Mode::Normal);
        assert_eq!(h.cursor(), 10);
        h.keys("n");
        assert_eq!(h.cursor(), 30);
        h.keys("n");
        assert_eq!(h.cursor(), 10);
        assert_eq!(h.vim.status(), "search hit BOTTOM, continuing at TOP");
        h.keys("N");
        assert_eq!(h.cursor(), 30);
        h.keys("?select<cr>");
        assert_eq!(h.cursor(), 18);
        // `n` keeps the direction of `?`.
        h.keys("n");
        assert_eq!(h.cursor(), 0);
        h.keys("/nope<cr>");
        assert_eq!(h.cursor(), 0);
        assert_eq!(h.vim.status(), "Pattern not found: nope");
        // An empty pattern repeats the last one.
        h.keys("/<cr>");
        assert_eq!(h.cursor(), 0);
        let mut h = Harness::new(text, 0);
        h.keys("/from<esc>");
        assert_eq!(h.mode(), Mode::Normal);
        assert_eq!(h.cursor(), 0);
        h.keys("n");
        assert_eq!(h.cursor(), 0);
        h.keys("?x<bs><bs>");
        assert_eq!(h.mode(), Mode::Normal);
    }

    #[test]
    fn search_with_operators_and_counts() {
        let text = "a x b x c x";
        assert_eq!(run(text, 0, "d/b<cr>"), ("b x c x".into(), 0));
        assert_eq!(run(text, 0, "2/x<cr>").1, 6);
        assert_eq!(run(text, 0, "/x<cr>2n").1, 10);
        assert_eq!(run(text, 0, "d/zz<cr>"), (text.into(), 0));
        let mut h = Harness::new(text, 0);
        h.keys("v/c<cr>");
        assert_eq!(h.mode(), Mode::Visual);
        assert_eq!(h.selection, 0..9);
        h.keys("d");
        assert_eq!(h.text, " x");
    }

    #[test]
    fn search_patterns_are_regular_expressions() {
        // `.` matches any character.
        assert_eq!(run("x bad bid", 0, "/b.d<cr>").1, 2);
        assert_eq!(run("x bad bid", 0, "/b.d<cr>n").1, 6);
        // `\(` `\)` and `\|` group and alternate; bare `(`, `|` and `+` are plain text.
        assert_eq!(run("x bad bid bud", 0, r"/b\(i\|u\)d<cr>").1, 6);
        assert_eq!(run("xx a+b a+b", 0, "/a+b<cr>").1, 3);
        assert_eq!(run("x f(1) f(2)", 0, "/f(2)<cr>").1, 7);
        // `\+` and `\=` are the quantifiers.
        assert_eq!(run("x ab abbb", 2, r"/ab\+<cr>").1, 5);
        assert_eq!(run("x ac abc", 0, r"/ab\=c<cr>").1, 2);
        // `^` and `$` anchor lines.
        assert_eq!(run("foo\nbar\nbaz", 0, "/^ba<cr>").1, 4);
        assert_eq!(run("ab\ncd", 0, "/b$<cr>").1, 1);
        // `^` and `$` in the middle are plain characters.
        assert_eq!(run("x a^b a$b", 0, "/a$b<cr>").1, 6);
        // Word boundaries.
        // (`<lt>` is how the harness types `<`.)
        assert_eq!(run("cat concat cat", 0, r"/\<lt>cat\><cr>").1, 11);
        // Bracket expressions and character classes.
        assert_eq!(run("zz dx bx", 0, "/[a-c]x<cr>").1, 6);
        assert_eq!(run("a b12 c", 0, r"/\d\d<cr>").1, 3);
        assert_eq!(run("a b12 c", 0, r"/b\d\+<cr>").1, 2);
        // `\c` ignores case; otherwise case matters.
        assert_eq!(run("x Foo foo", 0, r"/\cFOO<cr>").1, 2);
        assert_eq!(run("x Foo foo", 0, "/foo<cr>").1, 6);
        // Very magic.
        assert_eq!(run("x ab abb", 2, r"/\vab+<cr>").1, 5);
        assert_eq!(run("x bad bid bud", 0, r"/\vb(i|u)d<cr>").1, 6);
        // Backward, `N` and `n`.
        assert_eq!(run("ab1 ab2 ab3", 9, "?ab[12]<cr>").1, 4);
        assert_eq!(run("ab1 ab2 ab3", 9, "?ab[12]<cr>n").1, 0);
        assert_eq!(run("ab1 ab2 ab3", 9, "?ab[12]<cr>N").1, 0);
        assert_eq!(run("ab1 ab2 ab3", 9, "?ab[1-3]<cr>N").1, 0);
        // With an operator and a count.
        assert_eq!(run("a1 b22 c333 d", 0, r"d/c\d\+<cr>").0, "c333 d");
        // Plain text still works, and `*` still matches whole words only.
        assert_eq!(run("foo foobar foo", 0, "*").1, 11);
    }

    #[test]
    fn an_invalid_search_pattern_says_so_and_changes_nothing() {
        let mut h = Harness::new("a (b) c", 0);
        h.keys(r"/\(<cr>");
        assert_eq!(h.cursor(), 0);
        assert!(
            h.vim.status().starts_with("E486: Invalid pattern"),
            "{}",
            h.vim.status()
        );
        assert_eq!(h.mode(), Mode::Normal);
        // The failed pattern was not remembered, so `n` has nothing to repeat.
        h.keys("n");
        assert_eq!(h.cursor(), 0);
        // A good search afterwards works.
        h.keys("/b<cr>");
        assert_eq!(h.cursor(), 3);
    }

    #[test]
    fn search_patterns_in_visual_mode_extend_the_selection() {
        let mut h = Harness::new("a b12 c", 0);
        h.keys(r"v/\d<cr>");
        assert_eq!(h.mode(), Mode::Visual);
        assert_eq!(h.selection, 0..4);
    }

    #[test]
    fn star_and_hash_search_the_word_under_the_cursor() {
        let text = "id, order_id, id + id_2, id";
        assert_eq!(run(text, 1, "*").1, 14);
        assert_eq!(run(text, 1, "**").1, 25);
        assert_eq!(run(text, 25, "#").1, 14);
        // From blanks it takes the next word on the line.
        assert_eq!(run(text, 3, "*").1, 4);
        assert_eq!(run("  ", 0, "*").1, 0);
        let mut h = Harness::new(text, 0);
        h.keys("*N");
        assert_eq!(h.cursor(), 0);
    }

    // --- Marks ---

    #[test]
    fn marks_jump_to_positions_and_lines() {
        let text = "one\n  two three\nfour";
        let mut h = Harness::new(text, 10);
        h.keys("magg");
        assert_eq!(h.cursor(), 0);
        h.keys("`a");
        assert_eq!(h.cursor(), 10);
        h.keys("gg'a");
        assert_eq!(h.cursor(), 6);
        h.keys("G`b");
        assert_eq!(h.cursor(), 16);
        assert_eq!(h.vim.status(), "E20: Mark not set");
        // With an operator: `'` is linewise, `` ` `` is exclusive.
        assert_eq!(run(text, 10, "maggd'a"), ("four".into(), 0));
        assert_eq!(run(text, 10, "ma0d`a"), ("one\nthree\nfour".into(), 4));
        let mut h = Harness::new(text, 0);
        h.keys("m");
        assert_eq!(h.vim.status(), "-- NORMAL -- m");
        h.keys("<esc>`");
        assert_eq!(h.vim.status(), "-- NORMAL -- `");
    }

    // --- Registers ---

    #[test]
    fn named_registers_hold_yanks_and_deletes() {
        let mut h = Harness::new("one two three", 0);
        h.keys("\"ayw");
        assert_eq!(h.vim.status(), "-- NORMAL --");
        h.keys("w\"bdw");
        assert_eq!(h.text, "one three");
        h.keys("$\"ap");
        assert_eq!(h.text, "one threeone ");
        h.keys("0\"bP");
        assert_eq!(h.text, "two one threeone ");
        // The unnamed register has the last delete.
        h.keys("$p");
        assert_eq!(h.text, "two one threeone two ");
    }

    #[test]
    fn uppercase_registers_append_and_black_hole_discards() {
        let mut h = Harness::new("a\nb\nc", 0);
        h.keys("\"ayyj\"AyyG\"ap");
        assert_eq!(h.text, "a\nb\nc\na\nb");
        let mut h = Harness::new("abc", 0);
        h.keys("yl\"_xp");
        assert_eq!(h.text, "bac");
        let mut h = Harness::new("ab", 0);
        h.keys("\"a");
        assert_eq!(h.vim.status(), "-- NORMAL -- \"a");
        h.keys("2");
        assert_eq!(h.vim.status(), "-- NORMAL -- \"a2");
        h.keys("<esc>");
        assert_eq!(h.vim.status(), "-- NORMAL --");
        h.keys("\"");
        assert_eq!(h.vim.status(), "-- NORMAL -- \"");
        // An unused register choice does not carry over.
        h.keys("cl");
        h.keys("yl\"cp");
        assert_eq!(h.text, "ab");
    }

    #[test]
    fn named_registers_in_visual_mode() {
        let mut h = Harness::new("foo bar", 0);
        h.keys("ve\"qy");
        h.keys("wve\"qp");
        assert_eq!(h.text, "foo foo");
        // The unnamed register now holds the replaced text.
        h.keys("0P");
        assert_eq!(h.text, "barfoo foo");
    }

    #[test]
    fn visual_operators_act_on_whole_lines_with_upper_case_keys() {
        let text = "one\ntwo\nthree";
        // Y yanks the lines and leaves the text alone.
        let mut h = Harness::new(text, 0);
        h.keys("vjY");
        assert_eq!(h.text, text);
        assert_eq!(h.mode(), Mode::Normal);

        let mut h = Harness::new(text, 0);
        h.keys("vjD");
        assert_eq!(h.text, "three");

        let mut h = Harness::new(text, 0);
        h.keys("vjX");
        assert_eq!(h.text, "three");

        let mut h = Harness::new(text, 0);
        h.keys("vjC");
        assert_eq!(h.mode(), Mode::Insert);
        assert!(h.text.ends_with("three"), "{:?}", h.text);
        assert!(!h.text.contains("two"));

        // S and R change lines too.
        let mut h = Harness::new(text, 0);
        h.keys("vjS");
        assert_eq!(h.mode(), Mode::Insert);
        assert!(!h.text.contains("one"));
    }

    #[test]
    fn visual_change_and_substitute_work_on_characters() {
        let mut h = Harness::new("abcdef", 1);
        h.keys("vls");
        assert_eq!(h.text, "adef");
        assert_eq!(h.mode(), Mode::Insert);

        let mut h = Harness::new("abcdef", 1);
        h.keys("vlc");
        assert_eq!(h.text, "adef");
        assert_eq!(h.mode(), Mode::Insert);
    }

    #[test]
    fn visual_o_swaps_the_ends_and_gg_reaches_the_first_line() {
        assert_eq!(run("abcdef", 0, "vllod").0, "def");

        // From the middle line, gg extends the selection to the top.
        assert_eq!(run("a\nb\nc", 2, "vggd").0, "\nc");
    }

    #[test]
    fn visual_counts_and_find_extend_the_selection() {
        assert_eq!(run("a\nb\nc\nd", 0, "v2jd").0, "\nd");
        assert_eq!(run("a,b,c", 0, "vf,d").0, "b,c");
        assert_eq!(run("a,b,c", 0, "v2f,d").0, "c");
    }

    #[test]
    fn visual_escape_delete_and_unknown_keys() {
        let mut h = Harness::new("abc", 0);
        h.keys("vz");
        assert_eq!(h.mode(), Mode::Visual, "an unknown key is swallowed");

        let mut h = Harness::new("abc", 0);
        h.keys("v");
        h.key(Key::Delete);
        assert_eq!(h.text, "bc");
        assert_eq!(h.mode(), Mode::Normal);

        let mut h = Harness::new("abc", 1);
        h.keys("v<c-c>");
        assert_eq!(h.mode(), Mode::Normal);
        assert_eq!(h.cursor(), 1);

        let mut h = Harness::new("abc", 0);
        h.keys("v<c-enter>");
        assert_eq!(h.mode(), Mode::Visual, "terminal keys pass through");
        assert!(h.passed.contains(&Key::Passthrough));
    }

    #[test]
    fn v_and_capital_v_switch_or_leave_visual_modes() {
        let mut h = Harness::new("abc\ndef", 0);
        h.keys("V");
        assert_eq!(h.mode(), Mode::VisualLine);
        h.keys("v");
        assert_eq!(h.mode(), Mode::Visual);
        h.keys("V");
        assert_eq!(h.mode(), Mode::VisualLine);
        h.keys("V");
        assert_eq!(h.mode(), Mode::Normal);
    }

    #[test]
    fn visual_line_paste_replaces_the_line_with_the_register() {
        let mut h = Harness::new("one\ntwo", 0);
        h.keys("yyj");
        h.keys("Vp");
        assert_eq!(h.text, "one\none");
        assert_eq!(h.mode(), Mode::Normal);
    }

    #[test]
    fn visual_colon_opens_the_command_line_and_names_modes() {
        let mut h = Harness::new("abc", 0);
        h.keys("v:");
        assert_eq!(h.mode(), Mode::Command);
        assert_eq!(h.vim.status(), ":");
        h.key(Key::Escape);
        assert_eq!(h.mode(), Mode::Normal);

        let labels: Vec<&str> = [
            Mode::Normal,
            Mode::Insert,
            Mode::Visual,
            Mode::VisualLine,
            Mode::Command,
        ]
        .iter()
        .map(|m| m.label())
        .collect();
        assert_eq!(labels, ["NORMAL", "INSERT", "VISUAL", "V-LINE", "COMMAND"]);
    }

    #[test]
    fn pending_prefixes_show_in_the_status_line() {
        let mut h = Harness::new("abc", 0);
        for (keys, shown) in [
            ("g", "g"),
            ("r", "r"),
            ("f", "f"),
            ("F", "F"),
            ("t", "t"),
            ("T", "T"),
            ("m", "m"),
            ("`", "`"),
            ("'", "'"),
            ("\"", "\""),
        ] {
            h.keys("<esc>");
            h.keys(keys);
            assert!(h.vim.status().contains(shown), "{keys}: {}", h.vim.status());
        }
        h.keys("<esc>");
        h.keys("di");
        assert!(h.vim.status().ends_with("di"), "{}", h.vim.status());
        h.keys("<esc>");
        h.keys("da");
        assert!(h.vim.status().ends_with("da"), "{}", h.vim.status());
    }

    #[test]
    fn keystrokes_map_modifiers_names_and_printable_text() {
        let k = Key::from_keystroke;
        // Alt and the platform key belong to the workbench.
        assert_eq!(k("a", None, false, true, false, false), Key::Passthrough);
        assert_eq!(k("a", None, false, false, false, true), Key::Passthrough);
        // Ctrl keys are case-insensitive; Ctrl+Shift is the workbench's.
        assert_eq!(k("K", None, true, false, false, false), Key::Ctrl('k'));
        assert_eq!(k("k", None, true, false, true, false), Key::Passthrough);
        assert_eq!(
            k("shift", None, true, false, false, false),
            Key::Passthrough
        );

        for (name, key) in [
            ("escape", Key::Escape),
            ("enter", Key::Enter),
            ("backspace", Key::Backspace),
            ("delete", Key::Delete),
            ("left", Key::Left),
            ("right", Key::Right),
            ("up", Key::Up),
            ("down", Key::Down),
            ("home", Key::Home),
            ("end", Key::End),
            ("space", Key::Char(' ')),
        ] {
            assert_eq!(k(name, None, false, false, false, false), key, "{name}");
        }
        for name in ["pageup", "shift", "capslock", "f12"] {
            assert_eq!(
                k(name, None, false, false, false, false),
                Key::Passthrough,
                "{name}"
            );
        }
        // Typed text wins over the key name; shift upper-cases a plain key.
        assert_eq!(
            k("x", Some("é"), false, false, false, false),
            Key::Char('é')
        );
        assert_eq!(
            k("q", Some("\n"), false, false, false, false),
            Key::Char('q')
        );
        assert_eq!(k("a", None, false, false, true, false), Key::Char('A'));
        assert_eq!(k("Dead", None, false, false, false, false), Key::Other);
    }

    #[test]
    fn navigation_keys_and_motion_letters_are_motions() {
        assert!(matches!(
            Motion::from_key(Key::Enter),
            Some(Motion::NextLineStart)
        ));
        assert!(matches!(
            Motion::from_key(Key::Home),
            Some(Motion::LineStart)
        ));
        assert!(matches!(Motion::from_key(Key::End), Some(Motion::LineEnd)));
        assert!(matches!(
            Motion::from_key(Key::Backspace),
            Some(Motion::Left)
        ));
        assert!(Motion::from_key(Key::Other).is_none());
        for c in ['+', 'W', 'B', 'E', '^', '$', 'G', ' '] {
            assert!(Motion::from_char(c).is_some(), "{c}");
        }
        assert!(Motion::from_char('z').is_none());

        // The same motions work from the keyboard.
        assert_eq!(run("one two\nthree", 0, "W").1, 4);
        assert_eq!(run("one two\nthree", 6, "B").1, 4);
        assert_eq!(run("one two", 0, "E").1, 2);
        assert_eq!(run("  one", 4, "^").1, 2);
        assert_eq!(run("ab\ncd", 0, "+").1, 3);
        assert_eq!(run("ab\ncd", 0, "G").1, 3);
        assert_eq!(run("ab cd", 0, "<right>").1, 1);
        let mut h = Harness::new("ab cd", 2);
        h.key(Key::Home);
        assert_eq!(h.cursor(), 0);
        let mut h = Harness::new("ab cd", 0);
        h.key(Key::End);
        assert_eq!(h.cursor(), 4);
    }
}
