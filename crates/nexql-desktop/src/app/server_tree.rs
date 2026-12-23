//! The server-wide groups above the schemas, as pgAdmin shows them: login
//! databases, login and group roles, tablespaces, extensions, the types
//! users created, publications, subscriptions, foreign data and event
//! triggers. Each opens on demand and every row has a right-click menu of
//! scripts.

use crate::access::{Control as _, Role};
use crate::kit::zpx;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    AnyElement, ClickEvent, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use nexql_desktop_engine::catalog::{
    self, DatabaseInfo, ExtensionInfo, RoleInfo, ServerObject, ServerObjectKind, TypeInfo, TypeKind,
};

use super::conn_workspace::WorkspaceKey;
use super::connect::ConnState;
use super::explorer::{gives_way, row_name};
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, UiEvent, object_menu};
use nexql_desktop_engine::NamedKind;

/// A server-wide group in the explorer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum ServerGroup {
    Roles,
    Extensions,
    /// Extensions the server could install.
    Available,
    /// Enums, domains, composite and range types.
    Types,
    /// Every database on the server.
    Databases,
    Tablespaces,
    Publications,
    Subscriptions,
    /// Wrappers, their servers and the servers' user mappings.
    ForeignData,
    EventTriggers,
    /// Collations, text search configurations, aggregates and operators.
    SchemaObjects,
}

impl ServerGroup {
    /// The object kinds a group of server objects shows, if it is one.
    pub(super) fn object_kinds(self) -> &'static [ServerObjectKind] {
        match self {
            Self::Tablespaces => &[ServerObjectKind::Tablespace],
            Self::Publications => &[ServerObjectKind::Publication],
            Self::Subscriptions => &[ServerObjectKind::Subscription],
            Self::ForeignData => &[
                ServerObjectKind::ForeignDataWrapper,
                ServerObjectKind::ForeignServer,
                ServerObjectKind::UserMapping,
            ],
            Self::EventTriggers => &[ServerObjectKind::EventTrigger],
            Self::SchemaObjects => &[
                ServerObjectKind::Collation,
                ServerObjectKind::TextSearchConfig,
                ServerObjectKind::Aggregate,
                ServerObjectKind::Operator,
            ],
            _ => &[],
        }
    }
}

/// What a background read of a server group returned.
#[derive(Debug)]
pub(super) enum ServerList {
    Roles(Result<Vec<RoleInfo>, String>),
    Extensions(Result<Vec<ExtensionInfo>, String>),
    Types(Result<Vec<TypeInfo>, String>),
    Databases(Result<Vec<DatabaseInfo>, String>),
    Objects(ServerObjectKind, Result<Vec<ServerObject>, String>),
    SystemObjects(Result<Vec<catalog::DbObject>, String>),
}

pub(super) struct ServerTree {
    pub roles_open: bool,
    pub extensions_open: bool,
    pub available_open: bool,
    pub types_open: bool,
    pub databases_open: bool,
    pub roles: Option<Result<Vec<RoleInfo>, String>>,
    pub extensions: Option<Result<Vec<ExtensionInfo>, String>>,
    pub types: Option<Result<Vec<TypeInfo>, String>>,
    pub databases: Option<Result<Vec<DatabaseInfo>, String>>,
    /// The catalog load under way reads the databases itself.
    pub databases_fresh: bool,
    /// The System schemas group is open (not remembered: it is large).
    pub system_open: bool,
    /// pg_catalog and information_schema, read when the group first opens.
    pub system_objects: Option<Result<Vec<catalog::DbObject>, String>>,
    /// Groups of server objects that are open.
    pub open: HashSet<ServerGroup>,
    pub objects: HashMap<ServerObjectKind, Result<Vec<ServerObject>, String>>,
}

/// Whether a list's last read failed.
fn stale_error<T>(r: &Option<Result<T, String>>) -> bool {
    matches!(r, Some(Err(_)))
}

impl Default for ServerTree {
    fn default() -> Self {
        Self {
            roles_open: false,
            extensions_open: false,
            available_open: false,
            types_open: false,
            // The databases are the first thing under a connection.
            databases_open: true,
            roles: None,
            extensions: None,
            types: None,
            databases: None,
            databases_fresh: false,
            system_open: false,
            system_objects: None,
            open: HashSet::new(),
            objects: HashMap::new(),
        }
    }
}

impl ServerTree {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Drops what belongs to one database, for a switch to another database
    /// of the same server. The server-wide lists (databases, roles,
    /// tablespaces) stay on screen and refresh in place.
    /// A tree for another database of the same server, with the server-wide
    /// lists already in it.
    pub fn sibling(&self) -> Self {
        let mut tree = Self {
            roles_open: self.roles_open,
            databases_open: self.databases_open,
            roles: self.roles.clone(),
            databases: self.databases.clone(),
            objects: self.objects.clone(),
            open: self.open.clone(),
            ..Self::default()
        };
        tree.forget_database();
        tree
    }

    pub fn forget_database(&mut self) {
        self.databases_fresh = false;
        self.extensions = None;
        self.types = None;
        self.system_objects = None;
        self.objects
            .retain(|kind, _| *kind == ServerObjectKind::Tablespace);
    }
}

impl NexqlDesktopApp {
    pub(super) fn toggle_server_group(&mut self, group: ServerGroup, cx: &mut Context<Self>) {
        let tree = &mut self.ws.server_tree;
        match group {
            ServerGroup::Roles => {
                tree.roles_open ^= true;
                if tree.roles_open && !matches!(tree.roles, Some(Ok(_))) {
                    self.load_server_group(ServerGroup::Roles);
                }
            }
            ServerGroup::Extensions => {
                tree.extensions_open ^= true;
                if tree.extensions_open && !matches!(tree.extensions, Some(Ok(_))) {
                    self.load_server_group(ServerGroup::Extensions);
                }
            }
            ServerGroup::Types => {
                tree.types_open ^= true;
                if tree.types_open && !matches!(tree.types, Some(Ok(_))) {
                    self.load_server_group(ServerGroup::Types);
                }
            }
            ServerGroup::Databases => {
                tree.databases_open ^= true;
                if tree.databases_open && !matches!(tree.databases, Some(Ok(_))) {
                    self.load_server_group(ServerGroup::Databases);
                }
            }
            ServerGroup::Available => tree.available_open ^= true,
            group => {
                if !tree.open.remove(&group) {
                    tree.open.insert(group);
                    if group
                        .object_kinds()
                        .iter()
                        .any(|k| !matches!(tree.objects.get(k), Some(Ok(_))))
                    {
                        self.load_server_group(group);
                    }
                }
            }
        }
        cx.notify();
    }

    /// Opens or closes the System schemas group, reading it the first time.
    pub(super) fn toggle_system_schemas(&mut self, cx: &mut Context<Self>) {
        let tree = &mut self.ws.server_tree;
        tree.system_open ^= true;
        if tree.system_open && !matches!(tree.system_objects, Some(Ok(_))) {
            tree.system_objects = None;
            if let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) {
                let (events, workspace) = (self.events.clone(), self.ws.id);
                self.env.runtime.spawn(async move {
                    let list = ServerList::SystemObjects(
                        catalog::list_system_objects(&meta)
                            .await
                            .map_err(|e| e.to_string()),
                    );
                    let _ = events.send(UiEvent::ServerList { workspace, list });
                });
            }
        }
        cx.notify();
    }

    /// Reads a group again, in the background.
    pub(super) fn load_server_group(&mut self, group: ServerGroup) {
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        let kinds = group.object_kinds();
        if !kinds.is_empty() {
            // The old rows stay until the new ones arrive, so a refresh does
            // not flash the tree; only a failed read is retried from blank.
            for kind in kinds {
                if matches!(self.ws.server_tree.objects.get(kind), Some(Err(_))) {
                    self.ws.server_tree.objects.remove(kind);
                }
            }
            let (events, workspace) = (self.events.clone(), self.ws.id);
            self.env.runtime.spawn(async move {
                for kind in kinds {
                    let result = catalog::list_server_objects(&meta, *kind)
                        .await
                        .map_err(|e| e.to_string());
                    let list = ServerList::Objects(*kind, result);
                    let _ = events.send(UiEvent::ServerList { workspace, list });
                }
            });
            return;
        }
        let tree = &mut self.ws.server_tree;
        match group {
            ServerGroup::Roles if stale_error(&tree.roles) => tree.roles = None,
            ServerGroup::Types if stale_error(&tree.types) => tree.types = None,
            ServerGroup::Databases if stale_error(&tree.databases) => tree.databases = None,
            ServerGroup::Extensions | ServerGroup::Available if stale_error(&tree.extensions) => {
                tree.extensions = None
            }
            _ => {}
        }
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let list = match group {
                ServerGroup::Roles => {
                    ServerList::Roles(catalog::list_roles(&meta).await.map_err(|e| e.to_string()))
                }
                ServerGroup::Databases => ServerList::Databases(
                    catalog::list_database_infos(&meta)
                        .await
                        .map_err(|e| e.to_string()),
                ),
                ServerGroup::Types => {
                    ServerList::Types(catalog::list_types(&meta).await.map_err(|e| e.to_string()))
                }
                ServerGroup::Extensions | ServerGroup::Available => ServerList::Extensions(
                    catalog::list_extensions(&meta)
                        .await
                        .map_err(|e| e.to_string()),
                ),
                _ => return,
            };
            let _ = events.send(UiEvent::ServerList { workspace, list });
        });
    }

    /// Reads the roles once, for dialogs that offer them as choices.
    pub(super) fn ensure_roles_loaded(&mut self) {
        if !matches!(self.ws.server_tree.roles, Some(Ok(_))) {
            self.load_server_group(ServerGroup::Roles);
        }
    }

    /// Reads the open groups again, after the schema changed.
    pub(super) fn reload_server_groups(&mut self) {
        if self.ws.server_tree.roles_open {
            self.load_server_group(ServerGroup::Roles);
        }
        if self.ws.server_tree.extensions_open {
            self.load_server_group(ServerGroup::Extensions);
        }
        if self.ws.server_tree.types_open {
            self.load_server_group(ServerGroup::Types);
        }
        // `load_catalog` may have just read them.
        let fresh = std::mem::take(&mut self.ws.server_tree.databases_fresh);
        if self.ws.server_tree.databases_open && !fresh {
            self.load_server_group(ServerGroup::Databases);
        }
        let open: Vec<ServerGroup> = self.ws.server_tree.open.iter().copied().collect();
        for group in open {
            self.load_server_group(group);
        }
    }

    pub(super) fn on_server_list(&mut self, list: ServerList) {
        match list {
            ServerList::Roles(r) => self.ws.server_tree.roles = Some(r),
            ServerList::Extensions(e) => self.ws.server_tree.extensions = Some(e),
            ServerList::Types(t) => self.ws.server_tree.types = Some(t),
            ServerList::Databases(d) => self.ws.server_tree.databases = Some(d),
            ServerList::SystemObjects(o) => self.ws.server_tree.system_objects = Some(o),
            ServerList::Objects(kind, list) => {
                self.ws.server_tree.objects.insert(kind, list);
            }
        }
    }

    fn server_group_row(
        &self,
        group: ServerGroup,
        icon: LucideIcon,
        label: &'static str,
        count: Option<usize>,
        open: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let hover = self.hover_bg();
        let muted = self.c(self.palette.fg_muted);
        h_flex()
            .id(("server-group", group as usize))
            .control(Role::TreeItem, super::explorer::counted(label, count))
            .folds(
                open,
                self.on_fold(cx, move |this, _, cx| this.toggle_server_group(group, cx)),
            )
            .h(zpx(24.))
            .pl(zpx(4.))
            .pr_2()
            .gap_1()
            .items_center()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_server_group(group, cx)))
            .child(
                Icon::new(if open {
                    LucideIcon::ChevronDown
                } else {
                    LucideIcon::ChevronRight
                })
                .size(zpx(14.))
                .text_color(muted),
            )
            .child(
                Icon::new(icon)
                    .size(zpx(14.))
                    .text_color(self.c(self.palette.accent)),
            )
            .child(row_name(label).text_ui())
            .when_some(count, |el, n| {
                el.child(self.muted(n.to_string()).flex_shrink_0())
            })
    }

    fn server_note(&self, state: Option<&Result<impl Sized, String>>) -> Option<AnyElement> {
        match state {
            None => Some(
                div()
                    .pl(zpx(22.))
                    .h(zpx(22.))
                    .child(self.muted("Reading…"))
                    .into_any_element(),
            ),
            Some(Err(err)) => Some(
                div()
                    .pl(zpx(22.))
                    .text_ui()
                    .text_color(self.c(self.palette.err))
                    .child(err.clone())
                    .into_any_element(),
            ),
            Some(Ok(_)) => None,
        }
    }

    /// One row under a server group.
    fn server_item(
        &self,
        id: (&'static str, usize),
        icon: LucideIcon,
        name: &str,
        detail: String,
        dim: bool,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let hover = self.hover_bg();
        let muted = self.c(self.palette.fg_muted);
        h_flex()
            .id(id)
            .h(zpx(22.))
            .pl(zpx(22.))
            .pr_2()
            .gap_1()
            .items_center()
            .hover(move |s| s.bg(hover))
            .when(dim, |el| el.opacity(0.6))
            .child(Icon::new(icon).size(zpx(14.)).text_color(muted))
            .child(row_name(name.to_string()).text_ui())
            .child(gives_way(detail).text_small().text_color(muted))
    }

    /// The databases of the connected server. The connected one opens into
    /// its schemas and objects; a click on any other one switches to it, so
    /// the tree never needs a double-click or a menu to move around.
    pub(super) fn render_databases(&self, filter: &str, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let tree = &self.ws.server_tree;
        let hover = self.hover_bg();
        let muted = self.c(self.palette.fg_muted);
        let current = self.active_database().unwrap_or_default();
        let matches = |name: &str| {
            filter.is_empty() || name == current || name.to_ascii_lowercase().contains(filter)
        };

        let infos: Vec<&DatabaseInfo> = match &tree.databases {
            Some(Ok(list)) => list.iter().filter(|d| matches(&d.name)).collect(),
            _ => Vec::new(),
        };
        let loaded = matches!(tree.databases, Some(Ok(_)));
        let count = loaded.then_some(infos.len());
        let mut out = v_flex().child(
            self.server_group_row(
                ServerGroup::Databases,
                LucideIcon::Database,
                "Databases",
                count,
                tree.databases_open,
                cx,
            )
            .context_menu(object_menu::databases_group_menu(weak.clone())),
        );
        if !tree.databases_open {
            return out.into_any_element();
        }

        let profile = self.ws.profile.clone().unwrap_or_default();
        let own = self.profile_database(&profile);
        let opened: HashSet<String> = self
            .open_connections()
            .iter()
            .filter(|ws| ws.profile.as_deref() == Some(profile.as_str()))
            .map(|ws| ws.database_override.clone().unwrap_or_else(|| own.clone()))
            .collect();
        // Open databases are listed whatever the server's list says: it may
        // still be on its way, or be older than a database just created.
        let listed: HashSet<&str> = match &tree.databases {
            Some(Ok(list)) => list.iter().map(|d| d.name.as_str()).collect(),
            _ => HashSet::new(),
        };
        let mut rows: Vec<(String, Option<&DatabaseInfo>)> =
            infos.iter().map(|d| (d.name.clone(), Some(*d))).collect();
        let mut missing: Vec<&String> = opened
            .iter()
            .chain([&current])
            .filter(|name| !name.is_empty() && !listed.contains(name.as_str()) && matches(name))
            .collect();
        missing.sort();
        missing.dedup();
        rows.extend(missing.into_iter().map(|name| (name.clone(), None)));

        // postgres, template0 and template1 are the server's own: they sit
        // under System, below the databases people created. An open one never
        // does: System is folded, so moving to another database would hide
        // everything unfolded in it.
        let is_system = |name: &str, info: Option<&DatabaseInfo>| {
            name != current
                && !opened.contains(name)
                && (info.is_some_and(|i| i.is_template)
                    || matches!(name, "postgres" | "template0" | "template1"))
        };
        rows.sort_by_key(|(name, info)| is_system(name, *info));
        let system_count = rows.iter().filter(|(n, i)| is_system(n, *i)).count();
        let rows_hold_focus = rows
            .iter()
            .any(|(n, i)| is_system(n, *i) && self.is_named(NamedKind::Database, "", n));
        let busy = matches!(self.ws.conn, ConnState::Connecting) || self.ws.catalog_loading;
        let mut list = self.nest();
        let mut system_list = self.nest();
        if let Some(Err(_)) = &tree.databases
            && let Some(note) = self.server_note(tree.databases.as_ref())
        {
            list = list.child(note);
        }
        for (ix, (name, info)) in rows.into_iter().enumerate() {
            let is_current = name == current;
            // Another connection has a current database too, but only one
            // database is on screen.
            let on_screen = is_current && !self.background;
            let system = is_system(&name, info);
            let allowed = info.is_none_or(|i| i.allow_connections);
            let mut tags = Vec::new();
            if let Some(info) = info {
                if info.is_template {
                    tags.push("template".to_string());
                }
                if let Some(bytes) = info.size_bytes {
                    tags.push(crate::dashboard::fmt_bytes(bytes as f64));
                }
            }
            let target = name.clone();
            let key = self.ws.profile.as_ref().map(|profile| WorkspaceKey {
                database: (name != self.profile_database(profile)).then(|| name.clone()),
                profile: Some(profile.clone()),
            });
            let selector = key.as_ref().map(WorkspaceKey::label).unwrap_or_default();
            // Connected: the one on screen, or one kept open behind it.
            let connected = key.filter(|key| {
                is_current || self.open_connections().iter().any(|ws| ws.key() == *key)
            });
            let dot = connected.as_ref().map(|key| self.connection_color(key));
            let close = connected
                .clone()
                .filter(|_| self.open_connections().len() > 1);
            let open = connected
                .as_ref()
                .is_some_and(|key| self.unfolded_dbs.contains(&key.label()));
            let fold = connected.clone();
            let folded = connected.clone();
            let pinned = connected.clone();
            let clicked = connected.clone();
            let group: gpui_kit::SharedString = format!("db-row-{ix}").into();
            let row =
                h_flex()
                    .id(("server-db", ix))
                    .control(Role::TreeItem, format!("Database {name}"))
                    .aria_selected(on_screen)
                    .when_some(folded.clone(), |el, key| {
                        el.folds(
                            open,
                            self.on_fold(cx, move |this, _, cx| this.toggle_database(&key, cx)),
                        )
                    })
                    .debug_selector(|| format!("db-{selector}"))
                    .group(group.clone())
                    .h(zpx(24.))
                    .pl(zpx(4.))
                    .pr_2()
                    .gap_1()
                    .items_center()
                    .when(!allowed, |el| el.opacity(0.6))
                    .when(on_screen, |el| el.bg(self.selected_bg()))
                    .when(!on_screen, |el| el.hover(move |s| s.bg(hover)))
                    .when(allowed, |el| {
                        el.cursor_pointer().on_click(cx.listener(
                            move |this, event: &ClickEvent, window, cx| {
                                // The first click of a double-click opened it.
                                if event.click_count() > 1 {
                                    return;
                                }
                                match clicked.as_ref().filter(|_| is_current) {
                                    Some(key) => this.toggle_database(key, cx),
                                    None => this.switch_database(&target, window, cx),
                                }
                            },
                        ))
                    })
                    .child(
                        div()
                            .id(("db-unfold", ix))
                            .mouse_only()
                            .w(zpx(14.))
                            .flex_shrink_0()
                            .when_some(fold, |el, key| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_database(&key, cx);
                                }))
                            })
                            .when(dot.is_some(), |el| {
                                el.child(
                                    Icon::new(if open {
                                        LucideIcon::ChevronDown
                                    } else {
                                        LucideIcon::ChevronRight
                                    })
                                    .size(zpx(14.))
                                    .text_color(muted),
                                )
                            }),
                    )
                    .child(Icon::new(LucideIcon::Database).size(zpx(14.)).text_color(
                        if on_screen {
                            self.c(self.palette.accent)
                        } else {
                            muted
                        },
                    ))
                    .child(
                        row_name(name.clone())
                            .text_ui()
                            .when(on_screen, |el| el.text_color(self.c(self.palette.accent))),
                    )
                    .child(gives_way(tags.join(" · ")).text_small().text_color(muted))
                    .when_some(close, |el, key| {
                        el.child(
                            div()
                                .opacity(0.)
                                .group_hover(group, |s| s.opacity(1.))
                                .child(
                                    self.icon_button_sized(
                                        ("db-disconnect", ix),
                                        LucideIcon::X,
                                        "Close connection",
                                        false,
                                        20.,
                                        12.,
                                    )
                                    .mouse_only()
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.close_connection(key.clone(), window, cx);
                                        },
                                    )),
                                ),
                        )
                    })
                    .when_some(dot, |el, color| {
                        el.child(if is_current && busy {
                            self.spinner("db-busy", 12.)
                        } else {
                            div()
                                .size(zpx(8.))
                                .flex_shrink_0()
                                .rounded(zpx(4.))
                                .bg(color)
                                .into_any_element()
                        })
                    });
            let row = self.named_row(row, NamedKind::Database, "", &name, cx);
            let row = match info {
                Some(info) => row
                    .context_menu(object_menu::server_database_menu(
                        weak.clone(),
                        info.clone(),
                        is_current,
                    ))
                    .into_any_element(),
                None => row.into_any_element(),
            };
            let children = pinned.as_ref().filter(|_| open).and_then(|key| {
                if is_current {
                    Some(self.render_database_children(filter, cx).into_any_element())
                } else {
                    self.other_trees.borrow_mut().remove(&key.label())
                }
            });
            let into = if system { &mut system_list } else { &mut list };
            *into = std::mem::replace(into, v_flex()).child(row);
            if let Some((children, key)) = children.zip(pinned) {
                let target = name.clone();
                // Ids are kept apart per database, and stay the same when it
                // moves on screen, so the click that moved it still lands.
                let body = div()
                    .id(gpui_kit::SharedString::from(format!("db-tree-{name}")))
                    .when(!is_current, |el| {
                        // Its rows and menus work on the database on screen.
                        el.capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                            this.switch_database(&target, window, cx)
                        }))
                    })
                    .child(children);
                let branch = self.pin_branch(
                    2,
                    name.clone(),
                    LucideIcon::Database,
                    body.into_any_element(),
                    move |this, cx| this.toggle_database(&key, cx),
                );
                *into = std::mem::replace(into, v_flex()).child(branch);
            }
        }
        if tree.databases.is_none() {
            list = list.child(self.loading_row("databases-loading", "Loading databases…"));
        }
        out = out.child(list);
        if system_count > 0 {
            let show = self.section_open("db-system") || rows_hold_focus;
            out = out.child(self.group_fold_row(
                "db-system",
                LucideIcon::Settings,
                "System",
                system_count,
                cx,
            ));
            if show {
                out = out.child(system_list);
            }
        }
        out.into_any_element()
    }

    /// Roles and tablespaces: the groups of the server itself, under the
    /// connection and beside its databases.
    pub(super) fn render_server_level_groups(
        &self,
        filter: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let weak = cx.entity().downgrade();
        let tree = &self.ws.server_tree;
        let matches = |name: &str| filter.is_empty() || name.to_ascii_lowercase().contains(filter);
        let mut out = v_flex();

        let roles: Vec<&RoleInfo> = match &tree.roles {
            Some(Ok(list)) => list.iter().filter(|r| matches(&r.name)).collect(),
            _ => Vec::new(),
        };
        let role_count = matches!(tree.roles, Some(Ok(_))).then_some(roles.len());
        out = out.child(
            self.server_group_row(
                ServerGroup::Roles,
                LucideIcon::Users,
                "Roles",
                role_count,
                tree.roles_open,
                cx,
            )
            .context_menu(object_menu::roles_group_menu(weak.clone())),
        );
        if tree.roles_open {
            let mut list = self.nest();
            if let Some(note) = self.server_note(tree.roles.as_ref()) {
                list = list.child(note);
            }
            for (ix, role) in roles.into_iter().enumerate() {
                let mut tags = Vec::new();
                if role.superuser {
                    tags.push("superuser");
                }
                if !role.login {
                    tags.push("group");
                }
                let row = self.server_item(
                    ("server-role", ix),
                    if role.login {
                        LucideIcon::UserRound
                    } else {
                        LucideIcon::Users
                    },
                    &role.name,
                    tags.join(" · "),
                    false,
                );
                list = list.child(
                    self.named_row(row, NamedKind::Role, "", &role.name, cx)
                        .context_menu(object_menu::role_menu(weak.clone(), role.name.clone())),
                );
            }
            out = out.child(list);
        }

        out = out.child(self.object_group(ServerGroup::Tablespaces, filter, cx));

        out.into_any_element()
    }

    /// Extensions, types and the other groups that belong to the connected
    /// database, drawn inside it.
    pub(super) fn render_database_level_groups(
        &self,
        filter: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let weak = cx.entity().downgrade();
        let tree = &self.ws.server_tree;
        let matches = |name: &str| filter.is_empty() || name.to_ascii_lowercase().contains(filter);
        let mut out = v_flex();

        let (installed, available): (Vec<&ExtensionInfo>, Vec<&ExtensionInfo>) =
            match &tree.extensions {
                Some(Ok(list)) => list
                    .iter()
                    .filter(|e| matches(&e.name))
                    .partition(|e| e.installed.is_some()),
                _ => (Vec::new(), Vec::new()),
            };
        let ext_count = matches!(tree.extensions, Some(Ok(_))).then_some(installed.len());
        out = out.child(
            self.server_group_row(
                ServerGroup::Extensions,
                LucideIcon::Puzzle,
                "Extensions",
                ext_count,
                tree.extensions_open,
                cx,
            )
            .context_menu(object_menu::extensions_group_menu(weak.clone())),
        );
        if tree.extensions_open {
            let mut list = self.nest();
            if let Some(note) = self.server_note(tree.extensions.as_ref()) {
                list = list.child(note);
            }
            for (ix, ext) in installed.into_iter().enumerate() {
                let version = ext.installed.clone().unwrap_or_default();
                let detail = match (&ext.default_version, ext.update_available()) {
                    (Some(next), true) => format!("{version} → {next}"),
                    _ => version,
                };
                let row = self.server_item(
                    ("server-ext", ix),
                    LucideIcon::Puzzle,
                    &ext.name,
                    detail,
                    false,
                );
                list = list.child(
                    self.named_row(row, NamedKind::Extension, "", &ext.name, cx)
                        .when(ext.update_available(), |el| {
                            el.text_color(self.c(self.palette.warn))
                        })
                        .context_menu(object_menu::extension_menu(
                            weak.clone(),
                            ext.name.clone(),
                            true,
                        )),
                );
            }
            if !available.is_empty() {
                list = list.child(self.server_group_row(
                    ServerGroup::Available,
                    LucideIcon::Package,
                    "Available",
                    Some(available.len()),
                    tree.available_open,
                    cx,
                ));
                let wanted = available
                    .iter()
                    .any(|e| self.is_named(NamedKind::Extension, "", &e.name));
                if tree.available_open || wanted {
                    let mut more = self.nest();
                    for (ix, ext) in available.into_iter().enumerate() {
                        let row = self.server_item(
                            ("server-avail", ix),
                            LucideIcon::Package,
                            &ext.name,
                            ext.default_version.clone().unwrap_or_default(),
                            true,
                        );
                        more = more.child(
                            self.named_row(row, NamedKind::Extension, "", &ext.name, cx)
                                .context_menu(object_menu::extension_menu(
                                    weak.clone(),
                                    ext.name.clone(),
                                    false,
                                )),
                        );
                    }
                    list = list.child(more);
                }
            }
            out = out.child(list);
        }

        let types: Vec<&TypeInfo> = match &tree.types {
            Some(Ok(list)) => list
                .iter()
                .filter(|t| matches(&t.name) || matches(&t.schema))
                .collect(),
            _ => Vec::new(),
        };
        let type_count = matches!(tree.types, Some(Ok(_))).then_some(types.len());
        out = out.child(
            self.server_group_row(
                ServerGroup::Types,
                LucideIcon::Shapes,
                "Types",
                type_count,
                tree.types_open,
                cx,
            )
            .context_menu(object_menu::types_group_menu(weak.clone())),
        );
        if tree.types_open {
            let mut list = self.nest();
            if let Some(note) = self.server_note(tree.types.as_ref()) {
                list = list.child(note);
            }
            if types.is_empty() && matches!(tree.types, Some(Ok(_))) {
                list = list.child(
                    div()
                        .pl(zpx(22.))
                        .h(zpx(22.))
                        .child(self.muted("No user types")),
                );
            }
            for (ix, info) in types.into_iter().enumerate() {
                let icon = match info.kind {
                    TypeKind::Enum => LucideIcon::ListTree,
                    TypeKind::Domain => LucideIcon::ShieldCheck,
                    TypeKind::Composite => LucideIcon::Braces,
                    TypeKind::Range => LucideIcon::Rows3,
                };
                let name = if info.schema == "public" {
                    info.name.clone()
                } else {
                    format!("{}.{}", info.schema, info.name)
                };
                let detail = match info.kind {
                    TypeKind::Enum => format!("enum · {}", info.labels.len()),
                    kind => kind.label().to_string(),
                };
                let row = self.server_item(("server-type", ix), icon, &name, detail, false);
                list = list.child(
                    self.named_row(row, NamedKind::Type, &info.schema, &info.name, cx)
                        .context_menu(object_menu::type_menu(weak.clone(), info.clone())),
                );
            }
            out = out.child(list);
        }
        for group in [
            ServerGroup::Publications,
            ServerGroup::Subscriptions,
            ServerGroup::ForeignData,
            ServerGroup::EventTriggers,
            ServerGroup::SchemaObjects,
        ] {
            out = out.child(self.object_group(group, filter, cx));
        }
        out.into_any_element()
    }

    /// A group of server objects: its header and, when open, its rows.
    fn object_group(&self, group: ServerGroup, filter: &str, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let tree = &self.ws.server_tree;
        let open = tree.open.contains(&group);
        let kinds = group.object_kinds();
        let (icon, label) = group_look(group);
        let matches = |o: &&ServerObject| {
            filter.is_empty()
                || o.name.to_ascii_lowercase().contains(filter)
                || o.schema.to_ascii_lowercase().contains(filter)
        };
        let listed = |kind: &ServerObjectKind| -> Vec<&ServerObject> {
            match tree.objects.get(kind) {
                Some(Ok(list)) => list.iter().filter(matches).collect(),
                _ => Vec::new(),
            }
        };
        // Foreign data counts its wrappers; servers and mappings nest.
        let counted: &[ServerObjectKind] = if group == ServerGroup::ForeignData {
            &kinds[..1]
        } else {
            kinds
        };
        let loaded = counted
            .iter()
            .all(|k| matches!(tree.objects.get(k), Some(Ok(_))));
        let count = loaded.then(|| counted.iter().map(|k| listed(k).len()).sum::<usize>());
        let header = self
            .server_group_row(group, icon, label, count, open, cx)
            .context_menu(object_menu::server_objects_group_menu(weak.clone(), group));
        if !open {
            return header.into_any_element();
        }
        let mut list = self.nest();
        for kind in kinds {
            if let Some(note) = self.server_note(tree.objects.get(kind)) {
                list = list.child(note);
            }
        }
        if count == Some(0) {
            list = list.child(
                div()
                    .pl(zpx(22.))
                    .h(zpx(22.))
                    .child(self.muted(format!("No {}s", counted[0].label()))),
            );
        }
        let mut ix = 0usize;
        let mut row = |this: &Self, o: &ServerObject, depth: f32, cx: &mut Context<Self>| {
            ix += 1;
            let name = if o.schema.is_empty() || o.schema == "public" {
                o.name.clone()
            } else {
                format!("{}.{}", o.schema, o.name)
            };
            let item = this.server_item(
                ("server-object", ix),
                kind_icon(o.kind),
                &name,
                object_detail(o),
                o.built_in || !o.enabled,
            );
            div().pl(zpx(depth * 14.)).child(
                this.named_row(item, NamedKind::Server(o.kind), &o.schema, &o.name, cx)
                    .context_menu(object_menu::server_object_menu(weak.clone(), o.clone())),
            )
        };
        if group == ServerGroup::ForeignData {
            let servers = listed(&ServerObjectKind::ForeignServer);
            let mappings = listed(&ServerObjectKind::UserMapping);
            for o in listed(&ServerObjectKind::ForeignDataWrapper) {
                list = list.child(row(self, o, 0., cx));
                for server in servers.iter().filter(|s| s.parent == o.name) {
                    list = list.child(row(self, server, 1., cx));
                    for mapping in mappings.iter().filter(|m| m.parent == server.name) {
                        list = list.child(row(self, mapping, 2., cx));
                    }
                }
            }
        } else {
            for kind in kinds {
                let objects = listed(kind);
                if kinds.len() > 1 {
                    if objects.is_empty() {
                        continue;
                    }
                    list = list.child(
                        h_flex()
                            .id(("kind-head", *kind as usize))
                            .pl(zpx(4.))
                            .pt_1()
                            .text_small()
                            .text_color(self.c(self.palette.fg_muted))
                            .child(row_name(format!(
                                "{} · {}",
                                kind_heading(*kind),
                                objects.len()
                            ))),
                    );
                }
                for o in objects {
                    list = list.child(row(self, o, 0., cx));
                }
            }
        }
        v_flex().child(header).child(list).into_any_element()
    }
}

fn kind_heading(kind: ServerObjectKind) -> &'static str {
    match kind {
        ServerObjectKind::Collation => "Collations",
        ServerObjectKind::TextSearchConfig => "Text search configurations",
        ServerObjectKind::Aggregate => "Aggregates",
        ServerObjectKind::Operator => "Operators",
        _ => "",
    }
}

fn group_look(group: ServerGroup) -> (LucideIcon, &'static str) {
    match group {
        ServerGroup::Tablespaces => (LucideIcon::HardDrive, "Tablespaces"),
        ServerGroup::Publications => (LucideIcon::RadioTower, "Publications"),
        ServerGroup::Subscriptions => (LucideIcon::Inbox, "Subscriptions"),
        ServerGroup::ForeignData => (LucideIcon::Globe, "Foreign data"),
        ServerGroup::EventTriggers => (LucideIcon::Zap, "Event triggers"),
        ServerGroup::SchemaObjects => (LucideIcon::Sigma, "Collations, search & operators"),
        _ => (LucideIcon::Database, ""),
    }
}

fn kind_icon(kind: ServerObjectKind) -> LucideIcon {
    match kind {
        ServerObjectKind::Tablespace => LucideIcon::HardDrive,
        ServerObjectKind::Publication => LucideIcon::RadioTower,
        ServerObjectKind::Subscription => LucideIcon::Inbox,
        ServerObjectKind::ForeignDataWrapper => LucideIcon::Globe,
        ServerObjectKind::ForeignServer => LucideIcon::Server,
        ServerObjectKind::UserMapping => LucideIcon::KeyRound,
        ServerObjectKind::EventTrigger => LucideIcon::Zap,
        ServerObjectKind::Collation => LucideIcon::ArrowDownAZ,
        ServerObjectKind::TextSearchConfig => LucideIcon::TextSearch,
        ServerObjectKind::Aggregate => LucideIcon::Sigma,
        ServerObjectKind::Operator => LucideIcon::Equal,
    }
}

/// The short text at the right of an object's row.
pub(super) fn object_detail(o: &ServerObject) -> String {
    let mut parts: Vec<String> = Vec::new();
    match o.kind {
        ServerObjectKind::Tablespace => {
            parts.push(if o.built_in {
                "built in".into()
            } else {
                o.parent.clone()
            });
        }
        ServerObjectKind::Publication => {
            parts.push(if o.parent.is_empty() {
                format!("{} tables", o.items.len())
            } else {
                o.parent.clone()
            });
        }
        ServerObjectKind::Subscription => {
            if !o.enabled {
                parts.push("disabled".into());
            }
            parts.push(o.items.join(", "));
        }
        ServerObjectKind::ForeignDataWrapper => parts.push("wrapper".into()),
        ServerObjectKind::ForeignServer => parts.push("server".into()),
        ServerObjectKind::UserMapping => parts.push("user mapping".into()),
        // The row is dimmed too; the event shows in the CREATE script.
        ServerObjectKind::EventTrigger => parts.push(if o.enabled {
            o.parent.clone()
        } else {
            "disabled".into()
        }),
        ServerObjectKind::Collation | ServerObjectKind::TextSearchConfig => {
            parts.push(o.detail.clone())
        }
        ServerObjectKind::Aggregate | ServerObjectKind::Operator => {
            parts.push(format!("({})", o.detail))
        }
    }
    parts.retain(|p| !p.is_empty());
    parts.join(" · ")
}
