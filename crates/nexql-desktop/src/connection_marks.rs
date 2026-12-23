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

#[cfg(test)]
mod tests {
    use super::*;
    use nexql_state::PrivacyMode;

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
