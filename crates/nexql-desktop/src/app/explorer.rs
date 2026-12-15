//! The sidebar: connections, saved queries, the live object tree, and the
//! properties of the selected object.

use std::collections::BTreeMap;
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, Sizable as _, h_flex, input::Input, tooltip::Tooltip, v_flex};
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

/// Rows drawn in the tree before asking the user to filter.
const MAX_TREE_ROWS: usize = 400;

/// Objects the explorer creates through a guided dialog.
const NEW_OBJECT_DIALOGS: &[(&str, DialogKind)] = &[
    ("Table", DialogKind::CreateTable),
    ("View", DialogKind::CreateView),
    ("Index", DialogKind::CreateIndex),
    ("Sequence", DialogKind::CreateSequence),
    ("Function", DialogKind::CreateFunction),
    ("Schema", DialogKind::CreateSchema),
];

#[derive(Default)]
pub(super) struct ObjectDetail {
    pub info: Option<TableInfo>,
    pub definition: Option<String>,
    pub error: Option<String>,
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
            let _ = events.send(UiEvent::ObjectDetail {
                generation,
                oid: object.oid,
                detail: Box::new(detail),
            });
        });
        cx.notify();
    }

    fn preview_rows(&mut self, object: &DbObject, window: &mut Window, cx: &mut Context<Self>) {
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

    fn section_open(&self, key: &'static str) -> bool {
        !self.collapsed_sections.contains(key)
    }

    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.live().is_some();

        let mut body = v_flex().pb_4();
        body = body
            .child(
                self.section_header(
                    "sec-connections",
                    "CONNECTIONS",
                    Some(self.profile_names.len()),
                    cx,
                )
                .child(
                    self.icon_button_sized(
                        "add-connection-btn",
                        LucideIcon::Plus,
                        "Add connection",
                        false,
                        22.,
                        14.,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.open_new_connection_form(window, cx);
                    })),
                ),
            )
            .when(self.section_open("sec-connections"), |el| {
                el.child(self.render_connections(cx))
            });
        if !self.saved_queries.is_empty() {
            body = body
                .child(self.section_header(
                    "sec-saved",
                    "SAVED QUERIES",
                    Some(self.saved_queries.len()),
                    cx,
                ))
                .when(self.section_open("sec-saved"), |el| {
                    el.child(self.render_saved_queries(cx))
                });
        }
        let object_count = self.schema_index.borrow().objects.len();
        body = body
            .child(
                self.section_header("sec-objects", "DATABASE", live.then_some(object_count), cx)
                    .when(live, |el| {
                        el.child(
                            self.icon_button_sized(
                                "refresh-schema-btn",
                                LucideIcon::RefreshCw,
                                "Refresh schema",
                                false,
                                22.,
                                13.,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.load_catalog();
                                cx.notify();
                            })),
                        )
                        .child(
                            self.icon_button_sized(
                                "collapse-schemas-btn",
                                LucideIcon::ChevronsDownUp,
                                "Collapse all schemas",
                                false,
                                22.,
                                13.,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.expanded_schemas.clear();
                                cx.notify();
                            })),
                        )
                    }),
            )
            .when(self.section_open("sec-objects"), |el| {
                el.child(self.render_object_tree(cx))
            });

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
                        self.icon_button(
                            "hide-sidebar-btn",
                            LucideIcon::PanelLeftClose,
                            "Hide sidebar (Ctrl+B)",
                            false,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
                    ),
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
            .gap_2()
            .items_center()
            .cursor_pointer()
            .when(active, |el| el.bg(selected_bg))
            .when(!active, |el| el.hover(move |s| s.bg(hover)))
            .tooltip(|window, cx| Tooltip::new("Connect").build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.connect_profile(&target, cx);
            }))
            .child(
                Icon::new(LucideIcon::Database)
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
            .pl(px(16.))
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

    fn render_connections(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg0 = self.c(self.palette.bg0);
        let err = self.c(self.palette.err);
        let warn = self.c(self.palette.warn);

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
                list = list.child(self.render_connection_row(idx, name, 22., cx));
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
                    list = list.child(self.render_connection_row(row_idx, member, 28., cx));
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
                    list = list.child(self.render_connection_row(row_idx, member, 28., cx));
                    row_idx += 1;
                }
            }
        }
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
        let hover = self.hover_bg();
        let mut list = v_flex().pb_1();
        for (idx, query) in self.saved_queries.iter().enumerate() {
            let open = query.id.clone();
            let delete = query.id.clone();
            let group: SharedString = format!("saved-{idx}").into();
            list = list.child(
                h_flex()
                    .id(("saved-query", idx))
                    .group(group.clone())
                    .h(px(26.))
                    .pl(px(22.))
                    .pr_1()
                    .gap_2()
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
                                    ("saved-query-delete", idx),
                                    LucideIcon::Trash,
                                    "Delete saved query",
                                    false,
                                    20.,
                                    13.,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.delete_saved_query(&delete, cx);
                                    },
                                )),
                            ),
                    ),
            );
        }
        list
    }

    fn render_object_tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let fg_muted = self.c(self.palette.fg_muted);
        let hover = self.hover_bg();
        let selected_bg = self.selected_bg();
        let guide = self.ca(self.palette.fg_muted, 0.25);
        let index = self.schema_index.borrow();

        let mut tree = v_flex();
        if self.live().is_none() {
            return tree.child(
                div()
                    .px_4()
                    .py_2()
                    .child(self.muted("Connect to a database to browse its schemas.")),
            );
        }
        tree = tree.child(
            div().px_2().pt_1().pb_1p5().child(
                Input::new(&self.filter_input)
                    .small()
                    .cleanable(true)
                    .prefix(
                        Icon::new(LucideIcon::ListFilter)
                            .size(px(13.))
                            .text_color(fg_muted),
                    ),
            ),
        );

        let mut templates = h_flex().px_2().pb_1p5().gap_1().items_center().flex_wrap();
        // New objects go in the schema of the selected object, else public.
        let default_schema = self
            .selected_object
            .as_ref()
            .map_or_else(|| "public".to_string(), |o| o.schema.clone());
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
        for (idx, (label, kind)) in NEW_OBJECT_DIALOGS.iter().enumerate() {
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
                self.new_object_chip(("new-object-dialog", idx), label, hover)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_ddl_dialog(kind, &schema, &object, window, cx);
                    })),
            );
        }
        tree = tree.child(templates);
        if self.catalog_loading {
            tree = tree.child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .text_color(fg_muted)
                    .child(Icon::new(LucideIcon::LoaderCircle).size(px(13.)))
                    .child(self.muted("Reading schema…")),
            );
        }

        let filter = &self.table_filter;
        let mut schemas: BTreeMap<&str, Vec<&DbObject>> = BTreeMap::new();
        for object in &index.objects {
            if filter.is_empty()
                || object.name.to_ascii_lowercase().contains(filter)
                || object.schema.to_ascii_lowercase().contains(filter)
            {
                schemas.entry(&object.schema).or_default().push(object);
            }
        }
        if schemas.is_empty() && !self.catalog_loading {
            tree = tree.child(div().px_4().py_1().child(self.muted(if filter.is_empty() {
                "This database has no user objects."
            } else {
                "Nothing matches the filter."
            })));
        }

        let mut drawn = 0;
        for (schema_ix, (schema, objects)) in schemas.into_iter().enumerate() {
            let expanded = !filter.is_empty() || self.expanded_schemas.contains(schema);
            let name = schema.to_string();
            let alter_name = schema.to_string();
            let schema_group: SharedString = format!("schema-{schema_ix}").into();
            tree = tree.child(
                h_flex()
                    .id(("schema-row", schema_ix))
                    .group(schema_group.clone())
                    .h(px(24.))
                    .pl_2()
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
                    .child(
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
                    .child(self.muted(objects.len().to_string())),
            );
            if !expanded {
                continue;
            }
            let mut children = v_flex().ml(px(18.)).border_l_1().border_color(guide);
            for object in objects {
                if drawn == MAX_TREE_ROWS {
                    return tree.child(children).child(
                        div()
                            .px_4()
                            .py_1()
                            .child(self.muted("More objects: type in the filter to narrow.")),
                    );
                }
                drawn += 1;
                let selected = self
                    .selected_object
                    .as_ref()
                    .is_some_and(|s| s.oid == object.oid && s.kind == object.kind);
                let (icon, color) = self.kind_icon(object.kind);
                let target = object.clone();
                let preview = object.clone();
                let previewable = object.kind.is_relation() && object.kind != ObjectKind::Sequence;
                let group: SharedString = format!("obj-{}", object.oid).into();
                children = children.child(
                    h_flex()
                        .id(("obj-row", object.oid as usize))
                        .group(group.clone())
                        .h(px(24.))
                        .pl_2()
                        .pr_1()
                        .gap_1p5()
                        .items_center()
                        .cursor_pointer()
                        .when(selected, |el| el.bg(selected_bg))
                        .when(!selected, |el| el.hover(move |s| s.bg(hover)))
                        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            // Double-click previews rows, as in most SQL workbenches.
                            if event.click_count() >= 2 && previewable {
                                this.preview_rows(&target, window, cx);
                            } else {
                                this.select_object(target.clone(), window, cx);
                            }
                        }))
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
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.preview_rows(&preview, window, cx);
                                            }),
                                        ),
                                    ),
                            )
                        })
                        .relative(),
                );
            }
            tree = tree.child(children);
        }
        tree
    }

    /// A "+ Table" style chip above the object tree.
    fn new_object_chip(
        &self,
        id: impl Into<gpui_kit::ElementId>,
        label: &'static str,
        hover: gpui_kit::Hsla,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        h_flex()
            .id(id)
            .h(px(20.))
            .px_1p5()
            .gap_1()
            .items_center()
            .rounded(px(4.))
            .border_1()
            .border_color(self.c(self.palette.border))
            .cursor_pointer()
            .text_small()
            .text_color(self.c(self.palette.fg1))
            .hover(move |s| s.bg(hover))
            .child(Icon::new(LucideIcon::Plus).size(px(11.)))
            .child(label)
    }

    fn kind_icon(&self, kind: ObjectKind) -> (LucideIcon, gpui_kit::Hsla) {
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

    pub(super) fn render_object_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(object) = &self.selected_object else {
            return v_flex()
                .p_3()
                .child(self.muted("Select a table, view or function in the sidebar."));
        };
        let mut panel = v_flex().p_3().gap_2().child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .text_sm()
                        .child(format!("{}.{}", object.schema, object.name)),
                )
                .child(self.muted(object.kind.label()))
                .when_some(object.row_estimate, |el, rows| {
                    el.child(self.muted(format!("about {rows} rows")))
                }),
        );

        let mut actions = h_flex().gap_1p5();
        if object.kind.is_relation() && object.kind != ObjectKind::Sequence {
            let target = object.clone();
            actions = actions.child(
                self.button("object-preview-btn", "Preview rows", Btn::Primary)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.preview_rows(&target, window, cx);
                    })),
            );
        }
        let definition = self
            .object_detail
            .as_ref()
            .and_then(|d| d.definition.clone());
        if let Some(sql) = definition.clone() {
            let title = format!("{}.sql", object.name);
            actions = actions.child(
                self.button("object-definition-btn", "Open definition", Btn::Normal)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_tab(Some(title.clone()), sql.clone(), window, cx);
                        this.active_rail = RailSection::Sql;
                    })),
            );
        }
        if matches!(
            object.kind,
            ObjectKind::Table | ObjectKind::PartitionedTable
        ) {
            let (export, import) = (object.clone(), object.clone());
            actions = actions
                .child(
                    self.button("object-export-btn", "Export CSV", Btn::Normal)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose_export_file(export.clone(), window, cx);
                        })),
                )
                .child(
                    self.button("object-import-btn", "Import CSV", Btn::Normal)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose_import_file(import.clone(), window, cx);
                        })),
                );
        }
        if matches!(
            object.kind,
            ObjectKind::Table | ObjectKind::PartitionedTable
        ) {
            let (schema, table) = (object.schema.clone(), object.name.clone());
            let (index_schema, index_table) = (schema.clone(), table.clone());
            actions = actions
                .child(
                    self.button("object-alter-btn", "Alter table", Btn::Normal)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_ddl_dialog(
                                DialogKind::AlterTable,
                                &schema,
                                &table,
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    self.button("object-index-btn", "Create index", Btn::Normal)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_ddl_dialog(
                                DialogKind::CreateIndex,
                                &index_schema,
                                &index_table,
                                window,
                                cx,
                            );
                        })),
                );
        }
        if object.kind == ObjectKind::Sequence {
            let (schema, sequence) = (object.schema.clone(), object.name.clone());
            actions = actions.child(
                self.button("object-alter-seq-btn", "Alter sequence", Btn::Normal)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_ddl_dialog(
                            DialogKind::AlterSequence,
                            &schema,
                            &sequence,
                            window,
                            cx,
                        );
                    })),
            );
        }
        panel = panel.child(actions);

        let Some(detail) = &self.object_detail else {
            return panel.child(self.muted("Loading..."));
        };
        if let Some(error) = &detail.error {
            panel = panel.child(
                div()
                    .text_ui()
                    .text_color(self.c(self.palette.err))
                    .child(error.clone()),
            );
        }
        if let Some(info) = &detail.info {
            panel = panel.child(self.muted(format!("COLUMNS ({})", info.columns.len())));
            for column in &info.columns {
                let mut notes = Vec::new();
                if info.primary_key.contains(&column.attnum) {
                    notes.push("primary key".to_string());
                }
                if column.not_null {
                    notes.push("not null".into());
                }
                if let Some(default) = &column.default {
                    notes.push(format!("default {default}"));
                }
                panel = panel.child(
                    h_flex()
                        .gap_3()
                        .child(div().w(px(200.)).text_ui().child(column.name.clone()))
                        .child(div().w(px(180.)).text_ui().child(column.type_name.clone()))
                        .child(self.muted(notes.join(", "))),
                );
            }
            for (title, entries) in [
                ("INDEXES", &info.indexes),
                ("CONSTRAINTS", &info.constraints),
            ] {
                if entries.is_empty() {
                    continue;
                }
                panel = panel.child(self.muted(title));
                for (name, definition) in entries {
                    panel = panel.child(div().text_ui().child(format!("{name}: {definition}")));
                }
            }
        }
        if let Some(definition) = definition {
            panel = panel.child(self.muted("DEFINITION"));
            for line in definition.lines() {
                panel = panel.child(div().text_ui().child(line.to_string()));
            }
        }
        panel
    }
}
