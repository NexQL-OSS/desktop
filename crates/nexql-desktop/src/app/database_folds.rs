//! What is unfolded in the explorer: connections, and the databases under
//! them. Unfolding one never folds another. A connection shows its databases
//! as soon as it opens; a database stays folded, and its schema unread, until
//! it is asked for.

use gpui_kit::{Context, IntoElement as _, Window};

use super::NexqlDesktopApp;
use super::conn_workspace::{Workspace, WorkspaceKey};

impl NexqlDesktopApp {
    /// Unfolds `key`'s database and the connection above it, and reads its
    /// schema if that was not done yet.
    pub(super) fn unfold_database(&mut self, key: &WorkspaceKey) {
        if let Some(profile) = &key.profile {
            self.folded_conns.remove(profile);
        }
        self.unfolded_dbs.insert(key.label());
        let id = self
            .workspaces()
            .find(|ws| ws.key() == *key)
            .map(|ws| ws.id);
        if let Some(id) = id {
            self.in_workspace(id, |this| this.want_schema());
        }
    }

    pub(super) fn toggle_database(&mut self, key: &WorkspaceKey, cx: &mut Context<Self>) {
        if !self.unfolded_dbs.remove(&key.label()) {
            self.unfold_database(key);
        }
        cx.notify();
    }

    pub(super) fn toggle_connection(&mut self, profile: &str, cx: &mut Context<Self>) {
        if !self.folded_conns.remove(profile) {
            self.folded_conns.insert(profile.to_string());
        }
        cx.notify();
    }

    /// A database that was closed starts folded and unread the next time.
    pub(super) fn forget_fold(&mut self, key: &WorkspaceKey) {
        self.unfolded_dbs.remove(&key.label());
    }

    /// The open database of `profile` used last, when it is not on screen.
    pub(super) fn parked_database(&self, profile: &str) -> Option<&Workspace> {
        self.parked
            .values()
            .filter(|ws| ws.profile.as_deref() == Some(profile))
            .max_by_key(|ws| ws.last_used)
    }

    /// Shows `profile` as it was left, or connects it when it is not open.
    pub(super) fn open_profile(
        &mut self,
        profile: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.folded_conns.remove(profile);
        let parked = self.parked_database(profile).map(Workspace::key);
        match parked.filter(|_| self.ws.profile.as_deref() != Some(profile)) {
            Some(key) => self.open_connection(key, window, cx),
            None => self.connect_profile(profile, window, cx),
        }
    }

    /// Builds the trees of everything unfolded that is not on screen, each
    /// with its own workspace swapped in, so they are drawn exactly like the
    /// one that is. Runs before the explorer is drawn, which takes them.
    pub(super) fn draw_other_trees(&mut self, cx: &mut Context<Self>) {
        self.other_trees.borrow_mut().clear();
        self.other_connections.borrow_mut().clear();
        // The row to scroll to is on screen's database: another one can have
        // an object with the same OID.
        let reveal = self.reveal_row.take();
        let profiles: std::collections::BTreeSet<String> = self
            .parked
            .values()
            .filter_map(|ws| ws.profile.clone())
            .filter(|p| Some(p) != self.ws.profile.as_ref() && !self.folded_conns.contains(p))
            .collect();
        for profile in profiles {
            let Some(key) = self.parked_database(&profile).map(Workspace::key) else {
                continue;
            };
            let Some(mut shown) = self.parked.remove(&key) else {
                continue;
            };
            std::mem::swap(&mut self.ws, &mut shown);
            let shown_key = shown.key();
            self.parked.insert(shown_key.clone(), shown);
            let was = std::mem::replace(&mut self.background, true);
            self.draw_other_databases(cx);
            let tree = self.render_connection_children(cx).into_any_element();
            self.background = was;
            if let Some(mut shown) = self.parked.remove(&shown_key) {
                std::mem::swap(&mut self.ws, &mut shown);
                self.parked.insert(key, shown);
            }
            self.other_connections.borrow_mut().insert(profile, tree);
        }
        self.draw_other_databases(cx);
        self.reveal_row.set(reveal);
    }

    /// The unfolded databases beside `self.ws` on its server.
    fn draw_other_databases(&mut self, cx: &mut Context<Self>) {
        let keys: Vec<WorkspaceKey> = self
            .parked
            .iter()
            .filter(|(key, ws)| {
                ws.profile == self.ws.profile && self.unfolded_dbs.contains(&key.label())
            })
            .map(|(key, _)| key.clone())
            .collect();
        let filter = self.object_filter().to_ascii_lowercase();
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
