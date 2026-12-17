//! Which open databases are unfolded in the explorer. Every one is until it
//! is folded, or until another is unfolded with "collapse other databases" on.

use gpui_kit::{Context, IntoElement as _};

use super::NexqlDesktopApp;
use super::conn_workspace::WorkspaceKey;

impl NexqlDesktopApp {
    pub(super) fn unfold_database(&mut self, key: &WorkspaceKey) {
        if self.env.settings.collapse_other_databases {
            let others: Vec<String> = self
                .open_connections()
                .iter()
                .map(|ws| ws.key().label())
                .collect();
            self.folded_dbs.extend(others);
        }
        self.folded_dbs.remove(&key.label());
    }

    pub(super) fn toggle_database(&mut self, key: &WorkspaceKey, cx: &mut Context<Self>) {
        let label = key.label();
        if self.folded_dbs.contains(&label) {
            self.unfold_database(key);
        } else {
            self.folded_dbs.insert(label);
        }
        cx.notify();
    }

    /// Builds the trees of the unfolded databases that are not on screen,
    /// each with its own workspace swapped in, so they are drawn exactly like
    /// the one that is. Runs before the explorer is drawn, which takes them.
    pub(super) fn draw_other_databases(&mut self, cx: &mut Context<Self>) {
        self.other_trees.borrow_mut().clear();
        let keys: Vec<WorkspaceKey> = self
            .parked
            .iter()
            .filter(|(key, ws)| {
                ws.profile == self.ws.profile && !self.folded_dbs.contains(&key.label())
            })
            .map(|(key, _)| key.clone())
            .collect();
        let filter = self.table_filter.to_ascii_lowercase();
        for key in keys {
            let Some(mut other) = self.parked.remove(&key) else {
                continue;
            };
            std::mem::swap(&mut self.ws, &mut other);
            let tree = self
                .render_database_children(&filter, cx)
                .into_any_element();
            std::mem::swap(&mut self.ws, &mut other);
            self.parked.insert(key.clone(), other);
            self.other_trees.borrow_mut().insert(key.label(), tree);
        }
    }
}
