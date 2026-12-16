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
            let store = StateStore::open(&db, privacy, &key).map_err(|e| e.to_string())?;
            Ok((
                store,
                Some(format!(
                    "The old history database did not match its key. It was moved to {}",
                    aside.display()
                )),
            ))
        }
        Err(e) => memory_only(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_256_bits_and_differ() {
        let (a, b) = (random_key(), random_key());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }

    #[test]
    fn the_same_key_opens_the_database_again_and_it_is_not_plaintext() {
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
}
