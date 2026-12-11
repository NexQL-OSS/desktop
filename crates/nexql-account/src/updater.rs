use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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

/// Download artifact descriptor inside a release manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactEntry {
    pub url: String,
    pub sha256: String,
}

/// Unsigned release manifest payload (`latest.json` inner document).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub version: String,
    pub channel: UpdateChannel,
    pub rollout_percent: u8,
    pub kill_switch: bool,
    pub published_at: String,
    pub artifacts: BTreeMap<String, ArtifactEntry>,
}

/// Ed25519-signed release manifest wrapper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedManifest {
    pub alg: String,
    pub kid: String,
    pub payload: String,
    pub sig: String,
}

/// Signs `manifest` using Ed25519 over the canonical JSON bytes.
pub fn sign_manifest(
    manifest: &ReleaseManifest,
    kid: &str,
    signing_key: &SigningKey,
) -> Result<SignedManifest, AccountError> {
    let json = serde_json::to_vec(manifest)?;
    let sig = signing_key.sign(&json);
    Ok(SignedManifest {
        alg: "Ed25519".to_string(),
        kid: kid.to_string(),
        payload: URL_SAFE_NO_PAD.encode(&json),
        sig: URL_SAFE_NO_PAD.encode(sig.to_bytes()),
    })
}

/// Verifies `signed` against `keyring` using strict Ed25519 signature verification.
pub fn verify_manifest(
    signed: &SignedManifest,
    keyring: &BTreeMap<String, VerifyingKey>,
) -> Result<ReleaseManifest, AccountError> {
    if signed.alg != "Ed25519" {
        return Err(AccountError::UnsupportedAlgorithm(signed.alg.clone()));
    }
    let verifying_key = keyring
        .get(&signed.kid)
        .ok_or_else(|| AccountError::UnknownKeyId(signed.kid.clone()))?;
    let payload_bytes = URL_SAFE_NO_PAD.decode(&signed.payload)?;
    let sig_bytes = URL_SAFE_NO_PAD.decode(&signed.sig)?;
    let signature =
        Signature::from_slice(&sig_bytes).map_err(|_| AccountError::InvalidSignature)?;

    verifying_key
        .verify_strict(&payload_bytes, &signature)
        .map_err(|_| AccountError::InvalidSignature)?;

    Ok(serde_json::from_slice(&payload_bytes)?)
}

/// Computes deterministic per-device staged rollout eligibility from
/// `SHA-256(device_id + ":" + version)[..4] % 100 < rollout_percent`.
pub fn is_in_rollout_bucket(device_id: &str, version: &str, rollout_percent: u8) -> bool {
    if rollout_percent == 0 {
        return false;
    }
    if rollout_percent >= 100 {
        return true;
    }
    let digest = Sha256::digest(format!("{device_id}:{version}").as_bytes());
    let bucket = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 100;
    bucket < u32::from(rollout_percent)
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
    if normalized.contains("WindowsApps") {
        return Some(PackageManager::Winget);
    }
    if normalized.starts_with("/usr/bin/") || normalized.starts_with("/usr/lib/") {
        return Some(PackageManager::SystemUsr);
    }
    None
}

/// Decision returned by [`evaluate_update`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateDecision {
    Eligible {
        version: String,
        channel: UpdateChannel,
    },
    KillSwitchActive,
    DeferredByRollout {
        rollout_percent: u8,
    },
    ManagedByPackageManager(PackageManager),
    UpToDate,
}

/// Evaluates whether the running binary should download and apply `manifest`.
pub fn evaluate_update(
    current_version: &str,
    device_id: &str,
    exe_path: &Path,
    manifest: &ReleaseManifest,
) -> UpdateDecision {
    if let Some(pm) = detect_package_manager(exe_path) {
        return UpdateDecision::ManagedByPackageManager(pm);
    }
    if manifest.kill_switch {
        return UpdateDecision::KillSwitchActive;
    }
    if current_version == manifest.version {
        return UpdateDecision::UpToDate;
    }
    if !is_in_rollout_bucket(device_id, &manifest.version, manifest.rollout_percent) {
        return UpdateDecision::DeferredByRollout {
            rollout_percent: manifest.rollout_percent,
        };
    }
    UpdateDecision::Eligible {
        version: manifest.version.clone(),
        channel: manifest.channel,
    }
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
    use crate::license::generate_signing_keypair;

    fn sample_manifest(rollout_percent: u8, kill_switch: bool) -> ReleaseManifest {
        let mut artifacts = BTreeMap::new();
        artifacts.insert(
            "linux-x86_64".to_string(),
            ArtifactEntry {
                url: "https://downloads.nexql.dev/desktop/0.2.0/nexql-desktop-linux-x86_64.tar.gz"
                    .to_string(),
                sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
                    .to_string(),
            },
        );
        ReleaseManifest {
            version: "0.2.0".to_string(),
            channel: UpdateChannel::Stable,
            rollout_percent,
            kill_switch,
            published_at: "2026-12-11T00:00:00Z".to_string(),
            artifacts,
        }
    }

    #[test]
    fn manifest_ed25519_verification_and_kill_switch() {
        let (sk, vk) = generate_signing_keypair().unwrap();
        let mut keyring = BTreeMap::new();
        keyring.insert("release-2026".to_string(), vk);

        let manifest = sample_manifest(100, true);
        let signed = sign_manifest(&manifest, "release-2026", &sk).unwrap();
        let verified = verify_manifest(&signed, &keyring).unwrap();
        assert_eq!(verified, manifest);

        // Tampered payload fails strict Ed25519 verification.
        let mut tampered = signed.clone();
        tampered.payload.pop();
        tampered.payload.push(if signed.payload.ends_with('A') {
            'B'
        } else {
            'A'
        });
        assert!(matches!(
            verify_manifest(&tampered, &keyring),
            Err(AccountError::InvalidSignature)
        ));

        // Kill switch blocks upgrade even at 100% rollout.
        assert_eq!(
            evaluate_update(
                "0.1.0",
                "dev-1",
                Path::new("/home/user/.local/bin/nexql-desktop"),
                &verified
            ),
            UpdateDecision::KillSwitchActive
        );
    }

    #[test]
    fn staged_rollout_bucketing_is_deterministic_and_monotonic() {
        let device = "2d65e3b0-64c0-4a93-bf4b-5e01f2d9b811";
        let version = "0.2.0";

        assert!(!is_in_rollout_bucket(device, version, 0));
        assert!(is_in_rollout_bucket(device, version, 100));

        // Monotonicity across 10% -> 50% -> 100%.
        let at_10 = is_in_rollout_bucket(device, version, 10);
        let at_50 = is_in_rollout_bucket(device, version, 50);
        let at_100 = is_in_rollout_bucket(device, version, 100);
        if at_10 {
            assert!(at_50);
        }
        assert!(at_100);

        // Repeated calls are deterministic.
        assert_eq!(at_50, is_in_rollout_bucket(device, version, 50));

        // Version up-to-date check and rollout deferral check.
        let m_zero = sample_manifest(0, false);
        assert_eq!(
            evaluate_update(
                "0.1.0",
                device,
                Path::new("/home/user/.local/bin/nexql-desktop"),
                &m_zero
            ),
            UpdateDecision::DeferredByRollout { rollout_percent: 0 }
        );
        let m_full = sample_manifest(100, false);
        assert_eq!(
            evaluate_update(
                "0.2.0",
                device,
                Path::new("/home/user/.local/bin/nexql-desktop"),
                &m_full
            ),
            UpdateDecision::UpToDate
        );
    }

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

        let manifest = sample_manifest(100, false);
        assert_eq!(
            evaluate_update(
                "0.1.0",
                "dev-1",
                Path::new("/usr/bin/nexql-desktop"),
                &manifest
            ),
            UpdateDecision::ManagedByPackageManager(PackageManager::SystemUsr)
        );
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
