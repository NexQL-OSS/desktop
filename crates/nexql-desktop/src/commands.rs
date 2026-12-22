//! Every command of the window in one table: what it is called, what it does
//! and its default shortcut. The palette, `keymap.json`, the shortcuts window
//! and the tooltips all read it, so they cannot disagree.

use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::{
    Action, App, KeyBinding, KeyBindingContextPredicate, KeyBindingMetaIndex, Keystroke, NoAction,
};

use crate::app::PanelAlign;
use crate::palette::{PaletteAction, PanelPage};

/// The action behind every shortcut. It names its [`Command`] by id.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = nexql_workspace, no_json)]
pub struct RunCommand {
    pub id: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    General,
    Query,
    Tabs,
    Connections,
    Results,
    Layout,
    GoTo,
    Settings,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Query => "Query",
            Self::Tabs => "Tabs and notebooks",
            Self::Connections => "Connections",
            Self::Results => "Results",
            Self::Layout => "Layout",
            Self::GoTo => "Go to",
            Self::Settings => "Settings",
        }
    }
}

pub struct Command {
    /// The name in `keymap.json`. Never rename one: people's files use it.
    pub id: &'static str,
    pub label: &'static str,
    pub about: &'static str,
    pub group: Group,
    /// Default shortcut; two strokes make a chord.
    pub keys: &'static str,
    pub action: PaletteAction,
    /// Listed in the command palette.
    pub in_palette: bool,
}

const fn c(
    id: &'static str,
    label: &'static str,
    about: &'static str,
    group: Group,
    keys: &'static str,
    action: PaletteAction,
    in_palette: bool,
) -> Command {
    Command {
        id,
        label,
        about,
        group,
        keys,
        action,
        in_palette,
    }
}

/// `Ctrl+G` goes somewhere, `Ctrl+L` changes the layout, `Ctrl+E` edits or
/// exports results. `Ctrl+Alt` with a letter is avoided: on Windows that is
/// AltGr, which types characters.
pub static COMMANDS: &[Command] = &[
    c(
        "palette",
        "Command palette",
        "Commands, themes, connections and objects",
        Group::General,
        "ctrl-k",
        PaletteAction::TogglePalette,
        false,
    ),
    c(
        "shortcuts",
        "Keyboard shortcuts",
        "Search and change every shortcut",
        Group::General,
        "f1",
        PaletteAction::OpenShortcuts,
        true,
    ),
    c(
        "find_object",
        "Find object",
        "Search tables, views and functions",
        Group::General,
        "ctrl-p",
        PaletteAction::OpenPalette("@"),
        true,
    ),
    c(
        "close_overlay",
        "Close dialog or notification",
        "Closes what is on top",
        Group::General,
        "escape",
        PaletteAction::CloseOverlay,
        false,
    ),
    c(
        "toast_primary",
        "Notification: first button",
        "Press the first button of the newest notification",
        Group::General,
        "alt-1",
        PaletteAction::PressToast(0),
        false,
    ),
    c(
        "toast_secondary",
        "Notification: second button",
        "Press the second button of the newest notification",
        Group::General,
        "alt-2",
        PaletteAction::PressToast(1),
        false,
    ),
    c(
        "switch_theme",
        "Switch theme",
        "Pick a theme from the palette",
        Group::General,
        "ctrl-g t",
        PaletteAction::OpenPalette(":"),
        true,
    ),
    c(
        "run",
        "Run query",
        "Run the selection, or the statement at the cursor",
        Group::Query,
        "ctrl-enter",
        PaletteAction::RunQuery,
        true,
    ),
    c(
        "explain",
        "Explain plan",
        "Show the plan without running the query",
        Group::Query,
        "ctrl-shift-enter",
        PaletteAction::ExplainQuery,
        true,
    ),
    c(
        "explain_analyze",
        "Explain analyze",
        "Run a read-only query and show timings",
        Group::Query,
        "ctrl-alt-enter",
        PaletteAction::ExplainAnalyze,
        true,
    ),
    c(
        "cancel_query",
        "Cancel running query",
        "Ask the server to stop it",
        Group::Query,
        "ctrl-shift-x",
        PaletteAction::CancelQuery,
        true,
    ),
    c(
        "save_query",
        "Save query",
        "Keep the active tab under Saved queries",
        Group::Query,
        "ctrl-s",
        PaletteAction::SaveQuery,
        true,
    ),
    c(
        "format_sql",
        "Format SQL",
        "Lay out the selection or the whole tab",
        Group::Query,
        "ctrl-shift-f",
        PaletteAction::FormatSql,
        true,
    ),
    c(
        "toggle_comment",
        "Toggle comment",
        "Comment or uncomment the line or selected lines",
        Group::Query,
        "ctrl-/",
        PaletteAction::ToggleComment,
        true,
    ),
    c(
        "find",
        "Find",
        "Find in the SQL editor or notebook",
        Group::Query,
        "ctrl-f",
        PaletteAction::Find,
        true,
    ),
    c(
        "replace",
        "Replace",
        "Find and replace in the SQL editor or notebook",
        Group::Query,
        "ctrl-h",
        PaletteAction::Replace,
        true,
    ),
    c(
        "find_next",
        "Find next",
        "Go to the next match",
        Group::Query,
        "f3",
        PaletteAction::FindNext,
        true,
    ),
    c(
        "find_previous",
        "Find previous",
        "Go to the previous match",
        Group::Query,
        "shift-f3",
        PaletteAction::FindPrevious,
        true,
    ),
    c(
        "new_window",
        "New window",
        "Another window with its own tabs and connections",
        Group::Tabs,
        "ctrl-shift-w",
        PaletteAction::NewWindow,
        true,
    ),
    c(
        "new_tab",
        "New SQL tab",
        "Open a new query editor tab",
        Group::Tabs,
        "ctrl-t",
        PaletteAction::NewTab,
        true,
    ),
    c(
        "open_notebook_file",
        "Open notebook file",
        "Load a .pgsql file",
        Group::Tabs,
        "ctrl-o",
        PaletteAction::OpenNotebookFile,
        true,
    ),
    c(
        "close_tab",
        "Close tab or page",
        "Back to the editor, or close the active tab",
        Group::Tabs,
        "ctrl-w",
        PaletteAction::CloseTab,
        true,
    ),
    c(
        "next_tab",
        "Next tab",
        "Show the SQL tab to the right",
        Group::Tabs,
        "ctrl-tab",
        PaletteAction::StepTab(1),
        true,
    ),
    c(
        "previous_tab",
        "Previous tab",
        "Show the SQL tab to the left",
        Group::Tabs,
        "ctrl-shift-tab",
        PaletteAction::StepTab(-1),
        true,
    ),
    c(
        "new_notebook",
        "New notebook",
        "Start an empty .pgsql notebook",
        Group::Tabs,
        "ctrl-shift-n",
        PaletteAction::NewNotebook,
        true,
    ),
    c(
        "refresh_schema",
        "Refresh schema",
        "Read tables and functions again",
        Group::Connections,
        "ctrl-shift-r",
        PaletteAction::RefreshSchema,
        true,
    ),
    c(
        "switch_connection",
        "Switch connection",
        "Pick a saved connection",
        Group::Connections,
        "ctrl-shift-o",
        PaletteAction::OpenPalette("#"),
        true,
    ),
    c(
        "new_connection",
        "New connection",
        "Open the connection form",
        Group::Connections,
        "ctrl-g k",
        PaletteAction::NewConnection,
        true,
    ),
    c(
        "access_mode",
        "Change access mode",
        "Cycle READ, WRITE and ADMIN",
        Group::Connections,
        "ctrl-shift-m",
        PaletteAction::CycleAccessMode,
        true,
    ),
    c(
        "reconnect",
        "Reconnect",
        "Reconnect the active database connection",
        Group::Connections,
        "ctrl-shift-k",
        PaletteAction::Reconnect,
        true,
    ),
    c(
        "toggle_commit_mode",
        "Toggle commit mode",
        "Switch between Auto commit and Manual commit",
        Group::Connections,
        "ctrl-shift-t m",
        PaletteAction::ToggleCommitMode,
        true,
    ),
    c(
        "commit_transaction",
        "Commit transaction",
        "Commit the open transaction on this connection",
        Group::Query,
        "ctrl-shift-t c",
        PaletteAction::CommitTransaction,
        true,
    ),
    c(
        "rollback_transaction",
        "Rollback transaction",
        "Roll back the open transaction on this connection",
        Group::Query,
        "ctrl-shift-t r",
        PaletteAction::RollbackTransaction,
        true,
    ),
    c(
        "toggle_edit_mode",
        "Toggle row editing",
        "Edit rows of a single-table result",
        Group::Results,
        "ctrl-e r",
        PaletteAction::ToggleEditMode,
        true,
    ),
    c(
        "toggle_value_panel",
        "Toggle cell value panel",
        "Show the selected cell whole: JSON, XML, binary or images",
        Group::Results,
        "ctrl-e v",
        PaletteAction::ToggleValuePanel,
        true,
    ),
    c(
        "export_csv",
        "Export results as CSV",
        "Save the visible result set",
        Group::Results,
        "ctrl-e c",
        PaletteAction::ExportCsv,
        true,
    ),
    c(
        "export_json",
        "Export results as JSON",
        "Save the visible result set",
        Group::Results,
        "ctrl-e j",
        PaletteAction::ExportJson,
        true,
    ),
    c(
        "export_xlsx",
        "Export results as Excel",
        "Save the visible result set as .xlsx",
        Group::Results,
        "ctrl-e x",
        PaletteAction::ExportXlsx,
        true,
    ),
    c(
        "export_sql_insert",
        "Export results as SQL INSERT",
        "Save the visible result set as INSERT statements",
        Group::Results,
        "ctrl-e s",
        PaletteAction::ExportSqlInsert,
        true,
    ),
    c(
        "export_markdown",
        "Export results as Markdown",
        "Save the visible result set as a Markdown table",
        Group::Results,
        "ctrl-e m",
        PaletteAction::ExportMarkdown,
        true,
    ),
    c(
        "export_html",
        "Export results as HTML",
        "Save the visible result set as an HTML table",
        Group::Results,
        "ctrl-e h",
        PaletteAction::ExportHtml,
        true,
    ),
    c(
        "results",
        "Show results",
        "The rows of the last query",
        Group::Results,
        "ctrl-g r",
        PaletteAction::ShowPanel(PanelPage::Results),
        true,
    ),
    c(
        "messages",
        "Show messages",
        "Notices, errors and the log",
        Group::Results,
        "ctrl-g w",
        PaletteAction::ShowPanel(PanelPage::Messages),
        true,
    ),
    c(
        "explain_panel",
        "Show plan",
        "The last query plan",
        Group::Results,
        "ctrl-g x",
        PaletteAction::ShowPanel(PanelPage::Explain),
        true,
    ),
    c(
        "object_panel",
        "Show object details",
        "The object selected in the explorer",
        Group::Results,
        "ctrl-g o",
        PaletteAction::ShowPanel(PanelPage::Object),
        true,
    ),
    c(
        "history",
        "Show query history",
        "Queries run before",
        Group::Results,
        "ctrl-g h",
        PaletteAction::ShowPanel(PanelPage::History),
        true,
    ),
    c(
        "exports",
        "Show exports",
        "Exported files in your data folder",
        Group::Results,
        "ctrl-g u",
        PaletteAction::ShowPanel(PanelPage::Exports),
        true,
    ),
    c(
        "commit_edits",
        "Commit staged edits",
        "Write the staged row edits to the table",
        Group::Results,
        "ctrl-shift-s",
        PaletteAction::CommitEdits,
        true,
    ),
    c(
        "discard_edits",
        "Discard staged edits",
        "Drop the staged row edits",
        Group::Results,
        "ctrl-shift-u",
        PaletteAction::DiscardEdits,
        true,
    ),
    c(
        "zoom_in",
        "Zoom in",
        "Make everything larger",
        Group::Layout,
        "ctrl-=",
        PaletteAction::ZoomIn,
        true,
    ),
    c(
        "zoom_out",
        "Zoom out",
        "Make everything smaller",
        Group::Layout,
        "ctrl--",
        PaletteAction::ZoomOut,
        true,
    ),
    c(
        "zoom_reset",
        "Reset zoom",
        "Back to 100%",
        Group::Layout,
        "ctrl-0",
        PaletteAction::ZoomReset,
        true,
    ),
    c(
        "toggle_sidebar",
        "Toggle sidebar",
        "Show or hide the schema explorer",
        Group::Layout,
        "ctrl-b",
        PaletteAction::ToggleSidebar,
        true,
    ),
    c(
        "toggle_panel",
        "Toggle results panel",
        "Show or hide the panel under the editor",
        Group::Layout,
        "ctrl-j",
        PaletteAction::TogglePanel,
        true,
    ),
    c(
        "maximize_panel",
        "Maximize results panel",
        "Let the results panel fill the editor area",
        Group::Layout,
        "ctrl-shift-j",
        PaletteAction::MaximizePanel,
        true,
    ),
    c(
        "panel_center",
        "Panel layout: Center",
        "Results panel under the editor",
        Group::Layout,
        "ctrl-l c",
        PaletteAction::AlignPanel(PanelAlign::Center),
        true,
    ),
    c(
        "panel_left",
        "Panel layout: Left",
        "Results panel under the explorer and the editor",
        Group::Layout,
        "ctrl-l l",
        PaletteAction::AlignPanel(PanelAlign::Left),
        true,
    ),
    c(
        "panel_right",
        "Panel layout: Right",
        "Results panel under the editor and NexQL Bot",
        Group::Layout,
        "ctrl-l r",
        PaletteAction::AlignPanel(PanelAlign::Right),
        true,
    ),
    c(
        "panel_justify",
        "Panel layout: Justify",
        "Results panel under explorer, editor and NexQL Bot",
        Group::Layout,
        "ctrl-l j",
        PaletteAction::AlignPanel(PanelAlign::Justify),
        true,
    ),
    c(
        "panel_full",
        "Panel layout: Full",
        "Results panel across the whole window",
        Group::Layout,
        "ctrl-l f",
        PaletteAction::AlignPanel(PanelAlign::Full),
        true,
    ),
    c(
        "toggle_assistant",
        "Toggle NexQL Bot",
        "Show or hide the chat",
        Group::Layout,
        "ctrl-shift-b",
        PaletteAction::ToggleAiDrawer,
        true,
    ),
    c(
        "notebooks",
        "Open notebooks",
        "Multi-cell .pgsql runner",
        Group::GoTo,
        "ctrl-g n",
        PaletteAction::OpenNotebooks,
        true,
    ),
    c(
        "dashboard",
        "Open dashboard",
        "Database size, connections, cache hits",
        Group::GoTo,
        "ctrl-g d",
        PaletteAction::OpenDashboard,
        true,
    ),
    c(
        "erd",
        "Open schema ERD",
        "Tables, columns, and foreign-key relationships",
        Group::GoTo,
        "ctrl-g e",
        PaletteAction::OpenErd,
        true,
    ),
    c(
        "activity",
        "Open activity monitor",
        "Sessions in pg_stat_activity",
        Group::GoTo,
        "ctrl-g a",
        PaletteAction::OpenActivityMonitor,
        true,
    ),
    c(
        "locks",
        "Open lock tree",
        "Who is blocking whom",
        Group::GoTo,
        "ctrl-g l",
        PaletteAction::OpenLocks,
        true,
    ),
    c(
        "maintenance",
        "Open table maintenance",
        "VACUUM, ANALYZE, REINDEX",
        Group::GoTo,
        "ctrl-g m",
        PaletteAction::OpenMaintenance,
        true,
    ),
    c(
        "backup",
        "Open backup and restore",
        "Pg_dump and pg_restore",
        Group::GoTo,
        "ctrl-g b",
        PaletteAction::OpenBackupRestore,
        true,
    ),
    c(
        "server_config",
        "Open server configuration",
        "Pg_settings, ALTER SYSTEM and reload",
        Group::GoTo,
        "ctrl-g c",
        PaletteAction::OpenServerConfig,
        true,
    ),
    c(
        "schema_diff",
        "Open schema diff",
        "Compare two schemas and script the changes",
        Group::GoTo,
        "ctrl-g s",
        PaletteAction::OpenSchemaDiff,
        true,
    ),
    c(
        "data_compare",
        "Open data compare",
        "Compare rows of a table or query and generate a sync script",
        Group::GoTo,
        "ctrl-g v",
        PaletteAction::OpenDataCompare,
        true,
    ),
    c(
        "show_dependencies",
        "Show object dependencies",
        "What the selected object depends on and what depends on it",
        Group::GoTo,
        "ctrl-g shift-d",
        PaletteAction::ShowDependencies,
        true,
    ),
    c(
        "data_transfer",
        "Open table transfer",
        "Stream table rows from one connection to another",
        Group::GoTo,
        "ctrl-g y",
        PaletteAction::OpenTransfer,
        true,
    ),
    c(
        "server_log",
        "Open server log",
        "Tail the server's log file over SQL",
        Group::GoTo,
        "ctrl-g g",
        PaletteAction::OpenServerLog,
        true,
    ),
    c(
        "scheduled_jobs",
        "Open scheduled jobs",
        "Manage pg_cron jobs and view pgAgent jobs",
        Group::GoTo,
        "ctrl-g j",
        PaletteAction::OpenScheduledJobs,
        true,
    ),
    c(
        "data_search",
        "Open data search",
        "Search text across table rows",
        Group::GoTo,
        "ctrl-g f",
        PaletteAction::OpenDataSearch,
        true,
    ),
    c(
        "psql",
        "Open psql terminal",
        "Interactive psql on this connection",
        Group::GoTo,
        "ctrl-g p",
        PaletteAction::OpenPsqlPane,
        true,
    ),
    c(
        "settings",
        "Open settings",
        "Every preference, connection and integration",
        Group::Settings,
        "ctrl-,",
        PaletteAction::OpenSettings,
        true,
    ),
    c(
        "settings_appearance",
        "Settings: Appearance",
        "Theme gallery and custom themes",
        Group::Settings,
        "ctrl-g 1",
        PaletteAction::OpenSettingsPage("appearance"),
        true,
    ),
    c(
        "settings_editor",
        "Settings: Editor & keys",
        "Vim preset, autocomplete, keyboard shortcuts",
        Group::Settings,
        "ctrl-g 2",
        PaletteAction::OpenSettingsPage("editor"),
        true,
    ),
    c(
        "settings_connections",
        "Settings: Connections",
        "Add, import and open connections",
        Group::Settings,
        "ctrl-g 3",
        PaletteAction::OpenSettingsPage("connections"),
        true,
    ),
    c(
        "settings_privacy",
        "Settings: Privacy & data",
        "Privacy mode and result memory",
        Group::Settings,
        "ctrl-g 4",
        PaletteAction::OpenSettingsPage("privacy"),
        true,
    ),
    c(
        "settings_ai",
        "Settings: NexQL Bot",
        "Provider, model, API key variable, budget",
        Group::Settings,
        "ctrl-g 5",
        PaletteAction::OpenSettingsPage("ai"),
        true,
    ),
    c(
        "settings_integrations",
        "Settings: Integrations",
        "MCP clients and pg_dump / psql tools",
        Group::Settings,
        "ctrl-g 6",
        PaletteAction::OpenSettingsPage("integrations"),
        true,
    ),
];

/// Ids of commands that are gone. Someone's `keymap.json` may still name one;
/// that is no mistake of theirs, so it is ignored without a message. Never
/// reuse one.
pub const RETIRED: &[&str] = &[
    // The Account page, removed in 0.3.
    "settings_account",
];

/// Command id to shortcut. An empty shortcut means none.
pub type Keymap = BTreeMap<&'static str, String>;

pub fn find(id: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.id == id)
}

pub fn default_keymap() -> Keymap {
    COMMANDS
        .iter()
        .map(|c| (c.id, c.keys.to_string()))
        .collect()
}

/// Whether two shortcuts cannot both work: they are the same, or one is the
/// start of the other, which would make the shorter one wait.
pub fn clash(a: &str, b: &str) -> bool {
    let mut a = a.split_whitespace().peekable();
    let mut b = b.split_whitespace().peekable();
    if a.peek().is_none() || b.peek().is_none() {
        return false;
    }
    a.zip(b).all(|(x, y)| x == y)
}

/// Every command whose shortcut gets in the way of `keys`. The start of a
/// chord gets in the way of all the chords that begin with it.
pub fn conflicts(keymap: &Keymap, id: &str, keys: &str) -> Vec<&'static Command> {
    COMMANDS
        .iter()
        .filter(|c| c.id != id && keymap.get(c.id).is_some_and(|k| clash(k, keys)))
        .collect()
}

/// The first of [`conflicts`], looking only at the commands `among` accepts.
pub fn conflict_among(
    keymap: &Keymap,
    id: &str,
    keys: &str,
    among: impl Fn(&Command) -> bool,
) -> Option<&'static Command> {
    COMMANDS
        .iter()
        .find(|c| c.id != id && among(c) && keymap.get(c.id).is_some_and(|k| clash(k, keys)))
}

/// A pressed key as `keymap.json` writes it, e.g. `ctrl-shift-r`.
pub fn stroke_text(key: &Keystroke) -> String {
    let m = &key.modifiers;
    let mut out = String::new();
    for (held, name) in [
        (m.control, "ctrl-"),
        (m.alt, "alt-"),
        (m.platform, "super-"),
        (m.shift, "shift-"),
    ] {
        if held {
            out.push_str(name);
        }
    }
    out + &key.key
}

/// Shows `ctrl-shift-enter` as `Ctrl Shift Enter`, and a chord's two strokes
/// with a comma between them.
pub fn pretty_keys(keys: &str) -> String {
    keys.split_whitespace()
        .map(|stroke| {
            // The key itself can be a minus: `ctrl--`.
            let (modifiers, key) = match stroke.strip_suffix('-') {
                Some(rest) => (rest.trim_end_matches('-'), "-"),
                None => stroke.rsplit_once('-').unwrap_or(("", stroke)),
            };
            modifiers
                .split('-')
                .filter(|part| !part.is_empty())
                .chain([key])
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => first.to_uppercase().chain(chars).collect(),
                        None => String::new(),
                    }
                })
                .collect::<Vec<String>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether GPUI understands `stroke`.
pub fn is_stroke(stroke: &str, cx: &App) -> bool {
    KeyBinding::load(stroke, Box::new(NoAction), None, false, None, cx).is_ok()
}

const KEY_CONTEXT: &str = "NexqlWorkspace";
/// Marks the bindings made here, to replace them and leave the controls' own.
const OURS: KeyBindingMetaIndex = KeyBindingMetaIndex(0x6e78);

/// Makes `keymap` the shortcuts in force, replacing the ones set before.
/// Works while the app runs. Returns a message for each one that failed.
pub fn apply_keymap(keymap: &Keymap, cx: &mut App) -> Vec<String> {
    let mut problems = Vec::new();
    let mut bindings: Vec<KeyBinding> = cx
        .key_bindings()
        .borrow()
        .bindings()
        .filter(|b| b.meta() != Some(OURS))
        .cloned()
        .collect();
    for command in COMMANDS {
        let Some(keys) = keymap.get(command.id).filter(|k| !k.trim().is_empty()) else {
            continue;
        };
        let run: Box<dyn Action> = Box::new(RunCommand { id: command.id });
        // The second binding hands these keys to psql while it has focus.
        let none: Box<dyn Action> = Box::new(NoAction);
        for (context, action) in [(KEY_CONTEXT, run), ("PsqlTerminal", none)] {
            let predicate = KeyBindingContextPredicate::parse(context).ok().map(Rc::new);
            match KeyBinding::load(keys, action, predicate, false, None, cx) {
                Ok(binding) => bindings.push(binding.with_meta(OURS)),
                Err(err) => problems.push(format!("keymap.json: {keys}: {err}")),
            }
        }
    }
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
    problems
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn every_command_has_its_own_working_shortcut() {
        let keymap = default_keymap();
        assert_eq!(keymap.len(), COMMANDS.len(), "ids are unique");
        for command in COMMANDS {
            assert!(!command.keys.is_empty(), "{} has no shortcut", command.id);
            assert!(!command.label.is_empty() && !command.about.is_empty());
            for stroke in command.keys.split_whitespace() {
                assert!(
                    Keystroke::parse(Box::leak(stroke.to_string().into_boxed_str())).is_ok(),
                    "{stroke}"
                );
            }
            if let Some(other) = conflicts(&keymap, command.id, command.keys).first() {
                panic!("{} and {} share {}", command.id, other.id, command.keys);
            }
        }
        let labels: BTreeSet<_> = COMMANDS.iter().map(|c| c.label).collect();
        assert_eq!(labels.len(), COMMANDS.len(), "labels are unique");
    }

    #[test]
    fn shortcuts_read_like_keys() {
        assert_eq!(pretty_keys("ctrl-shift-enter"), "Ctrl Shift Enter");
        assert_eq!(pretty_keys("ctrl-k ctrl-t"), "Ctrl K, Ctrl T");
        assert_eq!(pretty_keys("ctrl--"), "Ctrl -");
        assert_eq!(pretty_keys("f5"), "F5");
        assert_eq!(pretty_keys(""), "");
    }

    #[test]
    fn a_shortcut_that_starts_another_is_a_clash() {
        assert!(clash("ctrl-g", "ctrl-g d"));
        assert!(clash("ctrl-g d", "ctrl-g d"));
        assert!(!clash("ctrl-g d", "ctrl-g e"));
        assert!(!clash("", "ctrl-g"));
        assert!(!clash("ctrl-g", "ctrl-shift-g"));
    }

    /// A new palette action must get a row here, or it has no shortcut.
    #[test]
    fn every_action_is_a_command() {
        // These name a thing (a theme, a connection, an object), not a command.
        let carries_data = ["SwitchTheme", "SelectConnection", "OpenObject", "OpenHit"];
        let palette = include_str!("palette.rs");
        let body = palette.split("pub enum PaletteAction {").nth(1).unwrap();
        let body = body.split("\n}").next().unwrap();
        let listed: Vec<String> = COMMANDS.iter().map(|c| format!("{:?}", c.action)).collect();
        let mut seen = 0;
        for line in body.lines().map(str::trim) {
            if line.is_empty() || line.starts_with("//") {
                continue;
            }
            let name = line.split(['(', ',']).next().unwrap();
            seen += 1;
            assert!(
                carries_data.contains(&name)
                    || listed.iter().any(|a| a.split('(').next() == Some(name)),
                "PaletteAction::{name} has no row in COMMANDS"
            );
        }
        assert!(seen > 30, "found only {seen} actions");
    }
}
