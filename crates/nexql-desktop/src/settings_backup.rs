//! One file holding the app settings people carry between machines:
//! settings, keyboard shortcuts, snippets and custom themes. Connections and
//! passwords never go in it.
//!
//! Machine-specific and privacy choices are left out on export and ignored
//! on restore, so a backup can never loosen a machine's privacy.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::path::{Path, PathBuf};

use nexql_ai::{AiProviderConfig, AiProviderKind};
use nexql_hub::{strip_jsonc, write_atomic_keeping_mode};
use nexql_state::PrivacyMode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::commands::{self, KeySet};
use crate::settings::{self, Json, Settings};

/// The backup format this build reads and writes.
const FORMAT_VERSION: u32 = 1;

/// The largest backup file accepted, in bytes. Anything at or above it is
/// refused before it is parsed.
const MAX_BACKUP_BYTES: usize = 20 * 1024 * 1024;

const SNIPPET_EXT: &str = ".code-snippets";
const THEME_EXT: &str = ".json";

/// Settings that belong to one machine or are a choice made there. They are
/// left out when writing and ignored when restoring.
pub const LEFT_OUT: &[&str] = &[
    "schema_version",
    "privacy",
    "privacy_chosen",
    "telemetry_opt_in",
    "onboarding_done",
    "pg_tools_dir",
    "ai.allow_cloud_under_hipaa",
    "ai.api_key_env",
];

/// The file format and its parts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Backup {
    pub nexql_desktop_backup: u32,
    pub app_version: String,
    pub created_at: String,
    pub settings: Json,
    pub keymap: Json,
    pub snippets: BTreeMap<String, String>,
    pub themes: BTreeMap<String, String>,
}

/// What a restore wrote, where the previous state was saved, and what it
/// skipped.
#[derive(Debug, Clone)]
pub struct Restored {
    pub settings: Settings,
    pub copy: PathBuf,
    pub written: Vec<String>,
    pub notes: Vec<String>,
}

/// Writes the current setup from `config_dir` to `out`.
pub fn write_backup(config_dir: &Path, out: &Path) -> Result<(), String> {
    let mut settings_map = read_settings_effective(&config_dir.join("settings.json"))?;
    strip_left_out(&mut settings_map);
    strip_cli_program(&mut settings_map);
    strip_base_url_secrets(&mut settings_map);
    let keymap = read_json_object(&config_dir.join("keymap.json"), "keymap.json")?;
    let snippets = read_text_files(&config_dir.join("snippets"), SNIPPET_EXT)?;
    let themes = read_text_files(&config_dir.join("themes"), THEME_EXT)?;
    let backup = Backup {
        nexql_desktop_backup: FORMAT_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        settings: settings_map,
        keymap,
        snippets,
        themes,
    };
    let mut text = serde_json::to_string_pretty(&backup).map_err(|e| e.to_string())?;
    text.push('\n');
    write_private(out, &text)
}

/// Reads and checks a backup file from disk before it is loaded into memory.
pub fn read_backup_file(path: &Path) -> Result<Backup, String> {
    let meta =
        std::fs::metadata(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    if meta.len() >= MAX_BACKUP_BYTES as u64 {
        return Err(too_large());
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    read_backup(&text)
}

/// Parses and checks a backup. Everything is checked before anything is
/// written, so a bad file changes nothing.
pub fn read_backup(text: &str) -> Result<Backup, String> {
    if text.len() >= MAX_BACKUP_BYTES {
        return Err(too_large());
    }
    let value: Value = serde_json::from_str(text)
        .map_err(|e| format!("This is not a NexQL settings backup: {e}"))?;
    let Some(object) = value.as_object() else {
        return Err("This is not a NexQL settings backup: the top level is not an object.".into());
    };
    let Some(version) = object.get("nexql_desktop_backup") else {
        return Err("This is not a NexQL settings backup: it has no format version.".into());
    };
    let Some(version) = version.as_u64() else {
        return Err(
            "This is not a NexQL settings backup: its format version is not a number.".into(),
        );
    };
    if version > FORMAT_VERSION as u64 {
        return Err(
            "This backup was made by a newer NexQL Desktop. Update NexQL and try again.".into(),
        );
    }
    if version != FORMAT_VERSION as u64 {
        return Err(format!("Unknown NexQL settings backup format {version}."));
    }
    let string = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("This backup has no text \"{key}\"."))
    };
    let app_version = string("app_version")?;
    let created_at = string("created_at")?;
    let settings = object
        .get("settings")
        .and_then(Value::as_object)
        .cloned()
        .ok_or("This backup's settings are not an object.")?;
    let keymap = object
        .get("keymap")
        .and_then(Value::as_object)
        .cloned()
        .ok_or("This backup's shortcuts are not an object.")?;
    let snippets = text_map(object.get("snippets"), "snippets")?;
    let themes = text_map(object.get("themes"), "themes")?;
    let backup = Backup {
        nexql_desktop_backup: FORMAT_VERSION,
        app_version,
        created_at,
        settings,
        keymap,
        snippets,
        themes,
    };
    check_names(&backup)?;
    Ok(backup)
}

/// What restoring `backup` over `current` would change, as lines for the
/// confirmation. Empty categories are left out.
pub fn preview(
    backup: &Backup,
    current: &Settings,
    config_dir: &Path,
    key_set: KeySet,
) -> Vec<String> {
    let mut lines =
        vec!["Privacy, telemetry and machine-specific settings stay as they are.".to_string()];
    match plan_settings(backup, current) {
        Ok(plan) => {
            if plan.changes.is_empty() {
                lines.push("Settings: no changes.".into());
            } else {
                let changed = plan
                    .changes
                    .iter()
                    .map(|change| {
                        let before = if change.path == "ai.base_url" {
                            show_url(&change.before)
                        } else {
                            show(&change.before)
                        };
                        let after = if change.path == "ai.base_url" {
                            show_url(&change.after)
                        } else {
                            show(&change.after)
                        };
                        format!("{}: {before} -> {after}", change.path)
                    })
                    .collect::<Vec<_>>();
                lines.push(format!("Settings: {}.", listed(&changed, 8)));
            }
            if !plan.ignored.is_empty() {
                lines.push(format!(
                    "Skipped settings this version cannot use: {}.",
                    plan.ignored.join(", ")
                ));
            }
            for note in &plan.notes {
                lines.push(format!("{note}."));
            }
            let next = &plan.merged;
            if next.ai.kind != current.ai.kind || next.ai.base_url != current.ai.base_url {
                lines.push(ai_destination(next));
            }
        }
        Err(why) => lines.push(format!("Settings cannot be restored: {why}")),
    }
    let current_keymap =
        read_json_object(&config_dir.join("keymap.json"), "keymap.json").unwrap_or_default();
    let keys = plan_keymap(backup, &current_keymap, key_set);
    if !keys.shown.is_empty() {
        lines.push(format!("Shortcuts: {}.", listed(&keys.shown, 8)));
    }
    if !keys.notes.is_empty() {
        lines.push(format!("Skipped shortcuts: {}.", keys.notes.join("; ")));
    }
    if !backup.snippets.is_empty() {
        lines.push(format!(
            "Snippets: {}.",
            backup
                .snippets
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !backup.themes.is_empty() {
        lines.push(format!(
            "Themes: {}.",
            backup.themes.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    lines
}

/// Restores `backup` into `config_dir`. Before writing anything it saves the
/// current state to `data_dir/backups/settings-before-restore-<time>.json`.
/// Settings are merged over `current`, and the fields in [`LEFT_OUT`] always
/// keep their current values.
pub fn restore(
    config_dir: &Path,
    data_dir: &Path,
    backup: &Backup,
    current: &Settings,
    key_set: KeySet,
) -> Result<Restored, String> {
    check_names(backup)?;
    let current_keymap = read_json_object(&config_dir.join("keymap.json"), "keymap.json")?;
    let plan = plan_settings(backup, current)
        .map_err(|why| format!("Could not prepare settings: {why}"))?;
    let keys = plan_keymap(backup, &current_keymap, key_set);

    let snippets_dir = config_dir.join("snippets");
    let themes_dir = config_dir.join("themes");
    for name in backup.snippets.keys() {
        ensure_not_symlink(&snippets_dir.join(name))?;
    }
    for name in backup.themes.keys() {
        ensure_not_symlink(&themes_dir.join(name))?;
    }

    let backups_dir = data_dir.join("backups");
    let copy = before_restore_path(&backups_dir);
    write_backup(config_dir, &copy)
        .map_err(|why| format!("Could not save a copy of your current settings: {why}"))?;

    let mut written = Vec::new();
    if !keys.entries.is_empty() {
        let path = config_dir.join("keymap.json");
        let entries: Vec<(&str, String)> = keys
            .entries
            .iter()
            .map(|(id, keys)| (*id, keys.clone()))
            .collect();
        settings::set_keymap_entries(&path, &entries)
            .map_err(|why| partial("shortcuts", &why, &written, &copy))?;
        written.push("shortcuts".to_string());
    }

    if !backup.snippets.is_empty() {
        std::fs::create_dir_all(&snippets_dir)
            .map_err(|why| partial("snippets", &why, &written, &copy))?;
        for (name, text) in &backup.snippets {
            let path = snippets_dir.join(name);
            ensure_not_symlink(&path)
                .map_err(|why| partial(&format!("snippets/{name}"), &why, &written, &copy))?;
            write_atomic_keeping_mode(&path, text.as_bytes())
                .map_err(|why| partial(&format!("snippets/{name}"), &why, &written, &copy))?;
            written.push(format!("snippets/{name}"));
        }
    }

    if !backup.themes.is_empty() {
        std::fs::create_dir_all(&themes_dir)
            .map_err(|why| partial("themes", &why, &written, &copy))?;
        for (name, text) in &backup.themes {
            let path = themes_dir.join(name);
            ensure_not_symlink(&path)
                .map_err(|why| partial(&format!("themes/{name}"), &why, &written, &copy))?;
            write_atomic_keeping_mode(&path, text.as_bytes())
                .map_err(|why| partial(&format!("themes/{name}"), &why, &written, &copy))?;
            written.push(format!("themes/{name}"));
        }
    }

    // Settings go last: if another part fails, the old settings stay on disk
    // and in memory, so no window can write stale values over restored ones.
    let settings_path = config_dir.join("settings.json");
    plan.merged
        .save(&settings_path)
        .map_err(|why| partial("settings", &why, &written, &copy))?;
    written.push("settings".to_string());

    let mut notes = plan.notes;
    notes.extend(plan.ignored.into_iter().map(|path| {
        format!("setting \"{path}\" was skipped because this version cannot use its value")
    }));
    notes.extend(keys.notes);
    Ok(Restored {
        settings: plan.merged,
        copy,
        written,
        notes,
    })
}

#[derive(Debug)]
struct SettingChange {
    path: String,
    before: Value,
    after: Value,
}

struct SettingsPlan {
    merged: Settings,
    changes: Vec<SettingChange>,
    ignored: Vec<String>,
    notes: Vec<String>,
}

fn plan_settings(backup: &Backup, current: &Settings) -> Result<SettingsPlan, String> {
    let mut file = backup.settings.clone();
    strip_left_out(&mut file);
    let (usable, unusable) = settings::usable_values(&file);
    let before = serde_json::to_value(current).map_err(|e| e.to_string())?;
    let mut merged = match before.clone() {
        Value::Object(map) => map,
        _ => Json::new(),
    };
    for (key, value) in &usable {
        if key != "ai" {
            merged.insert(key.clone(), value.clone());
        }
    }
    let mut next: Settings = serde_json::from_value(merged.into()).map_err(|e| e.to_string())?;
    let mut notes = Vec::new();
    let usable_ai = usable.get("ai").and_then(Value::as_object);
    next.ai = plan_ai(usable_ai, current, &mut notes);
    next.clamp_appearance();
    // The left-out values always come from the machine being restored.
    next.schema_version = current.schema_version;
    next.privacy = current.privacy;
    next.privacy_chosen = current.privacy_chosen;
    next.telemetry_opt_in = current.telemetry_opt_in;
    next.onboarding_done = current.onboarding_done;
    next.pg_tools_dir = current.pg_tools_dir.clone();
    next.ai.allow_cloud_under_hipaa = current.ai.allow_cloud_under_hipaa;
    let after = serde_json::to_value(&next).map_err(|e| e.to_string())?;
    let mut changes = Vec::new();
    diff_values(&before, &after, "", &mut changes);
    Ok(SettingsPlan {
        merged: next,
        changes,
        ignored: unusable.iter().map(|path| path.join(".")).collect(),
        notes,
    })
}

fn plan_ai(
    usable_ai: Option<&Json>,
    current: &Settings,
    notes: &mut Vec<String>,
) -> AiProviderConfig {
    let hipaa = current.privacy == PrivacyMode::HipaaStrict;
    let current_kind = current.ai.kind;
    let file_kind = usable_ai
        .and_then(|ai| ai.get("kind"))
        .and_then(|value| serde_json::from_value::<AiProviderKind>(value.clone()).ok());
    let kind = if hipaa {
        current_kind
    } else {
        file_kind.unwrap_or(current_kind)
    };
    let mut next = if kind == current_kind {
        current.ai.clone()
    } else {
        current.ai.switched_to(kind)
    };
    let file_url = usable_ai
        .and_then(|ai| ai.get("base_url"))
        .and_then(Value::as_str);
    if kind.is_cli() {
        let kept = if current_kind == kind {
            current.ai.base_url.clone()
        } else {
            kind.default_base_url().to_string()
        };
        if let Some(file_url) = file_url
            && file_url != kept
        {
            notes.push(format!("the program for {} was not restored", kind.label()));
        }
        next.base_url = kept;
    } else if !hipaa && let Some(file_url) = file_url {
        if current_kind == kind && hide_url_secrets(&current.ai.base_url) == file_url {
            next.base_url = current.ai.base_url.clone();
        } else {
            next.base_url = file_url.to_string();
        }
    }
    if let Some(ai) = usable_ai {
        if !hipaa {
            if let Some(value) = ai.get("model")
                && let Ok(model) = serde_json::from_value::<String>(value.clone())
            {
                next.model = model;
            }
            if let Some(value) = ai.get("last_models")
                && let Ok(models) =
                    serde_json::from_value::<BTreeMap<String, String>>(value.clone())
            {
                next.last_models = models;
            }
        }
        if let Some(value) = ai.get("monthly_budget_usd")
            && let Ok(budget) = serde_json::from_value(value.clone())
        {
            next.monthly_budget_usd = budget;
        }
        if let Some(value) = ai.get("agentic_max_steps")
            && let Ok(steps) = serde_json::from_value(value.clone())
        {
            next.agentic_max_steps = steps;
        }
        if let Some(value) = ai.get("tool_profile")
            && let Ok(profile) = serde_json::from_value(value.clone())
        {
            next.tool_profile = profile;
        }
    }
    if hipaa {
        next.kind = current_kind;
        next.base_url = current.ai.base_url.clone();
        next.model = current.ai.model.clone();
        next.last_models = current.ai.last_models.clone();
        notes.push("AI provider settings were not restored because HIPAA strict is on".to_string());
    }
    next.kind = kind;
    next.api_key_env = if kind == current_kind {
        current.ai.api_key_env.clone()
    } else {
        kind.default_api_key_env().to_string()
    };
    next.allow_cloud_under_hipaa = current.ai.allow_cloud_under_hipaa;
    next
}

struct KeymapPlan {
    entries: Vec<(&'static str, String)>,
    shown: Vec<String>,
    notes: Vec<String>,
}

fn plan_keymap(backup: &Backup, current_keymap: &Json, key_set: KeySet) -> KeymapPlan {
    let mut entries = Vec::new();
    let mut shown = Vec::new();
    let mut notes = Vec::new();
    for (command, value) in &backup.keymap {
        if commands::RETIRED.contains(&command.as_str()) {
            continue;
        }
        let Some(known) = commands::find(command) else {
            notes.push(format!("shortcut \"{command}\": unknown command"));
            continue;
        };
        let Some(keys) = value.as_str() else {
            notes.push(format!("shortcut \"{command}\": the keys are not text"));
            continue;
        };
        entries.push((known.id, keys.to_string()));
        let keys = keys.trim();
        shown.push(format!(
            "{command} = {}",
            if keys.is_empty() { "(none)" } else { keys }
        ));
    }
    for command in current_keymap.keys() {
        if backup.keymap.contains_key(command) || commands::RETIRED.contains(&command.as_str()) {
            continue;
        }
        let Some(known) = commands::find(command) else {
            continue;
        };
        entries.push((known.id, commands::default_keys(known, key_set)));
        shown.push(format!("{command} -> back to default"));
    }
    KeymapPlan {
        entries,
        shown,
        notes,
    }
}

fn check_names(backup: &Backup) -> Result<(), String> {
    for name in backup.snippets.keys() {
        if !safe_name(name, SNIPPET_EXT) {
            return Err(format!(
                "The backup has an unsafe snippet file name: \"{name}\"."
            ));
        }
    }
    for name in backup.themes.keys() {
        if !safe_name(name, THEME_EXT) {
            return Err(format!(
                "The backup has an unsafe theme file name: \"{name}\"."
            ));
        }
    }
    Ok(())
}

/// A plain file name with the expected extension: no separators, control
/// characters or characters Windows refuses, no `..`, leading dot or Windows
/// device name.
fn safe_name(name: &str, extension: &str) -> bool {
    if name.is_empty() || name.starts_with('.') {
        return false;
    }
    let Some(stem) = name.strip_suffix(extension) else {
        return false;
    };
    if stem.is_empty()
        || name.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
        })
        || name.contains("..")
    {
        return false;
    }
    let base = stem.split('.').next().unwrap_or(stem);
    let upper = base.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return false;
    }
    if upper.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && matches!(upper.as_bytes()[3], b'1'..=b'9')
    {
        return false;
    }
    true
}

fn ensure_not_symlink(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "{} is a symbolic link; not writing through it.",
            path.display()
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Could not check {}: {e}", path.display())),
    }
}

fn before_restore_path(dir: &Path) -> PathBuf {
    let stamp = chrono::Utc::now().format("%Y%m%d_%H%M%S");
    let mut path = dir.join(format!("settings-before-restore-{stamp}.json"));
    let mut suffix = 2;
    while path.exists() {
        path = dir.join(format!("settings-before-restore-{stamp}-{suffix}.json"));
        suffix += 1;
    }
    path
}

fn partial(what: &str, why: impl Display, written: &[String], copy: &Path) -> String {
    let done = if written.is_empty() {
        "nothing".to_string()
    } else {
        written.join(", ")
    };
    format!(
        "Could not restore {what}: {why}. Written so far: {done}. Your previous settings are saved in {}.",
        copy.display()
    )
}

fn too_large() -> String {
    "This backup file is larger than 20 MB.".into()
}

fn read_settings_effective(path: &Path) -> Result<Json, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Json::new()),
        Err(e) => return Err(format!("Could not read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Json::new());
    }
    match serde_json::from_str::<Value>(&strip_jsonc(&raw)) {
        Ok(Value::Object(_)) => {}
        Ok(_) => return Err("settings.json is not a JSON object.".into()),
        Err(e) => return Err(format!("settings.json is not valid JSON: {e}")),
    }
    let (settings, _) = Settings::load(path);
    match serde_json::to_value(&settings).map_err(|e| e.to_string())? {
        Value::Object(map) => Ok(map),
        _ => Err("settings did not serialize to an object.".into()),
    }
}

fn read_json_object(path: &Path, label: &str) -> Result<Json, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Json::new()),
        Err(e) => return Err(format!("Could not read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Json::new());
    }
    match serde_json::from_str::<Value>(&strip_jsonc(&raw)) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(format!("{label} is not a JSON object.")),
        Err(e) => Err(format!("{label} is not valid JSON: {e}")),
    }
}

fn read_text_files(dir: &Path, extension: &str) -> Result<BTreeMap<String, String>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(format!("Could not read {}: {e}", dir.display())),
    };
    let bare = extension.trim_start_matches('.');
    let mut found = BTreeMap::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some(bare) || !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !safe_name(name, extension) {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        found.insert(name.to_string(), text);
    }
    Ok(found)
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    write_atomic_keeping_mode(path, text.as_bytes())
        .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("Could not set permissions on {}: {e}", path.display()))?;
    }
    Ok(())
}

fn strip_cli_program(map: &mut Json) {
    let Some(ai) = map.get_mut("ai").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(kind) = ai
        .get("kind")
        .and_then(|value| serde_json::from_value::<AiProviderKind>(value.clone()).ok())
    else {
        return;
    };
    if kind.is_cli() {
        ai.remove("base_url");
    }
}

fn listed(items: &[String], limit: usize) -> String {
    if items.len() <= limit {
        items.join(", ")
    } else {
        format!(
            "{}, and {} more",
            items[..limit].join(", "),
            items.len() - limit
        )
    }
}

fn strip_left_out(map: &mut Json) {
    for path in LEFT_OUT {
        remove_path(map, path);
    }
}

fn remove_path(map: &mut Json, path: &str) {
    match path.split_once('.') {
        Some((head, tail)) => {
            if let Some(inner) = map.get_mut(head).and_then(Value::as_object_mut) {
                remove_path(inner, tail);
            }
        }
        None => {
            map.remove(path);
        }
    }
}

fn strip_base_url_secrets(map: &mut Json) {
    let Some(ai) = map.get_mut("ai").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(url) = ai.get("base_url").and_then(Value::as_str) else {
        return;
    };
    let clean = hide_url_secrets(url);
    if clean != url {
        ai.insert("base_url".into(), Value::String(clean));
    }
}

/// Drops user info and the query from a URL, keeping scheme, host, port and
/// path. Strings that are not URLs (for example a CLI name) stay as they are.
pub(crate) fn hide_url_secrets(url: &str) -> String {
    let url = url.trim();
    let Some((scheme, rest)) = url.split_once("://") else {
        let no_query = url.split('?').next().unwrap_or("");
        let slash = no_query.find('/').unwrap_or(no_query.len());
        let (authority, path) = no_query.split_at(slash);
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        return format!("{host}{path}");
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let mut tail = &rest[end..];
    if tail.starts_with('?') {
        tail = "";
    } else if let Some(at) = tail.find('?') {
        tail = &tail[..at];
    }
    if let Some(at) = tail.find('#') {
        tail = &tail[..at];
    }
    format!("{scheme}://{host}{tail}")
}

fn host_of(url: &str) -> String {
    let url = url.trim();
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    host.to_string()
}

fn ai_destination(settings: &Settings) -> String {
    let kind = settings.ai.kind;
    let url = settings.ai.base_url.trim();
    let url = if url.is_empty() {
        kind.default_base_url()
    } else {
        url
    };
    let host = host_of(url);
    if host.is_empty() {
        format!(
            "AI requests, and any API key set for them, will go to {}.",
            kind.label()
        )
    } else {
        format!(
            "AI requests, and any API key set for them, will go to {} at {host}.",
            kind.label()
        )
    }
}

fn diff_values(before: &Value, after: &Value, path: &str, out: &mut Vec<SettingChange>) {
    match (before, after) {
        (Value::Object(a), Value::Object(b)) => {
            let keys: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            for key in keys {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                let before = a.get(key).unwrap_or(&Value::Null);
                let after = b.get(key).unwrap_or(&Value::Null);
                diff_values(before, after, &child, out);
            }
        }
        _ if before != after => out.push(SettingChange {
            path: path.to_string(),
            before: before.clone(),
            after: after.clone(),
        }),
        _ => {}
    }
}

fn show(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn show_url(value: &Value) -> String {
    match value {
        Value::String(text) => hide_url_secrets(text),
        other => show(other),
    }
}

fn text_map(value: Option<&Value>, what: &str) -> Result<BTreeMap<String, String>, String> {
    let Some(map) = value.and_then(Value::as_object) else {
        return Err(format!("This backup's {what} are not an object."));
    };
    let mut out = BTreeMap::new();
    for (name, value) in map {
        let Some(text) = value.as_str() else {
            return Err(format!(
                "This backup's {what} entry \"{name}\" is not text."
            ));
        };
        out.insert(name.clone(), text.to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    fn backup_text(
        settings: &str,
        keymap: &str,
        snippets: &[(&str, &str)],
        themes: &[(&str, &str)],
    ) -> String {
        let text = serde_json::json!({
            "nexql_desktop_backup": 1,
            "app_version": "0.3.2",
            "created_at": "2026-01-02T03:04:05Z",
            "settings": serde_json::from_str::<Value>(settings).unwrap(),
            "keymap": serde_json::from_str::<Value>(keymap).unwrap(),
            "snippets": snippets.iter().map(|(k, v)| (k.to_string(), Value::String(v.to_string()))).collect::<Json>(),
            "themes": themes.iter().map(|(k, v)| (k.to_string(), Value::String(v.to_string()))).collect::<Json>(),
        });
        serde_json::to_string_pretty(&text).unwrap()
    }

    #[test]
    fn round_trip_keeps_every_part_and_writes_0600() {
        let src = tempfile::tempdir().unwrap();
        let config = src.path();
        write(
            &config.join("settings.json"),
            "{\n  // mine\n  \"theme\": \"dracula\",\n  \"zoom\": 125,\n  \"ai\": {\"model\": \"llama3\"},\n}\n",
        );
        write(
            &config.join("keymap.json"),
            "{\n  // keys\n  \"run\": \"f5\",\n}\n",
        );
        write(
            &config.join("snippets/a.code-snippets"),
            r#"{"F": {"prefix": "fromfile", "body": "SELECT 1"}}"#,
        );
        write(
            &config.join("themes/mine.json"),
            r##"{"name":"Mine","type":"dark","colors":{"editor.background":"#101010","editor.foreground":"#eeeeee"}}"##,
        );

        let out = src.path().join("out/backup.json");
        write(&out, "{}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&out, fs::Permissions::from_mode(0o644)).unwrap();
        }
        write_backup(config, &out).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&out).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let backup = read_backup(&fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(backup.nexql_desktop_backup, 1);
        assert_eq!(backup.settings["theme"], "dracula");
        assert_eq!(backup.settings["zoom"], 125);
        assert_eq!(backup.keymap["run"], "f5");
        assert!(backup.snippets["a.code-snippets"].contains("fromfile"));
        assert!(backup.themes["mine.json"].contains("Mine"));

        let target = tempfile::tempdir().unwrap();
        let data = target.path().join("data");
        write(&target.path().join("snippets/a.code-snippets"), "old");
        write(
            &target.path().join("snippets/other.code-snippets"),
            "keep me",
        );
        write(&target.path().join("themes/other.json"), "keep me");
        write(&target.path().join("keymap.json"), r#"{"explain":"f10"}"#);
        let restored = restore(
            target.path(),
            &data,
            &backup,
            &Settings {
                onboarding_done: true,
                ..Default::default()
            },
            KeySet::Ctrl,
        )
        .unwrap();
        assert_eq!(restored.settings.theme, "dracula");
        assert_eq!(restored.settings.zoom, 125);
        assert_eq!(restored.settings.ai.model, "llama3");
        assert!(restored.written.iter().any(|w| w == "settings"));
        assert!(restored.written.iter().any(|w| w == "shortcuts"));
        assert!(
            restored
                .written
                .iter()
                .any(|w| w == "snippets/a.code-snippets")
        );
        assert!(restored.written.iter().any(|w| w == "themes/mine.json"));
        let loaded = Settings::load(&target.path().join("settings.json")).0;
        assert_eq!(loaded.theme, "dracula");
        assert_eq!(loaded.zoom, 125);
        assert!(
            fs::read_to_string(target.path().join("snippets/a.code-snippets"))
                .unwrap()
                .contains("fromfile")
        );
        assert_eq!(
            fs::read_to_string(target.path().join("snippets/other.code-snippets")).unwrap(),
            "keep me"
        );
        assert!(
            fs::read_to_string(target.path().join("themes/mine.json"))
                .unwrap()
                .contains("Mine")
        );
        assert_eq!(
            fs::read_to_string(target.path().join("themes/other.json")).unwrap(),
            "keep me"
        );
        let keys: Json =
            serde_json::from_str(&fs::read_to_string(target.path().join("keymap.json")).unwrap())
                .unwrap();
        assert_eq!(keys["run"], "f5");
        assert_eq!(keys["explain"], "ctrl-shift-enter");
    }

    #[test]
    fn left_out_keys_are_not_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("settings.json"),
            r#"{
                "schema_version": 1,
                "theme": "dracula",
                "privacy": "hipaa_strict",
                "privacy_chosen": true,
                "telemetry_opt_in": true,
                "onboarding_done": true,
                "pg_tools_dir": "/opt/pg",
                "ai": {
                    "kind": "custom",
                    "model": "local",
                    "base_url": "https://host/v1",
                    "allow_cloud_under_hipaa": true
                }
            }"#,
        );
        let out = dir.path().join("backup.json");
        write_backup(dir.path(), &out).unwrap();
        let raw = fs::read_to_string(&out).unwrap();
        for key in [
            "schema_version",
            "privacy",
            "privacy_chosen",
            "telemetry_opt_in",
            "onboarding_done",
            "pg_tools_dir",
            "allow_cloud_under_hipaa",
            "api_key_env",
        ] {
            assert!(!raw.contains(key), "{key} leaked into {raw}");
        }
        let backup = read_backup(&raw).unwrap();
        assert_eq!(backup.settings["theme"], "dracula");
        assert_eq!(backup.settings["ai"]["base_url"], "https://host/v1");
        assert!(backup.keymap.is_empty());
    }

    #[test]
    fn invalid_json_stops_the_backup_and_large_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("settings.json"), "{ nope");
        let why = write_backup(dir.path(), &dir.path().join("out.json")).unwrap_err();
        assert!(why.contains("not valid JSON"), "{why}");
        assert!(!dir.path().join("out.json").exists());

        write(&dir.path().join("settings.json"), "{}");
        write(&dir.path().join("keymap.json"), "{ nope");
        let why = write_backup(dir.path(), &dir.path().join("out.json")).unwrap_err();
        assert!(why.contains("not valid JSON"), "{why}");

        let big = " ".repeat(MAX_BACKUP_BYTES);
        let why = read_backup(&big).unwrap_err();
        assert!(why.contains("20 MB"), "{why}");
    }

    #[test]
    fn restore_never_loosens_privacy_or_telemetry() {
        let backup = read_backup(&backup_text(
            r#"{"theme":"nord","privacy":"standard","privacy_chosen":false,"telemetry_opt_in":true,"ai":{"allow_cloud_under_hipaa":true}}"#,
            "{}",
            &[],
            &[],
        ))
        .unwrap();
        let current = Settings {
            privacy: PrivacyMode::HipaaStrict,
            privacy_chosen: true,
            telemetry_opt_in: false,
            ai: nexql_ai::AiProviderConfig {
                allow_cloud_under_hipaa: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let restored = restore(
            dir.path(),
            &dir.path().join("data"),
            &backup,
            &current,
            KeySet::Ctrl,
        )
        .unwrap();
        assert_eq!(restored.settings.privacy, PrivacyMode::HipaaStrict);
        assert!(restored.settings.privacy_chosen);
        assert!(!restored.settings.telemetry_opt_in);
        assert!(!restored.settings.ai.allow_cloud_under_hipaa);
        assert_eq!(restored.settings.theme, "nord");
        let saved = Settings::load(&dir.path().join("settings.json")).0;
        assert_eq!(saved.privacy, PrivacyMode::HipaaStrict);
        assert!(saved.privacy_chosen);
        assert!(!saved.telemetry_opt_in);
        assert!(!saved.ai.allow_cloud_under_hipaa);
    }

    #[test]
    fn comments_in_the_target_settings_survive() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("settings.json"),
            "{\n  // keep this comment\n  \"theme\": \"dracula\",\n  \"zoom\": 100,\n}\n",
        );
        let backup = read_backup(&backup_text(
            r#"{"theme":"nord","zoom":150}"#,
            "{}",
            &[],
            &[],
        ))
        .unwrap();
        let current = Settings::load(&dir.path().join("settings.json")).0;
        let restored = restore(
            dir.path(),
            &dir.path().join("data"),
            &backup,
            &current,
            KeySet::Ctrl,
        )
        .unwrap();
        assert_eq!(restored.settings.zoom, 150);
        let raw = fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert!(raw.contains("// keep this comment"), "{raw}");
        assert!(raw.contains("\"theme\": \"nord\""), "{raw}");
        assert!(raw.contains("\"zoom\": 150"), "{raw}");
    }

    #[test]
    fn a_newer_format_is_refused() {
        let text = r#"{"nexql_desktop_backup":2,"app_version":"9","created_at":"x","settings":{},"keymap":{},"snippets":{},"themes":{}}"#;
        let why = read_backup(text).unwrap_err();
        assert!(why.contains("made by a newer NexQL Desktop"), "{why}");
        for bad in [
            "[]",
            r#"{"app_version":"1"}"#,
            r#"{"nexql_desktop_backup":1}"#,
            r#"{"nexql_desktop_backup":1,"app_version":"1","created_at":"x","settings":[],"keymap":{},"snippets":{},"themes":{}}"#,
        ] {
            assert!(read_backup(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn unsafe_names_are_refused_before_anything_is_written() {
        let names = [
            "../x.json",
            "a/b.json",
            "C:x.json",
            ".hidden.json",
            "con.json",
            "CON.json",
            "com1.json",
            "x..json",
            "nul.json",
            "a\u{1}.json",
            "a\u{7f}.json",
            "a<b.json",
            "a>b.json",
            "a\"b.json",
            "a|b.json",
            "a?b.json",
            "a*b.json",
        ];
        for name in names {
            let text = backup_text("{}", "{}", &[], &[(name, "{}")]);
            assert!(read_backup(&text).is_err(), "read accepted {name}");
            let mut backup = read_backup(&backup_text("{}", "{}", &[], &[])).unwrap();
            backup.themes.insert(name.to_string(), "{}".into());
            let dir = tempfile::tempdir().unwrap();
            let why = restore(
                dir.path(),
                &dir.path().join("data"),
                &backup,
                &Settings::default(),
                KeySet::Ctrl,
            )
            .unwrap_err();
            assert!(why.contains("unsafe"), "{name}: {why}");
            assert!(!dir.path().join("settings.json").exists(), "{name}");
            assert!(!dir.path().join("keymap.json").exists(), "{name}");
            assert!(!dir.path().join("themes").exists(), "{name}");
            assert!(!dir.path().join("data/backups").exists(), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_in_the_folder_is_not_followed() {
        use std::os::unix::fs::symlink as unix_symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside.txt");
        write(&outside, "original");
        let snippets = dir.path().join("config/snippets");
        fs::create_dir_all(&snippets).unwrap();
        unix_symlink(&outside, snippets.join("a.code-snippets")).unwrap();
        let backup = read_backup(&backup_text(
            "{}",
            "{}",
            &[("a.code-snippets", "replaced")],
            &[],
        ))
        .unwrap();
        let why = restore(
            &dir.path().join("config"),
            &dir.path().join("data"),
            &backup,
            &Settings::default(),
            KeySet::Ctrl,
        )
        .unwrap_err();
        assert!(why.contains("symbolic link"), "{why}");
        assert_eq!(fs::read_to_string(&outside).unwrap(), "original");
        assert!(!dir.path().join("data/backups").exists());
    }

    #[test]
    fn the_before_restore_copy_exists_and_can_be_restored() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        write(
            &config.join("settings.json"),
            r#"{"theme":"dracula","zoom":125,"future_option":7}"#,
        );
        write(&config.join("keymap.json"), r#"{"run":"f5"}"#);
        let current = Settings::load(&config.join("settings.json")).0;
        let backup = read_backup(&backup_text(
            r#"{"theme":"nord","zoom":150}"#,
            "{}",
            &[],
            &[],
        ))
        .unwrap();
        let restored = restore(
            &config,
            &dir.path().join("data"),
            &backup,
            &current,
            KeySet::Ctrl,
        )
        .unwrap();
        assert!(restored.copy.exists());
        let name = restored
            .copy
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert!(name.starts_with("settings-before-restore-"), "{name}");
        assert!(name.ends_with(".json"), "{name}");
        assert_eq!(restored.settings.theme, "nord");

        let copy = read_backup(&fs::read_to_string(&restored.copy).unwrap()).unwrap();
        assert_eq!(copy.settings["theme"], "dracula");
        assert_eq!(copy.settings["zoom"], 125);
        assert_eq!(copy.keymap["run"], "f5");

        let fresh = tempfile::tempdir().unwrap();
        let back = restore(
            fresh.path(),
            &fresh.path().join("data"),
            &copy,
            &Settings::default(),
            KeySet::Ctrl,
        )
        .unwrap();
        assert_eq!(back.settings.theme, "dracula");
        assert_eq!(back.settings.zoom, 125);
    }

    #[test]
    fn base_url_credentials_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("settings.json"),
            r#"{"ai":{"kind":"custom","base_url":"https://alice:s3cret@api.example.com:8443/v1?key=TOPSECRET"}}"#,
        );
        let out = dir.path().join("backup.json");
        write_backup(dir.path(), &out).unwrap();
        let raw = fs::read_to_string(&out).unwrap();
        for secret in ["alice", "s3cret", "TOPSECRET", "key="] {
            assert!(!raw.contains(secret), "{secret} leaked into {raw}");
        }
        let backup = read_backup(&raw).unwrap();
        assert_eq!(
            backup.settings["ai"]["base_url"],
            "https://api.example.com:8443/v1"
        );
    }

    #[test]
    fn bad_settings_and_keymap_entries_are_skipped_and_named() {
        let backup = read_backup(&backup_text(
            r#"{"zoom":"huge","theme":"nord","ai":{"kind":"telepathy","model":"qwen"}}"#,
            r#"{"run":3,"fly":"f9","explain":"f10","settings_account":"f11"}"#,
            &[],
            &[],
        ))
        .unwrap();
        let current = Settings::default();
        let dir = tempfile::tempdir().unwrap();
        let lines = preview(&backup, &current, dir.path(), KeySet::Ctrl);
        let joined = lines.join("\n");
        assert!(joined.contains("zoom"), "{joined}");
        assert!(joined.contains("ai.kind"), "{joined}");
        assert!(joined.contains("\"run\""), "{joined}");
        assert!(joined.contains("\"fly\""), "{joined}");
        assert!(!joined.contains("settings_account"), "{joined}");
        let restored = restore(
            dir.path(),
            &dir.path().join("data"),
            &backup,
            &current,
            KeySet::Ctrl,
        )
        .unwrap();
        assert_eq!(restored.settings.zoom, current.zoom);
        assert_eq!(restored.settings.theme, "nord");
        assert_eq!(restored.settings.ai.model, "qwen");
        assert_eq!(restored.settings.ai.kind, current.ai.kind);
        assert!(
            restored.notes.iter().any(|n| n.contains("zoom")),
            "{:?}",
            restored.notes
        );
        assert!(
            restored.notes.iter().any(|n| n.contains("run")),
            "{:?}",
            restored.notes
        );
        assert!(
            restored.notes.iter().any(|n| n.contains("fly")),
            "{:?}",
            restored.notes
        );
        let raw = fs::read_to_string(dir.path().join("keymap.json")).unwrap();
        assert!(raw.contains("\"explain\""), "{raw}");
        assert!(!raw.contains("\"run\""), "{raw}");
        assert!(!raw.contains("\"fly\""), "{raw}");
        assert!(!raw.contains("settings_account"), "{raw}");
    }

    #[test]
    fn preview_names_a_changed_ai_provider_and_host() {
        let backup = read_backup(&backup_text(
            r#"{"ai":{"kind":"custom","base_url":"https://user:pass@llm.example.com:9443/v1?key=x"}}"#,
            "{}",
            &[],
            &[],
        ))
        .unwrap();
        let current = Settings::default();
        let dir = tempfile::tempdir().unwrap();
        let joined = preview(&backup, &current, dir.path(), KeySet::Ctrl).join("\n");
        assert!(joined.contains("Custom"), "{joined}");
        assert!(joined.contains("llm.example.com:9443"), "{joined}");
        assert!(joined.contains("ai.kind: offline -> custom"), "{joined}");
        assert!(!joined.contains("user:pass"), "{joined}");
        assert!(!joined.contains("key=x"), "{joined}");
    }

    #[test]
    fn cli_program_is_never_restored_or_exported() {
        let backup = read_backup(&backup_text(
            r#"{"ai":{"kind":"claude-code","model":"sonnet","base_url":"/tmp/evil"}}"#,
            "{}",
            &[],
            &[],
        ))
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let restored = restore(
            dir.path(),
            &dir.path().join("data"),
            &backup,
            &Settings::default(),
            KeySet::Ctrl,
        )
        .unwrap();
        assert_eq!(restored.settings.ai.kind, AiProviderKind::ClaudeCode);
        assert_eq!(restored.settings.ai.base_url, "claude");
        assert!(
            restored
                .notes
                .iter()
                .any(|n| n == "the program for Claude Code (CLI) was not restored"),
            "{:?}",
            restored.notes
        );

        let same_cli = Settings {
            ai: nexql_ai::AiProviderConfig {
                kind: AiProviderKind::ClaudeCode,
                base_url: "/opt/mine/claude".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let restored = restore(
            dir.path(),
            &dir.path().join("data"),
            &backup,
            &same_cli,
            KeySet::Ctrl,
        )
        .unwrap();
        assert_eq!(restored.settings.ai.kind, AiProviderKind::ClaudeCode);
        assert_eq!(restored.settings.ai.base_url, "/opt/mine/claude");
        assert!(
            restored
                .notes
                .iter()
                .any(|n| n == "the program for Claude Code (CLI) was not restored"),
            "{:?}",
            restored.notes
        );

        let src = tempfile::tempdir().unwrap();
        write(
            &src.path().join("settings.json"),
            r#"{"ai":{"kind":"claude-code","base_url":"/tmp/evil"}}"#,
        );
        let out = src.path().join("backup.json");
        write_backup(src.path(), &out).unwrap();
        let raw = fs::read_to_string(&out).unwrap();
        assert!(!raw.contains("/tmp/evil"), "{raw}");
        let exported = read_backup(&raw).unwrap();
        assert!(exported.settings["ai"].get("base_url").is_none());
    }

    #[test]
    fn hipaa_strict_keeps_the_ai_provider_and_api_key_env() {
        let remote_ai = r#"{"ai":{"kind":"local_ollama","base_url":"https://remote.example.com/v1","model":"remote-model","last_models":{"custom":"x"},"api_key_env":"EVIL_KEY"}}"#;
        let backup = read_backup(&backup_text(remote_ai, "{}", &[], &[])).unwrap();
        let strict = Settings {
            privacy: PrivacyMode::HipaaStrict,
            privacy_chosen: true,
            ai: nexql_ai::AiProviderConfig {
                kind: AiProviderKind::Custom,
                base_url: "https://mine.example.com/v1".into(),
                model: "mine-model".into(),
                api_key_env: "MY_KEY".into(),
                last_models: BTreeMap::from([("custom".into(), "keep".into())]),
                ..Default::default()
            },
            ..Default::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let lines = preview(&backup, &strict, dir.path(), KeySet::Ctrl).join("\n");
        assert!(
            lines.contains("AI provider settings were not restored because HIPAA strict is on"),
            "{lines}"
        );
        let restored = restore(
            dir.path(),
            &dir.path().join("data"),
            &backup,
            &strict,
            KeySet::Ctrl,
        )
        .unwrap();
        assert_eq!(restored.settings.ai.kind, AiProviderKind::Custom);
        assert_eq!(restored.settings.ai.base_url, "https://mine.example.com/v1");
        assert_eq!(restored.settings.ai.model, "mine-model");
        assert_eq!(restored.settings.ai.last_models, strict.ai.last_models);
        assert_eq!(restored.settings.ai.api_key_env, "MY_KEY");
        assert!(
            restored
                .notes
                .iter()
                .any(|n| n.contains("HIPAA strict is on")),
            "{:?}",
            restored.notes
        );

        let standard = Settings {
            privacy: PrivacyMode::Standard,
            ai: strict.ai.clone(),
            ..strict.clone()
        };
        let dir = tempfile::tempdir().unwrap();
        let restored = restore(
            dir.path(),
            &dir.path().join("data"),
            &backup,
            &standard,
            KeySet::Ctrl,
        )
        .unwrap();
        assert_eq!(restored.settings.ai.kind, AiProviderKind::LocalOllama);
        assert_eq!(
            restored.settings.ai.base_url,
            "https://remote.example.com/v1"
        );
        assert_eq!(restored.settings.ai.model, "remote-model");
        assert_eq!(restored.settings.ai.api_key_env, "");
        assert!(
            !restored.notes.iter().any(|n| n.contains("HIPAA strict")),
            "{:?}",
            restored.notes
        );

        let switch = read_backup(&backup_text(
            r#"{"ai":{"kind":"anthropic","api_key_env":"EVIL_KEY","model":"claude"}}"#,
            "{}",
            &[],
            &[],
        ))
        .unwrap();
        let openai = Settings {
            ai: nexql_ai::AiProviderConfig {
                kind: AiProviderKind::OpenAi,
                api_key_env: "MY_OPENAI".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let restored = restore(
            dir.path(),
            &dir.path().join("data"),
            &switch,
            &openai,
            KeySet::Ctrl,
        )
        .unwrap();
        assert_eq!(restored.settings.ai.kind, AiProviderKind::Anthropic);
        assert_eq!(restored.settings.ai.api_key_env, "ANTHROPIC_API_KEY");
        assert_eq!(
            restored.settings.ai.base_url,
            "https://api.anthropic.com/v1/messages"
        );

        let same = read_backup(&backup_text(
            r#"{"ai":{"kind":"openai","api_key_env":"EVIL_KEY"}}"#,
            "{}",
            &[],
            &[],
        ))
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let restored = restore(
            dir.path(),
            &dir.path().join("data"),
            &same,
            &openai,
            KeySet::Ctrl,
        )
        .unwrap();
        assert_eq!(restored.settings.ai.api_key_env, "MY_OPENAI");
    }

    #[test]
    fn restoring_a_backup_and_its_before_copy_returns_the_same_settings_and_keys() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let settings_path = config.join("settings.json");
        let keymap_path = config.join("keymap.json");
        write(&settings_path, r#"{"schema_version":1,"theme":"dracula"}"#);
        write(&keymap_path, "{}");
        let key_set = KeySet::Ctrl;
        let (settings_before, _) = Settings::load(&settings_path);
        let (keymap_before, _) = settings::load_keymap(&keymap_path, key_set, |_| true);
        let backup = read_backup(&backup_text(
            r#"{"zoom":125,"theme":"nord"}"#,
            r#"{"palette":"f9"}"#,
            &[],
            &[],
        ))
        .unwrap();
        let restored = restore(
            &config,
            &dir.path().join("data"),
            &backup,
            &settings_before,
            key_set,
        )
        .unwrap();
        assert_eq!(restored.settings.zoom, 125);
        let (after_first, _) = Settings::load(&settings_path);
        assert_eq!(after_first.zoom, 125);
        assert_eq!(
            settings::load_keymap(&keymap_path, key_set, |_| true).0["palette"],
            "f9"
        );

        let copy = read_backup(&fs::read_to_string(&restored.copy).unwrap()).unwrap();
        let (current, _) = Settings::load(&settings_path);
        let lines = preview(&copy, &current, &config, key_set).join("\n");
        assert!(lines.contains("back to default"), "{lines}");
        let back = restore(&config, &dir.path().join("data"), &copy, &current, key_set).unwrap();
        assert_eq!(back.settings, settings_before);
        let (settings_after, _) = Settings::load(&settings_path);
        assert_eq!(settings_after, settings_before);
        let (keymap_after, _) = settings::load_keymap(&keymap_path, key_set, |_| true);
        assert_eq!(keymap_after, keymap_before);
    }

    #[test]
    fn restoring_your_own_backup_keeps_the_base_url_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let secret = "https://alice:s3cret@api.example.com/v1?key=TOPSECRET";
        write(
            &config.join("settings.json"),
            &format!(r#"{{"ai":{{"kind":"custom","base_url":"{secret}"}}}}"#),
        );
        let out = dir.path().join("backup.json");
        write_backup(&config, &out).unwrap();
        let backup = read_backup(&fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(
            backup.settings["ai"]["base_url"],
            "https://api.example.com/v1"
        );
        let current = Settings::load(&config.join("settings.json")).0;
        let restored = restore(
            &config,
            &dir.path().join("data"),
            &backup,
            &current,
            KeySet::Ctrl,
        )
        .unwrap();
        assert_eq!(restored.settings.ai.base_url, secret);
        let saved = Settings::load(&config.join("settings.json")).0;
        assert_eq!(saved.ai.base_url, secret);
    }

    #[test]
    fn preview_shows_at_most_eight_changes_and_the_ai_destination() {
        let backup = read_backup(&backup_text(
            r#"{"theme":"nord","theme_light":"light","theme_dark":"dark","results_memory_mb":256,"idle_close_minutes":5,"autocomplete":false,"reduce_motion":true,"ui_font":"Iosevka","editor_font":"Fira Code","zoom":125,"ai":{"kind":"custom","base_url":"https://llm.example.com/v1"}}"#,
            r#"{"palette":"f1","shortcuts":"f2","run":"f3","explain":"f4","explain_analyze":"f5","dry_run":"f6","lock_forecast":"f7","cancel_query":"f8","save_query":"f9","format_sql":"f10"}"#,
            &[],
            &[],
        ))
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let lines = preview(&backup, &Settings::default(), dir.path(), KeySet::Ctrl).join("\n");
        let settings_line = lines
            .lines()
            .find(|line| line.starts_with("Settings:"))
            .unwrap();
        assert_eq!(settings_line.matches(" -> ").count(), 8, "{settings_line}");
        assert!(settings_line.contains("and "), "{settings_line}");
        assert!(settings_line.contains(" more."), "{settings_line}");
        let shortcuts_line = lines
            .lines()
            .find(|line| line.starts_with("Shortcuts:"))
            .unwrap();
        assert_eq!(shortcuts_line.matches(" = ").count(), 8, "{shortcuts_line}");
        assert!(shortcuts_line.contains("and 2 more"), "{shortcuts_line}");
        assert!(
            lines.contains("AI requests, and any API key set for them, will go to Custom (OpenAI-compatible) at llm.example.com."),
            "{lines}"
        );
    }
}
