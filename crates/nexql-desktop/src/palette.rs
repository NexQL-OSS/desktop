use nexql_desktop_engine::DbObject;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteCategory {
    Action,
    Theme,
    Connection,
    SchemaObject,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteAction {
    RunQuery,
    ExplainQuery,
    ExplainAnalyze,
    CancelQuery,
    NewTab,
    SaveQuery,
    RefreshSchema,
    OpenSettings,
    /// A page of Settings, by its key (`appearance`, `editor`, `ai`, ...).
    OpenSettingsPage(&'static str),
    OpenDashboard,
    OpenErd,
    OpenLocks,
    OpenNotebookFile,
    ToggleSidebar,
    TogglePanel,
    MaximizePanel,
    ToggleAiDrawer,
    ToggleEditMode,
    OpenNotebooks,
    OpenActivityMonitor,
    OpenMaintenance,
    OpenBackupRestore,
    OpenServerConfig,
    OpenSchemaDiff,
    OpenPsqlPane,
    ExportCsv,
    ExportJson,
    SwitchTheme(String),
    SelectConnection(String),
    OpenObject(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    pub category: PaletteCategory,
    pub label: String,
    pub detail: String,
    pub action: PaletteAction,
}

const ACTIONS: &[(PaletteAction, &str, &str)] = &[
    (
        PaletteAction::RunQuery,
        "Run query",
        "Execute the active tab (Ctrl+Enter)",
    ),
    (
        PaletteAction::ExplainQuery,
        "Explain plan",
        "Show the plan without running the query",
    ),
    (
        PaletteAction::ExplainAnalyze,
        "Explain analyze",
        "Run a read-only query and show timings",
    ),
    (
        PaletteAction::CancelQuery,
        "Cancel running query",
        "Ask the server to stop it",
    ),
    (
        PaletteAction::NewTab,
        "New SQL tab",
        "Open a new query editor tab",
    ),
    (
        PaletteAction::SaveQuery,
        "Save query",
        "Keep the active tab under Saved queries",
    ),
    (
        PaletteAction::ToggleSidebar,
        "Toggle sidebar",
        "Show or hide the schema explorer",
    ),
    (
        PaletteAction::TogglePanel,
        "Toggle results panel",
        "Show or hide the panel under the editor (Ctrl+J)",
    ),
    (
        PaletteAction::MaximizePanel,
        "Maximize results panel",
        "Let the results panel fill the editor area",
    ),
    (
        PaletteAction::ToggleAiDrawer,
        "Toggle AI drawer",
        "Show or hide the planner drawer",
    ),
    (
        PaletteAction::ToggleEditMode,
        "Toggle row editing",
        "Edit rows of a single-table result",
    ),
    (
        PaletteAction::RefreshSchema,
        "Refresh schema",
        "Read tables and functions again",
    ),
    (
        PaletteAction::OpenSettings,
        "Open settings",
        "Every preference, connection and integration",
    ),
    (
        PaletteAction::OpenSettingsPage("appearance"),
        "Settings: Appearance",
        "Theme gallery and custom themes",
    ),
    (
        PaletteAction::OpenSettingsPage("editor"),
        "Settings: Editor & keys",
        "Vim preset, autocomplete, keyboard shortcuts",
    ),
    (
        PaletteAction::OpenSettingsPage("connections"),
        "Settings: Connections",
        "Add, import and open connections",
    ),
    (
        PaletteAction::OpenSettingsPage("privacy"),
        "Settings: Privacy & data",
        "Privacy mode and result memory",
    ),
    (
        PaletteAction::OpenSettingsPage("ai"),
        "Settings: AI assistant",
        "Provider, model, API key variable, budget",
    ),
    (
        PaletteAction::OpenSettingsPage("integrations"),
        "Settings: Integrations",
        "MCP clients and pg_dump / psql tools",
    ),
    (
        PaletteAction::OpenSettingsPage("account"),
        "Settings: Account",
        "License tier and sync",
    ),
    (
        PaletteAction::OpenNotebooks,
        "Open notebooks",
        "Multi-cell .pgsql runner",
    ),
    (
        PaletteAction::OpenNotebookFile,
        "Open notebook file",
        "Load a .pgsql file",
    ),
    (
        PaletteAction::OpenDashboard,
        "Open dashboard",
        "Database size, connections, cache hits",
    ),
    (
        PaletteAction::OpenErd,
        "Open schema ERD",
        "Tables, columns, and foreign-key relationships",
    ),
    (
        PaletteAction::OpenActivityMonitor,
        "Open activity monitor",
        "Sessions in pg_stat_activity",
    ),
    (
        PaletteAction::OpenLocks,
        "Open lock tree",
        "Who is blocking whom",
    ),
    (
        PaletteAction::OpenMaintenance,
        "Open table maintenance",
        "VACUUM, ANALYZE, REINDEX",
    ),
    (
        PaletteAction::OpenBackupRestore,
        "Open backup and restore",
        "pg_dump and pg_restore",
    ),
    (
        PaletteAction::OpenServerConfig,
        "Open server configuration",
        "pg_settings, ALTER SYSTEM and reload",
    ),
    (
        PaletteAction::OpenSchemaDiff,
        "Open schema diff",
        "compare two schemas and script the changes",
    ),
    (
        PaletteAction::OpenPsqlPane,
        "Open psql terminal",
        "Interactive psql on this connection",
    ),
    (
        PaletteAction::ExportCsv,
        "Export results as CSV",
        "Save the visible result set",
    ),
    (
        PaletteAction::ExportJson,
        "Export results as JSON",
        "Save the visible result set",
    ),
];

/// `themes` is `(id, label)`.
pub fn build_palette_items(
    connections: &[String],
    objects: &[DbObject],
    themes: &[(String, String)],
) -> Vec<PaletteItem> {
    let mut items: Vec<PaletteItem> = ACTIONS
        .iter()
        .map(|(action, label, detail)| PaletteItem {
            category: PaletteCategory::Action,
            label: (*label).into(),
            detail: (*detail).into(),
            action: action.clone(),
        })
        .collect();

    items.extend(themes.iter().map(|(id, label)| PaletteItem {
        category: PaletteCategory::Theme,
        label: format!("Theme: {label}"),
        detail: id.clone(),
        action: PaletteAction::SwitchTheme(id.clone()),
    }));
    items.extend(connections.iter().map(|name| PaletteItem {
        category: PaletteCategory::Connection,
        label: format!("Connect: {name}"),
        detail: "Switch connection".into(),
        action: PaletteAction::SelectConnection(name.clone()),
    }));
    items.extend(objects.iter().map(|object| PaletteItem {
        category: PaletteCategory::SchemaObject,
        label: format!("{}.{}", object.schema, object.name),
        detail: object.kind.label().into(),
        action: PaletteAction::OpenObject(object.oid),
    }));
    items
}

/// Filters palette items with optional leading scope prefix (`>`, `:`, `#`, `@`).
pub fn filter_palette_items(
    items: &[PaletteItem],
    raw_query: &str,
    limit: usize,
) -> Vec<PaletteItem> {
    let trimmed = raw_query.trim();
    let (scope, needle) = if let Some(rest) = trimmed.strip_prefix('>') {
        (Some(PaletteCategory::Action), rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix(':') {
        (Some(PaletteCategory::Theme), rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix('#') {
        (Some(PaletteCategory::Connection), rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix('@') {
        (Some(PaletteCategory::SchemaObject), rest.trim())
    } else {
        (None, trimmed)
    };

    let q = needle.to_ascii_lowercase();
    let mut out = Vec::new();
    for item in items {
        if let Some(cat) = scope
            && item.category != cat
        {
            continue;
        }
        if q.is_empty()
            || item.label.to_ascii_lowercase().contains(&q)
            || item.detail.to_ascii_lowercase().contains(&q)
        {
            out.push(item.clone());
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use nexql_desktop_engine::ObjectKind;

    use super::*;

    #[test]
    fn palette_filters_by_scope_and_text() {
        let objects = [DbObject {
            oid: 7,
            schema: "public".into(),
            name: "orders".into(),
            kind: ObjectKind::Table,
            row_estimate: None,
            arguments: None,
            from_extension: false,
        }];
        let themes = [(
            "nexql-sentinel-prod".to_string(),
            "Sentinel Prod".to_string(),
        )];
        let items = build_palette_items(&["prod".into()], &objects, &themes);
        let found = filter_palette_items(&items, ":sentinel prod", 10);
        assert_eq!(
            found[0].action,
            PaletteAction::SwitchTheme("nexql-sentinel-prod".into())
        );
        assert_eq!(filter_palette_items(&items, ">export", 10).len(), 2);
        assert!(
            filter_palette_items(&items, ">psql", 10)
                .iter()
                .any(|i| i.action == PaletteAction::OpenPsqlPane)
        );
        let objects = filter_palette_items(&items, "@orders", 10);
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].action, PaletteAction::OpenObject(7));
    }
}
