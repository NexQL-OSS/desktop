//! Updating a macOS app as a whole.
//!
//! An app is a folder: the program, its `Info.plist` with the version, and a
//! signature over all of it. Swapping only the program, as versions before
//! 0.3 did, leaves the old version in `Info.plist` and a signature that no
//! longer matches. So the whole `.app` is replaced, with two renames.
//!
//! Nothing here is limited to macOS except the tools that unpack and check
//! the app, so the rest is tested on every platform.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `.app` that `exe` is the program of, if it is in one.
pub fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    let is_app = macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && app.extension().is_some_and(|e| e == "app");
    is_app.then(|| app.to_path_buf())
}

/// macOS runs an app that was never moved out of its download from a
/// read-only copy elsewhere, which cannot be replaced.
pub fn is_translocated(app: &Path) -> bool {
    app.components()
        .any(|c| c.as_os_str() == "AppTranslocation")
}

/// `CFBundleShortVersionString` of an app. Our own file is XML with each key
/// and value on a line; one macOS rewrote as binary has no answer here.
pub fn bundle_version(app: &Path) -> Option<String> {
    let plist = std::fs::read_to_string(app.join("Contents/Info.plist")).ok()?;
    let after = plist
        .split("<key>CFBundleShortVersionString</key>")
        .nth(1)?;
    let value = after.trim_start().strip_prefix("<string>")?;
    Some(value.split("</string>").next()?.trim().to_string())
}

/// Hidden, so that Applications does not show two of them.
fn beside(app: &Path, end: &str) -> PathBuf {
    let name = app.file_name().unwrap_or_default().to_string_lossy();
    app.with_file_name(format!(".{name}.{end}"))
}

/// Where the app that an update replaced is kept.
pub fn kept(app: &Path) -> PathBuf {
    beside(app, "old")
}

/// Where an app waits to be put in place, or to be removed.
pub fn staged(app: &Path) -> PathBuf {
    beside(app, "new")
}

/// Puts `new` in the place of `app`, and keeps the replaced one as [`kept`].
/// On failure `app` is as it was.
pub fn replace(new: &Path, app: &Path) -> Result<(), String> {
    let (staged, old) = (staged(app), kept(app));
    for left in [&staged, &old] {
        if left.exists() {
            std::fs::remove_dir_all(left)
                .map_err(|e| format!("cannot remove {}: {e}", left.display()))?;
        }
    }
    // Next to the app first: only a rename within one volume cannot stop
    // half-way.
    if std::fs::rename(new, &staged).is_err()
        && let Err(e) = copy_app(new, &staged)
    {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(format!("cannot stage the update: {e}"));
    }
    if let Err(e) = std::fs::rename(app, &old) {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(format!("cannot move the current app: {e}"));
    }
    if let Err(e) = std::fs::rename(&staged, app) {
        let _ = std::fs::rename(&old, app);
        let _ = std::fs::remove_dir_all(&staged);
        return Err(format!("cannot place the new app: {e}"));
    }
    Ok(())
}

/// Removes what an update or a way back left behind, but not the [`kept`] app.
pub fn clean_up(app: &Path) {
    let _ = std::fs::remove_dir_all(staged(app));
}

fn run(command: &mut Command) -> Result<String, String> {
    let output = command.output().map_err(|e| e.to_string())?;
    // codesign writes what it has to say to stderr.
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        Ok(text)
    } else {
        Err(text.trim().to_string())
    }
}

/// `ditto` keeps links, permissions and extended attributes, all of which the
/// signature covers.
#[cfg(target_os = "macos")]
fn copy_app(from: &Path, to: &Path) -> Result<(), String> {
    run(Command::new("/usr/bin/ditto").arg(from).arg(to)).map(drop)
}

#[cfg(not(target_os = "macos"))]
fn copy_app(from: &Path, to: &Path) -> Result<(), String> {
    run(Command::new("cp").arg("-R").arg(from).arg(to)).map(drop)
}

/// Unpacks a zipped app made by `packaging/macos/build-dmg.sh`.
pub fn unpack(archive: &Path, into: &Path) -> Result<(), String> {
    run(Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(archive)
        .arg(into))
    .map(drop)
    .map_err(|e| format!("unpacking failed: {e}"))
}

/// The one `.app` in `dir`.
pub fn find_app(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_dir() && p.extension().is_some_and(|e| e == "app"))
}

/// The developer team in the output of `codesign -dv`. An app signed without
/// a certificate has none.
fn team(details: &str) -> Option<&str> {
    details
        .lines()
        .find_map(|l| l.strip_prefix("TeamIdentifier="))
        .map(str::trim)
        .filter(|team| !team.is_empty() && *team != "not set")
}

/// Refuses an app whose signature does not match its contents, or that was
/// not signed by whoever signed the one it replaces.
pub fn check_signature(new: &Path, current: &Path) -> Result<(), String> {
    let codesign = "/usr/bin/codesign";
    run(Command::new(codesign)
        .args(["--verify", "--deep", "--strict"])
        .arg(new))
    .map_err(|e| format!("the update's signature is not valid: {e}"))?;
    let details = |app: &Path| run(Command::new(codesign).arg("-dv").arg(app)).unwrap_or_default();
    same_team(team(&details(current)), team(&details(new)))
}

fn same_team(current: Option<&str>, new: Option<&str>) -> Result<(), String> {
    match current {
        Some(team) if new != Some(team) => {
            Err("the update is not signed by the developer of this app".to_string())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_app(dir: &Path, version: &str) -> PathBuf {
        let app = dir.join("NexQL Desktop.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        let plist = include_str!("../../../packaging/macos/Info.plist");
        std::fs::write(
            app.join("Contents/Info.plist"),
            plist.replace("@VERSION@", version),
        )
        .unwrap();
        std::fs::write(app.join("Contents/MacOS/nexql-desktop"), version).unwrap();
        app
    }

    #[test]
    fn an_app_is_known_by_its_layout() {
        let app = Path::new("/Applications/NexQL Desktop.app");
        assert_eq!(
            bundle_of(&app.join("Contents/MacOS/nexql-desktop")).as_deref(),
            Some(app)
        );
        for exe in [
            "/usr/local/bin/nexql-desktop",
            "/x/Contents/MacOS/nexql-desktop",
            "/x/Thing.app/Contents/Helpers/nexql-desktop",
            "nexql-desktop",
        ] {
            assert_eq!(bundle_of(Path::new(exe)), None, "{exe}");
        }
        assert!(is_translocated(Path::new(
            "/private/var/folders/a/b/T/AppTranslocation/1-2/d/NexQL Desktop.app"
        )));
        assert!(!is_translocated(app));
    }

    #[test]
    fn the_whole_app_is_replaced_and_the_old_one_kept() {
        let dir = tempfile::tempdir().unwrap();
        let app = make_app(dir.path(), "0.3.0");
        let new = make_app(&dir.path().join("unpacked"), "0.4.0");
        assert_eq!(bundle_version(&app).as_deref(), Some("0.3.0"));

        replace(&new, &app).unwrap();
        assert_eq!(bundle_version(&app).as_deref(), Some("0.4.0"));
        assert_eq!(
            std::fs::read_to_string(app.join("Contents/MacOS/nexql-desktop")).unwrap(),
            "0.4.0"
        );
        let old = kept(&app);
        assert_eq!(bundle_version(&old).as_deref(), Some("0.3.0"));

        // Going back needs the old one after the next start too.
        make_app(&dir.path().join("again"), "0.5.0");
        std::fs::rename(dir.path().join("again/NexQL Desktop.app"), staged(&app)).unwrap();
        clean_up(&app);
        assert!(!staged(&app).exists() && app.exists());
        assert_eq!(bundle_version(&old).as_deref(), Some("0.3.0"));
    }

    #[test]
    fn a_failed_replacement_leaves_the_app_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let app = make_app(dir.path(), "0.3.0");
        let err = replace(&dir.path().join("missing.app"), &app).unwrap_err();
        assert!(err.starts_with("cannot stage"), "{err}");
        assert_eq!(bundle_version(&app).as_deref(), Some("0.3.0"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn an_update_has_to_come_from_the_same_team() {
        let signed = "Executable=/x\nTeamIdentifier=ABCDE12345\nSealed Resources=none";
        assert_eq!(team(signed), Some("ABCDE12345"));
        assert_eq!(team("TeamIdentifier=not set"), None);
        assert_eq!(team(""), None);
        assert!(same_team(None, None).is_ok());
        assert!(same_team(None, Some("A")).is_ok(), "the first signed one");
        assert!(same_team(Some("A"), Some("A")).is_ok());
        assert!(same_team(Some("A"), Some("B")).is_err());
        assert!(same_team(Some("A"), None).is_err());
    }

    /// The real tools, on the signature every Mac can make.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_zipped_app_unpacks_with_its_signature_and_a_changed_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let app = make_app(dir.path(), "0.4.0");
        std::fs::copy("/usr/bin/true", app.join("Contents/MacOS/nexql-desktop")).unwrap();
        run(Command::new("/usr/bin/codesign")
            .args(["--force", "--deep", "--sign", "-"])
            .arg(&app))
        .unwrap();
        let zip = dir.path().join("app.zip");
        run(Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(&app)
            .arg(&zip))
        .unwrap();
        let work = dir.path().join("unpacked");
        unpack(&zip, &work).unwrap();
        let new = find_app(&work).unwrap();
        check_signature(&new, &app).unwrap();
        std::fs::write(new.join("Contents/Info.plist"), "changed").unwrap();
        assert!(check_signature(&new, &app).is_err());
    }
}
