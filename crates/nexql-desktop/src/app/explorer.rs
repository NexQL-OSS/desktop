//! The sidebar: connections, saved queries, the live object tree, and the
//! properties of the selected object.

use std::collections::BTreeMap;
use std::sync::Arc;

use gpui_kit::component::{Sizable as _, h_flex, input::Input, v_flex};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use nexql_desktop_engine::{DbObject, ObjectKind, TableInfo, catalog};

use super::connect::ConnState;
use super::ui::Btn;
use super::{NexqlDesktopApp, RailSection, ResultTab, UiEvent};

/// Rows drawn in the tree before asking the user to filter.
const MAX_TREE_ROWS: usize = 400;

const TEMPLATES: &[(&str, &str)] = &[
    (
        "Table",
        "CREATE TABLE public.new_table (\n    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,\n    name        text NOT NULL,\n    created_at  timestamptz NOT NULL DEFAULT now()\n);\n",
    ),
    (
        "View",
        "CREATE VIEW public.new_view AS\nSELECT *\nFROM public.some_table\nWHERE true;\n",
    ),
    (
        "Index",
        "CREATE INDEX CONCURRENTLY new_index\n    ON public.some_table (some_column);\n",
    ),
    (
        "Function",
        "CREATE OR REPLACE FUNCTION public.new_function(arg integer)\nRETURNS integer\nLANGUAGE sql\nSTABLE\nAS $$\n    SELECT arg + 1;\n$$;\n",
    ),
];

#[derive(Default)]
pub(super) struct ObjectDetail {
    pub info: Option<TableInfo>,
    pub definition: Option<String>,
    pub error: Option<String>,
}

fn kind_tag(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Table => "T",
        ObjectKind::PartitionedTable => "P",
        ObjectKind::ForeignTable => "FT",
        ObjectKind::View => "V",
        ObjectKind::MaterializedView => "MV",
        ObjectKind::Sequence => "S",
        ObjectKind::Function => "fn",
        ObjectKind::Procedure => "pr",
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
        self.active_result_tab = ResultTab::Object;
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

    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg1 = self.c(self.palette.bg1);
        let border = self.c(self.palette.border);

        let body = v_flex()
            .gap_2()
            .p_2()
            .child(self.render_connections(cx))
            .when(!self.saved_queries.is_empty(), |el| {
                el.child(self.render_saved_queries(cx))
            })
            .child(self.render_object_tree(cx));

        v_flex()
            .size_full()
            .bg(bg1)
            .border_r_1()
            .border_color(border)
            .child(
                h_flex()
                    .h(px(30.))
                    .flex_shrink_0()
                    .px_2p5()
                    .border_b_1()
                    .border_color(border)
                    .justify_between()
                    .items_center()
                    .child(self.muted("CONNECTIONS"))
                    .child(
                        self.button("add-connection-btn", "+ Add", Btn::Normal)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.active_rail = RailSection::Settings;
                                cx.notify();
                            })),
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

    fn render_connections(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg0 = self.c(self.palette.bg0);
        let bg1 = self.c(self.palette.bg1);
        let border = self.c(self.palette.border);
        let border_strong = self.c(self.palette.border_strong);
        let accent = self.c(self.palette.accent);
        let ok = self.c(self.palette.ok);
        let err = self.c(self.palette.err);
        let warn = self.c(self.palette.warn);

        let mut list = v_flex().gap_1();
        if self.profile_names.is_empty() {
            list = list.child(self.muted("Press + Add to create or import a connection."));
        }
        for (idx, name) in self.profile_names.iter().enumerate() {
            let active = self.active_profile.as_deref() == Some(name.as_str());
            let target = name.clone();
            list = list.child(
                h_flex()
                    .id(("conn-prof", idx))
                    .px_2()
                    .py_1()
                    .cursor_pointer()
                    .bg(if active { bg0 } else { bg1 })
                    .border_1()
                    .border_color(if active { border_strong } else { border })
                    .justify_between()
                    .items_center()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.connect_profile(&target, cx);
                    }))
                    .child(
                        div()
                            .text_xs()
                            .when(active, |el| el.text_color(accent))
                            .child(name.clone()),
                    )
                    .when(active && self.live().is_some(), |el| {
                        el.child(div().text_xs().text_color(ok).child("LIVE"))
                    }),
            );
        }
        if let ConnState::Failed(why) = &self.conn {
            list = list.child(div().text_xs().text_color(err).child(why.clone()));
        }
        if let Some(prompt) = &self.host_key_prompt {
            list = list.child(
                v_flex()
                    .p_2()
                    .gap_1()
                    .bg(bg0)
                    .border_1()
                    .border_color(warn)
                    .child(div().text_xs().text_color(warn).child(format!(
                        "First connection to SSH host {}:{}",
                        prompt.host, prompt.port
                    )))
                    .child(div().text_xs().child(prompt.fingerprint.clone()))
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
        list
    }

    fn render_saved_queries(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = v_flex().gap_0p5().child(self.muted("SAVED QUERIES"));
        for (idx, query) in self.saved_queries.iter().enumerate() {
            let open = query.id.clone();
            let delete = query.id.clone();
            list = list.child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .id(("saved-query", idx))
                            .flex_1()
                            .px_2()
                            .py_0p5()
                            .cursor_pointer()
                            .text_xs()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_saved_query(&open, window, cx);
                            }))
                            .child(query.title.clone()),
                    )
                    .child(
                        self.button(("saved-query-delete", idx), "×", Btn::Normal)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.delete_saved_query(&delete, cx);
                            })),
                    ),
            );
        }
        list
    }

    fn render_object_tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg2 = self.c(self.palette.bg2);
        let accent = self.c(self.palette.accent);
        let fg_muted = self.c(self.palette.fg_muted);
        let index = self.schema_index.borrow();

        let mut tree = v_flex().gap_0p5();
        if self.live().is_none() {
            return tree;
        }
        tree = tree
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(self.muted(format!("OBJECTS ({})", index.objects.len())))
                    .child(
                        self.button("refresh-schema-btn", "Refresh", Btn::Normal)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.load_catalog();
                                cx.notify();
                            })),
                    ),
            )
            .child(Input::new(&self.filter_input).xsmall().cleanable(true));

        let mut templates = h_flex().gap_1().items_center().child(self.muted("New:"));
        for (idx, (label, sql)) in TEMPLATES.iter().enumerate() {
            templates = templates.child(
                self.button(("new-object", idx), *label, Btn::Normal)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_tab(
                            Some(format!("new_{}.sql", label.to_ascii_lowercase())),
                            (*sql).to_string(),
                            window,
                            cx,
                        );
                        this.active_rail = RailSection::Sql;
                    })),
            );
        }
        tree = tree.child(templates);
        if self.catalog_loading {
            tree = tree.child(self.muted("Reading schema..."));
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

        let mut drawn = 0;
        for (schema_ix, (schema, objects)) in schemas.into_iter().enumerate() {
            let expanded = !filter.is_empty() || self.expanded_schemas.contains(schema);
            let name = schema.to_string();
            tree = tree.child(
                h_flex()
                    .id(("schema-row", schema_ix))
                    .py_0p5()
                    .gap_1()
                    .cursor_pointer()
                    .text_xs()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded_schemas.remove(&name) {
                            this.expanded_schemas.insert(name.clone());
                        }
                        cx.notify();
                    }))
                    .child(if expanded { "▾" } else { "▸" })
                    .child(format!("{schema} ({})", objects.len())),
            );
            if !expanded {
                continue;
            }
            for object in objects {
                if drawn == MAX_TREE_ROWS {
                    return tree.child(self.muted("More objects: type in the filter to narrow."));
                }
                drawn += 1;
                let selected = self
                    .selected_object
                    .as_ref()
                    .is_some_and(|s| s.oid == object.oid && s.kind == object.kind);
                let target = object.clone();
                tree = tree.child(
                    h_flex()
                        .id(("obj-row", object.oid as usize))
                        .pl_4()
                        .pr_1()
                        .py_0p5()
                        .gap_1p5()
                        .cursor_pointer()
                        .when(selected, |el| el.bg(bg2).text_color(accent))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_object(target.clone(), window, cx);
                        }))
                        .child(
                            div()
                                .w(px(18.))
                                .text_xs()
                                .text_color(fg_muted)
                                .child(kind_tag(object.kind)),
                        )
                        .child(div().text_xs().child(object.name.clone())),
                );
            }
        }
        tree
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
        panel = panel.child(actions);

        let Some(detail) = &self.object_detail else {
            return panel.child(self.muted("Loading..."));
        };
        if let Some(error) = &detail.error {
            panel = panel.child(
                div()
                    .text_xs()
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
                        .child(div().w(px(200.)).text_xs().child(column.name.clone()))
                        .child(div().w(px(180.)).text_xs().child(column.type_name.clone()))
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
                    panel = panel.child(div().text_xs().child(format!("{name}: {definition}")));
                }
            }
        }
        if let Some(definition) = definition {
            panel = panel.child(self.muted("DEFINITION"));
            for line in definition.lines() {
                panel = panel.child(div().text_xs().child(line.to_string()));
            }
        }
        panel
    }
}
