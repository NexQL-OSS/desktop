//! Following a chat link: bring up the connection it came from, then show the
//! object in the explorer.

use std::sync::Arc;

use gpui_kit::{Context, IntoElement, Styled as _, Window, canvas, point};
use nexql_desktop_engine::{DbObject, catalog};

use super::chat_links::{ObjectRef, Part};
use super::conn_workspace::WorkspaceKey;
use super::connect::ConnState;
use super::explorer::OBJECT_GROUPS;
use super::toast::ToastAction;
use super::{NexqlDesktopApp, RailSection, UiEvent};
use crate::open_files::ObjectLink;
use crate::scripts::ChildKind;

/// What a link picked in the explorer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Focus {
    pub oid: u32,
    pub part: Option<Part>,
    pub by_bot: bool,
}

impl NexqlDesktopApp {
    /// Shows `target` on the connection `conn`, opening it first when it is
    /// closed. It is never looked for on another connection.
    pub(super) fn reveal_from_chat(
        &mut self,
        conn: Option<&WorkspaceKey>,
        target: ObjectRef,
        by_bot: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((conn, profile)) = conn.and_then(|c| Some((c, c.profile.as_deref()?))) else {
            self.warn(
                "This answer is not tied to a connection, so its links cannot be followed.",
                cx,
            );
            return;
        };
        // An open one still works when its profile was since removed.
        let open = self.workspaces().any(|ws| ws.key() == *conn);
        if !open && !self.config.profiles.contains_key(profile) {
            let why = format!(
                "The connection {} no longer exists.",
                self.target_name(conn)
            );
            self.warn(why, cx);
            return;
        }
        self.open_connection(conn.clone(), window, cx);
        // A connect that failed at once has said why.
        if self.ws.key() != *conn
            || matches!(
                self.ws.conn,
                ConnState::Failed(_) | ConnState::Disconnected(_)
            )
        {
            return;
        }
        self.pending_reveal = Some(target);
        self.pending_by_bot = by_bot;
        self.want_schema();
        let loaded = matches!(self.ws.conn, ConnState::Live(_))
            || !self.ws.schema_index.borrow().objects.is_empty();
        // Otherwise it is shown when the schema arrives.
        if loaded && !self.ws.catalog_loading && !matches!(self.ws.conn, ConnState::Connecting) {
            self.reveal_pending(false, window, cx);
        }
    }

    /// Follows a link from outside the app. Any web page can hold one, so it
    /// only reaches connections that are saved here, and one that is not open
    /// waits for a yes: connecting can run a cloud login or a tunnel.
    pub(super) fn open_link(&mut self, link: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = ObjectLink::parse(link) else {
            self.warn(
                "A link was not opened. NexQL opens links to a table, view or function: \
                 nexql://connection/database/object/schema/name.",
                cx,
            );
            return;
        };
        if !self.config.profiles.contains_key(&link.profile) {
            self.warn(
                format!(
                    "A link was not opened: there is no connection named {}.",
                    link.profile
                ),
                cx,
            );
            return;
        }
        let own = self.profile_database(&link.profile) == link.database;
        let key = WorkspaceKey {
            profile: Some(link.profile),
            database: (!own).then_some(link.database),
        };
        let target = ObjectRef::named(0, link.schema, link.name);
        self.close_link_toasts();
        if self
            .workspaces()
            .any(|ws| ws.key() == key && ws.connecting_or_live())
        {
            self.asked_link = None;
            self.reveal_from_chat(Some(&key), target, false, window, cx);
            return;
        }
        let detail = format!(
            "A link from outside NexQL points to {}. Nothing else runs.",
            target.label()
        );
        let title = format!("Connect to {}?", self.target_name(&key));
        self.asked_link = Some((key, target));
        self.push_toast(title, detail, vec![ToastAction::FollowLink], cx);
    }

    pub(super) fn follow_asked_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((key, target)) = self.asked_link.take() {
            self.reveal_from_chat(Some(&key), target, false, window, cx);
        }
    }

    /// Follows a waiting link with the schema just read.
    pub(super) fn reveal_after_catalog(
        &mut self,
        failed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.background {
            return;
        }
        if !failed {
            self.reveal_pending(true, window, cx);
        } else if let Some(target) = self.pending_reveal.take() {
            let why = format!(
                "Could not read the schema of {}, so {} was not opened.",
                self.target_name(&self.ws.key()),
                target.label()
            );
            self.warn(why, cx);
        }
    }

    /// `fresh` says the schema was read after the link was clicked.
    fn reveal_pending(&mut self, fresh: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.pending_reveal.clone() else {
            return;
        };
        if let Some(named) = target.named_target() {
            self.pending_reveal = None;
            let by_bot = self.pending_by_bot;
            self.show_named(named, by_bot, window, cx);
            return;
        }
        let found = target.find(&self.ws.schema_index.borrow().objects).cloned();
        if let Some(object) = found {
            let by_bot = self.pending_by_bot;
            self.show_in_explorer(object.clone(), target.part.clone(), by_bot, window, cx);
            if !fresh {
                self.check_still_there(object);
            }
        } else if !fresh && self.live().is_some() {
            // It may be newer than the schema on screen.
            self.load_catalog();
        } else {
            self.pending_reveal = None;
            let why = format!(
                "{} no longer exists in {}.",
                target.label(),
                self.target_name(&self.ws.key())
            );
            self.warn(why, cx);
        }
        cx.notify();
    }

    /// The schema on screen may be older than a `DROP`.
    fn check_still_there(&self, object: DbObject) {
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            if matches!(catalog::object_exists(&meta, &object).await, Ok(false)) {
                let _ = events.send(UiEvent::ObjectGone {
                    workspace,
                    oid: object.oid,
                });
            }
        });
    }

    /// Reads the schema again, which finds what replaced a dropped object or
    /// says that nothing did.
    pub(super) fn on_object_gone(&mut self, oid: u32) {
        if self.background {
            return;
        }
        let Some(object) = self.ws.selected_object.take_if(|o| o.oid == oid) else {
            return;
        };
        self.ws.object_detail = None;
        self.ws.dep_trail.clear();
        self.pending_reveal = Some(ObjectRef::of(&object));
        self.load_catalog();
    }

    /// Selects `object` and unfolds the tree down to its row, or to the row
    /// of its `part`.
    pub(super) fn show_in_explorer(
        &mut self,
        object: DbObject,
        part: Option<Part>,
        by_bot: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let schema = if object.from_extension {
            // Closed by default, so being listed opens it.
            self.ws.collapsed_sections.insert("ext-objects");
            format!("ext:{}", object.schema)
        } else {
            object.schema.clone()
        };
        self.ws.collapsed_sections.remove("db-schemas");
        let schema = if super::object_menu::is_system_schema(&object.schema) {
            self.ws.server_tree.system_open = true;
            format!("sys:{schema}")
        } else {
            schema
        };
        if let Some((group, ..)) = OBJECT_GROUPS
            .iter()
            .find(|(_, _, kinds)| kinds.contains(&object.kind))
        {
            self.ws
                .table_tree
                .open_groups
                .insert((schema.clone(), group));
        }
        self.ws.expanded_schemas.insert(schema);
        self.ws.server_tree.databases_open = true;
        let shown = self.ws.key();
        self.unfold_database(&shown);
        // A filter could hide the row.
        self.table_filter.clear();
        self.filter_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.sidebar_open = true;
        self.active_rail = RailSection::Sql;
        let oid = object.oid;
        self.select_object(object, window, cx);
        self.reveal_row.set(Some(oid));
        if let Some(part) = &part {
            self.unfold_part(oid, part.kind);
        }
        *self.reveal_part.borrow_mut() = part.clone();
        self.ws.focus = Some(Focus { oid, part, by_bot });
        self.workspace_dirty = true;
    }

    /// Opens the table and the group of `kind` under it, reading its parts.
    fn unfold_part(&mut self, oid: u32, kind: ChildKind) {
        self.ws.table_tree.open.insert(oid);
        if !matches!(self.ws.table_tree.parts.get(&oid), Some(Ok(_))) {
            self.load_table_parts(oid);
        }
        // Columns start open, the rest closed: `toggled` flips either.
        if kind == ChildKind::Column {
            self.ws.table_tree.toggled.remove(&(oid, kind));
        } else {
            self.ws.table_tree.toggled.insert((oid, kind));
        }
    }

    /// The same as `scroll_here`, for the row of the focused named thing.
    pub(super) fn scroll_to_named(&self) -> impl IntoElement + use<> {
        let wanted = self.reveal_named.clone();
        scroll_into_view(self.sidebar_scroll.clone(), move || wanted.replace(false))
    }

    /// The same as `scroll_here`, for the row of a part.
    pub(super) fn scroll_to_part(&self, part: &Part) -> Option<impl IntoElement + use<>> {
        if self.reveal_part.borrow().as_ref() != Some(part) {
            return None;
        }
        let (wanted, part) = (self.reveal_part.clone(), part.clone());
        let scroll = self.sidebar_scroll.clone();
        Some(scroll_into_view(scroll, move || {
            let mine = wanted.borrow().as_ref() == Some(&part);
            if mine {
                wanted.borrow_mut().take();
            }
            mine
        }))
    }

    /// Placed in the row of `oid`: once it has a position, scrolls the
    /// explorer to it, one time.
    pub(super) fn scroll_here(&self, oid: u32) -> impl IntoElement + use<> {
        let wanted = self.reveal_row.clone();
        let scroll = self.sidebar_scroll.clone();
        let part = self.reveal_part.clone();
        scroll_into_view(scroll, move || {
            // With a part to show, its row is the one to scroll to.
            let mine = part.borrow().is_none() && wanted.get() == Some(oid);
            if mine {
                wanted.set(None);
            }
            mine
        })
    }
}

/// Scrolls the explorer to the row this is placed in, when `wanted` says so.
pub(super) fn scroll_into_view(
    scroll: gpui_kit::ScrollHandle,
    wanted: impl FnOnce() -> bool + 'static,
) -> impl IntoElement {
    canvas(
        move |row, window, _| {
            if !wanted() {
                return;
            }
            let view = scroll.bounds();
            if row.top() < view.top() || row.bottom() > view.bottom() {
                let offset = scroll.offset();
                let by = view.center().y - row.center().y;
                scroll.set_offset(point(offset.x, offset.y + by));
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}
