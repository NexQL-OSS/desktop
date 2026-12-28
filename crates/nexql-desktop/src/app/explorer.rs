//! The sidebar: connections, saved queries, the live object tree, and the
//! properties of the selected object.

use crate::access::{Control as _, FollowsFocus as _, Role};
use crate::kit::zpx;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::resizable::{resizable_panel, v_resizable};
use gpui_kit::component::{
    Icon, Sizable as _, h_flex, input::Input, spinner::Spinner, tooltip::Tooltip, v_flex,
};
use gpui_kit::px;
use gpui_kit::{
    ClickEvent, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use nexql_desktop_engine::NamedKind;
use nexql_desktop_engine::{DbObject, ObjectKind, TableInfo, catalog};

use super::conn_workspace::Workspace;
use super::connect::ConnState;
use super::connection_form::ProfileTest;
use super::ddl_dialog::DialogKind;
use super::ui::{Btn, PANEL_HEADER_H, RADIUS, TextScale as _};
use super::{NexqlDesktopApp, RailSection, ResultTab, UiEvent};
use super::{object_menu, table_tree};

/// Who made the objects in a run of schemas.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Bucket {
    User,
    Extension,
    System,
}

/// Rows drawn in the tree before asking the user to filter.
const MAX_TREE_ROWS: usize = 400;

/// How a schema's objects are grouped, in the order shown.
pub(super) const OBJECT_GROUPS: &[(&str, LucideIcon, &[ObjectKind])] = &[
    (
        "Tables",
        LucideIcon::Table,
        &[ObjectKind::Table, ObjectKind::PartitionedTable],
    ),
    (
        "Foreign tables",
        LucideIcon::TableProperties,
        &[ObjectKind::ForeignTable],
    ),
    ("Views", LucideIcon::Eye, &[ObjectKind::View]),
    (
        "Materialized views",
        LucideIcon::Layers,
        &[ObjectKind::MaterializedView],
    ),
    (
        "Functions",
        LucideIcon::SquareFunction,
        &[ObjectKind::Function],
    ),
    ("Procedures", LucideIcon::Workflow, &[ObjectKind::Procedure]),
    ("Sequences", LucideIcon::Hash, &[ObjectKind::Sequence]),
];

/// Objects the explorer creates through a guided dialog.
const NEW_OBJECT_DIALOGS: &[(LucideIcon, &str, DialogKind)] = &[
    (LucideIcon::Table, "New table", DialogKind::CreateTable),
    (LucideIcon::Eye, "New view", DialogKind::CreateView),
    (
        LucideIcon::ListTree,
        "New index on the selected table",
        DialogKind::CreateIndex,
    ),
    (LucideIcon::Hash, "New sequence", DialogKind::CreateSequence),
    (
        LucideIcon::SquareFunction,
        "New function",
        DialogKind::CreateFunction,
    ),
    (
        LucideIcon::Workflow,
        "New procedure",
        DialogKind::CreateProcedure,
    ),
    (LucideIcon::Braces, "New type", DialogKind::CreateType),
    (
        LucideIcon::ShieldCheck,
        "New domain",
        DialogKind::CreateDomain,
    ),
    (
        LucideIcon::FileCode,
        "New rule on the selected table",
        DialogKind::CreateRule,
    ),
    (
        LucideIcon::TableProperties,
        "New foreign table",
        DialogKind::CreateForeignTable,
    ),
    (
        LucideIcon::Puzzle,
        "New extension",
        DialogKind::CreateExtension,
    ),
    (
        LucideIcon::Server,
        "New foreign server",
        DialogKind::CreateServer,
    ),
    (
        LucideIcon::KeyRound,
        "New user mapping",
        DialogKind::CreateUserMapping,
    ),
    (
        LucideIcon::Zap,
        "New event trigger",
        DialogKind::CreateEventTrigger,
    ),
    (LucideIcon::Folder, "New schema", DialogKind::CreateSchema),
];

#[derive(Default)]
pub(super) struct ObjectDetail {
    pub info: Option<TableInfo>,
    pub definition: Option<String>,
    pub error: Option<String>,
    /// What it depends on and what depends on it.
    pub dependencies: Vec<catalog::Dependency>,
    /// The lists follow links of links, not only direct ones.
    pub transitive: bool,
    /// The lists are being read again.
    pub dependencies_loading: bool,
}

/// `12345` → `12k`, for row estimates in the tree.
fn compact_count(n: i64) -> String {
    match n {
        n if n >= 1_000_000_000 => format!("{:.1}B", n as f64 / 1e9),
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
        n if n >= 10_000 => format!("{}k", n / 1000),
        n if n >= 1_000 => format!("{:.1}k", n as f64 / 1e3),
        n => n.to_string(),
    }
}

/// A tree row's name: one line, cut with an ellipsis. It keeps its room
/// before the text beside it does (see [`gives_way`]).
pub(super) fn row_text(name: impl Into<SharedString>) -> gpui_kit::Div {
    div().flex_auto().min_w_0().truncate().child(name.into())
}

/// The `tag:` words of the explorer filter (lowercased, without the prefix)
/// and the rest of it, which filters objects.
/// The name of a tree row with how many are in it, for screen readers.
pub(super) fn counted(label: &str, count: Option<usize>) -> String {
    match count {
        Some(count) => format!("{label}, {count}"),
        None => label.to_string(),
    }
}

pub(super) fn split_tag_filter(filter: &str) -> (Vec<String>, String) {
    let mut tags = Vec::new();
    let mut rest = Vec::new();
    for word in filter.split_whitespace() {
        match word.get(..4) {
            Some(prefix) if prefix.eq_ignore_ascii_case("tag:") => {
                let tag = word[4..].trim_start_matches('#').to_lowercase();
                if !tag.is_empty() {
                    tags.push(tag);
                }
            }
            _ => rest.push(word),
        }
    }
    (tags, rest.join(" "))
}

/// Whether a connection with `tags` passes every `tag:` word of the filter.
/// A word matches a tag it equals, or starts when it ends in `*`.
pub(super) fn tags_match(tags: &[String], wanted: &[String]) -> bool {
    wanted.iter().all(|want| {
        tags.iter().any(|tag| {
            let tag = tag.to_lowercase();
            match want.strip_suffix('*') {
                Some(prefix) => tag.starts_with(prefix),
                None => tag == *want,
            }
        })
    })
}

/// Connections filed by folder path: sub-folders, then the connections
/// directly in it.
#[derive(Default)]
struct FolderNode<'a> {
    folders: BTreeMap<&'a str, FolderNode<'a>>,
    members: Vec<&'a str>,
}

impl<'a> FolderNode<'a> {
    fn insert(&mut self, path: &'a str, name: &'a str) {
        let mut node = self;
        for segment in path.split('/') {
            node = node.folders.entry(segment).or_default();
        }
        node.members.push(name);
    }

    fn count(&self) -> usize {
        self.members.len() + self.folders.values().map(FolderNode::count).sum::<usize>()
    }
}

/// [`row_text`] with the whole name on hover. For rows that have no tooltip
/// of their own; the row needs an id.
pub(super) fn row_name(name: impl Into<SharedString>) -> gpui_kit::Stateful<gpui_kit::Div> {
    let name: SharedString = name.into();
    row_text(name.clone())
        .id("row-name")
        .tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx))
}

/// Text after a name that is cut before the name is.
pub(super) fn gives_way(text: impl Into<SharedString>) -> gpui_kit::Div {
    let mut el = div().min_w_0().truncate().child(text.into());
    el.style().flex_shrink = Some(1000.);
    el
}

/// A trail crumb for an explorer object.
pub(super) fn object_crumb(object: &DbObject) -> super::dep_trail::Crumb {
    super::dep_trail::Crumb::new(
        object.schema.clone(),
        object.name.clone(),
        object.kind.label(),
        Some(object.oid),
    )
}

impl NexqlDesktopApp {
    pub(super) fn select_object(
        &mut self,
        object: DbObject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_object_inner(object, true, window, cx);
    }

    /// Opens `object` without starting a new dependency trail: the trail
    /// already says how it was reached.
    pub(super) fn select_object_keeping_trail(
        &mut self,
        object: DbObject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_object_inner(object, false, window, cx);
    }

    fn select_object_inner(
        &mut self,
        object: DbObject,
        reset_trail: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let qualified = object.qualified_name();
        self.ws.dba.maint_table_input.update(cx, |input, cx| {
            input.set_value(qualified, window, cx);
        });
        self.pending_reveal = None;
        self.reveal_row.set(None);
        self.reveal_part.borrow_mut().take();
        self.ws.focus = None;
        self.ws.named_focus = None;
        if reset_trail {
            self.ws.dep_trail.reset(object_crumb(&object));
        }
        self.ws.selected_object = Some(object.clone());
        self.ws.object_detail = None;
        let recent_key = (object.schema.clone(), object.name.clone());
        self.ws.recent_objects.retain(|k| k != &recent_key);
        self.ws.recent_objects.insert(0, recent_key);
        self.ws.recent_objects.truncate(20);
        if let Some(pk) = self.ws.persist_key() {
            let _ = crate::connection_marks::save_recents(
                &self.env.state_store,
                &pk,
                &self.ws.recent_objects,
            );
        }
        self.show_result_tab(ResultTab::Object);
        if self.active_rail == RailSection::Settings {
            self.active_rail = RailSection::Sql;
        }
        self.load_object_detail(object, false);
        cx.notify();
    }

    /// Reads the object's columns, definition and dependencies; `transitive`
    /// follows dependencies of dependencies too.
    pub(super) fn load_object_detail(&self, object: DbObject, transitive: bool) {
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let mut detail = ObjectDetail {
                transitive,
                ..ObjectDetail::default()
            };
            if object.kind.is_relation() && object.kind != ObjectKind::Sequence {
                match catalog::table_info(&meta, object.oid).await {
                    Ok(info) => detail.info = Some(info),
                    Err(err) => detail.error = Some(err.to_string()),
                }
            }
            match catalog::object_definition(&meta, &object).await {
                Ok(definition) => detail.definition = definition,
                Err(err) => detail.error = Some(err.to_string()),
            }
            let options = if transitive {
                catalog::DependencyOptions::transitive()
            } else {
                catalog::DependencyOptions::default()
            };
            let target = catalog::DependencyTarget::from(&object);
            match catalog::dependencies(&meta, &target, options).await {
                Ok(dependencies) => detail.dependencies = dependencies,
                Err(err) => detail.error = Some(err.to_string()),
            }
            let _ = events.send(UiEvent::ObjectDetail {
                workspace,
                oid: object.oid,
                detail: Box::new(detail),
            });
        });
    }

    /// Switches the selected object's dependency lists between direct links
    /// and links of links.
    pub(super) fn toggle_transitive_dependencies(&mut self, cx: &mut Context<Self>) {
        let Some(object) = self.ws.selected_object.clone() else {
            return;
        };
        let transitive = !self.ws.object_detail.as_ref().is_some_and(|d| d.transitive);
        if let Some(detail) = self.ws.object_detail.as_mut() {
            detail.transitive = transitive;
            detail.dependencies_loading = true;
        }
        self.load_object_detail(object, transitive);
        cx.notify();
    }

    /// Opens a read-only query listing what a type, extension, trigger or
    /// constraint depends on and what depends on it, and runs it.
    pub(super) fn open_dependencies_query(
        &mut self,
        target: catalog::DependencyTarget,
        label: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = format!(
            "-- Dependencies of {label}: depends_on = true is what it needs,\n\
             -- false is what needs it.\n{};\n",
            catalog::dependencies_sql(&target, catalog::DependencyOptions::default())
        );
        let title = format!("{}_dependencies.sql", label.replace([' ', '.'], "_"));
        self.open_tab(Some(title), sql, window, cx);
        self.active_rail = RailSection::Sql;
        self.run_whole_tab(cx);
    }

    pub(super) fn preview_rows(
        &mut self,
        object: &DbObject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sql = format!("SELECT *\nFROM {}\nLIMIT 100;\n", object.qualified_name());
        self.open_tab(Some(object.name.clone()), sql, window, cx);
        self.active_rail = RailSection::Sql;
        self.run_whole_tab(cx);
    }

    /// A folding sidebar section header in the VS Code style.
    fn section_header(
        &self,
        key: &'static str,
        title: &'static str,
        count: Option<usize>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let open = !self.collapsed_sections.contains(key);
        let hover = self.hover_bg();
        h_flex()
            .id(key)
            .control(Role::Button, title)
            .aria_expanded(open)
            .h(zpx(26.))
            .flex_shrink_0()
            .pl_1()
            .pr_1()
            .gap_1()
            .items_center()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.collapsed_sections.remove(key) {
                    this.collapsed_sections.insert(key);
                }
                cx.notify();
            }))
            .child(
                Icon::new(if open {
                    LucideIcon::ChevronDown
                } else {
                    LucideIcon::ChevronRight
                })
                .size(zpx(14.))
                .text_color(self.c(self.palette.fg_muted)),
            )
            .child(self.label(title).text_color(self.c(self.palette.fg1)))
            .when_some(count, |el, n| {
                el.child(self.count_badge(n, self.palette.fg_muted))
            })
            .child(div().flex_1())
    }

    /// A folding group row inside the tree ("System", "Extensions"), with the
    /// number of things it holds.
    pub(super) fn group_fold_row(
        &self,
        key: &'static str,
        icon: LucideIcon,
        label: &'static str,
        count: usize,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        self.fold_row(
            key,
            icon,
            label,
            Some(count),
            self.section_open(key),
            cx.listener(move |this, _, _, cx| this.toggle_section(key, cx)),
        )
    }

    pub(super) fn fold_row(
        &self,
        id: &'static str,
        icon: LucideIcon,
        label: &'static str,
        count: Option<usize>,
        open: bool,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let hover = self.hover_bg();
        let muted = self.c(self.palette.fg_muted);
        h_flex()
            .id(id)
            .control(Role::TreeItem, counted(label, count))
            .aria_expanded(open)
            .h(zpx(24.))
            .pl(zpx(4.))
            .pr_2()
            .gap_1()
            .items_center()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(on_click)
            .child(
                Icon::new(if open {
                    LucideIcon::ChevronDown
                } else {
                    LucideIcon::ChevronRight
                })
                .size(zpx(14.))
                .text_color(muted),
            )
            .child(Icon::new(icon).size(zpx(14.)).text_color(muted))
            .child(row_name(label).text_ui())
            .when_some(count, |el, n| {
                el.child(self.muted(n.to_string()).flex_shrink_0())
            })
    }

    /// Folders that start closed: for these the set holds the open ones.
    fn closed_by_default(key: &str) -> bool {
        matches!(key, "db-saved" | "db-system" | "ext-objects")
    }

    /// The sidebar's own dock has one fold for the whole window; the groups
    /// inside a database's tree fold on their own database only.
    fn section_set(&self, key: &'static str) -> &BTreeSet<&'static str> {
        if key == "sec-saved" {
            &self.collapsed_sections
        } else {
            &self.ws.collapsed_sections
        }
    }

    pub(super) fn section_open(&self, key: &'static str) -> bool {
        self.section_set(key).contains(key) == Self::closed_by_default(key)
    }

    pub(super) fn toggle_section(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let set = if key == "sec-saved" {
            &mut self.collapsed_sections
        } else {
            &mut self.ws.collapsed_sections
        };
        if !set.remove(key) {
            set.insert(key);
        }
        cx.notify();
    }

    /// A level of the tree. Every row is `pl(4)` + a 14px chevron slot + 4px
    /// gap + a 14px icon, so the guide line at x = 11 runs under the parent's
    /// chevron and each level steps right by 17px.
    pub(super) fn nest(&self) -> gpui_kit::Div {
        v_flex()
            .ml(zpx(11.))
            .pl(zpx(5.))
            .border_l_1()
            .border_color(self.ca(self.palette.fg_muted, 0.4))
    }

    /// The one tree: connection, then its databases, then the schemas and
    /// objects of the connected database. Saved queries keep a section of
    /// their own below it.
    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.live().is_some();
        let fg_muted = self.c(self.palette.fg_muted);

        let body = v_flex()
            .pb_4()
            .children(self.render_search_hits(cx))
            .child(self.render_connections(cx));

        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h(zpx(PANEL_HEADER_H))
                    .flex_shrink_0()
                    .pl_3()
                    .pr_1()
                    .justify_between()
                    .items_center()
                    .child(self.label("EXPLORER"))
                    .child(
                        h_flex()
                            .gap_0p5()
                            .child(
                                self.icon_button(
                                    "add-connection-btn",
                                    LucideIcon::Plus,
                                    "Add connection",
                                    false,
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.open_new_connection_form(window, cx);
                                    },
                                )),
                            )
                            .when(live, |el| {
                                el.child(
                                    self.icon_button(
                                        "refresh-schema-btn",
                                        LucideIcon::RefreshCw,
                                        "Refresh schema",
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.load_catalog();
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    self.icon_button(
                                        "collapse-schemas-btn",
                                        LucideIcon::ChevronsDownUp,
                                        "Collapse all schemas",
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.ws.expanded_schemas.clear();
                                            cx.notify();
                                        },
                                    )),
                                )
                            })
                            .child(
                                self.icon_button(
                                    "hide-sidebar-btn",
                                    LucideIcon::PanelLeftClose,
                                    self.tip("Hide sidebar", "toggle_sidebar"),
                                    false,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
                            ),
                    ),
            )
            .when(
                self.ws.profile.is_some() && !self.profile_names.is_empty(),
                |el| {
                    el.child(
                        div().px_2().pb_1p5().child(
                            Input::new(&self.filter_input)
                                .aria_label("Filter objects")
                                .small()
                                .cleanable(true)
                                .prefix(
                                    Icon::new(LucideIcon::ListFilter)
                                        .size(zpx(13.))
                                        .text_color(fg_muted),
                                ),
                        ),
                    )
                },
            )
            .child(
                div().flex_1().min_h_0().child(
                    self.with_saved_dock(
                        div()
                            .relative()
                            .size_full()
                            .child(
                                div()
                                    .id("sidebar-scroll")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.sidebar_scroll)
                                    .follows_focus(&self.sidebar_scroll)
                                    .child(body)
                                    .child(self.settle_pins(&self.sidebar_scroll)),
                            )
                            .child(self.render_pins(&self.sidebar_scroll, cx))
                            .into_any_element(),
                        cx,
                    ),
                ),
            )
    }

    /// The tree with the saved queries docked under it: a header at the
    /// bottom when folded, a panel of its own height when open.
    fn with_saved_dock(
        &self,
        tree: gpui_kit::AnyElement,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        if self.saved_queries.is_empty() {
            return tree;
        }
        let header = div()
            .flex_shrink_0()
            .border_t_1()
            .border_color(self.ca(self.palette.border, 0.6))
            .child(self.section_header(
                "sec-saved",
                "SAVED QUERIES",
                Some(self.saved_queries.len()),
                cx,
            ));
        if !self.section_open("sec-saved") {
            return v_flex()
                .size_full()
                .child(div().flex_1().min_h_0().child(tree))
                .child(header)
                .into_any_element();
        }
        let dock = v_flex().size_full().child(header).child(
            div()
                .id("saved-scroll")
                .flex_1()
                .min_h_0()
                .scrolls("saved-scroll")
                .child(self.render_saved_queries(cx)),
        );
        let weak = cx.weak_entity();
        v_resizable("sidebar-split")
            .on_resize(move |state, _, cx| {
                let last = state.read(cx).sizes().last().copied();
                let _ = weak.update(cx, |app, _| {
                    if let Some(h) = last {
                        app.saved_h = f32::from(h);
                    }
                });
            })
            .child(resizable_panel().child(tree))
            .child(
                resizable_panel()
                    .size(px(self.saved_h))
                    .size_range(px(80.)..px(900.))
                    .child(dock),
            )
            .into_any_element()
    }

    fn render_connection_row(
        &self,
        idx: usize,
        name: &str,
        indent_px: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover = self.hover_bg();
        let selected_bg = self.selected_bg();
        let active = self.ws.profile.as_deref() == Some(name);
        let open = !self.folded_conns.contains(name);
        let connected = matches!(self.ws.conn, ConnState::Live(_) | ConnState::Connecting);
        let status = active.then(|| self.connection_dot());
        // Open behind the one on screen.
        let parked = (!active)
            .then(|| {
                self.open_connections()
                    .into_iter()
                    .find(|ws| ws.profile.as_deref() == Some(name))
                    .map(|ws| self.connection_color(&ws.key()))
            })
            .flatten();
        let expandable =
            parked.is_some() || (active && !matches!(self.ws.conn, ConnState::Offline));
        let fold = name.to_string();
        let target = name.to_string();
        let edit = name.to_string();
        let test = name.to_string();
        let group: SharedString = format!("conn-row-{idx}").into();
        let tested = self.profile_tests.get(name).map(|t| match t {
            ProfileTest::Running => (
                LucideIcon::LoaderCircle,
                self.c(self.palette.fg_muted),
                "Testing…".to_string(),
            ),
            ProfileTest::Passed(msg) => (
                LucideIcon::CircleCheck,
                self.c(self.palette.ok),
                msg.clone(),
            ),
            ProfileTest::Failed(msg) => {
                (LucideIcon::CircleX, self.c(self.palette.err), msg.clone())
            }
        });
        h_flex()
            .id(("conn-prof", idx))
            .control(
                Role::TreeItem,
                format!("Connection {name}, {}", self.connection_state(name)),
            )
            .aria_selected(active)
            .when(expandable, |el| {
                let fold = target.clone();
                el.folds(
                    open,
                    self.on_fold(cx, move |this, _, cx| this.toggle_connection(&fold, cx)),
                )
            })
            .debug_selector(|| format!("conn-{name}"))
            .group(group.clone())
            .h(zpx(28.))
            .mx_1()
            .rounded(zpx(8.))
            .pl(zpx(indent_px))
            .pr_1()
            .gap_1p5()
            .items_center()
            .cursor_pointer()
            .when(active, |el| el.bg(selected_bg))
            .when(!active, |el| el.hover(move |s| s.bg(hover)))
            .when(!active, |el| {
                let tip = format!("Connect to {name}");
                el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                // The first click of a double-click opened it.
                if event.click_count() > 1 {
                    return;
                }
                // The one on screen folds and unfolds; any other opens.
                if active && connected {
                    this.toggle_connection(&target, cx);
                } else {
                    this.open_profile(&target, window, cx);
                }
            }))
            .child(
                div()
                    .id(("conn-unfold", idx))
                    .mouse_only()
                    .w(zpx(14.))
                    .flex_shrink_0()
                    .when(expandable, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_connection(&fold, cx);
                        }))
                        .child(
                            Icon::new(if open {
                                LucideIcon::ChevronDown
                            } else {
                                LucideIcon::ChevronRight
                            })
                            .size(zpx(14.))
                            .text_color(self.c(self.palette.fg_muted)),
                        )
                    }),
            )
            .children(parked.map(|color| {
                div()
                    .size(zpx(8.))
                    .flex_shrink_0()
                    .rounded(zpx(4.))
                    .bg(color)
            }))
            .child(
                Icon::new(LucideIcon::Server)
                    .size(zpx(14.))
                    .text_color(if active {
                        self.c(self.palette.accent)
                    } else {
                        self.c(self.palette.fg_muted)
                    }),
            )
            .map(|el| {
                // The row of any other connection has the name in its own tip.
                if active {
                    el.child(row_name(name.to_string()).text_ui())
                } else {
                    el.child(row_text(name.to_string()).text_ui())
                }
            })
            .children(self.tag_chips(name))
            .when_some(status, |el, color| el.child(self.dot(color, 7.)))
            .when_some(tested, |el, (icon, color, message)| {
                el.child(
                    div()
                        .id(("conn-test-state", idx))
                        .child(Icon::new(icon).size(zpx(13.)).text_color(color))
                        .tooltip(move |window, cx| Tooltip::new(message.clone()).build(window, cx)),
                )
            })
            .child(
                h_flex()
                    .opacity(0.)
                    .group_hover(group, |s| s.opacity(1.))
                    .child(
                        self.icon_button_sized(
                            ("conn-test", idx),
                            LucideIcon::Plug,
                            "Test connection",
                            false,
                            22.,
                            13.,
                        )
                        .mouse_only()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.test_saved_profile(&test, cx);
                        })),
                    )
                    .child(
                        self.icon_button_sized(
                            ("conn-edit", idx),
                            LucideIcon::Pencil,
                            "Edit connection",
                            false,
                            22.,
                            13.,
                        )
                        .mouse_only()
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.open_connection_editor_for(&edit, window, cx);
                            },
                        )),
                    ),
            )
            .context_menu(object_menu::connection_menu(
                cx.entity().downgrade(),
                name.to_string(),
                active,
            ))
    }

    /// Up to two of a connection's tags as small chips, then `+N`.
    fn tag_chips(&self, name: &str) -> Vec<gpui_kit::Div> {
        let Some(tags) = self.config.profiles.get(name).map(|p| &p.tags) else {
            return Vec::new();
        };
        let mut chips: Vec<gpui_kit::Div> = tags
            .iter()
            .take(2)
            .map(|tag| {
                div()
                    .flex_shrink_0()
                    .px(zpx(5.))
                    .rounded(zpx(6.))
                    .text_xs()
                    .bg(self.ca(self.palette.accent, 0.12))
                    .text_color(self.c(self.palette.accent))
                    .child(tag.clone())
            })
            .collect();
        if tags.len() > 2 {
            chips.push(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(self.c(self.palette.fg_muted))
                    .child(format!("+{}", tags.len() - 2)),
            );
        }
        chips
    }

    /// A folder row: folds what is in it. `path` is its full path; the
    /// connections outside any folder use the empty path.
    /// The state of a connection in a word, which the row shows as a colour.
    fn connection_state(&self, name: &str) -> &'static str {
        if self.ws.profile.as_deref() != Some(name) {
            let parked = self
                .open_connections()
                .iter()
                .any(|ws| ws.profile.as_deref() == Some(name));
            return if parked { "open" } else { "not connected" };
        }
        match &self.ws.conn {
            super::connect::ConnState::Live(_) => "connected",
            super::connect::ConnState::Connecting => "connecting",
            super::connect::ConnState::Disconnected(_) => "disconnected",
            super::connect::ConnState::Failed(_) => "failed",
            super::connect::ConnState::Offline => "not connected",
        }
    }

    fn render_connection_group_header(
        &self,
        idx: usize,
        title: &str,
        path: &str,
        depth: usize,
        count: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let folded = self.folded_folders.contains(path);
        let hover = self.hover_bg();
        let key = path.to_string();
        h_flex()
            .id(("conn-group", idx))
            .control(Role::TreeItem, format!("Folder {title}, {count}"))
            .aria_expanded(!folded)
            .debug_selector(|| format!("conn-folder-{path}"))
            .h(zpx(22.))
            .mx_1()
            .rounded(zpx(6.))
            .pl(zpx(4. + 12. * depth.saturating_sub(1) as f32))
            .pr_2()
            .gap_1()
            .items_center()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .text_color(self.c(self.palette.fg_muted))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.folded_folders.remove(&key) {
                    this.folded_folders.insert(key.clone());
                }
                cx.notify();
            }))
            .child(
                Icon::new(if folded {
                    LucideIcon::ChevronRight
                } else {
                    LucideIcon::ChevronDown
                })
                .size(zpx(12.))
                .text_color(self.c(self.palette.fg_muted)),
            )
            .child(
                Icon::new(if folded {
                    LucideIcon::Folder
                } else {
                    LucideIcon::FolderOpen
                })
                .size(zpx(12.))
                .text_color(self.c(self.palette.fg_muted)),
            )
            .child(row_text(format!("{title} ({count})")).text_xs())
    }

    /// A folder's row, then (unless folded) its sub-folders and connections.
    #[allow(clippy::too_many_arguments)]
    fn push_folder(
        &self,
        mut list: gpui_kit::Div,
        title: &str,
        path: String,
        node: &FolderNode<'_>,
        depth: usize,
        row_idx: &mut usize,
        group_idx: &mut usize,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        list = list.child(self.render_connection_group_header(
            *group_idx,
            title,
            &path,
            depth,
            node.count(),
            cx,
        ));
        *group_idx += 1;
        if self.folded_folders.contains(&path) {
            return list;
        }
        for (segment, child) in &node.folders {
            let child_path = if path.is_empty() {
                (*segment).to_string()
            } else {
                format!("{path}/{segment}")
            };
            list = self.push_folder(
                list,
                segment,
                child_path,
                child,
                depth + 1,
                row_idx,
                group_idx,
                cx,
            );
        }
        for member in &node.members {
            list = self.push_connection(list, *row_idx, member, cx);
            *row_idx += 1;
        }
        list
    }

    /// A connection and, when it is open and unfolded, everything under it.
    fn push_connection(
        &self,
        list: gpui_kit::Div,
        idx: usize,
        name: &str,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let indent_px = self.connection_indent(Some(name));
        let list = list.child(self.render_connection_row(idx, name, indent_px, cx));
        let active = self.ws.profile.as_deref() == Some(name);
        let children = if self.folded_conns.contains(name) {
            None
        } else if active {
            Some(self.render_connection_children(cx).into_any_element())
        } else {
            self.other_connections.borrow_mut().remove(name)
        };
        let Some(children) = children else {
            return list;
        };
        let behind = self.parked_database(name).map(Workspace::key);
        // Ids are kept apart per connection, and stay the same when it moves
        // on screen, so the click that moved it still lands.
        let body = div()
            .id(SharedString::from(format!("conn-tree-{name}")))
            .when_some(behind.filter(|_| !active), |el, key| {
                // Its rows and menus work on the connection on screen.
                el.capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                    this.show_workspace(key.clone(), window, cx);
                }))
            })
            .child(children);
        let fold = name.to_string();
        list.child(self.pin_branch(
            0,
            name.to_string(),
            LucideIcon::Server,
            body,
            move |this, cx| this.toggle_connection(&fold, cx),
        ))
    }

    /// What hangs off the connection in `self.ws`: its databases (the open
    /// ones unfold into schemas and objects), then the server's own groups.
    pub(super) fn render_connection_children(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let indent_px = self.connection_indent(self.ws.profile.as_deref());
        let filter = &self.object_filter();
        // Row margin (4) + its indent + half the chevron slot.
        let mut level = self
            .nest()
            .ml(zpx(4. + indent_px + 7.))
            .pb_1()
            .child(self.render_connection_notices(cx));
        if matches!(self.ws.conn, ConnState::Live(_) | ConnState::Connecting) {
            level = level
                .child(self.render_databases(filter, cx))
                .child(self.render_server_level_groups(filter, cx));
        }
        level
    }

    /// Connections step right when they are listed in folders, one step
    /// per folder level.
    fn connection_indent(&self, name: Option<&str>) -> f32 {
        if self.profile_groups.is_empty() {
            return 4.;
        }
        let depth = name
            .and_then(|n| self.profile_groups.get(n))
            .map_or(1, |folder| folder.split('/').count());
        16. + 12. * (depth - 1) as f32
    }

    /// The explorer filter without its `tag:` words: what objects match.
    pub(super) fn object_filter(&self) -> String {
        split_tag_filter(&self.table_filter).1
    }

    fn render_connections(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = v_flex().pb_1();
        if self.profile_names.is_empty() {
            list = list.child(
                v_flex()
                    .px_4()
                    .py_2()
                    .gap_2()
                    .child(self.muted("No connections yet."))
                    .child(
                        self.icon_label_button(
                            "empty-add-connection-btn",
                            LucideIcon::Plus,
                            "Add connection",
                            Btn::Primary,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_new_connection_form(window, cx);
                        })),
                    ),
            );
        } else {
            let (wanted, _) = split_tag_filter(&self.table_filter);
            let shown: Vec<&str> = self
                .profile_names
                .iter()
                .map(String::as_str)
                .filter(|name| {
                    wanted.is_empty()
                        || self
                            .config
                            .profiles
                            .get(*name)
                            .is_some_and(|p| tags_match(&p.tags, &wanted))
                })
                .collect();
            if shown.is_empty() {
                let tags = wanted.join(", ");
                return list.child(
                    div()
                        .px_4()
                        .py_2()
                        .child(self.muted(format!("No connection is tagged {tags}."))),
                );
            }
            if self.profile_groups.is_empty() {
                for (idx, name) in shown.into_iter().enumerate() {
                    list = self.push_connection(list, idx, name, cx);
                }
                return list;
            }
            let mut root = FolderNode::default();
            let mut ungrouped = FolderNode::default();
            for name in shown {
                match self.profile_groups.get(name) {
                    Some(folder) => root.insert(folder, name),
                    None => ungrouped.members.push(name),
                }
            }
            let mut row_idx = 0usize;
            let mut group_idx = 0usize;
            for (segment, node) in &root.folders {
                list = self.push_folder(
                    list,
                    segment,
                    (*segment).to_string(),
                    node,
                    1,
                    &mut row_idx,
                    &mut group_idx,
                    cx,
                );
            }
            if !ungrouped.members.is_empty() {
                list = self.push_folder(
                    list,
                    "Ungrouped",
                    String::new(),
                    &ungrouped,
                    1,
                    &mut row_idx,
                    &mut group_idx,
                    cx,
                );
            }
        }
        list
    }

    /// Connection errors and the prompts that block a connect, shown right
    /// under the connection they are about.
    fn render_connection_notices(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg0 = self.c(self.palette.bg0);
        let err = self.c(self.palette.err);
        let warn = self.c(self.palette.warn);
        let muted = self.c(self.palette.fg_muted);
        let mut list = v_flex();
        if matches!(self.ws.conn, ConnState::Offline) && self.ws.profile.is_some() {
            list = list.child(
                h_flex()
                    .mx_2()
                    .mt_1()
                    .p_2()
                    .gap_2()
                    .items_center()
                    .rounded(zpx(RADIUS))
                    .bg(bg0)
                    .child(Icon::new(LucideIcon::Plug).size(zpx(14.)).text_color(muted))
                    .child(
                        div()
                            .flex_1()
                            .text_small()
                            .text_color(muted)
                            .child("Not connected"),
                    )
                    .child(
                        self.button("explorer-connect-btn", "Connect", Btn::Primary)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.connect_current(false, cx)),
                            ),
                    ),
            );
        }
        if let ConnState::Disconnected(why) = &self.ws.conn {
            list = list.child(
                v_flex()
                    .mx_2()
                    .mt_1()
                    .p_2()
                    .gap_1p5()
                    .rounded(zpx(RADIUS))
                    .bg(self.ca(self.palette.warn, 0.08))
                    .border_1()
                    .border_color(self.ca(self.palette.warn, 0.4))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .child(
                                Icon::new(LucideIcon::TriangleAlert)
                                    .size(zpx(14.))
                                    .text_color(warn),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_small()
                                    .text_color(warn)
                                    .child(why.clone()),
                            ),
                    )
                    .child(
                        self.icon_label_button(
                            "explorer-reconnect-btn",
                            LucideIcon::RefreshCw,
                            "Reconnect",
                            Btn::Primary,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.reconnect(cx))),
                    ),
            );
        }
        if let ConnState::Failed(why) = &self.ws.conn {
            list = list.child(
                h_flex()
                    .mx_2()
                    .mt_1()
                    .p_2()
                    .gap_2()
                    .items_start()
                    .rounded(zpx(RADIUS))
                    .bg(self.ca(self.palette.err, 0.08))
                    .border_1()
                    .border_color(self.ca(self.palette.err, 0.4))
                    .child(
                        Icon::new(LucideIcon::CircleX)
                            .size(zpx(14.))
                            .text_color(err),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_small()
                            .text_color(err)
                            .child(why.clone()),
                    ),
            );
        }
        if let Some(prompt) = &self.ws.host_key_prompt {
            list = list.child(
                v_flex()
                    .mx_2()
                    .mt_1()
                    .p_2()
                    .gap_1p5()
                    .rounded(zpx(RADIUS))
                    .bg(bg0)
                    .border_1()
                    .border_color(warn)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_small()
                            .text_color(warn)
                            .child(Icon::new(LucideIcon::KeyRound).size(zpx(13.)))
                            .child(format!(
                                "First connection to SSH host {}:{}",
                                prompt.host, prompt.port
                            )),
                    )
                    .child(div().text_small().child(prompt.fingerprint.clone()))
                    .child(self.muted(
                        "Trust it only if this fingerprint matches what your server admin gives you.",
                    ))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                self.button("trust-host-btn", "Trust and connect", Btn::Primary)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.trust_host_key(cx)),
                                    ),
                            )
                            .child(
                                self.button("reject-host-btn", "Cancel", Btn::Normal)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ws.host_key_prompt = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }
        if let Some(prompt) = &self.ws.passphrase_prompt {
            let title = if prompt.wrong {
                "That passphrase did not unlock the SSH key"
            } else {
                "The SSH key is protected by a passphrase"
            };
            list = list.child(
                v_flex()
                    .mx_2()
                    .mt_1()
                    .p_2()
                    .gap_1p5()
                    .rounded(zpx(RADIUS))
                    .bg(bg0)
                    .border_1()
                    .border_color(warn)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_small()
                            .text_color(warn)
                            .child(Icon::new(LucideIcon::KeyRound).size(zpx(13.)))
                            .child(title),
                    )
                    .child(div().text_small().child(prompt.key_path.clone()))
                    .child(Input::new(&self.ssh_passphrase_input).aria_label("SSH key passphrase").small())
                    .child(self.muted(
                        "Kept in memory until NexQL quits, never saved. To skip this, add the key to ssh-agent with ssh-add.",
                    ))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                self.button("unlock-key-btn", "Unlock and connect", Btn::Primary)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.submit_ssh_passphrase(window, cx)
                                    })),
                            )
                            .child(
                                self.button("cancel-key-btn", "Cancel", Btn::Normal).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.cancel_ssh_passphrase(window, cx)
                                    }),
                                ),
                            ),
                    ),
            );
        }
        list
    }

    fn render_saved_queries(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = v_flex().pb_1();
        for (idx, query) in self.saved_queries.iter().enumerate() {
            list = list.child(self.saved_query_row("saved-query", idx, query, 22., cx));
        }
        list
    }

    /// One saved query; `kind` keeps the ids apart where the same query is
    /// listed twice (its own section and under its database).
    fn saved_query_row(
        &self,
        kind: &'static str,
        idx: usize,
        query: &nexql_state::SavedQuery,
        indent_px: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover = self.hover_bg();
        let open = query.id.clone();
        let delete = query.id.clone();
        let name = query.id.clone();
        let word = crate::snippets::word_of(query);
        let saved_drag_palette = self.palette.clone();
        let saved_drag = crate::drag_drop::ExplorerDrag::SavedQuery {
            title: query.title.clone(),
            sql: query.sql_text.clone(),
        };
        let group: SharedString = format!("{kind}-{idx}").into();
        h_flex()
            .id((kind, idx))
            .control(Role::TreeItem, format!("Saved query {}", query.title))
            .group(group.clone())
            .h(zpx(24.))
            .pl(zpx(indent_px))
            .pr_1()
            .gap_1()
            .items_center()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_saved_query(&open, window, cx);
            }))
            .on_drag(saved_drag, move |drag, _, _, cx| {
                super::drag_drop::drag_preview(drag, LucideIcon::Bookmark, &saved_drag_palette, cx)
            })
            .child(
                Icon::new(LucideIcon::FileCode)
                    .size(zpx(14.))
                    .text_color(self.c(self.palette.fg_muted)),
            )
            .child(row_name(query.title.clone()).text_ui())
            .children(word.map(|word| self.kbd(word)))
            .child(
                h_flex()
                    .opacity(0.)
                    .group_hover(group, |s| s.opacity(1.))
                    .child(
                        self.icon_button_sized(
                            (
                                match kind {
                                    "saved-query" => "saved-query-word",
                                    _ => "db-saved-query-word",
                                },
                                idx,
                            ),
                            LucideIcon::Tag,
                            "Snippet word",
                            false,
                            20.,
                            13.,
                        )
                        .mouse_only()
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.ask_snippet_word(&name, window, cx);
                            },
                        )),
                    )
                    .child(
                        self.icon_button_sized(
                            (
                                match kind {
                                    "saved-query" => "saved-query-delete",
                                    _ => "db-saved-query-delete",
                                },
                                idx,
                            ),
                            LucideIcon::Trash,
                            "Delete saved query",
                            false,
                            20.,
                            13.,
                        )
                        .mouse_only()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.delete_saved_query(&delete, cx);
                        })),
                    ),
            )
    }

    /// The saved queries that belong to this database: saved against it, or
    /// against no particular one.
    fn database_saved_queries(&self, database: &str) -> Vec<&nexql_state::SavedQuery> {
        self.saved_queries
            .iter()
            .filter(|q| {
                q.profile_id
                    .as_deref()
                    .is_none_or(|p| Some(p) == self.ws.profile.as_deref())
                    && q.database_name.as_deref().is_none_or(|d| d == database)
            })
            .collect()
    }

    /// Inside the connected database: the buttons that create objects, its
    /// saved queries, its schemas with their objects, and the groups that
    /// belong to the database (extensions, types and so on).
    /// A turning spinner the size of a tree icon.
    pub(super) fn spinner(&self, id: &'static str, size: f32) -> gpui_kit::AnyElement {
        let color = self.c(self.palette.fg_muted);
        if crate::kit::reduce_motion() {
            return Icon::new(LucideIcon::LoaderCircle)
                .size(zpx(size))
                .text_color(color)
                .into_any_element();
        }
        div()
            .id(id)
            .child(
                Spinner::new()
                    .icon(LucideIcon::LoaderCircle)
                    .with_size(zpx(size))
                    .color(color),
            )
            .into_any_element()
    }

    /// A tree row that stands in for something still being read.
    pub(super) fn loading_row(&self, id: &'static str, label: &str) -> impl IntoElement {
        h_flex()
            .pl(zpx(4.))
            .h(zpx(24.))
            .gap_1()
            .items_center()
            .child(self.spinner(id, 13.))
            .child(self.muted(label.to_string()))
    }

    pub(super) fn render_database_children(
        &self,
        filter: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let fg_muted = self.c(self.palette.fg_muted);
        let hover = self.hover_bg();
        let selected_bg = self.selected_bg();
        let index = self.ws.schema_index.borrow();

        let mut tree = self.nest().pb_1();
        if self.live().is_none() {
            return tree.child(self.loading_row("db-connecting", "Connecting…"));
        }
        // New objects go in the schema of the selected object, else public.
        let default_schema = self
            .ws
            .selected_object
            .as_ref()
            .map_or_else(|| "public".to_string(), |o| o.schema.clone());
        let mut templates = h_flex()
            .pl(zpx(1.))
            .pb_1p5()
            .gap_0p5()
            .items_center()
            .child(self.hint_icon(
                "new-object-hint",
                LucideIcon::Plus,
                format!("Create an object in {default_schema}"),
                fg_muted,
            ))
            .child(div().w(zpx(2.)));
        let selected_table = self
            .ws
            .selected_object
            .as_ref()
            .filter(|o| {
                matches!(
                    o.kind,
                    ObjectKind::Table | ObjectKind::PartitionedTable | ObjectKind::MaterializedView
                )
            })
            .map(|o| o.name.clone())
            .unwrap_or_default();
        for (idx, (icon, tip, kind)) in NEW_OBJECT_DIALOGS.iter().enumerate() {
            let (kind, schema) = (*kind, default_schema.clone());
            let object = if matches!(kind, DialogKind::CreateIndex | DialogKind::CreateRule) {
                selected_table.clone()
            } else {
                String::new()
            };
            let schema = if matches!(
                kind,
                DialogKind::CreateSchema
                    | DialogKind::CreateExtension
                    | DialogKind::CreateServer
                    | DialogKind::CreateUserMapping
                    | DialogKind::CreateEventTrigger
            ) {
                String::new()
            } else {
                schema
            };
            templates = templates.child(
                self.icon_button_sized(("new-object-dialog", idx), *icon, *tip, false, 22., 13.)
                    .mouse_only()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_ddl_dialog(kind, &schema, &object, window, cx);
                    })),
            );
        }
        tree = tree.child(templates);
        if self.ws.catalog_loading && index.objects.is_empty() {
            tree = tree.child(self.loading_row("db-reading-schema", "Reading schema…"));
        }

        let database = self.database_name();
        let saved = self.database_saved_queries(&database);
        if !saved.is_empty() {
            let open = self.section_open("db-saved");
            tree = tree.child(
                h_flex()
                    .id("db-saved-folder")
                    .control(Role::TreeItem, format!("Saved queries, {}", saved.len()))
                    .folds(
                        open,
                        self.on_fold(cx, |this, _, cx| this.toggle_section("db-saved", cx)),
                    )
                    .h(zpx(24.))
                    .pl(zpx(4.))
                    .pr_2()
                    .gap_1()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_section("db-saved", cx)))
                    .child(
                        Icon::new(if open {
                            LucideIcon::ChevronDown
                        } else {
                            LucideIcon::ChevronRight
                        })
                        .size(zpx(14.))
                        .text_color(fg_muted),
                    )
                    .child(
                        Icon::new(LucideIcon::FileCode)
                            .size(zpx(14.))
                            .text_color(self.c(self.palette.accent)),
                    )
                    .child(row_name("Saved queries").text_ui())
                    .child(self.muted(saved.len().to_string()).flex_shrink_0()),
            );
            if open {
                let mut rows = self.nest();
                for (idx, query) in saved.into_iter().enumerate() {
                    rows = rows.child(self.saved_query_row("db-saved-query", idx, query, 22., cx));
                }
                tree = tree.child(rows);
            }
        }

        // What people created, and apart from it what extensions installed.
        let mut schemas: BTreeMap<&str, Vec<&DbObject>> = BTreeMap::new();
        let mut extension_schemas: BTreeMap<&str, Vec<&DbObject>> = BTreeMap::new();
        for object in &index.objects {
            if filter.is_empty()
                || object.name.to_ascii_lowercase().contains(filter)
                || object.schema.to_ascii_lowercase().contains(filter)
            {
                let into = if object.from_extension {
                    &mut extension_schemas
                } else {
                    &mut schemas
                };
                into.entry(&object.schema).or_default().push(object);
            }
        }
        let extension_count: usize = extension_schemas.values().map(Vec::len).sum();
        // An empty schema has no objects to be listed by.
        if let Some(focus) = &self.ws.named_focus
            && focus.named.kind == NamedKind::Schema
            && !object_menu::is_system_schema(&focus.named.name)
            && !extension_schemas.contains_key(focus.named.name.as_str())
        {
            schemas.entry(&focus.named.name).or_default();
        }
        let built_schemas = schemas.len();
        // pg_catalog and information_schema, once their group has been opened.
        let mut system_schemas: BTreeMap<&str, Vec<&DbObject>> = BTreeMap::new();
        if let Some(Ok(objects)) = &self.ws.server_tree.system_objects {
            for object in objects {
                if filter.is_empty()
                    || object.name.to_ascii_lowercase().contains(filter)
                    || object.schema.to_ascii_lowercase().contains(filter)
                {
                    system_schemas
                        .entry(&object.schema)
                        .or_default()
                        .push(object);
                }
            }
        }
        let system_loaded = matches!(self.ws.server_tree.system_objects, Some(Ok(_)));
        let system_count: usize = system_schemas.values().map(Vec::len).sum();
        if schemas.is_empty() && extension_schemas.is_empty() && !self.ws.catalog_loading {
            tree = tree.child(
                div()
                    .pl(zpx(22.))
                    .py_1()
                    .child(self.muted(if filter.is_empty() {
                        "This database has no user objects."
                    } else {
                        "Nothing matches the filter."
                    })),
            );
        }

        let revealed = self.reveal_row.get();
        let mut drawn = 0;
        let mut truncated = false;
        let mut schema_ix: usize = 0;
        // `tree` holds the saved queries so far; each bucket of schemas is
        // built on its own and they are joined after the loop.
        let head = std::mem::replace(&mut tree, v_flex());
        let mut parts: Vec<gpui_kit::Div> = Vec::new();
        let buckets = [
            (Bucket::User, schemas),
            (Bucket::Extension, extension_schemas),
            (Bucket::System, system_schemas),
        ];
        for (bucket, schemas) in buckets {
            if bucket == Bucket::Extension && extension_count == 0 {
                continue;
            }
            // Extension and system schemas share names with user ones: keep
            // their fold state apart.
            let key_of = |schema: &str| match bucket {
                Bucket::User => schema.to_string(),
                Bucket::Extension => format!("ext:{schema}"),
                Bucket::System => format!("sys:{schema}"),
            };
            for (schema, objects) in schemas {
                schema_ix += 1;
                let expanded =
                    !filter.is_empty() || self.ws.expanded_schemas.contains(&key_of(schema));
                let name = key_of(schema);
                let alter_name = schema.to_string();
                let schema_drag_palette = self.palette.clone();
                let schema_drag = crate::drag_drop::ExplorerDrag::Schema {
                    name: schema.to_string(),
                };
                let schema_group: SharedString = format!("schema-{schema_ix}").into();
                let selector = format!("schema-{database}-{schema}");
                let header = h_flex()
                    .id(("schema-row", schema_ix))
                    .control(Role::TreeItem, format!("Schema {schema}"))
                    .aria_expanded(expanded)
                    .debug_selector(move || selector.clone())
                    .group(schema_group.clone())
                    .h(zpx(24.))
                    .pl(zpx(4.))
                    .pr_2()
                    .gap_1()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.ws.expanded_schemas.remove(&name) {
                            this.ws.expanded_schemas.insert(name.clone());
                        }
                        cx.notify();
                    }))
                    .on_drag(schema_drag, move |drag, _, _, cx| {
                        super::drag_drop::drag_preview(
                            drag,
                            LucideIcon::Folder,
                            &schema_drag_palette,
                            cx,
                        )
                    })
                    .child(
                        Icon::new(if expanded {
                            LucideIcon::ChevronDown
                        } else {
                            LucideIcon::ChevronRight
                        })
                        .size(zpx(14.))
                        .text_color(fg_muted),
                    )
                    .child(
                        Icon::new(if expanded {
                            LucideIcon::FolderOpen
                        } else {
                            LucideIcon::Folder
                        })
                        .size(zpx(14.))
                        .text_color(self.c(self.palette.warn)),
                    )
                    .child(row_name(schema.to_string()).text_ui())
                    .when(!object_menu::is_system_schema(schema), |el| {
                        el.child(
                            div()
                                .opacity(0.)
                                .group_hover(schema_group, |s| s.opacity(1.))
                                .child(
                                    self.icon_button_sized(
                                        ("schema-alter", schema_ix),
                                        LucideIcon::Pencil,
                                        "Alter schema",
                                        false,
                                        20.,
                                        12.,
                                    )
                                    .mouse_only()
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.open_ddl_dialog(
                                                DialogKind::AlterSchema,
                                                &alter_name,
                                                "",
                                                window,
                                                cx,
                                            );
                                        },
                                    )),
                                ),
                        )
                    })
                    .child(self.muted(objects.len().to_string()).flex_shrink_0());
                tree = tree.child(
                    self.named_row(header, NamedKind::Schema, "", schema, cx)
                        .context_menu(object_menu::schema_menu(weak.clone(), schema.to_string())),
                );
                let has_revealed = objects.iter().any(|o| Some(o.oid) == revealed);
                if !expanded || (truncated && !has_revealed) {
                    continue;
                }
                let mut children = self.nest();
                for (group, group_icon, kinds) in OBJECT_GROUPS {
                    let members: Vec<&DbObject> = objects
                        .iter()
                        .copied()
                        .filter(|o| kinds.contains(&o.kind))
                        .collect();
                    let has_revealed = members.iter().any(|o| Some(o.oid) == revealed);
                    if members.is_empty() || (truncated && !has_revealed) {
                        continue;
                    }
                    let group_open = !filter.is_empty()
                        || self
                            .ws
                            .table_tree
                            .open_groups
                            .contains(&(key_of(schema), group));
                    let toggle = (key_of(schema), *group);
                    children = children.child(
                        h_flex()
                            .id(SharedString::from(format!("group-{schema_ix}-{group}")))
                            .control(Role::TreeItem, format!("{group}, {}", members.len()))
                            .aria_expanded(group_open)
                            .h(zpx(24.))
                            .pl(zpx(4.))
                            .pr_2()
                            .gap_1()
                            .items_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.ws.table_tree.open_groups.remove(&toggle) {
                                    this.ws.table_tree.open_groups.insert(toggle.clone());
                                }
                                cx.notify();
                            }))
                            .child(
                                Icon::new(if group_open {
                                    LucideIcon::ChevronDown
                                } else {
                                    LucideIcon::ChevronRight
                                })
                                .size(zpx(14.))
                                .text_color(fg_muted),
                            )
                            .child(Icon::new(*group_icon).size(zpx(14.)).text_color(fg_muted))
                            .child(row_name(*group).text_ui())
                            .child(self.muted(members.len().to_string()).flex_shrink_0()),
                    );
                    if !group_open {
                        continue;
                    }
                    let mut rows = self.nest();
                    for object in members {
                        if drawn >= MAX_TREE_ROWS && Some(object.oid) != revealed {
                            if !truncated {
                                truncated = true;
                                rows = rows.child(div().pl(zpx(22.)).py_1().child(
                                    self.muted("More objects: type in the filter to narrow."),
                                ));
                            }
                            continue;
                        }
                        drawn += 1;
                        let selected = self
                            .ws
                            .selected_object
                            .as_ref()
                            .is_some_and(|s| s.oid == object.oid && s.kind == object.kind);
                        let (icon, color) = self.kind_icon(object.kind);
                        let drag_palette = self.palette.clone();
                        let drag_item = crate::drag_drop::ExplorerDrag::Object((*object).clone());
                        let target = object.clone();
                        let preview = object.clone();
                        let previewable =
                            object.kind.is_relation() && object.kind != ObjectKind::Sequence;
                        let group: SharedString = format!("obj-{}", object.oid).into();
                        let opens = table_tree::expandable(object.kind);
                        let is_open = self.ws.table_tree.open.contains(&object.oid);
                        let toggled = object.clone();
                        let chevron = div()
                            .id(("obj-open", object.oid as usize))
                            .mouse_only()
                            .w(zpx(14.))
                            .flex_shrink_0()
                            .when(opens, |el| {
                                el.child(
                                    Icon::new(if is_open {
                                        LucideIcon::ChevronDown
                                    } else {
                                        LucideIcon::ChevronRight
                                    })
                                    .size(zpx(14.))
                                    .text_color(fg_muted),
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_table(&toggled, cx);
                                    },
                                ))
                            });
                        rows = rows.child(
                            h_flex()
                                .id(("obj-row", object.oid as usize))
                                .control(
                                    Role::TreeItem,
                                    format!("{}, {}", object.name, object.kind.label()),
                                )
                                .aria_selected(selected)
                                .when(opens, |el| {
                                    let table = object.clone();
                                    el.folds(
                                        is_open,
                                        self.on_fold(cx, move |this, _, cx| {
                                            this.toggle_table(&table, cx)
                                        }),
                                    )
                                })
                                .group(group.clone())
                                .h(zpx(24.))
                                .pl(zpx(4.))
                                .pr_1()
                                .gap_1()
                                .items_center()
                                .cursor_pointer()
                                .when(selected, |el| el.bg(selected_bg))
                                .when(revealed == Some(object.oid), |el| {
                                    el.relative().child(self.scroll_here(object.oid))
                                })
                                .when(!selected, |el| el.hover(move |s| s.bg(hover)))
                                .on_click(cx.listener(
                                    move |this, event: &ClickEvent, window, cx| {
                                        this.click_object(&target, event.click_count(), window, cx);
                                    },
                                ))
                                .on_drag(drag_item, move |drag, _, _, cx| {
                                    super::drag_drop::drag_preview(drag, icon, &drag_palette, cx)
                                })
                                .child(chevron)
                                .child(Icon::new(icon).size(zpx(14.)).text_color(color))
                                .child(row_name(object.name.clone()).text_ui())
                                .when_some(object.row_estimate.filter(|n| *n > 0), |el, rows| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .group_hover(group.clone(), |s| s.opacity(0.))
                                            .child(self.muted(compact_count(rows))),
                                    )
                                })
                                .when(previewable, |el| {
                                    el.child(
                                        div()
                                            .absolute()
                                            .right(zpx(4.))
                                            .opacity(0.)
                                            .group_hover(group, |s| s.opacity(1.))
                                            .child(
                                                self.icon_button_sized(
                                                    ("obj-preview", object.oid as usize),
                                                    LucideIcon::Play,
                                                    "Preview 100 rows",
                                                    false,
                                                    20.,
                                                    12.,
                                                )
                                                .mouse_only()
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        cx.stop_propagation();
                                                        this.preview_rows(&preview, window, cx);
                                                    },
                                                )),
                                            ),
                                    )
                                })
                                .relative()
                                .when(
                                    self.ws.focus.as_ref().is_some_and(|f| {
                                        f.by_bot && f.oid == object.oid && f.part.is_none()
                                    }),
                                    |el| self.bot_highlight(el),
                                )
                                .context_menu(object_menu::object_menu(
                                    weak.clone(),
                                    (*object).clone(),
                                )),
                        );
                        if is_open {
                            let parts = self.render_table_parts(object, cx);
                            let table = (*object).clone();
                            rows = rows.child(self.pin_branch(
                                6,
                                object.name.clone(),
                                icon,
                                parts,
                                move |this, cx| this.toggle_table(&table, cx),
                            ));
                        }
                    }
                    let toggle = (key_of(schema), *group);
                    let head = std::mem::replace(&mut children, self.nest());
                    let rows = self.pin_branch(5, *group, *group_icon, rows, move |this, _| {
                        this.ws.table_tree.open_groups.remove(&toggle);
                    });
                    children = head.child(rows);
                }
                let name = key_of(schema);
                tree = tree.child(self.pin_branch(
                    4,
                    schema.to_string(),
                    LucideIcon::FolderOpen,
                    children,
                    move |this, _| {
                        this.ws.expanded_schemas.remove(&name);
                    },
                ));
            }
            let built = std::mem::replace(&mut tree, v_flex());
            match bucket {
                Bucket::User => {
                    let mut group = v_flex();
                    if !self.ws.favorites.is_empty() {
                        let fav_objects: Vec<DbObject> = self
                            .ws
                            .schema_index
                            .borrow()
                            .objects
                            .iter()
                            .filter(|o| {
                                self.ws
                                    .favorites
                                    .contains(&(o.schema.clone(), o.name.clone()))
                            })
                            .cloned()
                            .collect();
                        if !fav_objects.is_empty() {
                            let fav_open = !filter.is_empty() || self.section_open("db-favorites");
                            group = group.child(self.group_fold_row(
                                "db-favorites",
                                LucideIcon::Star,
                                "Favorites",
                                fav_objects.len(),
                                cx,
                            ));
                            if fav_open {
                                let mut fav_list = self.nest();
                                for obj in fav_objects {
                                    let (icon, color) = self.kind_icon(obj.kind);
                                    let drag_palette = self.palette.clone();
                                    let drag_item =
                                        crate::drag_drop::ExplorerDrag::Object(obj.clone());
                                    let target = obj.clone();
                                    fav_list = fav_list.child(
                                        h_flex()
                                            .id(("fav-row", obj.oid as usize))
                                            .control(
                                                Role::TreeItem,
                                                format!(
                                                    "Favorite {}.{}, {}",
                                                    obj.schema,
                                                    obj.name,
                                                    obj.kind.label()
                                                ),
                                            )
                                            .h(zpx(24.))
                                            .pl(zpx(12.))
                                            .pr_2()
                                            .gap_1()
                                            .items_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(hover))
                                            .on_click(cx.listener(
                                                move |this, event: &ClickEvent, window, cx| {
                                                    this.click_object(
                                                        &target,
                                                        event.click_count(),
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            ))
                                            .on_drag(drag_item, move |drag, _, _, cx| {
                                                super::drag_drop::drag_preview(
                                                    drag,
                                                    icon,
                                                    &drag_palette,
                                                    cx,
                                                )
                                            })
                                            .child(Icon::new(icon).size(zpx(14.)).text_color(color))
                                            .child(
                                                row_name(format!("{}.{}", obj.schema, obj.name))
                                                    .text_ui(),
                                            )
                                            .context_menu(object_menu::object_menu(
                                                weak.clone(),
                                                obj,
                                            )),
                                    );
                                }
                                group = group.child(fav_list);
                            }
                        }
                    }
                    let show = !filter.is_empty() || self.section_open("db-schemas");
                    let count = built_schemas;
                    group = group.child(self.group_fold_row(
                        "db-schemas",
                        LucideIcon::Folders,
                        "Schemas",
                        count,
                        cx,
                    ));
                    if show {
                        let under = self.nest().child(built);
                        group = group.child(self.pin_branch(
                            3,
                            "Schemas",
                            LucideIcon::Folders,
                            under,
                            |this, cx| this.toggle_section("db-schemas", cx),
                        ));
                    }
                    parts.push(group);
                }
                Bucket::Extension => {
                    let show = !filter.is_empty() || self.section_open("ext-objects");
                    let mut group = v_flex().child(self.group_fold_row(
                        "ext-objects",
                        LucideIcon::Puzzle,
                        "Extension objects",
                        extension_count,
                        cx,
                    ));
                    if show {
                        group = group.child(self.nest().child(built));
                    }
                    parts.push(group);
                }
                Bucket::System => {
                    let open = self.ws.server_tree.system_open;
                    let count = system_loaded.then_some(system_count);
                    let mut group = v_flex().child(self.fold_row(
                        "sys-schemas",
                        LucideIcon::Settings,
                        "System schemas",
                        count,
                        open,
                        cx.listener(|this, _, _, cx| this.toggle_system_schemas(cx)),
                    ));
                    if open {
                        let note = match &self.ws.server_tree.system_objects {
                            None => Some("Loading…".to_string()),
                            Some(Err(why)) => Some(why.clone()),
                            Some(Ok(_)) => None,
                        };
                        group = group.child(match note {
                            Some(note) => self
                                .nest()
                                .child(div().pl(zpx(22.)).py_1().child(self.muted(note))),
                            None => self.nest().child(built),
                        });
                    }
                    parts.push(group);
                }
            }
        }
        tree = head;
        for part in parts {
            tree = tree.child(part);
        }
        tree.child(self.render_database_level_groups(filter, cx))
    }

    pub(super) fn kind_icon(&self, kind: ObjectKind) -> (LucideIcon, gpui_kit::Hsla) {
        let p = &self.palette;
        match kind {
            ObjectKind::Table => (LucideIcon::Table, self.c(p.accent)),
            ObjectKind::PartitionedTable => (LucideIcon::Table2, self.c(p.accent)),
            ObjectKind::ForeignTable => (LucideIcon::TableProperties, self.c(p.accent)),
            ObjectKind::View => (LucideIcon::Eye, self.c(p.ok)),
            ObjectKind::MaterializedView => (LucideIcon::Layers, self.c(p.ok)),
            ObjectKind::Sequence => (LucideIcon::Hash, self.c(p.fg_muted)),
            ObjectKind::Function => (LucideIcon::SquareFunction, self.c(p.warn)),
            ObjectKind::Procedure => (LucideIcon::Workflow, self.c(p.warn)),
        }
    }
}

#[cfg(test)]
mod tag_filter_tests {
    use super::{split_tag_filter, tags_match};

    #[test]
    fn tag_words_leave_the_object_filter() {
        let (tags, rest) = split_tag_filter("orders tag:prod TAG:#eu");
        assert_eq!(tags, vec!["prod", "eu"]);
        assert_eq!(rest, "orders");
        assert_eq!(split_tag_filter("tag:").0, Vec::<String>::new());
    }

    #[test]
    fn every_tag_word_must_match() {
        let tags = vec!["Prod".to_string(), "billing".to_string()];
        assert!(tags_match(&tags, &["prod".into()]));
        assert!(tags_match(&tags, &["prod".into(), "bill*".into()]));
        assert!(!tags_match(&tags, &["prod".into(), "eu".into()]));
        assert!(!tags_match(&tags, &["pro".into()]));
        assert!(tags_match(&tags, &[]));
    }
}
