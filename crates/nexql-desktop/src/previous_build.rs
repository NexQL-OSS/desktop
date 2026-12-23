//! The way back from an update that does not start.
//!
//! An update keeps the build it replaced beside the new one, until the new
//! one has run well. If the new one fails to start three times in a row, the
//! next start offers to put the old one back, before anything that could fail
//! again. The version that failed is remembered and not offered again.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{mac_bundle, updater};

const HISTORY_FILE: &str = "update-history.json";

/// What updates did on this computer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateHistory {
    /// The version the last update put in place. The kept build is the one
    /// before it.
    pub updated_to: Option<String>,
    /// Versions that did not start here.
    pub failed: Vec<String>,
    /// The version that was just given up, until the person is told.
    pub went_back_from: Option<String>,
}

impl UpdateHistory {
    /// A missing or unreadable file is an empty history: it must not stop a
    /// start.
    pub fn load(data_dir: &Path) -> Self {
        std::fs::read(data_dir.join(HISTORY_FILE))
            .ok()
            .and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self, data_dir: &Path) -> Result<(), String> {
        let text = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(data_dir)
            .map_err(|e| e.to_string())
            .and_then(|()| {
                nexql_hub::write_private_atomic(&data_dir.join(HISTORY_FILE), &text)
                    .map_err(|e| e.to_string())
            })
            .map_err(|e| format!("cannot write {HISTORY_FILE}: {e}"))
    }
}

/// Where an update keeps the build it replaces: a program or a whole Mac app.
fn kept_path(exe: &Path) -> Option<PathBuf> {
    match mac_bundle::bundle_of(exe) {
        Some(app) => Some(mac_bundle::kept(&app)),
        None => {
            let name = exe.file_name()?.to_string_lossy();
            Some(exe.with_file_name(format!("{name}.old")))
        }
    }
}

/// Whether there is a build to go back to.
pub fn is_kept(exe: &Path) -> bool {
    kept_path(exe).is_some_and(|p| p.exists())
}

/// Records that an update to `version` is about to be put in place.
pub fn note_update(data_dir: &Path, version: &str) -> Result<(), String> {
    let mut history = UpdateHistory::load(data_dir);
    history.updated_to = Some(version.to_string());
    history.save(data_dir)
}

/// `version` has run well: it needs no way back, and it is no longer one that
/// fails, if it was. Does nothing when an update was installed meanwhile, as
/// the kept build is then this one.
pub fn runs_well(exe: &Path, data_dir: &Path, version: &str) -> Result<(), String> {
    let mut history = UpdateHistory::load(data_dir);
    let before = history.clone();
    history.failed.retain(|v| v != version);
    if history.updated_to.as_deref().is_none_or(|v| v == version) {
        history.updated_to = None;
        if let Some(kept) = kept_path(exe).filter(|p| p.exists()) {
            let removed = if kept.is_dir() {
                std::fs::remove_dir_all(&kept)
            } else {
                std::fs::remove_file(&kept)
            };
            removed.map_err(|e| format!("cannot remove {}: {e}", kept.display()))?;
        }
    }
    if history == before {
        return Ok(());
    }
    history.save(data_dir)
}

/// Puts the kept build back in the place of `exe`, which is `version`.
pub fn go_back(exe: &Path, data_dir: &Path, version: &str) -> Result<(), String> {
    let kept = kept_path(exe)
        .filter(|p| p.exists())
        .ok_or("there is no previous version to go back to")?;
    // The build that failed takes the name that every version removes when it
    // starts. Windows cannot delete it now: it is this program.
    match mac_bundle::bundle_of(exe) {
        Some(app) => trade(&kept, &app, &mac_bundle::staged(&app))?,
        None => {
            let name = exe.file_name().ok_or("bad executable path")?;
            let aside = exe.with_file_name(format!("{}.new", name.to_string_lossy()));
            trade(&kept, exe, &aside)?;
        }
    }
    let mut history = UpdateHistory::load(data_dir);
    history.updated_to = None;
    if !history.failed.iter().any(|v| v == version) {
        history.failed.push(version.to_string());
    }
    history.went_back_from = Some(version.to_string());
    // The build is back in place, which is what counts.
    if let Err(why) = history.save(data_dir) {
        tracing::warn!("{why}");
    }
    Ok(())
}

/// Moves `current` aside and `kept` in its place. On failure both are where
/// they were.
fn trade(kept: &Path, current: &Path, aside: &Path) -> Result<(), String> {
    let _ = if aside.is_dir() {
        std::fs::remove_dir_all(aside)
    } else {
        std::fs::remove_file(aside)
    };
    std::fs::rename(current, aside)
        .map_err(|e| format!("cannot move {}: {e}", current.display()))?;
    std::fs::rename(kept, current).map_err(|e| {
        let _ = std::fs::rename(aside, current);
        format!("cannot put the previous version back: {e}")
    })
}

/// Which version was given up since this was last asked.
pub fn take_went_back(data_dir: &Path) -> Option<String> {
    let mut history = UpdateHistory::load(data_dir);
    let version = history.went_back_from.take()?;
    let _ = history.save(data_dir);
    Some(version)
}

/// Asks whether to go back, for the start after `failed` failed ones. `ask`
/// answers `None` when no question can be shown; then the previous build is
/// put back, since the alternative is a program that never opens.
///
/// `Ok(true)` means it is back in place and should be started instead.
pub fn offer(
    exe: &Path,
    data_dir: &Path,
    version: &str,
    failed: u32,
    ask: impl Fn(&str) -> Option<bool>,
) -> Result<bool, String> {
    if !is_kept(exe) {
        return Ok(false);
    }
    let question = format!(
        "NexQL {version} did not start {failed} times in a row. \
         Go back to the version you had before the update?"
    );
    if ask(&question) == Some(false) {
        return Ok(false);
    }
    go_back(exe, data_dir, version)?;
    Ok(true)
}

/// Asks with the system's own dialog: the app's window may be what fails.
/// `None` when there is no way to ask. `NEXQL_GO_BACK=yes` or `no` answers it
/// for a computer nobody sits at.
pub fn ask_with_system_dialog(question: &str) -> Option<bool> {
    match std::env::var("NEXQL_GO_BACK").as_deref() {
        Ok("yes") => return Some(true),
        Ok("no") => return Some(false),
        _ => {}
    }
    system_dialog::ask("NexQL Desktop", question)
}

/// Where the program is that this process runs, for the functions above.
pub fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("cannot find the running program: {e}"))
}

/// `--rollback`: goes back without a question, for when nothing else works.
pub fn roll_back_now(exe: &Path, data_dir: &Path) -> Result<String, String> {
    if let updater::InstallSupport::No(why) = updater::install_support(exe) {
        return Err(why);
    }
    // Also run from the previous build after it is back, which is not the one
    // that failed.
    let failed = UpdateHistory::load(data_dir)
        .updated_to
        .unwrap_or_else(|| updater::CURRENT_VERSION.to_string());
    go_back(exe, data_dir, &failed)?;
    Ok(format!(
        "NexQL {failed} was replaced by the version before it. Start NexQL again."
    ))
}

#[cfg(windows)]
mod system_dialog {
    use std::os::windows::ffi::OsStrExt as _;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(
            window: *mut std::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            kind: u32,
        ) -> i32;
    }

    pub fn ask(title: &str, question: &str) -> Option<bool> {
        const MB_YESNO: u32 = 0x4;
        const MB_ICONWARNING: u32 = 0x30;
        const MB_SETFOREGROUND: u32 = 0x1_0000;
        const IDYES: i32 = 6;
        const IDNO: i32 = 7;
        let wide = |s: &str| -> Vec<u16> {
            std::ffi::OsStr::new(s)
                .encode_wide()
                .chain(Some(0))
                .collect()
        };
        let (text, caption) = (wide(question), wide(title));
        // SAFETY: both strings end in a zero and outlive the call; no owner
        // window is allowed to be null.
        let answer = unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                caption.as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND,
            )
        };
        match answer {
            IDYES => Some(true),
            IDNO => Some(false),
            _ => None,
        }
    }
}

#[cfg(target_os = "macos")]
mod system_dialog {
    /// The text is an argument, never part of the script.
    const SCRIPT: &str = "on run argv
display dialog (item 2 of argv) with title (item 1 of argv) \
buttons {\"Not now\", \"Go back\"} default button \"Go back\" with icon caution
end run";

    pub fn ask(title: &str, question: &str) -> Option<bool> {
        let output = std::process::Command::new("/usr/bin/osascript")
            .args(["-e", SCRIPT, title, question])
            .output()
            .ok()?;
        let answer = String::from_utf8_lossy(&output.stdout);
        output.status.success().then(|| answer.contains("Go back"))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod system_dialog {
    use std::process::{Command, Stdio};

    /// Asks with the first dialog program there is.
    pub fn ask(title: &str, question: &str) -> Option<bool> {
        let screen = ["WAYLAND_DISPLAY", "DISPLAY"]
            .iter()
            .any(|v| std::env::var_os(v).is_some_and(|v| !v.is_empty()));
        if !screen {
            return None;
        }
        let zenity = [
            "--question",
            "--no-markup",
            "--ok-label=Go back",
            "--cancel-label=Not now",
            &format!("--title={title}"),
            &format!("--text={question}"),
        ];
        let kdialog = ["--title", title, "--warningyesno", question];
        ask_with("zenity", &zenity).or_else(|| ask_with("kdialog", &kdialog))
    }

    /// 0 is yes and 1 is no in both programs. Anything else, a missing program
    /// included, is no answer.
    pub(super) fn ask_with(program: &str, args: &[&str]) -> Option<bool> {
        let status = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?;
        match status.code() {
            Some(0) => Some(true),
            Some(1) => Some(false),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program and the one before it, as an update leaves them.
    fn updated(dir: &Path) -> PathBuf {
        let exe = dir.join("nexql-desktop");
        std::fs::write(&exe, "new").unwrap();
        std::fs::write(dir.join("nexql-desktop.old"), "old").unwrap();
        exe
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn a_failing_version_gives_way_to_the_one_before() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let exe = updated(dir.path());
        note_update(&data, "9.1.0").unwrap();

        // "Not now" leaves everything, so the question can come again.
        let asked = std::cell::RefCell::new(String::new());
        let no = |q: &str| {
            *asked.borrow_mut() = q.to_string();
            Some(false)
        };
        assert_eq!(offer(&exe, &data, "9.1.0", 3, no), Ok(false));
        assert!(asked.borrow().contains("9.1.0"), "{}", asked.borrow());
        assert!(asked.borrow().contains("3 times"));
        assert_eq!(read(&exe), "new");
        assert!(is_kept(&exe));

        assert_eq!(offer(&exe, &data, "9.1.0", 3, |_| Some(true)), Ok(true));
        assert_eq!(read(&exe), "old");
        assert!(!is_kept(&exe));
        // Where the version that is back removes it when it starts.
        assert_eq!(read(&dir.path().join("nexql-desktop.new")), "new");

        let history = UpdateHistory::load(&data);
        assert_eq!(history.failed, ["9.1.0"]);
        assert_eq!(history.updated_to, None);
        assert_eq!(take_went_back(&data).as_deref(), Some("9.1.0"));
        assert_eq!(take_went_back(&data), None, "told once");
        assert_eq!(UpdateHistory::load(&data).failed, ["9.1.0"]);

        // Nothing kept: no question.
        let asked = |_: &str| panic!("nothing to go back to");
        assert_eq!(offer(&exe, &data, "9.0.0", 3, asked), Ok(false));
        assert!(go_back(&exe, &data, "9.0.0").is_err());
        assert_eq!(read(&exe), "old");
    }

    #[test]
    fn without_a_way_to_ask_the_previous_version_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let exe = updated(dir.path());
        assert_eq!(offer(&exe, dir.path(), "9.1.0", 3, |_| None), Ok(true));
        assert_eq!(read(&exe), "old");
    }

    #[test]
    fn a_whole_mac_app_goes_back() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("NexQL Desktop.app");
        let exe = app.join("Contents/MacOS/nexql-desktop");
        let make = |app: &Path, text: &str| {
            std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
            std::fs::write(app.join("Contents/MacOS/nexql-desktop"), text).unwrap();
        };
        make(&app, "new");
        make(&mac_bundle::kept(&app), "old");
        go_back(&exe, dir.path(), "9.1.0").unwrap();
        assert_eq!(read(&exe), "old");
        assert!(mac_bundle::staged(&app).is_dir());
        assert!(!is_kept(&exe));
        // The app that is back cleans up after the other.
        mac_bundle::clean_up(&app);
        assert!(!mac_bundle::staged(&app).exists());
    }

    #[test]
    fn the_kept_build_goes_only_when_the_new_one_runs_well() {
        let dir = tempfile::tempdir().unwrap();
        let exe = updated(dir.path());
        note_update(dir.path(), "9.1.0").unwrap();
        // The version that installed the update is still running: the kept
        // build is its own.
        runs_well(&exe, dir.path(), "9.0.0").unwrap();
        assert!(is_kept(&exe));

        runs_well(&exe, dir.path(), "9.1.0").unwrap();
        assert!(!is_kept(&exe));
        assert_eq!(read(&exe), "new");
        assert_eq!(UpdateHistory::load(dir.path()), UpdateHistory::default());
    }

    #[test]
    fn a_build_kept_by_a_version_without_a_history_goes_too() {
        let dir = tempfile::tempdir().unwrap();
        let exe = updated(dir.path());
        runs_well(&exe, dir.path(), "1.0.0").unwrap();
        assert!(!is_kept(&exe));
        assert!(!dir.path().join(HISTORY_FILE).exists(), "nothing to record");
    }

    #[test]
    fn a_failed_version_that_runs_after_all_is_offered_again() {
        let dir = tempfile::tempdir().unwrap();
        let exe = updated(dir.path());
        go_back(&exe, dir.path(), "9.1.0").unwrap();
        // Another version running well says nothing about this one.
        runs_well(&exe, dir.path(), "9.0.0").unwrap();
        assert_eq!(UpdateHistory::load(dir.path()).failed, ["9.1.0"]);
        // Installed by hand, on a system that was repaired.
        runs_well(&exe, dir.path(), "9.1.0").unwrap();
        assert!(UpdateHistory::load(dir.path()).failed.is_empty());
    }

    #[test]
    fn a_trade_that_fails_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let exe = updated(dir.path());
        let missing = dir.path().join("absent");
        let aside = dir.path().join("aside");
        assert!(trade(&missing, &exe, &aside).is_err());
        assert_eq!(read(&exe), "new");
        assert!(!aside.exists());
        assert!(trade(&dir.path().join("nexql-desktop.old"), &missing, &aside).is_err());
        assert!(is_kept(&exe));
    }

    #[test]
    fn a_damaged_history_is_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(HISTORY_FILE), "{ not json").unwrap();
        assert_eq!(UpdateHistory::load(dir.path()), UpdateHistory::default());
        // A key from a later version does not lose the rest.
        let text = r#"{"failed":["9.1.0"],"later":1}"#;
        std::fs::write(dir.path().join(HISTORY_FILE), text).unwrap();
        assert_eq!(UpdateHistory::load(dir.path()).failed, ["9.1.0"]);
    }

    #[test]
    fn rolling_back_by_hand_names_the_version_that_left() {
        let dir = tempfile::tempdir().unwrap();
        let exe = updated(dir.path());
        note_update(dir.path(), "9.1.0").unwrap();
        let said = roll_back_now(&exe, dir.path()).unwrap();
        assert!(said.contains("9.1.0"), "{said}");
        assert_eq!(read(&exe), "old");
        assert!(roll_back_now(&exe, dir.path()).is_err(), "only once");
        let packaged = roll_back_now(Path::new("/usr/bin/nexql-desktop"), dir.path());
        assert!(packaged.unwrap_err().contains("system-package"));
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn a_dialog_program_answers_or_is_skipped() {
        use system_dialog::ask_with;
        assert_eq!(ask_with("true", &[]), Some(true));
        assert_eq!(ask_with("false", &[]), Some(false));
        assert_eq!(ask_with("sh", &["-c", "exit 5"]), None);
        assert_eq!(ask_with("nexql-no-such-dialog", &[]), None);
    }
}
