//! Showing what is named but is not a relation or routine: schemas, types,
//! extensions, roles, databases and the server's other objects. Each has a row
//! in the explorer and a card in the Object panel.

use crate::access::{Control as _, FollowsFocus as _, Role};
use crate::kit::zpx;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use nexql_desktop_engine::catalog::ServerObjectKind;
use nexql_desktop_engine::{CatalogName, NamedKind};

use super::server_tree::ServerGroup;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, ResultTab};

/// The named thing the explorer and the Object panel show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NamedFocus {
    pub named: CatalogName,
    pub by_bot: bool,
    /// A system relation waiting for the system objects to be read.
    pub waiting: bool,
}

pub(super) fn kind_label(kind: NamedKind) -> &'static str {
    match kind {
        NamedKind::Schema => "schema",
        NamedKind::Database => "database",
        NamedKind::Type => "type",
        NamedKind::Extension => "extension",
        NamedKind::Role => "role",
        NamedKind::SystemRelation => "system relation",
        NamedKind::Server(kind) => kind.label(),
    }
}

fn group_of(kind: ServerObjectKind) -> ServerGroup {
    [
        ServerGroup::Tablespaces,
        ServerGroup::Publications,
        ServerGroup::Subscriptions,
        ServerGroup::ForeignData,
        ServerGroup::EventTriggers,
        ServerGroup::SchemaObjects,
    ]
    .into_iter()
    .find(|group| group.object_kinds().contains(&kind))
    .unwrap_or(ServerGroup::SchemaObjects)
}

fn yes_no(yes: bool) -> String {
    if yes { "yes" } else { "no" }.to_string()
}

impl NexqlDesktopApp {
    /// Whether the focused thing is this one.
    pub(super) fn is_named(&self, kind: NamedKind, schema: &str, name: &str) -> bool {
        self.ws.named_focus.as_ref().is_some_and(|f| {
            f.named.kind == kind && f.named.name == name && f.named.schema == schema
        })
    }

    /// Unfolds the explorer down to the row of `named` and shows its card.
    pub(super) fn show_named(
        &mut self,
        named: CatalogName,
        by_bot: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_reveal = None;
        self.reveal_row.set(None);
        self.reveal_part.borrow_mut().take();
        self.ws.focus = None;
        self.ws.selected_object = None;
        self.ws.object_detail = None;
        self.ws.dep_trail.clear();
        // A filter could hide the row.
        self.table_filter.clear();
        self.filter_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.sidebar_open = true;
        self.active_rail = RailSection::Sql;
        self.ws.server_tree.databases_open = true;
        let shown = self.ws.key();
        self.unfold_database(&shown);
        let waiting = named.kind == NamedKind::SystemRelation;
        match named.kind {
            NamedKind::Schema => {
                self.ws.collapsed_sections.remove("db-schemas");
                if super::object_menu::is_system_schema(&named.name) {
                    self.open_system_objects(cx);
                    self.ws
                        .expanded_schemas
                        .insert(format!("sys:{}", named.name));
                } else {
                    self.ws.expanded_schemas.insert(named.name.clone());
                }
            }
            NamedKind::Database => self.open_group(ServerGroup::Databases, cx),
            NamedKind::Type => self.open_group(ServerGroup::Types, cx),
            NamedKind::Extension => self.open_group(ServerGroup::Extensions, cx),
            NamedKind::Role => self.open_group(ServerGroup::Roles, cx),
            NamedKind::SystemRelation => self.open_system_objects(cx),
            NamedKind::Server(kind) => self.open_group(group_of(kind), cx),
        }
        self.ws.named_focus = Some(NamedFocus {
            named,
            by_bot,
            waiting,
        });
        self.reveal_named.set(true);
        self.show_result_tab(ResultTab::Object);
        self.workspace_dirty = true;
        if waiting {
            self.reveal_system_relation(window, cx);
        }
        cx.notify();
    }

    fn open_group(&mut self, group: ServerGroup, cx: &mut Context<Self>) {
        let tree = &self.ws.server_tree;
        let open = match group {
            ServerGroup::Roles => tree.roles_open,
            ServerGroup::Extensions => tree.extensions_open,
            ServerGroup::Types => tree.types_open,
            ServerGroup::Databases => tree.databases_open,
            group => tree.open.contains(&group),
        };
        if !open {
            self.toggle_server_group(group, cx);
        } else {
            // It may be newer than the list on screen.
            self.load_server_group(group);
        }
    }

    fn open_system_objects(&mut self, cx: &mut Context<Self>) {
        self.ws.collapsed_sections.remove("db-schemas");
        if !self.ws.server_tree.system_open {
            self.toggle_system_schemas(cx);
        }
    }

    /// Shows a waiting system relation once the system objects are read.
    pub(super) fn reveal_system_relation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focus) = self.ws.named_focus.clone().filter(|f| f.waiting) else {
            return;
        };
        let Some(Ok(objects)) = &self.ws.server_tree.system_objects else {
            return;
        };
        let found = objects
            .iter()
            .find(|o| o.schema == focus.named.schema && o.name == focus.named.name)
            .cloned();
        match found {
            Some(object) => self.show_in_explorer(object, None, focus.by_bot, window, cx),
            None => {
                self.ws.named_focus = None;
                let why = format!(
                    "{}.{} is not listed here.",
                    focus.named.schema, focus.named.name
                );
                self.warn(why, cx);
            }
        }
    }

    /// Makes a row of the tree one that can be picked, and marks and scrolls
    /// to it when it is the focused one.
    pub(super) fn named_row(
        &self,
        row: gpui_kit::Stateful<gpui_kit::Div>,
        kind: NamedKind,
        schema: &str,
        name: &str,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let picked = CatalogName {
            kind,
            schema: schema.to_string(),
            name: name.to_string(),
        };
        // A schema or database row already does something when clicked.
        let row = if matches!(kind, NamedKind::Schema | NamedKind::Database) {
            row
        } else {
            row.control(Role::TreeItem, name.to_string())
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_named(picked.clone(), false, window, cx);
                }))
        };
        if !self.is_named(kind, schema, name) {
            return row;
        }
        let by_bot = self.ws.named_focus.as_ref().is_some_and(|f| f.by_bot);
        let row = row.relative().child(self.scroll_to_named());
        if by_bot {
            self.bot_highlight(row)
        } else {
            row.bg(self.hover_bg())
        }
    }

    /// What is known about the focused thing, as label and value.
    fn named_facts(&self, named: &CatalogName) -> (Vec<(&'static str, String)>, Option<String>) {
        let tree = &self.ws.server_tree;
        let mut facts = Vec::new();
        let mut definition = None;
        if !named.schema.is_empty() {
            facts.push(("Schema", named.schema.clone()));
        }
        match named.kind {
            NamedKind::Schema => {
                let index = self.ws.schema_index.borrow();
                let objects = index.objects.iter().filter(|o| o.schema == named.name);
                facts.push(("Objects", objects.count().to_string()));
            }
            NamedKind::Database => {
                if let Some(Ok(list)) = &tree.databases
                    && let Some(d) = list.iter().find(|d| d.name == named.name)
                {
                    facts.push(("Owner", d.owner.clone()));
                    facts.push(("Encoding", d.encoding.clone()));
                    facts.push(("Collation", d.collate.clone()));
                    if let Some(size) = d.size_bytes {
                        facts.push(("Size", crate::dashboard::fmt_count(size as f64) + " B"));
                    }
                }
            }
            NamedKind::Type => {
                if let Some(Ok(list)) = &tree.types
                    && let Some(t) = list
                        .iter()
                        .find(|t| t.schema == named.schema && t.name == named.name)
                {
                    facts.push(("Type", t.kind.label().to_string()));
                    if !t.labels.is_empty() {
                        facts.push(("Labels", t.labels.join(", ")));
                    }
                    definition = Some(t.definition.clone());
                }
            }
            NamedKind::Extension => {
                if let Some(Ok(list)) = &tree.extensions
                    && let Some(e) = list.iter().find(|e| e.name == named.name)
                {
                    let installed = e.installed.clone();
                    facts.push((
                        "Installed",
                        installed.unwrap_or_else(|| "not installed".into()),
                    ));
                    if let Some(version) = &e.default_version {
                        facts.push(("Default version", version.clone()));
                    }
                    if let Some(schema) = &e.schema {
                        facts.push(("Objects in", schema.clone()));
                    }
                    facts.push(("Description", e.comment.clone()));
                }
            }
            NamedKind::Role => {
                if let Some(Ok(list)) = &tree.roles
                    && let Some(r) = list.iter().find(|r| r.name == named.name)
                {
                    facts.push(("Can log in", yes_no(r.login)));
                    facts.push(("Superuser", yes_no(r.superuser)));
                    facts.push(("Creates databases", yes_no(r.create_db)));
                    facts.push(("Creates roles", yes_no(r.create_role)));
                    facts.push(("Replication", yes_no(r.replication)));
                    facts.push(("Bypasses RLS", yes_no(r.bypass_rls)));
                    if !r.member_of.is_empty() {
                        facts.push(("Member of", r.member_of.join(", ")));
                    }
                }
            }
            NamedKind::SystemRelation => {}
            NamedKind::Server(kind) => {
                if let Some(Ok(list)) = tree.objects.get(&kind)
                    && let Some(o) = list
                        .iter()
                        .find(|o| o.schema == named.schema && o.name == named.name)
                {
                    facts.push(("Owner", o.owner.clone()));
                    facts.push(("Belongs to", o.parent.clone()));
                    facts.push(("Details", o.detail.clone()));
                    facts.push(("Includes", o.items.join(", ")));
                }
            }
        }
        facts.retain(|(_, value)| !value.is_empty());
        (facts, definition)
    }

    pub(super) fn render_named_card(
        &self,
        focus: &NamedFocus,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let named = &focus.named;
        let (facts, definition) = self.named_facts(named);
        let title = match named.schema.as_str() {
            "" => named.name.clone(),
            schema => format!("{schema}.{}", named.name),
        };
        let header = h_flex()
            .gap_2()
            .items_center()
            .child(
                Icon::new(LucideIcon::Box)
                    .size(zpx(16.))
                    .text_color(self.c(self.palette.accent)),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(self.muted(kind_label(named.kind)))
            .when(focus.by_bot, |el| el.child(self.bot_chip()));
        let mut card = v_flex()
            .id("named-card")
            .debug_selector(|| "named-card".into())
            .size_full()
            .scrolls("named-card")
            .p_3()
            .gap_2()
            .child(header);
        for (label, value) in facts {
            card = card.child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .text_ui()
                    .child(div().w(zpx(140.)).flex_shrink_0().child(self.muted(label)))
                    .child(div().flex_1().min_w_0().child(value)),
            );
        }
        if let Some(sql) = definition {
            card = card.child(
                div()
                    .p_2()
                    .rounded(zpx(4.))
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_ui()
                    .child(sql),
            );
        }
        card.into_any_element()
    }
}
