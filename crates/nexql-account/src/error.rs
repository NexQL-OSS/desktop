use thiserror::Error;

use crate::license::AccountTier;

/// Errors returned by account licensing, device identity, and sync crypto.
#[derive(Debug, Error)]
pub enum AccountError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("hub storage error: {0}")]
    Hub(#[from] nexql_hub::HubError),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("base64 error: {0}")]
    Base64(#[from] base64::DecodeError),
    #[error("invalid license key format")]
    InvalidLicenseKey,
    #[error("invalid Ed25519 license signature")]
    InvalidSignature,
    #[error("unsupported signature algorithm: {0}")]
    UnsupportedAlgorithm(String),
    #[error("unknown signing key id: {0}")]
    UnknownKeyId(String),
    #[error("malformed Ed25519 public key")]
    MalformedPublicKey,
    #[error("license expired at {valid_until}")]
    LicenseExpired { valid_until: String },
    #[error("license is not active (status={status})")]
    LicenseRevoked { status: String },
    #[error("license bound to device {expected}, not {actual}")]
    DeviceMismatch { expected: String, actual: String },
    #[error("license envelope key hash does not match the provided license key")]
    LicenseKeyMismatch,
    #[error("invalid timestamp in license payload: {0}")]
    InvalidTimestamp(String),
    #[error("cryptographic failure: {0}")]
    Crypto(String),
    #[error("feature '{feature}' requires {required:?} tier")]
    FeatureRequiresTier {
        feature: String,
        required: AccountTier,
    },
}
