//! The server-wide groups above the schemas, as pgAdmin shows them: login
//! databases, login and group roles, extensions, and the types users created. Each opens on demand and every row has a
//! right-click menu of scripts.

use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use nexql_desktop_engine::catalog::{
    self, DatabaseInfo, ExtensionInfo, RoleInfo, TypeInfo, TypeKind,
};

use super::ui::TextScale as _;
use super::{NexqlDesktopApp, UiEvent, object_menu};

/// A server-wide group in the explorer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ServerGroup {
    Roles,
    Extensions,
    /// Extensions the server could install.
    Available,
    /// Enums, domains, composite and range types.
    Types,
    /// Every database on the server.
    Databases,
}

/// What a background read of a server group returned.
#[derive(Debug)]
pub(super) enum ServerList {
    Roles(Result<Vec<RoleInfo>, String>),
    Extensions(Result<Vec<ExtensionInfo>, String>),
    Types(Result<Vec<TypeInfo>, String>),
    Databases(Result<Vec<DatabaseInfo>, String>),
}

#[derive(Default)]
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
}

impl ServerTree {
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

impl NexqlDesktopApp {
    pub(super) fn toggle_server_group(&mut self, group: ServerGroup, cx: &mut Context<Self>) {
        let tree = &mut self.server_tree;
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
        }
        cx.notify();
    }

    /// Reads a group again, in the background.
    pub(super) fn load_server_group(&mut self, group: ServerGroup) {
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        match group {
            ServerGroup::Roles => self.server_tree.roles = None,
            ServerGroup::Types => self.server_tree.types = None,
            ServerGroup::Databases => self.server_tree.databases = None,
            ServerGroup::Extensions | ServerGroup::Available => self.server_tree.extensions = None,
        }
        let (events, generation) = (self.events.clone(), self.generation);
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
            };
            let _ = events.send(UiEvent::ServerList { generation, list });
        });
    }

    /// Reads the roles once, for dialogs that offer them as choices.
    pub(super) fn ensure_roles_loaded(&mut self) {
        if !matches!(self.server_tree.roles, Some(Ok(_))) {
            self.load_server_group(ServerGroup::Roles);
        }
    }

    /// Reads the open groups again, after the schema changed.
    pub(super) fn reload_server_groups(&mut self) {
        if self.server_tree.roles_open {
            self.load_server_group(ServerGroup::Roles);
        }
        if self.server_tree.extensions_open {
            self.load_server_group(ServerGroup::Extensions);
        }
        if self.server_tree.types_open {
            self.load_server_group(ServerGroup::Types);
        }
        if self.server_tree.databases_open {
            self.load_server_group(ServerGroup::Databases);
        }
    }

    pub(super) fn on_server_list(&mut self, list: ServerList) {
        match list {
            ServerList::Roles(r) => self.server_tree.roles = Some(r),
            ServerList::Extensions(e) => self.server_tree.extensions = Some(e),
            ServerList::Types(t) => self.server_tree.types = Some(t),
            ServerList::Databases(d) => self.server_tree.databases = Some(d),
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
            .h(px(24.))
            .pl(px(8.))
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
                .size(px(14.))
                .text_color(muted),
            )
            .child(
                Icon::new(icon)
                    .size(px(14.))
                    .text_color(self.c(self.palette.accent)),
            )
            .child(div().flex_1().text_ui().child(label))
            .when_some(count, |el, n| el.child(self.muted(n.to_string())))
    }

    fn server_note(&self, state: Option<&Result<impl Sized, String>>) -> Option<AnyElement> {
        match state {
            None => Some(
                div()
                    .pl(px(28.))
                    .h(px(22.))
                    .child(self.muted("Reading…"))
                    .into_any_element(),
            ),
            Some(Err(err)) => Some(
                div()
                    .pl(px(28.))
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
            .h(px(22.))
            .pl(px(8.))
            .pr_2()
            .gap_1p5()
            .items_center()
            .hover(move |s| s.bg(hover))
            .when(dim, |el| el.opacity(0.6))
            .child(Icon::new(icon).size(px(13.)).text_color(muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_ui()
                    .child(name.to_string()),
            )
            .child(div().text_small().text_color(muted).child(detail))
    }

    /// Roles and Extensions, drawn above the schemas.
    pub(super) fn render_server_groups(&self, filter: &str, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let tree = &self.server_tree;
        let guide = self.ca(self.palette.fg_muted, 0.25);
        let matches = |name: &str| filter.is_empty() || name.to_ascii_lowercase().contains(filter);
        let mut out = v_flex()
            .mb_1()
            .pb_1()
            .border_b_1()
            .border_color(self.ca(self.palette.border, 0.6));

        let databases: Vec<&DatabaseInfo> = match &tree.databases {
            Some(Ok(list)) => list.iter().filter(|d| matches(&d.name)).collect(),
            _ => Vec::new(),
        };
        let db_count = matches!(tree.databases, Some(Ok(_))).then_some(databases.len());
        out = out.child(
            self.server_group_row(
                ServerGroup::Databases,
                LucideIcon::Database,
                "Databases",
                db_count,
                tree.databases_open,
                cx,
            )
            .context_menu(object_menu::databases_group_menu(weak.clone())),
        );
        if tree.databases_open {
            let current = self.database_name();
            let mut list = v_flex().ml(px(18.)).border_l_1().border_color(guide);
            if let Some(note) = self.server_note(tree.databases.as_ref()) {
                list = list.child(note);
            }
            for (ix, info) in databases.into_iter().enumerate() {
                let is_current = info.name == current;
                let mut tags = Vec::new();
                if is_current {
                    tags.push("connected".to_string());
                }
                if info.is_template {
                    tags.push("template".into());
                }
                if let Some(bytes) = info.size_bytes {
                    tags.push(crate::dashboard::fmt_bytes(bytes as f64));
                }
                let target = info.name.clone();
                list = list.child(
                    self.server_item(
                        ("server-db", ix),
                        LucideIcon::Database,
                        &info.name,
                        tags.join(" · "),
                        !info.allow_connections,
                    )
                    .when(is_current, |el| el.text_color(self.c(self.palette.accent)))
                    .when(!is_current && info.allow_connections, |el| {
                        el.cursor_pointer().on_click(cx.listener(
                            move |this, event: &gpui_kit::ClickEvent, _, cx| {
                                if event.click_count() >= 2 {
                                    this.switch_database(&target, cx);
                                }
                            },
                        ))
                    })
                    .context_menu(object_menu::server_database_menu(
                        weak.clone(),
                        info.clone(),
                        is_current,
                    )),
                );
            }
            out = out.child(list);
        }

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
            let mut list = v_flex().ml(px(18.)).border_l_1().border_color(guide);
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
                list = list.child(
                    self.server_item(
                        ("server-role", ix),
                        if role.login {
                            LucideIcon::UserRound
                        } else {
                            LucideIcon::Users
                        },
                        &role.name,
                        tags.join(" · "),
                        false,
                    )
                    .context_menu(object_menu::role_menu(weak.clone(), role.name.clone())),
                );
            }
            out = out.child(list);
        }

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
            let mut list = v_flex().ml(px(18.)).border_l_1().border_color(guide);
            if let Some(note) = self.server_note(tree.extensions.as_ref()) {
                list = list.child(note);
            }
            for (ix, ext) in installed.into_iter().enumerate() {
                let version = ext.installed.clone().unwrap_or_default();
                let detail = match (&ext.default_version, ext.update_available()) {
                    (Some(next), true) => format!("{version} → {next}"),
                    _ => version,
                };
                list = list.child(
                    self.server_item(
                        ("server-ext", ix),
                        LucideIcon::Puzzle,
                        &ext.name,
                        detail,
                        false,
                    )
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
                if tree.available_open {
                    let mut more = v_flex().ml(px(18.)).border_l_1().border_color(guide);
                    for (ix, ext) in available.into_iter().enumerate() {
                        more = more.child(
                            self.server_item(
                                ("server-avail", ix),
                                LucideIcon::Package,
                                &ext.name,
                                ext.default_version.clone().unwrap_or_default(),
                                true,
                            )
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
            let mut list = v_flex().ml(px(18.)).border_l_1().border_color(guide);
            if let Some(note) = self.server_note(tree.types.as_ref()) {
                list = list.child(note);
            }
            if types.is_empty() && matches!(tree.types, Some(Ok(_))) {
                list = list.child(
                    div()
                        .pl(px(8.))
                        .h(px(22.))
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
                list = list.child(
                    self.server_item(("server-type", ix), icon, &name, detail, false)
                        .context_menu(object_menu::type_menu(weak.clone(), info.clone())),
                );
            }
            out = out.child(list);
        }
        out.into_any_element()
    }
}
