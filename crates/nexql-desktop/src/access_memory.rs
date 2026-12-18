//! The access mode last chosen for each connection, so it comes back on the
//! next connect. One row of the local state database: profile name → mode.

use std::collections::BTreeMap;

use nexql_policy::AccessMode;
use nexql_state::{StateStore, WorkspaceLayout};

use crate::profiles::{limit_mode, mode_label};

const ID: &str = "access-modes";

fn load(store: &StateStore) -> BTreeMap<String, String> {
    store
        .load_workspace(ID)
        .ok()
        .flatten()
        .and_then(|row| serde_json::from_str(&row.layout_json).ok())
        .unwrap_or_default()
}

fn save(store: &StateStore, modes: &BTreeMap<String, String>) -> Result<(), String> {
    let layout_json = serde_json::to_string(modes).map_err(|e| e.to_string())?;
    store
        .save_workspace(&WorkspaceLayout {
            id: ID.into(),
            layout_json,
            updated_at: chrono::Utc::now().timestamp(),
        })
        .map_err(|e| e.to_string())
}

/// The mode to start `profile` in: the one chosen last, else `default` (READ,
/// or WRITE for a development profile, see [`crate::first_run`]), and never
/// above what the profile allows now.
pub fn recall_or(
    store: &StateStore,
    profile: &str,
    ceiling: AccessMode,
    default: AccessMode,
) -> AccessMode {
    let mode = load(store)
        .get(profile)
        .and_then(|m| m.parse().ok())
        .unwrap_or(default);
    limit_mode(mode, ceiling)
}

pub fn remember(store: &StateStore, profile: &str, mode: AccessMode) -> Result<(), String> {
    let mut modes = load(store);
    modes.insert(profile.into(), mode_label(mode).to_ascii_lowercase());
    save(store, &modes)
}

/// For a deleted connection: a new one with its name starts in READ.
pub fn forget(store: &StateStore, profile: &str) -> Result<(), String> {
    let mut modes = load(store);
    if modes.remove(profile).is_none() {
        return Ok(());
    }
    save(store, &modes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexql_state::PrivacyMode;

    #[test]
    fn each_connection_keeps_its_own_mode_within_its_limit() {
        let store = StateStore::open_in_memory(PrivacyMode::Standard).unwrap();
        let recall = |name, ceiling| recall_or(&store, name, ceiling, AccessMode::Read);
        assert_eq!(recall("a", AccessMode::Admin), AccessMode::Read);
        remember(&store, "a", AccessMode::Admin).unwrap();
        remember(&store, "b", AccessMode::Write).unwrap();
        assert_eq!(recall("a", AccessMode::Admin), AccessMode::Admin);
        assert_eq!(recall("b", AccessMode::Admin), AccessMode::Write);
        // The profile was restricted since.
        assert_eq!(recall("a", AccessMode::Write), AccessMode::Write);
        assert_eq!(recall("a", AccessMode::Read), AccessMode::Read);
        forget(&store, "a").unwrap();
        assert_eq!(recall("a", AccessMode::Admin), AccessMode::Read);
        assert_eq!(recall("b", AccessMode::Admin), AccessMode::Write);
    }

    #[test]
    fn a_chosen_mode_beats_the_default_and_the_ceiling_beats_both() {
        let store = StateStore::open_in_memory(PrivacyMode::Standard).unwrap();
        let dev = |ceiling| recall_or(&store, "dev", ceiling, AccessMode::Write);
        assert_eq!(dev(AccessMode::Admin), AccessMode::Write);
        assert_eq!(dev(AccessMode::Read), AccessMode::Read);
        remember(&store, "dev", AccessMode::Read).unwrap();
        assert_eq!(dev(AccessMode::Admin), AccessMode::Read);
    }
}
