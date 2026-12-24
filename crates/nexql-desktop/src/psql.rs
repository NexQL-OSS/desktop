//! The embedded `psql` terminal: a real pseudo-terminal, so backslash commands,
//! line editing, history and password prompts behave as they do in a shell.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use nexql_conn::ConnectionParams;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::dba::{PgPassTempFile, libpq_env};

const SCROLLBACK_LINES: usize = 2000;

/// How long output may still arrive on Windows after the program has ended.
const LAST_OUTPUT: Duration = Duration::from_millis(300);

/// Questions of the program that a terminal answers.
#[derive(Default)]
struct Questions {
    /// Replies to "where is the cursor", not yet sent.
    replies: Vec<u8>,
}

impl vt100::Callbacks for Questions {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        _i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        if c == 'n' && i1.is_none() && params == [&[6][..]] {
            let (row, col) = screen.cursor_position();
            let reply = format!("\x1b[{};{}R", row + 1, col + 1);
            self.replies.extend_from_slice(reply.as_bytes());
        }
    }
}

/// A terminal always has at least one row and one column.
fn dimension(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

/// How the terminal should connect.
#[derive(Debug, Clone, Copy, Default)]
pub struct PsqlOptions {
    /// The connection goes through our SSH forwarder.
    pub tunneled: bool,
    /// Ask the server for read-only transactions. A user can switch this off
    /// from inside psql, so it guards against mistakes only.
    pub read_only: bool,
    /// Do not write typed SQL to `~/.psql_history`.
    pub no_history: bool,
}

pub fn psql_env(
    params: &ConnectionParams,
    options: PsqlOptions,
    pgpass: Option<&std::path::Path>,
) -> Vec<(String, String)> {
    let mut env = libpq_env(params, options.tunneled, pgpass);
    env.push(("TERM".into(), "xterm-256color".into()));
    if options.read_only {
        env.push((
            "PGOPTIONS".into(),
            "-c default_transaction_read_only=on".into(),
        ));
    }
    if options.no_history {
        env.push(("PSQL_HISTORY".into(), "/dev/null".into()));
    }
    env
}

/// Bytes a terminal sends for a key press, or `None` when the key sends nothing.
pub fn encode_key(key: &str, typed: Option<&str>, ctrl: bool, alt: bool) -> Option<Vec<u8>> {
    let sequence: Option<&[u8]> = match key {
        "enter" => Some(b"\r"),
        "backspace" => Some(b"\x7f"),
        "tab" => Some(b"\t"),
        "escape" => Some(b"\x1b"),
        "up" => Some(b"\x1b[A"),
        "down" => Some(b"\x1b[B"),
        "right" => Some(b"\x1b[C"),
        "left" => Some(b"\x1b[D"),
        "home" => Some(b"\x1b[H"),
        "end" => Some(b"\x1b[F"),
        "delete" => Some(b"\x1b[3~"),
        "pageup" => Some(b"\x1b[5~"),
        "pagedown" => Some(b"\x1b[6~"),
        _ => None,
    };
    if let Some(sequence) = sequence {
        return Some(sequence.to_vec());
    }
    if ctrl {
        let mut chars = key.chars();
        return match (chars.next(), chars.next()) {
            (Some(c), None) if c.is_ascii_alphabetic() => {
                Some(vec![c.to_ascii_lowercase() as u8 - b'a' + 1])
            }
            _ => None,
        };
    }
    let text = match typed {
        Some(text) => text,
        None if key == "space" => " ",
        None => return None,
    };
    let mut out = Vec::new();
    if alt {
        out.push(0x1b);
    }
    out.extend_from_slice(text.as_bytes());
    Some(out)
}

pub struct PsqlTerminal {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    parser: vt100::Parser<Questions>,
    output: mpsc::Receiver<Vec<u8>>,
    exited: bool,
    /// Windows only: when the program was seen to have ended.
    ended: Option<Instant>,
    _pgpass: Option<PgPassTempFile>,
}

/// The `psql` to run: the Settings tools folder, then NexQL's downloaded
/// tools, then `PATH` (see [`crate::pg_tools::resolve_tool`]).
pub fn psql_program(user_dir: Option<&Path>, data_dir: &Path) -> Result<PathBuf, String> {
    crate::pg_tools::resolve_tool("psql", user_dir, data_dir, None)
        .map(|r| r.binary)
        .ok_or_else(|| {
            "psql was not found. Download the PostgreSQL client tools, or set their folder in Settings."
                .to_string()
        })
}

impl PsqlTerminal {
    /// Starts `program` (the `psql` that [`crate::pg_tools::resolve_tool`]
    /// found) against `params`.
    pub fn spawn(
        program: &Path,
        params: &ConnectionParams,
        options: PsqlOptions,
        rows: u16,
        cols: u16,
    ) -> Result<Self, String> {
        let pgpass = PgPassTempFile::create(params).map_err(|e| e.to_string())?;
        let env = psql_env(params, options, pgpass.as_ref().map(|p| p.path()));
        Self::spawn_program(
            program.as_os_str(),
            &["--no-psqlrc"],
            &env,
            rows,
            cols,
            pgpass,
        )
    }

    /// A terminal that stays running without a server.
    #[cfg(all(test, unix))]
    pub(crate) fn idle_for_test() -> Self {
        Self::spawn_program(OsStr::new("cat"), &[], &[], 24, 80, None).expect("spawn cat")
    }

    fn spawn_program(
        program: &OsStr,
        args: &[&str],
        env: &[(String, String)],
        rows: u16,
        cols: u16,
        pgpass: Option<PgPassTempFile>,
    ) -> Result<Self, String> {
        let pty = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("open terminal: {e}"))?;
        let mut command = CommandBuilder::new(program);
        command.args(args);
        // A password inherited from our environment must not leak into psql.
        command.env_remove("PGPASSWORD");
        for (key, value) in env {
            command.env(key, value);
        }
        let child = pty
            .slave
            .spawn_command(command)
            .map_err(|e| format!("start {}: {e}", program.to_string_lossy()))?;
        drop(pty.slave);
        let mut reader = pty
            .master
            .try_clone_reader()
            .map_err(|e| format!("read terminal: {e}"))?;
        let writer = pty
            .master
            .take_writer()
            .map_err(|e| format!("write terminal: {e}"))?;

        let (tx, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });

        Ok(Self {
            master: pty.master,
            writer,
            child,
            parser: vt100::Parser::new_with_callbacks(
                dimension(rows),
                dimension(cols),
                SCROLLBACK_LINES,
                Questions::default(),
            ),
            output,
            exited: false,
            ended: None,
            _pgpass: pgpass,
        })
    }

    /// Applies pending output to the screen. Returns true when it changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        loop {
            match self.output.try_recv() {
                Ok(bytes) => {
                    self.parser.process(&bytes);
                    // Windows shows nothing at all until it has this answer.
                    let replies = std::mem::take(&mut self.parser.callbacks_mut().replies);
                    if !replies.is_empty() {
                        let _ = self
                            .writer
                            .write_all(&replies)
                            .and_then(|()| self.writer.flush());
                    }
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    changed |= self.notice_exit_on_windows();
                    break;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    changed |= !self.exited;
                    self.exited = true;
                    break;
                }
            }
        }
        changed
    }

    /// Windows keeps the output open after the program has ended, so its end
    /// has to be asked for. Returns true when the terminal is now over.
    fn notice_exit_on_windows(&mut self) -> bool {
        if !cfg!(windows) || self.exited {
            return false;
        }
        match self.ended {
            None => {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    self.ended = Some(Instant::now());
                }
            }
            Some(at) => self.exited = at.elapsed() > LAST_OUTPUT,
        }
        self.exited
    }

    pub fn is_running(&self) -> bool {
        !self.exited
    }

    pub fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        // Typing jumps back to the live screen.
        self.parser.screen_mut().set_scrollback(0);
        self.writer
            .write_all(bytes)
            .and_then(|()| self.writer.flush())
            .map_err(|e| format!("psql is no longer running: {e}"))
    }

    /// Scrolls back (`lines > 0`) or forward through earlier output.
    pub fn scroll(&mut self, lines: i32) {
        let current = self.parser.screen().scrollback();
        let next = current.saturating_add_signed(lines as isize);
        self.parser.screen_mut().set_scrollback(next);
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let size = (dimension(rows), dimension(cols));
        if self.parser.screen().size() == size {
            return;
        }
        self.parser.screen_mut().set_size(size.0, size.1);
        let _ = self.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
    }

    /// The visible screen, one string per row, with a block marking the cursor.
    pub fn lines(&self) -> Vec<String> {
        let screen = self.parser.screen();
        let (_, cols) = screen.size();
        let mut lines: Vec<String> = screen.rows(0, cols.get()).collect();
        let (row, col) = screen.cursor_position();
        if self.is_running()
            && screen.scrollback() == 0
            && let Some(line) = lines.get_mut(usize::from(row))
        {
            let mut chars: Vec<char> = line.chars().collect();
            let col = usize::from(col);
            if chars.len() <= col {
                chars.resize(col + 1, ' ');
            }
            if chars[col] == ' ' {
                chars[col] = '▏';
            }
            *line = chars.into_iter().collect();
        }
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }
}

impl Drop for PsqlTerminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Git's `sh` on Windows takes a while to start.
    const PATIENCE: Duration = Duration::from_secs(if cfg!(windows) { 30 } else { 5 });

    #[test]
    fn env_carries_tls_settings_and_never_the_password() {
        let params = ConnectionParams {
            host: Some("db.prod.internal".into()),
            port: Some(5432),
            dbname: Some("nexql_prod".into()),
            user: Some("svc".into()),
            password: Some("DO_NOT_EXPORT_ME".into()),
            sslmode: Some("verify-full".into()),
            sslrootcert: Some("/etc/ssl/rds.pem".into()),
            ..Default::default()
        };
        let env = psql_env(
            &params,
            PsqlOptions {
                tunneled: true,
                read_only: true,
                no_history: true,
            },
            None,
        );
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("PGSSLMODE"), Some("verify-full"));
        assert_eq!(get("PGSSLROOTCERT"), Some("/etc/ssl/rds.pem"));
        assert_eq!(get("PGHOST"), Some("db.prod.internal"));
        assert_eq!(get("PGHOSTADDR"), Some("127.0.0.1"));
        assert_eq!(get("PSQL_HISTORY"), Some("/dev/null"));
        assert!(get("PGOPTIONS").unwrap().contains("read_only=on"));
        assert!(!env.iter().any(|(_, v)| v == "DO_NOT_EXPORT_ME"));
    }

    #[test]
    fn keys_are_encoded_like_a_terminal() {
        assert_eq!(
            encode_key("enter", None, false, false),
            Some(b"\r".to_vec())
        );
        assert_eq!(encode_key("c", None, true, false), Some(vec![3]));
        assert_eq!(
            encode_key("a", Some("A"), false, false),
            Some(b"A".to_vec())
        );
        assert_eq!(
            encode_key("up", None, false, false),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(encode_key("shift", None, false, false), None);
    }

    #[test]
    fn psql_comes_from_the_tools_folder_then_the_downloaded_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) { "psql.exe" } else { "psql" };
        let data_dir = tmp.path().join("data");
        let managed = crate::pg_tools::managed_tools_root(&data_dir).join("18/bin");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(managed.join(name), b"").unwrap();
        assert_eq!(
            psql_program(None, &data_dir).unwrap(),
            managed.join(name),
            "the downloaded copy wins over PATH"
        );

        let user = tmp.path().join("user");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join(name), b"").unwrap();
        assert_eq!(
            psql_program(Some(&user), &data_dir).unwrap(),
            user.join(name)
        );
    }

    #[test]
    fn a_program_sees_a_real_terminal() {
        let mut term = PsqlTerminal::spawn_program(
            OsStr::new("sh"),
            &[
                "-c",
                "test -t 0 && echo IS_A_TTY; read line; echo got:$line",
            ],
            &[],
            24,
            80,
            None,
        )
        .unwrap();
        let wait_for = |term: &mut PsqlTerminal, needle: &str| {
            let deadline = Instant::now() + PATIENCE;
            loop {
                term.poll();
                if term.lines().iter().any(|l| l.contains(needle)) {
                    return;
                }
                assert!(Instant::now() < deadline, "{needle}: {:?}", term.lines());
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait_for(&mut term, "IS_A_TTY");
        term.send(b"hello\r").unwrap();
        wait_for(&mut term, "got:hello");
    }

    #[test]
    fn every_named_key_and_modifier_has_its_terminal_sequence() {
        let cases: &[(&str, &[u8])] = &[
            ("enter", b"\r"),
            ("backspace", b"\x7f"),
            ("tab", b"\t"),
            ("escape", b"\x1b"),
            ("up", b"\x1b[A"),
            ("down", b"\x1b[B"),
            ("right", b"\x1b[C"),
            ("left", b"\x1b[D"),
            ("home", b"\x1b[H"),
            ("end", b"\x1b[F"),
            ("delete", b"\x1b[3~"),
            ("pageup", b"\x1b[5~"),
            ("pagedown", b"\x1b[6~"),
        ];
        for (key, bytes) in cases {
            assert_eq!(
                encode_key(key, None, false, false).as_deref(),
                Some(*bytes),
                "{key}"
            );
        }
        // Control letters map to C0 codes, whatever their case.
        assert_eq!(encode_key("a", None, true, false), Some(vec![1]));
        assert_eq!(encode_key("Z", None, true, false), Some(vec![26]));
        // Control with anything that is not one letter sends nothing.
        assert_eq!(encode_key("1", None, true, false), None);
        assert_eq!(encode_key("ab", None, true, false), None);
        // Typed text, with an Alt prefix when asked.
        assert_eq!(
            encode_key("x", Some("é"), false, false),
            Some("é".as_bytes().to_vec())
        );
        assert_eq!(
            encode_key("x", Some("q"), false, true),
            Some(vec![0x1b, b'q'])
        );
        // Space types a space even without text; other unknown keys send nothing.
        assert_eq!(encode_key("space", None, false, false), Some(b" ".to_vec()));
        assert_eq!(encode_key("f13", None, false, false), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_asks_for_the_cursor_gets_an_answer() {
        let ask = "stty raw -echo; printf 'ab\\033[6n'; head -c 6 | tr '\\033' E; cat";
        let mut term =
            PsqlTerminal::spawn_program(OsStr::new("sh"), &["-c", ask], &[], 5, 40, None).unwrap();
        settle(&mut term, |t| {
            t.lines().iter().any(|l| l.contains("E[1;3R"))
        });
    }

    /// Polls the terminal until `done` holds, failing when it takes too long.
    fn settle(term: &mut PsqlTerminal, done: impl Fn(&PsqlTerminal) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !done(term) {
            term.poll();
            assert!(Instant::now() < deadline, "timed out: {:?}", term.lines());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_missing_program_is_reported_by_name() {
        let err = PsqlTerminal::spawn_program(
            OsStr::new("/nonexistent/nexql-psql"),
            &[],
            &[],
            24,
            80,
            None,
        )
        .err()
        .unwrap();
        assert!(err.starts_with("start /nonexistent/nexql-psql"), "{err}");
    }

    #[test]
    fn spawn_passes_the_connection_and_notices_when_psql_exits() {
        let params = ConnectionParams {
            host: Some("localhost".into()),
            dbname: Some("app".into()),
            ..Default::default()
        };
        let options = PsqlOptions {
            read_only: true,
            no_history: true,
            ..Default::default()
        };
        // `sh` rejects the `--no-psqlrc` argument and exits at once.
        let mut term = PsqlTerminal::spawn(Path::new("sh"), &params, options, 24, 80).unwrap();
        assert!(term.is_running());
        settle(&mut term, |t| !t.is_running());
    }

    #[test]
    fn scrolling_moves_back_through_output_and_typing_returns_to_live() {
        // Printed, not typed: the terminal echoes what is typed, so each row
        // would come twice, in no fixed order.
        let rows = "i=10; while [ $i -lt 40 ]; do echo \"row $i\"; i=$((i+1)); done; exec cat";
        let mut term =
            PsqlTerminal::spawn_program(OsStr::new("sh"), &["-c", rows], &[], 5, 40, None).unwrap();
        settle(&mut term, |t| {
            t.lines().iter().any(|l| l.contains("row 39"))
        });

        // The live screen marks the cursor with a bar.
        assert!(term.lines().iter().any(|l| l.contains('▏')));

        term.scroll(10);
        assert!(term.parser.screen().scrollback() > 0);
        let scrolled = term.lines();
        assert!(
            !scrolled.iter().any(|l| l.contains("row 39")),
            "{scrolled:?}"
        );
        assert!(
            !scrolled.iter().any(|l| l.contains('▏')),
            "no cursor while scrolled back"
        );

        // Scrolling forward past the newest output stops at the live screen.
        term.scroll(-1000);
        assert_eq!(term.parser.screen().scrollback(), 0);

        term.scroll(10);
        term.send(b"\r").unwrap();
        assert_eq!(
            term.parser.screen().scrollback(),
            0,
            "typing returns to live"
        );
    }

    fn screen_size(term: &PsqlTerminal) -> (u16, u16) {
        let (rows, cols) = term.parser.screen().size();
        (rows.get(), cols.get())
    }

    #[test]
    fn resize_changes_the_screen_and_clamps_to_one_cell() {
        let mut term =
            PsqlTerminal::spawn_program(OsStr::new("cat"), &[], &[], 24, 80, None).unwrap();
        term.resize(10, 40);
        assert_eq!(screen_size(&term), (10, 40));
        term.resize(0, 0);
        assert_eq!(screen_size(&term), (1, 1));
        // Same size again: nothing to do.
        term.resize(1, 1);
        assert_eq!(screen_size(&term), (1, 1));
    }
}
