//! Files opened from outside the app: a double click on a `.sql` file starts
//! the program with its path. The first start opens it in its own window. A
//! later one leaves the path in a folder the running app reads, and ends.
//!
//! `nexql://` links come the same way. They are kept as they were written until
//! the window parses them, and nothing in one is trusted: any web page can
//! hold one.

use std::fs::File;
use std::path::{Path, PathBuf};

use fs2::FileExt as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// The editor holds a file as one text, and open tabs are saved as you type.
const MAX_BYTES: u64 = 5 * 1024 * 1024;

pub fn is_notebook(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["pgsql", "pgquery", "nexql"].contains(&e.to_ascii_lowercase().as_str()))
}

const LINK_SCHEME: &str = "nexql://";
/// Longer than any real name needs.
const MAX_LINK_BYTES: usize = 2048;

/// The files and links named on the command line, files as full paths. Linux
/// desktops may pass files as `file://` addresses.
pub fn files_in(args: &[String]) -> Vec<PathBuf> {
    args.iter()
        .filter(|a| !a.starts_with('-'))
        .filter_map(|a| {
            if is_link(a) {
                return Some(PathBuf::from(a));
            }
            let path = match a.strip_prefix("file://") {
                Some(address) => PathBuf::from(percent_decoded(address)?),
                None => PathBuf::from(a),
            };
            path.is_file()
                .then(|| std::path::absolute(path).ok())
                .flatten()
        })
        .collect()
}

fn is_link(text: &str) -> bool {
    text.get(..LINK_SCHEME.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(LINK_SCHEME))
}

/// The link `path` stands for, when it is not a file.
pub fn link_in(path: &Path) -> Option<&str> {
    path.to_str().filter(|text| is_link(text))
}

/// `nexql://<connection>/<database>/object/<schema>/<name>`, the address
/// nexql-mcp gives a table or function. Names are percent-encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectLink {
    pub profile: String,
    pub database: String,
    pub schema: String,
    pub name: String,
}

impl ObjectLink {
    pub fn parse(link: &str) -> Option<Self> {
        if link.len() > MAX_LINK_BYTES || !is_link(link) {
            return None;
        }
        let parts: Vec<&str> = link[LINK_SCHEME.len()..].split('/').collect();
        let [profile, database, "object", schema, name] = parts[..] else {
            return None;
        };
        // Shown in a question, so it must not be able to disguise itself.
        let read = |part: &str| {
            percent_decoded(part).filter(|text| {
                !text.trim().is_empty() && !text.chars().any(|c| c.is_control() || reorders(c))
            })
        };
        Some(Self {
            profile: read(profile)?,
            database: read(database)?,
            schema: read(schema)?,
            name: read(name)?,
        })
    }
}

/// Characters that are invisible or change the direction of the text around
/// them.
fn reorders(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

fn percent_decoded(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            out.push((high * 16 + low) as u8);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

/// Where later starts leave files for the app that is already running.
pub struct Inbox {
    dir: PathBuf,
    lock_path: PathBuf,
    /// Held by the one running app that reads the inbox.
    lock: Option<File>,
}

impl Inbox {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("open-files"),
            lock_path: data_dir.join("open-files.lock"),
            lock: None,
        }
    }

    /// Whether this process reads the inbox. False only when another running
    /// app does.
    pub fn claim(&mut self) -> bool {
        if self.lock.is_some() {
            return true;
        }
        if let Some(parent) = self.lock_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let Ok(file) = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.lock_path)
        else {
            return true;
        };
        match file.try_lock_exclusive() {
            Ok(()) => {
                self.lock = Some(file);
                true
            }
            Err(e) => e.raw_os_error() != fs2::lock_contended_error().raw_os_error(),
        }
    }

    pub fn send(&self, files: &[PathBuf]) -> Result<(), String> {
        let text = serde_json::to_string(files).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let name = uuid::Uuid::new_v4().to_string();
        let part = self.dir.join(format!("{name}.part"));
        // Renamed when complete, so it is never read half written.
        std::fs::write(&part, text)
            .and_then(|()| std::fs::rename(&part, self.dir.join(format!("{name}.json"))))
            .map_err(|e| e.to_string())
    }

    /// Takes the files waiting to be opened. Takes over when the app that read
    /// the inbox before has ended.
    pub fn take(&mut self) -> Vec<PathBuf> {
        if !self.claim() || self.lock.is_none() {
            return Vec::new();
        }
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut files = Vec::new();
        for path in entries.flatten().map(|e| e.path()) {
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            // One that cannot be removed would open again on every look.
            if std::fs::remove_file(&path).is_ok() {
                files.extend(serde_json::from_str::<Vec<PathBuf>>(&text).unwrap_or_default());
            }
        }
        files
    }
}

/// The file behind an editor tab.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlFile {
    pub path: PathBuf,
    /// Hash of the text last read or written, to notice changes on either side.
    hash: String,
    /// Windows line ends, put back when saving. The editor uses `\n`.
    crlf: bool,
}

impl SqlFile {
    pub fn read(path: &Path) -> Result<(Self, String), String> {
        let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        if size > MAX_BYTES {
            return Err("it is larger than 5 MB. Run it with psql instead.".into());
        }
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let text = String::from_utf8(bytes)
            .map_err(|_| "it is not UTF-8 text. Save it as UTF-8 first.".to_string())?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let crlf = text.contains("\r\n");
        let text = text.replace("\r\n", "\n");
        let file = Self {
            path: path.to_path_buf(),
            hash: hash(&text),
            crlf,
        };
        Ok((file, text))
    }

    /// Whether `text` is what was last read or written.
    pub fn matches(&self, text: &str) -> bool {
        self.hash == hash(text)
    }

    /// Writes `text`. Returns false, and writes nothing, when another program
    /// changed the file since; the next save then replaces it.
    pub fn save(&mut self, text: &str) -> Result<bool, String> {
        if self.path.exists() {
            let (now, _) = Self::read(&self.path)?;
            if now.hash != self.hash && !now.matches(&text.replace("\r\n", "\n")) {
                self.hash = now.hash;
                return Ok(false);
            }
        }
        let text = text.replace("\r\n", "\n");
        let out = if self.crlf {
            text.replace('\n', "\r\n")
        } else {
            text.clone()
        };
        std::fs::write(&self.path, out).map_err(|e| e.to_string())?;
        self.hash = hash(&text);
        Ok(true)
    }
}

fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_existing_files_are_opened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("my report.sql");
        std::fs::write(&path, "select 1").unwrap();
        let plain = path.to_string_lossy().into_owned();
        let address = format!("file://{}", plain.replace(' ', "%20"));
        let args = ["--flag".into(), "missing.sql".into(), plain];
        assert_eq!(files_in(&args), vec![path.clone()]);
        if cfg!(unix) {
            assert_eq!(files_in(&[address]), vec![path]);
        }
    }

    #[test]
    fn links_are_passed_on_and_parsed() {
        let link = "nexql://prod/shop/object/public/orders".to_string();
        let found = files_in(&["--flag".into(), link.clone(), "missing.sql".into()]);
        assert_eq!(found, vec![PathBuf::from(&link)]);
        assert_eq!(link_in(&found[0]), Some(link.as_str()));
        assert_eq!(link_in(Path::new("/tmp/nexql.sql")), None);

        let parsed = ObjectLink::parse(&link).unwrap();
        assert_eq!(
            (parsed.profile.as_str(), parsed.database.as_str()),
            ("prod", "shop")
        );
        assert_eq!(
            (parsed.schema.as_str(), parsed.name.as_str()),
            ("public", "orders")
        );
        let odd = ObjectLink::parse("NexQL://my%20conn/db%2F1/object/public/caf%C3%A9").unwrap();
        assert_eq!(
            (odd.profile.as_str(), odd.database.as_str()),
            ("my conn", "db/1")
        );
        assert_eq!(odd.name, "café");
    }

    #[test]
    fn a_link_that_is_not_an_object_address_is_refused() {
        for bad in [
            "nexql://",
            "nexql://prod/shop",
            "nexql://prod/shop/manifest",
            "nexql://object/7/public/orders",
            "nexql://prod/shop/object/public",
            "nexql://prod/shop/object/public/orders/x",
            "nexql://prod/shop/query/public/orders",
            "nexql:///shop/object/public/orders",
            "nexql://prod/%20/object/public/orders",
            "nexql://prod/shop/object/public/a%0Ab",
            "nexql://prod/shop/object/public/a%E2%80%AEb",
            "nexql://prod/shop/object/public/%FF",
            "nexql://prod/shop/object/public/%2",
            "https://prod/shop/object/public/orders",
        ] {
            assert_eq!(ObjectLink::parse(bad), None, "{bad}");
        }
        let long = format!("nexql://prod/shop/object/public/{}", "a".repeat(3000));
        assert_eq!(ObjectLink::parse(&long), None);
    }

    #[test]
    fn a_second_start_hands_its_files_over() {
        let dir = tempfile::tempdir().unwrap();
        let (mut first, mut second) = (Inbox::new(dir.path()), Inbox::new(dir.path()));
        assert!(first.claim());
        assert!(!second.claim());
        let files = vec![PathBuf::from("/a b.sql"), PathBuf::from("/c.pgsql")];
        second.send(&files).unwrap();
        assert!(second.take().is_empty(), "the running app reads them");
        assert_eq!(first.take(), files);
        assert!(first.take().is_empty());
        drop(first);
        assert!(second.claim(), "the one left takes over");
    }

    #[test]
    fn saving_keeps_line_ends_and_other_programs_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sql");
        std::fs::write(&path, "select 1;\r\nselect 2;\r\n").unwrap();
        let (mut file, text) = SqlFile::read(&path).unwrap();
        assert_eq!(text, "select 1;\nselect 2;\n");
        assert_eq!(file.save("select 3;\n"), Ok(true));
        assert_eq!(std::fs::read(&path).unwrap(), b"select 3;\r\n");

        std::fs::write(&path, "theirs").unwrap();
        assert_eq!(file.save("mine"), Ok(false));
        assert_eq!(std::fs::read(&path).unwrap(), b"theirs");
        assert_eq!(file.save("mine"), Ok(true));
        assert_eq!(std::fs::read(&path).unwrap(), b"mine");
    }
}
