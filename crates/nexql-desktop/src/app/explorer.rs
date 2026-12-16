//! The sidebar: connections, saved queries, the live object tree, and the
//! properties of the selected object.

use std::collections::BTreeMap;
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex, input::Input, spinner::Spinner, tooltip::Tooltip, v_flex,
};
use gpui_kit::{
    ClickEvent, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use nexql_desktop_engine::{DbObject, ObjectKind, TableInfo, catalog};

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
const OBJECT_GROUPS: &[(&str, LucideIcon, &[ObjectKind])] = &[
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
    (LucideIcon::Folder, "New schema", DialogKind::CreateSchema),
];

#[derive(Default)]
pub(super) struct ObjectDetail {
    pub info: Option<TableInfo>,
    pub definition: Option<String>,
    pub error: Option<String>,
    /// What it depends on and what depends on it.
    pub dependencies: Vec<catalog::Dependency>,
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

impl NexqlDesktopApp {
    pub(super) fn select_object(
        &mut self,
        object: DbObject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let qualified = object.qualified_name();
        self.dba.maint_table_input.update(cx, |input, cx| {
            input.set_value(qualified, window, cx);
        });
        self.selected_object = Some(object.clone());
        self.object_detail = None;
        self.show_result_tab(ResultTab::Object);
        if self.active_rail == RailSection::Settings {
            self.active_rail = RailSection::Sql;
        }
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        let (events, generation) = (self.events.clone(), self.generation);
        self.env.runtime.spawn(async move {
            let mut detail = ObjectDetail::default();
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
            match catalog::object_dependencies(&meta, &object).await {
                Ok(dependencies) => detail.dependencies = dependencies,
                Err(err) => detail.error = Some(err.to_string()),
            }
            let _ = events.send(UiEvent::ObjectDetail {
                generation,
                oid: object.oid,
                detail: Box::new(detail),
            });
        });
        cx.notify();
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
        self.run_active_sql(cx);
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
            .h(px(26.))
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
                .size(px(14.))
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
            .h(px(24.))
            .pl(px(4.))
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
                .size(px(14.))
                .text_color(muted),
            )
            .child(Icon::new(icon).size(px(14.)).text_color(muted))
            .child(div().flex_1().text_ui().child(label))
            .when_some(count, |el, n| el.child(self.muted(n.to_string())))
    }

    /// Folders that start closed: for these the set holds the open ones.
    fn closed_by_default(key: &str) -> bool {
        matches!(key, "db-saved" | "db-system" | "ext-objects")
    }

    pub(super) fn section_open(&self, key: &'static str) -> bool {
        self.collapsed_sections.contains(key) == Self::closed_by_default(key)
    }

    pub(super) fn toggle_section(&mut self, key: &'static str, cx: &mut Context<Self>) {
        if !self.collapsed_sections.remove(key) {
            self.collapsed_sections.insert(key);
        }
        cx.notify();
    }

    /// A level of the tree. Every row is `pl(4)` + a 14px chevron slot + 4px
    /// gap + a 14px icon, so the guide line at x = 11 runs under the parent's
    /// chevron and each level steps right by 17px.
    pub(super) fn nest(&self) -> gpui_kit::Div {
        v_flex()
            .ml(px(11.))
            .pl(px(5.))
            .border_l_1()
            .border_color(self.ca(self.palette.fg_muted, 0.4))
    }

    /// The one tree: connection, then its databases, then the schemas and
    /// objects of the connected database. Saved queries keep a section of
    /// their own below it.
    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.live().is_some();
        let fg_muted = self.c(self.palette.fg_muted);

        let mut body = v_flex().pb_4().child(self.render_connections(cx));
        if !self.saved_queries.is_empty() {
            body = body
                .child(
                    div()
                        .mt_1()
                        .border_t_1()
                        .border_color(self.ca(self.palette.border, 0.6))
                        .child(self.section_header(
                            "sec-saved",
                            "SAVED QUERIES",
                            Some(self.saved_queries.len()),
                            cx,
                        )),
                )
                .when(self.section_open("sec-saved"), |el| {
                    el.child(self.render_saved_queries(cx))
                });
        }

        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h(px(PANEL_HEADER_H))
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
                                            this.expanded_schemas.clear();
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
                self.active_profile.is_some() && !self.profile_names.is_empty(),
                |el| {
                    el.child(
                        div().px_2().pb_1p5().child(
                            Input::new(&self.filter_input)
                                .small()
                                .cleanable(true)
                                .prefix(
                                    Icon::new(LucideIcon::ListFilter)
                                        .size(px(13.))
                                        .text_color(fg_muted),
                                ),
                        ),
                    )
                },
            )
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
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
        let active = self.active_profile.as_deref() == Some(name);
        let expandable = active && !matches!(self.conn, ConnState::Offline);
        let open = self.section_open("active-connection");
        let connected = matches!(self.conn, ConnState::Live(_) | ConnState::Connecting);
        let status = active.then(|| self.connection_dot());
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
            .group(group.clone())
            .h(px(28.))
            .mx_1()
            .rounded(px(8.))
            .pl(px(indent_px))
            .pr_1()
            .gap_1p5()
            .items_center()
            .cursor_pointer()
            .when(active, |el| el.bg(selected_bg))
            .when(!active, |el| el.hover(move |s| s.bg(hover)))
            .when(!active, |el| {
                el.tooltip(|window, cx| Tooltip::new("Connect").build(window, cx))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                // The connected one folds and unfolds; any other connects.
                if active && connected {
                    this.toggle_section("active-connection", cx);
                } else {
                    this.connect_profile(&target, cx);
                }
            }))
            .child(div().w(px(14.)).flex_shrink_0().when(expandable, |el| {
                el.child(
                    Icon::new(if open {
                        LucideIcon::ChevronDown
                    } else {
                        LucideIcon::ChevronRight
                    })
                    .size(px(14.))
                    .text_color(self.c(self.palette.fg_muted)),
                )
            }))
            .child(
                Icon::new(LucideIcon::Server)
                    .size(px(14.))
                    .text_color(if active {
                        self.c(self.palette.accent)
                    } else {
                        self.c(self.palette.fg_muted)
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ui()
                    .child(name.to_string()),
            )
            .when_some(status, |el, color| el.child(self.dot(color, 7.)))
            .when_some(tested, |el, (icon, color, message)| {
                el.child(
                    div()
                        .id(("conn-test-state", idx))
                        .child(Icon::new(icon).size(px(13.)).text_color(color))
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

    fn render_connection_group_header(
        &self,
        idx: usize,
        title: &str,
        count: usize,
    ) -> impl IntoElement {
        h_flex()
            .id(("conn-group", idx))
            .h(px(22.))
            .pl(px(20.))
            .pr_2()
            .gap_1p5()
            .items_center()
            .text_color(self.c(self.palette.fg_muted))
            .child(
                Icon::new(LucideIcon::Folder)
                    .size(px(12.))
                    .text_color(self.c(self.palette.fg_muted)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .child(format!("{title} ({count})")),
            )
    }

    /// A connection and, when it is the active one and unfolded, everything
    /// under it.
    fn push_connection(
        &self,
        list: gpui_kit::Div,
        idx: usize,
        name: &str,
        indent_px: f32,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let list = list.child(self.render_connection_row(idx, name, indent_px, cx));
        if self.active_profile.as_deref() == Some(name) && self.section_open("active-connection") {
            list.child(self.render_connection_children(indent_px, cx))
        } else {
            list
        }
    }

    /// What hangs off the active connection: its databases (the connected
    /// one open into schemas and objects), then the server's own groups.
    fn render_connection_children(
        &self,
        indent_px: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let filter = &self.table_filter;
        // Row margin (4) + its indent + half the chevron slot.
        let mut level = self
            .nest()
            .ml(px(4. + indent_px + 7.))
            .pb_1()
            .child(self.render_connection_notices(cx));
        if matches!(self.conn, ConnState::Live(_) | ConnState::Connecting) {
            level = level
                .child(self.render_databases(filter, cx))
                .child(self.render_server_level_groups(filter, cx));
        }
        level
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
        } else if self.profile_groups.is_empty() {
            for (idx, name) in self.profile_names.iter().enumerate() {
                list = self.push_connection(list, idx, name, 4., cx);
            }
        } else {
            let mut grouped: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
            let mut ungrouped: Vec<&str> = Vec::new();
            for name in &self.profile_names {
                match self.profile_groups.get(name) {
                    Some(group) => grouped
                        .entry(group.as_str())
                        .or_default()
                        .push(name.as_str()),
                    None => ungrouped.push(name.as_str()),
                }
            }
            let mut row_idx = 0usize;
            let mut group_idx = 0usize;
            for (group, members) in grouped {
                list = list.child(self.render_connection_group_header(
                    group_idx,
                    group,
                    members.len(),
                ));
                group_idx += 1;
                for member in members {
                    list = self.push_connection(list, row_idx, member, 16., cx);
                    row_idx += 1;
                }
            }
            if !ungrouped.is_empty() {
                list = list.child(self.render_connection_group_header(
                    group_idx,
                    "Ungrouped",
                    ungrouped.len(),
                ));
                for member in ungrouped {
                    list = self.push_connection(list, row_idx, member, 16., cx);
                    row_idx += 1;
                }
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
        let mut list = v_flex();
        if let ConnState::Failed(why) = &self.conn {
            list = list.child(
                h_flex()
                    .mx_2()
                    .mt_1()
                    .p_2()
                    .gap_2()
                    .items_start()
                    .rounded(px(RADIUS))
                    .bg(self.ca(self.palette.err, 0.08))
                    .border_1()
                    .border_color(self.ca(self.palette.err, 0.4))
                    .child(Icon::new(LucideIcon::CircleX).size(px(14.)).text_color(err))
                    .child(
                        div()
                            .flex_1()
                            .text_small()
                            .text_color(err)
                            .child(why.clone()),
                    ),
            );
        }
        if let Some(prompt) = &self.host_key_prompt {
            list = list.child(
                v_flex()
                    .mx_2()
                    .mt_1()
                    .p_2()
                    .gap_1p5()
                    .rounded(px(RADIUS))
                    .bg(bg0)
                    .border_1()
                    .border_color(warn)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_small()
                            .text_color(warn)
                            .child(Icon::new(LucideIcon::KeyRound).size(px(13.)))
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
                                        this.host_key_prompt = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }
        if let Some(prompt) = &self.passphrase_prompt {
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
                    .rounded(px(RADIUS))
                    .bg(bg0)
                    .border_1()
                    .border_color(warn)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_small()
                            .text_color(warn)
                            .child(Icon::new(LucideIcon::KeyRound).size(px(13.)))
                            .child(title),
                    )
                    .child(div().text_small().child(prompt.key_path.clone()))
                    .child(Input::new(&self.ssh_passphrase_input).small())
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
        let group: SharedString = format!("{kind}-{idx}").into();
        h_flex()
            .id((kind, idx))
            .group(group.clone())
            .h(px(24.))
            .pl(px(indent_px))
            .pr_1()
            .gap_1()
            .items_center()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_saved_query(&open, window, cx);
            }))
            .child(
                Icon::new(LucideIcon::FileCode)
                    .size(px(14.))
                    .text_color(self.c(self.palette.fg_muted)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ui()
                    .child(query.title.clone()),
            )
            .child(
                div()
                    .opacity(0.)
                    .group_hover(group, |s| s.opacity(1.))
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
                    .is_none_or(|p| Some(p) == self.active_profile.as_deref())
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
                .size(px(size))
                .text_color(color)
                .into_any_element();
        }
        div()
            .id(id)
            .child(
                Spinner::new()
                    .icon(LucideIcon::LoaderCircle)
                    .with_size(px(size))
                    .color(color),
            )
            .into_any_element()
    }

    /// A tree row that stands in for something still being read.
    pub(super) fn loading_row(&self, id: &'static str, label: &str) -> impl IntoElement {
        h_flex()
            .pl(px(4.))
            .h(px(24.))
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
        let index = self.schema_index.borrow();

        let mut tree = self.nest().pb_1();
        if self.live().is_none() {
            return tree.child(self.loading_row("db-connecting", "Connecting…"));
        }
        // New objects go in the schema of the selected object, else public.
        let default_schema = self
            .selected_object
            .as_ref()
            .map_or_else(|| "public".to_string(), |o| o.schema.clone());
        let mut templates = h_flex()
            .pl(px(1.))
            .pb_1p5()
            .gap_0p5()
            .items_center()
            .child(self.hint_icon(
                "new-object-hint",
                LucideIcon::Plus,
                format!("Create an object in {default_schema}"),
                fg_muted,
            ))
            .child(div().w(px(2.)));
        let selected_table = self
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
            let object = if kind == DialogKind::CreateIndex {
                selected_table.clone()
            } else {
                String::new()
            };
            let schema = if kind == DialogKind::CreateSchema {
                String::new()
            } else {
                schema
            };
            templates = templates.child(
                self.icon_button_sized(("new-object-dialog", idx), *icon, *tip, false, 22., 13.)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_ddl_dialog(kind, &schema, &object, window, cx);
                    })),
            );
        }
        tree = tree.child(templates);
        if self.catalog_loading && index.objects.is_empty() {
            tree = tree.child(self.loading_row("db-reading-schema", "Reading schema…"));
        }

        let database = self.database_name();
        let saved = self.database_saved_queries(&database);
        if !saved.is_empty() {
            let open = self.section_open("db-saved");
            tree = tree.child(
                h_flex()
                    .id("db-saved-folder")
                    .h(px(24.))
                    .pl(px(4.))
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
                        .size(px(14.))
                        .text_color(fg_muted),
                    )
                    .child(
                        Icon::new(LucideIcon::FileCode)
                            .size(px(14.))
                            .text_color(self.c(self.palette.accent)),
                    )
                    .child(div().flex_1().text_ui().child("Saved queries"))
                    .child(self.muted(saved.len().to_string())),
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
        // pg_catalog and information_schema, once their group has been opened.
        let mut system_schemas: BTreeMap<&str, Vec<&DbObject>> = BTreeMap::new();
        if let Some(Ok(objects)) = &self.server_tree.system_objects {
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
        let system_loaded = matches!(self.server_tree.system_objects, Some(Ok(_)));
        let system_count: usize = system_schemas.values().map(Vec::len).sum();
        if schemas.is_empty() && extension_schemas.is_empty() && !self.catalog_loading {
            tree = tree.child(
                div()
                    .pl(px(22.))
                    .py_1()
                    .child(self.muted(if filter.is_empty() {
                        "This database has no user objects."
                    } else {
                        "Nothing matches the filter."
                    })),
            );
        }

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
                    !filter.is_empty() || self.expanded_schemas.contains(&key_of(schema));
                let name = key_of(schema);
                let alter_name = schema.to_string();
                let schema_group: SharedString = format!("schema-{schema_ix}").into();
                tree = tree.child(
                    h_flex()
                        .id(("schema-row", schema_ix))
                        .group(schema_group.clone())
                        .h(px(24.))
                        .pl(px(4.))
                        .pr_2()
                        .gap_1()
                        .items_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.expanded_schemas.remove(&name) {
                                this.expanded_schemas.insert(name.clone());
                            }
                            cx.notify();
                        }))
                        .child(
                            Icon::new(if expanded {
                                LucideIcon::ChevronDown
                            } else {
                                LucideIcon::ChevronRight
                            })
                            .size(px(14.))
                            .text_color(fg_muted),
                        )
                        .child(
                            Icon::new(if expanded {
                                LucideIcon::FolderOpen
                            } else {
                                LucideIcon::Folder
                            })
                            .size(px(14.))
                            .text_color(self.c(self.palette.warn)),
                        )
                        .child(div().flex_1().text_ui().child(schema.to_string()))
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
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.open_ddl_dialog(
                                                    DialogKind::AlterSchema,
                                                    &alter_name,
                                                    "",
                                                    window,
                                                    cx,
                                                );
                                            }),
                                        ),
                                    ),
                            )
                        })
                        .child(self.muted(objects.len().to_string()))
                        .context_menu(object_menu::schema_menu(weak.clone(), schema.to_string())),
                );
                if !expanded || truncated {
                    continue;
                }
                let mut children = self.nest();
                for (group, group_icon, kinds) in OBJECT_GROUPS {
                    let members: Vec<&DbObject> = objects
                        .iter()
                        .copied()
                        .filter(|o| kinds.contains(&o.kind))
                        .collect();
                    if members.is_empty() || truncated {
                        continue;
                    }
                    let group_open = !filter.is_empty()
                        || self
                            .table_tree
                            .open_groups
                            .contains(&(key_of(schema), group));
                    let toggle = (key_of(schema), *group);
                    children = children.child(
                        h_flex()
                            .id(SharedString::from(format!("group-{schema_ix}-{group}")))
                            .h(px(24.))
                            .pl(px(4.))
                            .pr_2()
                            .gap_1()
                            .items_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.table_tree.open_groups.remove(&toggle) {
                                    this.table_tree.open_groups.insert(toggle.clone());
                                }
                                cx.notify();
                            }))
                            .child(
                                Icon::new(if group_open {
                                    LucideIcon::ChevronDown
                                } else {
                                    LucideIcon::ChevronRight
                                })
                                .size(px(14.))
                                .text_color(fg_muted),
                            )
                            .child(Icon::new(*group_icon).size(px(14.)).text_color(fg_muted))
                            .child(div().flex_1().text_ui().child(*group))
                            .child(self.muted(members.len().to_string())),
                    );
                    if !group_open {
                        continue;
                    }
                    let mut rows = self.nest();
                    for object in members {
                        if drawn == MAX_TREE_ROWS {
                            truncated = true;
                            rows =
                                rows.child(div().pl(px(22.)).py_1().child(
                                    self.muted("More objects: type in the filter to narrow."),
                                ));
                            break;
                        }
                        drawn += 1;
                        let selected = self
                            .selected_object
                            .as_ref()
                            .is_some_and(|s| s.oid == object.oid && s.kind == object.kind);
                        let (icon, color) = self.kind_icon(object.kind);
                        let target = object.clone();
                        let preview = object.clone();
                        let previewable =
                            object.kind.is_relation() && object.kind != ObjectKind::Sequence;
                        let group: SharedString = format!("obj-{}", object.oid).into();
                        let opens = table_tree::expandable(object.kind);
                        let is_open = self.table_tree.open.contains(&object.oid);
                        let toggled = object.clone();
                        let chevron = div()
                            .id(("obj-open", object.oid as usize))
                            .w(px(14.))
                            .flex_shrink_0()
                            .when(opens, |el| {
                                el.child(
                                    Icon::new(if is_open {
                                        LucideIcon::ChevronDown
                                    } else {
                                        LucideIcon::ChevronRight
                                    })
                                    .size(px(14.))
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
                                .group(group.clone())
                                .h(px(24.))
                                .pl(px(4.))
                                .pr_1()
                                .gap_1()
                                .items_center()
                                .cursor_pointer()
                                .when(selected, |el| el.bg(selected_bg))
                                .when(!selected, |el| el.hover(move |s| s.bg(hover)))
                                .on_click(cx.listener(
                                    move |this, event: &ClickEvent, window, cx| {
                                        // Double-click previews rows, as in most SQL workbenches.
                                        if event.click_count() >= 2 && previewable {
                                            this.preview_rows(&target, window, cx);
                                        } else {
                                            this.select_object(target.clone(), window, cx);
                                        }
                                    },
                                ))
                                .child(chevron)
                                .child(Icon::new(icon).size(px(14.)).text_color(color))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ui()
                                        .child(object.name.clone()),
                                )
                                .when_some(object.row_estimate.filter(|n| *n > 0), |el, rows| {
                                    el.child(
                                        div()
                                            .group_hover(group.clone(), |s| s.opacity(0.))
                                            .child(self.muted(compact_count(rows))),
                                    )
                                })
                                .when(previewable, |el| {
                                    el.child(
                                        div()
                                            .absolute()
                                            .right(px(4.))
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
                                .context_menu(object_menu::object_menu(
                                    weak.clone(),
                                    (*object).clone(),
                                )),
                        );
                        if is_open {
                            rows = rows.child(self.render_table_parts(object, cx));
                        }
                    }
                    children = children.child(rows);
                }
                tree = tree.child(children);
            }
            let built = std::mem::replace(&mut tree, v_flex());
            match bucket {
                Bucket::User => parts.push(built),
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
                    let open = self.server_tree.system_open;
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
                        let note = match &self.server_tree.system_objects {
                            None => Some("Loading…".to_string()),
                            Some(Err(why)) => Some(why.clone()),
                            Some(Ok(_)) => None,
                        };
                        group = group.child(match note {
                            Some(note) => self
                                .nest()
                                .child(div().pl(px(22.)).py_1().child(self.muted(note))),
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
