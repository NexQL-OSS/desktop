//! Licensing, tier gates, device identity, and zero-knowledge encrypted sync
//! for NexQL Desktop.

pub mod device;
pub mod error;
pub mod license;
pub mod sync;
pub mod updater;

pub use device::load_or_create_device_id;
pub use error::AccountError;
pub use license::{
    AccountTier, LicensePayload, PaidFeature, SignatureEnvelope, canonical_payload_json,
    generate_signing_keypair, hash_license_key, load_cached_license, normalize_license_key,
    require_feature, save_cached_license, sign_license_envelope, verify_license_envelope,
};
pub use sync::{SyncEnvelope, open_sync_envelope, seal_sync_envelope};
pub use updater::{
    ArtifactEntry, BootGuard, BootStatus, PackageManager, ReleaseManifest, SignedManifest,
    UpdateChannel, UpdateDecision, detect_package_manager, evaluate_update, is_in_rollout_bucket,
    sign_manifest, verify_manifest,
};

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use chrono::{Duration, TimeZone, Utc};
    use tempfile::tempdir;

    use super::*;

    fn sample_payload(device_id: &str, tier: AccountTier, valid_until: String) -> LicensePayload {
        LicensePayload {
            license_key_hash: hash_license_key("  pgst-abcd-1234-efgh  "),
            instance_id: device_id.to_string(),
            tier,
            status: "active".to_string(),
            expires_at: Some("2027-01-01T00:00:00Z".to_string()),
            grace_until: None,
            issued_at: "2026-12-10T00:00:00Z".to_string(),
            valid_until,
            valid: true,
        }
    }

    #[test]
    fn license_key_hash_and_canonical_payload_match_backend_contract() {
        let hash_trimmed = hash_license_key("  nxql-1234-abcd  ");
        let hash_upper = hash_license_key("NXQL-1234-ABCD");
        assert_eq!(hash_trimmed, hash_upper);
        assert_eq!(hash_trimmed.len(), 64);

        let payload = LicensePayload {
            license_key_hash: hash_upper.clone(),
            instance_id: "dev-001".to_string(),
            tier: AccountTier::Sponsor,
            status: "active".to_string(),
            expires_at: Some("2027-01-01T00:00:00Z".to_string()),
            grace_until: None,
            issued_at: "2026-12-10T00:00:00Z".to_string(),
            valid_until: "2026-12-13T00:00:00Z".to_string(),
            valid: true,
        };
        let canonical = canonical_payload_json(&payload).unwrap();
        let expected = format!(
            "{{\"licenseKeyHash\":\"{hash_upper}\",\"instanceId\":\"dev-001\",\"tier\":\"sponsor\",\"status\":\"active\",\"expiresAt\":\"2027-01-01T00:00:00Z\",\"graceUntil\":null,\"issuedAt\":\"2026-12-10T00:00:00Z\",\"validUntil\":\"2026-12-13T00:00:00Z\",\"valid\":true}}"
        );
        assert_eq!(canonical, expected);
    }

    #[test]
    fn ed25519_signature_round_trips_and_rejects_tampering_and_expiry() {
        let (sk, vk) = generate_signing_keypair().unwrap();
        let mut keyring = BTreeMap::new();
        keyring.insert("k1".to_string(), vk);

        let now = Utc.with_ymd_and_hms(2026, 12, 11, 12, 0, 0).unwrap();
        let valid_until = (now + Duration::hours(72)).to_rfc3339();
        let payload = sample_payload("dev-xyz", AccountTier::Singularity, valid_until);
        let env = sign_license_envelope(&payload, "k1", &sk).unwrap();

        let verified = verify_license_envelope(
            &env,
            &keyring,
            Some("dev-xyz"),
            Some("PGST-ABCD-1234-EFGH"),
            now,
        )
        .unwrap();
        assert_eq!(verified.tier, AccountTier::Singularity);

        // Tampered payload fails Ed25519 verification.
        let mut tampered = env.clone();
        tampered.payload.pop();
        tampered
            .payload
            .push(if env.payload.ends_with('A') { 'B' } else { 'A' });
        assert!(verify_license_envelope(&tampered, &keyring, None, None, now).is_err());

        // Device mismatch rejected.
        assert!(matches!(
            verify_license_envelope(&env, &keyring, Some("other-device"), None, now),
            Err(AccountError::DeviceMismatch { .. })
        ));

        // Expired token rejected after 72h window.
        let after_expiry = now + Duration::hours(73);
        assert!(matches!(
            verify_license_envelope(&env, &keyring, Some("dev-xyz"), None, after_expiry),
            Err(AccountError::LicenseExpired { .. })
        ));

        // Cache persistence check.
        let dir = tempdir().unwrap();
        save_cached_license(dir.path(), &env).unwrap();
        let loaded = load_cached_license(dir.path()).unwrap().unwrap();
        assert_eq!(loaded, env);
    }

    #[test]
    fn tier_feature_gates_enforce_free_sponsor_singularity() {
        assert!(!AccountTier::Free.is_paid());
        assert!(AccountTier::Sponsor.is_paid());
        assert!(AccountTier::Singularity.is_paid());

        assert!(!PaidFeature::CloudSync.is_enabled(AccountTier::Free));
        assert!(PaidFeature::CloudSync.is_enabled(AccountTier::Sponsor));
        assert!(PaidFeature::CloudSync.is_enabled(AccountTier::Singularity));

        assert!(!PaidFeature::MultiDeviceVault.is_enabled(AccountTier::Sponsor));
        assert!(PaidFeature::MultiDeviceVault.is_enabled(AccountTier::Singularity));
        assert!(require_feature(AccountTier::Free, PaidFeature::PriorityAiGateway).is_err());
        assert!(require_feature(AccountTier::Sponsor, PaidFeature::PriorityAiGateway).is_ok());
    }

    #[test]
    fn encrypted_sync_envelope_round_trips_and_rejects_tampered_aad_or_wrong_passphrase() {
        let secret = br#"{"connections":[{"name":"prod-ro"}]}"#;
        let env = seal_sync_envelope("dev-001", "connections", 4, "correct-horse-battery", secret)
            .unwrap();

        let opened = open_sync_envelope(&env, "correct-horse-battery").unwrap();
        assert_eq!(opened, secret);

        // Wrong passphrase must fail AEAD tag verification.
        assert!(open_sync_envelope(&env, "wrong-passphrase").is_err());

        // Tampered AAD metadata (revision or scope) must fail AEAD authentication.
        let mut tampered_rev = env.clone();
        tampered_rev.revision += 1;
        assert!(open_sync_envelope(&tampered_rev, "correct-horse-battery").is_err());

        let mut tampered_scope = env;
        tampered_scope.scope = "settings".to_string();
        assert!(open_sync_envelope(&tampered_scope, "correct-horse-battery").is_err());
    }

    #[test]
    fn device_id_is_stable_and_0600() {
        let dir = tempdir().unwrap();
        let first = load_or_create_device_id(dir.path()).unwrap();
        let second = load_or_create_device_id(dir.path()).unwrap();
        assert_eq!(first, second);
        assert!(uuid::Uuid::parse_str(&first).is_ok());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir.path().join("device_id"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
