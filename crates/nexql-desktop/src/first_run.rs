//! What the app tells a person once: the READ-by-default explainer on the
//! first connection ever. Kept in the local state database (one row), like
//! [`crate::access_memory`].
//!
//! Also the mode a connection starts in before anyone chose one: READ, except
//! for a profile marked `environment = "development"` in its
//! `[profiles.<name>.desktop]` table, which starts in WRITE (never above the
//! profile's `access_mode` ceiling).

use nexql_hub::strip_jsonc;
use nexql_policy::AccessMode;
use nexql_state::{StateStore, WorkspaceLayout};
use serde::{Deserialize, Serialize};

const ID: &str = "first-run-hints";

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Hints {
    read_mode_explained: bool,
    mac_keys_noticed: bool,
    last_seen_version: Option<String>,
}

fn load(store: &StateStore) -> Hints {
    store
        .load_workspace(ID)
        .ok()
        .flatten()
        .and_then(|row| serde_json::from_str(&row.layout_json).ok())
        .unwrap_or_default()
}

/// True once the READ-mode explainer was shown.
pub fn read_mode_explained(store: &StateStore) -> bool {
    load(store).read_mode_explained
}

pub fn mark_read_mode_explained(store: &StateStore) -> Result<(), String> {
    let mut hints = load(store);
    hints.read_mode_explained = true;
    save(store, &hints)
}

/// True once the notice about `Cmd` shortcuts was shown.
pub fn mac_keys_noticed(store: &StateStore) -> bool {
    load(store).mac_keys_noticed
}

pub fn mark_mac_keys_noticed(store: &StateStore) -> Result<(), String> {
    let mut hints = load(store);
    hints.mac_keys_noticed = true;
    save(store, &hints)
}

/// The last app version whose changelog / What's New page was shown.
pub fn last_seen_version(store: &StateStore) -> Option<String> {
    load(store).last_seen_version
}

/// Records `version` as having been seen so its changelog does not auto-open again.
pub fn mark_changelog_seen(store: &StateStore, version: &str) -> Result<(), String> {
    let mut hints = load(store);
    hints.last_seen_version = Some(version.to_string());
    save(store, &hints)
}

/// Whether to say that shortcuts now use `Cmd`: only on a Mac, once, to
/// someone whose `settings.json` (its text here) shows they used NexQL before
/// there was a choice.
pub fn mac_keys_notice_due(mac: bool, settings_json: Option<&str>, noticed: bool) -> bool {
    if !mac || noticed {
        return false;
    }
    settings_json
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&strip_jsonc(raw)).ok())
        .is_some_and(|file| file["onboarding_done"] == true && file.get("mac_modifier").is_none())
}

fn save(store: &StateStore, hints: &Hints) -> Result<(), String> {
    let layout_json = serde_json::to_string(hints).map_err(|e| e.to_string())?;
    store
        .save_workspace(&WorkspaceLayout {
            id: ID.into(),
            layout_json,
            updated_at: chrono::Utc::now().timestamp(),
        })
        .map_err(|e| e.to_string())
}

/// `store` with the one-time tips marked as shown, for tests and harnesses
/// whose assertions count toasts.
#[cfg(any(test, feature = "test-support"))]
pub fn tips_seen(store: StateStore) -> StateStore {
    let _ = mark_read_mode_explained(&store);
    let _ = mark_changelog_seen(&store, crate::updater::CURRENT_VERSION);
    store
}

/// The mode a profile starts in when none was remembered for it.
pub fn default_mode(environment: Option<&str>) -> AccessMode {
    match environment.map(str::trim) {
        Some(env) if env.eq_ignore_ascii_case("development") => AccessMode::Write,
        _ => AccessMode::Read,
    }
}

/// The explainer's text. `switch_keys` is the shortcut of the mode toggle, if
/// it has one.
pub fn read_mode_explainer(switch_keys: Option<&str>) -> (String, String) {
    let how = match switch_keys {
        Some(keys) => format!("press {keys} or click the READ badge in the title or status bar"),
        None => "click the READ badge in the title or status bar".to_string(),
    };
    (
        "Connections open in READ mode".into(),
        format!("Nothing you run can change data until you switch. To switch to WRITE, {how}."),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexql_state::PrivacyMode;

    #[test]
    fn the_explainer_flag_is_kept_in_the_state_database() {
        let dir = tempfile::tempdir().unwrap();
        let key = "07".repeat(32);
        let db = dir.path().join("state.db");
        {
            let store = StateStore::open(&db, PrivacyMode::Standard, &key).unwrap();
            assert!(!read_mode_explained(&store));
            mark_read_mode_explained(&store).unwrap();
            assert!(read_mode_explained(&store));
            // Twice is harmless.
            mark_read_mode_explained(&store).unwrap();
        }
        let reopened = StateStore::open(&db, PrivacyMode::Standard, &key).unwrap();
        assert!(read_mode_explained(&reopened));
    }

    #[test]
    fn only_development_profiles_start_in_write() {
        assert_eq!(default_mode(Some("development")), AccessMode::Write);
        assert_eq!(default_mode(Some(" Development ")), AccessMode::Write);
        assert_eq!(default_mode(Some("staging")), AccessMode::Read);
        assert_eq!(default_mode(Some("production")), AccessMode::Read);
        assert_eq!(default_mode(Some("")), AccessMode::Read);
        assert_eq!(default_mode(None), AccessMode::Read);
    }

    #[test]
    fn the_cmd_notice_is_for_mac_users_from_before_the_choice() {
        let before = Some("{\n  // mine\n  \"onboarding_done\": true,\n}");
        assert!(mac_keys_notice_due(true, before, false));
        assert!(!mac_keys_notice_due(false, before, false), "not a Mac");
        assert!(!mac_keys_notice_due(true, before, true), "once");
        // New users: no file yet, or onboarding not done.
        for file in [
            None,
            Some("{}"),
            Some(r#"{"onboarding_done": false}"#),
            Some("not json"),
            Some(r#"{"onboarding_done": true, "mac_modifier": "cmd"}"#),
            Some(r#"{"onboarding_done": true, "mac_modifier": "ctrl"}"#),
        ] {
            assert!(!mac_keys_notice_due(true, file, false), "{file:?}");
        }
    }

    #[test]
    fn the_explainer_says_how_to_switch() {
        let (title, detail) = read_mode_explainer(Some("Ctrl+Shift+M"));
        assert!(title.contains("READ"));
        assert!(detail.contains("Ctrl+Shift+M") && detail.contains("WRITE"));
        let (_, detail) = read_mode_explainer(None);
        assert!(detail.contains("READ badge"));
    }
}
