//! Forms and helpers for the additional guided DDL dialogs: domain (create &
//! alter), rule, event trigger, extension (create, update, drop), foreign
//! server, user mapping, and foreign table — plus ERD foreign-key prefill.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    Sizable as _, h_flex,
    input::{Editor, EditorState, Input, InputState},
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
    relative,
};
use nexql_desktop_engine::catalog::{ServerObjectKind, TypeInfo};

use super::NexqlDesktopApp;
use super::ddl_dialog::{DdlDialog, DialogKind, parse_list, text_input, value};
use super::server_tree::ServerGroup;
use super::ui::{Btn, RADIUS, TextScale as _};
use crate::ddl_more::{
    self, AlterDomain, CreateDomain, CreateEventTrigger, CreateExtension, CreateForeignTable,
    CreateRule, CreateServer, CreateUserMapping, DomainCheck, DomainState, DropExtension,
    EventTriggerEvent, FdwOption, ForeignColumn, RuleEvent, UpdateExtension,
};
use crate::kit::zpx;

pub(super) struct CheckRow {
    pub name: Entity<InputState>,
    pub condition: Entity<InputState>,
}

pub(super) struct OptionRow {
    pub key: Entity<InputState>,
    pub value: Entity<InputState>,
}

pub(super) struct ForeignColumnRow {
    pub name: Entity<InputState>,
    pub data_type: Entity<InputState>,
    pub remote_name: Entity<InputState>,
    pub default: Entity<InputState>,
    pub nullable: bool,
}

/// Fields for the domain, rule, event trigger, extension and foreign-data dialogs.
pub(super) struct MoreFields {
    // Domain (create & alter)
    pub data_type: Entity<InputState>,
    pub collation: Entity<InputState>,
    pub default: Entity<InputState>,
    pub not_null: bool,
    pub checks: Vec<CheckRow>,
    pub domain_before: DomainState,
    pub drop_checks: Vec<String>,
    pub not_valid: bool,
    // Rule
    pub rule_event: RuleEvent,
    pub rule_instead: bool,
    pub rule_condition: Entity<InputState>,
    pub rule_action: Entity<EditorState>,
    // Event trigger
    pub event_trigger_event: EventTriggerEvent,
    pub event_trigger_tags: Entity<InputState>,
    pub event_trigger_function: Entity<InputState>,
    // Extension (create / update / drop)
    pub version: Entity<InputState>,
    pub cascade: bool,
    /// Extension name -> available versions from `pg_available_extension_versions`.
    pub ext_versions: BTreeMap<String, Vec<String>>,
    pub ext_versions_loading: bool,
    pub ext_versions_error: Option<String>,
    // Foreign server / user mapping / foreign table
    pub wrapper: Entity<InputState>,
    pub server_type: Entity<InputState>,
    pub server: Entity<InputState>,
    pub remote_user: Entity<InputState>,
    pub mapping_password_note: bool,
    pub options: Vec<OptionRow>,
    pub foreign_columns: Vec<ForeignColumnRow>,
    // Shared comment
    pub comment: Entity<InputState>,
}

impl MoreFields {
    pub(super) fn new(kind: DialogKind, object: &str, window: &mut Window, cx: &mut App) -> Self {
        let rule_action = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .default_value("")
        });
        let server_initial = match kind {
            DialogKind::CreateUserMapping | DialogKind::CreateForeignTable => object,
            _ => "",
        };
        let mut fields = Self {
            data_type: text_input("base type, e.g. text or numeric(12, 2)", "text", window, cx),
            collation: text_input(
                "collation (optional), e.g. pg_catalog.\"C\"",
                "",
                window,
                cx,
            ),
            default: text_input("default expression (optional)", "", window, cx),
            not_null: false,
            checks: Vec::new(),
            domain_before: DomainState::default(),
            drop_checks: Vec::new(),
            not_valid: false,
            rule_event: RuleEvent::Insert,
            rule_instead: false,
            rule_condition: text_input(
                "WHERE condition (optional), e.g. OLD.status = 'paid'",
                "",
                window,
                cx,
            ),
            rule_action,
            event_trigger_event: EventTriggerEvent::CommandEnd,
            event_trigger_tags: text_input(
                "command tags (optional), e.g. CREATE TABLE, DROP TABLE",
                "",
                window,
                cx,
            ),
            event_trigger_function: text_input(
                "function returning event_trigger, e.g. audit.log_ddl",
                "",
                window,
                cx,
            ),
            version: text_input("version (blank: default)", "", window, cx),
            cascade: false,
            ext_versions: BTreeMap::new(),
            ext_versions_loading: false,
            ext_versions_error: None,
            wrapper: text_input("foreign data wrapper, e.g. postgres_fdw", "", window, cx),
            server_type: text_input("server type (optional)", "", window, cx),
            server: text_input("foreign server", server_initial, window, cx),
            remote_user: text_input("remote user (optional)", "", window, cx),
            mapping_password_note: true,
            options: Vec::new(),
            foreign_columns: Vec::new(),
            comment: text_input("comment (optional)", "", window, cx),
        };
        if matches!(kind, DialogKind::CreateDomain) {
            fields.add_check(window, cx);
        }
        if matches!(kind, DialogKind::CreateServer) {
            fields.add_option("host", "", window, cx);
            fields.add_option("port", "5432", window, cx);
            fields.add_option("dbname", "", window, cx);
        }
        if matches!(kind, DialogKind::CreateForeignTable) {
            fields.add_foreign_column("id", "bigint", false, window, cx);
            fields.add_foreign_column("", "text", true, window, cx);
            fields.add_option("table_name", "", window, cx);
        }
        fields
    }

    pub(super) fn add_check(&mut self, window: &mut Window, cx: &mut App) {
        self.checks.push(CheckRow {
            name: text_input("constraint name (optional)", "", window, cx),
            condition: text_input("condition on VALUE, e.g. VALUE <> ''", "", window, cx),
        });
    }

    pub(super) fn add_option(&mut self, key: &str, val: &str, window: &mut Window, cx: &mut App) {
        self.options.push(OptionRow {
            key: text_input("option", key, window, cx),
            value: text_input("value", val, window, cx),
        });
    }

    pub(super) fn add_foreign_column(
        &mut self,
        name: &str,
        data_type: &str,
        nullable: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.foreign_columns.push(ForeignColumnRow {
            name: text_input("column", name, window, cx),
            data_type: text_input("type", data_type, window, cx),
            remote_name: text_input("remote column (optional)", "", window, cx),
            default: text_input("default (optional)", "", window, cx),
            nullable,
        });
    }
}

impl DdlDialog {
    pub(super) fn sql_more(
        &self,
        schema: String,
        name: String,
        cx: &App,
    ) -> Result<String, String> {
        let m = &self.more;
        let read_checks = || -> Vec<DomainCheck> {
            m.checks
                .iter()
                .map(|c| DomainCheck {
                    name: value(&c.name, cx),
                    condition: value(&c.condition, cx),
                })
                .collect()
        };
        let read_options = || -> Vec<FdwOption> {
            m.options
                .iter()
                .map(|o| FdwOption {
                    key: value(&o.key, cx),
                    value: value(&o.value, cx),
                })
                .collect()
        };

        match self.kind {
            DialogKind::CreateDomain => ddl_more::create_domain(&CreateDomain {
                schema,
                name,
                data_type: value(&m.data_type, cx),
                collation: value(&m.collation, cx),
                default: value(&m.default, cx),
                not_null: m.not_null,
                checks: read_checks(),
                comment: value(&m.comment, cx),
            }),
            DialogKind::AlterDomain => ddl_more::alter_domain(&AlterDomain {
                schema,
                name,
                before: m.domain_before.clone(),
                default: value(&m.default, cx),
                not_null: m.not_null,
                drop_checks: m.drop_checks.clone(),
                add_checks: read_checks(),
                not_valid: m.not_valid,
                rename_to: value(&self.target, cx),
            }),
            DialogKind::CreateRule => ddl_more::create_rule(&CreateRule {
                schema,
                table: value(&self.target, cx),
                name,
                or_replace: self.or_replace,
                event: m.rule_event,
                condition: value(&m.rule_condition, cx),
                instead: m.rule_instead,
                action: m.rule_action.read(cx).value().to_string(),
            }),
            DialogKind::CreateEventTrigger => ddl_more::create_event_trigger(&CreateEventTrigger {
                name,
                event: m.event_trigger_event,
                tags: parse_list(&value(&m.event_trigger_tags, cx)),
                function: value(&m.event_trigger_function, cx),
                comment: value(&m.comment, cx),
            }),
            DialogKind::CreateExtension => ddl_more::create_extension(&CreateExtension {
                name,
                schema,
                version: value(&m.version, cx),
                if_not_exists: self.if_not_exists,
                cascade: m.cascade,
            }),
            DialogKind::UpdateExtension => ddl_more::update_extension(&UpdateExtension {
                name,
                version: value(&m.version, cx),
                schema,
            }),
            DialogKind::DropExtension => ddl_more::drop_extension(&DropExtension {
                name,
                cascade: m.cascade,
            }),
            DialogKind::CreateServer => ddl_more::create_server(&CreateServer {
                name,
                wrapper: value(&m.wrapper, cx),
                server_type: value(&m.server_type, cx),
                version: value(&m.version, cx),
                if_not_exists: self.if_not_exists,
                options: read_options(),
                comment: value(&m.comment, cx),
            }),
            DialogKind::CreateUserMapping => ddl_more::create_user_mapping(&CreateUserMapping {
                user: name,
                server: value(&m.server, cx),
                if_not_exists: self.if_not_exists,
                remote_user: value(&m.remote_user, cx),
                password: m.mapping_password_note,
                options: read_options(),
            }),
            DialogKind::CreateForeignTable => ddl_more::create_foreign_table(&CreateForeignTable {
                schema,
                name,
                server: value(&m.server, cx),
                if_not_exists: self.if_not_exists,
                columns: m
                    .foreign_columns
                    .iter()
                    .map(|c| ForeignColumn {
                        name: value(&c.name, cx),
                        data_type: value(&c.data_type, cx),
                        remote_name: value(&c.remote_name, cx),
                        default: value(&c.default, cx),
                        nullable: c.nullable,
                    })
                    .collect(),
                options: read_options(),
                comment: value(&m.comment, cx),
            }),
            _ => Err("Unsupported dialog kind.".into()),
        }
    }
}

impl NexqlDesktopApp {
    /// Opens the alter-domain dialog prefilled from `info.definition`.
    pub(super) fn open_alter_domain_dialog(
        &mut self,
        info: &TypeInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut dialog = DdlDialog::new(
            DialogKind::AlterDomain,
            &info.schema,
            &info.name,
            window,
            cx,
        );
        let before = ddl_more::domain_state(&info.definition).unwrap_or_default();
        dialog.more.default.update(cx, |input, cx| {
            input.set_value(before.default.clone(), window, cx)
        });
        dialog.more.not_null = before.not_null;
        dialog.more.domain_before = before;
        self.ddl_dialog = Some(dialog);
        cx.notify();
    }

    /// Opens the existing Alter Table dialog prefilled with an Add Foreign Key
    /// action from `(from_schema.from_table.from_column)` to `(to_schema.to_table.to_column)`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_add_fk_dialog(
        &mut self,
        from_schema: &str,
        from_table: &str,
        from_column: &str,
        to_schema: &str,
        to_table: &str,
        to_column: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut dialog =
            DdlDialog::new(DialogKind::AlterTable, from_schema, from_table, window, cx);
        dialog.add_fk_change(from_column, to_schema, to_table, to_column, window, cx);
        self.ddl_dialog = Some(dialog);
        cx.notify();
    }

    /// Loads available extension versions from `pg_available_extension_versions`
    /// into the open CreateExtension / UpdateExtension dialog.
    pub(super) fn load_extension_versions(&mut self, cx: &mut Context<Self>) {
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        if let Some(d) = self.ddl_dialog.as_mut() {
            d.more.ext_versions_loading = true;
            d.more.ext_versions_error = None;
        }
        let asked_on = self.ws.id;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.env.runtime.spawn(async move {
            let sql = "SELECT name::text, version::text \
                       FROM pg_catalog.pg_available_extension_versions \
                       ORDER BY name, version";
            let res = meta.query_rows(sql).await.map_err(|e| e.to_string());
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else {
                return;
            };
            let _ = this.update(cx, |app, cx| {
                if app.ws.id != asked_on {
                    return;
                }
                let Some(d) = app.ddl_dialog.as_mut() else {
                    return;
                };
                d.more.ext_versions_loading = false;
                match res {
                    Ok(rows) => {
                        let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
                        for row in rows {
                            if let (Some(Some(name)), Some(Some(ver))) = (row.first(), row.get(1)) {
                                map.entry(name.clone()).or_default().push(ver.clone());
                            }
                        }
                        d.more.ext_versions = map;
                    }
                    Err(err) => {
                        d.more.ext_versions_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Triggers background metadata loads needed by the additional dialogs.
    pub(super) fn ensure_more_dialog_metadata(&mut self, kind: DialogKind, cx: &mut Context<Self>) {
        match kind {
            DialogKind::CreateExtension | DialogKind::UpdateExtension => {
                self.load_extension_versions(cx);
                if !matches!(self.ws.server_tree.extensions, Some(Ok(_))) {
                    self.load_server_group(ServerGroup::Extensions);
                }
            }
            DialogKind::CreateServer => {
                if !matches!(
                    self.ws
                        .server_tree
                        .objects
                        .get(&ServerObjectKind::ForeignDataWrapper),
                    Some(Ok(_))
                ) {
                    self.load_server_group(ServerGroup::ForeignData);
                }
            }
            DialogKind::CreateUserMapping => {
                self.ensure_roles_loaded();
                if !matches!(
                    self.ws
                        .server_tree
                        .objects
                        .get(&ServerObjectKind::ForeignServer),
                    Some(Ok(_))
                ) {
                    self.load_server_group(ServerGroup::ForeignData);
                }
            }
            DialogKind::CreateForeignTable
                if !matches!(
                    self.ws
                        .server_tree
                        .objects
                        .get(&ServerObjectKind::ForeignServer),
                    Some(Ok(_))
                ) =>
            {
                self.load_server_group(ServerGroup::ForeignData);
            }
            _ => {}
        }
    }

    fn render_option_rows(
        &self,
        dialog: &DdlDialog,
        id_prefix: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut list = v_flex().gap_1().child(self.label("OPTIONS"));
        for (idx, row) in dialog.more.options.iter().enumerate() {
            list = list.child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div().w(zpx(180.)).child(
                            Input::new(&row.key)
                                .aria_label(format!("Option {}", idx + 1))
                                .small(),
                        ),
                    )
                    .child(
                        div().flex_1().child(
                            Input::new(&row.value)
                                .aria_label(format!("Value of option {}", idx + 1))
                                .small(),
                        ),
                    )
                    .child(self.remove_button((id_prefix, idx)).on_click(cx.listener(
                        move |this, _, _, cx| {
                            if let Some(d) = this.dialog_mut()
                                && idx < d.more.options.len()
                            {
                                d.more.options.remove(idx);
                            }
                            cx.notify();
                        },
                    ))),
            );
        }
        list.child(
            h_flex().child(
                self.icon_label_button(
                    (id_prefix, 9999usize),
                    LucideIcon::Plus,
                    "Add option",
                    Btn::Normal,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(d) = this.dialog_mut() {
                        d.more.add_option("", "", window, cx);
                    }
                    cx.notify();
                })),
            ),
        )
    }

    fn render_check_rows(&self, dialog: &DdlDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = v_flex().gap_1().child(self.label("CHECK CONSTRAINTS"));
        for (idx, row) in dialog.more.checks.iter().enumerate() {
            list = list.child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div().w(zpx(180.)).child(
                            Input::new(&row.name)
                                .aria_label(format!("Name of check {}", idx + 1))
                                .small(),
                        ),
                    )
                    .child(
                        div().flex_1().child(
                            Input::new(&row.condition)
                                .aria_label(format!("Condition of check {}", idx + 1))
                                .small(),
                        ),
                    )
                    .child(
                        self.remove_button(("ddl-check-remove", idx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(d) = this.dialog_mut()
                                    && idx < d.more.checks.len()
                                {
                                    d.more.checks.remove(idx);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        list.child(
            h_flex().child(
                self.icon_label_button("ddl-add-check", LucideIcon::Plus, "Add check", Btn::Normal)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.more.add_check(window, cx);
                        }
                        cx.notify();
                    })),
            ),
        )
    }

    fn schema_choice_chips(
        &self,
        id_prefix: &'static str,
        target: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let schemas: BTreeSet<String> = {
            let index = self.ws.schema_index.borrow();
            index.objects.iter().map(|o| o.schema.clone()).collect()
        };
        let mut row = h_flex().flex_wrap().gap_1();
        if schemas.is_empty() {
            return row;
        }
        let current = value(target, cx);
        for (idx, s) in schemas.into_iter().take(12).enumerate() {
            let active = current == s;
            let input = target.clone();
            let s_val = s.clone();
            row = row.child(
                self.toggle_chip((id_prefix, idx), s, active)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        let next = s_val.clone();
                        input.update(cx, |i, cx| i.set_value(next, window, cx));
                        cx.notify();
                    })),
            );
        }
        row
    }

    fn server_object_chips(
        &self,
        id_prefix: &'static str,
        kind: ServerObjectKind,
        target: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let names: Vec<String> = match self.ws.server_tree.objects.get(&kind) {
            Some(Ok(list)) => list.iter().take(12).map(|o| o.name.clone()).collect(),
            _ => Vec::new(),
        };
        let mut row = h_flex().flex_wrap().gap_1();
        if names.is_empty() {
            return row;
        }
        let current = value(target, cx);
        for (idx, item) in names.into_iter().enumerate() {
            let active = current == item;
            let input = target.clone();
            let val = item.clone();
            row = row.child(self.toggle_chip((id_prefix, idx), item, active).on_click(
                cx.listener(move |_, _, window, cx| {
                    let next = val.clone();
                    input.update(cx, |i, cx| i.set_value(next, window, cx));
                    cx.notify();
                }),
            ));
        }
        row
    }

    pub(super) fn render_create_domain_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let m = &dialog.more;
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("SCHEMA", &dialog.schema))
                    .child(self.field("DOMAIN", &dialog.name)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("BASE TYPE", &m.data_type))
                    .child(self.field("COLLATION (optional)", &m.collation)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(self.field("DEFAULT (optional)", &m.default))
                    .child(
                        self.toggle_chip("ddl-domain-not-null", "NOT NULL", m.not_null)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(d) = this.dialog_mut() {
                                    d.more.not_null = !d.more.not_null;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(self.render_check_rows(dialog, cx))
            .child(self.field("COMMENT (optional)", &m.comment))
    }

    pub(super) fn render_alter_domain_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let m = &dialog.more;
        let mut existing = v_flex().gap_1();
        if !m.domain_before.checks.is_empty() {
            existing = existing.child(self.label("EXISTING CHECKS (click to drop)"));
            let mut chips = h_flex().flex_wrap().gap_1();
            for (idx, (cname, clause)) in m.domain_before.checks.iter().enumerate() {
                let dropping = m.drop_checks.iter().any(|c| c == cname);
                let label = if dropping {
                    format!("Drop {cname}")
                } else {
                    format!("{cname}: {clause}")
                };
                let cname_val = cname.clone();
                chips = chips.child(
                    self.toggle_chip(("ddl-drop-check", idx), label, dropping)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.dialog_mut() {
                                if let Some(pos) =
                                    d.more.drop_checks.iter().position(|c| c == &cname_val)
                                {
                                    d.more.drop_checks.remove(pos);
                                } else {
                                    d.more.drop_checks.push(cname_val.clone());
                                }
                            }
                            cx.notify();
                        })),
                );
            }
            existing = existing.child(chips);
        }

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("SCHEMA", &dialog.schema))
                    .child(self.field("DOMAIN", &dialog.name))
                    .child(self.field("RENAME TO (optional)", &dialog.target)),
            )
            .when(!m.domain_before.data_type.is_empty(), |el| {
                el.child(self.muted(format!("Base type: {}", m.domain_before.data_type)))
            })
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(self.field("DEFAULT (blank drops default)", &m.default))
                    .child(
                        self.toggle_chip("ddl-alter-domain-nn", "NOT NULL", m.not_null)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(d) = this.dialog_mut() {
                                    d.more.not_null = !d.more.not_null;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .when(!m.domain_before.checks.is_empty(), |el| el.child(existing))
            .child(self.render_check_rows(dialog, cx))
            .child(
                h_flex().child(
                    self.toggle_chip(
                        "ddl-domain-not-valid",
                        "NOT VALID (skip existing rows)",
                        m.not_valid,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.more.not_valid = !d.more.not_valid;
                        }
                        cx.notify();
                    })),
                ),
            )
    }

    pub(super) fn render_rule_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let m = &dialog.more;
        let border = self.c(self.palette.border);
        let mut events = h_flex().gap_1().items_center();
        for (idx, ev) in RuleEvent::ALL.into_iter().enumerate() {
            events = events.child(
                self.toggle_chip(("ddl-rule-ev", idx), ev.sql(), m.rule_event == ev)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.more.rule_event = ev;
                        }
                        cx.notify();
                    })),
            );
        }

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("SCHEMA", &dialog.schema))
                    .child(self.field("TABLE", &dialog.target))
                    .child(self.field("RULE NAME", &dialog.name)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(self.label("ON"))
                    .child(events)
                    .child(
                        self.toggle_chip("ddl-rule-instead", "DO INSTEAD", m.rule_instead)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(d) = this.dialog_mut() {
                                    d.more.rule_instead = !d.more.rule_instead;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        self.toggle_chip("ddl-rule-replace", "OR REPLACE", dialog.or_replace)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(d) = this.dialog_mut() {
                                    d.or_replace = !d.or_replace;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(self.field("WHERE CONDITION (optional)", &m.rule_condition))
            .child(self.label("ACTION (SELECT/INSERT/UPDATE/DELETE/NOTIFY; blank = NOTHING)"))
            .child(
                div()
                    .h(zpx(100.))
                    .rounded(zpx(RADIUS))
                    .border_1()
                    .border_color(border)
                    .overflow_hidden()
                    .child(
                        Editor::new(&m.rule_action)
                            .aria_label("Action")
                            .h(relative(1.0))
                            .bordered(false),
                    ),
            )
    }

    pub(super) fn render_event_trigger_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let m = &dialog.more;
        let mut events = h_flex().flex_wrap().gap_1();
        for (idx, ev) in EventTriggerEvent::ALL.into_iter().enumerate() {
            events = events.child(
                self.toggle_chip(("ddl-et-ev", idx), ev.sql(), m.event_trigger_event == ev)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.more.event_trigger_event = ev;
                        }
                        cx.notify();
                    })),
            );
        }

        v_flex()
            .gap_2()
            .child(self.field("EVENT TRIGGER NAME", &dialog.name))
            .child(v_flex().gap_1().child(self.label("EVENT")).child(events))
            .when(m.event_trigger_event != EventTriggerEvent::Login, |el| {
                el.child(self.field("WHEN TAG IN (optional)", &m.event_trigger_tags))
            })
            .child(self.field("EXECUTE FUNCTION", &m.event_trigger_function))
            .child(self.field("COMMENT (optional)", &m.comment))
    }

    pub(super) fn render_create_extension_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let m = &dialog.more;
        let current_name = value(&dialog.name, cx);
        let current_ver = value(&m.version, cx);

        let mut ext_chips = h_flex().flex_wrap().gap_1();
        let available_names: Vec<String> = if !m.ext_versions.is_empty() {
            m.ext_versions.keys().take(16).cloned().collect()
        } else if let Some(Ok(list)) = &self.ws.server_tree.extensions {
            list.iter()
                .filter(|e| e.installed.is_none())
                .take(16)
                .map(|e| e.name.clone())
                .collect()
        } else {
            Vec::new()
        };
        for (idx, ext_name) in available_names.iter().enumerate() {
            let active = current_name == *ext_name;
            let name_input = dialog.name.clone();
            let val = ext_name.clone();
            ext_chips = ext_chips.child(
                self.toggle_chip(("ddl-ext-pick", idx), ext_name.clone(), active)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        let next = val.clone();
                        name_input.update(cx, |i, cx| i.set_value(next, window, cx));
                        cx.notify();
                    })),
            );
        }

        let versions = m
            .ext_versions
            .get(current_name.trim())
            .cloned()
            .unwrap_or_default();
        let mut ver_chips = h_flex().flex_wrap().gap_1();
        for (idx, ver) in versions.iter().enumerate() {
            let active = current_ver == *ver;
            let ver_input = m.version.clone();
            let val = ver.clone();
            ver_chips = ver_chips.child(
                self.toggle_chip(("ddl-ext-ver", idx), ver.clone(), active)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        let next = val.clone();
                        ver_input.update(cx, |i, cx| i.set_value(next, window, cx));
                        cx.notify();
                    })),
            );
        }

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("EXTENSION", &dialog.name))
                    .child(self.field("SCHEMA (optional)", &dialog.schema))
                    .child(self.field("VERSION (optional)", &m.version)),
            )
            .when(m.ext_versions_loading, |el| {
                el.child(self.muted("Reading pg_available_extension_versions…"))
            })
            .when_some(m.ext_versions_error.as_ref(), |el, err| {
                el.child(self.muted(format!("Could not read extension versions: {err}")))
            })
            .when(!versions.is_empty(), |el| {
                el.child(
                    v_flex()
                        .gap_1()
                        .child(self.label("AVAILABLE VERSIONS"))
                        .child(ver_chips),
                )
            })
            .when(!available_names.is_empty(), |el| {
                el.child(
                    v_flex()
                        .gap_1()
                        .child(self.label("AVAILABLE EXTENSIONS"))
                        .child(ext_chips),
                )
            })
            .child(self.schema_choice_chips("ddl-ext-schema", &dialog.schema, cx))
            .child(
                h_flex()
                    .gap_1()
                    .child(self.if_not_exists_chip(dialog, cx))
                    .child(
                        self.toggle_chip(
                            "ddl-ext-cascade",
                            "CASCADE (install dependencies)",
                            m.cascade,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(d) = this.dialog_mut() {
                                d.more.cascade = !d.more.cascade;
                            }
                            cx.notify();
                        })),
                    ),
            )
    }

    pub(super) fn render_update_extension_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let m = &dialog.more;
        let current_name = value(&dialog.name, cx);
        let current_ver = value(&m.version, cx);
        let versions = m
            .ext_versions
            .get(current_name.trim())
            .cloned()
            .unwrap_or_default();
        let mut ver_chips = h_flex().flex_wrap().gap_1();
        for (idx, ver) in versions.iter().enumerate() {
            let active = current_ver == *ver;
            let ver_input = m.version.clone();
            let val = ver.clone();
            ver_chips = ver_chips.child(
                self.toggle_chip(("ddl-upd-ext-ver", idx), ver.clone(), active)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        let next = val.clone();
                        ver_input.update(cx, |i, cx| i.set_value(next, window, cx));
                        cx.notify();
                    })),
            );
        }

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("EXTENSION", &dialog.name))
                    .child(self.field("VERSION (blank: default)", &m.version))
                    .child(self.field("MOVE TO SCHEMA (optional)", &dialog.schema)),
            )
            .when(m.ext_versions_loading, |el| {
                el.child(self.muted("Reading pg_available_extension_versions…"))
            })
            .when(!versions.is_empty(), |el| {
                el.child(
                    v_flex()
                        .gap_1()
                        .child(self.label("AVAILABLE VERSIONS"))
                        .child(ver_chips),
                )
            })
            .child(self.schema_choice_chips("ddl-upd-ext-schema", &dialog.schema, cx))
    }

    pub(super) fn render_drop_extension_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let m = &dialog.more;
        v_flex()
            .gap_2()
            .child(self.field("EXTENSION", &dialog.name))
            .child(
                h_flex().child(
                    self.toggle_chip("ddl-drop-ext-cascade", "CASCADE (drop dependent objects)", m.cascade)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(d) = this.dialog_mut() {
                                d.more.cascade = !d.more.cascade;
                            }
                            cx.notify();
                        })),
                ),
            )
            .when(m.cascade, |el| {
                el.child(
                    div()
                        .text_small()
                        .text_color(self.c(self.palette.warn))
                        .child("CASCADE also drops every table, column, function or index that depends on this extension."),
                )
            })
    }

    pub(super) fn render_server_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let m = &dialog.more;
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("SERVER NAME", &dialog.name))
                    .child(self.field("FOREIGN DATA WRAPPER", &m.wrapper)),
            )
            .child(self.server_object_chips(
                "ddl-fdw-pick",
                ServerObjectKind::ForeignDataWrapper,
                &m.wrapper,
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("TYPE (optional)", &m.server_type))
                    .child(self.field("VERSION (optional)", &m.version)),
            )
            .child(h_flex().child(self.if_not_exists_chip(dialog, cx)))
            .child(self.render_option_rows(dialog, "ddl-srv-opt", cx))
            .child(self.field("COMMENT (optional)", &m.comment))
    }

    pub(super) fn render_user_mapping_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let m = &dialog.more;
        let current_user = value(&dialog.name, cx);
        let mut user_chips = h_flex().flex_wrap().gap_1();
        for (idx, preset) in ["CURRENT_USER", "PUBLIC"].into_iter().enumerate() {
            let active = current_user.eq_ignore_ascii_case(preset);
            let input = dialog.name.clone();
            user_chips = user_chips.child(
                self.toggle_chip(("ddl-um-preset", idx), preset, active)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        input.update(cx, |i, cx| i.set_value(preset.to_string(), window, cx));
                        cx.notify();
                    })),
            );
        }

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("USER (role, CURRENT_USER, or PUBLIC)", &dialog.name))
                    .child(self.field("SERVER", &m.server)),
            )
            .child(user_chips)
            .child(self.server_object_chips(
                "ddl-um-srv-pick",
                ServerObjectKind::ForeignServer,
                &m.server,
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(self.field("REMOTE USER (optional)", &m.remote_user))
                    .child(self.if_not_exists_chip(dialog, cx)),
            )
            .child(
                h_flex().child(
                    self.toggle_chip(
                        "ddl-um-pw-note",
                        "Include psql password placeholder step",
                        m.mapping_password_note,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.more.mapping_password_note = !d.more.mapping_password_note;
                        }
                        cx.notify();
                    })),
                ),
            )
            .child(
                div()
                    .px_2()
                    .py_1p5()
                    .rounded(zpx(RADIUS))
                    .bg(self.ca(self.palette.warn, 0.12))
                    .border_1()
                    .border_color(self.ca(self.palette.warn, 0.45))
                    .text_small()
                    .text_color(self.c(self.palette.fg1))
                    .child(
                        "Passwords are never entered here or previewed in SQL: scripts run through \
                         the editor are saved in tabs, history and the audit log. Instead, the SQL \
                         includes a commented placeholder command to run in psql with HISTSIZE 0.",
                    ),
            )
            .child(self.render_option_rows(dialog, "ddl-um-opt", cx))
    }

    pub(super) fn render_foreign_table_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let m = &dialog.more;
        let mut cols = v_flex().gap_1().child(self.label("COLUMNS"));
        for (idx, row) in m.foreign_columns.iter().enumerate() {
            cols = cols.child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div().w(zpx(130.)).child(
                            Input::new(&row.name)
                                .aria_label(format!("Name of column {}", idx + 1))
                                .small(),
                        ),
                    )
                    .child(
                        div().w(zpx(120.)).child(
                            Input::new(&row.data_type)
                                .aria_label(format!("Type of column {}", idx + 1))
                                .small(),
                        ),
                    )
                    .child(
                        div().w(zpx(130.)).child(
                            Input::new(&row.remote_name)
                                .aria_label(format!("Remote name of column {}", idx + 1))
                                .small(),
                        ),
                    )
                    .child(
                        div().flex_1().child(
                            Input::new(&row.default)
                                .aria_label(format!("Default of column {}", idx + 1))
                                .small(),
                        ),
                    )
                    .child(
                        self.toggle_chip(("ddl-fcol-null", idx), "NULL", row.nullable)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(r) = this
                                    .dialog_mut()
                                    .and_then(|d| d.more.foreign_columns.get_mut(idx))
                                {
                                    r.nullable = !r.nullable;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        self.remove_button(("ddl-fcol-remove", idx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(d) = this.dialog_mut()
                                    && idx < d.more.foreign_columns.len()
                                {
                                    d.more.foreign_columns.remove(idx);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        cols = cols.child(
            h_flex().child(
                self.icon_label_button("ddl-add-fcol", LucideIcon::Plus, "Add column", Btn::Normal)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.more.add_foreign_column("", "text", true, window, cx);
                        }
                        cx.notify();
                    })),
            ),
        );

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("SCHEMA", &dialog.schema))
                    .child(self.field("FOREIGN TABLE", &dialog.name))
                    .child(self.field("SERVER", &m.server)),
            )
            .child(self.server_object_chips(
                "ddl-ft-srv-pick",
                ServerObjectKind::ForeignServer,
                &m.server,
                cx,
            ))
            .child(h_flex().child(self.if_not_exists_chip(dialog, cx)))
            .child(cols)
            .child(self.render_option_rows(dialog, "ddl-ft-opt", cx))
            .child(self.field("COMMENT (optional)", &m.comment))
    }
}
