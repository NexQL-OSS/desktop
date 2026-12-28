//! Yes/no facts remembered per connection, such as "do not ask again". Each
//! kind is one row of the local state database: a list of profile names.

use std::collections::BTreeSet;

use nexql_state::{StateStore, WorkspaceLayout};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Do not ask before a statement that changes every row of a table.
    WholeTableQuiet,
    /// Do not show the lock forecast before a schema change runs.
    LockForecastQuiet,
    /// Was told that the server is older than the versions NexQL is tested on.
    OldServerTold,
}

impl Mark {
    const ALL: [Self; 3] = [
        Self::WholeTableQuiet,
        Self::LockForecastQuiet,
        Self::OldServerTold,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::WholeTableQuiet => "whole-table-quiet",
            Self::LockForecastQuiet => "lock-forecast-quiet",
            Self::OldServerTold => "old-server-told",
        }
    }
}

fn load(store: &StateStore, mark: Mark) -> BTreeSet<String> {
    store
        .load_workspace(mark.id())
        .ok()
        .flatten()
        .and_then(|row| serde_json::from_str(&row.layout_json).ok())
        .unwrap_or_default()
}

fn save(store: &StateStore, mark: Mark, names: &BTreeSet<String>) -> Result<(), String> {
    let layout_json = serde_json::to_string(names).map_err(|e| e.to_string())?;
    store
        .save_workspace(&WorkspaceLayout {
            id: mark.id().into(),
            layout_json,
            updated_at: chrono::Utc::now().timestamp(),
        })
        .map_err(|e| e.to_string())
}

pub fn has(store: &StateStore, mark: Mark, profile: &str) -> bool {
    load(store, mark).contains(profile)
}

/// How many connections have `mark`.
pub fn count(store: &StateStore, mark: Mark) -> usize {
    load(store, mark).len()
}

pub fn set(store: &StateStore, mark: Mark, profile: &str) -> Result<(), String> {
    let mut names = load(store, mark);
    if !names.insert(profile.into()) {
        return Ok(());
    }
    save(store, mark, &names)
}

/// Takes `mark` off every connection.
pub fn clear(store: &StateStore, mark: Mark) -> Result<(), String> {
    save(store, mark, &BTreeSet::new())
}

/// For a deleted connection: a new one with its name starts without marks.
pub fn forget(store: &StateStore, profile: &str) -> Result<(), String> {
    for mark in Mark::ALL {
        let mut names = load(store, mark);
        if names.remove(profile) {
            save(store, mark, &names)?;
        }
    }
    Ok(())
}

const FAVORITES_ID: &str = "explorer-favorites";
const RECENTS_ID: &str = "explorer-recents";

fn load_map(
    store: &StateStore,
    id: &str,
) -> std::collections::BTreeMap<String, Vec<(String, String)>> {
    store
        .load_workspace(id)
        .ok()
        .flatten()
        .and_then(|row| serde_json::from_str(&row.layout_json).ok())
        .unwrap_or_default()
}

fn save_map(
    store: &StateStore,
    id: &str,
    map: &std::collections::BTreeMap<String, Vec<(String, String)>>,
) -> Result<(), String> {
    let layout_json = serde_json::to_string(map).map_err(|e| e.to_string())?;
    store
        .save_workspace(&WorkspaceLayout {
            id: id.into(),
            layout_json,
            updated_at: chrono::Utc::now().timestamp(),
        })
        .map_err(|e| e.to_string())
}

pub fn load_favorites(store: &StateStore, key: &str) -> BTreeSet<(String, String)> {
    load_map(store, FAVORITES_ID)
        .remove(key)
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
}

pub fn save_favorites(
    store: &StateStore,
    key: &str,
    favs: &BTreeSet<(String, String)>,
) -> Result<(), String> {
    let mut map = load_map(store, FAVORITES_ID);
    if favs.is_empty() {
        map.remove(key);
    } else {
        map.insert(key.to_string(), favs.iter().cloned().collect());
    }
    save_map(store, FAVORITES_ID, &map)
}

pub fn load_recents(store: &StateStore, key: &str) -> Vec<(String, String)> {
    load_map(store, RECENTS_ID).remove(key).unwrap_or_default()
}

pub fn save_recents(
    store: &StateStore,
    key: &str,
    recents: &[(String, String)],
) -> Result<(), String> {
    let mut map = load_map(store, RECENTS_ID);
    if recents.is_empty() {
        map.remove(key);
    } else {
        map.insert(key.to_string(), recents.to_vec());
    }
    save_map(store, RECENTS_ID, &map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexql_state::PrivacyMode;

    #[test]
    fn favorites_and_recents_round_trip() {
        let store = StateStore::open_in_memory(PrivacyMode::Standard).unwrap();
        let mut favs = BTreeSet::new();
        favs.insert(("public".to_string(), "orders".to_string()));
        save_favorites(&store, "prod", &favs).unwrap();
        assert_eq!(load_favorites(&store, "prod"), favs);
        assert!(load_favorites(&store, "dev").is_empty());

        let recents = vec![
            ("public".to_string(), "users".to_string()),
            ("sales".to_string(), "invoices".to_string()),
        ];
        save_recents(&store, "prod", &recents).unwrap();
        assert_eq!(load_recents(&store, "prod"), recents);
        assert!(load_recents(&store, "dev").is_empty());
    }

    #[test]
    fn marks_belong_to_one_connection_and_one_kind() {
        let store = StateStore::open_in_memory(PrivacyMode::Standard).unwrap();
        let quiet = |name| has(&store, Mark::WholeTableQuiet, name);
        assert!(!quiet("a"));
        set(&store, Mark::WholeTableQuiet, "a").unwrap();
        set(&store, Mark::WholeTableQuiet, "a").unwrap();
        set(&store, Mark::WholeTableQuiet, "b").unwrap();
        set(&store, Mark::OldServerTold, "a").unwrap();
        assert!(quiet("a") && quiet("b") && !quiet("c"));
        assert_eq!(count(&store, Mark::WholeTableQuiet), 2);

        forget(&store, "a").unwrap();
        assert!(!quiet("a") && quiet("b"));
        assert!(!has(&store, Mark::OldServerTold, "a"));

        clear(&store, Mark::WholeTableQuiet).unwrap();
        assert!(!quiet("b"));
    }
}
