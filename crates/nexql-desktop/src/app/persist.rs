//! Hot exit (open tabs and the notebook come back after a restart) and saved
//! queries. Both live in the encrypted state database.

use std::path::PathBuf;

use gpui_kit::{Context, Window};
use nexql_state::{SavedQuery, StateStore, WorkspaceLayout};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{NexqlDesktopApp, QueryTab};
use crate::notebook::NotebookDocument;

const WORKSPACE_ID: &str = "default";
const WELCOME_SQL: &str = "SELECT current_database() AS db,\n       current_user AS role,\n       version() AS pg_version;\n";

#[derive(Serialize, Deserialize)]
pub(super) struct SavedTab {
    id: Uuid,
    title: String,
    sql: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct SavedWorkspace {
    tabs: Vec<SavedTab>,
    pub active_tab: usize,
    notebook: Option<String>,
    notebook_title: String,
    notebook_path: Option<PathBuf>,
    pub profile: Option<String>,
    pub sidebar_open: bool,
}

pub(super) fn restore(store: &StateStore) -> Option<SavedWorkspace> {
    let layout = store.load_workspace(WORKSPACE_ID).ok().flatten()?;
    serde_json::from_str(&layout.layout_json).ok()
}

pub(super) fn tabs_from(saved: Option<&SavedWorkspace>) -> Vec<QueryTab> {
    let tabs: Vec<QueryTab> = saved
        .map(|w| {
            w.tabs
                .iter()
                .map(|t| QueryTab {
                    id: t.id,
                    title: t.title.clone(),
                    sql: t.sql.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    // A saved workspace with no tabs stays empty: the welcome page shows.
    if tabs.is_empty() && saved.is_none() {
        vec![QueryTab {
            id: Uuid::new_v4(),
            title: "query_1.sql".into(),
            sql: WELCOME_SQL.into(),
        }]
    } else {
        tabs
    }
}

pub(super) fn notebook_from(saved: Option<&SavedWorkspace>) -> NotebookDocument {
    saved
        .and_then(|w| {
            let raw = w.notebook.as_deref()?;
            let mut doc = NotebookDocument::from_pgsql_str(w.notebook_title.clone(), raw).ok()?;
            doc.path = w.notebook_path.clone();
            Some(doc)
        })
        .unwrap_or_else(NotebookDocument::new_scratch)
}

impl NexqlDesktopApp {
    pub(super) fn save_workspace_now(&mut self) {
        let snapshot = SavedWorkspace {
            tabs: self
                .tabs
                .iter()
                .map(|t| SavedTab {
                    id: t.id,
                    title: t.title.clone(),
                    sql: t.sql.clone(),
                })
                .collect(),
            active_tab: self.active_tab,
            notebook: self.notebook.to_pgsql_string_sanitized().ok(),
            notebook_title: self.notebook.title.clone(),
            notebook_path: self.notebook.path.clone(),
            profile: self.active_profile.clone(),
            sidebar_open: self.sidebar_open,
        };
        let saved = serde_json::to_string(&snapshot)
            .map_err(|e| e.to_string())
            .and_then(|layout_json| {
                self.env
                    .state_store
                    .save_workspace(&WorkspaceLayout {
                        id: WORKSPACE_ID.into(),
                        layout_json,
                        updated_at: chrono::Utc::now().timestamp(),
                    })
                    .map_err(|e| e.to_string())
            });
        match saved {
            Ok(()) => self.workspace_dirty = false,
            Err(why) => self.log(format!("Could not save open tabs: {why}")),
        }
    }

    pub(super) fn save_active_query(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        if tab.sql.trim().is_empty() {
            self.warn("There is nothing to save.", cx);
            return;
        }
        let query = SavedQuery {
            id: tab.id.to_string(),
            title: tab.title.clone(),
            profile_id: self.active_profile.clone(),
            database_name: None,
            sql_text: tab.sql.clone(),
            tags_json: "[]".into(),
            updated_at: chrono::Utc::now().timestamp(),
        };
        match self.env.state_store.upsert_saved_query(&query) {
            Ok(()) => self.log(format!("Saved \"{}\".", query.title)),
            Err(err) => self.log(format!("Could not save the query: {err}")),
        }
        self.saved_queries = self
            .env
            .state_store
            .list_saved_queries()
            .unwrap_or_default();
        cx.notify();
    }

    pub(super) fn open_saved_query(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(query) = self.saved_queries.iter().find(|q| q.id == id).cloned() else {
            return;
        };
        let id = Uuid::parse_str(&query.id).unwrap_or_else(|_| Uuid::new_v4());
        match self.tabs.iter().position(|t| t.id == id) {
            Some(open) => self.select_tab(open, window, cx),
            None => {
                self.open_tab(Some(query.title), query.sql_text, window, cx);
                // Saving again updates this entry instead of adding another.
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    tab.id = id;
                }
            }
        }
    }

    pub(super) fn delete_saved_query(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Err(err) = self.env.state_store.delete_saved_query(id) {
            self.log(format!("Could not delete the query: {err}"));
        }
        self.saved_queries = self
            .env
            .state_store
            .list_saved_queries()
            .unwrap_or_default();
        cx.notify();
    }
}
