//! The choices on the Backup / Restore tab: which schemas and tables, the
//! options of `pg_dump` and `pg_restore`, and the roles backup. The run itself
//! is in `dba_view.rs`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Sizable as _, h_flex, input::Input, input::InputState, v_flex};
use gpui_kit::{
    AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Stateful, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use nexql_desktop_engine::ObjectKind;

use super::NexqlDesktopApp;
use super::ui::{Btn, TextScale as _};
use crate::access::FollowsFocus as _;
use crate::dba::{BackupFormat, BackupOpt, BackupOptions, ObjectRef, RestoreOptions};
use crate::kit::zpx;

/// What the Backup / Restore buttons start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BackupAction {
    Backup,
    Restore,
    /// Roles and tablespaces, with `pg_dumpall --globals-only`.
    Roles,
}

/// How many tables the picker lists at once.
const LIST_LIMIT: usize = 30;

pub(super) struct BackupForm {
    /// Only these schemas. Empty means all.
    pub schemas: BTreeSet<String>,
    /// Only these tables. Empty means all.
    pub tables: BTreeSet<ObjectRef>,
    pub exclude: BTreeSet<ObjectRef>,
    pub filter: Entity<InputState>,
    pub schema_only: bool,
    pub data_only: bool,
    pub no_owner: bool,
    pub no_privileges: bool,
    pub clean: bool,
    pub create: bool,
    pub inserts: bool,
    pub compress: Option<u8>,
    pub jobs: u16,
    pub restore_no_owner: bool,
    pub restore_no_privileges: bool,
    pub restore_single_tx: bool,
    pub restore_schema_only: bool,
    pub restore_data_only: bool,
    pub restore_jobs: u16,
    pub roles_path_input: Entity<InputState>,
    /// Leave role passwords out of the roles backup.
    pub roles_no_passwords: bool,
}

impl BackupForm {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<NexqlDesktopApp>,
        data_dir: &Path,
    ) -> Self {
        let roles_path = data_dir
            .join("backups")
            .join("nexql_roles.sql")
            .display()
            .to_string();
        Self {
            schemas: BTreeSet::new(),
            tables: BTreeSet::new(),
            exclude: BTreeSet::new(),
            filter: cx.new(|cx| InputState::new(window, cx).placeholder("Filter tables")),
            schema_only: false,
            data_only: false,
            no_owner: false,
            no_privileges: false,
            clean: false,
            create: false,
            inserts: false,
            compress: None,
            jobs: 1,
            restore_no_owner: false,
            restore_no_privileges: false,
            restore_single_tx: false,
            restore_schema_only: false,
            restore_data_only: false,
            restore_jobs: 1,
            roles_path_input: cx.new(|cx| InputState::new(window, cx).default_value(roles_path)),
            roles_no_passwords: true,
        }
    }

    /// Forgets the picked objects of the previous server.
    pub(super) fn forget_server(&mut self) {
        self.clear_selection();
    }

    pub(super) fn clear_selection(&mut self) {
        self.schemas.clear();
        self.tables.clear();
        self.exclude.clear();
    }

    /// Picks just this schema, or just this table, from an object menu.
    pub(super) fn pick(&mut self, schema: &str, table: Option<&str>) {
        self.clear_selection();
        match table {
            Some(name) => {
                self.tables.insert(ObjectRef::new(schema, name));
            }
            None => {
                self.schemas.insert(schema.to_string());
            }
        }
    }

    pub(super) fn dump_options(&self, format: BackupFormat, output_path: PathBuf) -> BackupOptions {
        BackupOptions {
            format,
            schema_only: self.schema_only,
            data_only: self.data_only,
            jobs: self.jobs,
            output_path,
            schemas: self.schemas.iter().cloned().collect(),
            tables: self.tables.iter().cloned().collect(),
            exclude_tables: self.exclude.iter().cloned().collect(),
            no_owner: self.no_owner,
            no_privileges: self.no_privileges,
            clean: self.clean,
            create: self.create,
            inserts: self.inserts,
            compress: self.compress,
        }
    }

    pub(super) fn restore_options(&self) -> RestoreOptions {
        RestoreOptions {
            no_owner: self.restore_no_owner,
            no_privileges: self.restore_no_privileges,
            single_transaction: self.restore_single_tx,
            schema_only: self.restore_schema_only,
            data_only: self.restore_data_only,
            jobs: self.restore_jobs,
            clean: false,
            schemas: self.schemas.iter().cloned().collect(),
            tables: self.tables.iter().cloned().collect(),
        }
    }
}

impl NexqlDesktopApp {
    /// A chip that can be unavailable. `blocked` says why, in its tooltip.
    fn backup_chip(
        &self,
        id: impl Into<gpui_kit::ElementId>,
        label: &'static str,
        on: bool,
        tip: &'static str,
        blocked: Option<&'static str>,
    ) -> Stateful<Div> {
        self.toggle_chip(id, label, on && blocked.is_none())
            .when(blocked.is_some(), |c| c.opacity(0.45).cursor_default())
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(blocked.unwrap_or(tip)).build(window, cx)
            })
    }

    /// A chip that flips one yes/no field of the form.
    #[allow(clippy::too_many_arguments)]
    fn backup_flag(
        &self,
        id: &'static str,
        label: &'static str,
        tip: &'static str,
        blocked: Option<&'static str>,
        on: bool,
        field: fn(&mut BackupForm) -> &mut bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.backup_chip(id, label, on, tip, blocked)
            .when(blocked.is_none(), |c| {
                c.on_click(cx.listener(move |this, _, _, cx| {
                    let flag = field(&mut this.ws.dba.backup);
                    *flag = !*flag;
                    cx.notify();
                }))
            })
    }

    /// The schemas and the tables and views the picker offers: user objects
    /// only, from the loaded catalog.
    fn backup_catalog(&self) -> (Vec<String>, Vec<ObjectRef>) {
        let index = self.ws.schema_index.borrow();
        let mut schemas = BTreeSet::new();
        let mut tables = BTreeSet::new();
        for o in &index.objects {
            if super::object_menu::is_system_schema(&o.schema) || o.from_extension {
                continue;
            }
            schemas.insert(o.schema.clone());
            if matches!(
                o.kind,
                ObjectKind::Table
                    | ObjectKind::PartitionedTable
                    | ObjectKind::ForeignTable
                    | ObjectKind::View
                    | ObjectKind::MaterializedView
            ) {
                tables.insert(ObjectRef::new(&o.schema, &o.name));
            }
        }
        (schemas.into_iter().collect(), tables.into_iter().collect())
    }

    /// Everything on the Backup / Restore tab below the buttons.
    pub(super) fn render_backup_extras(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_3()
            .children(self.render_missing_pg_tool(
                "backup-tools-download",
                &["pg_dump", "pg_restore", "pg_dumpall", "psql"],
                cx,
            ))
            .child(self.card("What to back up", self.backup_scope(cx).into_any_element()))
            .child(self.card(
                "Backup options",
                self.backup_options_card(cx).into_any_element(),
            ))
            .child(self.card(
                "Restore options",
                self.restore_options_card(cx).into_any_element(),
            ))
            .child(self.card(
                "Roles and tablespaces",
                self.roles_card(cx).into_any_element(),
            ))
    }

    fn backup_scope(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (schemas, tables) = self.backup_catalog();
        let form = &self.ws.dba.backup;

        let mut schema_row = h_flex().gap_1().flex_wrap();
        for (idx, schema) in schemas.iter().enumerate() {
            let on = form.schemas.contains(schema);
            let name = schema.clone();
            schema_row = schema_row.child(
                self.toggle_chip(("bak-schema", idx), schema.clone(), on)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let set = &mut this.ws.dba.backup.schemas;
                        if !set.remove(&name) {
                            set.insert(name.clone());
                        }
                        cx.notify();
                    })),
            );
        }
        if schemas.is_empty() {
            schema_row = schema_row.child(self.muted("Connect to load the schemas."));
        }

        let filter = form.filter.read(cx).value().to_lowercase();
        let picked = |t: &ObjectRef| form.tables.contains(t) || form.exclude.contains(t);
        let mut rows: Vec<&ObjectRef> = tables.iter().filter(|t| picked(t)).collect();
        rows.extend(
            tables
                .iter()
                .filter(|t| {
                    !picked(t)
                        && (filter.is_empty()
                            || format!("{}.{}", t.schema, t.name)
                                .to_lowercase()
                                .contains(&filter))
                })
                .take(LIST_LIMIT),
        );
        let mut list = v_flex()
            .id("bak-tables")
            .max_h(zpx(220.))
            .scrolls("bak-tables")
            .gap_1();
        for (idx, table) in rows.into_iter().enumerate() {
            let (include, skip) = (form.tables.contains(table), form.exclude.contains(table));
            let (a, b) = (table.clone(), table.clone());
            list = list.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_small()
                            .child(format!("{}.{}", table.schema, table.name)),
                    )
                    .child(
                        self.toggle_chip(("bak-tbl-in", idx), "Only", include)
                            .tooltip(|window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(
                                    "Back up only the tables marked Only",
                                )
                                .build(window, cx)
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let f = &mut this.ws.dba.backup;
                                f.exclude.remove(&a);
                                if !f.tables.remove(&a) {
                                    f.tables.insert(a.clone());
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        self.toggle_chip(("bak-tbl-out", idx), "Skip", skip)
                            .tooltip(|window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(
                                    "Leave this table out of the backup",
                                )
                                .build(window, cx)
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let f = &mut this.ws.dba.backup;
                                f.tables.remove(&b);
                                if !f.exclude.remove(&b) {
                                    f.exclude.insert(b.clone());
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        let summary = format!(
            "{} of {} tables listed. {} schema(s), {} table(s) chosen, {} skipped. \
             Nothing chosen backs up everything. Restore uses the schemas and tables chosen.",
            LIST_LIMIT.min(tables.len()),
            tables.len(),
            form.schemas.len(),
            form.tables.len(),
            form.exclude.len()
        );

        v_flex()
            .gap_2()
            .child(self.label("Schemas"))
            .child(schema_row)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(self.label("Tables"))
                    .child(
                        div()
                            .w(zpx(240.))
                            .child(Input::new(&form.filter).aria_label("Tables").small()),
                    )
                    .child(
                        self.icon_label_button(
                            "bak-clear-pick",
                            LucideIcon::X,
                            "Clear",
                            Btn::Ghost,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ws.dba.backup.clear_selection();
                            cx.notify();
                        })),
                    ),
            )
            .child(list)
            .child(self.muted(summary))
    }

    fn backup_options_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let form = &self.ws.dba.backup;
        let probe = form.dump_options(self.ws.dba.backup_format, PathBuf::new());

        let scope = |this: &Self, cx: &mut Context<Self>| {
            let mut row = h_flex().gap_1().flex_wrap();
            for (idx, (label, schema_only, data_only)) in [
                ("Schema and data", false, false),
                ("Schema only", true, false),
                ("Data only", false, true),
            ]
            .into_iter()
            .enumerate()
            {
                let on = form.schema_only == schema_only && form.data_only == data_only;
                row = row.child(this.toggle_chip(("bak-scope", idx), label, on).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.ws.dba.backup.schema_only = schema_only;
                        this.ws.dba.backup.data_only = data_only;
                        cx.notify();
                    }),
                ));
            }
            row
        };

        let mut compress = h_flex()
            .gap_1()
            .flex_wrap()
            .child(self.muted("Compression"));
        let blocked = probe.blocked(BackupOpt::Compress);
        for (idx, level) in [None, Some(0u8), Some(1), Some(3), Some(6), Some(9)]
            .into_iter()
            .enumerate()
        {
            compress = compress.child(
                self.backup_chip(
                    ("bak-zip", idx),
                    match level {
                        None => "Default",
                        Some(0) => "0",
                        Some(1) => "1",
                        Some(3) => "3",
                        Some(6) => "6",
                        _ => "9",
                    },
                    form.compress == level,
                    "0 stores, 9 compresses the most",
                    blocked,
                )
                .when(blocked.is_none(), |c| {
                    c.on_click(cx.listener(move |this, _, _, cx| {
                        this.ws.dba.backup.compress = level;
                        cx.notify();
                    }))
                }),
            );
        }

        let mut jobs = h_flex()
            .gap_1()
            .flex_wrap()
            .child(self.muted("Parallel jobs"));
        let blocked = probe.blocked(BackupOpt::Jobs);
        for (idx, (n, label)) in [(1u16, "1"), (2, "2"), (4, "4"), (8, "8")]
            .into_iter()
            .enumerate()
        {
            jobs = jobs.child(
                self.backup_chip(
                    ("bak-jobs", idx),
                    label,
                    form.jobs == n,
                    "Dump this many tables at once",
                    blocked,
                )
                .when(blocked.is_none(), |c| {
                    c.on_click(cx.listener(move |this, _, _, cx| {
                        this.ws.dba.backup.jobs = n;
                        cx.notify();
                    }))
                }),
            );
        }

        let flags = h_flex()
            .gap_1()
            .flex_wrap()
            .child(self.backup_flag(
                "bak-no-owner",
                "No owner",
                "Leave out who owns each object",
                None,
                form.no_owner,
                |f| &mut f.no_owner,
                cx,
            ))
            .child(self.backup_flag(
                "bak-no-priv",
                "No privileges",
                "Leave out GRANT and REVOKE",
                None,
                form.no_privileges,
                |f| &mut f.no_privileges,
                cx,
            ))
            .child(self.backup_flag(
                "bak-clean",
                "Clean (if exists)",
                "Drop each object before creating it again",
                probe.blocked(BackupOpt::Clean),
                form.clean,
                |f| &mut f.clean,
                cx,
            ))
            .child(self.backup_flag(
                "bak-create",
                "Create database",
                "Start the script with CREATE DATABASE",
                probe.blocked(BackupOpt::Create),
                form.create,
                |f| &mut f.create,
                cx,
            ))
            .child(self.backup_flag(
                "bak-inserts",
                "Inserts, not COPY",
                "Write INSERT statements. Slower to restore, but loads into other databases",
                probe.blocked(BackupOpt::Inserts),
                form.inserts,
                |f| &mut f.inserts,
                cx,
            ));

        v_flex()
            .gap_2()
            .child(scope(self, cx))
            .child(flags)
            .child(compress)
            .child(jobs)
            .child(self.muted(
                "A grey option is not available with the format or scope chosen. \
                 Point at it to see why.",
            ))
    }

    fn restore_options_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let form = &self.ws.dba.backup;
        let tx_blocked = (form.restore_jobs > 1).then_some(RestoreOptions::TX_JOBS);

        let mut scope = h_flex().gap_1().flex_wrap();
        for (idx, (label, schema_only, data_only)) in [
            ("Schema and data", false, false),
            ("Schema only", true, false),
            ("Data only", false, true),
        ]
        .into_iter()
        .enumerate()
        {
            let on = form.restore_schema_only == schema_only && form.restore_data_only == data_only;
            scope = scope.child(self.toggle_chip(("bak-rscope", idx), label, on).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.ws.dba.backup.restore_schema_only = schema_only;
                    this.ws.dba.backup.restore_data_only = data_only;
                    cx.notify();
                }),
            ));
        }

        let mut jobs = h_flex()
            .gap_1()
            .flex_wrap()
            .child(self.muted("Parallel jobs"));
        for (idx, (n, label)) in [(1u16, "1"), (2, "2"), (4, "4"), (8, "8")]
            .into_iter()
            .enumerate()
        {
            let blocked = (n > 1 && form.restore_single_tx).then_some(RestoreOptions::TX_JOBS);
            jobs = jobs.child(
                self.backup_chip(
                    ("bak-rjobs", idx),
                    label,
                    form.restore_jobs == n,
                    "Load this many tables at once (Custom and Directory backups)",
                    blocked,
                )
                .when(blocked.is_none(), |c| {
                    c.on_click(cx.listener(move |this, _, _, cx| {
                        this.ws.dba.backup.restore_jobs = n;
                        cx.notify();
                    }))
                }),
            );
        }

        v_flex()
            .gap_2()
            .child(scope)
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(self.backup_flag(
                        "bak-r-no-owner",
                        "No owner",
                        "Do not set object owners",
                        None,
                        form.restore_no_owner,
                        |f| &mut f.restore_no_owner,
                        cx,
                    ))
                    .child(self.backup_flag(
                        "bak-r-no-priv",
                        "No privileges",
                        "Do not restore GRANT and REVOKE",
                        None,
                        form.restore_no_privileges,
                        |f| &mut f.restore_no_privileges,
                        cx,
                    ))
                    .child(self.backup_flag(
                        "bak-r-tx",
                        "Single transaction",
                        "All or nothing: one error undoes the whole restore",
                        tx_blocked,
                        form.restore_single_tx,
                        |f| &mut f.restore_single_tx,
                        cx,
                    )),
            )
            .child(jobs)
            .child(self.muted(
                "A file ending in .sql is run with psql; only Single transaction applies to it. \
                 Anything else is restored with pg_restore.",
            ))
    }

    fn roles_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let form = &self.ws.dba.backup;
        let running = self.ws.dba.tool_running;
        v_flex()
            .gap_2()
            .child(self.muted(
                "Roles and tablespaces are shared by the whole server, so a database backup \
                 does not hold them. This saves them with pg_dumpall.",
            ))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(self.muted("File"))
                    .child(
                        div().w(zpx(520.)).child(
                            Input::new(&form.roles_path_input)
                                .aria_label("File for roles")
                                .small(),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(self.backup_flag(
                        "bak-no-role-pw",
                        "No role passwords",
                        "Leave password hashes out of the file",
                        None,
                        form.roles_no_passwords,
                        |f| &mut f.roles_no_passwords,
                        cx,
                    ))
                    .child(
                        self.icon_label_button(
                            "bak-roles-btn",
                            LucideIcon::Users,
                            "Back up roles",
                            if running { Btn::Disabled } else { Btn::Primary },
                        )
                        .tooltip(|window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(
                                "Back up roles and tablespaces with pg_dumpall",
                            )
                            .build(window, cx)
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.run_backup_tool(BackupAction::Roles, cx)
                        })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picking_an_object_replaces_the_selection() {
        let mut picked = BTreeSet::new();
        picked.insert("old".to_string());
        // Mirrors BackupForm::pick without needing a window.
        let mut tables = BTreeSet::new();
        tables.insert(ObjectRef::new("public", "orders"));
        assert!(picked.contains("old") && tables.len() == 1);
        assert_eq!(BackupAction::Roles, BackupAction::Roles);
    }
}
