//! Downloads PostgreSQL client tools (`psql`, `pg_dump`, `pg_restore`,
//! `pg_dumpall`) on first use, so they need not be installed or on `PATH`.
//!
//! The archive for this platform comes from a pinned manifest
//! (`pg_tools_manifest.toml`) of `{major, version, target, url, sha256}`.
//! Its SHA-256 is checked before anything in it is read; an archive whose
//! checksum is still a placeholder is never downloaded. Only the tools and the
//! shared libraries they load are unpacked, into a staging folder next to the
//! destination, which is then renamed to `<data_dir>/pg-tools/<major>` in one
//! step. [`crate::pg_tools::resolve_tool`] finds them there.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use http_body_util::BodyExt as _;
use serde::Deserialize;
use tokio::io::AsyncWriteExt as _;

use crate::pg_tools::{managed_tools_root, verify_sha256_file};

/// The tools NexQL runs.
pub const TOOLS: [&str; 4] = ["psql", "pg_dump", "pg_restore", "pg_dumpall"];

const MANIFEST_TOML: &str = include_str!("pg_tools_manifest.toml");
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 1024 * 1024 * 1024;
const PLACEHOLDER: &str = "PLACEHOLDER";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ToolArchive {
    pub major: u32,
    pub version: String,
    pub target: String,
    pub url: String,
    pub sha256: String,
}

#[derive(Deserialize)]
struct Manifest {
    archive: Vec<ToolArchive>,
}

/// The pinned archives.
pub fn manifest() -> Result<Vec<ToolArchive>, String> {
    parse_manifest(MANIFEST_TOML)
}

fn parse_manifest(text: &str) -> Result<Vec<ToolArchive>, String> {
    toml::from_str::<Manifest>(text)
        .map(|m| m.archive)
        .map_err(|e| format!("the pinned tools list is unreadable: {e}"))
}

/// The manifest target of this build, if NexQL has tools for it.
pub fn current_target() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-gnu"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("windows", "x86_64") => Some("x86_64-pc-windows-msvc"),
        _ => None,
    }
}

/// Picks the archive for `target`. With a server major, the same major is
/// preferred, else the closest newer one (`pg_dump` must be at least the
/// server's major). Without one, the newest pinned major.
pub fn select_archive(
    entries: &[ToolArchive],
    target: &str,
    server_major: Option<u32>,
) -> Result<ToolArchive, String> {
    let mut for_target: Vec<&ToolArchive> = entries.iter().filter(|a| a.target == target).collect();
    if for_target.is_empty() {
        return Err(format!(
            "NexQL has no PostgreSQL client tools to download for {target}. Install them and set the folder in Settings."
        ));
    }
    for_target.sort_by_key(|a| a.major);
    let picked = match server_major {
        Some(server) => for_target.iter().find(|a| a.major >= server).ok_or_else(|| {
            format!(
                "This NexQL release has no PostgreSQL {server} client tools to download; \
                 pg_dump must be version {server} or newer. Install them and set the folder in Settings."
            )
        })?,
        None => for_target.last().expect("not empty"),
    };
    Ok((*picked).clone())
}

/// Refuses a checksum that is a placeholder or not a SHA-256 hex digest, so
/// an unverified download is never trusted.
pub fn checksum_is_usable(sha256: &str) -> Result<(), String> {
    let s = sha256.trim();
    if s.eq_ignore_ascii_case(PLACEHOLDER) || s.is_empty() || s.bytes().all(|b| b == b'0') {
        return Err(
            "the checksum for this download has not been pinned yet, so NexQL will not download it. \
             Install the PostgreSQL client tools yourself and set the folder in Settings."
                .into(),
        );
    }
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("the pinned checksum is not a SHA-256 digest".into());
    }
    Ok(())
}

/// Downloads `archive` and installs it under `<data_dir>/pg-tools/<major>`.
/// Reports `(received, total)` bytes. Returns the `bin` folder.
pub async fn download_and_install(
    archive: ToolArchive,
    data_dir: PathBuf,
    mut progress: impl FnMut(u64, Option<u64>) + Send,
) -> Result<PathBuf, String> {
    checksum_is_usable(&archive.sha256)?;
    if !archive.url.starts_with("https://") {
        return Err("the pinned download address is not https".into());
    }
    let root = managed_tools_root(&data_dir);
    fs::create_dir_all(&root).map_err(|e| format!("cannot create {}: {e}", root.display()))?;
    let staging = tempfile::Builder::new()
        .prefix(".download-")
        .tempdir_in(&root)
        .map_err(|e| format!("cannot create a download folder: {e}"))?;
    let file = staging.path().join("tools.tar.gz");
    download_to(&archive.url, &file, &mut progress).await?;
    tokio::task::spawn_blocking(move || {
        let result = install_archive(&file, &archive, &root);
        drop(staging);
        result
    })
    .await
    .map_err(|e| format!("the install stopped: {e}"))?
}

async fn download_to(
    url: &str,
    path: &Path,
    progress: &mut (impl FnMut(u64, Option<u64>) + Send),
) -> Result<(), String> {
    let mut response = crate::updater::get(url).await?;
    let total = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if total.is_some_and(|t| t > MAX_DOWNLOAD_BYTES) {
        return Err("the download is larger than expected".into());
    }
    let mut out = tokio::fs::File::create(path)
        .await
        .map_err(|e| format!("cannot save the download: {e}"))?;
    let mut received = 0u64;
    progress(0, total);
    while let Some(frame) = response.body_mut().frame().await {
        let frame = frame.map_err(|e| format!("download interrupted: {e}"))?;
        if let Some(data) = frame.data_ref() {
            received += data.len() as u64;
            if received > MAX_DOWNLOAD_BYTES {
                return Err("the download is larger than expected".into());
            }
            out.write_all(data)
                .await
                .map_err(|e| format!("cannot save the download: {e}"))?;
            progress(received, total);
        }
    }
    out.flush()
        .await
        .map_err(|e| format!("cannot save the download: {e}"))?;
    Ok(())
}

/// Verifies `file` against the pinned checksum, then unpacks the tools into
/// `<root>/<major>`, replacing an earlier copy in one rename.
pub fn install_archive(file: &Path, archive: &ToolArchive, root: &Path) -> Result<PathBuf, String> {
    checksum_is_usable(&archive.sha256)?;
    let matches = verify_sha256_file(file, &archive.sha256)
        .map_err(|e| format!("cannot read the download: {e}"))?;
    if !matches {
        return Err(format!(
            "the downloaded PostgreSQL {} tools do not match their pinned checksum and were discarded",
            archive.version
        ));
    }

    let stage = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(root)
        .map_err(|e| format!("cannot create a staging folder: {e}"))?;
    let out = stage.path().join("out");
    fs::create_dir_all(&out).map_err(|e| format!("cannot create a staging folder: {e}"))?;
    let gz = File::open(file).map_err(|e| format!("cannot read the download: {e}"))?;
    extract_tools(flate2::read::GzDecoder::new(gz), &out)?;

    let bin = out.join("bin");
    let missing: Vec<&str> = TOOLS
        .iter()
        .copied()
        .filter(|t| !bin.join(exe_name(t)).is_file())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "the download does not contain {}",
            missing.join(", ")
        ));
    }
    write_sums(&out)?;

    let target = root.join(archive.major.to_string());
    let old = stage.path().join("old");
    let had_old = target.exists();
    if had_old {
        fs::rename(&target, &old)
            .map_err(|e| format!("cannot replace {}: {e}", target.display()))?;
    }
    if let Err(e) = fs::rename(&out, &target) {
        if had_old {
            let _ = fs::rename(&old, &target);
        }
        return Err(format!("cannot install into {}: {e}", target.display()));
    }
    Ok(target.join("bin"))
}

fn exe_name(tool: &str) -> String {
    if cfg!(windows) {
        format!("{tool}.exe")
    } else {
        tool.to_string()
    }
}

/// Writes `SHA256SUMS` for the tools, which the resolver checks before use.
fn write_sums(out: &Path) -> Result<(), String> {
    let mut sums = String::new();
    for tool in TOOLS {
        let name = exe_name(tool);
        let path = out.join("bin").join(&name);
        let digest = sha256_hex(&path).map_err(|e| format!("cannot read {name}: {e}"))?;
        sums.push_str(&format!("{digest}  bin/{name}\n"));
    }
    fs::write(out.join("SHA256SUMS"), sums).map_err(|e| format!("cannot write SHA256SUMS: {e}"))
}

fn sha256_hex(path: &Path) -> io::Result<String> {
    use sha2::{Digest as _, Sha256};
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
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// An archive path made only of plain names. Absolute paths, drive prefixes
/// and `..` are refused (zip-slip).
fn safe_entry_path(raw: &Path) -> Result<PathBuf, String> {
    let mut clean = PathBuf::new();
    for part in raw.components() {
        match part {
            Component::Normal(name) => clean.push(name),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "the download has an unsafe path ({}) and was refused",
                    raw.display()
                ));
            }
        }
    }
    Ok(clean)
}

/// Where an archive entry goes under the output folder, or `None` when it is
/// not needed. Archives may wrap everything in one top folder.
fn wanted_path(clean: &Path) -> Option<PathBuf> {
    let parts: Vec<&str> = clean.iter().filter_map(|p| p.to_str()).collect();
    let rel = match parts.as_slice() {
        [dir, rest @ ..] if *dir == "bin" || *dir == "lib" => std::iter::once(*dir)
            .chain(rest.iter().copied())
            .collect::<Vec<_>>(),
        [_top, rest @ ..] => rest.to_vec(),
        [] => return None,
    };
    match rel.as_slice() {
        ["bin", file] => {
            let lower = file.to_ascii_lowercase();
            let tool = lower.strip_suffix(".exe").unwrap_or(&lower);
            (TOOLS.contains(&tool) || lower.ends_with(".dll")).then(|| Path::new("bin").join(file))
        }
        ["lib", file] => {
            (file.contains(".so") || file.ends_with(".dylib")).then(|| Path::new("lib").join(file))
        }
        _ => None,
    }
}

/// Unpacks the needed entries of a tar stream into `out`. Any entry with an
/// unsafe path fails the whole archive.
fn extract_tools(reader: impl Read, out: &Path) -> Result<(), String> {
    let mut archive = tar::Archive::new(reader);
    let mut unpacked = 0u64;
    let entries = archive
        .entries()
        .map_err(|e| format!("the download is not a valid archive: {e}"))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("the download is damaged: {e}"))?;
        let raw = entry
            .path()
            .map_err(|e| format!("the download is damaged: {e}"))?
            .into_owned();
        let clean = safe_entry_path(&raw)?;
        let kind = entry.header().entry_type();
        let Some(rel) = wanted_path(&clean) else {
            continue;
        };
        let dest = out.join(&rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("cannot unpack: {e}"))?;
        }
        if kind.is_symlink() {
            let link = entry
                .link_name()
                .map_err(|e| format!("the download is damaged: {e}"))?
                .ok_or("the download has a link without a target")?
                .into_owned();
            // Library aliases (libpq.so.5 -> libpq.so.5.17) point at a
            // sibling; anything else could reach outside the folder.
            if link.components().count() != 1
                || !matches!(link.components().next(), Some(Component::Normal(_)))
            {
                return Err(format!(
                    "the download has an unsafe link ({} -> {}) and was refused",
                    raw.display(),
                    link.display()
                ));
            }
            make_symlink(&link, &dest)?;
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        unpacked += entry.header().size().unwrap_or(0);
        if unpacked > MAX_UNPACKED_BYTES {
            return Err("the download unpacks to more than expected".into());
        }
        let mut file = File::create(&dest).map_err(|e| format!("cannot unpack: {e}"))?;
        io::copy(&mut entry, &mut file).map_err(|e| format!("cannot unpack: {e}"))?;
        drop(file);
        set_mode(&dest, rel.starts_with("bin"))?;
    }
    Ok(())
}

#[cfg(unix)]
fn make_symlink(target: &Path, dest: &Path) -> Result<(), String> {
    let _ = fs::remove_file(dest);
    std::os::unix::fs::symlink(target, dest).map_err(|e| format!("cannot unpack: {e}"))
}

#[cfg(not(unix))]
fn make_symlink(_target: &Path, _dest: &Path) -> Result<(), String> {
    // Windows builds keep their DLLs next to the tools; no links needed.
    Ok(())
}

#[cfg(unix)]
fn set_mode(path: &Path, executable: bool) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = if executable { 0o755 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|e| format!("cannot unpack: {e}"))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _executable: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest as _, Sha256};

    fn entry(major: u32, target: &str) -> ToolArchive {
        ToolArchive {
            major,
            version: format!("{major}.1.0"),
            target: target.into(),
            url: format!("https://example.invalid/{major}-{target}.tar.gz"),
            sha256: "a".repeat(64),
        }
    }

    fn hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// A gzipped tar of `(path, body)` files. Paths go into the header raw,
    /// so unsafe ones can be written.
    fn tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut builder = tar::Builder::new(gz);
        for (path, body) in files {
            let mut header = tar::Header::new_gnu();
            let name = &mut header.as_old_mut().name;
            name[..path.len()].copy_from_slice(path.as_bytes());
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            builder.append(&header, *body).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    fn tool_files(top: &str) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<(String, Vec<u8>)> = TOOLS
            .iter()
            .map(|t| (format!("{top}/bin/{}", exe_name(t)), t.as_bytes().to_vec()))
            .collect();
        files.push((format!("{top}/bin/postgres"), b"server".to_vec()));
        files.push((format!("{top}/lib/libpq.so.5"), b"lib".to_vec()));
        files.push((format!("{top}/share/huge.dat"), b"skip".to_vec()));
        files
    }

    fn write_archive(dir: &Path, files: &[(String, Vec<u8>)]) -> (PathBuf, String) {
        let refs: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(p, b)| (p.as_str(), b.as_slice()))
            .collect();
        let bytes = tar_gz(&refs);
        let path = dir.join("tools.tar.gz");
        fs::write(&path, &bytes).unwrap();
        (path, hex(&bytes))
    }

    #[test]
    fn the_pinned_manifest_parses_and_covers_every_release_platform() {
        let entries = manifest().unwrap();
        for target in [
            "x86_64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
            "x86_64-apple-darwin",
            "aarch64-apple-darwin",
            "x86_64-pc-windows-msvc",
        ] {
            let picked = select_archive(&entries, target, None).unwrap();
            assert!(picked.url.starts_with("https://"), "{}", picked.url);
            assert!(picked.url.contains(target));
        }
    }

    #[test]
    fn picks_the_server_major_then_the_closest_newer_then_the_newest() {
        let entries = vec![
            entry(17, "t"),
            entry(19, "t"),
            entry(18, "t"),
            entry(18, "u"),
        ];
        assert_eq!(select_archive(&entries, "t", Some(18)).unwrap().major, 18);
        assert_eq!(select_archive(&entries, "t", Some(14)).unwrap().major, 17);
        assert_eq!(select_archive(&entries, "t", None).unwrap().major, 19);
        assert!(select_archive(&entries, "t", Some(20)).is_err());
        assert!(select_archive(&entries, "nowhere", None).is_err());
    }

    #[test]
    fn placeholder_checksums_are_refused_before_any_download() {
        assert!(checksum_is_usable("PLACEHOLDER").is_err());
        assert!(checksum_is_usable("").is_err());
        assert!(checksum_is_usable(&"0".repeat(64)).is_err());
        assert!(checksum_is_usable("abc123").is_err());
        assert!(checksum_is_usable(&"Ab".repeat(32)).is_ok());

        let mut pinned = entry(18, "t");
        pinned.sha256 = PLACEHOLDER.into();
        let tmp = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let err = rt
            .block_on(download_and_install(
                pinned.clone(),
                tmp.path().into(),
                |_, _| {},
            ))
            .unwrap_err();
        assert!(err.contains("not been pinned"), "{err}");
        // Nothing was created: the refusal comes before the network or disk.
        assert!(!managed_tools_root(tmp.path()).exists());

        // Installing a local file with a placeholder is refused too.
        let (file, _) = write_archive(tmp.path(), &tool_files("pg"));
        assert!(install_archive(&file, &pinned, tmp.path()).is_err());
    }

    #[test]
    fn a_checksum_mismatch_is_refused_and_nothing_is_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let (file, _) = write_archive(tmp.path(), &tool_files("pg"));
        let root = tmp.path().join("pg-tools");
        fs::create_dir_all(&root).unwrap();
        let mut pinned = entry(18, "t");
        pinned.sha256 = "b".repeat(64);
        let err = install_archive(&file, &pinned, &root).unwrap_err();
        assert!(err.contains("do not match"), "{err}");
        assert!(!root.join("18").exists());
        // No staging folder is left behind.
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn installs_only_the_tools_and_libraries_then_the_resolver_finds_them() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let root = managed_tools_root(&data_dir);
        fs::create_dir_all(root.join("18/bin")).unwrap();
        fs::write(root.join("18/bin/stale"), b"old").unwrap();
        let (file, sha) = write_archive(tmp.path(), &tool_files("postgresql-18.1.0-t"));
        let mut pinned = entry(18, "t");
        pinned.sha256 = sha;

        let bin = install_archive(&file, &pinned, &root).unwrap();
        assert_eq!(bin, root.join("18/bin"));
        for tool in TOOLS {
            assert!(bin.join(exe_name(tool)).is_file(), "{tool}");
        }
        assert!(root.join("18/lib/libpq.so.5").is_file());
        assert!(!bin.join("postgres").exists());
        assert!(
            !bin.join("stale").exists(),
            "the old copy is replaced whole"
        );
        assert!(!root.join("18/share").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(bin.join("pg_dump"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111);
        }
        // Only the installed folder is left in the root.
        let names: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("18")]);

        let found = crate::pg_tools::resolve_tool("pg_dump", None, &data_dir, None).unwrap();
        assert_eq!(found.source, crate::pg_tools::ToolSource::CachedMajor(18));
        assert_eq!(found.binary, bin.join(exe_name("pg_dump")));
    }

    #[test]
    fn archive_paths_that_escape_the_folder_are_refused() {
        for evil in [
            "../bin/psql",
            "pg/../../bin/psql",
            "/etc/bin/psql",
            "pg/bin/../../../outside",
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let out = tmp.path().join("out");
            fs::create_dir_all(&out).unwrap();
            let bytes = tar_gz(&[("pg/bin/psql", b"ok"), (evil, b"evil")]);
            let err =
                extract_tools(flate2::read::GzDecoder::new(bytes.as_slice()), &out).unwrap_err();
            assert!(err.contains("unsafe path"), "{evil}: {err}");
            assert!(!tmp.path().join("bin").exists(), "{evil}");
            assert!(!tmp.path().join("outside").exists(), "{evil}");
        }
    }

    #[test]
    fn a_link_pointing_outside_is_refused() {
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut builder = tar::Builder::new(gz);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        builder
            .append_link(&mut header, "pg/lib/libpq.so.5", "../../../etc/passwd")
            .unwrap();
        let bytes = builder.into_inner().unwrap().finish().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let err =
            extract_tools(flate2::read::GzDecoder::new(bytes.as_slice()), tmp.path()).unwrap_err();
        assert!(err.contains("unsafe link"), "{err}");
    }

    fn tar_gz_with(
        build: impl FnOnce(&mut tar::Builder<flate2::write::GzEncoder<Vec<u8>>>),
    ) -> Vec<u8> {
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut builder = tar::Builder::new(gz);
        build(&mut builder);
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn broken_manifests_are_reported_not_panicked() {
        let err = parse_manifest("[[archive]\nmajor = ").unwrap_err();
        assert!(
            err.starts_with("the pinned tools list is unreadable"),
            "{err}"
        );
        let missing_field = parse_manifest("[[archive]]\nmajor = 18\n").unwrap_err();
        assert!(missing_field.contains("unreadable"), "{missing_field}");
        assert!(parse_manifest("archive = []").unwrap().is_empty());
    }

    #[test]
    fn current_target_names_a_triple_for_supported_platforms() {
        let target = current_target();
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("linux", "x86_64") => assert_eq!(target, Some("x86_64-unknown-linux-gnu")),
            ("linux", "aarch64") => assert_eq!(target, Some("aarch64-unknown-linux-gnu")),
            ("macos", "x86_64") => assert_eq!(target, Some("x86_64-apple-darwin")),
            ("macos", "aarch64") => assert_eq!(target, Some("aarch64-apple-darwin")),
            ("windows", "x86_64") => assert_eq!(target, Some("x86_64-pc-windows-msvc")),
            _ => assert_eq!(target, None),
        }
    }

    #[test]
    fn archive_entries_map_to_bin_and_lib_only() {
        assert_eq!(
            wanted_path(Path::new("pg/bin/PSQL.EXE")),
            Some(PathBuf::from("bin/PSQL.EXE"))
        );
        assert_eq!(
            wanted_path(Path::new("pg/bin/pg_dump.dll")),
            Some(PathBuf::from("bin/pg_dump.dll"))
        );
        assert_eq!(
            wanted_path(Path::new("bin/pg_restore")),
            Some(PathBuf::from("bin/pg_restore"))
        );
        assert_eq!(
            wanted_path(Path::new("pg/lib/libpq.dylib")),
            Some(PathBuf::from("lib/libpq.dylib"))
        );
        assert_eq!(
            wanted_path(Path::new("lib/libpq.so.5")),
            Some(PathBuf::from("lib/libpq.so.5"))
        );
        // Other tools, docs and folders are skipped.
        assert_eq!(wanted_path(Path::new("pg/bin/createdb")), None);
        assert_eq!(wanted_path(Path::new("pg/lib/readme.txt")), None);
        assert_eq!(wanted_path(Path::new("pg/share/psql.msg")), None);
        assert_eq!(wanted_path(Path::new("psql")), None);
        assert_eq!(wanted_path(Path::new("")), None);
        assert_eq!(wanted_path(Path::new("pg/bin/psql/deeper")), None);
    }

    #[test]
    fn current_dir_parts_are_dropped_from_entry_paths() {
        assert_eq!(
            safe_entry_path(Path::new("./pg/./bin/psql")).unwrap(),
            PathBuf::from("pg/bin/psql")
        );
        assert!(safe_entry_path(Path::new("/abs/psql")).is_err());
    }

    #[test]
    fn checksum_refusal_covers_whitespace_and_zero_digests() {
        assert!(checksum_is_usable("  PLACEHOLDER  ").is_err());
        assert!(checksum_is_usable("   ").is_err());
        let not_hex = format!("{}g", "a".repeat(63));
        let err = checksum_is_usable(&not_hex).unwrap_err();
        assert_eq!(err, "the pinned checksum is not a SHA-256 digest");
    }

    #[test]
    fn non_https_and_unreachable_downloads_fail_before_install() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut plain = entry(18, "t");
        plain.sha256 = "c".repeat(64);
        plain.url = "http://example.invalid/tools.tar.gz".into();
        let err = rt
            .block_on(download_and_install(
                plain.clone(),
                tmp.path().into(),
                |_, _| {},
            ))
            .unwrap_err();
        assert_eq!(err, "the pinned download address is not https");

        // A closed local port: the request fails, and the staging folder is removed.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        plain.url = format!("https://127.0.0.1:{port}/tools.tar.gz");
        let err = rt
            .block_on(download_and_install(plain, tmp.path().into(), |_, _| {}))
            .unwrap_err();
        assert!(err.starts_with("could not reach 127.0.0.1"), "{err}");
        let root = managed_tools_root(tmp.path());
        assert!(root.is_dir());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn install_reports_missing_local_files_and_missing_staging_root() {
        let tmp = tempfile::tempdir().unwrap();
        let pinned = entry(18, "t");
        let err =
            install_archive(&tmp.path().join("absent.tar.gz"), &pinned, tmp.path()).unwrap_err();
        assert!(err.starts_with("cannot read the download"), "{err}");

        let (file, sha) = write_archive(tmp.path(), &tool_files("pg"));
        let mut good = pinned;
        good.sha256 = sha;
        let no_root = tmp.path().join("no").join("such").join("root");
        let err = install_archive(&file, &good, &no_root).unwrap_err();
        assert!(err.starts_with("cannot create a staging folder"), "{err}");
    }

    #[test]
    fn an_archive_missing_a_tool_is_refused_and_named() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let files: Vec<(String, Vec<u8>)> = tool_files("pg")
            .into_iter()
            .filter(|(p, _)| {
                !["psql", "pg_restore"]
                    .iter()
                    .any(|t| p.ends_with(&format!("/{}", exe_name(t))))
            })
            .collect();
        let (file, sha) = write_archive(tmp.path(), &files);
        let mut pinned = entry(18, "t");
        pinned.sha256 = sha;
        let err = install_archive(&file, &pinned, &root).unwrap_err();
        assert_eq!(err, "the download does not contain psql, pg_restore");
        assert!(!root.join("18").exists());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn extraction_skips_directories_and_keeps_safe_library_links() {
        let bytes = tar_gz_with(|builder| {
            let mut dir = tar::Header::new_gnu();
            dir.set_entry_type(tar::EntryType::Directory);
            dir.set_size(0);
            dir.set_mode(0o755);
            builder.append_data(&mut dir, "pg/bin/", &b""[..]).unwrap();
            let mut lib = tar::Header::new_gnu();
            lib.set_entry_type(tar::EntryType::Regular);
            lib.set_size(4);
            lib.set_mode(0o644);
            builder
                .append_data(&mut lib, "pg/lib/libpq.so.5.17", &b"libp"[..])
                .unwrap();
            let mut link = tar::Header::new_gnu();
            link.set_entry_type(tar::EntryType::Symlink);
            link.set_size(0);
            builder
                .append_link(&mut link, "pg/lib/libpq.so.5", "libpq.so.5.17")
                .unwrap();
        });
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out");
        fs::create_dir_all(&out).unwrap();
        extract_tools(flate2::read::GzDecoder::new(bytes.as_slice()), &out).unwrap();
        assert!(
            !out.join("bin").exists(),
            "a directory entry is not unpacked"
        );
        // Windows tools need no links, so none are made there.
        #[cfg(unix)]
        assert_eq!(
            fs::read_link(out.join("lib/libpq.so.5")).unwrap(),
            PathBuf::from("libpq.so.5.17")
        );
        assert_eq!(fs::read(out.join("lib/libpq.so.5.17")).unwrap(), b"libp");
    }

    #[test]
    fn a_damaged_or_non_archive_stream_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let err = extract_tools(&b"definitely not gzip"[..], tmp.path()).unwrap_err();
        assert!(
            err.starts_with("the download is damaged")
                || err.starts_with("the download is not a valid archive"),
            "{err}"
        );
    }
}
