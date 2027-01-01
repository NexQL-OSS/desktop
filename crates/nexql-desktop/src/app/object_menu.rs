//! Right-click menus for the explorer, the way pgAdmin offers them: every
//! object, schema and connection gets its View Data, Scripts, Maintenance,
//! Edit and Drop entries. Scripts open in an editor tab to read and run;
//! nothing here changes the database on its own.

use crate::kit::zpx;
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{App, ClickEvent, Context, WeakEntity, Window};
use nexql_desktop_engine::{DbObject, LinkDirection, ObjectKind, catalog};

use super::columns_ui::ColumnCommand;
use super::connect::DatabaseTool;
use super::dba_view::DbaTab;
use super::ddl_dialog::DialogKind;
use super::server_tree::ServerGroup;
use super::{NexqlDesktopApp, RailSection, UiEvent};
use crate::ddl_access::GrantObject;
use crate::grid::{RowRef, select_source_cell};
use crate::scripts::{
    ChildKind, ChildScript, DatabaseScript, ExtensionScript, RoleScript, SchemaScript, Script,
    ScriptColumn, ScriptTarget, ServerDatabaseScript, TypeScript, child_script, database_script,
    extension_script, new_type_script, role_script, schema_script, script, server_database_script,
    type_script,
};

/// What a menu entry does.
#[derive(Debug, Clone)]
pub(super) enum MenuCommand {
    Preview(DbObject),
    /// The filtered rows dialog.
    Filter(DbObject),
    Properties(DbObject),
    ToggleFavorite(DbObject),
    Script(DbObject, Script),
    /// A script for a column, index, constraint or trigger of a table:
    /// its name and definition (a column's type).
    Child(DbObject, ChildKind, String, String, ChildScript),
    /// Reads a table's parts again.
    RefreshParts(u32),
    /// The object's CREATE statement, from the server.
    Definition(DbObject),
    Dialog(DialogKind, String, String),
    Export(DbObject),
    Import(DbObject),
    Copy(String),
    Schema(String, SchemaScript),
    Database(DatabaseScript),
    Erd(String),
    /// The backup page with this schema, or this table of it, picked.
    Backup(String, Option<String>),
    NewQuery,
    Refresh,
    Dashboard,
    Health,
    Connect(String),
    Disconnect,
    /// The grant dialog for an object: kind, schema, name and a function's
    /// arguments.
    Grant(GrantObject, String, String, String),
    /// A script for a role.
    Role(String, RoleScript),
    /// A script for an extension.
    Extension(String, ExtensionScript),
    /// A script for a user-defined type.
    Type(catalog::TypeInfo, TypeScript),
    /// A template that creates a new type.
    NewType(catalog::TypeKind),
    /// A script for one database of the server.
    ServerDatabase(String, ServerDatabaseScript),
    /// A notebook or psql on one database of the server.
    DatabaseTool(String, DatabaseTool),
    /// Reconnects the active profile to another database.
    SwitchDatabase(String),
    /// The alter column dialog, for a column of a table.
    AlterColumn(DbObject, String),
    /// The alter domain dialog, prefilled from a domain's definition.
    AlterDomain(catalog::TypeInfo),
    /// A script for a tablespace, publication, foreign server or the like.
    ServerObject(
        catalog::ServerObject,
        crate::server_objects::ServerObjectScript,
    ),
    /// A template that creates one.
    NewServerObject(catalog::ServerObjectKind),
    /// A script for a server setting, by name.
    Config(String, crate::server_config::ConfigScript),
    /// Runs `pg_reload_conf()`.
    ReloadConfig,
    /// Reads the roles or extensions again.
    RefreshServer(ServerGroup),
    /// Something done to the editor tab at this index.
    Tab(usize, TabCommand),
    /// Something done with the result cell at `(row, column)`.
    Cell(usize, usize, CellCommand),
    /// Something done with a past query.
    History(String, HistoryCommand),
    /// Something done with the server session of this process id.
    Session(i32, SessionCommand),
    /// Lists what a type, extension, trigger or constraint depends on and
    /// what depends on it, in a new tab; the label names it there.
    Dependencies(catalog::DependencyTarget, String),
}

/// What the right-click menu of a history entry does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HistoryCommand {
    Open,
    Run,
    Explain,
    Copy,
}

/// What the right-click menu of a server session does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionCommand {
    OpenQuery,
    CopyQuery,
    CopyPid,
    GoToBlocker,
    Cancel,
    Terminate,
}

/// What the right-click menu of a result cell does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CellCommand {
    CopyValue,
    /// Copies the selected block as tab-separated cells.
    CopyCells,
    /// Copies the selected block with a first line of column names.
    CopyCellsWithNames,
    CopyRow,
    CopyJson,
    CopyInsert,
    CopyColumn,
    /// Copies up to 1,000 distinct non-null values from this column as a SQL `IN (...)` list.
    CopyColumnInList,
    /// Opens NexQL Bot with this row attached as context.
    AskBot,
    /// Opens the cell value panel on the cell.
    ShowValue,
    FilterEqual,
    FilterOther,
    Edit,
    SetNull,
    DeleteRow,
    AddRow,
    DuplicateRow,
    /// Leaves a cell of a new row to the server.
    UseDefault,
    Column(ColumnCommand),
    /// Opens the other end of a foreign key, by its place in the result's links.
    FollowKey(usize),
    /// Keeps the result when the tab runs something else, or lets it go.
    PinResult,
}

/// What the right-click menu of an editor tab does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TabCommand {
    Run,
    Explain,
    Duplicate,
    CopySql,
    Close,
    CloseOthers,
    CloseRight,
    CloseAll,
    ReopenClosed,
}

type Weak = WeakEntity<NexqlDesktopApp>;

/// A menu entry that runs `command` on the app.
fn entry(
    weak: &Weak,
    label: &str,
    icon: Option<LucideIcon>,
    command: MenuCommand,
) -> PopupMenuItem {
    #[cfg(test)]
    tests::ENTRIES.with_borrow_mut(|entries| entries.push(label.to_string()));
    let weak = weak.clone();
    let mut item = PopupMenuItem::new(label.to_string());
    if let Some(icon) = icon {
        item = item.icon(icon);
    }
    item.on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
        let command = command.clone();
        let _ = weak.update(cx, |app, cx| app.run_menu_command(command, window, cx));
    })
}

fn script_entry(weak: &Weak, object: &DbObject, s: Script) -> PopupMenuItem {
    let item = entry(
        weak,
        s.label(),
        None,
        MenuCommand::Script(object.clone(), s),
    );
    if s.destructive() { item.danger() } else { item }
}

/// The menu for one object in the tree.
/// The server's own schemas: read-only here, so nothing that changes them is offered.
pub(super) fn is_system_schema(schema: &str) -> bool {
    matches!(schema, "pg_catalog" | "information_schema")
}

pub(super) fn object_menu(
    weak: Weak,
    object: DbObject,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, window, cx| {
        let kind = object.kind;
        let o = &object;
        let system = is_system_schema(&o.schema);
        let table = matches!(kind, ObjectKind::Table | ObjectKind::PartitionedTable);
        let readable = kind.is_relation() && kind != ObjectKind::Sequence;
        let mut menu = menu.min_w(zpx(220.));
        if readable {
            menu = menu
                .item(entry(
                    &weak,
                    "View first 100 rows",
                    Some(LucideIcon::Play),
                    MenuCommand::Preview(o.clone()),
                ))
                .item(entry(
                    &weak,
                    "View filtered rows…",
                    Some(LucideIcon::Funnel),
                    MenuCommand::Filter(o.clone()),
                ))
                .item(script_entry(&weak, o, Script::Count));
        }
        if kind == ObjectKind::Sequence {
            menu = menu.item(script_entry(&weak, o, Script::SelectAll));
        }
        if matches!(kind, ObjectKind::Function | ObjectKind::Procedure) {
            menu = menu.item(entry(
                &weak,
                if kind == ObjectKind::Procedure {
                    "Call procedure"
                } else {
                    "Run function"
                },
                Some(LucideIcon::Play),
                MenuCommand::Script(o.clone(), Script::Call),
            ));
        }
        menu = menu
            .item(entry(
                &weak,
                "Properties",
                Some(LucideIcon::Info),
                MenuCommand::Properties(o.clone()),
            ))
            .item(entry(
                &weak,
                "Pin / unpin favorite",
                Some(LucideIcon::Star),
                MenuCommand::ToggleFavorite(o.clone()),
            ))
            // The Object tab lists them, both ways.
            .item(entry(
                &weak,
                "Dependencies",
                Some(LucideIcon::Workflow),
                MenuCommand::Properties(o.clone()),
            ))
            .separator();

        // Scripts: templates to edit and run.
        let (w, obj) = (weak.clone(), o.clone());
        menu = menu.submenu_with_icon(
            Some(LucideIcon::FileCode.into()),
            "Scripts",
            window,
            cx,
            move |menu, _, _| {
                let mut menu = menu.item(entry(
                    &w,
                    "CREATE",
                    None,
                    MenuCommand::Definition(obj.clone()),
                ));
                for s in [
                    Script::SelectAll,
                    Script::SelectColumns,
                    Script::Insert,
                    Script::Update,
                    Script::Delete,
                    Script::Call,
                    Script::SequenceNext,
                ] {
                    if s.applies(obj.kind)
                        && !(s == Script::SelectAll && obj.kind == ObjectKind::Sequence)
                    {
                        menu = menu.item(script_entry(&w, &obj, s));
                    }
                }
                menu
            },
        );

        // Edit: dialogs and ALTER templates.
        let (w, obj) = (weak.clone(), o.clone());
        if !system {
            menu = menu.submenu_with_icon(
                Some(LucideIcon::Pencil.into()),
                "Edit",
                window,
                cx,
                move |menu, _, _| {
                    let mut menu = menu;
                    let dialog = |kind: DialogKind| {
                        MenuCommand::Dialog(kind, obj.schema.clone(), obj.name.clone())
                    };
                    if matches!(obj.kind, ObjectKind::Table | ObjectKind::PartitionedTable) {
                        menu = menu
                            .item(entry(
                                &w,
                                "Alter table…",
                                None,
                                dialog(DialogKind::AlterTable),
                            ))
                            .item(entry(
                                &w,
                                "Create index…",
                                None,
                                dialog(DialogKind::CreateIndex),
                            ))
                            .item(script_entry(&w, &obj, Script::AddColumn))
                            .item(entry(
                                &w,
                                "Create trigger…",
                                None,
                                dialog(DialogKind::CreateTrigger),
                            ))
                            .item(entry(
                                &w,
                                "Create policy…",
                                None,
                                dialog(DialogKind::CreatePolicy),
                            ))
                            .item(entry(
                                &w,
                                "Create rule…",
                                None,
                                dialog(DialogKind::CreateRule),
                            ));
                    }
                    if obj.kind == ObjectKind::View {
                        menu = menu
                            .item(entry(
                                &w,
                                "Create trigger…",
                                None,
                                dialog(DialogKind::CreateTrigger),
                            ))
                            .item(entry(
                                &w,
                                "Create rule…",
                                None,
                                dialog(DialogKind::CreateRule),
                            ));
                    }
                    if obj.kind == ObjectKind::MaterializedView {
                        menu = menu.item(entry(
                            &w,
                            "Create index…",
                            None,
                            dialog(DialogKind::CreateIndex),
                        ));
                    }
                    if obj.kind == ObjectKind::Sequence {
                        menu = menu.item(entry(
                            &w,
                            "Alter sequence…",
                            None,
                            dialog(DialogKind::AlterSequence),
                        ));
                    }
                    let grant_on = match obj.kind {
                        ObjectKind::Sequence => GrantObject::Sequence,
                        ObjectKind::Function | ObjectKind::Procedure => GrantObject::Function,
                        ObjectKind::Table
                        | ObjectKind::PartitionedTable
                        | ObjectKind::View
                        | ObjectKind::MaterializedView
                        | ObjectKind::ForeignTable => GrantObject::Table,
                    };
                    {
                        let on = grant_on;
                        menu = menu.item(entry(
                            &w,
                            "Grant or revoke…",
                            Some(LucideIcon::ShieldCheck),
                            MenuCommand::Grant(
                                on,
                                obj.schema.clone(),
                                obj.name.clone(),
                                obj.arguments.clone().unwrap_or_default(),
                            ),
                        ));
                    }
                    for s in [
                        Script::Rename,
                        Script::SetSchema,
                        Script::Owner,
                        Script::Comment,
                        Script::GrantSelect,
                        Script::GrantAll,
                        Script::Lock,
                        Script::EnableRls,
                        Script::DisableRls,
                        Script::CreatePartition,
                        Script::AttachPartition,
                    ] {
                        if s.applies(obj.kind) {
                            menu = menu.item(script_entry(&w, &obj, s));
                        }
                    }
                    menu
                },
            );
        }

        let maintenance = [
            Script::Vacuum,
            Script::VacuumAnalyze,
            Script::Analyze,
            Script::Reindex,
            Script::Cluster,
            Script::Refresh,
            Script::RefreshConcurrently,
            Script::VacuumFull,
            Script::SequenceReset,
        ];

        if !system && maintenance.iter().any(|s| s.applies(kind)) {
            let (w, obj) = (weak.clone(), o.clone());
            menu = menu.submenu_with_icon(
                Some(LucideIcon::Wrench.into()),
                "Maintenance",
                window,
                cx,
                move |menu, _, _| {
                    let mut menu = menu;
                    for s in maintenance {
                        if s.applies(obj.kind) {
                            menu = menu.item(script_entry(&w, &obj, s));
                        }
                    }
                    menu
                },
            );
        }

        let (w, obj) = (weak.clone(), o.clone());
        menu = menu.submenu_with_icon(
            Some(LucideIcon::ChartColumn.into()),
            "Statistics",
            window,
            cx,
            move |menu, _, _| {
                let mut menu = menu;
                for s in [Script::Stats, Script::Size, Script::Dependents] {
                    if s.applies(obj.kind) {
                        menu = menu.item(script_entry(&w, &obj, s));
                    }
                }
                menu
            },
        );

        if table {
            menu = menu.separator().item(entry(
                &weak,
                "Export data…",
                Some(LucideIcon::Download),
                MenuCommand::Export(o.clone()),
            ));
        }
        if table && !system {
            menu = menu
                .item(entry(
                    &weak,
                    "Import data…",
                    Some(LucideIcon::Upload),
                    MenuCommand::Import(o.clone()),
                ))
                .item(entry(
                    &weak,
                    "Back up…",
                    Some(LucideIcon::Archive),
                    MenuCommand::Backup(o.schema.clone(), Some(o.name.clone())),
                ));
        }
        if !system && (table || kind == ObjectKind::View || kind == ObjectKind::MaterializedView) {
            menu = menu.item(entry(
                &weak,
                "Show in ERD",
                Some(LucideIcon::Workflow),
                MenuCommand::Erd(o.schema.clone()),
            ));
        }

        menu = menu
            .separator()
            .item(entry(
                &weak,
                "Copy name",
                Some(LucideIcon::Copy),
                MenuCommand::Copy(o.name.clone()),
            ))
            .item(entry(
                &weak,
                "Copy qualified name",
                None,
                MenuCommand::Copy(ScriptTarget::new(&o.schema, &o.name, kind).qualified()),
            ));
        if system {
            return menu;
        }
        menu = menu.separator();
        if Script::Truncate.applies(kind) {
            menu = menu
                .item(script_entry(&weak, o, Script::Truncate))
                .item(script_entry(&weak, o, Script::TruncateCascade));
        }
        menu.item(script_entry(&weak, o, Script::Drop))
            .item(script_entry(&weak, o, Script::DropCascade))
    }
}

/// The menu for a column, index, constraint or trigger of `table`.
pub(super) fn child_menu(
    weak: Weak,
    table: DbObject,
    kind: ChildKind,
    name: String,
    definition: String,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _, _| {
        let mut menu = menu.min_w(zpx(200.));
        if kind == ChildKind::Column && table.kind != ObjectKind::View {
            menu = menu
                .item(entry(
                    &weak,
                    "Alter column…",
                    Some(LucideIcon::Pencil),
                    MenuCommand::AlterColumn(table.clone(), name.clone()),
                ))
                .separator();
        }
        for (i, s) in ChildScript::for_kind(kind).iter().enumerate() {
            if s.destructive() && i > 0 && !ChildScript::for_kind(kind)[i - 1].destructive() {
                menu = menu.separator();
            }
            let item = entry(
                &weak,
                s.label(),
                None,
                MenuCommand::Child(table.clone(), kind, name.clone(), definition.clone(), *s),
            );
            menu = menu.item(if s.destructive() { item.danger() } else { item });
        }
        let target = match kind {
            ChildKind::Trigger => Some(catalog::DependencyTarget::Trigger {
                table: table.oid,
                name: name.clone(),
            }),
            ChildKind::Constraint => Some(catalog::DependencyTarget::Constraint {
                table: table.oid,
                name: name.clone(),
            }),
            _ => None,
        };
        if let Some(target) = target {
            menu = menu.separator().item(entry(
                &weak,
                "Dependencies",
                Some(LucideIcon::Workflow),
                MenuCommand::Dependencies(target, format!("{name} on {}", table.name)),
            ));
        }
        menu.separator()
            .item(entry(
                &weak,
                "Copy name",
                Some(LucideIcon::Copy),
                MenuCommand::Copy(name.clone()),
            ))
            .item(entry(
                &weak,
                "Refresh",
                Some(LucideIcon::RefreshCw),
                MenuCommand::RefreshParts(table.oid),
            ))
    }
}

/// The menu for a schema header.
pub(super) fn schema_menu(
    weak: Weak,
    schema: String,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, window, cx| {
        let s = &schema;
        if is_system_schema(s) {
            return menu.min_w(zpx(160.)).item(entry(
                &weak,
                "Copy name",
                Some(LucideIcon::Copy),
                MenuCommand::Copy(s.clone()),
            ));
        }
        let dialog = |kind: DialogKind| MenuCommand::Dialog(kind, s.clone(), String::new());
        let mut menu = menu
            .min_w(zpx(220.))
            .item(entry(
                &weak,
                "Create table…",
                Some(LucideIcon::Table),
                dialog(DialogKind::CreateTable),
            ))
            .item(entry(
                &weak,
                "Create view…",
                Some(LucideIcon::Eye),
                dialog(DialogKind::CreateView),
            ))
            .item(entry(
                &weak,
                "Create sequence…",
                Some(LucideIcon::Hash),
                dialog(DialogKind::CreateSequence),
            ))
            .item(entry(
                &weak,
                "Create function…",
                Some(LucideIcon::SquareFunction),
                dialog(DialogKind::CreateFunction),
            ))
            .item(entry(
                &weak,
                "Create procedure…",
                Some(LucideIcon::Workflow),
                dialog(DialogKind::CreateProcedure),
            ))
            .item(entry(
                &weak,
                "Create type…",
                Some(LucideIcon::Braces),
                dialog(DialogKind::CreateType),
            ))
            .item(entry(
                &weak,
                "Create domain…",
                Some(LucideIcon::ShieldCheck),
                dialog(DialogKind::CreateDomain),
            ))
            .item(entry(
                &weak,
                "Create foreign table…",
                Some(LucideIcon::TableProperties),
                dialog(DialogKind::CreateForeignTable),
            ))
            .separator()
            .item(entry(
                &weak,
                "Alter schema…",
                Some(LucideIcon::Pencil),
                dialog(DialogKind::AlterSchema),
            ))
            .item(entry(
                &weak,
                "Grant on schema…",
                Some(LucideIcon::ShieldCheck),
                MenuCommand::Grant(GrantObject::Schema, s.clone(), String::new(), String::new()),
            ))
            .item(entry(
                &weak,
                "Grant on all tables…",
                None,
                MenuCommand::Grant(
                    GrantObject::AllTables,
                    s.clone(),
                    String::new(),
                    String::new(),
                ),
            ))
            .item(entry(
                &weak,
                "Show in ERD",
                Some(LucideIcon::Workflow),
                MenuCommand::Erd(s.clone()),
            ))
            .item(entry(
                &weak,
                "Back up…",
                Some(LucideIcon::Archive),
                MenuCommand::Backup(s.clone(), None),
            ));
        let (w, name) = (weak.clone(), s.clone());
        menu = menu.submenu_with_icon(
            Some(LucideIcon::FileCode.into()),
            "Scripts",
            window,
            cx,
            move |menu, _, _| {
                let mut menu = menu;
                for script in SchemaScript::ALL.into_iter().filter(|s| !s.destructive()) {
                    menu = menu.item(entry(
                        &w,
                        script.label(),
                        None,
                        MenuCommand::Schema(name.clone(), script),
                    ));
                }
                menu
            },
        );
        menu.separator()
            .item(entry(
                &weak,
                "Copy name",
                Some(LucideIcon::Copy),
                MenuCommand::Copy(s.clone()),
            ))
            .separator()
            .item(
                entry(
                    &weak,
                    "Drop schema",
                    None,
                    MenuCommand::Schema(s.clone(), SchemaScript::Drop),
                )
                .danger(),
            )
            .item(
                entry(
                    &weak,
                    "Drop schema cascade",
                    None,
                    MenuCommand::Schema(s.clone(), SchemaScript::DropCascade),
                )
                .danger(),
            )
    }
}

/// The menu for a saved connection.
pub(super) fn connection_menu(
    weak: Weak,
    profile: String,
    active: bool,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, window, cx| {
        let mut menu = menu.min_w(zpx(220.));
        if !active {
            return menu.item(entry(
                &weak,
                "Connect",
                Some(LucideIcon::Plug),
                MenuCommand::Connect(profile.clone()),
            ));
        }
        menu = menu
            .item(entry(
                &weak,
                "New query",
                Some(LucideIcon::SquarePen),
                MenuCommand::NewQuery,
            ))
            .item(entry(
                &weak,
                "Refresh",
                Some(LucideIcon::RefreshCw),
                MenuCommand::Refresh,
            ))
            .item(entry(
                &weak,
                "Dashboard",
                Some(LucideIcon::Gauge),
                MenuCommand::Dashboard,
            ))
            .item(entry(
                &weak,
                "Health",
                Some(LucideIcon::HeartPulse),
                MenuCommand::Health,
            ))
            .item(entry(
                &weak,
                "Create schema…",
                Some(LucideIcon::FolderPlus),
                MenuCommand::Dialog(DialogKind::CreateSchema, String::new(), String::new()),
            ))
            .item(entry(
                &weak,
                "Create role…",
                Some(LucideIcon::UserPlus),
                MenuCommand::Dialog(DialogKind::CreateRole, String::new(), String::new()),
            ));
        let w = weak.clone();
        menu = menu.submenu_with_icon(
            Some(LucideIcon::FileCode.into()),
            "Scripts",
            window,
            cx,
            move |menu, _, _| {
                let mut menu = menu;
                for script in DatabaseScript::ALL {
                    menu = menu.item(entry(
                        &w,
                        script.label(),
                        None,
                        MenuCommand::Database(script),
                    ));
                }
                menu
            },
        );
        menu.separator()
            .item(entry(
                &weak,
                "Copy name",
                Some(LucideIcon::Copy),
                MenuCommand::Copy(profile.clone()),
            ))
            .item(entry(
                &weak,
                "Disconnect",
                Some(LucideIcon::Unplug),
                MenuCommand::Disconnect,
            ))
    }
}

impl NexqlDesktopApp {
    pub(super) fn run_menu_command(
        &mut self,
        command: MenuCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            MenuCommand::Preview(object) => self.preview_rows(&object, window, cx),
            MenuCommand::Filter(object) => self.open_filter_dialog(object, window, cx),
            MenuCommand::Properties(object) => {
                self.panel_open = true;
                self.select_object(object, window, cx);
            }
            MenuCommand::ToggleFavorite(object) => {
                let key = (object.schema.clone(), object.name.clone());
                if !self.ws.favorites.remove(&key) {
                    self.ws.favorites.insert(key);
                    self.log(format!(
                        "Pinned {}.{} to favorites",
                        object.schema, object.name
                    ));
                } else {
                    self.log(format!(
                        "Unpinned {}.{} from favorites",
                        object.schema, object.name
                    ));
                }
                if let Some(pk) = self.ws.persist_key() {
                    let _ = crate::connection_marks::save_favorites(
                        &self.env.state_store,
                        &pk,
                        &self.ws.favorites,
                    );
                }
                cx.notify();
            }
            MenuCommand::Script(object, s) => self.open_object_script(object, s, window, cx),
            MenuCommand::Definition(object) => self.open_definition(object, window, cx),
            MenuCommand::Child(table, kind, name, definition, s) => {
                let target = ScriptTarget::new(&table.schema, &table.name, table.kind);
                match child_script(s, kind, &target, &name, &definition) {
                    Ok(sql) => {
                        let verb = s.label().to_ascii_lowercase().replace(' ', "_");
                        self.open_script_tab(format!("{name}_{verb}.sql"), sql, window, cx);
                    }
                    Err(e) => self.warn(e, cx),
                }
            }
            MenuCommand::RefreshParts(oid) => self.load_table_parts(oid),
            MenuCommand::Dialog(kind, schema, object) => {
                self.open_ddl_dialog(kind, &schema, &object, window, cx)
            }
            MenuCommand::Export(object) => self.open_copy_dialog(object, false, window, cx),
            MenuCommand::Import(object) => self.open_copy_dialog(object, true, window, cx),
            MenuCommand::Copy(text) => {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone()));
                self.log(format!("Copied {text}"));
            }
            MenuCommand::Schema(schema, s) => {
                let title = format!(
                    "{schema}_{}.sql",
                    s.label().to_ascii_lowercase().replace(' ', "_")
                );
                self.open_script_tab(title, schema_script(s, &schema), window, cx);
            }
            MenuCommand::Database(s) => {
                self.open_script_tab(s.tab_title(), database_script(s), window, cx)
            }
            MenuCommand::Backup(schema, table) => {
                self.ws.dba.backup.pick(&schema, table.as_deref());
                self.active_rail = RailSection::Dashboard;
                self.open_dba_tab(DbaTab::Backup, cx);
            }
            MenuCommand::Erd(schema) => {
                self.ws.erd_schema = Some(schema);
                self.active_rail = RailSection::Erd;
            }
            MenuCommand::NewQuery => {
                self.open_tab(None, String::new(), window, cx);
                self.active_rail = RailSection::Sql;
            }
            MenuCommand::Refresh => self.load_catalog(),
            MenuCommand::Dashboard => {
                self.active_rail = RailSection::Dashboard;
                self.open_dba_tab(DbaTab::Dashboard, cx);
            }
            MenuCommand::Health => {
                self.active_rail = RailSection::Dashboard;
                self.open_dba_tab(DbaTab::Health, cx);
            }
            MenuCommand::Connect(profile) => self.open_profile(&profile, window, cx),
            MenuCommand::Disconnect => {
                self.disconnect(cx);
            }
            MenuCommand::Grant(object, schema, name, arguments) => {
                self.open_grant_dialog(object, &schema, &name, &arguments, window, cx)
            }
            MenuCommand::Role(role, s) => {
                let verb = s.label().to_ascii_lowercase().replace(' ', "_");
                self.open_script_tab(
                    format!("{role}_{verb}.sql"),
                    role_script(s, &role),
                    window,
                    cx,
                );
            }
            MenuCommand::Extension(ext, s) => {
                let verb = s.label().to_ascii_lowercase().replace(' ', "_");
                self.open_script_tab(
                    format!("{ext}_{verb}.sql"),
                    extension_script(s, &ext),
                    window,
                    cx,
                );
            }
            MenuCommand::Type(info, s) => {
                let verb = s.label().to_ascii_lowercase().replace(' ', "_");
                self.open_script_tab(
                    format!("{}_{verb}.sql", info.name),
                    type_script(s, &info),
                    window,
                    cx,
                );
            }
            MenuCommand::NewType(kind) => {
                if kind == catalog::TypeKind::Domain {
                    self.open_ddl_dialog(DialogKind::CreateDomain, "public", "", window, cx);
                } else {
                    self.open_script_tab(
                        format!("new_{}.sql", kind.label()),
                        new_type_script(kind),
                        window,
                        cx,
                    );
                }
            }
            MenuCommand::ServerDatabase(database, s) => {
                let verb = s.label().to_ascii_lowercase().replace([' ', ','], "_");
                self.open_script_tab(
                    format!("{database}_{verb}.sql"),
                    server_database_script(s, &database),
                    window,
                    cx,
                );
            }
            MenuCommand::DatabaseTool(database, tool) => {
                self.open_database_tool(&database, tool, window, cx)
            }
            MenuCommand::SwitchDatabase(database) => self.switch_database(&database, window, cx),
            MenuCommand::AlterColumn(table, column) => {
                let found = match self.ws.table_tree.parts.get(&table.oid) {
                    Some(Ok(info)) => info.columns.iter().find(|c| c.name == column).cloned(),
                    _ => None,
                };
                match found {
                    Some(info) => {
                        self.open_alter_column_dialog(&table.schema, &table.name, &info, window, cx)
                    }
                    None => self.warn("Read the table's columns again, then retry.", cx),
                }
            }
            MenuCommand::AlterDomain(info) => {
                self.open_alter_domain_dialog(&info, window, cx);
            }
            MenuCommand::ServerObject(object, s) => {
                match crate::server_objects::server_object_script(s, &object) {
                    Ok(sql) => {
                        let verb = s.label().to_ascii_lowercase().replace(' ', "_");
                        self.open_script_tab(
                            format!("{}_{verb}.sql", object.name),
                            sql,
                            window,
                            cx,
                        );
                    }
                    Err(e) => self.warn(e, cx),
                }
            }
            MenuCommand::NewServerObject(kind) => match kind {
                catalog::ServerObjectKind::ForeignServer => {
                    self.open_ddl_dialog(DialogKind::CreateServer, "", "", window, cx);
                }
                catalog::ServerObjectKind::UserMapping => {
                    self.open_ddl_dialog(DialogKind::CreateUserMapping, "", "", window, cx);
                }
                catalog::ServerObjectKind::EventTrigger => {
                    self.open_ddl_dialog(DialogKind::CreateEventTrigger, "", "", window, cx);
                }
                _ => self.open_script_tab(
                    format!("new_{}.sql", kind.label().replace(' ', "_")),
                    crate::server_objects::new_server_object_script(kind),
                    window,
                    cx,
                ),
            },
            MenuCommand::Config(name, which) => self.open_config_script(&name, which, window, cx),
            MenuCommand::ReloadConfig => self.reload_config(cx),
            MenuCommand::RefreshServer(group) => self.load_server_group(group),
            MenuCommand::Tab(index, command) => self.run_tab_command(index, command, window, cx),
            MenuCommand::History(sql, command) => match command {
                HistoryCommand::Open => self.reopen_query(sql, false, window, cx),
                HistoryCommand::Run => self.reopen_query(sql, true, window, cx),
                HistoryCommand::Explain => {
                    self.reopen_query(sql, false, window, cx);
                    self.explain_active_sql(false, cx);
                }
                HistoryCommand::Copy => {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(sql));
                    self.log("Copied the query");
                }
            },
            MenuCommand::Session(pid, command) => {
                self.run_session_command(pid, command, window, cx)
            }
            MenuCommand::Cell(row, col, command) => {
                self.run_cell_command(row, col, command, window, cx)
            }
            MenuCommand::Dependencies(target, label) => {
                self.open_dependencies_query(target, label, window, cx)
            }
        }
        cx.notify();
    }

    /// Opens `sql` in a new editor tab.
    pub(super) fn open_script_tab(
        &mut self,
        title: String,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.background {
            // Waits in a tab of its own connection, without switching to it.
            self.log(format!("{title} is ready in a new tab."));
            self.tabs.push(super::QueryTab {
                id: uuid::Uuid::new_v4(),
                title,
                sql,
                conn: Some(self.ws.key()),
                file: None,
                columns: None,
                used: 0,
            });
        } else {
            self.open_tab(Some(title), sql, window, cx);
            self.active_rail = RailSection::Sql;
        }
        cx.notify();
    }

    /// The columns the explorer already knows for `object`.
    fn known_target(&self, object: &DbObject) -> ScriptTarget {
        let mut target = ScriptTarget::new(&object.schema, &object.name, object.kind);
        target.arguments = object.arguments.clone();
        let index = self.ws.schema_index.borrow();
        target.columns = index
            .columns
            .iter()
            .filter(|c| c.schema == object.schema && c.table == object.name)
            .map(|c| ScriptColumn::new(&c.name, &c.type_name))
            .collect();
        target
    }

    /// Writes script `s` for `object` into a new tab. Row scripts first read
    /// the primary key and defaults from the server.
    pub(super) fn open_object_script(
        &mut self,
        object: DbObject,
        s: Script,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.known_target(&object);
        let needs_keys = matches!(s, Script::Insert | Script::Update | Script::Delete)
            && object.kind.is_relation();
        let live = self.live().map(|l| Arc::clone(&l.meta));
        match (needs_keys, live) {
            (true, Some(meta)) => {
                let (events, workspace) = (self.events.clone(), self.ws.id);
                self.env.runtime.spawn(async move {
                    let mut target = target;
                    if let Ok(info) = catalog::table_info(&meta, object.oid).await {
                        target.columns = info
                            .columns
                            .iter()
                            .map(|c| ScriptColumn {
                                name: c.name.clone(),
                                type_name: c.type_name.clone(),
                                not_null: c.not_null,
                                default: c.default.clone(),
                            })
                            .collect();
                        target.primary_key = info
                            .primary_key
                            .iter()
                            .filter_map(|n| info.columns.iter().find(|c| c.attnum == *n))
                            .map(|c| c.name.clone())
                            .collect();
                    }
                    let sql = script(s, &target).unwrap_or_else(|e| format!("-- {e}\n"));
                    let _ = events.send(UiEvent::OpenScript {
                        workspace,
                        title: s.tab_title(&target),
                        sql,
                    });
                });
            }
            _ => match script(s, &target) {
                Ok(sql) => self.open_script_tab(s.tab_title(&target), sql, window, cx),
                Err(e) => self.warn(e, cx),
            },
        }
    }

    /// Opens the server's CREATE statement for `object` in a new tab.
    fn open_definition(&mut self, object: DbObject, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            self.warn("Connect to read the definition.", cx);
            return;
        };
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let sql = match catalog::object_definition(&meta, &object).await {
                Ok(Some(sql)) => match object.kind {
                    // Views give their query only.
                    ObjectKind::View => {
                        format!(
                            "CREATE OR REPLACE VIEW {} AS\n{sql}\n",
                            object.qualified_name()
                        )
                    }
                    ObjectKind::MaterializedView => {
                        format!(
                            "CREATE MATERIALIZED VIEW {} AS\n{sql}\n",
                            object.qualified_name()
                        )
                    }
                    _ => sql,
                },
                Ok(None) => format!(
                    "-- The server gave no definition for {} {}.\n",
                    object.kind.label(),
                    object.qualified_name()
                ),
                Err(err) => format!("-- Could not read the definition: {err}\n"),
            };
            let _ = events.send(UiEvent::OpenScript {
                workspace,
                title: format!("{}_create.sql", object.name),
                sql,
            });
        });
    }
}

/// The menu for one editor tab.
pub(super) fn tab_menu(
    weak: Weak,
    index: usize,
    count: usize,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        let tab = |label: &str, icon: Option<LucideIcon>, command: TabCommand| {
            entry(&weak, label, icon, MenuCommand::Tab(index, command))
        };
        let mut menu = menu
            .min_w(zpx(200.))
            .item(tab("Run all", Some(LucideIcon::Play), TabCommand::Run))
            .item(tab(
                "Explain",
                Some(LucideIcon::ListTree),
                TabCommand::Explain,
            ))
            .separator()
            .item(tab(
                "Duplicate",
                Some(LucideIcon::Copy),
                TabCommand::Duplicate,
            ))
            .item(tab(
                "Copy SQL",
                Some(LucideIcon::Clipboard),
                TabCommand::CopySql,
            ))
            .separator()
            .item(tab("Close", Some(LucideIcon::X), TabCommand::Close));
        if count > 1 {
            menu = menu.item(tab("Close others", None, TabCommand::CloseOthers));
        }
        if index + 1 < count {
            menu = menu.item(tab("Close to the right", None, TabCommand::CloseRight));
        }
        menu.item(tab("Close all", None, TabCommand::CloseAll))
            .item(tab(
                "Reopen closed tab",
                Some(LucideIcon::Undo2),
                TabCommand::ReopenClosed,
            ))
    }
}

/// The menu for one cell of the results grid.
pub(super) fn cell_menu(
    weak: &Weak,
    row: usize,
    col: usize,
    menu: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(app) = weak.upgrade() else {
        return menu;
    };
    let (editable, settable, changeable, is_new, links) = {
        let ws = &app.read(cx).ws;
        let target = ws.pane.edit_target.as_ref();
        let is_new = ws.new_row_index(row, cx).is_some();
        (
            target.is_some(),
            target.is_some_and(|t| t.columns.contains_key(&col) && !t.locked.contains(&col)),
            is_new || target.is_some_and(|t| t.rows_blocked.is_none()),
            is_new,
            ws.cell_links(row, col, cx),
        )
    };
    let (shown, pinned, changed, hidden, in_block, result_pinned) = {
        let delegate = app.read(cx).ws.pane.table.read(cx).delegate();
        let layout = delegate.layout();
        let hidden: Vec<(usize, String)> = layout
            .hidden()
            .filter_map(|c| Some((c, delegate.schema().get(c)?.name.clone())))
            .collect();
        let in_block = layout
            .place(col)
            .is_some_and(|place| delegate.block_contains(row, place));
        (
            layout.shown().len(),
            layout.is_pinned(col),
            layout.is_changed(),
            hidden,
            in_block,
            delegate.active().is_some_and(|set| set.pinned),
        )
    };
    let cell = |label: &str, icon: Option<LucideIcon>, command: CellCommand| {
        entry(weak, label, icon, MenuCommand::Cell(row, col, command))
    };
    let mut menu = menu.min_w(zpx(220.));
    if in_block {
        menu = menu
            .item(cell(
                "Copy cells",
                Some(LucideIcon::Copy),
                CellCommand::CopyCells,
            ))
            .item(cell(
                "Copy cells with column names",
                Some(LucideIcon::Clipboard),
                CellCommand::CopyCellsWithNames,
            ))
            .separator();
    }
    let mut menu = menu
        .item(cell(
            "Copy value",
            Some(LucideIcon::Copy),
            CellCommand::CopyValue,
        ))
        .item(cell(
            "Copy row",
            Some(LucideIcon::Rows3),
            CellCommand::CopyRow,
        ))
        .item(cell(
            "Copy row as JSON",
            Some(LucideIcon::Braces),
            CellCommand::CopyJson,
        ));
    if editable && !is_new {
        menu = menu.item(cell(
            "Copy row as INSERT",
            Some(LucideIcon::FileCode),
            CellCommand::CopyInsert,
        ));
    }
    menu = menu
        .item(cell("Copy column name", None, CellCommand::CopyColumn))
        .item(cell(
            "Copy column as IN (...)",
            Some(LucideIcon::ListFilter),
            CellCommand::CopyColumnInList,
        ))
        .item(cell(
            "Ask NexQL Bot about this row",
            Some(LucideIcon::Bot),
            CellCommand::AskBot,
        ))
        .item(cell(
            "Open in value panel",
            Some(LucideIcon::PanelRight),
            CellCommand::ShowValue,
        ))
        .separator()
        .item(cell(
            "Filter: rows with this value",
            Some(LucideIcon::Funnel),
            CellCommand::FilterEqual,
        ))
        .item(cell(
            "Filter: rows without this value",
            Some(LucideIcon::FunnelX),
            CellCommand::FilterOther,
        ));
    let column = |label: &str, icon, command| cell(label, icon, CellCommand::Column(command));
    menu = menu.separator();
    if shown > 1 {
        menu = menu.item(column(
            "Hide column",
            Some(LucideIcon::EyeOff),
            ColumnCommand::Hide,
        ));
    }
    menu = menu.item(if pinned {
        column(
            "Unpin column",
            Some(LucideIcon::PinOff),
            ColumnCommand::Unpin,
        )
    } else {
        column(
            "Pin column to the left",
            Some(LucideIcon::Pin),
            ColumnCommand::Pin,
        )
    });
    if !hidden.is_empty() {
        let weak = weak.clone();
        menu = menu.submenu_with_icon(
            Some(LucideIcon::Eye.into()),
            "Show column",
            window,
            cx,
            move |menu, _, _| {
                let entry = |label: &str, command| {
                    let command = CellCommand::Column(command);
                    entry(&weak, label, None, MenuCommand::Cell(row, col, command))
                };
                let mut menu = menu
                    .scrollable(true)
                    .max_h(zpx(360.))
                    .item(entry("All columns", ColumnCommand::ShowAll))
                    .separator();
                for (source, name) in &hidden {
                    menu = menu.item(entry(name, ColumnCommand::Show(*source)));
                }
                menu
            },
        );
    }
    menu = menu
        .item(column(
            "Auto-fit column width",
            Some(LucideIcon::MoveHorizontal),
            ColumnCommand::AutoFit,
        ))
        .item(column(
            "Auto-fit all columns",
            Some(LucideIcon::Columns3),
            ColumnCommand::AutoFitAll,
        ));
    if changed {
        menu = menu.item(column("Reset columns", None, ColumnCommand::Reset));
    }
    let (referenced, referencing): (Vec<_>, Vec<_>) = links
        .into_iter()
        .partition(|link| link.direction == LinkDirection::Referenced);
    if !referenced.is_empty() || !referencing.is_empty() {
        menu = menu.separator();
    }
    for link in &referenced {
        // A column can belong to more than one foreign key.
        let label = if referenced.len() == 1 {
            "Go to referenced row".to_string()
        } else {
            format!("Go to referenced row in {}", link.label)
        };
        menu = menu.item(cell(
            &label,
            Some(LucideIcon::ArrowUpRight),
            CellCommand::FollowKey(link.index),
        ));
    }
    if !referencing.is_empty() {
        let weak = weak.clone();
        menu = menu.submenu_with_icon(
            Some(LucideIcon::ListTree.into()),
            "Show rows that reference this",
            window,
            cx,
            move |menu, _, _| {
                let mut menu = menu.scrollable(true).max_h(zpx(360.));
                for link in &referencing {
                    menu = menu.item(entry(
                        &weak,
                        &link.label,
                        None,
                        MenuCommand::Cell(row, col, CellCommand::FollowKey(link.index)),
                    ));
                }
                menu
            },
        );
    }
    if editable {
        menu = menu.separator();
        if settable && changeable {
            menu = menu
                .item(cell(
                    "Edit value",
                    Some(LucideIcon::Pencil),
                    CellCommand::Edit,
                ))
                .item(cell("Set NULL", None, CellCommand::SetNull));
        }
        if settable && is_new {
            menu = menu.item(cell("Use the default", None, CellCommand::UseDefault));
        }
        menu = menu
            .item(cell(
                "Add row",
                Some(LucideIcon::ListPlus),
                CellCommand::AddRow,
            ))
            .item(cell(
                "Duplicate row",
                Some(LucideIcon::CopyPlus),
                CellCommand::DuplicateRow,
            ));
        if changeable {
            let label = if is_new {
                "Remove new row"
            } else {
                "Delete row"
            };
            menu = menu.item(cell(label, Some(LucideIcon::Trash), CellCommand::DeleteRow).danger());
        }
    }
    menu.separator().item(if result_pinned {
        cell(
            "Unpin result",
            Some(LucideIcon::PinOff),
            CellCommand::PinResult,
        )
    } else {
        cell("Pin result", Some(LucideIcon::Pin), CellCommand::PinResult)
    })
}

impl NexqlDesktopApp {
    /// Runs an entry of a result cell's right-click menu.
    pub(super) fn run_cell_command(
        &mut self,
        row: usize,
        col: usize,
        command: CellCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::row_text;
        let (sql, columns, values) = {
            let row_ref = self.ws.pane.table.read(cx).delegate().row_ref(row);
            let new_row = matches!(row_ref, Some(RowRef::New(_)));
            let source = match row_ref {
                Some(RowRef::Result(source)) => Some(source),
                _ => None,
            };
            let delegate = self.ws.pane.table.read(cx).delegate();
            let Some(set) = delegate.active() else {
                return;
            };
            let columns: Vec<(String, String)> = set
                .schema
                .iter()
                .map(|c| (c.name.clone(), c.pg_type.clone()))
                .collect();
            let values: Vec<Option<String>> = (0..columns.len())
                .map(|c| {
                    if new_row {
                        self.ws.cell_value(row, c, cx).flatten()
                    } else {
                        source
                            .and_then(|source| delegate.value(source, c))
                            .flatten()
                    }
                })
                .collect();
            (set.sql.clone(), columns, values)
        };
        let Some((name, pg_type)) = columns.get(col).cloned() else {
            return;
        };
        let value = values.get(col).cloned().flatten();
        let copy = |this: &mut Self, text: String, what: &str, cx: &mut Context<Self>| {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
            this.log(format!("Copied {what}"));
        };
        match command {
            CellCommand::CopyCells => self.copy_grid_block(false, cx),
            CellCommand::CopyCellsWithNames => self.copy_grid_block(true, cx),
            CellCommand::CopyValue => copy(self, value.unwrap_or_default(), "the value", cx),
            CellCommand::CopyRow | CellCommand::CopyJson => {
                let wanted = self.columns_to_write(None, columns.len(), cx);
                let values: Vec<_> = wanted.iter().map(|&c| values[c].clone()).collect();
                if command == CellCommand::CopyRow {
                    copy(self, row_text::row_tsv(&values), "the row", cx);
                } else {
                    let columns: Vec<_> = wanted.iter().map(|&c| columns[c].clone()).collect();
                    let text = row_text::row_json(&columns, &values);
                    copy(self, text, "the row as JSON", cx);
                }
            }
            CellCommand::CopyInsert => {
                let wanted = self.columns_to_write(None, columns.len(), cx);
                let Some(target) = &self.ws.pane.edit_target else {
                    return;
                };
                let (cols, vals): (Vec<_>, Vec<_>) = target
                    .columns
                    .iter()
                    .filter(|(i, _)| wanted.contains(i))
                    .filter_map(|(&i, table_col)| {
                        let ty = columns.get(i)?.1.clone();
                        Some(((table_col.clone(), ty), values.get(i).cloned().flatten()))
                    })
                    .unzip();
                let text = row_text::row_insert(&target.table_ref, &cols, &vals);
                copy(self, text, "the row as INSERT", cx);
            }
            CellCommand::CopyColumn => copy(self, name, "the column name", cx),
            CellCommand::CopyColumnInList => {
                let mut seen = std::collections::BTreeSet::new();
                let mut vals = Vec::new();
                let delegate = self.ws.pane.table.read(cx).delegate();
                let total = delegate.total_rows();
                for r in 0..total {
                    if let Some(src) = delegate.source_row(r)
                        && let Some(Some(v)) = delegate.value(src, col)
                        && seen.insert(v.clone())
                    {
                        vals.push(v);
                        if vals.len() >= 1000 {
                            break;
                        }
                    }
                }
                if let Some(formatted) = crate::editor_ops::format_as_sql_in_list(&vals.join("\n"))
                {
                    let n = vals.len();
                    let note = self.cut_note(cx);
                    copy(
                        self,
                        formatted,
                        &format!("{n} values as IN (...){note}"),
                        cx,
                    );
                } else {
                    self.warn("No non-null values in this column to copy.", cx);
                }
            }
            CellCommand::AskBot => {
                let wanted = self.columns_to_write(None, columns.len(), cx);
                let col_meta: Vec<_> = wanted.iter().map(|&c| columns[c].clone()).collect();
                let row_vals: Vec<_> = wanted.iter().map(|&c| values[c].clone()).collect();
                let json = row_text::row_json(&col_meta, &row_vals);
                let label = format!("row-{}", row + 1);
                self.ai_drawer_open = true;
                self.ai.mentions.retain(|m| m.label != label);
                self.ai.mentions.push(nexql_ai::agent::ContextItem {
                    kind: "row".into(),
                    label: label.clone(),
                    content: json,
                });
                let prompt = self.ai.prompt_input.read(cx).value().to_string();
                if !nexql_ai::agent::referenced(&prompt, std::slice::from_ref(&label))
                    .contains(&&label)
                {
                    let lead = if prompt
                        .chars()
                        .next_back()
                        .is_some_and(|c| !c.is_whitespace())
                    {
                        " "
                    } else {
                        ""
                    };
                    self.ai.prompt_input.update(cx, |input, cx| {
                        input.insert(format!("{lead}@{label} "), window, cx);
                        input.focus(window, cx);
                    });
                }
                cx.notify();
            }
            CellCommand::PinResult => {
                let index = self.ws.pane.table.read(cx).delegate().active_index();
                self.toggle_result_pin(index, cx);
            }
            CellCommand::ShowValue => {
                self.ws
                    .pane
                    .table
                    .update(cx, |table, cx| select_source_cell(table, row, col, cx));
                self.select_cell(row, col, false, window, cx);
                self.show_value_panel(cx);
            }
            CellCommand::FilterEqual | CellCommand::FilterOther => {
                let keep = command == CellCommand::FilterEqual;
                let text = row_text::filter_sql(&sql, &name, &pg_type, value.as_deref(), keep);
                self.open_script_tab(format!("{name}_filter.sql"), text, window, cx);
            }
            CellCommand::Column(command) => self.run_column_command(col, command, cx),
            CellCommand::AddRow => self.add_new_row(cx),
            CellCommand::FollowKey(index) => self.follow_key_link(row, col, index, window, cx),
            CellCommand::DeleteRow if self.ws.new_row_index(row, cx).is_some() => {
                self.ws.pane.selected_cell = Some((row, col));
                self.toggle_delete_selected_row(cx);
            }
            CellCommand::DuplicateRow => {
                self.ws.pane.selected_cell = Some((row, col));
                self.duplicate_selected_row(cx);
            }
            CellCommand::UseDefault => {
                self.ws.pane.selected_cell = Some((row, col));
                self.use_default_for_selected_cell(cx);
            }
            CellCommand::Edit | CellCommand::SetNull | CellCommand::DeleteRow => {
                self.ws
                    .pane
                    .table
                    .update(cx, |table, cx| select_source_cell(table, row, col, cx));
                self.select_cell(row, col, command == CellCommand::Edit, window, cx);
                match command {
                    CellCommand::SetNull => self.stage_selected_cell(true, cx),
                    CellCommand::DeleteRow => self.toggle_delete_selected_row(cx),
                    _ => {}
                }
            }
        }
    }
}

/// The menu for one history entry.
pub(super) fn history_menu(
    weak: Weak,
    sql: String,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        let item = |label: &str, icon: LucideIcon, command: HistoryCommand| {
            entry(
                &weak,
                label,
                Some(icon),
                MenuCommand::History(sql.clone(), command),
            )
        };
        menu.min_w(zpx(200.))
            .item(item(
                "Open in a new tab",
                LucideIcon::SquarePen,
                HistoryCommand::Open,
            ))
            .item(item("Run again", LucideIcon::Play, HistoryCommand::Run))
            .item(item(
                "Explain",
                LucideIcon::ListTree,
                HistoryCommand::Explain,
            ))
            .separator()
            .item(item("Copy SQL", LucideIcon::Copy, HistoryCommand::Copy))
    }
}

/// The menu for one server session in Activity or Locks.
pub(super) fn session_menu(
    weak: Weak,
    pid: i32,
    blocked: bool,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        let item = |label: &str, icon: Option<LucideIcon>, command: SessionCommand| {
            entry(&weak, label, icon, MenuCommand::Session(pid, command))
        };
        let mut menu = menu
            .min_w(zpx(210.))
            .item(item(
                "Open query in a tab",
                Some(LucideIcon::SquarePen),
                SessionCommand::OpenQuery,
            ))
            .item(item(
                "Copy query",
                Some(LucideIcon::Copy),
                SessionCommand::CopyQuery,
            ))
            .item(item("Copy process id", None, SessionCommand::CopyPid));
        if blocked {
            menu = menu.item(item(
                "Go to the blocking session",
                Some(LucideIcon::Link),
                SessionCommand::GoToBlocker,
            ));
        }
        menu.separator()
            .item(item(
                "Cancel query",
                Some(LucideIcon::CircleStop),
                SessionCommand::Cancel,
            ))
            .item(
                item(
                    "Terminate session",
                    Some(LucideIcon::Power),
                    SessionCommand::Terminate,
                )
                .danger(),
            )
    }
}

/// The menu on the Roles group.
pub(super) fn roles_group_menu(
    weak: Weak,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        menu.min_w(zpx(200.))
            .item(entry(
                &weak,
                "Create role…",
                Some(LucideIcon::UserPlus),
                MenuCommand::Dialog(DialogKind::CreateRole, String::new(), String::new()),
            ))
            .item(entry(
                &weak,
                "Refresh",
                Some(LucideIcon::RefreshCw),
                MenuCommand::RefreshServer(ServerGroup::Roles),
            ))
    }
}

/// The menu for one role.
pub(super) fn role_menu(
    weak: Weak,
    role: String,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        let item = |s: RoleScript| {
            let e = entry(&weak, s.label(), None, MenuCommand::Role(role.clone(), s));
            if s.destructive() { e.danger() } else { e }
        };
        let mut menu = menu.min_w(zpx(220.));
        for s in RoleScript::ALL.into_iter().filter(|s| s.is_report()) {
            menu = menu.item(item(s));
        }
        menu = menu.separator();
        for s in RoleScript::ALL
            .into_iter()
            .filter(|s| !s.is_report() && !s.destructive())
        {
            menu = menu.item(item(s));
        }
        menu.separator()
            .item(entry(
                &weak,
                "Copy name",
                Some(LucideIcon::Copy),
                MenuCommand::Copy(role.clone()),
            ))
            .separator()
            .item(item(RoleScript::Drop))
    }
}

/// The menu on the Extensions group.
pub(super) fn extensions_group_menu(
    weak: Weak,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        menu.min_w(zpx(200.))
            .item(entry(
                &weak,
                "Create extension…",
                Some(LucideIcon::Plus),
                MenuCommand::Dialog(DialogKind::CreateExtension, String::new(), String::new()),
            ))
            .separator()
            .item(entry(
                &weak,
                "Refresh",
                Some(LucideIcon::RefreshCw),
                MenuCommand::RefreshServer(ServerGroup::Extensions),
            ))
    }
}

/// The menu for one extension, installed or available.
pub(super) fn extension_menu(
    weak: Weak,
    extension: String,
    installed: bool,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        let mut menu = menu.min_w(zpx(220.));
        if installed {
            menu = menu
                .item(entry(
                    &weak,
                    "Update extension…",
                    Some(LucideIcon::Pencil),
                    MenuCommand::Dialog(
                        DialogKind::UpdateExtension,
                        String::new(),
                        extension.clone(),
                    ),
                ))
                .item(
                    entry(
                        &weak,
                        "Drop extension…",
                        Some(LucideIcon::Trash),
                        MenuCommand::Dialog(
                            DialogKind::DropExtension,
                            String::new(),
                            extension.clone(),
                        ),
                    )
                    .danger(),
                )
                .item(entry(
                    &weak,
                    "Dependencies",
                    Some(LucideIcon::Workflow),
                    MenuCommand::Dependencies(
                        catalog::DependencyTarget::Extension(extension.clone()),
                        format!("extension {extension}"),
                    ),
                ))
                .separator();
        } else {
            menu = menu
                .item(entry(
                    &weak,
                    "Create extension…",
                    Some(LucideIcon::Plus),
                    MenuCommand::Dialog(
                        DialogKind::CreateExtension,
                        String::new(),
                        extension.clone(),
                    ),
                ))
                .separator();
        }
        let mut separated = false;
        for s in ExtensionScript::ALL
            .into_iter()
            .filter(|s| s.applies(installed))
        {
            if s.destructive() && !separated {
                menu = menu.separator();
                separated = true;
            }
            let e = entry(
                &weak,
                s.label(),
                None,
                MenuCommand::Extension(extension.clone(), s),
            );
            menu = menu.item(if s.destructive() { e.danger() } else { e });
        }
        menu
    }
}

/// The menu on the Types group.
pub(super) fn types_group_menu(
    weak: Weak,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    use catalog::TypeKind;
    move |menu, _window, _cx| {
        let mut menu = menu.min_w(zpx(200.));
        for (label, kind) in [
            ("New enum type", TypeKind::Enum),
            ("New domain", TypeKind::Domain),
            ("New composite type", TypeKind::Composite),
            ("New range type", TypeKind::Range),
        ] {
            menu = menu.item(entry(
                &weak,
                label,
                Some(LucideIcon::Plus),
                MenuCommand::NewType(kind),
            ));
        }
        menu.separator().item(entry(
            &weak,
            "Refresh",
            Some(LucideIcon::RefreshCw),
            MenuCommand::RefreshServer(ServerGroup::Types),
        ))
    }
}

/// The menu for one user-defined type.
pub(super) fn type_menu(
    weak: Weak,
    info: catalog::TypeInfo,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        let mut menu = menu.min_w(zpx(220.)).item(entry(
            &weak,
            "Dependencies",
            Some(LucideIcon::Workflow),
            MenuCommand::Dependencies(
                catalog::DependencyTarget::Type {
                    schema: info.schema.clone(),
                    name: info.name.clone(),
                },
                format!("{}.{}", info.schema, info.name),
            ),
        ));
        if info.kind == catalog::TypeKind::Domain {
            menu = menu
                .item(entry(
                    &weak,
                    "Alter domain…",
                    Some(LucideIcon::Pencil),
                    MenuCommand::AlterDomain(info.clone()),
                ))
                .separator();
        }
        let mut separated = false;
        for s in TypeScript::ALL.into_iter().filter(|s| s.applies(info.kind)) {
            if s.destructive() && !separated {
                menu = menu
                    .separator()
                    .item(entry(
                        &weak,
                        "Copy name",
                        Some(LucideIcon::Copy),
                        MenuCommand::Copy(format!(
                            "{}.{}",
                            crate::ddl::ident(&info.schema),
                            crate::ddl::ident(&info.name)
                        )),
                    ))
                    .separator();
                separated = true;
            }
            let e = entry(&weak, s.label(), None, MenuCommand::Type(info.clone(), s));
            menu = menu.item(if s.destructive() { e.danger() } else { e });
        }
        menu
    }
}

/// The menu on the Databases group.
pub(super) fn databases_group_menu(
    weak: Weak,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        menu.min_w(zpx(200.))
            .item(entry(
                &weak,
                "Create database…",
                Some(LucideIcon::Plus),
                MenuCommand::Dialog(DialogKind::CreateDatabase, String::new(), String::new()),
            ))
            .item(entry(
                &weak,
                "Refresh",
                Some(LucideIcon::RefreshCw),
                MenuCommand::RefreshServer(ServerGroup::Databases),
            ))
    }
}

/// The menu for one database of the server.
pub(super) fn server_database_menu(
    weak: Weak,
    info: catalog::DatabaseInfo,
    current: bool,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        let name = info.name.clone();
        let item = |s: ServerDatabaseScript| {
            let e = entry(
                &weak,
                s.label(),
                None,
                MenuCommand::ServerDatabase(name.clone(), s),
            );
            if s.destructive() { e.danger() } else { e }
        };
        let mut menu = menu.min_w(zpx(230.));
        if !current && info.allow_connections {
            menu = menu.item(entry(
                &weak,
                "Connect to it",
                Some(LucideIcon::Plug),
                MenuCommand::SwitchDatabase(name.clone()),
            ));
        }
        if info.allow_connections {
            menu = menu
                .item(entry(
                    &weak,
                    "New SQL file",
                    Some(LucideIcon::FileCode),
                    MenuCommand::DatabaseTool(name.clone(), DatabaseTool::SqlFile),
                ))
                .item(entry(
                    &weak,
                    "New SQL notebook",
                    Some(LucideIcon::NotebookPen),
                    MenuCommand::DatabaseTool(name.clone(), DatabaseTool::Notebook),
                ))
                .item(entry(
                    &weak,
                    "Open psql",
                    Some(LucideIcon::Terminal),
                    MenuCommand::DatabaseTool(name.clone(), DatabaseTool::Psql),
                ))
                .separator();
        }
        menu = menu.item(entry(
            &weak,
            "Alter…",
            Some(LucideIcon::Pencil),
            MenuCommand::Dialog(DialogKind::AlterDatabase, String::new(), name.clone()),
        ));
        menu = menu.separator();
        for s in ServerDatabaseScript::ALL
            .into_iter()
            .filter(|s| s.is_report())
        {
            menu = menu.item(item(s));
        }
        menu = menu.separator();
        for s in ServerDatabaseScript::ALL
            .into_iter()
            .filter(|s| !s.is_report() && !s.destructive() && s.applies(info.allow_connections))
        {
            menu = menu.item(item(s));
        }
        menu = menu.separator().item(entry(
            &weak,
            "Copy name",
            Some(LucideIcon::Copy),
            MenuCommand::Copy(name.clone()),
        ));
        menu = menu.separator();
        for s in ServerDatabaseScript::ALL
            .into_iter()
            .filter(|s| s.destructive())
        {
            menu = menu.item(item(s));
        }
        menu
    }
}

/// The menu for one server setting.
pub(super) fn setting_menu(
    weak: Weak,
    setting: crate::server_config::Setting,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    use crate::server_config::ConfigScript;
    move |menu, _window, _cx| {
        let name = setting.name.clone();
        let mut menu = menu.min_w(zpx(230.));
        for which in ConfigScript::ALL {
            if !which.applies_to(&setting) {
                continue;
            }
            let icon = match which {
                ConfigScript::AlterSystem => Some(LucideIcon::Pencil),
                ConfigScript::SetDatabase => Some(LucideIcon::Database),
                ConfigScript::SetRole => Some(LucideIcon::UserRound),
                _ => None,
            };
            menu = menu.item(entry(
                &weak,
                which.label(),
                icon,
                MenuCommand::Config(name.clone(), which),
            ));
            if which == ConfigScript::ResetSystem {
                menu = menu.separator();
            }
        }
        menu.separator()
            .item(entry(
                &weak,
                "Copy name",
                Some(LucideIcon::Copy),
                MenuCommand::Copy(name.clone()),
            ))
            .item(entry(
                &weak,
                "Copy value",
                None,
                MenuCommand::Copy(setting.value.clone()),
            ))
            .separator()
            .item(entry(
                &weak,
                "Reload configuration",
                Some(LucideIcon::RefreshCw),
                MenuCommand::ReloadConfig,
            ))
    }
}

/// The menu on a group of server objects: a template for each kind, and
/// Refresh.
pub(super) fn server_objects_group_menu(
    weak: Weak,
    group: ServerGroup,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        let mut menu = menu.min_w(zpx(220.));
        for kind in group.object_kinds() {
            menu = menu.item(entry(
                &weak,
                &format!("New {}…", kind.label()),
                Some(LucideIcon::Plus),
                MenuCommand::NewServerObject(*kind),
            ));
        }
        menu.separator().item(entry(
            &weak,
            "Refresh",
            Some(LucideIcon::RefreshCw),
            MenuCommand::RefreshServer(group),
        ))
    }
}

/// The menu for one tablespace, publication, subscription, wrapper,
/// foreign server, user mapping or event trigger.
pub(super) fn server_object_menu(
    weak: Weak,
    object: catalog::ServerObject,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    use crate::server_objects::ServerObjectScript;
    move |menu, _window, _cx| {
        let mut menu = menu.min_w(zpx(220.));
        if object.kind == catalog::ServerObjectKind::ForeignServer {
            menu = menu
                .item(entry(
                    &weak,
                    "Create user mapping…",
                    Some(LucideIcon::KeyRound),
                    MenuCommand::Dialog(
                        DialogKind::CreateUserMapping,
                        String::new(),
                        object.name.clone(),
                    ),
                ))
                .item(entry(
                    &weak,
                    "Create foreign table…",
                    Some(LucideIcon::TableProperties),
                    MenuCommand::Dialog(
                        DialogKind::CreateForeignTable,
                        "public".into(),
                        object.name.clone(),
                    ),
                ))
                .separator();
        }
        let mut separated = false;
        for s in ServerObjectScript::ALL
            .into_iter()
            .filter(|s| s.applies(&object))
        {
            if s.destructive() && !separated {
                menu = menu
                    .separator()
                    .item(entry(
                        &weak,
                        "Copy name",
                        Some(LucideIcon::Copy),
                        MenuCommand::Copy(crate::ddl::ident(&object.name)),
                    ))
                    .separator();
                separated = true;
            }
            let icon = match s {
                ServerObjectScript::Create => Some(LucideIcon::FileCode),
                ServerObjectScript::Rename | ServerObjectScript::AlterOptions => {
                    Some(LucideIcon::Pencil)
                }
                _ => None,
            };
            let e = entry(
                &weak,
                s.label(),
                icon,
                MenuCommand::ServerObject(object.clone(), s),
            );
            menu = menu.item(if s.destructive() { e.danger() } else { e });
        }
        if !separated {
            menu = menu.separator().item(entry(
                &weak,
                "Copy name",
                Some(LucideIcon::Copy),
                MenuCommand::Copy(crate::ddl::ident(&object.name)),
            ));
        }
        menu
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::RefCell;

    thread_local! {
        /// Labels of the entries built on this thread: `PopupMenu` does not
        /// show its items.
        pub(in crate::app) static ENTRIES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }
}
