use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::error::AccountError;

const SYNC_INFO: &[u8] = b"nexql-desktop-sync-v1";
const SYNC_VERSION: u8 = 1;

/// Zero-knowledge encrypted sync envelope bound with HKDF-SHA256 + ChaCha20-Poly1305.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncEnvelope {
    pub version: u8,
    pub device_id: String,
    pub scope: String,
    pub revision: u64,
    pub salt_b64: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
}

fn derive_key(salt: &[u8], passphrase: &str) -> Result<[u8; 32], AccountError> {
    if passphrase.is_empty() {
        return Err(AccountError::Crypto(
            "sync passphrase must not be empty".to_string(),
        ));
    }
    let hk = Hkdf::<Sha256>::new(Some(salt), passphrase.as_bytes());
    let mut okm = [0u8; 32];
    hk.expand(SYNC_INFO, &mut okm)
        .map_err(|e| AccountError::Crypto(e.to_string()))?;
    Ok(okm)
}

fn envelope_aad(version: u8, device_id: &str, scope: &str, revision: u64) -> Vec<u8> {
    format!("nexql-sync-v{version}:{device_id}:{scope}:{revision}").into_bytes()
}

/// Encrypts `plaintext` for `scope` at `revision` using a random salt/nonce and `passphrase`.
pub fn seal_sync_envelope(
    device_id: &str,
    scope: &str,
    revision: u64,
    passphrase: &str,
    plaintext: &[u8],
) -> Result<SyncEnvelope, AccountError> {
    let mut salt = [0u8; 16];
    let mut nonce_bytes = [0u8; 12];
    getrandom::fill(&mut salt).map_err(|e| AccountError::Crypto(e.to_string()))?;
    getrandom::fill(&mut nonce_bytes).map_err(|e| AccountError::Crypto(e.to_string()))?;

    let key = derive_key(&salt, passphrase)?;
    let cipher =
        ChaCha20Poly1305::new_from_slice(&key).map_err(|e| AccountError::Crypto(e.to_string()))?;
    let nonce = Nonce::from_slice(&nonce_bytes);
    let aad = envelope_aad(SYNC_VERSION, device_id, scope, revision);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|e| AccountError::Crypto(e.to_string()))?;

    Ok(SyncEnvelope {
        version: SYNC_VERSION,
        device_id: device_id.to_string(),
        scope: scope.to_string(),
        revision,
        salt_b64: STANDARD.encode(salt),
        nonce_b64: STANDARD.encode(nonce_bytes),
        ciphertext_b64: STANDARD.encode(ciphertext),
    })
}

/// Decrypts and authenticates a `SyncEnvelope` with `passphrase`.
pub fn open_sync_envelope(
    envelope: &SyncEnvelope,
    passphrase: &str,
) -> Result<Vec<u8>, AccountError> {
    if envelope.version != SYNC_VERSION {
        return Err(AccountError::Crypto(format!(
            "unsupported sync envelope version {}",
            envelope.version
        )));
    }
    let salt = STANDARD.decode(&envelope.salt_b64)?;
    let nonce_bytes = STANDARD.decode(&envelope.nonce_b64)?;
    if nonce_bytes.len() != 12 {
        return Err(AccountError::Crypto(
            "invalid ChaCha20-Poly1305 nonce length".to_string(),
        ));
    }
    let ciphertext = STANDARD.decode(&envelope.ciphertext_b64)?;
    let key = derive_key(&salt, passphrase)?;
    let cipher =
        ChaCha20Poly1305::new_from_slice(&key).map_err(|e| AccountError::Crypto(e.to_string()))?;
    let nonce = Nonce::from_slice(&nonce_bytes);
    let aad = envelope_aad(
        envelope.version,
        &envelope.device_id,
        &envelope.scope,
        envelope.revision,
    );
    cipher
        .decrypt(
            nonce,
            Payload {
                msg: &ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| AccountError::Crypto("sync decryption or authentication failed".to_string()))
}
