use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::AccountError;

const CACHED_LICENSE_FILE: &str = "license.json";

/// Subscription tiers matching `backend/api/_lib/plan-config.js`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum AccountTier {
    #[default]
    Free,
    Sponsor,
    Singularity,
}

impl AccountTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Sponsor => "Sponsor",
            Self::Singularity => "Singularity",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "free" => Some(Self::Free),
            "sponsor" => Some(Self::Sponsor),
            "singularity" => Some(Self::Singularity),
            _ => None,
        }
    }

    pub fn is_paid(self) -> bool {
        !matches!(self, Self::Free)
    }
}

/// Optional cloud/team capabilities gated behind paid tiers.
/// Local PostgreSQL, EXPLAIN, ERD, and local AI features remain unlocked on Free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaidFeature {
    CloudSync,
    MultiDeviceVault,
    TeamSharedNotebooks,
    PriorityAiGateway,
}

impl PaidFeature {
    pub fn name(self) -> &'static str {
        match self {
            Self::CloudSync => "cloud_sync",
            Self::MultiDeviceVault => "multi_device_vault",
            Self::TeamSharedNotebooks => "team_shared_notebooks",
            Self::PriorityAiGateway => "priority_ai_gateway",
        }
    }

    pub fn required_tier(self) -> AccountTier {
        match self {
            Self::CloudSync | Self::PriorityAiGateway => AccountTier::Sponsor,
            Self::MultiDeviceVault | Self::TeamSharedNotebooks => AccountTier::Singularity,
        }
    }

    pub fn is_enabled(self, tier: AccountTier) -> bool {
        tier >= self.required_tier()
    }
}

/// Checks whether `tier` grants access to `feature`.
pub fn require_feature(tier: AccountTier, feature: PaidFeature) -> Result<(), AccountError> {
    if feature.is_enabled(tier) {
        Ok(())
    } else {
        Err(AccountError::FeatureRequiresTier {
            feature: feature.name().to_string(),
            required: feature.required_tier(),
        })
    }
}

/// Normalizes a license key (e.g. `PGST-...` or `NXQL-...`) before hashing.
pub fn normalize_license_key(key: &str) -> String {
    key.trim().to_ascii_uppercase()
}

/// Computes the lowercase SHA-256 hex digest of a normalized license key,
/// matching `hashLicenseKey` in `backend/test/license-sign.test.js`.
pub fn hash_license_key(key: &str) -> String {
    let normalized = normalize_license_key(key);
    let digest = Sha256::digest(normalized.as_bytes());
    hex_lower(&digest)
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Canonical license payload matching the backend `canonicalPayload` key order:
/// `licenseKeyHash`, `instanceId`, `tier`, `status`, `expiresAt`, `graceUntil`,
/// `issuedAt`, `validUntil`, `valid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LicensePayload {
    pub license_key_hash: String,
    pub instance_id: String,
    pub tier: AccountTier,
    pub status: String,
    pub expires_at: Option<String>,
    pub grace_until: Option<String>,
    pub issued_at: String,
    pub valid_until: String,
    pub valid: bool,
}

/// Signed Ed25519 envelope matching the backend `SignatureEnvelope`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureEnvelope {
    pub alg: String,
    pub kid: String,
    pub payload: String,
    pub sig: String,
}

/// Serializes `LicensePayload` in deterministic backend canonical JSON order.
pub fn canonical_payload_json(payload: &LicensePayload) -> Result<String, AccountError> {
    Ok(serde_json::to_string(payload)?)
}

/// Generates a fresh Ed25519 signing keypair using OS randomness (`getrandom`).
pub fn generate_signing_keypair() -> Result<(SigningKey, VerifyingKey), AccountError> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| AccountError::Crypto(e.to_string()))?;
    let signing = SigningKey::from_bytes(&seed);
    let verifying = signing.verifying_key();
    Ok((signing, verifying))
}

/// Signs `payload` into a `SignatureEnvelope` with `alg = "Ed25519"` and base64url
/// (no padding) encoded payload and detached signature over the canonical JSON bytes.
pub fn sign_license_envelope(
    payload: &LicensePayload,
    kid: &str,
    signing_key: &SigningKey,
) -> Result<SignatureEnvelope, AccountError> {
    let canonical = canonical_payload_json(payload)?;
    let sig = signing_key.sign(canonical.as_bytes());
    Ok(SignatureEnvelope {
        alg: "Ed25519".to_string(),
        kid: kid.to_string(),
        payload: URL_SAFE_NO_PAD.encode(canonical.as_bytes()),
        sig: URL_SAFE_NO_PAD.encode(sig.to_bytes()),
    })
}

/// Verifies a `SignatureEnvelope` against `keyring`, device binding, optional key hash,
/// status, and `now_utc`.
pub fn verify_license_envelope(
    envelope: &SignatureEnvelope,
    keyring: &BTreeMap<String, VerifyingKey>,
    expected_device_id: Option<&str>,
    expected_license_key: Option<&str>,
    now_utc: DateTime<Utc>,
) -> Result<LicensePayload, AccountError> {
    if envelope.alg != "Ed25519" {
        return Err(AccountError::UnsupportedAlgorithm(envelope.alg.clone()));
    }
    let verifying_key = keyring
        .get(&envelope.kid)
        .ok_or_else(|| AccountError::UnknownKeyId(envelope.kid.clone()))?;

    let payload_bytes = URL_SAFE_NO_PAD.decode(&envelope.payload)?;
    let sig_bytes = URL_SAFE_NO_PAD.decode(&envelope.sig)?;
    let signature =
        Signature::from_slice(&sig_bytes).map_err(|_| AccountError::InvalidSignature)?;

    verifying_key
        .verify_strict(&payload_bytes, &signature)
        .map_err(|_| AccountError::InvalidSignature)?;

    let payload: LicensePayload = serde_json::from_slice(&payload_bytes)?;
    if !payload.valid || !matches!(payload.status.as_str(), "active" | "grace") {
        return Err(AccountError::LicenseRevoked {
            status: payload.status.clone(),
        });
    }

    if let Some(expected_dev) = expected_device_id
        && payload.instance_id != expected_dev
    {
        return Err(AccountError::DeviceMismatch {
            expected: payload.instance_id.clone(),
            actual: expected_dev.to_string(),
        });
    }

    if let Some(raw_key) = expected_license_key
        && payload.license_key_hash != hash_license_key(raw_key)
    {
        return Err(AccountError::LicenseKeyMismatch);
    }

    let valid_until = DateTime::parse_from_rfc3339(&payload.valid_until)
        .map_err(|e| AccountError::InvalidTimestamp(e.to_string()))?
        .with_timezone(&Utc);
    if now_utc > valid_until {
        return Err(AccountError::LicenseExpired {
            valid_until: payload.valid_until.clone(),
        });
    }

    Ok(payload)
}

/// Persists a verified license envelope to `data_dir/license.json` with `0600` permissions.
pub fn save_cached_license(
    data_dir: &Path,
    envelope: &SignatureEnvelope,
) -> Result<(), AccountError> {
    fs::create_dir_all(data_dir)?;
    let json = serde_json::to_vec_pretty(envelope)?;
    nexql_hub::write_private_atomic(&data_dir.join(CACHED_LICENSE_FILE), &json)?;
    Ok(())
}

/// Loads `data_dir/license.json` if present.
pub fn load_cached_license(data_dir: &Path) -> Result<Option<SignatureEnvelope>, AccountError> {
    let path = data_dir.join(CACHED_LICENSE_FILE);
    if !path.exists() {
        return Ok(None);
    }
    let bytes = fs::read(&path)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}
