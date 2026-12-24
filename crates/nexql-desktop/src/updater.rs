//! Self-update: finds a newer GitHub release, downloads the build for this
//! platform, checks it against the release's checksums, swaps the running binary (on macOS the whole app, see
//! `mac_bundle`) and restarts. The replaced build is kept until the new one
//! has run well (see `previous_build`).
//!
//! Installs owned by a package manager (apt, pacman, Homebrew, Flatpak, MSI
//! in a protected folder, AppImage) are never overwritten: the person is told a
//! release exists and shown its page instead.
//!
//! Whoever can publish a release on GitHub can also publish checksums that
//! match it. A build that has update keys therefore wants a signed list (see
//! `update_signature`) and shows a release without one, but does not install
//! it. A build without keys checks `SHA256SUMS.txt`, which finds a damaged
//! download but not a forged release.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use nexql_account::{UpdateChannel, detect_package_manager};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;

use crate::{mac_bundle, previous_build, update_signature};

pub const REPO: &str = "NexQL-OSS/desktop";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const API_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REDIRECTS: usize = 6;
const MAX_API_BYTES: usize = 4 * 1024 * 1024;
const SUMS_NAME: &str = "SHA256SUMS.txt";
const MAX_LIST_BYTES: usize = 256 * 1024;
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
/// A binary smaller than this is a truncated or wrong file.
const MIN_BINARY_BYTES: u64 = 1024 * 1024;
/// How long a new program may take to say its version. A virus scanner may
/// read all of it first.
const VERSION_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: String,
    pub page_url: String,
    /// The archive for this platform, when the release has one.
    pub asset: Option<Asset>,
    /// `update.json` and its signature, when the release has both.
    pub signed_list: Option<SignedListUrls>,
    /// `SHA256SUMS.txt`, for builds without update keys.
    pub sums_url: Option<String>,
    /// The channel it was found on.
    pub channel: UpdateChannel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedListUrls {
    pub list: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

/// Whether this install can be replaced by the app itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallSupport {
    Yes,
    /// Someone else owns updates (a package manager, an AppImage, a folder
    /// the person cannot write). The text says who, for the notification.
    No(String),
    /// It could be, but the release carries no signature.
    Unsigned,
}

// ---------------------------------------------------------------- versions

#[derive(Debug, Clone, PartialEq, Eq)]
struct Version {
    core: [u64; 3],
    pre: Option<String>,
}

fn parse_version(text: &str) -> Option<Version> {
    let text = text.trim().trim_start_matches(['v', 'V']);
    let text = text.split('+').next()?;
    let (core, pre) = match text.split_once('-') {
        Some((core, pre)) => (core, Some(pre.to_string())),
        None => (text, None),
    };
    let mut parts = core.split('.');
    let mut out = [0u64; 3];
    for slot in &mut out {
        *slot = parts.next()?.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(Version { core: out, pre })
}

fn compare_pre(a: &str, b: &str) -> Ordering {
    let mut left = a.split('.');
    let mut right = b.split('.');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let ord = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(x), Ok(y)) => x.cmp(&y),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => x.cmp(y),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// True when `candidate` is a newer release than `current`. Unparsable
/// versions are never newer, so a odd tag cannot trigger an install.
pub fn is_newer(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(new)) = (parse_version(current), parse_version(candidate)) else {
        return false;
    };
    match cur.core.cmp(&new.core) {
        Ordering::Less => true,
        Ordering::Greater => false,
        Ordering::Equal => match (&cur.pre, &new.pre) {
            (Some(_), None) => true,
            (Some(a), Some(b)) => compare_pre(a, b) == Ordering::Less,
            _ => false,
        },
    }
}

// ------------------------------------------------------------ release feed

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Name of the release archive built for this OS and CPU.
pub fn platform_asset_name() -> String {
    asset_name_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// The release asset that updates `exe`: a Mac app is replaced as a whole.
fn update_asset_name(exe: Option<&Path>) -> String {
    let archive = platform_asset_name();
    match exe.and_then(mac_bundle::bundle_of) {
        Some(_) => archive.replace(".tar.gz", ".app.zip"),
        None => archive,
    }
}

fn asset_name_for(os: &str, arch: &str) -> String {
    match os {
        "windows" => {
            let arch = if arch == "aarch64" { "arm64" } else { "x86_64" };
            format!("nexql-desktop-windows-{arch}.zip")
        }
        "macos" => {
            let arch = if arch == "aarch64" { "arm64" } else { "x86_64" };
            format!("nexql-desktop-macos-{arch}.tar.gz")
        }
        _ => {
            let arch = if arch == "aarch64" {
                "aarch64"
            } else {
                "x86_64"
            };
            format!("nexql-desktop-linux-{arch}.tar.gz")
        }
    }
}

/// `failed` are versions that did not start on this computer.
fn pick_release(
    releases: Vec<GhRelease>,
    channel: UpdateChannel,
    failed: &[String],
) -> Option<GhRelease> {
    releases
        .into_iter()
        .filter(|r| !r.draft)
        .filter(|r| !failed.contains(&fmt_tag(&r.tag_name)))
        .filter(|r| channel != UpdateChannel::Stable || !r.prerelease)
        .filter(|r| parse_version(&r.tag_name).is_some())
        .max_by(|a, b| {
            let (x, y) = (fmt_tag(&a.tag_name), fmt_tag(&b.tag_name));
            if is_newer(&x, &y) {
                Ordering::Less
            } else if is_newer(&y, &x) {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        })
}

fn fmt_tag(tag: &str) -> String {
    parse_version(tag).map_or_else(String::new, |v| {
        let core = format!("{}.{}.{}", v.core[0], v.core[1], v.core[2]);
        match v.pre {
            Some(pre) => format!("{core}-{pre}"),
            None => core,
        }
    })
}

fn to_info(release: GhRelease, asset_name: &str, channel: UpdateChannel) -> UpdateInfo {
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == asset_name)
        .map(|a| Asset {
            name: a.name.clone(),
            url: a.browser_download_url.clone(),
            size: a.size,
        });
    let url_of = |name: &str| {
        release
            .assets
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.browser_download_url.clone())
    };
    let signed_list = url_of(update_signature::LIST_NAME)
        .zip(url_of(update_signature::SIGNATURE_NAME))
        .map(|(list, signature)| SignedListUrls { list, signature });
    let sums_url = url_of(SUMS_NAME);
    let mut notes = release.body.unwrap_or_default();
    if notes.chars().count() > 1500 {
        notes = notes.chars().take(1500).collect::<String>() + "…";
    }
    UpdateInfo {
        version: release.tag_name.trim_start_matches(['v', 'V']).to_string(),
        notes,
        page_url: release.html_url,
        asset,
        signed_list,
        sums_url,
        channel,
    }
}

/// Asks GitHub for the newest release on `channel`. `Ok(None)` means the
/// running build is current. Versions in `failed` are passed over.
pub async fn check(
    channel: UpdateChannel,
    failed: &[String],
) -> Result<Option<UpdateInfo>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=15");
    let body = tokio::time::timeout(API_TIMEOUT, fetch_bytes(&url, MAX_API_BYTES))
        .await
        .map_err(|_| "GitHub did not answer in time".to_string())??;
    let releases: Vec<GhRelease> =
        serde_json::from_slice(&body).map_err(|e| format!("unexpected release list: {e}"))?;
    let Some(release) = pick_release(releases, channel, failed) else {
        return Ok(None);
    };
    if !is_newer(CURRENT_VERSION, &release.tag_name) {
        return Ok(None);
    }
    let exe = std::env::current_exe().ok();
    Ok(Some(to_info(
        release,
        &update_asset_name(exe.as_deref()),
        channel,
    )))
}

// -------------------------------------------------------------------- http

type HttpClient = Client<
    hyper_rustls::HttpsConnector<hyper_util::client::legacy::connect::HttpConnector>,
    Full<Bytes>,
>;

fn http_client() -> Result<HttpClient, String> {
    let https = hyper_rustls::HttpsConnectorBuilder::new()
        .with_native_roots()
        .map_err(|e| format!("load TLS roots: {e}"))?
        .https_only()
        .enable_http1()
        .build();
    Ok(Client::builder(TokioExecutor::new()).build(https))
}

/// GETs `url`, following redirects (release downloads redirect to a CDN).
/// Only `https` is accepted, at every hop. Nothing identifying is sent.
pub(crate) async fn get(url: &str) -> Result<hyper::Response<hyper::body::Incoming>, String> {
    let client = http_client()?;
    let mut url = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        let request = hyper::Request::get(&url)
            .header("user-agent", "nexql-desktop-updater")
            .header(
                "accept",
                "application/vnd.github+json, application/octet-stream, */*",
            )
            .body(Full::new(Bytes::new()))
            .map_err(|e| format!("bad update URL: {e}"))?;
        let response = client
            .request(request)
            .await
            .map_err(|e| format!("could not reach {}: {e}", host_of(&url)))?;
        let status = response.status();
        if status.is_redirection() {
            let next = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or("redirect without a location")?;
            url = resolve_redirect(&url, next)?;
            continue;
        }
        if !status.is_success() {
            return Err(format!("{} answered {status}", host_of(&url)));
        }
        return Ok(response);
    }
    Err("too many redirects".to_string())
}

fn host_of(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("the update server")
}

fn resolve_redirect(base: &str, location: &str) -> Result<String, String> {
    let next = if location.starts_with("https://") {
        location.to_string()
    } else if location.starts_with('/') {
        let scheme_end = base.find("://").map_or(0, |i| i + 3);
        let host_end = base[scheme_end..]
            .find('/')
            .map_or(base.len(), |i| i + scheme_end);
        format!("{}{location}", &base[..host_end])
    } else {
        return Err("redirected to a non-https address".to_string());
    };
    Ok(next)
}

async fn fetch_bytes(url: &str, limit: usize) -> Result<Vec<u8>, String> {
    let mut response = get(url).await?;
    let mut out = Vec::new();
    while let Some(frame) = response.body_mut().frame().await {
        let frame = frame.map_err(|e| format!("download interrupted: {e}"))?;
        if let Some(data) = frame.data_ref() {
            if out.len() + data.len() > limit {
                return Err("the response was larger than expected".to_string());
            }
            out.extend_from_slice(data);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- download

/// The checksum of `file` from a signed list, once the list is proven to be
/// the one for this release.
fn signed_checksum(
    info: &UpdateInfo,
    file: &str,
    list: &[u8],
    signature: &[u8],
) -> Result<String, String> {
    update_signature::verify(list, &String::from_utf8_lossy(signature))?.checksum_for(
        file,
        &info.version,
        CURRENT_VERSION,
        info.channel,
    )
}

/// The checksum of `file` in a `SHA256SUMS.txt`.
fn checksum_in(sums: &str, file: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, name) = line.split_once(char::is_whitespace)?;
        let name = name.trim().trim_start_matches('*');
        (name == file && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

/// The checksum the release promises for `file`: from its signed list when
/// `signed`, from `SHA256SUMS.txt` otherwise.
async fn expected_checksum(info: &UpdateInfo, file: &str, signed: bool) -> Result<String, String> {
    if signed {
        let urls = info
            .signed_list
            .as_ref()
            .ok_or("this release is not signed, so it was not installed")?;
        let list = fetch_bytes(&urls.list, MAX_LIST_BYTES).await?;
        let signature = fetch_bytes(&urls.signature, MAX_LIST_BYTES).await?;
        return signed_checksum(info, file, &list, &signature);
    }
    let url = info
        .sums_url
        .as_ref()
        .ok_or("this release has no SHA256SUMS.txt, so the download cannot be checked")?;
    let sums = fetch_bytes(url, MAX_LIST_BYTES).await?;
    checksum_in(&String::from_utf8_lossy(&sums), file)
        .ok_or_else(|| format!("SHA256SUMS.txt has no entry for {file}"))
}

/// Downloads the archive into `dir`, reporting `(received, total)`, and
/// returns its path once the SHA-256 is the one the release promises. A build
/// with update keys refuses a release without a signed list.
pub async fn download(
    info: &UpdateInfo,
    dir: &Path,
    progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf, String> {
    download_with(info, dir, update_signature::required(), progress).await
}

async fn download_with(
    info: &UpdateInfo,
    dir: &Path,
    signed: bool,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let asset = info
        .asset
        .as_ref()
        .ok_or_else(|| format!("this release has no build for {}", platform_asset_name()))?;
    let expected = expected_checksum(info, &asset.name, signed).await?;

    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let target = dir.join(&asset.name);
    let partial = dir.join(format!("{}.part", asset.name));
    let result = write_download(&asset.url, &partial, &mut progress).await;
    let hash = match result {
        Ok(hash) => hash,
        Err(e) => {
            let _ = std::fs::remove_file(&partial);
            return Err(e);
        }
    };
    keep_if_matching(&partial, &target, &hash, &expected)?;
    Ok(target)
}

/// Gives a finished download its name when `hash` is the one that was
/// promised, and deletes it otherwise.
fn keep_if_matching(
    partial: &Path,
    target: &Path,
    hash: &str,
    expected: &str,
) -> Result<(), String> {
    if hash != expected {
        let _ = std::fs::remove_file(partial);
        return Err("the download does not match its checksum and was discarded".to_string());
    }
    std::fs::rename(partial, target).map_err(|e| format!("cannot save the download: {e}"))
}

async fn write_download(
    url: &str,
    path: &Path,
    progress: &mut impl FnMut(u64, Option<u64>),
) -> Result<String, String> {
    let mut response = get(url).await?;
    let total = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if total.is_some_and(|t| t > MAX_DOWNLOAD_BYTES) {
        return Err("the download is larger than expected".to_string());
    }
    let mut file = tokio::fs::File::create(path)
        .await
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut received = 0u64;
    loop {
        let frame = tokio::time::timeout(DOWNLOAD_IDLE_TIMEOUT, response.body_mut().frame())
            .await
            .map_err(|_| "the download stalled".to_string())?;
        let Some(frame) = frame else { break };
        let frame = frame.map_err(|e| format!("download interrupted: {e}"))?;
        if let Some(data) = frame.data_ref() {
            received += data.len() as u64;
            if received > MAX_DOWNLOAD_BYTES {
                return Err("the download is larger than expected".to_string());
            }
            hasher.update(data);
            file.write_all(data)
                .await
                .map_err(|e| format!("cannot write the download: {e}"))?;
            progress(received, total);
        }
    }
    file.flush().await.map_err(|e| e.to_string())?;
    if total.is_some_and(|t| t != received) {
        return Err("the download was cut short".to_string());
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

// ----------------------------------------------------------------- install

/// Whether the app may replace `exe` with this release itself.
pub fn support_for(info: &UpdateInfo, exe: &Path) -> InstallSupport {
    support_with(info, exe, update_signature::required())
}

fn support_with(info: &UpdateInfo, exe: &Path, signed: bool) -> InstallSupport {
    match install_support(exe) {
        InstallSupport::Yes if signed && info.signed_list.is_none() => InstallSupport::Unsigned,
        support => support,
    }
}

/// Decides whether the app may replace `exe` itself.
pub fn install_support(exe: &Path) -> InstallSupport {
    if let Some(pm) = detect_package_manager(exe) {
        return InstallSupport::No(format!("Installed with {}", pm.label()));
    }
    if std::env::var_os("APPIMAGE").is_some() {
        return InstallSupport::No("Running as an AppImage".to_string());
    }
    // What is replaced: the app around the program, or the program.
    let bundle = mac_bundle::bundle_of(exe);
    if bundle.as_deref().is_some_and(mac_bundle::is_translocated) {
        return InstallSupport::No("NexQL runs from its download folder".to_string());
    }
    let Some(dir) = bundle.as_deref().unwrap_or(exe).parent() else {
        return InstallSupport::No("The install folder is unknown".to_string());
    };
    let probe = dir.join(format!(".nexql-update-probe-{}", std::process::id()));
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            InstallSupport::Yes
        }
        Err(_) => InstallSupport::No(format!("{} is not writable", dir.display())),
    }
}

fn binary_name() -> &'static str {
    if cfg!(windows) {
        "nexql-desktop.exe"
    } else {
        "nexql-desktop"
    }
}

fn find_binary(dir: &Path, depth: usize) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let kind = entry.file_type().ok()?;
        if kind.is_file() && entry.file_name() == binary_name() {
            return Some(path);
        }
        if kind.is_dir()
            && depth > 0
            && let Some(found) = find_binary(&path, depth - 1)
        {
            return Some(found);
        }
    }
    None
}

/// Unpacks `archive` and swaps the new binary in for `exe`. The old binary is
/// kept as `<exe>.old` until the new one, `version`, has run well. On failure
/// `exe` is left as it was.
pub fn install(archive: &Path, exe: &Path, version: &str, data_dir: &Path) -> Result<(), String> {
    if let InstallSupport::No(why) = install_support(exe) {
        return Err(why);
    }
    let note = || {
        if let Err(why) = previous_build::note_update(data_dir, version) {
            tracing::warn!("{why}");
        }
    };
    let work = archive
        .parent()
        .ok_or("bad download path")?
        .join("unpacked");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| format!("cannot create {}: {e}", work.display()))?;
    if let Some(app) = mac_bundle::bundle_of(exe) {
        let installed = mac_bundle::unpack(archive, &work).and_then(|()| {
            install_app(&work, &app, |new, current| {
                mac_bundle::check_signature(new, current)?;
                starts_as(&new.join("Contents/MacOS").join(binary_name()), version)?;
                note();
                Ok(())
            })
        });
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_file(archive);
        return installed;
    }

    // `tar` ships with Linux, macOS and Windows 10+, and reads .zip on Windows.
    let output = crate::win_console::hide_window(&mut std::process::Command::new("tar"))
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(&work)
        .output()
        .map_err(|e| format!("cannot run tar to unpack the update: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "unpacking failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let new_binary = find_binary(&work, 2).ok_or("the update does not contain nexql-desktop")?;
    let size = std::fs::metadata(&new_binary)
        .map_err(|e| e.to_string())?
        .len();
    if size < MIN_BINARY_BYTES {
        return Err("the unpacked program is too small to be valid".to_string());
    }

    let name = exe
        .file_name()
        .ok_or("bad executable path")?
        .to_string_lossy()
        .into_owned();
    let staged = exe.with_file_name(format!("{name}.new"));
    let old = exe.with_file_name(format!("{name}.old"));
    std::fs::copy(&new_binary, &staged).map_err(|e| format!("cannot stage the update: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("cannot mark the update executable: {e}"))?;
    }
    // Windows runs only files named as programs.
    let runnable = if cfg!(windows) { &new_binary } else { &staged };
    let swapped = on_disk(&staged)
        .and_then(|()| starts_as(runnable, version))
        .and_then(|()| {
            note();
            swap(&staged, exe, &old)
        });
    if swapped.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_file(archive);
    swapped
}

/// Waits until a file is on the disk: a power cut after the swap must not
/// leave an empty program.
fn on_disk(file: &Path) -> Result<(), String> {
    std::fs::File::options()
        .write(true)
        .open(file)
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("cannot save the update: {e}"))
}

/// Runs a new program with `--version` before it replaces this one. One that
/// cannot be loaded here, say for want of a system library, could not offer
/// the way back either.
fn starts_as(program: &Path, version: &str) -> Result<(), String> {
    let unusable = |why: String| format!("the update does not run on this computer: {why}");
    let started = std::time::Instant::now();
    let mut child = loop {
        let child = crate::win_console::hide_window(&mut std::process::Command::new(program))
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn();
        match child {
            Ok(child) => break child,
            // Another child of this app, started while the file was written,
            // still has it open for a moment.
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && started.elapsed() < Duration::from_secs(5) =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(unusable(e.to_string())),
        }
    };
    // The answer is one line, so it fits in the pipe while nobody reads it.
    while child
        .try_wait()
        .map_err(|e| unusable(e.to_string()))?
        .is_none()
    {
        if started.elapsed() > VERSION_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(unusable("it does not answer".to_string()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let output = child
        .wait_with_output()
        .map_err(|e| unusable(e.to_string()))?;
    let said = String::from_utf8_lossy(&output.stdout);
    if output.status.success() && said.trim() == version_line(version) {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    let why = [error.trim(), said.trim()]
        .into_iter()
        .find(|text| !text.is_empty())
        .map_or_else(
            || output.status.to_string(),
            |t| t.chars().take(300).collect(),
        );
    Err(unusable(why))
}

/// What `--version` prints. Every version has to print this, or the one
/// before it refuses the update.
pub fn version_line(version: &str) -> String {
    format!("nexql-desktop {version}")
}

/// Checks the app unpacked in `work` and puts it in the place of `app`.
fn install_app(
    work: &Path,
    app: &Path,
    check: impl Fn(&Path, &Path) -> Result<(), String>,
) -> Result<(), String> {
    let new = mac_bundle::find_app(work).ok_or("the update does not contain the app")?;
    let size = std::fs::metadata(new.join("Contents/MacOS").join(binary_name()))
        .map_err(|_| "the update does not contain nexql-desktop")?
        .len();
    if size < MIN_BINARY_BYTES {
        return Err("the unpacked program is too small to be valid".to_string());
    }
    let version = mac_bundle::bundle_version(&new).unwrap_or_default();
    if !is_newer(CURRENT_VERSION, &version) {
        return Err(format!(
            "the update has version \"{version}\", which is not newer"
        ));
    }
    check(&new, app)?;
    mac_bundle::replace(&new, app)
}

/// The version an app around this program says it has, when that is another
/// one. Updates made by versions before 0.3 replaced only the program.
pub fn outdated_app_around(exe: &Path) -> Option<String> {
    let version = mac_bundle::bundle_version(&mac_bundle::bundle_of(exe)?)?;
    (version != CURRENT_VERSION).then_some(version)
}

#[cfg(unix)]
fn swap(staged: &Path, exe: &Path, old: &Path) -> Result<(), String> {
    // Keep the previous build beside the new one, then an atomic rename: the
    // running process keeps its old inode. Without a way back there is no
    // update; some file systems have no links, so a copy will do.
    let _ = std::fs::remove_file(old);
    std::fs::hard_link(exe, old)
        .or_else(|_| std::fs::copy(exe, old).map(drop))
        .map_err(|e| format!("cannot keep the current program: {e}"))?;
    std::fs::rename(staged, exe).map_err(|e| format!("cannot replace {}: {e}", exe.display()))
}

#[cfg(not(unix))]
fn swap(staged: &Path, exe: &Path, old: &Path) -> Result<(), String> {
    let _ = std::fs::remove_file(old);
    std::fs::rename(exe, old).map_err(|e| format!("cannot move the current program: {e}"))?;
    if let Err(e) = std::fs::rename(staged, exe) {
        let _ = std::fs::rename(old, exe);
        return Err(format!("cannot place the new program: {e}"));
    }
    Ok(())
}

/// Removes what an unfinished update, or a version that was given up, left
/// behind. The previous build stays until this one has run well.
pub fn cleanup_after_update() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if let Some(app) = mac_bundle::bundle_of(&exe) {
        mac_bundle::clean_up(&app);
    }
    if let Some(name) = exe.file_name().map(|n| n.to_string_lossy().into_owned()) {
        let _ = std::fs::remove_file(exe.with_file_name(format!("{name}.new")));
    }
}

/// Starts the freshly installed program. On Unix it waits a moment so the
/// running window has released the MCP socket first.
pub fn relaunch(exe: &Path) -> Result<(), String> {
    // Files given at the start are in the restored tabs by now.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if crate::open_files::files_in(&args).is_empty() {
        relaunch_with(exe, &args)
    } else {
        relaunch_with(exe, &[])
    }
}

/// Starts `exe` with these arguments, once this process has had time to end.
pub fn relaunch_with(exe: &Path, args: &[String]) -> Result<(), String> {
    #[cfg(unix)]
    let spawned = std::process::Command::new("sh")
        .arg("-c")
        .arg("sleep 1; exec \"$0\" \"$@\"")
        .arg(exe)
        .args(args)
        .stdin(std::process::Stdio::null())
        .spawn();
    #[cfg(not(unix))]
    let spawned = std::process::Command::new(exe).args(args).spawn();
    spawned
        .map(|_| ())
        .map_err(|e| format!("cannot restart: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_versions() {
        assert!(is_newer("0.1.0", "v0.1.1"));
        assert!(is_newer("0.1.9", "0.2.0"));
        assert!(is_newer("0.9.0", "1.0.0"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.1.9"));
        assert!(!is_newer("0.10.0", "0.9.0"));
        assert!(is_newer("0.9.0", "0.10.0"));
    }

    #[test]
    fn prereleases_sort_before_their_release() {
        assert!(is_newer("1.0.0-beta.1", "1.0.0"));
        assert!(is_newer("1.0.0-beta.1", "1.0.0-beta.2"));
        assert!(is_newer("1.0.0-beta.2", "1.0.0-beta.10"));
        assert!(!is_newer("1.0.0", "1.0.0-beta.3"));
    }

    #[test]
    fn junk_tags_are_never_newer() {
        assert!(!is_newer("0.1.0", "nightly"));
        assert!(!is_newer("0.1.0", "v1.2"));
        assert!(!is_newer("0.1.0", ""));
    }

    #[test]
    fn asset_names_match_the_release_workflow() {
        assert_eq!(
            asset_name_for("linux", "x86_64"),
            "nexql-desktop-linux-x86_64.tar.gz"
        );
        assert_eq!(
            asset_name_for("linux", "aarch64"),
            "nexql-desktop-linux-aarch64.tar.gz"
        );
        assert_eq!(
            asset_name_for("macos", "aarch64"),
            "nexql-desktop-macos-arm64.tar.gz"
        );
        assert_eq!(
            asset_name_for("macos", "x86_64"),
            "nexql-desktop-macos-x86_64.tar.gz"
        );
        assert_eq!(
            asset_name_for("windows", "aarch64"),
            "nexql-desktop-windows-arm64.zip"
        );
    }

    #[test]
    fn checksums_are_found_by_file_name() {
        let hash = "Ab".repeat(32);
        let sums = format!(
            "{}  other.zip\n{hash}  a.tar.gz\n{hash} *b.zip\n",
            "c".repeat(64)
        );
        assert_eq!(checksum_in(&sums, "a.tar.gz"), Some("ab".repeat(32)));
        assert_eq!(checksum_in(&sums, "b.zip"), Some("ab".repeat(32)));
        assert_eq!(checksum_in(&sums, "missing"), None);
        assert_eq!(checksum_in("short  a.tar.gz", "a.tar.gz"), None);
    }

    #[test]
    fn a_signed_list_is_used_when_the_release_has_both_files() {
        let release = |names: &[&str]| GhRelease {
            tag_name: "v9.1.0".into(),
            body: None,
            html_url: "https://example.test/r".into(),
            draft: false,
            prerelease: false,
            assets: names
                .iter()
                .map(|name| GhAsset {
                    name: name.to_string(),
                    browser_download_url: format!("https://example.test/{name}"),
                    size: 1,
                })
                .collect(),
        };
        let info = |names: &[&str]| to_info(release(names), "a.tar.gz", UpdateChannel::Stable);
        let signed = info(&[
            "a.tar.gz",
            "SHA256SUMS.txt",
            "update.json",
            "update.json.sig",
        ]);
        assert_eq!(
            signed.sums_url.as_deref(),
            Some("https://example.test/SHA256SUMS.txt")
        );
        let urls = signed.signed_list.clone().expect("a signed list");
        assert_eq!(urls.list, "https://example.test/update.json");
        assert_eq!(urls.signature, "https://example.test/update.json.sig");
        // A draft that was published before it was signed.
        assert_eq!(info(&["a.tar.gz", "update.json"]).signed_list, None);

        // This build does not know the key it was signed with.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/signed-update");
        let read = |name: &str| std::fs::read(format!("{dir}/{name}")).unwrap();
        let why = signed_checksum(
            &signed,
            "a.tar.gz",
            &read("update.json"),
            &read("update.json.sig"),
        )
        .unwrap_err();
        assert!(why.contains("does not know"), "{why}");
    }

    #[test]
    fn a_mac_app_is_updated_with_an_app() {
        let app = Path::new("/Applications/NexQL Desktop.app/Contents/MacOS/nexql-desktop");
        assert_eq!(
            update_asset_name(None),
            platform_asset_name(),
            "a bare program stays one"
        );
        assert_eq!(
            update_asset_name(Some(app)),
            platform_asset_name().replace(".tar.gz", ".app.zip")
        );
        let translocated = "/private/var/folders/T/AppTranslocation/1/d/N.app/Contents/MacOS/n";
        assert_eq!(
            install_support(Path::new(translocated)),
            InstallSupport::No("NexQL runs from its download folder".into())
        );
    }

    fn make_app(dir: &Path, version: &str, size: usize) -> PathBuf {
        let app = dir.join("NexQL Desktop.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            include_str!("../../../packaging/macos/Info.plist").replace("@VERSION@", version),
        )
        .unwrap();
        std::fs::write(
            app.join("Contents/MacOS").join(binary_name()),
            vec![7u8; size],
        )
        .unwrap();
        app
    }

    #[test]
    fn an_app_update_is_checked_before_it_replaces_anything() {
        let dir = tempfile::tempdir().unwrap();
        let app = make_app(&dir.path().join("installed"), CURRENT_VERSION, 10);
        let exe = app.join("Contents/MacOS").join(binary_name());
        let version = || mac_bundle::bundle_version(&app).unwrap();
        let big = MIN_BINARY_BYTES as usize;
        let work = |name: &str| dir.path().join(name);
        let fine = |_: &Path, _: &Path| Ok(());

        std::fs::create_dir_all(work("empty")).unwrap();
        let err = install_app(&work("empty"), &app, fine).unwrap_err();
        assert!(err.contains("does not contain the app"), "{err}");

        make_app(&work("small"), "99.0.0", 10);
        let err = install_app(&work("small"), &app, fine).unwrap_err();
        assert!(err.contains("too small"), "{err}");

        make_app(&work("same"), CURRENT_VERSION, big);
        let err = install_app(&work("same"), &app, fine).unwrap_err();
        assert!(err.contains("not newer"), "{err}");

        make_app(&work("good"), "99.0.0", big);
        let refuse = |_: &Path, _: &Path| Err("bad signature".to_string());
        let err = install_app(&work("good"), &app, refuse).unwrap_err();
        assert_eq!(err, "bad signature");
        assert_eq!(version(), CURRENT_VERSION, "untouched so far");
        assert_eq!(outdated_app_around(&exe), None);

        install_app(&work("good"), &app, fine).unwrap();
        assert_eq!(version(), "99.0.0");
        // Seen from this older program, as after an update that replaced
        // only one of the two.
        assert_eq!(outdated_app_around(&exe).as_deref(), Some("99.0.0"));
        assert_eq!(
            outdated_app_around(Path::new("/usr/bin/nexql-desktop")),
            None
        );
    }

    #[test]
    fn redirects_stay_on_https() {
        assert_eq!(
            resolve_redirect("https://github.com/a/b", "https://cdn.example/x").unwrap(),
            "https://cdn.example/x"
        );
        assert_eq!(
            resolve_redirect("https://github.com/a/b", "/c/d").unwrap(),
            "https://github.com/c/d"
        );
        assert!(resolve_redirect("https://github.com/a", "http://evil/x").is_err());
    }

    fn release(tag: &str, draft: bool, prerelease: bool) -> GhRelease {
        GhRelease {
            tag_name: tag.into(),
            body: None,
            html_url: format!("https://github.com/{REPO}/releases/tag/{tag}"),
            draft,
            prerelease,
            assets: vec![],
        }
    }

    #[test]
    fn channel_picks_the_right_release() {
        let list = || {
            vec![
                release("v0.3.0-beta.1", false, true),
                release("v0.2.0", false, false),
                release("v0.9.0", true, false),
            ]
        };
        let stable = pick_release(list(), UpdateChannel::Stable, &[]).unwrap();
        assert_eq!(stable.tag_name, "v0.2.0");
        let beta = pick_release(list(), UpdateChannel::Beta, &[]).unwrap();
        assert_eq!(beta.tag_name, "v0.3.0-beta.1");
    }

    fn release_with(tag: &str, body: Option<String>, assets: Vec<(&str, u64)>) -> GhRelease {
        GhRelease {
            tag_name: tag.into(),
            body,
            html_url: format!("https://github.com/{REPO}/releases/tag/{tag}"),
            draft: false,
            prerelease: false,
            assets: assets
                .into_iter()
                .map(|(name, size)| GhAsset {
                    name: name.into(),
                    browser_download_url: format!("https://github.com/dl/{name}"),
                    size,
                })
                .collect(),
        }
    }

    fn unused_local_url(path: &str) -> String {
        // Bind then drop, so the port is closed and connecting is refused.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        format!("https://127.0.0.1:{port}{path}")
    }

    #[test]
    fn parse_version_accepts_v_prefix_and_build_metadata() {
        assert_eq!(
            parse_version("V1.2.3+build.7"),
            Some(Version {
                core: [1, 2, 3],
                pre: None
            })
        );
        assert_eq!(
            parse_version(" v2.0.1-rc.2 "),
            Some(Version {
                core: [2, 0, 1],
                pre: Some("rc.2".into())
            })
        );
        assert!(parse_version("1.2").is_none());
        assert!(parse_version("1.2.3.4").is_none());
        assert!(parse_version("1.x.3").is_none());
    }

    #[test]
    fn prerelease_identifiers_compare_numerically_then_lexically() {
        assert_eq!(compare_pre("1", "2"), Ordering::Less);
        assert_eq!(compare_pre("alpha", "alpha"), Ordering::Equal);
        assert_eq!(compare_pre("alpha", "alpha.1"), Ordering::Less);
        assert_eq!(compare_pre("alpha.1", "alpha"), Ordering::Greater);
        // Numeric identifiers sort before alphanumeric ones.
        assert_eq!(compare_pre("1", "alpha"), Ordering::Less);
        assert_eq!(compare_pre("alpha", "1"), Ordering::Greater);
        assert!(is_newer("1.0.0-beta", "1.0.0-rc.1"));
        assert!(!is_newer("1.0.0-rc.1", "1.0.0-beta"));
    }

    #[test]
    fn fmt_tag_normalises_and_rejects_junk() {
        assert_eq!(fmt_tag("v1.2.3+meta"), "1.2.3");
        assert_eq!(fmt_tag("v1.2.3-rc.1"), "1.2.3-rc.1");
        assert_eq!(fmt_tag("nightly"), "");
    }

    #[test]
    fn to_info_selects_the_platform_archive() {
        let release = release_with(
            "v0.4.0",
            Some("notes".into()),
            vec![
                ("nexql-desktop-linux-x86_64.tar.gz", 5_000),
                ("SHA256SUMS.txt", 100),
            ],
        );
        let info = to_info(
            release,
            "nexql-desktop-linux-x86_64.tar.gz",
            UpdateChannel::Stable,
        );
        assert_eq!(info.version, "0.4.0");
        assert_eq!(info.notes, "notes");
        assert_eq!(
            info.page_url,
            format!("https://github.com/{REPO}/releases/tag/v0.4.0")
        );
        let asset = info.asset.expect("platform asset present");
        assert_eq!(asset.name, "nexql-desktop-linux-x86_64.tar.gz");
        assert_eq!(asset.size, 5_000);
        assert!(info.signed_list.is_none());
    }

    #[test]
    fn to_info_without_matching_assets_or_body() {
        let release = release_with("V0.5.0", None, vec![("other.zip", 1)]);
        let info = to_info(
            release,
            "nexql-desktop-linux-x86_64.tar.gz",
            UpdateChannel::Stable,
        );
        assert_eq!(info.version, "0.5.0");
        assert_eq!(info.notes, "");
        assert!(info.asset.is_none());
    }

    #[test]
    fn long_release_notes_are_cut_to_1500_chars() {
        let body = "é".repeat(2_000);
        let release = release_with("v0.6.0", Some(body), vec![]);
        let info = to_info(release, "x", UpdateChannel::Stable);
        assert_eq!(info.notes.chars().count(), 1_501);
        assert!(info.notes.ends_with('…'));
        // Short notes are kept whole.
        let short = to_info(
            release_with("v0.6.0", Some("ok".into()), vec![]),
            "x",
            UpdateChannel::Stable,
        );
        assert_eq!(short.notes, "ok");
    }

    #[test]
    fn pick_release_ignores_junk_and_returns_highest() {
        assert!(pick_release(vec![], UpdateChannel::Stable, &[]).is_none());
        let only_junk = vec![release("nightly", false, false)];
        assert!(pick_release(only_junk, UpdateChannel::Nightly, &[]).is_none());
        let list = vec![
            release("v0.2.0", false, false),
            release("v0.10.0", false, false),
            release("junk", false, false),
            release("v0.10.0-rc.1", false, true),
        ];
        let stable = pick_release(list, UpdateChannel::Stable, &[]).unwrap();
        assert_eq!(stable.tag_name, "v0.10.0");
        let nightly = vec![
            release("v1.0.0-rc.1", false, true),
            release("v0.9.0", false, false),
        ];
        let picked = pick_release(nightly, UpdateChannel::Nightly, &[]).unwrap();
        assert_eq!(picked.tag_name, "v1.0.0-rc.1");
    }

    #[test]
    fn asset_names_fall_back_to_linux_for_unknown_systems() {
        assert_eq!(
            asset_name_for("windows", "x86_64"),
            "nexql-desktop-windows-x86_64.zip"
        );
        assert_eq!(
            asset_name_for("freebsd", "x86_64"),
            "nexql-desktop-linux-x86_64.tar.gz"
        );
        let current = platform_asset_name();
        assert!(current.starts_with("nexql-desktop-"));
        assert!(current.ends_with(".zip") || current.ends_with(".tar.gz"));
    }

    #[test]
    fn redirect_helpers_handle_bare_hosts_and_unknown_hosts() {
        assert_eq!(
            resolve_redirect("https://github.com", "/x/y").unwrap(),
            "https://github.com/x/y"
        );
        assert_eq!(host_of("https://objects.example/a/b"), "objects.example");
        assert_eq!(host_of("no-scheme-here"), "the update server");
    }

    #[test]
    fn network_requests_fail_cleanly_when_nothing_listens() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let closed = unused_local_url("/releases");
            let Err(err) = get(&closed).await else {
                panic!("a closed port must fail")
            };
            assert!(err.starts_with("could not reach 127.0.0.1:"), "{err}");
            // Plain http is refused by the https-only connector.
            assert!(get("http://127.0.0.1:9/x").await.is_err());
            let fetched = fetch_bytes(&closed, 10).await;
            assert!(fetched.is_err());
        });
    }

    #[test]
    fn download_checks_its_preconditions_before_fetching() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        rt.block_on(async {
            let mut info = UpdateInfo {
                version: "9.9.9".into(),
                notes: String::new(),
                page_url: String::new(),
                asset: None,
                signed_list: None,
                sums_url: None,
                channel: UpdateChannel::Stable,
            };
            let err = download(&info, dir.path(), |_, _| {}).await.unwrap_err();
            assert!(err.starts_with("this release has no build for "), "{err}");

            info.asset = Some(Asset {
                name: "nexql-desktop-linux-x86_64.tar.gz".into(),
                url: unused_local_url("/a.tar.gz"),
                size: 10,
            });
            let refused = async |info: &UpdateInfo, signed| {
                download_with(info, dir.path(), signed, |_, _| {})
                    .await
                    .unwrap_err()
            };
            let err = refused(&info, true).await;
            assert!(err.contains("not signed"), "{err}");
            let err = refused(&info, false).await;
            assert!(err.contains("no SHA256SUMS.txt"), "{err}");
            info.sums_url = Some(unused_local_url("/SHA256SUMS.txt"));
            let err = refused(&info, false).await;
            assert!(err.starts_with("could not reach"), "{err}");
            // The plain checksums do not stand in for a signature.
            let err = refused(&info, true).await;
            assert!(err.contains("not signed"), "{err}");

            info.signed_list = Some(SignedListUrls {
                list: unused_local_url("/update.json"),
                signature: unused_local_url("/update.json.sig"),
            });
            let err = refused(&info, true).await;
            assert!(err.starts_with("could not reach"), "{err}");
        });
        // Nothing was written before the checksum was known.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_changed_file_is_deleted_and_never_gets_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let (partial, target) = (dir.path().join("a.part"), dir.path().join("a"));
        std::fs::write(&partial, "changed").unwrap();
        let found = format!("{:x}", Sha256::digest("changed"));
        let promised = format!("{:x}", Sha256::digest("original"));
        let why = keep_if_matching(&partial, &target, &found, &promised).unwrap_err();
        assert!(why.contains("does not match"), "{why}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        std::fs::write(&partial, "original").unwrap();
        keep_if_matching(&partial, &target, &promised, &promised).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");
        assert!(!partial.exists());
    }

    #[test]
    fn install_support_reports_why_a_system_package_is_not_replaced() {
        assert_eq!(
            install_support(Path::new("/usr/bin/nexql-desktop")),
            InstallSupport::No("Installed with system-package".into())
        );
        assert_eq!(
            install_support(Path::new("/opt/homebrew/bin/nexql-desktop")),
            InstallSupport::No("Installed with homebrew".into())
        );
    }

    #[test]
    fn install_support_detects_unwritable_and_writable_folders() {
        if std::env::var_os("APPIMAGE").is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing").join("nexql-desktop");
        match install_support(&missing) {
            InstallSupport::No(why) => assert!(why.ends_with("is not writable"), "{why}"),
            other => panic!("a missing folder cannot be written: {other:?}"),
        }
        let exe = dir.path().join("nexql-desktop");
        assert_eq!(install_support(&exe), InstallSupport::Yes);
        // The probe file is removed again.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        assert_eq!(
            install_support(Path::new("")),
            InstallSupport::No("The install folder is unknown".into())
        );
    }

    #[test]
    fn find_binary_respects_the_depth_limit() {
        let dir = tempfile::tempdir().unwrap();
        let shallow = dir.path().join("a").join("b");
        std::fs::create_dir_all(&shallow).unwrap();
        std::fs::write(shallow.join(binary_name()), b"x").unwrap();
        assert_eq!(
            find_binary(dir.path(), 2),
            Some(shallow.join(binary_name()))
        );
        assert!(find_binary(dir.path(), 1).is_none());

        let deep = dir.path().join("x").join("y").join("z");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join(binary_name()), b"x").unwrap();
        assert!(find_binary(&dir.path().join("x"), 1).is_none());
        assert!(find_binary(&dir.path().join("nope"), 2).is_none());
    }

    #[cfg(unix)]
    fn make_archive(dir: &Path, size: usize) -> PathBuf {
        let src = dir.join("src").join("bin");
        std::fs::create_dir_all(&src).unwrap();
        // A program that says its version, padded to a believable size.
        let mut program = format!("#!/bin/sh\necho {}\nexit\n", version_line("9.1.0"));
        program.push_str(&"#".repeat(size.saturating_sub(program.len())));
        std::fs::write(src.join("nexql-desktop"), program).unwrap();
        let archive = dir.join("dl").join("nexql-desktop-linux-x86_64.tar.gz");
        std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
        let status = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(dir.join("src"))
            .arg("bin")
            .status()
            .unwrap();
        assert!(status.success());
        archive
    }

    #[cfg(unix)]
    #[test]
    fn install_unpacks_and_swaps_the_binary() {
        let dir = tempfile::tempdir().unwrap();
        if std::env::var_os("APPIMAGE").is_some() {
            return;
        }
        let archive = make_archive(dir.path(), MIN_BINARY_BYTES as usize + 16);
        let install_dir = dir.path().join("install");
        std::fs::create_dir_all(&install_dir).unwrap();
        let exe = install_dir.join("nexql-desktop");
        std::fs::write(&exe, b"old build").unwrap();

        let data = dir.path().join("data");
        install(&archive, &exe, "9.1.0", &data).unwrap();
        let history = previous_build::UpdateHistory::load(&data);
        assert_eq!(history.updated_to.as_deref(), Some("9.1.0"));

        let new = std::fs::read(&exe).unwrap();
        assert_eq!(new.len(), MIN_BINARY_BYTES as usize + 16);
        assert_eq!(
            std::fs::read(install_dir.join("nexql-desktop.old")).unwrap(),
            b"old build"
        );
        assert!(!archive.exists(), "archive is removed after install");
        assert!(!archive.parent().unwrap().join("unpacked").exists());
        assert!(!install_dir.join("nexql-desktop.new").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_does_not_run_here_replaces_nothing() {
        if std::env::var_os("APPIMAGE").is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("nexql-desktop");
        std::fs::write(&exe, b"keep me").unwrap();
        // The archive holds 9.1.0, whatever the release is called.
        let archive = make_archive(dir.path(), MIN_BINARY_BYTES as usize + 16);
        let err = install(&archive, &exe, "9.2.0", dir.path()).unwrap_err();
        assert!(err.contains("does not run on this computer"), "{err}");
        assert!(err.contains("nexql-desktop 9.1.0"), "{err}");
        assert_eq!(std::fs::read(&exe).unwrap(), b"keep me");
        assert!(!dir.path().join("nexql-desktop.new").exists());
        assert!(!previous_build::is_kept(&exe), "nothing was replaced");
        let history = previous_build::UpdateHistory::load(dir.path());
        assert_eq!(history, Default::default());
    }

    #[cfg(unix)]
    #[test]
    fn a_new_program_has_to_say_its_version() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let program = |name: &str, script: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let good = program("good", "[ \"$1\" = --version ] && echo nexql-desktop 9.1.0");
        starts_as(&good, "9.1.0").unwrap();
        // As when a system library is missing.
        let broken = program("broken", "echo 'libexample.so.9: not found' >&2; exit 127");
        let err = starts_as(&broken, "9.1.0").unwrap_err();
        assert!(err.contains("libexample.so.9"), "{err}");
        let crashes = program("crashes", "echo nexql-desktop 9.1.0; kill -9 $$");
        assert!(starts_as(&crashes, "9.1.0").is_err());
        assert!(starts_as(&dir.path().join("missing"), "9.1.0").is_err());
    }

    #[test]
    fn a_build_with_keys_shows_an_unsigned_release_but_does_not_install_it() {
        if std::env::var_os("APPIMAGE").is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("nexql-desktop");
        let archive = asset_name_for("linux", "x86_64");
        let info = |files: Vec<(&str, u64)>| {
            to_info(
                release_with("v9.1.0", None, files),
                &archive,
                UpdateChannel::Stable,
            )
        };
        let list = (update_signature::LIST_NAME, 1);
        let signature = (update_signature::SIGNATURE_NAME, 1);
        let bare = info(vec![(&archive, 9), ("SHA256SUMS.txt", 1), list]);
        assert_eq!(support_with(&bare, &exe, true), InstallSupport::Unsigned);
        let signed = info(vec![(&archive, 9), list, signature]);
        assert_eq!(support_with(&signed, &exe, true), InstallSupport::Yes);
        // Without keys both can be installed, also a release that is signed
        // for later versions.
        assert_eq!(support_with(&bare, &exe, false), InstallSupport::Yes);
        assert_eq!(support_with(&signed, &exe, false), InstallSupport::Yes);
        // Who installed it matters more.
        let packaged = support_with(&bare, Path::new("/usr/bin/nexql-desktop"), true);
        assert!(matches!(packaged, InstallSupport::No(_)));
    }

    #[test]
    fn a_version_that_failed_here_is_not_offered_again() {
        let list = || {
            vec![
                release("v9.1.0", false, false),
                release("v9.0.1", false, false),
            ]
        };
        let pick = |failed: &[&str]| {
            let failed: Vec<String> = failed.iter().map(|v| v.to_string()).collect();
            pick_release(list(), UpdateChannel::Stable, &failed).map(|r| r.tag_name)
        };
        assert_eq!(pick(&[]).as_deref(), Some("v9.1.0"));
        assert_eq!(pick(&["9.1.0"]).as_deref(), Some("v9.0.1"));
        assert_eq!(pick(&["9.1.0", "9.0.1"]), None);
    }

    #[cfg(unix)]
    #[test]
    fn install_rejects_bad_archives_and_leaves_exe_alone() {
        let dir = tempfile::tempdir().unwrap();
        if std::env::var_os("APPIMAGE").is_some() {
            return;
        }
        let exe_dir = dir.path().join("install");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join("nexql-desktop");
        std::fs::write(&exe, b"keep me").unwrap();

        // A truncated binary is refused.
        let small = make_archive(&dir.path().join("small"), 10);
        let err = install(&small, &exe, "9.1.0", dir.path()).unwrap_err();
        assert!(err.contains("too small"), "{err}");

        // An archive without the program is refused.
        let empty_src = dir.path().join("empty");
        std::fs::create_dir_all(empty_src.join("dl")).unwrap();
        std::fs::write(empty_src.join("dl").join("readme.txt"), b"hi").unwrap();
        let no_binary = empty_src.join("dl").join("pack.tar.gz");
        let status = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&no_binary)
            .arg("-C")
            .arg(empty_src.join("dl"))
            .arg("readme.txt")
            .status()
            .unwrap();
        assert!(status.success());
        let err = install(&no_binary, &exe, "9.1.0", dir.path()).unwrap_err();
        assert!(err.contains("does not contain nexql-desktop"), "{err}");

        // Bytes that are not an archive fail to unpack.
        let garbage = empty_src.join("garbage.tar.gz");
        std::fs::write(&garbage, b"not an archive at all").unwrap();
        let err = install(&garbage, &exe, "9.1.0", dir.path()).unwrap_err();
        assert!(err.starts_with("unpacking failed"), "{err}");

        assert_eq!(std::fs::read(&exe).unwrap(), b"keep me");
        // Package-managed installs are refused before anything is unpacked.
        let packaged = Path::new("/usr/bin/nexql-desktop");
        let err = install(&garbage, packaged, "9.1.0", dir.path()).unwrap_err();
        assert_eq!(err, "Installed with system-package");
    }

    #[cfg(unix)]
    #[test]
    fn swap_moves_the_staged_file_into_place() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("nexql-desktop");
        let staged = dir.path().join("nexql-desktop.new");
        let old = dir.path().join("nexql-desktop.old");
        std::fs::write(&exe, b"v1").unwrap();
        std::fs::write(&staged, b"v2").unwrap();
        swap(&staged, &exe, &old).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"v2");
        assert_eq!(std::fs::read(&old).unwrap(), b"v1");
        assert!(!staged.exists());

        let err = swap(&dir.path().join("absent"), &exe, &old).unwrap_err();
        assert!(err.starts_with("cannot replace"), "{err}");
    }

    #[test]
    fn cleanup_and_relaunch_do_not_fail() {
        // Cleanup only removes `<exe>.old` / `<exe>.new`, which the test binary never has.
        cleanup_after_update();
        // The build an update kept is not removed here.
        // On Unix a shell is started that waits and then tries the path, which
        // succeeds. Windows starts the program itself and reports it missing.
        let missing = Path::new("/nonexistent/nexql-desktop");
        assert_eq!(relaunch(missing).is_ok(), cfg!(unix));
    }
}
