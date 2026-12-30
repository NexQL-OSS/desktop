//! API keys for AI providers.
//!
//! A key the person types in Settings goes to the OS keyring (the Secret
//! Service on Linux), or to an encrypted file under `~/.config/nexql/secrets`
//! when no keyring is running. It is never written to `settings.json`, logs or
//! the state database. An environment variable still works as a fallback
//! (`nexql_ai::resolve_effective_api_key`).
//!
//! The functions block on the keyring: call them from `spawn_blocking`, not
//! from the UI thread.

use std::path::Path;

use nexql_ai::AiProviderKind;
use nexql_conn::secret_encrypted::secret_relative_path;
use nexql_conn::{
    delete_encrypted_profile_password, resolve_encrypted_profile_password,
    resolve_keyring_password, store_profile_password,
};

/// Where a saved key lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyHome {
    Keyring,
    EncryptedFile,
}

impl KeyHome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Keyring => "your OS keyring",
            Self::EncryptedFile => "an encrypted file (no OS keyring found)",
        }
    }
}

fn entry_name(kind: AiProviderKind) -> String {
    format!("ai-key-{}", kind.id())
}

/// Saves `key` for `kind`.
pub fn save_key(kind: AiProviderKind, key: &str) -> Result<KeyHome, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("The key is empty.".into());
    }
    if key.chars().any(char::is_whitespace) {
        return Err(
            "A key has no spaces. Check that you copied all of it and nothing else.".into(),
        );
    }
    store_named(&entry_name(kind), key)
}

/// Saves a secret under `name`: the OS keyring, else an encrypted file.
pub(crate) fn store_named(name: &str, value: &str) -> Result<KeyHome, String> {
    let stored =
        store_profile_password(name, value).map_err(|e| format!("Could not store the key: {e}"))?;
    Ok(if stored.provider == "keyring" {
        KeyHome::Keyring
    } else {
        KeyHome::EncryptedFile
    })
}

/// The saved key for `kind`, with where it was found.
pub fn load_key(kind: AiProviderKind) -> Option<(String, KeyHome)> {
    load_named(&entry_name(kind))
}

/// The secret saved under `name`, with where it was found.
pub(crate) fn load_named(name: &str) -> Option<(String, KeyHome)> {
    if let Ok(key) = resolve_keyring_password(name)
        && !key.trim().is_empty()
    {
        return Some((key, KeyHome::Keyring));
    }
    let rel = secret_relative_path(name);
    resolve_encrypted_profile_password(name, Path::new(&rel))
        .ok()
        .filter(|k| !k.trim().is_empty())
        .map(|k| (k, KeyHome::EncryptedFile))
}

/// Removes every saved copy of the key for `kind`.
pub fn delete_key(kind: AiProviderKind) {
    delete_named(&entry_name(kind));
}

/// Removes every saved copy of the secret under `name`.
pub(crate) fn delete_named(name: &str) {
    // Test builds keep the OS keyring out of reach (see `isolated-credentials`).
    #[cfg(not(test))]
    if let Ok(entry) = keyring::Entry::new("nexql-mcp", name) {
        let _ = entry.delete_credential();
    }
    let rel = secret_relative_path(name);
    delete_encrypted_profile_password(Some(Path::new(&rel)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_and_spaced_keys_before_touching_storage() {
        assert!(save_key(AiProviderKind::OpenAi, "  ").is_err());
        assert!(save_key(AiProviderKind::OpenAi, "sk-a b").is_err());
    }

    #[test]
    fn a_saved_key_is_found_and_can_be_deleted() {
        // Test builds route credentials to an encrypted file in a temp directory.
        save_key(AiProviderKind::Mistral, "mk-test-123").unwrap();
        let (key, _) = load_key(AiProviderKind::Mistral).unwrap();
        assert_eq!(key, "mk-test-123");
        delete_key(AiProviderKind::Mistral);
        assert!(load_key(AiProviderKind::Mistral).is_none());
    }
}
