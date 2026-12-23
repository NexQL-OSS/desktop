//! Search results from every connection, in the explorer and the palette.

use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::{
    AnyElement, Context, FontWeight, HighlightStyle, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, StyledText,
    Window, div,
};

use super::chat_links::ObjectRef;
use super::conn_workspace::WorkspaceKey;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, UiEvent};
use crate::access::{Control as _, Role};
use crate::kit::zpx;
use crate::profiles::{self, ConnectRequest};
use crate::search::{self, Hit};
use nexql_desktop_engine::{ActiveQueryRegistry as Registry, catalog};
use nexql_hub::read_desktop_profile;
use std::path::Path;

const SIDEBAR_HITS: usize = 40;
/// Most databases read from one server without being asked.
const MAX_INDEXED: usize = 30;

async fn index_server(request: ConnectRequest, registry: Registry, dir: &Path, own: String) {
    let name = request.name.clone();
    let mut queue = vec![own];
    let mut next = 0;
    while let Some(database) = queue.get(next).cloned() {
        next += 1;
        // The first one is opened either way: it lists the others.
        if next > 1 && search::has(dir, &name, &database) {
            continue;
        }
        let mut wanted = request.clone();
        wanted.database = (next > 1).then(|| database.clone());
        let Ok(opened) = profiles::open(wanted, registry.clone()).await else {
            continue;
        };
        if next == 1 {
            for other in catalog::list_databases(&opened.meta)
                .await
                .unwrap_or_default()
            {
                if !queue.contains(&other) && queue.len() < MAX_INDEXED {
                    queue.push(other);
                }
            }
            if search::has(dir, &name, &database) {
                continue;
            }
        }
        let Ok(objects) = catalog::list_objects(&opened.meta).await else {
            continue;
        };
        let columns = catalog::list_columns(&opened.meta)
            .await
            .unwrap_or_default();
        search::keep(
            &opened.meta,
            dir,
            name.clone(),
            database,
            &objects,
            &columns,
        )
        .await;
    }
}

impl NexqlDesktopApp {
    /// Forgets the saved catalogs, so the next search reads them again.
    pub(super) fn forget_search_cache(&self) {
        self.search_cache.borrow_mut().take();
    }

    /// Reads the databases search has not seen, quietly and once per run.
    /// Anything that would ask a question (a password, an SSH host or key)
    /// is left alone, and so is production until it has been connected to.
    fn index_unread(&self) {
        let dir = self.env.data_dir.join("search");
        for name in &self.profile_names {
            let live = self
                .open_connections()
                .iter()
                .any(|ws| ws.profile.as_deref() == Some(name) && ws.connecting_or_live());
            let production = self
                .profile_envs
                .get(name)
                .is_some_and(|e| e == "production");
            if production && !live {
                continue;
            }
            // A connected server is worth a second look: it may have shown
            // databases that were never opened.
            if !self
                .search_indexed
                .borrow_mut()
                .insert((name.clone(), live))
            {
                continue;
            }
            let Some(profile) = self.config.profiles.get(name).cloned() else {
                continue;
            };
            let Ok(desktop) = read_desktop_profile(&self.env.config_path, name) else {
                continue;
            };
            let request = ConnectRequest {
                name: name.clone(),
                profile,
                desktop,
                confirmed_fingerprints: self.confirmed_fingerprints.clone(),
                ssh_passphrase: self.ssh_passphrases.get(name).cloned(),
                database: None,
            };
            let own = self.profile_database(name);
            let (dir, events) = (dir.clone(), self.events.clone());
            let registry = self.registry.clone();
            self.env.runtime.spawn(async move {
                index_server(request, registry, &dir, own).await;
                let _ = events.send(UiEvent::SearchIndexed);
            });
        }
    }

    pub(super) fn search_hits(&self, query: &str, limit: usize) -> Vec<Hit> {
        if query.trim().is_empty() {
            return Vec::new();
        }
        self.index_unread();
        let mut cache = self.search_cache.borrow_mut();
        let cache = cache.get_or_insert_with(|| {
            let mut kept = search::load_all(&self.env.data_dir.join("search"));
            // What is open now is newer than what was written.
            for ws in self.open_connections() {
                let Some(profile) = ws.profile.clone() else {
                    continue;
                };
                let database = ws
                    .database_override
                    .clone()
                    .unwrap_or_else(|| self.profile_database(&profile));
                let index = ws.schema_index.borrow();
                if index.objects.is_empty() {
                    continue;
                }
                let mut now = search::of_schema(profile, database, &index.objects, &index.columns);
                if let Some(old) = kept
                    .iter()
                    .position(|c| c.profile == now.profile && c.database == now.database)
                {
                    let old = kept.swap_remove(old);
                    now.databases = old.databases;
                    now.indexes = old.indexes;
                    now.routines = old.routines;
                }
                kept.push(now);
            }
            kept
        });
        let connections: Vec<(String, String)> = self
            .profile_names
            .iter()
            .map(|name| (name.clone(), self.profile_database(name)))
            .collect();
        search::search(&connections, cache, query, limit)
    }

    /// Connects as needed and shows what was found.
    pub(super) fn open_hit(&mut self, hit: &Hit, window: &mut Window, cx: &mut Context<Self>) {
        let key = WorkspaceKey {
            database: hit
                .database
                .clone()
                .filter(|d| *d != self.profile_database(&hit.profile)),
            profile: Some(hit.profile.clone()),
        };
        match &hit.object {
            Some((oid, schema, name)) => self.reveal_from_chat(
                Some(&key),
                ObjectRef::named(*oid, schema.clone(), name.clone()),
                false,
                window,
                cx,
            ),
            None => {
                self.open_connection(key, window, cx);
                let shown = self.ws.key();
                self.unfold_database(&shown);
            }
        }
    }

    /// `text` with the searched words picked out.
    pub(super) fn marked(&self, text: String, query: &str) -> StyledText {
        let style = HighlightStyle {
            color: Some(self.c(self.palette.accent)),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let marks: Vec<_> = search::marks(&text, &search::words(query))
            .into_iter()
            .map(|range| (range, style))
            .collect();
        StyledText::new(text).with_highlights(marks)
    }

    /// Matches from all connections, above the tree while its filter is used.
    pub(super) fn render_search_hits(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let query = self.object_filter();
        if query.is_empty() {
            return None;
        }
        let hits = self.search_hits(&query, SIDEBAR_HITS);
        let hover = self.hover_bg();
        let mut list = v_flex()
            .pb_1()
            .child(div().px_3().py_1().child(self.label("ALL CONNECTIONS")));
        if hits.is_empty() {
            list = list.child(
                div()
                    .px_3()
                    .child(self.muted("No match in any connection read so far.")),
            );
        }
        for (idx, hit) in hits.into_iter().enumerate() {
            let name = hit.path.last().cloned().unwrap_or_default();
            let under = hit.path[..hit.path.len() - 1].join(" › ");
            let tip: SharedString = hit.path.join(" › ").into();
            list = list.child(
                v_flex()
                    .id(("search-hit", idx))
                    .control(
                        Role::ListItem,
                        format!("{}, {}", hit.path.join(", "), hit.kind),
                    )
                    .px_3()
                    .py_0p5()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h(zpx(18.))
                                    .truncate()
                                    .text_ui()
                                    .child(self.marked(name, &query)),
                            )
                            .child(self.muted(hit.kind.clone()).flex_shrink_0()),
                    )
                    .children((!under.is_empty()).then(|| {
                        div()
                            .truncate()
                            .text_small()
                            .text_color(self.c(self.palette.fg_muted))
                            .child(self.marked(under, &query))
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_hit(&hit, window, cx);
                    })),
            );
        }
        Some(list.into_any_element())
    }
}
