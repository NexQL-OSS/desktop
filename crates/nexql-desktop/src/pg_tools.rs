//! On-demand PostgreSQL CLI tool resolver (`psql`, `pg_dump`, `pg_restore`,
//! `pg_dumpall`), major-version compatibility guard, and SHA-256 verification.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolSource {
    UserDir,
    CachedMajor(u32),
    SystemPath,
}

impl ToolSource {
    pub fn label(&self) -> String {
        match self {
            Self::UserDir => "user_dir".into(),
            Self::CachedMajor(m) => format!("cached_pg_{m}"),
            Self::SystemPath => "system_path".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTool {
    pub binary: PathBuf,
    pub source: ToolSource,
    pub version_line: Option<String>,
    pub major: Option<u32>,
}

/// Extracts PostgreSQL major version from `--version` banners such as
/// `pg_dump (PostgreSQL) 18.7` or `psql (PostgreSQL) 14.12 (Debian)`.
pub fn parse_pg_major_version(version_output: &str) -> Option<u32> {
    for tok in version_output.split_whitespace() {
        let trimmed = tok.trim_matches(|c: char| !c.is_ascii_digit() && c != '.');
        let mut parts = trimmed.split('.');
        let Some(first) = parts.next() else {
            continue;
        };
        if !first.is_empty()
            && first.chars().all(|c| c.is_ascii_digit())
            && parts
                .next()
                .is_some_and(|p| p.chars().all(|c| c.is_ascii_digit()))
            && let Ok(major) = first.parse::<u32>()
            && (9..=99).contains(&major)
        {
            return Some(major);
        }
    }
    None
}

/// PostgreSQL client backup/restore utilities require `tool_major >= server_major`.
pub fn check_tool_compatibility(tool_major: u32, server_major: u32) -> Result<(), String> {
    if tool_major < server_major {
        return Err(format!(
            "Client tool major version {tool_major} is older than server major version {server_major}; install or download PostgreSQL {server_major} tools."
        ));
    }
    Ok(())
}

/// The major of a server version string such as `"17.2"` or `"18.1 (Debian ...)"`.
pub fn server_major(version: &str) -> Option<u32> {
    version
        .split(|c: char| !c.is_ascii_digit())
        .find(|s| !s.is_empty())
        .and_then(|s| s.parse::<u32>().ok())
}

/// The `pg_tools_dir` setting as a folder, when set.
pub fn user_tools_dir(setting: Option<&str>) -> Option<PathBuf> {
    setting
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Checks `resolved` against an optional server version string (e.g. `"17.2"` or `"18.1 (Debian ...)"`).
pub fn ensure_tool_for_server(
    resolved: &ResolvedTool,
    server_version: Option<&str>,
) -> Result<(), String> {
    let Some(server_major) = server_version.and_then(server_major) else {
        return Ok(());
    };
    if let Some(tool_major) = resolved.major {
        check_tool_compatibility(tool_major, server_major)?;
    }
    Ok(())
}

/// The folder NexQL downloads client tools into: `<data_dir>/pg-tools`, one
/// `<major>/bin` per PostgreSQL major (see [`crate::pg_tools_fetch`]).
pub fn managed_tools_root(data_dir: &Path) -> PathBuf {
    data_dir.join("pg-tools")
}

/// Returns major versions cached under `<data_dir>/pg-tools/<major>/bin`, sorted descending.
pub fn cached_pg_tool_majors(data_dir: &Path) -> Vec<u32> {
    let root = managed_tools_root(data_dir);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut majors: Vec<u32> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let major = name.parse::<u32>().ok()?;
            entry.path().join("bin").is_dir().then_some(major)
        })
        .collect();
    majors.sort_unstable_by(|a, b| b.cmp(a));
    majors
}

fn exe_name(tool: &str) -> String {
    #[cfg(windows)]
    {
        if tool.ends_with(".exe") {
            tool.to_string()
        } else {
            format!("{tool}.exe")
        }
    }
    #[cfg(not(windows))]
    {
        tool.to_string()
    }
}

fn is_file(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
thread_local! {
    /// Stands in for `PATH` on this thread. Tests share one process, so they
    /// cannot change the real one.
    pub(crate) static TEST_PATH: std::cell::RefCell<Option<std::ffi::OsString>> =
        const { std::cell::RefCell::new(None) };
}

fn search_path() -> Option<std::ffi::OsString> {
    #[cfg(test)]
    if let Some(path) = TEST_PATH.with_borrow(Clone::clone) {
        return Some(path);
    }
    std::env::var_os("PATH")
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = search_path()?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn probe_version(binary: &Path) -> (Option<String>, Option<u32>) {
    match crate::win_console::hide_window(&mut Command::new(binary))
        .arg("--version")
        .output()
    {
        Ok(out) if out.status.success() => {
            let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let major = parse_pg_major_version(&line);
            (Some(line), major)
        }
        _ => (None, None),
    }
}

/// Resolves a PostgreSQL CLI binary in order:
/// 1. `user_dir/<tool>` (the `pg_tools_dir` setting)
/// 2. `<data_dir>/pg-tools/<major>/bin/<tool>`, downloaded by NexQL (highest
///    major `>= min_major` if specified; checked against its `SHA256SUMS`)
/// 3. System `PATH`
pub fn resolve_tool(
    tool_name: &str,
    user_dir: Option<&Path>,
    data_dir: &Path,
    min_major: Option<u32>,
) -> Option<ResolvedTool> {
    let bin_name = exe_name(tool_name);

    if let Some(dir) = user_dir {
        let cand = dir.join(&bin_name);
        if is_file(&cand) {
            let (version_line, major) = probe_version(&cand);
            return Some(ResolvedTool {
                binary: cand,
                source: ToolSource::UserDir,
                version_line,
                major,
            });
        }
    }

    for major in cached_pg_tool_majors(data_dir) {
        if min_major.is_some_and(|min| major < min) {
            continue;
        }
        let major_dir = managed_tools_root(data_dir).join(major.to_string());
        let cand = major_dir.join("bin").join(&bin_name);
        if is_file(&cand) && verify_manifest_if_present(&major_dir, &bin_name, &cand) {
            let (version_line, probed_major) = probe_version(&cand);
            return Some(ResolvedTool {
                binary: cand,
                source: ToolSource::CachedMajor(major),
                version_line,
                major: probed_major.or(Some(major)),
            });
        }
    }

    if let Some(cand) = find_in_path(&bin_name) {
        let (version_line, major) = probe_version(&cand);
        return Some(ResolvedTool {
            binary: cand,
            source: ToolSource::SystemPath,
            version_line,
            major,
        });
    }

    None
}

/// Checks `<major_dir>/SHA256SUMS` if present; returns `true` when absent or matching.
fn verify_manifest_if_present(major_dir: &Path, bin_name: &str, binary: &Path) -> bool {
    let manifest = major_dir.join("SHA256SUMS");
    let Ok(raw) = std::fs::read_to_string(manifest) else {
        return true;
    };
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let (Some(digest), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let file_name = Path::new(name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(name);
        if file_name == bin_name {
            return verify_sha256_file(binary, digest).unwrap_or(false);
        }
    }
    true
}

/// Streams `path` in 64 KiB chunks and verifies lowercase/uppercase hex SHA-256.
pub fn verify_sha256_file(path: &Path, expected_hex: &str) -> std::io::Result<bool> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual_hex: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(actual_hex.eq_ignore_ascii_case(expected_hex.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pg_major_version_from_standard_banners() {
        assert_eq!(parse_pg_major_version("psql (PostgreSQL) 18.7"), Some(18));
        assert_eq!(
            parse_pg_major_version("pg_dump (PostgreSQL) 17.2 (Debian 17.2-1.pgdg120+1)"),
            Some(17)
        );
        assert_eq!(parse_pg_major_version("not a version string"), None);
    }

    #[test]
    fn checks_tool_vs_server_major_compatibility() {
        assert!(check_tool_compatibility(18, 17).is_ok());
        assert!(check_tool_compatibility(17, 17).is_ok());
        assert!(check_tool_compatibility(15, 17).is_err());
    }

    #[test]
    fn resolves_user_dir_before_cached_major_before_path() {
        let name = exe_name("pg_dump");
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let cache_16 = data_dir.join("pg-tools/16/bin");
        let cache_18 = data_dir.join("pg-tools/18/bin");
        std::fs::create_dir_all(&cache_16).unwrap();
        std::fs::create_dir_all(&cache_18).unwrap();
        std::fs::write(cache_16.join(&name), b"").unwrap();
        std::fs::write(cache_18.join(&name), b"").unwrap();

        let from_cache = resolve_tool("pg_dump", None, &data_dir, None).unwrap();
        assert_eq!(from_cache.source, ToolSource::CachedMajor(18));
        assert_eq!(from_cache.binary, cache_18.join(&name));

        let user_dir = tmp.path().join("user_bin");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(user_dir.join(&name), b"").unwrap();
        let from_user = resolve_tool("pg_dump", Some(&user_dir), &data_dir, None).unwrap();
        assert_eq!(from_user.source, ToolSource::UserDir);
        assert_eq!(from_user.binary, user_dir.join(&name));
    }

    #[test]
    fn user_dir_then_managed_then_path_and_min_major_skips_old_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let cache_16 = managed_tools_root(&data_dir).join("16/bin");
        std::fs::create_dir_all(&cache_16).unwrap();
        let name = exe_name("pg_restore");
        std::fs::write(cache_16.join(&name), b"").unwrap();

        // A managed copy older than the server is passed over.
        let skipped = resolve_tool("pg_restore", None, &data_dir, Some(17));
        assert!(skipped.is_none_or(|r| r.source == ToolSource::SystemPath));

        // A user folder without the tool falls through to the managed copy.
        let empty_user = tmp.path().join("empty");
        std::fs::create_dir_all(&empty_user).unwrap();
        let managed = resolve_tool("pg_restore", Some(&empty_user), &data_dir, None).unwrap();
        assert_eq!(managed.source, ToolSource::CachedMajor(16));

        // A managed copy whose SHA256SUMS does not match is not used.
        std::fs::write(
            managed_tools_root(&data_dir).join("16/SHA256SUMS"),
            format!("{}  bin/{name}\n", "0".repeat(64)),
        )
        .unwrap();
        let tampered = resolve_tool("pg_restore", None, &data_dir, None);
        assert!(tampered.is_none_or(|r| r.source == ToolSource::SystemPath));
    }

    #[test]
    fn verifies_sha256_file_checksums() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("payload.bin");
        std::fs::write(&p, b"nexql").unwrap();
        let actual: String = Sha256::digest(b"nexql")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert!(verify_sha256_file(&p, &actual.to_ascii_uppercase()).unwrap());
        assert!(!verify_sha256_file(&p, "0000").unwrap());
    }
}
