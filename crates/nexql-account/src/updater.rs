use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::AccountError;

const BOOT_PENDING_FILE: &str = ".boot-pending";
const ROLLBACK_CRASH_THRESHOLD: u32 = 2;

/// Release update channels selectable in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
    Nightly,
}

impl UpdateChannel {
    pub const ALL: [Self; 3] = [Self::Stable, Self::Beta, Self::Nightly];

    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "Stable",
            Self::Beta => "Beta",
            Self::Nightly => "Nightly",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
            Self::Nightly => "nightly",
        }
    }
}

/// External package managers that own upgrades when present.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageManager {
    SystemUsr,
    Flatpak,
    Homebrew,
    Winget,
}

impl PackageManager {
    pub fn label(self) -> &'static str {
        match self {
            Self::SystemUsr => "system-package",
            Self::Flatpak => "flatpak",
            Self::Homebrew => "homebrew",
            Self::Winget => "winget",
        }
    }
}

/// Where Homebrew keeps its casks, on Apple silicon and on Intel.
const CASKROOMS: [&str; 2] = ["/opt/homebrew/Caskroom", "/usr/local/Caskroom"];

/// True for an app in an Applications folder that a cask put there.
fn from_cask(exe: &str, caskrooms: &[&Path]) -> bool {
    exe.contains("/Applications/")
        && exe.contains(".app/Contents/MacOS/")
        && caskrooms
            .iter()
            .any(|room| room.join("nexql-desktop").is_dir())
}

/// Detects if `exe_path` is managed by an OS package manager so the built-in
/// self-updater defers cleanly rather than overwriting package-owned binaries.
pub fn detect_package_manager(exe_path: &Path) -> Option<PackageManager> {
    let raw = exe_path.to_string_lossy();
    let normalized = raw.replace('\\', "/");

    if normalized.starts_with("/app/bin/")
        || normalized.contains("/.flatpak-info")
        || Path::new("/.flatpak-info").exists()
    {
        return Some(PackageManager::Flatpak);
    }
    if normalized.contains("/opt/homebrew/") || normalized.contains("/usr/local/Caskroom/") {
        return Some(PackageManager::Homebrew);
    }
    // A cask moves the app to /Applications, so its path says nothing. What
    // Homebrew keeps about it stays in the Caskroom.
    if from_cask(&normalized, &CASKROOMS.map(Path::new)) {
        return Some(PackageManager::Homebrew);
    }
    if normalized.contains("WindowsApps") {
        return Some(PackageManager::Winget);
    }
    if normalized.starts_with("/usr/bin/") || normalized.starts_with("/usr/lib/") {
        return Some(PackageManager::SystemUsr);
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct BootPendingState {
    version: String,
    attempts: u32,
}

/// Crash-loop detection outcome reported by [`BootGuard::record_boot_start`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootStatus {
    Clean,
    PreviousCrashDetected { attempts: u32 },
    RollbackRequired { attempts: u32 },
}

/// Manages `data_dir/.boot-pending` (`0600`) for crash-loop rollback detection.
pub struct BootGuard;

impl BootGuard {
    pub fn record_boot_start(data_dir: &Path, version: &str) -> Result<BootStatus, AccountError> {
        fs::create_dir_all(data_dir)?;
        let path = data_dir.join(BOOT_PENDING_FILE);

        let (state, status) = if path.exists() {
            let bytes = fs::read(&path)?;
            match serde_json::from_slice::<BootPendingState>(&bytes) {
                Ok(prev) if prev.version == version => {
                    let attempts = prev.attempts.saturating_add(1);
                    let status = if attempts >= ROLLBACK_CRASH_THRESHOLD {
                        BootStatus::RollbackRequired { attempts }
                    } else {
                        BootStatus::PreviousCrashDetected { attempts }
                    };
                    (
                        BootPendingState {
                            version: version.to_string(),
                            attempts,
                        },
                        status,
                    )
                }
                Ok(prev) => (
                    BootPendingState {
                        version: version.to_string(),
                        attempts: 1,
                    },
                    BootStatus::PreviousCrashDetected {
                        attempts: prev.attempts,
                    },
                ),
                Err(_) => (
                    BootPendingState {
                        version: version.to_string(),
                        attempts: 1,
                    },
                    BootStatus::PreviousCrashDetected { attempts: 1 },
                ),
            }
        } else {
            (
                BootPendingState {
                    version: version.to_string(),
                    attempts: 1,
                },
                BootStatus::Clean,
            )
        };

        let json = serde_json::to_vec_pretty(&state)?;
        nexql_hub::write_private_atomic(&path, &json)?;
        Ok(status)
    }

    pub fn confirm_boot_healthy(data_dir: &Path) -> Result<(), AccountError> {
        let path = data_dir.join(BOOT_PENDING_FILE);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn package_manager_guard_detects_managed_installs() {
        assert_eq!(
            detect_package_manager(Path::new("/app/bin/nexql-desktop")),
            Some(PackageManager::Flatpak)
        );
        assert_eq!(
            detect_package_manager(Path::new("/opt/homebrew/bin/nexql-desktop")),
            Some(PackageManager::Homebrew)
        );
        assert_eq!(
            detect_package_manager(Path::new(
                "C:\\Program Files\\WindowsApps\\nexql-desktop.exe"
            )),
            Some(PackageManager::Winget)
        );
        assert_eq!(
            detect_package_manager(Path::new("/usr/bin/nexql-desktop")),
            Some(PackageManager::SystemUsr)
        );
        assert_eq!(
            detect_package_manager(Path::new("/home/ric-v/.local/bin/nexql-desktop")),
            None
        );
    }

    #[test]
    fn an_app_installed_by_a_cask_is_left_to_homebrew() {
        let room = tempdir().unwrap();
        let app = "/Applications/NexQL Desktop.app/Contents/MacOS/nexql-desktop";
        assert!(!from_cask(app, &[room.path()]), "installed from the .dmg");
        fs::create_dir(room.path().join("nexql-desktop")).unwrap();
        assert!(from_cask(app, &[Path::new("/none"), room.path()]));
        assert!(from_cask(
            "/Users/a/Applications/NexQL Desktop.app/Contents/MacOS/nexql-desktop",
            &[room.path()]
        ));
        // Another copy beside it, such as one built from source.
        assert!(!from_cask("/Users/a/bin/nexql-desktop", &[room.path()]));
    }

    #[test]
    fn boot_guard_triggers_rollback_after_consecutive_crashes() {
        let dir = tempdir().unwrap();

        assert_eq!(
            BootGuard::record_boot_start(dir.path(), "0.2.0").unwrap(),
            BootStatus::Clean
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(dir.path().join(BOOT_PENDING_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Second start without confirm_boot_healthy hits threshold >= 2.
        assert_eq!(
            BootGuard::record_boot_start(dir.path(), "0.2.0").unwrap(),
            BootStatus::RollbackRequired { attempts: 2 }
        );

        // Healthy confirmation clears .boot-pending so next boot is Clean again.
        BootGuard::confirm_boot_healthy(dir.path()).unwrap();
        assert_eq!(
            BootGuard::record_boot_start(dir.path(), "0.2.0").unwrap(),
            BootStatus::Clean
        );
    }
}
