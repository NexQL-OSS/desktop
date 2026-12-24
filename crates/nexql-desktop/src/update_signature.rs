//! The signed list of a release's files: `update.json` and `update.json.sig`.
//!
//! The list is signed on the maintainer's own machine, so whoever can publish
//! a release on GitHub cannot also make the app accept it. A build with keys in
//! `update_keys.txt` installs only what they signed. A build without any does
//! not look at signatures and checks `SHA256SUMS.txt` only, as 0.2 did. See
//! docs/code-signing.md.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, VerifyingKey};
use nexql_account::UpdateChannel;
use serde::Deserialize;

use crate::updater::is_newer;

pub const LIST_NAME: &str = "update.json";
pub const SIGNATURE_NAME: &str = "update.json.sig";

/// The active key and a spare, one `<name> <base64 public key>` per line.
const KEYS: &str = include_str!("update_keys.txt");

/// What `update.json` says about one release.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UpdateList {
    pub version: String,
    pub channel: UpdateChannel,
    /// File name to SHA-256, in hex.
    pub files: BTreeMap<String, String>,
}

fn parse_keys(text: &str) -> Result<BTreeMap<String, VerifyingKey>, String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let bad = || format!("bad update key: {line}");
            let (name, key) = line.split_once(' ').ok_or_else(bad)?;
            let bytes = STANDARD.decode(key.trim()).map_err(|_| bad())?;
            let bytes: [u8; 32] = bytes.try_into().map_err(|_| bad())?;
            let key = VerifyingKey::from_bytes(&bytes).map_err(|_| bad())?;
            Ok((name.to_string(), key))
        })
        .collect()
}

/// Whether this build installs only signed releases: it has keys to check with.
pub fn required() -> bool {
    has_keys(KEYS)
}

fn has_keys(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .any(|line| !line.is_empty() && !line.starts_with('#'))
}

/// Checks `list` against `signature` (`<key name> <base64 signature>`) with
/// the keys built into the app.
pub fn verify(list: &[u8], signature: &str) -> Result<UpdateList, String> {
    verify_with(&parse_keys(KEYS)?, list, signature)
}

fn verify_with(
    keys: &BTreeMap<String, VerifyingKey>,
    list: &[u8],
    signature: &str,
) -> Result<UpdateList, String> {
    let wrong = || "the signature of the update is not valid, so it was not installed".to_string();
    let (name, signature) = signature.trim().split_once(' ').ok_or_else(wrong)?;
    let key = keys.get(name).ok_or(
        "the update is signed with a key this version does not know, so it was not installed",
    )?;
    let signature = STANDARD.decode(signature.trim()).map_err(|_| wrong())?;
    let signature = Signature::from_slice(&signature).map_err(|_| wrong())?;
    key.verify_strict(list, &signature).map_err(|_| wrong())?;
    serde_json::from_slice(list).map_err(|e| format!("the signed update list is unreadable: {e}"))
}

impl UpdateList {
    /// The checksum of `file`, when this list is the one for `offered` and
    /// that is an update for someone on `channel` who runs `current`. An old
    /// list, signed for an old release, must not pass for a new one.
    pub fn checksum_for(
        &self,
        file: &str,
        offered: &str,
        current: &str,
        channel: UpdateChannel,
    ) -> Result<String, String> {
        if self.version != offered {
            return Err(format!(
                "the signed update list is for {}, not for {offered}",
                self.version
            ));
        }
        if !is_newer(current, &self.version) {
            return Err(format!(
                "the signed update is {}, which is not newer than {current}",
                self.version
            ));
        }
        if channel == UpdateChannel::Stable && self.channel != UpdateChannel::Stable {
            return Err(format!(
                "the signed update is a {} release, and you are on Stable",
                self.channel.label()
            ));
        }
        self.files
            .get(file)
            .filter(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(|hash| hash.to_ascii_lowercase())
            .ok_or_else(|| format!("the signed update list has no entry for {file}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer as _, SigningKey};

    fn key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    fn keys() -> BTreeMap<String, VerifyingKey> {
        [("active", 1), ("spare", 2)]
            .map(|(name, seed)| (name.to_string(), key(seed).verifying_key()))
            .into()
    }

    fn list(version: &str, channel: &str) -> String {
        format!(
            r#"{{"version":"{version}","channel":"{channel}","files":{{"a.tar.gz":"{}"}}}}"#,
            "Ab".repeat(32)
        )
    }

    fn sign(name: &str, seed: u8, list: &str) -> String {
        let signature = key(seed).sign(list.as_bytes()).to_bytes();
        format!("{name} {}\n", STANDARD.encode(signature))
    }

    fn hash(list: &UpdateList, offered: &str, current: &str) -> Result<String, String> {
        list.checksum_for("a.tar.gz", offered, current, UpdateChannel::Stable)
    }

    #[test]
    fn the_active_and_the_spare_key_are_accepted() {
        let text = list("9.1.0", "stable");
        for (name, seed) in [("active", 1), ("spare", 2)] {
            let checked = verify_with(&keys(), text.as_bytes(), &sign(name, seed, &text)).unwrap();
            assert_eq!(hash(&checked, "9.1.0", "9.0.0").unwrap(), "ab".repeat(32));
        }
    }

    #[test]
    fn a_changed_list_or_an_unknown_key_is_refused() {
        let text = list("9.1.0", "stable");
        let signature = sign("active", 1, &text);
        let changed = text.replace("Ab", "Cd");
        let refused = |list: &str, signature: &str| {
            verify_with(&keys(), list.as_bytes(), signature).unwrap_err()
        };
        assert!(refused(&changed, &signature).contains("not valid"));
        assert!(refused(&text, &sign("other", 3, &text)).contains("does not know"));
        // Another key under a known name.
        assert!(refused(&text, &sign("active", 3, &text)).contains("not valid"));
        assert!(refused(&text, &sign("active", 2, &text)).contains("not valid"));
        for junk in ["", "active", "active !!", "active AAAA"] {
            assert!(refused(&text, junk).contains("not valid"), "{junk}");
        }
        // A build without keys trusts no signature.
        assert!(verify_with(&BTreeMap::new(), text.as_bytes(), &signature).is_err());
    }

    #[test]
    fn a_list_counts_only_for_its_own_newer_release() {
        let read = |version, channel| -> UpdateList {
            serde_json::from_str(&list(version, channel)).unwrap()
        };
        let signed = read("9.1.0", "stable");
        assert!(
            hash(&signed, "9.2.0", "9.0.0")
                .unwrap_err()
                .contains("not for 9.2.0")
        );
        assert!(
            hash(&signed, "9.1.0", "9.1.0")
                .unwrap_err()
                .contains("not newer")
        );
        assert!(
            hash(&signed, "9.1.0", "9.2.0")
                .unwrap_err()
                .contains("not newer")
        );
        let missing = signed.checksum_for("b.zip", "9.1.0", "9.0.0", UpdateChannel::Stable);
        assert!(missing.unwrap_err().contains("no entry"));

        let beta = read("9.1.0-beta.1", "beta");
        assert!(
            hash(&beta, "9.1.0-beta.1", "9.0.0")
                .unwrap_err()
                .contains("Stable")
        );
        beta.checksum_for("a.tar.gz", "9.1.0-beta.1", "9.0.0", UpdateChannel::Beta)
            .unwrap();
    }

    #[test]
    fn the_keys_in_the_app_can_be_read() {
        parse_keys(KEYS).unwrap();
        assert!(parse_keys("active").is_err());
        assert!(parse_keys("active AAAA").is_err());
        assert!(parse_keys("# only a comment\n\n").unwrap().is_empty());
        // A damaged key must not turn the check off.
        assert!(has_keys("# note\nactive AAAA\n"));
        assert!(!has_keys("# only a comment\n\n"));
    }

    /// Made with `scripts/sign-update.sh` and a key that was thrown away.
    #[test]
    fn what_the_script_signs_is_accepted() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/signed-update");
        let read = |name: &str| std::fs::read_to_string(format!("{dir}/{name}")).unwrap();
        let keys = parse_keys(&read("keys.txt")).unwrap();
        let checked = verify_with(
            &keys,
            read("update.json").as_bytes(),
            &read("update.json.sig"),
        )
        .unwrap();
        assert_eq!(checked.version, "9.1.0");
        assert_eq!(checked.files.len(), 2);
    }
}
