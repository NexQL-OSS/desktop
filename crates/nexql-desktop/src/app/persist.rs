//! Hot exit (open tabs and the notebook come back after a restart) and saved
//! queries. Both live in the encrypted state database.

use std::path::PathBuf;

use gpui_kit::{Context, Window};
use nexql_state::{SavedQuery, StateStore, WorkspaceLayout};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::conn_workspace::WorkspaceKey;
use super::layout::PanelAlign;
use super::settings_view::SettingsPage;
use super::windows::Change;
use super::{NexqlDesktopApp, QueryTab, RailSection, ResultTab};
use crate::notebook::NotebookDocument;
use crate::open_files::SqlFile;

const WORKSPACE_ID: &str = "default";
const WELCOME_SQL: &str = "SELECT current_database() AS db,\n       current_user AS role,\n       version() AS pg_version;\n";

#[derive(Serialize, Deserialize)]
pub(super) struct SavedTab {
    id: Uuid,
    title: String,
    sql: String,
    /// The connection the tab runs on. Kept here, never in the SQL itself.
    #[serde(default)]
    conn: Option<WorkspaceKey>,
    #[serde(default)]
    file: Option<SqlFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    columns: Option<crate::column_layout::SavedColumns>,
}

/// Sidebar sections that can be folded; the explorer's keys are static.
const SECTION_KEYS: [&str; 5] = [
    "sec-saved",
    "db-saved",
    "db-schemas",
    "db-system",
    "ext-objects",
];
const RAILS: [RailSection; 5] = [
    RailSection::Sql,
    RailSection::Notebooks,
    RailSection::Dashboard,
    RailSection::Erd,
    RailSection::Settings,
];

/// Layout and navigation: what page is open, how big the panes are, what is
/// folded. Compared against the last save to notice a change.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(default)]
pub(super) struct SavedUi {
    pub rail: usize,
    pub result_tab: usize,
    pub settings_page: usize,
    pub panel_open: bool,
    pub panel_maximized: bool,
    /// Index into `PanelAlign::ALL`.
    pub panel_align: usize,
    pub ai_drawer_open: bool,
    pub sidebar_w: f32,
    pub drawer_w: f32,
    pub results_h: f32,
    /// Height of the saved queries dock under the explorer.
    pub saved_h: f32,
    pub collapsed: Vec<String>,
    pub expanded_schemas: Vec<String>,
}

impl Default for SavedUi {
    fn default() -> Self {
        Self {
            rail: 0,
            result_tab: 0,
            settings_page: 0,
            panel_open: true,
            panel_maximized: false,
            panel_align: 0,
            ai_drawer_open: false,
            sidebar_w: 280.,
            drawer_w: 440.,
            results_h: 320.,
            saved_h: 200.,
            collapsed: Vec::new(),
            expanded_schemas: vec!["public".into()],
        }
    }
}

impl SavedUi {
    pub fn rail(&self) -> RailSection {
        RAILS.get(self.rail).copied().unwrap_or(RailSection::Sql)
    }

    pub fn panel_align(&self) -> PanelAlign {
        PanelAlign::from_index(self.panel_align)
    }

    /// Tabs that need a live query or terminal come back as Results.
    pub fn result_tab(&self) -> ResultTab {
        match self.result_tab {
            x if x == ResultTab::History as usize => ResultTab::History,
            x if x == ResultTab::Messages as usize => ResultTab::Messages,
            _ => ResultTab::Results,
        }
    }

    pub fn settings_page(&self) -> SettingsPage {
        SettingsPage::ALL
            .get(self.settings_page)
            .copied()
            .unwrap_or(SettingsPage::General)
    }

    pub fn collapsed_sections(&self) -> std::collections::BTreeSet<&'static str> {
        SECTION_KEYS
            .into_iter()
            .filter(|k| self.collapsed.iter().any(|c| c == k))
            .collect()
    }

    /// Widths come from a file anyone can edit: keep them usable.
    pub fn clamped(mut self) -> Self {
        let fix = |v: f32, lo: f32, hi: f32, d: f32| {
            if v.is_finite() { v.clamp(lo, hi) } else { d }
        };
        self.sidebar_w = fix(self.sidebar_w, 200., 520., 280.);
        self.drawer_w = fix(self.drawer_w, 320., 760., 440.);
        self.results_h = fix(self.results_h, 120., 2000., 320.);
        self.saved_h = fix(self.saved_h, 80., 900., 200.);
        self
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct SavedWorkspace {
    tabs: Vec<SavedTab>,
    pub active_tab: usize,
    notebook: Option<String>,
    notebook_title: String,
    notebook_path: Option<PathBuf>,
    pub profile: Option<String>,
    #[serde(default)]
    pub notebook_conn: Option<WorkspaceKey>,
    pub sidebar_open: bool,
    #[serde(default)]
    pub ui: SavedUi,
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
                    conn: t.conn.clone(),
                    file: t.file.clone(),
                    columns: t.columns.clone(),
                    used: 0,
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
            conn: None,
            file: None,
            columns: None,
            used: 0,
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
    pub(super) fn ui_snapshot(&self) -> SavedUi {
        SavedUi {
            rail: self.active_rail as usize,
            result_tab: self.active_result_tab as usize,
            settings_page: SettingsPage::ALL
                .iter()
                .position(|p| *p == self.settings_page)
                .unwrap_or(0),
            panel_open: self.panel_open,
            panel_maximized: self.panel_maximized,
            panel_align: self.panel_align as usize,
            ai_drawer_open: self.ai_drawer_open,
            sidebar_w: self.sidebar_w,
            drawer_w: self.drawer_w,
            results_h: self.results_h,
            saved_h: self.saved_h,
            collapsed: self
                .collapsed_sections
                .iter()
                .chain(self.ws.collapsed_sections.iter())
                .map(|s| s.to_string())
                .collect(),
            expanded_schemas: self.ws.expanded_schemas.iter().cloned().collect(),
        }
    }

    /// Called every tick: a changed layout or page marks the workspace dirty,
    /// and a moved or resized window is written on its own.
    pub(super) fn note_ui_changes(&mut self) {
        if self.ui_snapshot() != self.last_ui {
            self.workspace_dirty = true;
        }
        if self.primary
            && let Some(now) = self.window_now
            && self.last_window != Some(now)
        {
            match crate::window_state::save(&self.env.state_store, &now) {
                Ok(()) => self.last_window = Some(now),
                Err(why) => self.log(format!("Could not save the window position: {why}")),
            }
        }
    }

    /// Only the first window's tabs are saved; see `keep_unsaved_text`.
    pub(super) fn save_workspace_now(&mut self) {
        if !self.primary {
            self.workspace_dirty = false;
            return;
        }
        let snapshot = SavedWorkspace {
            tabs: self
                .tabs
                .iter()
                .map(|t| SavedTab {
                    id: t.id,
                    title: t.title.clone(),
                    sql: t.sql.clone(),
                    conn: t.conn.clone(),
                    file: t.file.clone(),
                    columns: t.columns.clone(),
                })
                .collect(),
            active_tab: self.active_tab,
            notebook: self.notebook.to_pgsql_string_sanitized().ok(),
            notebook_title: self.notebook.title.clone(),
            notebook_path: self.notebook.path.clone(),
            profile: self.ws.profile.clone(),
            notebook_conn: self.notebook_conn.clone(),
            sidebar_open: self.sidebar_open,
            ui: self.ui_snapshot(),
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
            Ok(()) => {
                self.workspace_dirty = false;
                self.last_ui = snapshot.ui;
            }
            Err(why) => self.log(format!("Could not save open tabs: {why}")),
        }
    }

    pub(super) fn save_active_query(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        if tab.file.is_some() {
            self.save_tab_file(cx);
            return;
        }
        if tab.sql.trim().is_empty() {
            self.warn("There is nothing to save.", cx);
            return;
        }
        let query = SavedQuery {
            id: tab.id.to_string(),
            title: tab.title.clone(),
            profile_id: self.ws.profile.clone(),
            database_name: self.live().map(|_| self.database_name()),
            sql_text: tab.sql.clone(),
            // Its snippet word stays when the text is saved again.
            tags_json: self
                .saved_queries
                .iter()
                .find(|q| q.id == tab.id.to_string())
                .map_or_else(|| "[]".into(), |q| q.tags_json.clone()),
            updated_at: chrono::Utc::now().timestamp(),
        };
        match self.env.state_store.upsert_saved_query(&query) {
            Ok(()) => self.log(format!("Saved \"{}\".", query.title)),
            Err(err) => self.log(format!("Could not save the query: {err}")),
        }
        self.reload_saved_queries();
        self.publish(Change::SavedQueries);
        cx.notify();
    }

    pub(super) fn reload_saved_queries(&mut self) {
        self.saved_queries = self
            .env
            .state_store
            .list_saved_queries()
            .unwrap_or_default();
        self.reload_snippets();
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
                    let new = std::mem::replace(&mut tab.id, id);
                    // Its results go by the id.
                    self.show_current_pane(window, cx);
                    self.drop_tab_pane(new, None, window, cx);
                }
            }
        }
    }

    pub(super) fn delete_saved_query(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Err(err) = self.env.state_store.delete_saved_query(id) {
            self.log(format!("Could not delete the query: {err}"));
        }
        self.reload_saved_queries();
        self.publish(Change::SavedQueries);
        cx.notify();
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn layout_round_trips_and_old_saves_still_load() {
        let ui = SavedUi {
            rail: RailSection::Notebooks as usize,
            result_tab: ResultTab::History as usize,
            settings_page: 2,
            panel_open: false,
            sidebar_w: 333.,
            collapsed: vec!["sec-saved".into(), "bogus".into()],
            ..SavedUi::default()
        };
        let back: SavedUi = serde_json::from_str(&serde_json::to_string(&ui).unwrap()).unwrap();
        assert!(back == ui);
        assert_eq!(back.rail(), RailSection::Notebooks);
        assert_eq!(back.result_tab(), ResultTab::History);
        assert_eq!(back.settings_page(), SettingsPage::Editor);
        assert_eq!(back.collapsed_sections().len(), 1);

        // A workspace saved before the layout was stored has no `ui` key.
        let old = r#"{"tabs":[],"active_tab":0,"notebook":null,"notebook_title":"","notebook_path":null,"profile":null,"sidebar_open":true}"#;
        let w: SavedWorkspace = serde_json::from_str(old).unwrap();
        assert!(w.ui == SavedUi::default());

        // Hand-edited nonsense is pulled back into range.
        let wild = SavedUi {
            sidebar_w: 99999.,
            drawer_w: f32::NAN,
            rail: 77,
            ..SavedUi::default()
        }
        .clamped();
        assert_eq!((wild.sidebar_w, wild.drawer_w), (520., 440.));
        assert_eq!(wild.rail(), RailSection::Sql);
    }
}
