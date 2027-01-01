use nexql_desktop_engine::DbObject;

use crate::app::PanelAlign;
use crate::commands::COMMANDS;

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
    DryRun,
    LockForecast,
    CancelQuery,
    /// Stops a watch, or starts one at the last interval.
    WatchQuery,
    NewTab,
    NewWindow,
    SaveQuery,
    RefreshSchema,
    OpenSettings,
    /// A page of Settings, by its key (`appearance`, `editor`, `ai`, ...).
    OpenSettingsPage(&'static str),
    OpenDashboard,
    OpenHealth,
    OpenNotifications,
    OpenErd,
    OpenLocks,
    OpenNotebookFile,
    EditCell,
    NextArea,
    PreviousArea,
    ToggleSidebar,
    TogglePanel,
    MaximizePanel,
    AlignPanel(PanelAlign),
    ToggleAiDrawer,
    ToggleEditMode,
    ToggleValuePanel,
    OpenNotebooks,
    OpenActivityMonitor,
    OpenMaintenance,
    OpenBackupRestore,
    OpenServerConfig,
    OpenSchemaDiff,
    OpenServerLog,
    OpenScheduledJobs,
    OpenDataSearch,
    OpenDataCompare,
    /// The selected object's Object tab, with its dependency lists.
    ShowDependencies,
    OpenTransfer,
    OpenPsqlPane,
    ExportCsv,
    ExportJson,
    ExportXlsx,
    ExportSqlInsert,
    ExportMarkdown,
    ExportHtml,
    SwitchTheme(String),
    ToggleAutoTheme,
    OpenChangelog,
    SelectConnection(String),
    OpenObject(u32),
    /// A search result on any connection.
    OpenHit(Box<crate::search::Hit>),
    TogglePalette,
    /// The palette with a scope prefix typed in.
    OpenPalette(&'static str),
    OpenShortcuts,
    CloseOverlay,
    PressToast(usize),
    CloseTab,
    /// Moves along the SQL tabs, wrapping around.
    StepTab(isize),
    NewNotebook,
    NewConnection,
    Reconnect,
    CycleAccessMode,
    ToggleCommitMode,
    CommitTransaction,
    RollbackTransaction,
    ShowPanel(PanelPage),
    CommitEdits,
    DiscardEdits,
    FormatSql,
    ToggleComment,
    Find,
    Replace,
    FindNext,
    FindPrevious,
    ZoomIn,
    ZoomOut,
    ZoomReset,
}

/// A page of the bottom panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelPage {
    Results,
    Explain,
    Object,
    History,
    Messages,
    Exports,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    pub category: PaletteCategory,
    pub label: String,
    pub detail: String,
    pub action: PaletteAction,
    /// Its id in the command table, for showing the shortcut.
    pub command: Option<&'static str>,
}

/// `themes` is `(id, label)`.
pub fn build_palette_items(
    connections: &[String],
    objects: &[DbObject],
    themes: &[(String, String)],
) -> Vec<PaletteItem> {
    let mut items: Vec<PaletteItem> = COMMANDS
        .iter()
        .filter(|c| c.in_palette)
        .map(|c| PaletteItem {
            category: PaletteCategory::Action,
            label: c.label.into(),
            detail: c.about.into(),
            action: c.action.clone(),
            command: Some(c.id),
        })
        .collect();

    items.extend(themes.iter().map(|(id, label)| PaletteItem {
        category: PaletteCategory::Theme,
        label: format!("Theme: {label}"),
        detail: id.clone(),
        action: PaletteAction::SwitchTheme(id.clone()),
        command: None,
    }));
    items.extend(connections.iter().map(|name| PaletteItem {
        category: PaletteCategory::Connection,
        label: format!("Connect: {name}"),
        detail: "Switch connection".into(),
        action: PaletteAction::SelectConnection(name.clone()),
        command: None,
    }));
    items.extend(objects.iter().map(|object| PaletteItem {
        category: PaletteCategory::SchemaObject,
        label: format!("{}.{}", object.schema, object.name),
        detail: object.kind.label().into(),
        action: PaletteAction::OpenObject(object.oid),
        command: None,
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
        assert_eq!(filter_palette_items(&items, ">export", 10).len(), 7);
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
