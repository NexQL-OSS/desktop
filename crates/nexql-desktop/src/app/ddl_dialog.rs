//! Guided create/alter dialogs. Each one collects plain values, shows the SQL
//! that `crate::ddl` builds from them, and hands that SQL to a new editor tab.
//! Running it is the editor's ordinary Run, so the access mode, the shared
//! policy and the audit log apply exactly as for typed SQL.

use crate::access::{Control as _, FollowsFocus as _, Role};
use crate::kit::zpx;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::input::Escape as InputEscape;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, h_flex,
    input::{Editor, EditorState, Input, InputState},
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, relative,
};
use nexql_policy::AccessMode;

use super::bot_marks::BotSurface;
use super::query::Origin;
use super::toast::BlockedRun;
use super::ui::{Btn, RADIUS, TITLE_BAR_H, TextScale as _};
use super::{NexqlDesktopApp, RailSection};
use crate::copy_options::{self, CopyFormat, CopyOptions};
use crate::ddl::{
    self, AlterAction, ArgMode, ColumnSpec, FkAction, ForeignKeySpec, FunctionArg,
    FunctionLanguage, FunctionReturns, IndexColumn, IndexMethod, ReturnColumn, SequenceType,
    Volatility,
};
use crate::ddl_access::{self, GrantObject, PolicyCommand, TriggerEvent, TriggerTiming};
use crate::profiles::mode_label;
use crate::row_filter::{self, RowFilter};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DialogKind {
    CreateTable,
    AlterTable,
    CreateIndex,
    CreateView,
    CreateSchema,
    AlterSchema,
    CreateSequence,
    AlterSequence,
    CreateFunction,
    CreateProcedure,
    CreateType,
    CreateRole,
    CreateTrigger,
    Grant,
    CreatePolicy,
    CreateDatabase,
    AlterDatabase,
    AlterColumn,
    ExportData,
    ImportData,
    FilterRows,
    CreateDomain,
    AlterDomain,
    CreateRule,
    CreateEventTrigger,
    CreateExtension,
    UpdateExtension,
    DropExtension,
    CreateServer,
    CreateUserMapping,
    CreateForeignTable,
}

impl DialogKind {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::CreateTable => "Create table",
            Self::AlterTable => "Alter table",
            Self::CreateIndex => "Create index",
            Self::CreateView => "Create view",
            Self::CreateSchema => "Create schema",
            Self::AlterSchema => "Alter schema",
            Self::CreateSequence => "Create sequence",
            Self::AlterSequence => "Alter sequence",
            Self::CreateFunction => "Create function",
            Self::CreateProcedure => "Create procedure",
            Self::CreateType => "Create type",
            Self::CreateRole => "Create role",
            Self::CreateTrigger => "Create trigger",
            Self::Grant => "Grant or revoke privileges",
            Self::CreatePolicy => "Create row security policy",
            Self::CreateDatabase => "Create database",
            Self::AlterDatabase => "Alter database",
            Self::AlterColumn => "Alter column",
            Self::ExportData => "Export data",
            Self::ImportData => "Import data",
            Self::FilterRows => "View filtered rows",
            Self::CreateDomain => "Create domain",
            Self::AlterDomain => "Alter domain",
            Self::CreateRule => "Create rule",
            Self::CreateEventTrigger => "Create event trigger",
            Self::CreateExtension => "Create extension",
            Self::UpdateExtension => "Update extension",
            Self::DropExtension => "Drop extension",
            Self::CreateServer => "Create foreign server",
            Self::CreateUserMapping => "Create user mapping",
            Self::CreateForeignTable => "Create foreign table",
        }
    }

    fn tab_title(self) -> &'static str {
        match self {
            Self::CreateTable => "create_table.sql",
            Self::AlterTable => "alter_table.sql",
            Self::CreateIndex => "create_index.sql",
            Self::CreateView => "create_view.sql",
            Self::CreateSchema => "create_schema.sql",
            Self::AlterSchema => "alter_schema.sql",
            Self::CreateSequence => "create_sequence.sql",
            Self::AlterSequence => "alter_sequence.sql",
            Self::CreateFunction => "create_function.sql",
            Self::CreateProcedure => "create_procedure.sql",
            Self::CreateType => "create_type.sql",
            Self::CreateRole => "create_role.sql",
            Self::CreateTrigger => "create_trigger.sql",
            Self::Grant => "grant.sql",
            Self::CreatePolicy => "create_policy.sql",
            Self::CreateDatabase => "create_database.sql",
            Self::AlterDatabase => "alter_database.sql",
            Self::AlterColumn => "alter_column.sql",
            Self::ExportData => "export.sql",
            Self::ImportData => "import.sql",
            Self::FilterRows => "filtered_rows.sql",
            Self::CreateDomain => "create_domain.sql",
            Self::AlterDomain => "alter_domain.sql",
            Self::CreateRule => "create_rule.sql",
            Self::CreateEventTrigger => "create_event_trigger.sql",
            Self::CreateExtension => "create_extension.sql",
            Self::UpdateExtension => "update_extension.sql",
            Self::DropExtension => "drop_extension.sql",
            Self::CreateServer => "create_server.sql",
            Self::CreateUserMapping => "create_user_mapping.sql",
            Self::CreateForeignTable => "create_foreign_table.sql",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AlterKind {
    AddColumn,
    DropColumn,
    RenameColumn,
    ChangeType,
    SetNotNull,
    DropNotNull,
    SetDefault,
    DropDefault,
    AddForeignKey,
    RenameTable,
}

impl AlterKind {
    const ALL: [AlterKind; 10] = [
        Self::AddColumn,
        Self::DropColumn,
        Self::RenameColumn,
        Self::ChangeType,
        Self::SetNotNull,
        Self::DropNotNull,
        Self::SetDefault,
        Self::DropDefault,
        Self::AddForeignKey,
        Self::RenameTable,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::AddColumn => "Add column",
            Self::DropColumn => "Drop column",
            Self::RenameColumn => "Rename column",
            Self::ChangeType => "Change type",
            Self::SetNotNull => "Set NOT NULL",
            Self::DropNotNull => "Drop NOT NULL",
            Self::SetDefault => "Set default",
            Self::DropDefault => "Drop default",
            Self::AddForeignKey => "Add foreign key",
            Self::RenameTable => "Rename table",
        }
    }

    /// Placeholders for the three text fields; `None` hides a field.
    fn fields(self) -> [Option<&'static str>; 3] {
        match self {
            Self::AddColumn => [Some("column"), Some("type, e.g. text"), Some("default")],
            Self::DropColumn | Self::SetNotNull | Self::DropNotNull | Self::DropDefault => {
                [Some("column"), None, None]
            }
            Self::RenameColumn => [Some("column"), Some("new name"), None],
            Self::ChangeType => [Some("column"), Some("new type"), Some("USING (optional)")],
            Self::SetDefault => [Some("column"), Some("default expression"), None],
            Self::AddForeignKey => [
                Some("columns"),
                Some("references schema.table"),
                Some("referenced columns (optional)"),
            ],
            Self::RenameTable => [Some("new table name"), None, None],
        }
    }

    /// Label of the toggle, if this change has one.
    fn flag(self) -> Option<&'static str> {
        match self {
            Self::AddColumn => Some("NULL"),
            Self::DropColumn => Some("CASCADE"),
            _ => None,
        }
    }
}

struct ColumnRow {
    name: Entity<InputState>,
    data_type: Entity<InputState>,
    default: Entity<InputState>,
    nullable: bool,
    primary_key: bool,
    identity: bool,
}

struct FkRow {
    columns: Entity<InputState>,
    ref_table: Entity<InputState>,
    ref_columns: Entity<InputState>,
    on_delete: FkAction,
    on_update: FkAction,
}

struct AlterRow {
    kind: AlterKind,
    inputs: [Entity<InputState>; 3],
    flag: bool,
}

struct ArgRow {
    mode: ArgMode,
    name: Entity<InputState>,
    data_type: Entity<InputState>,
    default: Entity<InputState>,
}

struct ReturnRow {
    name: Entity<InputState>,
    data_type: Entity<InputState>,
}

/// Sequence fields; the alter dialog uses `increment`, `restart_with` and
/// `owned_by`.
struct SequenceFields {
    data_type: SequenceType,
    start: Entity<InputState>,
    increment: Entity<InputState>,
    min_value: Entity<InputState>,
    max_value: Entity<InputState>,
    cache: Entity<InputState>,
    owned_by: Entity<InputState>,
    restart_with: Entity<InputState>,
    cycle: bool,
    restart: bool,
}

struct FunctionFields {
    args: Vec<ArgRow>,
    returns_table: bool,
    return_type: Entity<InputState>,
    return_columns: Vec<ReturnRow>,
    language: FunctionLanguage,
    volatility: Volatility,
    strict: bool,
    security_definer: bool,
    body: Entity<EditorState>,
}

/// What a `CREATE TYPE` makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TypeShape {
    Enum,
    Composite,
    Range,
}

impl TypeShape {
    const ALL: [TypeShape; 3] = [Self::Enum, Self::Composite, Self::Range];

    fn label(self) -> &'static str {
        match self {
            Self::Enum => "ENUM",
            Self::Composite => "COMPOSITE",
            Self::Range => "RANGE",
        }
    }
}

/// Fields of the create type dialog. A composite type's attributes are the
/// rows of `FunctionFields::args` (name and type).
struct TypeFields {
    shape: TypeShape,
    /// Enum labels, separated by commas.
    labels: Entity<InputState>,
    subtype: Entity<InputState>,
}

/// Fields of the role, trigger, grant and policy dialogs.
struct AccessFields {
    // Role.
    login: bool,
    superuser: bool,
    create_db: bool,
    create_role: bool,
    inherit: bool,
    replication: bool,
    bypass_rls: bool,
    connection_limit: Entity<InputState>,
    valid_until: Entity<InputState>,
    /// Role memberships, or a policy's roles, or grantees.
    roles: Entity<InputState>,
    comment: Entity<InputState>,
    // Trigger.
    timing: TriggerTiming,
    events: Vec<TriggerEvent>,
    update_columns: Entity<InputState>,
    for_each_row: bool,
    /// A trigger's WHEN, or a policy's USING.
    condition: Entity<InputState>,
    function: Entity<InputState>,
    arguments: Entity<InputState>,
    // Grant.
    object: GrantObject,
    privileges: Vec<&'static str>,
    with_grant_option: bool,
    revoke: bool,
    // Policy.
    restrictive: bool,
    command: PolicyCommand,
    with_check: Entity<InputState>,
    enable_rls: bool,
}

/// Fields of the alter column dialog, and what the column is now.
struct ColumnFields {
    before: ddl::ColumnState,
    rename_to: Entity<InputState>,
    data_type: Entity<InputState>,
    using: Entity<InputState>,
    default: Entity<InputState>,
    comment: Entity<InputState>,
    not_null: bool,
}

/// Fields of the import and export dialog.
struct CopyFields {
    object: Option<nexql_desktop_engine::DbObject>,
    format: CopyFormat,
    header: bool,
    delimiter: Entity<InputState>,
    quote: Entity<InputState>,
    escape: Entity<InputState>,
    null: Entity<InputState>,
    encoding: Entity<InputState>,
    filter: Entity<InputState>,
    /// Every column of the table, and whether it is picked.
    columns: Vec<(String, bool)>,
    /// Filtered rows: sort columns in order, `true` for descending.
    order: Vec<(String, bool)>,
    /// Filtered rows: the row limit.
    limit: Entity<InputState>,
    /// Structured import (Excel / JSON): picked file, preview, and column mapping.
    import_path: Option<std::path::PathBuf>,
    import_sheet: Option<String>,
    import_preview: Option<crate::file_import::FilePreview>,
    import_mappings: Vec<crate::file_import::ColumnMapping>,
    import_error: Option<String>,
}

/// Fields of the create database dialog.
struct DatabaseFields {
    template: Entity<InputState>,
    encoding: Entity<InputState>,
    locale: Entity<InputState>,
    tablespace: Entity<InputState>,
    is_template: bool,
}

const SQL_BODY: &str = "SELECT arg + 1;";
const PLPGSQL_BODY: &str = "BEGIN\n    RETURN arg + 1;\nEND;";
const PLPGSQL_PROCEDURE_BODY: &str = "BEGIN\n    PERFORM arg + 1;\nEND;";

pub(super) struct DdlDialog {
    pub(super) kind: DialogKind,
    pub(super) schema: Entity<InputState>,
    /// Table, index, view or schema name.
    pub(super) name: Entity<InputState>,
    /// Indexed table, or a schema's new name.
    pub(super) target: Entity<InputState>,
    /// Schema owner.
    owner: Entity<InputState>,
    index_columns: Entity<InputState>,
    predicate: Entity<InputState>,
    query: Entity<EditorState>,
    columns: Vec<ColumnRow>,
    foreign_keys: Vec<FkRow>,
    changes: Vec<AlterRow>,
    pub(super) if_not_exists: bool,
    pub(super) or_replace: bool,
    materialized: bool,
    /// A materialized view created `WITH NO DATA`.
    no_data: bool,
    unique: bool,
    concurrently: bool,
    method: IndexMethod,
    sequence: SequenceFields,
    function: FunctionFields,
    type_fields: TypeFields,
    access: AccessFields,
    database: DatabaseFields,
    column: ColumnFields,
    copy: CopyFields,
    pub(super) more: super::ddl_more_dialog::MoreFields,
}

pub(super) fn text_input(
    placeholder: &'static str,
    value: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    let value = value.to_string();
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(value)
    })
}

pub(super) fn value(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().to_string()
}

/// `a, b DESC` into names and sort orders.
pub(super) fn parse_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn index_columns(raw: &str) -> Vec<IndexColumn> {
    parse_list(raw)
        .into_iter()
        .map(|entry| {
            let lower = entry.to_ascii_lowercase();
            if let Some(stripped) = lower.strip_suffix(" desc") {
                IndexColumn {
                    name: entry[..stripped.len()].trim_end().to_string(),
                    descending: true,
                }
            } else if let Some(stripped) = lower.strip_suffix(" asc") {
                IndexColumn {
                    name: entry[..stripped.len()].trim_end().to_string(),
                    descending: false,
                }
            } else {
                IndexColumn {
                    name: entry,
                    descending: false,
                }
            }
        })
        .collect()
}

/// `schema.table` or `table`, split on the first dot.
fn split_qualified(raw: &str) -> (String, String) {
    match raw.trim().split_once('.') {
        Some((schema, table)) => (schema.trim().to_string(), table.trim().to_string()),
        None => (String::new(), raw.trim().to_string()),
    }
}

fn next_fk_action(action: FkAction) -> FkAction {
    let all = FkAction::ALL;
    let at = all.iter().position(|a| *a == action).unwrap_or(0);
    all[(at + 1) % all.len()]
}

fn next_arg_mode(mode: ArgMode) -> ArgMode {
    let all = ArgMode::ALL;
    let at = all.iter().position(|m| *m == mode).unwrap_or(0);
    all[(at + 1) % all.len()]
}

impl DdlDialog {
    pub(super) fn new(
        kind: DialogKind,
        schema: &str,
        object: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let (name, target) = match kind {
            DialogKind::CreateIndex => ("", object),
            DialogKind::CreateFunction => (
                if object.is_empty() {
                    "new_function"
                } else {
                    object
                },
                "",
            ),
            DialogKind::CreateProcedure => (
                if object.is_empty() {
                    "new_procedure"
                } else {
                    object
                },
                "",
            ),
            DialogKind::CreateType => (
                if object.is_empty() {
                    "new_type"
                } else {
                    object
                },
                "",
            ),
            DialogKind::CreateSchema | DialogKind::AlterSchema => (schema, ""),
            DialogKind::CreateTrigger | DialogKind::CreatePolicy | DialogKind::CreateRule => {
                ("", object)
            }
            DialogKind::CreateUserMapping => ("CURRENT_USER", ""),
            DialogKind::CreateForeignTable => ("", ""),
            _ => (object, ""),
        };
        let query = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .default_value("SELECT *\nFROM ")
        });
        let roles_hint = match kind {
            DialogKind::CreateRole => "member of, e.g. pg_read_all_data (optional)",
            DialogKind::Grant => "roles, e.g. analyst, PUBLIC",
            _ => "roles (blank: everyone)",
        };
        let condition_hint = match kind {
            DialogKind::CreatePolicy => "USING: rows it may see, e.g. owner = current_user",
            _ => "WHEN condition (optional), e.g. OLD.* IS DISTINCT FROM NEW.*",
        };
        let access = AccessFields {
            login: true,
            superuser: false,
            create_db: false,
            create_role: false,
            inherit: true,
            replication: false,
            bypass_rls: false,
            connection_limit: text_input("connection limit (default: none)", "", window, cx),
            valid_until: text_input("valid until, e.g. 2027-01-01 (optional)", "", window, cx),
            roles: text_input(roles_hint, "", window, cx),
            comment: text_input("comment (optional)", "", window, cx),
            timing: TriggerTiming::After,
            events: vec![TriggerEvent::Insert, TriggerEvent::Update],
            update_columns: text_input("UPDATE OF columns (optional)", "", window, cx),
            for_each_row: true,
            condition: text_input(condition_hint, "", window, cx),
            function: text_input("function, e.g. audit.log_change", "", window, cx),
            arguments: text_input(
                match kind {
                    DialogKind::Grant => "function arguments, e.g. integer, text",
                    _ => "arguments (optional), e.g. orders, full",
                },
                "",
                window,
                cx,
            ),
            object: GrantObject::Table,
            privileges: vec!["SELECT"],
            with_grant_option: false,
            revoke: false,
            restrictive: false,
            command: PolicyCommand::All,
            with_check: text_input("WITH CHECK: rows it may write (optional)", "", window, cx),
            enable_rls: true,
        };
        let mut dialog = Self {
            access,
            kind,
            schema: text_input("schema", schema, window, cx),
            name: text_input(
                match kind {
                    DialogKind::CreateIndex => "index name (optional)",
                    _ => "name",
                },
                name,
                window,
                cx,
            ),
            target: text_input(
                match kind {
                    DialogKind::AlterSchema
                    | DialogKind::AlterDatabase
                    | DialogKind::AlterDomain => "new name (optional)",
                    DialogKind::CreateView => "default tablespace",
                    _ => "table",
                },
                target,
                window,
                cx,
            ),
            owner: text_input(
                match kind {
                    DialogKind::AlterDatabase => "new owner (optional)",
                    _ => "owner (optional)",
                },
                "",
                window,
                cx,
            ),
            copy: CopyFields {
                object: None,
                format: CopyFormat::Csv,
                header: true,
                delimiter: text_input("delimiter (default: , or tab)", "", window, cx),
                quote: text_input("quote (default: \")", "", window, cx),
                escape: text_input("escape (default: the quote)", "", window, cx),
                null: text_input("NULL as (default: empty, or \\N)", "", window, cx),
                encoding: text_input(
                    "encoding, e.g. UTF8 (default: the client's)",
                    "",
                    window,
                    cx,
                ),
                filter: text_input(
                    if kind == DialogKind::FilterRows {
                        "e.g. status = 'paid' AND created_at > now() - interval '7 days'"
                    } else {
                        "rows to export, e.g. created_at > now() - interval '7 days'"
                    },
                    "",
                    window,
                    cx,
                ),
                columns: Vec::new(),
                order: Vec::new(),
                limit: text_input("every row", row_filter::DEFAULT_LIMIT, window, cx),
                import_path: None,
                import_sheet: None,
                import_preview: None,
                import_mappings: Vec::new(),
                import_error: None,
            },
            column: ColumnFields {
                before: ddl::ColumnState::default(),
                rename_to: text_input("new name (optional)", "", window, cx),
                data_type: text_input("type, e.g. bigint", "", window, cx),
                using: text_input(
                    "USING, when the type changes, e.g. total::numeric",
                    "",
                    window,
                    cx,
                ),
                default: text_input("default (blank: none)", "", window, cx),
                comment: text_input("comment (blank: none)", "", window, cx),
                not_null: false,
            },
            database: DatabaseFields {
                template: text_input("template (default: template1)", "", window, cx),
                encoding: text_input(
                    "encoding, e.g. UTF8 (default: the template's)",
                    "",
                    window,
                    cx,
                ),
                locale: text_input("locale, e.g. en_US.UTF-8 or C (optional)", "", window, cx),
                tablespace: text_input("tablespace (default)", "", window, cx),
                is_template: false,
            },
            index_columns: text_input("columns, e.g. customer_id, created_at DESC", "", window, cx),
            predicate: text_input("WHERE condition (optional)", "", window, cx),
            query,
            columns: Vec::new(),
            foreign_keys: Vec::new(),
            changes: Vec::new(),
            if_not_exists: false,
            or_replace: false,
            materialized: false,
            no_data: false,
            unique: false,
            concurrently: false,
            method: IndexMethod::Btree,
            sequence: SequenceFields {
                data_type: SequenceType::BigInt,
                start: text_input("start (default)", "", window, cx),
                increment: text_input(
                    match kind {
                        DialogKind::AlterSequence => "new increment (optional)",
                        _ => "increment (default 1)",
                    },
                    "",
                    window,
                    cx,
                ),
                min_value: text_input("min (default)", "", window, cx),
                max_value: text_input("max (default)", "", window, cx),
                cache: text_input("cache (default 1)", "", window, cx),
                owned_by: text_input(
                    match kind {
                        DialogKind::AlterSequence => "table.column or NONE (optional)",
                        _ => "table.column (optional)",
                    },
                    "",
                    window,
                    cx,
                ),
                restart_with: text_input("restart value (default: start)", "", window, cx),
                cycle: false,
                restart: false,
            },
            function: FunctionFields {
                args: Vec::new(),
                returns_table: false,
                return_type: text_input("type, e.g. integer or SETOF text", "integer", window, cx),
                return_columns: Vec::new(),
                language: FunctionLanguage::Sql,
                volatility: Volatility::Volatile,
                strict: false,
                security_definer: false,
                body: cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language("sql")
                        .default_value(SQL_BODY)
                }),
            },
            type_fields: TypeFields {
                shape: TypeShape::Enum,
                labels: text_input(
                    "labels, separated by commas, e.g. low, medium, high",
                    "",
                    window,
                    cx,
                ),
                subtype: text_input("subtype, e.g. numeric or timestamptz", "", window, cx),
            },
            more: super::ddl_more_dialog::MoreFields::new(kind, object, window, cx),
        };
        if kind == DialogKind::CreateTrigger && !object.is_empty() {
            let name = format!("{object}_trigger");
            dialog
                .name
                .update(cx, |input, cx| input.set_value(name, window, cx));
        }
        if matches!(
            kind,
            DialogKind::CreateFunction | DialogKind::CreateProcedure
        ) {
            dialog.add_arg("arg", "integer", window, cx);
        }
        if kind == DialogKind::CreateTable {
            dialog.add_column("id", "bigint", false, true, true, window, cx);
            dialog.add_column("", "text", true, false, false, window, cx);
        }
        dialog
    }

    #[allow(clippy::too_many_arguments)]
    fn add_column(
        &mut self,
        name: &str,
        data_type: &str,
        nullable: bool,
        primary_key: bool,
        identity: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.columns.push(ColumnRow {
            name: text_input("column", name, window, cx),
            data_type: text_input("type", data_type, window, cx),
            default: text_input("default", "", window, cx),
            nullable,
            primary_key,
            identity,
        });
    }

    fn add_arg(&mut self, name: &str, data_type: &str, window: &mut Window, cx: &mut App) {
        self.function.args.push(ArgRow {
            mode: ArgMode::In,
            name: text_input("name (optional)", name, window, cx),
            data_type: text_input("type", data_type, window, cx),
            default: text_input("default (optional)", "", window, cx),
        });
    }

    fn add_return_column(&mut self, window: &mut Window, cx: &mut App) {
        self.function.return_columns.push(ReturnRow {
            name: text_input("column", "", window, cx),
            data_type: text_input("type", "", window, cx),
        });
    }

    /// Switches the language, swapping the starter body for the other
    /// language's if it was not edited.
    fn set_language(&mut self, language: FunctionLanguage, window: &mut Window, cx: &mut App) {
        let old = self.function.language;
        self.function.language = language;
        // A procedure returns nothing, so its PL/pgSQL starter has no RETURN.
        let procedure = self.kind == DialogKind::CreateProcedure;
        let starter = |l: FunctionLanguage| match (l, procedure) {
            (FunctionLanguage::Sql, _) => SQL_BODY,
            (FunctionLanguage::PlPgSql, false) => PLPGSQL_BODY,
            (FunctionLanguage::PlPgSql, true) => PLPGSQL_PROCEDURE_BODY,
        };
        if old != language && self.function.body.read(cx).value() == starter(old) {
            let body = starter(language).to_string();
            self.function
                .body
                .update(cx, |editor, cx| editor.set_value(body, window, cx));
        }
    }

    fn add_foreign_key(&mut self, window: &mut Window, cx: &mut App) {
        self.foreign_keys.push(FkRow {
            columns: text_input("columns", "", window, cx),
            ref_table: text_input("references schema.table", "", window, cx),
            ref_columns: text_input("referenced columns (optional)", "", window, cx),
            on_delete: FkAction::NoAction,
            on_update: FkAction::NoAction,
        });
    }

    fn add_change(&mut self, kind: AlterKind, window: &mut Window, cx: &mut App) {
        let [a, b, c] = kind.fields();
        self.changes.push(AlterRow {
            kind,
            inputs: [
                text_input(a.unwrap_or(""), "", window, cx),
                text_input(b.unwrap_or(""), "", window, cx),
                text_input(c.unwrap_or(""), "", window, cx),
            ],
            flag: kind == AlterKind::AddColumn,
        });
    }

    /// Prefills one `ADD FOREIGN KEY` row in an Alter Table dialog.
    pub(super) fn add_fk_change(
        &mut self,
        column: &str,
        ref_schema: &str,
        ref_table: &str,
        ref_column: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        let [a, b, c] = AlterKind::AddForeignKey.fields();
        let target = if ref_schema.is_empty() {
            ref_table.to_string()
        } else {
            format!("{ref_schema}.{ref_table}")
        };
        self.changes.push(AlterRow {
            kind: AlterKind::AddForeignKey,
            inputs: [
                text_input(a.unwrap_or(""), column, window, cx),
                text_input(b.unwrap_or(""), &target, window, cx),
                text_input(c.unwrap_or(""), ref_column, window, cx),
            ],
            flag: false,
        });
    }

    fn column_spec(row: &ColumnRow, cx: &App) -> ColumnSpec {
        ColumnSpec {
            name: value(&row.name, cx),
            data_type: value(&row.data_type, cx),
            nullable: row.nullable,
            default: value(&row.default, cx),
            primary_key: row.primary_key,
            identity: row.identity,
        }
    }

    fn fk_spec(row: &FkRow, cx: &App) -> ForeignKeySpec {
        let (ref_schema, ref_table) = split_qualified(&value(&row.ref_table, cx));
        ForeignKeySpec {
            name: String::new(),
            columns: parse_list(&value(&row.columns, cx)),
            ref_schema,
            ref_table,
            ref_columns: parse_list(&value(&row.ref_columns, cx)),
            on_delete: row.on_delete,
            on_update: row.on_update,
        }
    }

    fn alter_action(row: &AlterRow, cx: &App) -> AlterAction {
        let [a, b, c] = row.inputs.each_ref().map(|i| value(i, cx));
        match row.kind {
            AlterKind::AddColumn => AlterAction::AddColumn(ColumnSpec {
                name: a,
                data_type: b,
                nullable: row.flag,
                default: c,
                primary_key: false,
                identity: false,
            }),
            AlterKind::DropColumn => AlterAction::DropColumn {
                column: a,
                cascade: row.flag,
            },
            AlterKind::RenameColumn => AlterAction::RenameColumn { column: a, to: b },
            AlterKind::ChangeType => AlterAction::ChangeType {
                column: a,
                data_type: b,
                using: c,
            },
            AlterKind::SetNotNull => AlterAction::SetNotNull(a),
            AlterKind::DropNotNull => AlterAction::DropNotNull(a),
            AlterKind::SetDefault => AlterAction::SetDefault { column: a, expr: b },
            AlterKind::DropDefault => AlterAction::DropDefault(a),
            AlterKind::AddForeignKey => {
                let (ref_schema, ref_table) = split_qualified(&b);
                AlterAction::AddForeignKey(ForeignKeySpec {
                    name: String::new(),
                    columns: parse_list(&a),
                    ref_schema,
                    ref_table,
                    ref_columns: parse_list(&c),
                    on_delete: FkAction::NoAction,
                    on_update: FkAction::NoAction,
                })
            }
            AlterKind::RenameTable => AlterAction::RenameTable(a),
        }
    }

    /// The SQL for the current field values, or what is wrong with them.
    pub(super) fn sql(&self, cx: &App) -> Result<String, String> {
        let schema = value(&self.schema, cx);
        let name = value(&self.name, cx);
        match self.kind {
            DialogKind::CreateTable => ddl::create_table(&ddl::CreateTable {
                schema,
                name,
                if_not_exists: self.if_not_exists,
                columns: self
                    .columns
                    .iter()
                    .map(|c| Self::column_spec(c, cx))
                    .collect(),
                foreign_keys: self
                    .foreign_keys
                    .iter()
                    .map(|f| Self::fk_spec(f, cx))
                    .collect(),
            }),
            DialogKind::AlterTable => ddl::alter_table(&ddl::AlterTable {
                schema,
                name,
                actions: self
                    .changes
                    .iter()
                    .map(|c| Self::alter_action(c, cx))
                    .collect(),
            }),
            DialogKind::CreateIndex => ddl::create_index(&ddl::CreateIndex {
                name,
                schema,
                table: value(&self.target, cx),
                columns: index_columns(&value(&self.index_columns, cx)),
                unique: self.unique,
                method: self.method,
                concurrently: self.concurrently,
                if_not_exists: self.if_not_exists,
                predicate: value(&self.predicate, cx),
            }),
            DialogKind::CreateView => ddl::create_view(&ddl::CreateView {
                schema,
                name,
                or_replace: self.or_replace,
                materialized: self.materialized,
                query: self.query.read(cx).value().to_string(),
                no_data: self.materialized && self.no_data,
                tablespace: if self.materialized {
                    value(&self.target, cx)
                } else {
                    String::new()
                },
                if_not_exists: self.materialized && self.if_not_exists,
            }),
            DialogKind::CreateSchema => ddl::create_schema(&ddl::CreateSchema {
                name,
                if_not_exists: self.if_not_exists,
                owner: value(&self.owner, cx),
            }),
            DialogKind::AlterSchema => ddl::alter_schema(&ddl::AlterSchema {
                name,
                rename_to: value(&self.target, cx),
                owner: value(&self.owner, cx),
            }),
            DialogKind::CreateSequence => {
                let seq = &self.sequence;
                ddl::create_sequence(&ddl::CreateSequence {
                    schema,
                    name,
                    if_not_exists: self.if_not_exists,
                    data_type: seq.data_type,
                    start: value(&seq.start, cx),
                    increment: value(&seq.increment, cx),
                    min_value: value(&seq.min_value, cx),
                    max_value: value(&seq.max_value, cx),
                    cache: value(&seq.cache, cx),
                    cycle: seq.cycle,
                    owned_by: value(&seq.owned_by, cx),
                })
            }
            DialogKind::AlterSequence => {
                let seq = &self.sequence;
                ddl::alter_sequence(&ddl::AlterSequence {
                    schema,
                    name,
                    restart: seq.restart,
                    restart_with: value(&seq.restart_with, cx),
                    increment: value(&seq.increment, cx),
                    owned_by: value(&seq.owned_by, cx),
                    owner: value(&self.owner, cx),
                })
            }
            DialogKind::CreateFunction => {
                let f = &self.function;
                ddl::create_function(&ddl::CreateFunction {
                    schema,
                    name,
                    or_replace: self.or_replace,
                    args: f
                        .args
                        .iter()
                        .map(|a| FunctionArg {
                            mode: a.mode,
                            name: value(&a.name, cx),
                            data_type: value(&a.data_type, cx),
                            default: value(&a.default, cx),
                        })
                        .collect(),
                    returns: if f.returns_table {
                        FunctionReturns::Table(
                            f.return_columns
                                .iter()
                                .map(|c| ReturnColumn {
                                    name: value(&c.name, cx),
                                    data_type: value(&c.data_type, cx),
                                })
                                .collect(),
                        )
                    } else {
                        FunctionReturns::Type(value(&f.return_type, cx))
                    },
                    language: f.language,
                    volatility: f.volatility,
                    strict: f.strict,
                    security_definer: f.security_definer,
                    body: f.body.read(cx).value().to_string(),
                })
            }
            DialogKind::CreateProcedure => {
                let f = &self.function;
                ddl::create_procedure(&ddl::CreateProcedure {
                    schema,
                    name,
                    or_replace: self.or_replace,
                    args: f
                        .args
                        .iter()
                        .map(|a| FunctionArg {
                            mode: a.mode,
                            name: value(&a.name, cx),
                            data_type: value(&a.data_type, cx),
                            default: value(&a.default, cx),
                        })
                        .collect(),
                    language: f.language,
                    security_definer: f.security_definer,
                    body: f.body.read(cx).value().to_string(),
                })
            }
            DialogKind::CreateType => {
                let t = &self.type_fields;
                ddl::create_type(&ddl::CreateType {
                    schema,
                    name,
                    kind: match t.shape {
                        TypeShape::Enum => ddl::TypeKind::Enum(parse_list(&value(&t.labels, cx))),
                        TypeShape::Composite => ddl::TypeKind::Composite(
                            self.function
                                .args
                                .iter()
                                .map(|a| ddl::TypeAttribute {
                                    name: value(&a.name, cx),
                                    data_type: value(&a.data_type, cx),
                                })
                                .collect(),
                        ),
                        TypeShape::Range => ddl::TypeKind::Range(value(&t.subtype, cx)),
                    },
                })
            }
            DialogKind::CreateRole => {
                let a = &self.access;
                ddl_access::create_role(&ddl_access::CreateRole {
                    name,
                    login: a.login,
                    superuser: a.superuser,
                    create_db: a.create_db,
                    create_role: a.create_role,
                    inherit: a.inherit,
                    replication: a.replication,
                    bypass_rls: a.bypass_rls,
                    connection_limit: value(&a.connection_limit, cx),
                    valid_until: value(&a.valid_until, cx),
                    member_of: parse_list(&value(&a.roles, cx)),
                    comment: value(&a.comment, cx),
                })
            }
            DialogKind::CreateTrigger => {
                let a = &self.access;
                ddl_access::create_trigger(&ddl_access::CreateTrigger {
                    schema,
                    table: value(&self.target, cx),
                    name,
                    timing: a.timing,
                    events: a.events.clone(),
                    update_columns: parse_list(&value(&a.update_columns, cx)),
                    for_each_row: a.for_each_row,
                    when: value(&a.condition, cx),
                    function: value(&a.function, cx),
                    arguments: parse_list(&value(&a.arguments, cx)),
                })
            }
            DialogKind::Grant => {
                let a = &self.access;
                ddl_access::grant(&ddl_access::Grant {
                    object: a.object,
                    schema,
                    name,
                    arguments: value(&a.arguments, cx),
                    privileges: a.privileges.iter().map(|p| p.to_string()).collect(),
                    grantees: parse_list(&value(&a.roles, cx)),
                    with_grant_option: a.with_grant_option,
                    revoke: a.revoke,
                })
            }
            DialogKind::CreateDatabase => {
                let d = &self.database;
                ddl_access::create_database(&ddl_access::CreateDatabase {
                    name,
                    owner: value(&self.owner, cx),
                    template: value(&d.template, cx),
                    encoding: value(&d.encoding, cx),
                    locale: value(&d.locale, cx),
                    tablespace: value(&d.tablespace, cx),
                    connection_limit: value(&self.access.connection_limit, cx),
                    is_template: d.is_template,
                    comment: value(&self.access.comment, cx),
                })
            }
            DialogKind::ExportData | DialogKind::ImportData => {
                let options = self.copy_options(cx);
                let table = self
                    .copy
                    .object
                    .as_ref()
                    .map(|o| o.qualified_name())
                    .unwrap_or_default();
                if self.kind == DialogKind::ExportData {
                    copy_options::export_sql(&table, &options)
                } else if options.format.is_structured() {
                    if self.copy.import_path.is_none() {
                        Err("Pick a file to preview rows and map columns.".into())
                    } else if let Some(ref err) = self.copy.import_error {
                        Err(err.clone())
                    } else {
                        crate::file_import::build_copy_in_sql(&table, &self.copy.import_mappings)
                    }
                } else {
                    // The file's header decides the columns; until a file is
                    // picked, show the picked (or all) columns in its place.
                    let shown: Vec<String> = if options.columns.is_empty() {
                        self.copy.columns.iter().map(|(n, _)| n.clone()).collect()
                    } else {
                        options.columns.clone()
                    };
                    let line = shown
                        .iter()
                        .map(|n| format!("\"{}\"", n.replace('"', "\"\"")))
                        .collect::<Vec<_>>()
                        .join(&options.split_char().to_string());
                    copy_options::import_sql(&table, &options, Some(&line))
                }
            }
            DialogKind::FilterRows => {
                let c = &self.copy;
                let table = c
                    .object
                    .as_ref()
                    .map(|o| o.qualified_name())
                    .unwrap_or_default();
                let picked: Vec<String> = c
                    .columns
                    .iter()
                    .filter(|(_, on)| *on)
                    .map(|(n, _)| n.clone())
                    .collect();
                if picked.is_empty() && !c.columns.is_empty() {
                    return Err("Pick at least one column.".into());
                }
                row_filter::filtered_rows(
                    &table,
                    &RowFilter {
                        // Every column picked is the same as none: `*`.
                        columns: if picked.len() == c.columns.len() {
                            Vec::new()
                        } else {
                            picked
                        },
                        filter: value(&c.filter, cx),
                        order: c.order.clone(),
                        limit: value(&c.limit, cx),
                    },
                )
            }
            DialogKind::AlterColumn => {
                let c = &self.column;
                ddl::alter_column(&ddl::AlterColumn {
                    schema,
                    table: value(&self.target, cx),
                    column: name,
                    before: c.before.clone(),
                    after: ddl::ColumnState {
                        data_type: value(&c.data_type, cx),
                        not_null: c.not_null,
                        default: value(&c.default, cx),
                        comment: value(&c.comment, cx),
                    },
                    rename_to: value(&c.rename_to, cx),
                    using: value(&c.using, cx),
                })
            }
            DialogKind::AlterDatabase => ddl_access::alter_database(&ddl_access::AlterDatabase {
                name,
                rename_to: value(&self.target, cx),
                owner: value(&self.owner, cx),
                connection_limit: value(&self.access.connection_limit, cx),
                comment: value(&self.access.comment, cx),
            }),
            DialogKind::CreatePolicy => {
                let a = &self.access;
                ddl_access::create_policy(&ddl_access::CreatePolicy {
                    schema,
                    table: value(&self.target, cx),
                    name,
                    restrictive: a.restrictive,
                    command: a.command,
                    roles: parse_list(&value(&a.roles, cx)),
                    using: value(&a.condition, cx),
                    with_check: value(&a.with_check, cx),
                    enable_rls: a.enable_rls,
                })
            }
            DialogKind::CreateDomain
            | DialogKind::AlterDomain
            | DialogKind::CreateRule
            | DialogKind::CreateEventTrigger
            | DialogKind::CreateExtension
            | DialogKind::UpdateExtension
            | DialogKind::DropExtension
            | DialogKind::CreateServer
            | DialogKind::CreateUserMapping
            | DialogKind::CreateForeignTable => self.sql_more(schema, name, cx),
        }
    }
}

impl DdlDialog {
    /// What the import and export fields say.
    fn copy_options(&self, cx: &App) -> CopyOptions {
        let c = &self.copy;
        let picked: Vec<String> = c
            .columns
            .iter()
            .filter(|(_, on)| *on)
            .map(|(n, _)| n.clone())
            .collect();
        CopyOptions {
            format: c.format,
            header: c.header,
            // Not trimmed: a space is a fair delimiter.
            delimiter: c.delimiter.read(cx).value().to_string(),
            quote: c.quote.read(cx).value().to_string(),
            escape: c.escape.read(cx).value().to_string(),
            null: c.null.read(cx).value().to_string(),
            encoding: value(&c.encoding, cx),
            // Every column picked is the same as none: all of them.
            columns: if picked.len() == c.columns.len() {
                Vec::new()
            } else {
                picked
            },
            filter: if self.kind == DialogKind::ExportData {
                value(&c.filter, cx)
            } else {
                String::new()
            },
        }
    }
}

#[cfg(test)]
impl DdlDialog {
    pub(super) fn kind(&self) -> DialogKind {
        self.kind
    }

    /// Fills the filtered rows dialog: condition, sort keys (clicked in
    /// turn, twice for descending) and limit.
    pub(super) fn set_filter(
        &mut self,
        filter: &str,
        sort_clicks: &[&str],
        limit: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        for column in sort_clicks {
            row_filter::cycle_sort(&mut self.copy.order, column);
        }
        for (input, text) in [
            (&self.copy.filter, filter.to_string()),
            (&self.copy.limit, limit.to_string()),
        ] {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }

    /// Sets the alter column dialog's new type and comment.
    pub(super) fn set_column_change(
        &self,
        data_type: &str,
        comment: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        for (input, text) in [
            (&self.column.data_type, data_type.to_string()),
            (&self.column.comment, comment.to_string()),
        ] {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }

    /// Makes the view dialog a materialized view, with its options.
    pub(super) fn set_materialized(
        &mut self,
        no_data: bool,
        query: &str,
        tablespace: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.materialized = true;
        self.or_replace = false;
        self.no_data = no_data;
        let (query, tablespace) = (query.to_string(), tablespace.to_string());
        self.query
            .update(cx, |editor, cx| editor.set_value(query, window, cx));
        self.target
            .update(cx, |input, cx| input.set_value(tablespace, window, cx));
    }

    pub(super) fn sql_for_test(&self, cx: &App) -> Result<String, String> {
        self.sql(cx)
    }

    pub(super) fn set_name(&self, name: &str, window: &mut Window, cx: &mut App) {
        let name = name.to_string();
        self.name
            .update(cx, |input, cx| input.set_value(name, window, cx));
    }
}

impl NexqlDesktopApp {
    /// Opens a dialog, prefilled from `schema` and `object` where they apply.
    pub(super) fn open_ddl_dialog(
        &mut self,
        kind: DialogKind,
        schema: &str,
        object: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ddl_dialog = Some(DdlDialog::new(kind, schema, object, window, cx));
        if matches!(
            kind,
            DialogKind::CreateRole
                | DialogKind::CreatePolicy
                | DialogKind::Grant
                | DialogKind::CreateDatabase
                | DialogKind::AlterDatabase
        ) {
            self.ensure_roles_loaded();
        }
        self.ensure_more_dialog_metadata(kind, cx);
        cx.notify();
    }

    /// Opens the import or export dialog for a table, with its columns.
    pub(super) fn open_copy_dialog(
        &mut self,
        object: nexql_desktop_engine::DbObject,
        import: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = if import {
            DialogKind::ImportData
        } else {
            DialogKind::ExportData
        };
        self.open_table_dialog(kind, object, window, cx);
    }

    /// Opens the filtered rows dialog for a table or view.
    pub(super) fn open_filter_dialog(
        &mut self,
        object: nexql_desktop_engine::DbObject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_table_dialog(DialogKind::FilterRows, object, window, cx);
    }

    /// A dialog about one relation, with its columns listed.
    fn open_table_dialog(
        &mut self,
        kind: DialogKind,
        object: nexql_desktop_engine::DbObject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut dialog = DdlDialog::new(kind, &object.schema, &object.name, window, cx);
        dialog.copy.columns = self
            .ws
            .schema_index
            .borrow()
            .columns
            .iter()
            .filter(|c| c.schema == object.schema && c.table == object.name)
            .map(|c| (c.name.clone(), true))
            .collect();
        dialog.copy.object = Some(object);
        self.ddl_dialog = Some(dialog);
        cx.notify();
    }

    /// Closes the import or export dialog and asks for the file.
    pub(super) fn finish_copy_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &self.ddl_dialog else {
            return;
        };
        if let Err(why) = dialog.sql(cx) {
            self.warn(why, cx);
            return;
        }
        let options = dialog.copy_options(cx);
        let import = dialog.kind == DialogKind::ImportData;
        let Some(object) = dialog.copy.object.clone() else {
            return;
        };
        if import && self.ws.access_mode == AccessMode::Read {
            self.log("Switch from READ to WRITE before importing.");
            self.offer_mode(AccessMode::Write, "Importing needs WRITE mode.", None, cx);
            return;
        }
        if import && options.format.is_structured() {
            let Some(path) = dialog.copy.import_path.clone() else {
                self.warn("Pick a file first.", cx);
                return;
            };
            let fmt = match options.format {
                CopyFormat::Xlsx => crate::file_import::StructuredFormat::Xlsx,
                _ => crate::file_import::StructuredFormat::Json,
            };
            let sheet = dialog.copy.import_sheet.clone();
            let mappings = dialog.copy.import_mappings.clone();
            self.ddl_dialog = None;
            self.import_structured_table(&object, path, fmt, sheet, options.header, mappings, cx);
            cx.notify();
            return;
        }
        self.ddl_dialog = None;
        if import {
            self.choose_import_file(object, options, window, cx);
        } else {
            self.choose_export_file(object, options, window, cx);
        }
        cx.notify();
    }

    fn pick_structured_import_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = picked.await;
            let _ = this.update_in(cx, |app, _, cx| {
                if let Ok(Ok(Some(paths))) = picked
                    && let Some(path) = paths.into_iter().next()
                {
                    app.load_structured_import_preview(path, None, cx);
                }
            });
        })
        .detach();
    }

    fn load_structured_import_preview(
        &mut self,
        path: std::path::PathBuf,
        sheet: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = self.ddl_dialog.as_mut() else {
            return;
        };
        let fmt = match d.copy.format {
            CopyFormat::Xlsx => crate::file_import::StructuredFormat::Xlsx,
            CopyFormat::Json => crate::file_import::StructuredFormat::Json,
            _ => match crate::file_import::StructuredFormat::from_path(&path) {
                Some(f) => f,
                None => return,
            },
        };
        let has_header = d.copy.header;
        let table_cols: Vec<String> = d.copy.columns.iter().map(|(n, _)| n.clone()).collect();
        d.copy.import_path = Some(path.clone());
        match crate::file_import::inspect_file(&path, fmt, sheet.as_deref(), has_header) {
            Ok(preview) => {
                d.copy.import_sheet = preview.active_sheet.clone();
                d.copy.import_mappings =
                    crate::file_import::auto_map_columns(&preview.source_columns, &table_cols);
                d.copy.import_preview = Some(preview);
                d.copy.import_error = None;
            }
            Err(err) => {
                d.copy.import_preview = None;
                d.copy.import_mappings.clear();
                d.copy.import_error = Some(err);
            }
        }
        cx.notify();
    }

    fn render_copy_fields(&self, dialog: &DdlDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let c = &dialog.copy;
        let export = dialog.kind == DialogKind::ExportData;
        let mut formats = h_flex().gap_1().flex_wrap();
        let format_list: &[CopyFormat] = if export {
            &CopyFormat::EXPORT_ALL
        } else {
            &CopyFormat::IMPORT_ALL
        };
        for (idx, &format) in format_list.iter().enumerate() {
            formats = formats.child(
                self.toggle_chip(("copy-format", idx), format.label(), c.format == format)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.copy.format = format;
                            if format != CopyFormat::Csv && format != CopyFormat::Xlsx {
                                d.copy.header = false;
                            } else if format == CopyFormat::Xlsx {
                                d.copy.header = true;
                            }
                            if format.is_structured() {
                                d.copy.import_preview = None;
                                d.copy.import_mappings.clear();
                                d.copy.import_error = None;
                                d.copy.import_path = None;
                                d.copy.import_sheet = None;
                            }
                        }
                        cx.notify();
                    })),
            );
        }
        let mut delimiters = h_flex().gap_1();
        let current = c.delimiter.read(cx).value().to_string();
        for (idx, (label, text)) in [(",", ","), (";", ";"), ("tab", "\\t"), ("|", "|")]
            .into_iter()
            .enumerate()
        {
            let input = c.delimiter.clone();
            delimiters = delimiters.child(
                self.toggle_chip(("copy-delim", idx), label, current == text)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        input.update(cx, |input, cx| input.set_value(text, window, cx));
                        cx.notify();
                    })),
            );
        }
        let csv = c.format == CopyFormat::Csv;
        let binary = c.format == CopyFormat::Binary;
        // Formats written here from streamed rows have no COPY options.
        let structured = c.format.is_structured() || c.format.is_client_rendered();
        let structured_import = !export && structured;
        let mut columns = h_flex().gap_1().flex_wrap();
        for (idx, (name, on)) in c.columns.iter().enumerate() {
            columns = columns.child(
                self.toggle_chip(("copy-col", idx), name.clone(), *on)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog_mut()
                            && let Some(col) = d.copy.columns.get_mut(idx)
                        {
                            col.1 ^= true;
                        }
                        cx.notify();
                    })),
            );
        }
        let table = c
            .object
            .as_ref()
            .map(|o| o.qualified_name())
            .unwrap_or_default();

        let structured_section = structured_import.then(|| {
            let mut box_el = v_flex().gap_2();
            let file_label = c
                .import_path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "No file chosen yet".into());
            box_el = box_el.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        self.button("copy-pick-structured", "Choose file…", Btn::Normal)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_structured_import_file(window, cx);
                            })),
                    )
                    .child(self.muted(file_label))
                    .when(c.format == CopyFormat::Xlsx, |el| {
                        el.child(
                            self.toggle_chip("copy-xlsx-header", "First row is header", c.header)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let reload = if let Some(d) = this.dialog_mut() {
                                        d.copy.header ^= true;
                                        d.copy
                                            .import_path
                                            .clone()
                                            .map(|p| (p, d.copy.import_sheet.clone()))
                                    } else {
                                        None
                                    };
                                    if let Some((path, sheet)) = reload {
                                        this.load_structured_import_preview(path, sheet, cx);
                                    } else {
                                        cx.notify();
                                    }
                                })),
                        )
                    }),
            );
            if let Some(ref err) = c.import_error {
                box_el = box_el.child(
                    div()
                        .text_small()
                        .text_color(self.c(self.palette.err))
                        .child(err.clone()),
                );
            }
            if let Some(ref preview) = c.import_preview {
                if preview.sheets.len() > 1 {
                    let mut sheet_row = h_flex()
                        .gap_1()
                        .flex_wrap()
                        .items_center()
                        .child(self.label("SHEET"));
                    for (idx, sheet_name) in preview.sheets.iter().enumerate() {
                        let on = c.import_sheet.as_deref() == Some(sheet_name.as_str());
                        let chosen = sheet_name.clone();
                        sheet_row = sheet_row.child(
                            self.toggle_chip(("copy-sheet", idx), sheet_name.clone(), on)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let path = this
                                        .ddl_dialog
                                        .as_ref()
                                        .and_then(|d| d.copy.import_path.clone());
                                    if let Some(path) = path {
                                        this.load_structured_import_preview(
                                            path,
                                            Some(chosen.clone()),
                                            cx,
                                        );
                                    }
                                })),
                        );
                    }
                    box_el = box_el.child(sheet_row);
                }

                let table_cols: Vec<String> = c.columns.iter().map(|(n, _)| n.clone()).collect();
                let mut map_row = h_flex().gap_1().flex_wrap();
                for (idx, mapping) in c.import_mappings.iter().enumerate() {
                    let label = match &mapping.target_column {
                        Some(tgt) => format!("{} → {tgt}", mapping.source_name),
                        None => format!("{} → (skip)", mapping.source_name),
                    };
                    let mapped = mapping.target_column.is_some();
                    let cols_clone = table_cols.clone();
                    map_row = map_row.child(
                        self.toggle_chip(("copy-map", idx), label, mapped)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(d) = this.dialog_mut()
                                    && let Some(m) = d.copy.import_mappings.get_mut(idx)
                                {
                                    let next = match &m.target_column {
                                        None => cols_clone.first().cloned(),
                                        Some(cur) => {
                                            let pos = cols_clone.iter().position(|n| n == cur);
                                            pos.and_then(|i| cols_clone.get(i + 1).cloned())
                                        }
                                    };
                                    m.target_column = next;
                                }
                                cx.notify();
                            })),
                    );
                }
                box_el = box_el
                    .child(self.label("COLUMN MAPPING (click to cycle target column or skip)"))
                    .child(map_row);

                let mut preview_table = v_flex()
                    .gap_0p5()
                    .p_2()
                    .rounded(zpx(RADIUS))
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .bg(self.c(self.palette.bg0));
                let mut head = h_flex().gap_2();
                for col in preview.source_columns.iter().take(6) {
                    head = head.child(
                        div()
                            .w(zpx(110.))
                            .truncate()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(col.clone()),
                    );
                }
                preview_table = preview_table.child(head);
                for row in preview.rows.iter().take(5) {
                    let mut line = h_flex().gap_2();
                    for cell in row.iter().take(6) {
                        let text = cell.clone().unwrap_or_else(|| "NULL".into());
                        line = line.child(
                            div()
                                .w(zpx(110.))
                                .truncate()
                                .text_xs()
                                .text_color(if cell.is_none() {
                                    self.c(self.palette.fg_muted)
                                } else {
                                    self.c(self.palette.fg0)
                                })
                                .child(text),
                        );
                    }
                    preview_table = preview_table.child(line);
                }
                box_el = box_el
                    .child(self.label(format!(
                        "PREVIEW (first {} of {} sampled rows)",
                        preview.rows.len().min(5),
                        preview.rows.len()
                    )))
                    .child(preview_table);
            }
            box_el
        });

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(self.label(if export { "EXPORT FROM" } else { "IMPORT INTO" }))
                    .child(div().text_ui().child(table)),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(self.label("FORMAT"))
                    .child(formats)
                    .when(csv, |el| {
                        el.child(self.flag_chip(
                            "copy-header",
                            "HEADER",
                            c.header,
                            |d| d.copy.header ^= true,
                            cx,
                        ))
                    }),
            )
            .children(structured_section)
            .when(!binary && !structured, |el| {
                el.child(
                    h_flex()
                        .gap_2()
                        .child(self.field("DELIMITER", &c.delimiter))
                        .child(self.field("NULL AS", &c.null))
                        .child(self.field("ENCODING", &c.encoding)),
                )
                .child(delimiters)
            })
            .when(csv, |el| {
                el.child(
                    h_flex()
                        .gap_2()
                        .child(self.field("QUOTE", &c.quote))
                        .child(self.field("ESCAPE", &c.escape)),
                )
            })
            .when(!structured_import, |el| {
                el.child(
                    v_flex()
                        .gap_1()
                        .child(self.label("COLUMNS"))
                        .child(columns),
                )
            })
            .when(export, |el| el.child(self.field("WHERE", &c.filter)))
            .child(self.muted(if export && c.format == CopyFormat::Xlsx {
                "Excel (.xlsx): numbers up to 15 digits stay numbers, dates stay dates, NULLs blank, text never formulas. Private file, works in READ mode."
            } else if export && c.format.row_format().is_some() {
                "Rows are read with SELECT and written here: SQL INSERT in batches of 1000, Markdown and HTML tables with NULL shown as NULL. Private file, works in READ mode."
            } else if export {
                "The file is written only to your machine, readable by you alone. Exports work in READ mode."
            } else if structured_import {
                "Imported via COPY FROM STDIN in one atomic transaction: one bad row and nothing is added."
            } else if c.header {
                "The file's first line names the columns. COPY is all or nothing: one bad row and nothing is added."
            } else {
                "Columns are read in the order picked above. COPY is all or nothing: one bad row and nothing is added."
            }))
    }

    fn render_filter_fields(&self, dialog: &DdlDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let c = &dialog.copy;
        let mut columns = h_flex().gap_1().flex_wrap();
        for (idx, (name, on)) in c.columns.iter().enumerate() {
            columns = columns.child(
                self.toggle_chip(("filter-col", idx), name.clone(), *on)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog_mut()
                            && let Some(col) = d.copy.columns.get_mut(idx)
                        {
                            col.1 ^= true;
                        }
                        cx.notify();
                    })),
            );
        }
        // One chip per column: click to sort ascending, again for
        // descending, a third time to drop it. Numbers give the order.
        let mut sorts = h_flex().gap_1().flex_wrap();
        for (idx, (name, _)) in c.columns.iter().enumerate() {
            let at = c.order.iter().position(|(n, _)| n == name);
            let label = match at {
                None => name.clone(),
                Some(i) => {
                    let arrow = if c.order[i].1 { "↓" } else { "↑" };
                    if c.order.len() > 1 {
                        format!("{} {name} {arrow}", i + 1)
                    } else {
                        format!("{name} {arrow}")
                    }
                }
            };
            let column = name.clone();
            sorts = sorts.child(
                self.toggle_chip(("filter-sort", idx), label, at.is_some())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            row_filter::cycle_sort(&mut d.copy.order, &column);
                        }
                        cx.notify();
                    })),
            );
        }
        let mut limits = h_flex().gap_1();
        let current = c.limit.read(cx).value().to_string();
        for (idx, (label, text)) in [
            ("100", "100"),
            ("1000", "1000"),
            ("10000", "10000"),
            ("all", ""),
        ]
        .into_iter()
        .enumerate()
        {
            let input = c.limit.clone();
            limits = limits.child(
                self.toggle_chip(("filter-limit", idx), label, current.trim() == text)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        input.update(cx, |input, cx| input.set_value(text, window, cx));
                        cx.notify();
                    })),
            );
        }
        let table = c
            .object
            .as_ref()
            .map(|o| o.qualified_name())
            .unwrap_or_default();
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(self.label("FROM"))
                    .child(div().text_ui().child(table)),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(self.label("COLUMNS"))
                    .child(columns),
            )
            .child(self.field("WHERE", &c.filter))
            .child(
                v_flex()
                    .gap_1()
                    .child(self.label("ORDER BY"))
                    .child(sorts),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(div().w(zpx(200.)).child(self.field("LIMIT", &c.limit)))
                    .child(limits),
            )
            .child(self.muted(
                "Click a column under ORDER BY to sort ascending, again for descending, once more to drop it.",
            ))
    }

    /// Opens the alter column dialog, filled with what the column is now.
    pub(super) fn open_alter_column_dialog(
        &mut self,
        schema: &str,
        table: &str,
        column: &nexql_desktop_engine::catalog::ColumnInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut dialog = DdlDialog::new(DialogKind::AlterColumn, schema, &column.name, window, cx);
        let before = ddl::ColumnState {
            data_type: column.type_name.clone(),
            not_null: column.not_null,
            default: column.default.clone().unwrap_or_default(),
            comment: column.comment.clone(),
        };
        let c = &dialog.column;
        for (input, text) in [
            (&dialog.target, table.to_string()),
            (&c.data_type, before.data_type.clone()),
            (&c.default, before.default.clone()),
            (&c.comment, before.comment.clone()),
        ] {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        dialog.column.not_null = before.not_null;
        dialog.column.before = before;
        self.ddl_dialog = Some(dialog);
        cx.notify();
    }

    /// Opens the grant dialog for one object.
    pub(super) fn open_grant_dialog(
        &mut self,
        object: GrantObject,
        schema: &str,
        name: &str,
        arguments: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut dialog = DdlDialog::new(DialogKind::Grant, schema, name, window, cx);
        dialog.access.object = object;
        dialog.access.privileges = vec![object.privileges()[0]];
        let arguments = arguments.to_string();
        dialog
            .access
            .arguments
            .update(cx, |input, cx| input.set_value(arguments, window, cx));
        self.ddl_dialog = Some(dialog);
        self.ensure_roles_loaded();
        cx.notify();
    }

    pub(super) fn close_ddl_dialog(&mut self, cx: &mut Context<Self>) {
        self.ddl_dialog = None;
        cx.notify();
    }

    /// Puts the dialog's SQL in a new editor tab and, with `run`, runs that
    /// tab exactly as the Run button would.
    pub(super) fn finish_ddl_dialog(
        &mut self,
        run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = &self.ddl_dialog else {
            return;
        };
        let sql = match dialog.sql(cx) {
            Ok(sql) => sql,
            Err(why) => {
                self.warn(why, cx);
                return;
            }
        };
        // A filtered view only reads, so it runs in READ mode too.
        let reads = dialog.kind == DialogKind::FilterRows;
        let title = match (&dialog.copy.object, reads) {
            (Some(object), true) => object.name.clone(),
            _ => dialog.kind.tab_title().to_string(),
        };
        self.ddl_dialog = None;
        self.active_rail = RailSection::Sql;
        let blocked = Some(BlockedRun {
            sql: sql.clone(),
            origin: Origin::Editor,
            sent: None,
        });
        self.open_tab(Some(title), sql, window, cx);
        if run {
            if self.ws.access_mode == AccessMode::Read && !reads {
                self.log("The statement is in a new tab. Switch from READ to WRITE to run it.");
                let why = "The statement is in a new tab and has not run.";
                self.offer_mode(AccessMode::Write, why, blocked, cx);
                return;
            }
            self.run_whole_tab(cx);
        }
    }

    pub(super) fn dialog_mut(&mut self) -> Option<&mut DdlDialog> {
        self.ddl_dialog.as_mut()
    }

    /// A small on/off chip.
    pub(super) fn toggle_chip(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        on: bool,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let hover = self.hover_bg();
        let label = label.into();
        h_flex()
            .id(id)
            .control(Role::CheckBox, label.clone())
            .aria_toggled(on.into())
            .h(zpx(22.))
            .px_1p5()
            .gap_1()
            .items_center()
            .flex_shrink_0()
            .rounded(zpx(4.))
            .border_1()
            .cursor_pointer()
            .text_small()
            .whitespace_nowrap()
            .when(on, |el| {
                el.bg(self.ca(self.palette.accent, 0.16))
                    .border_color(self.ca(self.palette.accent, 0.6))
                    .text_color(self.c(self.palette.accent))
            })
            .when(!on, |el| {
                el.border_color(self.c(self.palette.border))
                    .text_color(self.c(self.palette.fg1))
                    .hover(move |s| s.bg(hover))
            })
            .child(label)
    }

    pub(super) fn field(
        &self,
        label: &'static str,
        input: &Entity<InputState>,
    ) -> impl IntoElement {
        v_flex()
            .gap_1()
            .flex_1()
            .min_w_0()
            .child(self.label(label))
            .child(
                Input::new(input)
                    .small()
                    .aria_label(crate::kit::sentence_case(label.into())),
            )
    }

    pub(super) fn remove_button(
        &self,
        id: impl Into<ElementId>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        self.icon_button_sized(id, LucideIcon::Trash, "Remove", false, 22., 13.)
    }

    fn render_table_columns(&self, dialog: &DdlDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = v_flex().gap_1().child(self.label("COLUMNS"));
        for (idx, row) in dialog.columns.iter().enumerate() {
            list = list.child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div().w(zpx(150.)).child(
                            Input::new(&row.name)
                                .aria_label(format!("Name of column {}", idx + 1))
                                .small(),
                        ),
                    )
                    .child(
                        div().w(zpx(150.)).child(
                            Input::new(&row.data_type)
                                .aria_label(format!("Type of column {}", idx + 1))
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
                        self.toggle_chip(("ddl-col-null", idx), "NULL", row.nullable)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(r) =
                                    this.dialog_mut().and_then(|d| d.columns.get_mut(idx))
                                {
                                    r.nullable = !r.nullable;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        self.toggle_chip(("ddl-col-pk", idx), "PK", row.primary_key)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(r) =
                                    this.dialog_mut().and_then(|d| d.columns.get_mut(idx))
                                {
                                    r.primary_key = !r.primary_key;
                                    if r.primary_key {
                                        r.nullable = false;
                                    }
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        self.toggle_chip(("ddl-col-identity", idx), "IDENTITY", row.identity)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(r) =
                                    this.dialog_mut().and_then(|d| d.columns.get_mut(idx))
                                {
                                    r.identity = !r.identity;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        self.remove_button(("ddl-col-remove", idx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(d) = this.dialog_mut()
                                    && idx < d.columns.len()
                                {
                                    d.columns.remove(idx);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        list = list.child(
            h_flex().child(
                self.icon_label_button("ddl-add-col", LucideIcon::Plus, "Column", Btn::Normal)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(d) = this.ddl_dialog.as_mut() {
                            d.add_column("", "text", true, false, false, window, cx);
                        }
                        cx.notify();
                    })),
            ),
        );

        list = list.child(div().pt_2().child(self.label("FOREIGN KEYS")));
        for (idx, row) in dialog.foreign_keys.iter().enumerate() {
            list = list.child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div().w(zpx(140.)).child(
                            Input::new(&row.columns)
                                .aria_label(format!("Columns of foreign key {}", idx + 1))
                                .small(),
                        ),
                    )
                    .child(self.muted("→"))
                    .child(
                        div().w(zpx(170.)).child(
                            Input::new(&row.ref_table)
                                .aria_label(format!(
                                    "Table that foreign key points to: {}",
                                    idx + 1
                                ))
                                .small(),
                        ),
                    )
                    .child(
                        div().flex_1().child(
                            Input::new(&row.ref_columns)
                                .aria_label(format!(
                                    "Columns that foreign key points to: {}",
                                    idx + 1
                                ))
                                .small(),
                        ),
                    )
                    .child(
                        self.toggle_chip(
                            ("ddl-fk-upd", idx),
                            format!("ON UPDATE {}", row.on_update.sql()),
                            row.on_update != FkAction::NoAction,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(r) =
                                this.dialog_mut().and_then(|d| d.foreign_keys.get_mut(idx))
                            {
                                r.on_update = next_fk_action(r.on_update);
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        self.toggle_chip(
                            ("ddl-fk-del", idx),
                            format!("ON DELETE {}", row.on_delete.sql()),
                            row.on_delete != FkAction::NoAction,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(r) =
                                this.dialog_mut().and_then(|d| d.foreign_keys.get_mut(idx))
                            {
                                r.on_delete = next_fk_action(r.on_delete);
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        self.remove_button(("ddl-fk-remove", idx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(d) = this.dialog_mut()
                                    && idx < d.foreign_keys.len()
                                {
                                    d.foreign_keys.remove(idx);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        list.child(
            h_flex().child(
                self.icon_label_button("ddl-add-fk", LucideIcon::Plus, "Foreign key", Btn::Normal)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(d) = this.ddl_dialog.as_mut() {
                            d.add_foreign_key(window, cx);
                        }
                        cx.notify();
                    })),
            ),
        )
    }

    fn render_alter_changes(&self, dialog: &DdlDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = v_flex().gap_1().child(self.label("CHANGES, IN ORDER"));
        if dialog.changes.is_empty() {
            list = list.child(self.muted("Add a change below."));
        }
        for (idx, row) in dialog.changes.iter().enumerate() {
            let mut line = h_flex().gap_1().items_center().child(
                div()
                    .w(zpx(110.))
                    .flex_shrink_0()
                    .text_small()
                    .child(row.kind.label()),
            );
            for (field, input) in row.kind.fields().iter().zip(&row.inputs) {
                if let Some(field) = field {
                    let name = format!("{}, {field}", row.kind.label());
                    line = line.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(input).small().aria_label(name)),
                    );
                }
            }
            if let Some(flag) = row.kind.flag() {
                line = line.child(
                    self.toggle_chip(("ddl-change-flag", idx), flag, row.flag)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(r) = this.dialog_mut().and_then(|d| d.changes.get_mut(idx))
                            {
                                r.flag = !r.flag;
                            }
                            cx.notify();
                        })),
                );
            }
            list = list.child(
                line.child(
                    self.remove_button(("ddl-change-remove", idx))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.dialog_mut()
                                && idx < d.changes.len()
                            {
                                d.changes.remove(idx);
                            }
                            cx.notify();
                        })),
                ),
            );
        }
        let mut adders = h_flex().pt_1().gap_1().flex_wrap();
        for (idx, kind) in AlterKind::ALL.into_iter().enumerate() {
            adders = adders.child(
                self.toggle_chip(
                    ("ddl-add-change", idx),
                    format!("+ {}", kind.label()),
                    false,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(d) = this.ddl_dialog.as_mut() {
                        d.add_change(kind, window, cx);
                    }
                    cx.notify();
                })),
            );
        }
        list.child(adders)
    }

    fn render_index_fields(&self, dialog: &DdlDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let schema = value(&dialog.schema, cx);
        let table = value(&dialog.target, cx);
        let known: Vec<String> = self
            .ws
            .schema_index
            .borrow()
            .columns
            .iter()
            .filter(|c| c.table == table.trim() && c.schema == schema.trim())
            .map(|c| c.name.clone())
            .collect();
        let mut chips = h_flex().gap_1().flex_wrap();
        for (idx, column) in known.into_iter().enumerate() {
            chips = chips.child(
                self.toggle_chip(("ddl-index-col", idx), column.clone(), false)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(d) = this.ddl_dialog.as_ref() {
                            let current = value(&d.index_columns, cx);
                            let next = if current.trim().is_empty() {
                                column.clone()
                            } else {
                                format!("{}, {column}", current.trim_end())
                            };
                            d.index_columns.update(cx, |input, cx| {
                                input.set_value(next, window, cx);
                            });
                        }
                        cx.notify();
                    })),
            );
        }
        let mut methods = h_flex().gap_1().flex_wrap();
        for (idx, method) in IndexMethod::ALL.into_iter().enumerate() {
            methods = methods.child(
                self.toggle_chip(
                    ("ddl-index-method", idx),
                    method.sql(),
                    dialog.method == method,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(d) = this.dialog_mut() {
                        d.method = method;
                    }
                    cx.notify();
                })),
            );
        }
        v_flex()
            .gap_2()
            .child(self.field("COLUMNS", &dialog.index_columns))
            .child(chips)
            .child(self.field("CONDITION", &dialog.predicate))
            .child(v_flex().gap_1().child(self.label("METHOD")).child(methods))
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        self.toggle_chip("ddl-index-unique", "UNIQUE", dialog.unique)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(d) = this.dialog_mut() {
                                    d.unique = !d.unique;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        self.toggle_chip("ddl-index-conc", "CONCURRENTLY", dialog.concurrently)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(d) = this.dialog_mut() {
                                    d.concurrently = !d.concurrently;
                                }
                                cx.notify();
                            })),
                    )
                    .child(self.if_not_exists_chip(dialog, cx)),
            )
            .when(dialog.concurrently, |el| {
                el.child(self.muted(
                    "CONCURRENTLY cannot run inside a transaction block: run it on its own.",
                ))
            })
    }

    fn render_sequence_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let seq = &dialog.sequence;
        let mut types = h_flex().gap_1();
        for (idx, ty) in SequenceType::ALL.into_iter().enumerate() {
            types = types.child(
                self.toggle_chip(("ddl-seq-type", idx), ty.sql(), seq.data_type == ty)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.sequence.data_type = ty;
                        }
                        cx.notify();
                    })),
            );
        }
        v_flex()
            .gap_2()
            .child(v_flex().gap_1().child(self.label("TYPE")).child(types))
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("START", &seq.start))
                    .child(self.field("INCREMENT", &seq.increment))
                    .child(self.field("CACHE", &seq.cache)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("MIN VALUE", &seq.min_value))
                    .child(self.field("MAX VALUE", &seq.max_value)),
            )
            .child(self.field("OWNED BY", &seq.owned_by))
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        self.toggle_chip("ddl-seq-cycle", "CYCLE", seq.cycle)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(d) = this.dialog_mut() {
                                    d.sequence.cycle = !d.sequence.cycle;
                                }
                                cx.notify();
                            })),
                    )
                    .child(self.if_not_exists_chip(dialog, cx)),
            )
    }

    fn render_alter_sequence_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let seq = &dialog.sequence;
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(
                        self.toggle_chip("ddl-seq-restart", "RESTART", seq.restart)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(d) = this.dialog_mut() {
                                    d.sequence.restart = !d.sequence.restart;
                                }
                                cx.notify();
                            })),
                    )
                    .child(self.field("RESTART WITH", &seq.restart_with))
                    .child(self.field("INCREMENT", &seq.increment)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("OWNED BY", &seq.owned_by))
                    .child(self.field("NEW OWNER", &dialog.owner)),
            )
    }

    fn render_function_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let f = &dialog.function;
        let border = self.c(self.palette.border);
        let mut args = v_flex().gap_1().child(self.label("ARGUMENTS"));
        for (idx, row) in f.args.iter().enumerate() {
            args = args.child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div().w(zpx(78.)).flex_shrink_0().child(
                            self.toggle_chip(
                                ("ddl-arg-mode", idx),
                                row.mode.sql(),
                                row.mode != ArgMode::In,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(r) =
                                        this.dialog_mut().and_then(|d| d.function.args.get_mut(idx))
                                    {
                                        r.mode = next_arg_mode(r.mode);
                                    }
                                    cx.notify();
                                },
                            )),
                        ),
                    )
                    .child(
                        div().w(zpx(150.)).child(
                            Input::new(&row.name)
                                .aria_label(format!("Name of argument {}", idx + 1))
                                .small(),
                        ),
                    )
                    .child(
                        div().w(zpx(170.)).child(
                            Input::new(&row.data_type)
                                .aria_label(format!("Type of argument {}", idx + 1))
                                .small(),
                        ),
                    )
                    .child(
                        div().flex_1().child(
                            Input::new(&row.default)
                                .aria_label(format!("Default of argument {}", idx + 1))
                                .small(),
                        ),
                    )
                    .child(
                        self.remove_button(("ddl-arg-remove", idx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(d) = this.dialog_mut()
                                    && idx < d.function.args.len()
                                {
                                    d.function.args.remove(idx);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        args = args.child(
            h_flex().child(
                self.icon_label_button("ddl-add-arg", LucideIcon::Plus, "Argument", Btn::Normal)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(d) = this.ddl_dialog.as_mut() {
                            d.add_arg("", "", window, cx);
                        }
                        cx.notify();
                    })),
            ),
        );

        let procedure = dialog.kind == DialogKind::CreateProcedure;
        let mut returns = v_flex().gap_1().child(
            h_flex()
                .gap_1()
                .items_center()
                .child(self.label("RETURNS"))
                .child(
                    self.toggle_chip("ddl-ret-type", "Type", !f.returns_table)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(d) = this.dialog_mut() {
                                d.function.returns_table = false;
                            }
                            cx.notify();
                        })),
                )
                .child(
                    self.toggle_chip("ddl-ret-table", "TABLE", f.returns_table)
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(d) = this.ddl_dialog.as_mut() {
                                d.function.returns_table = true;
                                if d.function.return_columns.is_empty() {
                                    d.add_return_column(window, cx);
                                }
                            }
                            cx.notify();
                        })),
                ),
        );
        if f.returns_table {
            for (idx, row) in f.return_columns.iter().enumerate() {
                returns = returns.child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            div().w(zpx(150.)).child(
                                Input::new(&row.name)
                                    .aria_label(format!("Name of result column {}", idx + 1))
                                    .small(),
                            ),
                        )
                        .child(
                            div().flex_1().child(
                                Input::new(&row.data_type)
                                    .aria_label(format!("Type of result column {}", idx + 1))
                                    .small(),
                            ),
                        )
                        .child(
                            self.remove_button(("ddl-ret-remove", idx))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(d) = this.dialog_mut()
                                        && idx < d.function.return_columns.len()
                                    {
                                        d.function.return_columns.remove(idx);
                                    }
                                    cx.notify();
                                })),
                        ),
                );
            }
            returns = returns.child(
                h_flex().child(
                    self.icon_label_button(
                        "ddl-add-ret",
                        LucideIcon::Plus,
                        "Result column",
                        Btn::Normal,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(d) = this.ddl_dialog.as_mut() {
                            d.add_return_column(window, cx);
                        }
                        cx.notify();
                    })),
                ),
            );
        } else {
            returns = returns.child(Input::new(&f.return_type).aria_label("Return type").small());
        }

        let mut options = h_flex().gap_1().flex_wrap().items_center();
        for (idx, language) in FunctionLanguage::ALL.into_iter().enumerate() {
            options = options.child(
                self.toggle_chip(("ddl-fn-lang", idx), language.sql(), f.language == language)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(d) = this.ddl_dialog.as_mut() {
                            d.set_language(language, window, cx);
                        }
                        cx.notify();
                    })),
            );
        }
        options = options.child(div().w(zpx(8.)));
        // Procedures have no volatility, no STRICT and no result.
        if !procedure {
            for (idx, volatility) in Volatility::ALL.into_iter().enumerate() {
                options = options.child(
                    self.toggle_chip(
                        ("ddl-fn-vol", idx),
                        volatility.sql(),
                        f.volatility == volatility,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.function.volatility = volatility;
                        }
                        cx.notify();
                    })),
                );
            }
            options = options.child(div().w(zpx(8.))).child(
                self.toggle_chip("ddl-fn-strict", "STRICT", f.strict)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.function.strict = !d.function.strict;
                        }
                        cx.notify();
                    })),
            );
        }
        options = options
            .child(
                self.toggle_chip("ddl-fn-definer", "SECURITY DEFINER", f.security_definer)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.function.security_definer = !d.function.security_definer;
                        }
                        cx.notify();
                    })),
            )
            .child(
                self.toggle_chip("ddl-fn-replace", "OR REPLACE", dialog.or_replace)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.or_replace = !d.or_replace;
                        }
                        cx.notify();
                    })),
            );

        v_flex()
            .gap_2()
            .child(args)
            .when(!procedure, |el| el.child(returns))
            .child(v_flex().gap_1().child(self.label("OPTIONS")).child(options))
            .child(self.label("BODY"))
            .child(
                div()
                    .h(zpx(140.))
                    .rounded(zpx(RADIUS))
                    .border_1()
                    .border_color(border)
                    .overflow_hidden()
                    .child(Editor::new(&f.body).aria_label("Body").h(relative(1.0)).bordered(false)),
            )
            .when(f.security_definer, |el| {
                el.child(self.muted(
                    "SECURITY DEFINER runs with the owner's rights: set search_path in the body or qualify every name.",
                ))
            })
    }

    fn render_type_fields(&self, dialog: &DdlDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &dialog.type_fields;
        let mut shapes = h_flex().gap_1().items_center().child(self.label("KIND"));
        for (idx, shape) in TypeShape::ALL.into_iter().enumerate() {
            shapes = shapes.child(
                self.toggle_chip(("ddl-type-shape", idx), shape.label(), t.shape == shape)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(d) = this.ddl_dialog.as_mut() {
                            d.type_fields.shape = shape;
                            if shape == TypeShape::Composite && d.function.args.is_empty() {
                                d.add_arg("", "", window, cx);
                            }
                        }
                        cx.notify();
                    })),
            );
        }
        let detail = match t.shape {
            TypeShape::Enum => v_flex()
                .gap_1()
                .child(self.field("LABELS", &t.labels))
                .child(self.muted(
                    "Labels keep this order. Add values later with ALTER TYPE ... ADD VALUE.",
                )),
            TypeShape::Range => v_flex().gap_1().child(self.field("SUBTYPE", &t.subtype)),
            TypeShape::Composite => {
                let mut rows = v_flex().gap_1().child(self.label("ATTRIBUTES"));
                for (idx, row) in dialog.function.args.iter().enumerate() {
                    rows = rows.child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                div().w(zpx(180.)).child(
                                    Input::new(&row.name)
                                        .aria_label(format!("Name of attribute {}", idx + 1))
                                        .small(),
                                ),
                            )
                            .child(
                                div().flex_1().child(
                                    Input::new(&row.data_type)
                                        .aria_label(format!("Type of attribute {}", idx + 1))
                                        .small(),
                                ),
                            )
                            .child(self.remove_button(("ddl-attr-remove", idx)).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(d) = this.dialog_mut()
                                        && idx < d.function.args.len()
                                    {
                                        d.function.args.remove(idx);
                                    }
                                    cx.notify();
                                }),
                            )),
                    );
                }
                rows.child(
                    h_flex().child(
                        self.icon_label_button(
                            "ddl-add-attr",
                            LucideIcon::Plus,
                            "Attribute",
                            Btn::Normal,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(d) = this.ddl_dialog.as_mut() {
                                d.add_arg("", "", window, cx);
                            }
                            cx.notify();
                        })),
                    ),
                )
            }
        };
        v_flex().gap_2().child(shapes).child(detail)
    }

    /// A chip that flips one boolean of the open dialog.
    fn flag_chip(
        &self,
        id: &'static str,
        label: &'static str,
        on: bool,
        flip: fn(&mut DdlDialog),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.toggle_chip(id, label, on)
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(d) = this.dialog_mut() {
                    flip(d);
                }
                cx.notify();
            }))
    }

    /// Chips of the server's roles that add a name to `input`.
    fn role_chips(
        &self,
        id: &'static str,
        input: &Entity<InputState>,
        public: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut names: Vec<String> = match &self.ws.server_tree.roles {
            Some(Ok(roles)) => roles.iter().map(|r| r.name.clone()).collect(),
            _ => Vec::new(),
        };
        if public {
            names.push("PUBLIC".into());
        }
        let current = parse_list(&value(input, cx));
        let mut chips = h_flex().gap_1().flex_wrap();
        for (idx, name) in names.into_iter().enumerate() {
            let on = current.iter().any(|c| c.eq_ignore_ascii_case(&name));
            let input = input.clone();
            chips = chips.child(self.toggle_chip((id, idx), name.clone(), on).on_click(
                cx.listener(move |_, _, window, cx| {
                    let mut list = parse_list(&value(&input, cx));
                    if let Some(at) = list.iter().position(|c| c.eq_ignore_ascii_case(&name)) {
                        list.remove(at);
                    } else {
                        list.push(name.clone());
                    }
                    let next = list.join(", ");
                    input.update(cx, |input, cx| input.set_value(next, window, cx));
                    cx.notify();
                }),
            ));
        }
        chips
    }

    fn render_role_fields(&self, dialog: &DdlDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let a = &dialog.access;
        let flags = h_flex()
            .gap_1()
            .flex_wrap()
            .child(self.flag_chip(
                "role-login",
                "LOGIN",
                a.login,
                |d| d.access.login ^= true,
                cx,
            ))
            .child(self.flag_chip(
                "role-super",
                "SUPERUSER",
                a.superuser,
                |d| d.access.superuser ^= true,
                cx,
            ))
            .child(self.flag_chip(
                "role-db",
                "CREATEDB",
                a.create_db,
                |d| d.access.create_db ^= true,
                cx,
            ))
            .child(self.flag_chip(
                "role-role",
                "CREATEROLE",
                a.create_role,
                |d| d.access.create_role ^= true,
                cx,
            ))
            .child(self.flag_chip(
                "role-inherit",
                "INHERIT",
                a.inherit,
                |d| d.access.inherit ^= true,
                cx,
            ))
            .child(self.flag_chip(
                "role-repl",
                "REPLICATION",
                a.replication,
                |d| d.access.replication ^= true,
                cx,
            ))
            .child(self.flag_chip(
                "role-rls",
                "BYPASSRLS",
                a.bypass_rls,
                |d| d.access.bypass_rls ^= true,
                cx,
            ));
        v_flex()
            .gap_2()
            .child(v_flex().gap_1().child(self.label("ATTRIBUTES")).child(flags))
            .child(self.field("MEMBER OF", &a.roles))
            .child(self.role_chips("role-member", &a.roles, false, cx))
            .child(self.field("COMMENT", &a.comment))
            .when(a.login, |el| {
                el.child(self.muted(
                    "Passwords never go into scripts or history. Set one afterwards with \\password in psql.",
                ))
            })
    }

    /// Role names as chips that set a single-role field: one click picks a
    /// role, a second clears it.
    fn owner_chips(
        &self,
        id: &'static str,
        input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let names: Vec<String> = match &self.ws.server_tree.roles {
            Some(Ok(roles)) => roles.iter().map(|r| r.name.clone()).collect(),
            _ => Vec::new(),
        };
        let current = value(input, cx);
        let mut chips = h_flex().gap_1().flex_wrap();
        for (idx, name) in names.into_iter().enumerate() {
            let on = current.trim().eq_ignore_ascii_case(&name);
            let input = input.clone();
            chips = chips.child(self.toggle_chip((id, idx), name.clone(), on).on_click(
                cx.listener(move |_, _, window, cx| {
                    let next = if on { String::new() } else { name.clone() };
                    input.update(cx, |input, cx| input.set_value(next, window, cx));
                    cx.notify();
                }),
            ));
        }
        chips
    }

    fn render_column_fields(&self, dialog: &DdlDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let c = &dialog.column;
        let type_changed = value(&c.data_type, cx).trim() != c.before.data_type.trim();
        let mut types = h_flex().gap_1().flex_wrap();
        for (idx, t) in [
            "text",
            "varchar(255)",
            "integer",
            "bigint",
            "numeric(12,2)",
            "boolean",
            "date",
            "timestamptz",
            "uuid",
            "jsonb",
        ]
        .into_iter()
        .enumerate()
        {
            let input = c.data_type.clone();
            let on = value(&input, cx).trim().eq_ignore_ascii_case(t);
            types = types.child(
                self.toggle_chip(("col-type", idx), t, on)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        input.update(cx, |input, cx| input.set_value(t, window, cx));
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
                    .child(self.field("COLUMN", &dialog.name))
                    .child(self.field("RENAME TO", &c.rename_to)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("TYPE", &c.data_type))
                    .child(self.field("DEFAULT", &c.default)),
            )
            .child(types)
            .when(type_changed, |el| el.child(self.field("USING", &c.using)))
            .child(
                h_flex().gap_1().child(self.flag_chip(
                    "col-not-null",
                    "NOT NULL",
                    c.not_null,
                    |d| d.column.not_null ^= true,
                    cx,
                )),
            )
            .child(self.field("COMMENT", &c.comment))
            .child(self.muted(
                "Only what you change is written. A type change rewrites the table and locks it while it runs.",
            ))
    }

    fn render_database_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let d = &dialog.database;
        let mut encodings = h_flex().gap_1();
        for (idx, enc) in ["UTF8", "LATIN1", "SQL_ASCII"].into_iter().enumerate() {
            let input = d.encoding.clone();
            let on = value(&input, cx).eq_ignore_ascii_case(enc);
            encodings = encodings.child(self.toggle_chip(("db-enc", idx), enc, on).on_click(
                cx.listener(move |_, _, window, cx| {
                    let next = if on { "" } else { enc };
                    input.update(cx, |input, cx| input.set_value(next, window, cx));
                    cx.notify();
                }),
            ));
        }
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("DATABASE", &dialog.name))
                    .child(self.field("TEMPLATE", &d.template))
                    .child(self.field("CONNECTION LIMIT", &dialog.access.connection_limit)),
            )
            .child(self.field("OWNER", &dialog.owner))
            .child(self.owner_chips("db-owner", &dialog.owner, cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("ENCODING", &d.encoding))
                    .child(self.field("LOCALE", &d.locale))
                    .child(self.field("TABLESPACE", &d.tablespace)),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(encodings)
                    .child(self.flag_chip(
                        "db-is-template",
                        "IS_TEMPLATE",
                        d.is_template,
                        |d| d.database.is_template ^= true,
                        cx,
                    )),
            )
            .child(self.field("COMMENT", &dialog.access.comment))
            .child(self.muted(
                "A new encoding or locale copies template0. CREATE DATABASE runs on its own, outside any transaction.",
            ))
    }

    fn render_trigger_fields(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let a = &dialog.access;
        let mut timing = h_flex().gap_1();
        for (idx, t) in TriggerTiming::ALL.into_iter().enumerate() {
            timing = timing.child(
                self.toggle_chip(("trg-timing", idx), t.sql(), a.timing == t)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.access.timing = t;
                            if t == TriggerTiming::InsteadOf {
                                d.access.for_each_row = true;
                            }
                        }
                        cx.notify();
                    })),
            );
        }
        let mut events = h_flex().gap_1();
        for (idx, e) in TriggerEvent::ALL.into_iter().enumerate() {
            events = events.child(
                self.toggle_chip(("trg-event", idx), e.sql(), a.events.contains(&e))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            let list = &mut d.access.events;
                            if let Some(at) = list.iter().position(|x| *x == e) {
                                list.remove(at);
                            } else {
                                list.push(e);
                            }
                            if e == TriggerEvent::Truncate && list.contains(&e) {
                                d.access.for_each_row = false;
                            }
                        }
                        cx.notify();
                    })),
            );
        }
        let level = h_flex()
            .gap_1()
            .child(self.flag_chip(
                "trg-row",
                "FOR EACH ROW",
                a.for_each_row,
                |d| d.access.for_each_row = true,
                cx,
            ))
            .child(self.flag_chip(
                "trg-stmt",
                "FOR EACH STATEMENT",
                !a.for_each_row,
                |d| d.access.for_each_row = false,
                cx,
            ));
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_4()
                    .child(v_flex().gap_1().child(self.label("TIMING")).child(timing))
                    .child(v_flex().gap_1().child(self.label("EVENTS")).child(events)),
            )
            .child(v_flex().gap_1().child(self.label("LEVEL")).child(level))
            .child(self.field("UPDATE OF", &a.update_columns))
            .child(self.field("WHEN", &a.condition))
            .child(
                h_flex()
                    .gap_2()
                    .child(self.field("FUNCTION", &a.function))
                    .child(self.field("ARGUMENTS", &a.arguments)),
            )
    }

    fn render_grant_fields(&self, dialog: &DdlDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let a = &dialog.access;
        let mut objects = h_flex().gap_1().flex_wrap();
        for (idx, o) in GrantObject::ALL.into_iter().enumerate() {
            objects = objects.child(
                self.toggle_chip(("grant-object", idx), o.label(), a.object == o)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.access.object = o;
                            d.access.privileges.retain(|p| o.privileges().contains(p));
                        }
                        cx.notify();
                    })),
            );
        }
        let mut privileges = h_flex().gap_1().flex_wrap();
        for (idx, p) in a.object.privileges().iter().copied().enumerate() {
            privileges = privileges.child(
                self.toggle_chip(("grant-priv", idx), p, a.privileges.contains(&p))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            let list = &mut d.access.privileges;
                            if let Some(at) = list.iter().position(|x| *x == p) {
                                list.remove(at);
                            } else {
                                list.push(p);
                            }
                        }
                        cx.notify();
                    })),
            );
        }
        let names = match a.object {
            GrantObject::Schema | GrantObject::AllTables => {
                h_flex().gap_2().child(self.field("SCHEMA", &dialog.schema))
            }
            GrantObject::Function => h_flex()
                .gap_2()
                .child(self.field("SCHEMA", &dialog.schema))
                .child(self.field("FUNCTION", &dialog.name))
                .child(self.field("ARGUMENTS", &a.arguments)),
            _ => h_flex()
                .gap_2()
                .child(self.field("SCHEMA", &dialog.schema))
                .child(self.field("NAME", &dialog.name)),
        };
        v_flex()
            .gap_2()
            .child(v_flex().gap_1().child(self.label("ON")).child(objects))
            .child(names)
            .child(
                v_flex()
                    .gap_1()
                    .child(self.label("PRIVILEGES (none picked: ALL)"))
                    .child(privileges),
            )
            .child(self.field("ROLES", &a.roles))
            .child(self.role_chips("grant-role", &a.roles, true, cx))
            .child(
                h_flex()
                    .gap_1()
                    .child(self.flag_chip(
                        "grant-grant",
                        "GRANT",
                        !a.revoke,
                        |d| d.access.revoke = false,
                        cx,
                    ))
                    .child(self.flag_chip(
                        "grant-revoke",
                        "REVOKE",
                        a.revoke,
                        |d| d.access.revoke = true,
                        cx,
                    ))
                    .child(self.flag_chip(
                        "grant-option",
                        "GRANT OPTION",
                        a.with_grant_option,
                        |d| d.access.with_grant_option ^= true,
                        cx,
                    )),
            )
    }

    fn render_policy_fields(&self, dialog: &DdlDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let a = &dialog.access;
        let mut commands = h_flex().gap_1();
        for (idx, c) in PolicyCommand::ALL.into_iter().enumerate() {
            commands = commands.child(
                self.toggle_chip(("policy-cmd", idx), c.sql(), a.command == c)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialog_mut() {
                            d.access.command = c;
                        }
                        cx.notify();
                    })),
            );
        }
        let kind = h_flex()
            .gap_1()
            .child(self.flag_chip(
                "policy-perm",
                "PERMISSIVE",
                !a.restrictive,
                |d| d.access.restrictive = false,
                cx,
            ))
            .child(self.flag_chip(
                "policy-restr",
                "RESTRICTIVE",
                a.restrictive,
                |d| d.access.restrictive = true,
                cx,
            ));
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_4()
                    .child(v_flex().gap_1().child(self.label("FOR")).child(commands))
                    .child(v_flex().gap_1().child(self.label("KIND")).child(kind)),
            )
            .child(self.field("ROLES", &a.roles))
            .child(self.role_chips("policy-role", &a.roles, true, cx))
            .child(self.field("USING", &a.condition))
            .child(self.field("WITH CHECK", &a.with_check))
            .child(h_flex().child(self.flag_chip(
                "policy-enable",
                "ENABLE ROW LEVEL SECURITY",
                a.enable_rls,
                |d| d.access.enable_rls ^= true,
                cx,
            )))
    }

    pub(super) fn if_not_exists_chip(
        &self,
        dialog: &DdlDialog,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.toggle_chip("ddl-if-not-exists", "IF NOT EXISTS", dialog.if_not_exists)
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(d) = this.dialog_mut() {
                    d.if_not_exists = !d.if_not_exists;
                }
                cx.notify();
            }))
    }

    pub(super) fn render_ddl_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(dialog) = &self.ddl_dialog else {
            return div().into_any_element();
        };
        let border = self.c(self.palette.border);
        let mono = cx.theme().mono_font_family.clone();

        let mut body = v_flex().p_3().gap_2();
        body = match dialog.kind {
            DialogKind::CreateTable => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("SCHEMA", &dialog.schema))
                        .child(self.field("TABLE", &dialog.name)),
                )
                .child(h_flex().child(self.if_not_exists_chip(dialog, cx)))
                .child(self.render_table_columns(dialog, cx)),
            DialogKind::AlterTable => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("SCHEMA", &dialog.schema))
                        .child(self.field("TABLE", &dialog.name)),
                )
                .child(self.render_alter_changes(dialog, cx)),
            DialogKind::CreateIndex => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("SCHEMA", &dialog.schema))
                        .child(self.field("TABLE", &dialog.target))
                        .child(self.field("INDEX NAME", &dialog.name)),
                )
                .child(self.render_index_fields(dialog, cx)),
            DialogKind::CreateView => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("SCHEMA", &dialog.schema))
                        .child(self.field("VIEW", &dialog.name)),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            self.toggle_chip("ddl-view-replace", "OR REPLACE", dialog.or_replace)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(d) = this.dialog_mut() {
                                        d.or_replace = !d.or_replace;
                                        d.materialized &= !d.or_replace;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            self.toggle_chip("ddl-view-mat", "MATERIALIZED", dialog.materialized)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(d) = this.dialog_mut() {
                                        d.materialized = !d.materialized;
                                        d.or_replace &= !d.materialized;
                                    }
                                    cx.notify();
                                })),
                        )
                        .when(dialog.materialized, |el| {
                            el.child(self.if_not_exists_chip(dialog, cx)).child(
                                self.toggle_chip("ddl-view-nodata", "WITH NO DATA", dialog.no_data)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(d) = this.dialog_mut() {
                                            d.no_data = !d.no_data;
                                        }
                                        cx.notify();
                                    })),
                            )
                        }),
                )
                .when(dialog.materialized, |el| {
                    el.child(
                        h_flex()
                            .gap_2()
                            .child(self.field("TABLESPACE (optional)", &dialog.target)),
                    )
                })
                .child(self.label("QUERY"))
                .child(
                    div()
                        .h(zpx(140.))
                        .rounded(zpx(RADIUS))
                        .border_1()
                        .border_color(border)
                        .overflow_hidden()
                        .child(
                            Editor::new(&dialog.query)
                                .aria_label("Query")
                                .h(relative(1.0))
                                .bordered(false),
                        ),
                ),
            DialogKind::CreateSchema => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("SCHEMA", &dialog.name))
                        .child(self.field("OWNER", &dialog.owner)),
                )
                .child(h_flex().child(self.if_not_exists_chip(dialog, cx))),
            DialogKind::AlterSchema => body.child(
                h_flex()
                    .gap_2()
                    .child(self.field("SCHEMA", &dialog.name))
                    .child(self.field("NEW NAME", &dialog.target))
                    .child(self.field("NEW OWNER", &dialog.owner)),
            ),
            DialogKind::CreateSequence => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("SCHEMA", &dialog.schema))
                        .child(self.field("SEQUENCE", &dialog.name)),
                )
                .child(self.render_sequence_fields(dialog, cx)),
            DialogKind::AlterSequence => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("SCHEMA", &dialog.schema))
                        .child(self.field("SEQUENCE", &dialog.name)),
                )
                .child(self.render_alter_sequence_fields(dialog, cx)),
            DialogKind::CreateFunction => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("SCHEMA", &dialog.schema))
                        .child(self.field("FUNCTION", &dialog.name)),
                )
                .child(self.render_function_fields(dialog, cx)),
            DialogKind::CreateProcedure => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("SCHEMA", &dialog.schema))
                        .child(self.field("PROCEDURE", &dialog.name)),
                )
                .child(self.render_function_fields(dialog, cx)),
            DialogKind::CreateType => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("SCHEMA", &dialog.schema))
                        .child(self.field("TYPE", &dialog.name)),
                )
                .child(self.render_type_fields(dialog, cx)),
            DialogKind::CreateRole => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("ROLE", &dialog.name))
                        .child(self.field("CONNECTION LIMIT", &dialog.access.connection_limit))
                        .child(self.field("VALID UNTIL", &dialog.access.valid_until)),
                )
                .child(self.render_role_fields(dialog, cx)),
            DialogKind::CreateTrigger => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("SCHEMA", &dialog.schema))
                        .child(self.field("TABLE", &dialog.target))
                        .child(self.field("TRIGGER", &dialog.name)),
                )
                .child(self.render_trigger_fields(dialog, cx)),
            DialogKind::Grant => body.child(self.render_grant_fields(dialog, cx)),
            DialogKind::CreateDatabase => body.child(self.render_database_fields(dialog, cx)),
            DialogKind::AlterColumn => body.child(self.render_column_fields(dialog, cx)),
            DialogKind::ExportData | DialogKind::ImportData => {
                body.child(self.render_copy_fields(dialog, cx))
            }
            DialogKind::FilterRows => body.child(self.render_filter_fields(dialog, cx)),
            DialogKind::AlterDatabase => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("DATABASE", &dialog.name))
                        .child(self.field("NEW NAME", &dialog.target))
                        .child(self.field("CONNECTION LIMIT", &dialog.access.connection_limit)),
                )
                .child(self.field("NEW OWNER", &dialog.owner))
                .child(self.owner_chips("db-owner", &dialog.owner, cx))
                .child(self.field("COMMENT", &dialog.access.comment)),
            DialogKind::CreatePolicy => body
                .child(
                    h_flex()
                        .gap_2()
                        .child(self.field("SCHEMA", &dialog.schema))
                        .child(self.field("TABLE", &dialog.target))
                        .child(self.field("POLICY", &dialog.name)),
                )
                .child(self.render_policy_fields(dialog, cx)),
            DialogKind::CreateDomain => body.child(self.render_create_domain_fields(dialog, cx)),
            DialogKind::AlterDomain => body.child(self.render_alter_domain_fields(dialog, cx)),
            DialogKind::CreateRule => body.child(self.render_rule_fields(dialog, cx)),
            DialogKind::CreateEventTrigger => {
                body.child(self.render_event_trigger_fields(dialog, cx))
            }
            DialogKind::CreateExtension => {
                body.child(self.render_create_extension_fields(dialog, cx))
            }
            DialogKind::UpdateExtension => {
                body.child(self.render_update_extension_fields(dialog, cx))
            }
            DialogKind::DropExtension => body.child(self.render_drop_extension_fields(dialog, cx)),
            DialogKind::CreateServer => body.child(self.render_server_fields(dialog, cx)),
            DialogKind::CreateUserMapping => {
                body.child(self.render_user_mapping_fields(dialog, cx))
            }
            DialogKind::CreateForeignTable => {
                body.child(self.render_foreign_table_fields(dialog, cx))
            }
        };

        let preview = dialog.sql(cx);
        let mut preview_block = v_flex()
            .px_3()
            .py_2()
            .gap_0p5()
            .border_t_1()
            .border_color(border)
            .bg(self.c(self.palette.bg0))
            .child(self.label("SQL PREVIEW"));
        match &preview {
            Ok(sql) => {
                let mut code = v_flex().text_small().font_family(mono);
                for line in sql.lines() {
                    code = code.child(div().child(line.to_string()));
                }
                preview_block = preview_block.child(code).children(self.lock_summaries(sql));
            }
            Err(why) => {
                preview_block = preview_block.child(
                    div()
                        .text_small()
                        .text_color(self.c(self.palette.warn))
                        .child(why.clone()),
                );
            }
        }
        let ready = preview.is_ok();
        let read_only =
            self.ws.access_mode == AccessMode::Read && dialog.kind != DialogKind::FilterRows;
        let copying = matches!(dialog.kind, DialogKind::ExportData | DialogKind::ImportData);
        let footer_note = match dialog.kind {
            DialogKind::ExportData => "Pick where to save the file next.".to_string(),
            DialogKind::ImportData if read_only => {
                "Switch from READ to WRITE to import.".to_string()
            }
            DialogKind::ImportData => "Pick the file to read next.".to_string(),
            DialogKind::FilterRows => {
                "Opens in a new tab and runs. It only reads, so READ mode is fine.".to_string()
            }
            _ => format!(
                "Runs in a new tab in {} mode, with the usual checks and audit log.",
                mode_label(self.ws.access_mode)
            ),
        };
        let file_blocked = !ready || (dialog.kind == DialogKind::ImportData && read_only);

        self.dialog_backdrop("ddl-backdrop", BotSurface::DdlDialog, cx)
            .flex()
            .justify_center()
            .items_start()
            .pt(zpx(TITLE_BAR_H + 8.))
            .on_click(cx.listener(|this, _, _, cx| this.close_ddl_dialog(cx)))
            .child(
                v_flex()
                    .id("ddl-box")
                    .key_context("DdlDialog")
                    .w(zpx(820.))
                    .max_w(relative(0.96))
                    .max_h(zpx(640.))
                    .bg(self.c(self.palette.bg1))
                    .rounded(zpx(10.))
                    .border_1()
                    .border_color(self.c(self.palette.border_strong))
                    .shadow_lg()
                    .overflow_hidden()
                    .capture_action(cx.listener(|this, _: &InputEscape, _, cx| {
                        cx.stop_propagation();
                        this.close_ddl_dialog(cx);
                    }))
                    // Clicks inside must not close the dialog.
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .h(zpx(36.))
                            .flex_shrink_0()
                            .px_3()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(border)
                            .child(
                                Icon::new(if dialog.kind == DialogKind::FilterRows {
                                    LucideIcon::Funnel
                                } else {
                                    LucideIcon::Plus
                                })
                                .size(zpx(14.))
                                .text_color(self.c(self.palette.accent)),
                            )
                            .child(div().flex_1().text_ui().child(dialog.kind.title()))
                            .children(self.bot_tag(BotSurface::DdlDialog))
                            .child(
                                self.icon_button_sized(
                                    "ddl-close",
                                    LucideIcon::X,
                                    "Close (Esc)",
                                    false,
                                    22.,
                                    14.,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.close_ddl_dialog(cx))),
                            ),
                    )
                    .child(
                        div()
                            .id("ddl-scroll")
                            .flex_1()
                            .min_h_0()
                            .scrolls("ddl-scroll")
                            .child(body)
                            .child(preview_block),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .border_t_1()
                            .border_color(border)
                            .child(self.muted(footer_note))
                            .child(div().flex_1())
                            .child(
                                self.button("ddl-cancel", "Cancel", Btn::Normal).on_click(
                                    cx.listener(|this, _, _, cx| this.close_ddl_dialog(cx)),
                                ),
                            )
                            .when(copying, |el| {
                                let label = if dialog.kind == DialogKind::ImportData
                                    && dialog.copy.format.is_structured()
                                {
                                    "Import"
                                } else {
                                    "Choose file…"
                                };
                                el.child(
                                    self.button(
                                        "ddl-file",
                                        label,
                                        if file_blocked {
                                            Btn::Normal
                                        } else {
                                            Btn::Primary
                                        },
                                    )
                                    .when(file_blocked, |el| el.opacity(0.5))
                                    .on_click(cx.listener(
                                        |this, _, window, cx| {
                                            this.finish_copy_dialog(window, cx);
                                        },
                                    )),
                                )
                            })
                            .when(!copying, |el| {
                                el.child(
                                    self.button("ddl-open", "Open in editor", Btn::Normal)
                                        .when(!ready, |el| el.opacity(0.5))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.finish_ddl_dialog(false, window, cx);
                                        })),
                                )
                                .child(
                                    self.button(
                                        "ddl-run",
                                        "Run",
                                        if ready && !read_only {
                                            Btn::Primary
                                        } else {
                                            Btn::Normal
                                        },
                                    )
                                    .when(!ready || read_only, |el| el.opacity(0.5))
                                    .on_click(cx.listener(
                                        |this, _, window, cx| {
                                            this.finish_ddl_dialog(true, window, cx);
                                        },
                                    )),
                                )
                            }),
                    )
                    .children(self.bot_ring(BotSurface::DdlDialog, 9.)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_column_lists_keep_sort_order_and_case() {
        assert_eq!(
            index_columns("customer_id, \"Created At\" DESC, Name asc,, "),
            vec![
                IndexColumn {
                    name: "customer_id".into(),
                    descending: false
                },
                IndexColumn {
                    name: "\"Created At\"".into(),
                    descending: true
                },
                IndexColumn {
                    name: "Name".into(),
                    descending: false
                },
            ]
        );
        assert_eq!(
            split_qualified(" public . orders "),
            ("public".into(), "orders".into())
        );
        assert_eq!(split_qualified("orders"), (String::new(), "orders".into()));
    }

    #[test]
    fn fk_actions_cycle_through_every_option() {
        let mut action = FkAction::NoAction;
        for _ in 0..FkAction::ALL.len() {
            action = next_fk_action(action);
        }
        assert_eq!(action, FkAction::NoAction);
    }

    #[test]
    fn arg_modes_cycle_through_every_option() {
        let mut mode = ArgMode::In;
        let mut seen = Vec::new();
        for _ in 0..ArgMode::ALL.len() {
            mode = next_arg_mode(mode);
            seen.push(mode);
        }
        assert_eq!(mode, ArgMode::In);
        assert_eq!(seen.len(), 4);
    }
}
