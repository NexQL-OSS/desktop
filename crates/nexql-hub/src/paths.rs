//! Where NexQL keeps its files (ADR-006), the same on every OS.
//!
//! The layout is `~/.config/nexql/` for settings and `~/.local/share/nexql/`
//! for data, with `~` resolved per platform. On Windows that is the user
//! profile (`%USERPROFILE%`), which is always writable; `HOME` is normally
//! not set there, so reading only `HOME` used to send every file to the
//! current directory (often `C:\Program Files\NexQL`, which needs elevation).

use std::path::{Path, PathBuf};

/// The user's home directory: `HOME` on Unix, `%USERPROFILE%` (or the known
/// folder) on Windows. `None` only when the OS cannot say.
pub fn home_dir() -> Option<PathBuf> {
    std::env::home_dir().filter(|p| !p.as_os_str().is_empty())
}

/// Home directory, or a per-user folder under the temp directory when the OS
/// gives none. Never the current directory: that can be the install folder.
fn home_or_fallback() -> PathBuf {
    home_dir().unwrap_or_else(|| std::env::temp_dir().join("nexql-home"))
}

fn config_path_in(home: &Path) -> PathBuf {
    let primary = home.join(".config/nexql/config.toml");
    if primary.exists() {
        return primary;
    }
    let legacy = home.join(".config/nexql-mcp/config.toml");
    if legacy.exists() {
        return legacy;
    }
    primary
}

/// `~/.config/nexql/config.toml`, or the older `~/.config/nexql-mcp/` file
/// when only that one exists.
pub fn nexql_config_path() -> PathBuf {
    config_path_in(&home_or_fallback())
}

/// `~/.local/share/nexql`.
pub fn nexql_data_dir() -> PathBuf {
    home_or_fallback().join(".local/share/nexql")
}

/// Name of the signed-in OS user (`USER` on Unix, `USERNAME` on Windows).
pub fn os_user() -> Option<String> {
    ["USER", "USERNAME", "LOGNAME"]
        .iter()
        .find_map(|key| std::env::var(key).ok().filter(|v| !v.is_empty()))
}

/// Replaces a leading `~/` (or `~\` on Windows) with `home`.
pub fn expand_home(path: &str, home: &Path) -> PathBuf {
    let rest = path
        .strip_prefix("~/")
        .or_else(|| cfg!(windows).then(|| path.strip_prefix("~\\")).flatten());
    match rest {
        Some(rest) => home.join(rest),
        None => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_path_prefers_nexql_then_legacy_then_default() {
        let home = tempfile::tempdir().unwrap();
        let primary = home.path().join(".config/nexql/config.toml");
        let legacy = home.path().join(".config/nexql-mcp/config.toml");

        assert_eq!(config_path_in(home.path()), primary);

        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "").unwrap();
        assert_eq!(config_path_in(home.path()), legacy);

        std::fs::create_dir_all(primary.parent().unwrap()).unwrap();
        std::fs::write(&primary, "").unwrap();
        assert_eq!(config_path_in(home.path()), primary);
    }

    #[test]
    fn paths_are_absolute_not_relative_to_the_working_directory() {
        // The bug: with no `HOME` (Windows) the paths became `./.config/...`.
        assert!(nexql_config_path().is_absolute());
        assert!(nexql_data_dir().is_absolute());
    }

    #[test]
    fn expand_home_replaces_only_a_leading_tilde() {
        let home = Path::new("/h");
        assert_eq!(expand_home("~/.ssh/id", home), Path::new("/h/.ssh/id"));
        assert_eq!(expand_home("/etc/key", home), Path::new("/etc/key"));
        assert_eq!(expand_home("a~/b", home), Path::new("a~/b"));
    }
}
