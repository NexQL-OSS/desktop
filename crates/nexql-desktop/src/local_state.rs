//! Opens the encrypted local database. Its key lives in the OS keyring (or the
//! shared crate's encrypted-file fallback), never next to the data in the clear.

use std::path::Path;

use nexql_conn::{resolve_stored_profile_password, store_profile_password};
use nexql_hub::write_private_atomic;
use nexql_state::{PrivacyMode, StateError, StateStore};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

const KEY_ID: &str = "nexql-desktop-state-key";

#[derive(Serialize, Deserialize)]
struct KeyRef {
    provider: String,
    password_file: Option<String>,
}

/// 256 bits from the system's random source on every platform (a v4 UUID
/// carries 122 random bits, so three of them are hashed together).
fn random_key() -> String {
    let mut hash = Sha256::new();
    for _ in 0..3 {
        hash.update(Uuid::new_v4().as_bytes());
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn load_or_create_key(data_dir: &Path) -> Result<String, String> {
    let ref_path = data_dir.join("state-key.json");
    match std::fs::read_to_string(&ref_path) {
        Ok(raw) => {
            let key_ref: KeyRef = serde_json::from_str(&raw)
                .map_err(|e| format!("{} is damaged: {e}", ref_path.display()))?;
            resolve_stored_profile_password(
                KEY_ID,
                key_ref.password_file.as_deref().map(Path::new),
                Some(&key_ref.provider),
            )
            .map_err(|e| e.to_string())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key = random_key();
            let stored = store_profile_password(KEY_ID, &key).map_err(|e| e.to_string())?;
            let key_ref = KeyRef {
                provider: stored.provider,
                password_file: stored.password_file,
            };
            std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
            let json = serde_json::to_vec(&key_ref).map_err(|e| e.to_string())?;
            write_private_atomic(&ref_path, &json).map_err(|e| e.to_string())?;
            Ok(key)
        }
        Err(e) => Err(format!("cannot read {}: {e}", ref_path.display())),
    }
}

/// Opens the state database. If the key cannot be read, nothing on disk is
/// touched and this run keeps its history in memory only. The second value is a
/// warning to show the user.
pub fn open(data_dir: &Path, privacy: PrivacyMode) -> Result<(StateStore, Option<String>), String> {
    let memory_only = |why: String| {
        StateStore::open_in_memory(privacy)
            .map(|store| {
                (
                    store,
                    Some(format!(
                        "History and open tabs will not be saved this time: {why}"
                    )),
                )
            })
            .map_err(|e| e.to_string())
    };
    let key = match load_or_create_key(data_dir) {
        Ok(key) => key,
        Err(why) => return memory_only(why),
    };
    let db = data_dir.join("state.db");
    match StateStore::open(&db, privacy, &key) {
        Ok(store) => Ok((store, None)),
        Err(StateError::BadKey) => {
            // Keep the unreadable file: the right key may still turn up.
            let aside = data_dir.join(format!(
                "state.db.unreadable-{}",
                chrono::Utc::now().timestamp()
            ));
            std::fs::rename(&db, &aside).map_err(|e| e.to_string())?;
            // The newest entries may still be in the write-ahead log.
            for end in ["-wal", "-shm"] {
                let _ = std::fs::rename(with_end(&db, end), with_end(&aside, end));
            }
            let store = StateStore::open(&db, privacy, &key).map_err(|e| e.to_string())?;
            Ok((
                store,
                Some(format!(
                    "The old history database did not match its key. It was moved to {}",
                    aside.display()
                )),
            ))
        }
        // Written by a newer version that says this one must not touch it.
        Err(e @ StateError::TooNew { .. }) => {
            let copy = nexql_state::latest_backup(&db).map_or_else(String::new, |copy| {
                format!(
                    " To go on with the copy made before that update, close NexQL, move {} to a safe place and rename {} to state.db.",
                    db.display(),
                    copy.display()
                )
            });
            memory_only(format!("{e}.{copy}"))
        }
        Err(e) => memory_only(e.to_string()),
    }
}

fn with_end(path: &Path, end: &str) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(end);
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key is stored under one name for the whole computer, so a test
    /// that makes one must not run beside a test that reads one.
    fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
        static KEY: std::sync::Mutex<()> = std::sync::Mutex::new(());
        KEY.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn keys_are_256_bits_and_differ() {
        let (a, b) = (random_key(), random_key());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }

    #[test]
    fn the_same_key_opens_the_database_again_and_it_is_not_plaintext() {
        let _key = one_at_a_time();
        let dir = tempfile::tempdir().unwrap();
        let (store, warning) = open(dir.path(), PrivacyMode::Standard).unwrap();
        assert_eq!(warning, None);
        drop(store);
        let (_, warning) = open(dir.path(), PrivacyMode::Standard).unwrap();
        assert_eq!(warning, None);
        let bytes = std::fs::read(dir.path().join("state.db")).unwrap();
        assert!(!bytes.starts_with(b"SQLite format 3"));
        let key_ref = std::fs::read_to_string(dir.path().join("state-key.json")).unwrap();
        assert!(key_ref.contains("provider"));
    }

    #[test]
    fn a_damaged_key_reference_never_destroys_the_database() {
        let _key = one_at_a_time();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("state.db"), b"precious").unwrap();
        std::fs::write(dir.path().join("state-key.json"), b"not json").unwrap();
        let (_, warning) = open(dir.path(), PrivacyMode::Standard).unwrap();
        assert!(warning.unwrap().contains("will not be saved"));
        assert_eq!(
            std::fs::read(dir.path().join("state.db")).unwrap(),
            b"precious"
        );
    }

    #[test]
    fn a_database_for_a_newer_app_is_left_alone_and_the_copy_is_named() {
        let _key = one_at_a_time();
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let (store, _) = open(dir.path(), PrivacyMode::Standard).unwrap();
        store
            .with_connection(|conn| {
                conn.execute_batch(
                    "UPDATE state_meta SET value = '9999' WHERE key = 'min_reader_version'; \
                     INSERT INTO state_meta VALUES ('min_reader_app', '2.0.0'); \
                     PRAGMA wal_checkpoint(TRUNCATE);",
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);
        std::fs::write(dir.path().join("state.db.v2.bak"), b"copy").unwrap();
        let before = std::fs::read(&db).unwrap();

        let (_, warning) = open(dir.path(), PrivacyMode::Standard).unwrap();
        let warning = warning.unwrap();
        for part in ["will not be saved", "2.0.0 or newer", "state.db.v2.bak"] {
            assert!(warning.contains(part), "{warning}");
        }
        assert_eq!(std::fs::read(&db).unwrap(), before);
        let aside = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains("unreadable"));
        assert!(!aside, "it is not a wrong key");
    }

    /// The app was killed, so its newest entry is only in the write-ahead
    /// log, and then the key file was replaced.
    #[test]
    fn a_database_moved_aside_keeps_its_newest_entries() {
        let _key = one_at_a_time();
        let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (store, _) = open(dir.path(), PrivacyMode::Standard).unwrap();
        store
            .record_audit(&nexql_state::NewAuditEntry {
                actor: "me".into(),
                profile_id: "p".into(),
                database_name: "db".into(),
                access_mode: "READ".into(),
                action: "query".into(),
                sql: "SELECT 1".into(),
                approved_by: None,
                created_at: 1,
            })
            .unwrap();
        let there = other.path().join("state.db");
        for end in ["", "-wal"] {
            let from = with_end(&dir.path().join("state.db"), end);
            std::fs::copy(from, with_end(&there, end)).unwrap();
        }
        assert!(std::fs::metadata(with_end(&there, "-wal")).unwrap().len() > 0);

        // Stored under one name for the whole computer: the next line makes
        // a new one.
        let key = load_or_create_key(dir.path()).unwrap();
        let (new, warning) = open(other.path(), PrivacyMode::Standard).unwrap();
        assert!(warning.unwrap().contains("did not match its key"));
        assert!(new.list_audit(10).unwrap().is_empty());

        let aside = std::fs::read_dir(other.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                let name = p.to_string_lossy();
                name.contains("unreadable") && !name.ends_with("-wal") && !name.ends_with("-shm")
            })
            .unwrap();
        let found = StateStore::open(&aside, PrivacyMode::Standard, &key).unwrap();
        assert_eq!(found.list_audit(10).unwrap().len(), 1);
    }
}
