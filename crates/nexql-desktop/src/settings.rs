//! `~/.config/nexql/settings.json` and `keymap.json`. Both accept comments and
//! trailing commas.

use std::collections::BTreeMap;
use std::path::Path;

use nexql_account::UpdateChannel;
use nexql_ai::{AiProviderConfig, AiProviderKind};
use nexql_hub::{patch_jsonc, strip_jsonc, write_atomic_keeping_mode};
use nexql_state::PrivacyMode;
use serde::{Deserialize, Serialize};

use crate::commands::{self, KeySet, Keymap};

pub const DEFAULT_THEME: &str = "nexql-sentinel-prod";
/// The light theme when following the system and none was picked.
pub const DEFAULT_LIGHT_THEME: &str = "nexql-paper-white";

/// The `schema_version` this build writes.
pub const SETTINGS_VERSION: u32 = 1;

pub const UI_FONT_SIZE: f32 = 13.;
pub const UI_FONT_SIZES: (f32, f32) = (11., 18.);
pub const EDITOR_FONT_SIZE: f32 = 13.5;
pub const EDITOR_FONT_SIZES: (f32, f32) = (9., 28.);
pub const INDENT_WIDTHS: (u32, u32) = (1, 8);
/// Rows kept for editor and notebook results when the profile sets no limit;
/// 0 keeps every row.
pub const DEFAULT_ROW_LIMIT: u32 = 10_000;
/// The zoom levels `Ctrl+=` and `Ctrl+-` step through, in percent.
pub const ZOOM_STEPS: [u32; 10] = [70, 80, 90, 100, 110, 125, 150, 175, 200, 250];

/// The next zoom level above (`up`) or below `zoom`, stopping at the ends.
pub fn zoom_step(zoom: u32, up: bool) -> u32 {
    let next = if up {
        ZOOM_STEPS.iter().find(|z| **z > zoom)
    } else {
        ZOOM_STEPS.iter().rev().find(|z| **z < zoom)
    };
    next.copied()
        .unwrap_or(zoom.clamp(ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.len() - 1]))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Version of this file's keys. A key never changes its type or meaning;
    /// a new one is added instead, so older and newer apps can share the file.
    /// A higher number from a newer app is kept; 0 is a file from before 0.3,
    /// which had no version, until it is saved again.
    pub schema_version: u32,
    /// The theme while `theme_mode` is `fixed`.
    pub theme: String,
    /// `system` uses `theme_light` or `theme_dark`, whichever the system asks
    /// for. Anything else reads as `fixed`.
    pub theme_mode: String,
    pub theme_light: String,
    pub theme_dark: String,
    /// Result rows kept in memory before they spill to an encrypted file.
    pub results_memory_mb: u32,
    /// A connection left in the background this long is closed; 0 keeps them
    /// until you disconnect.
    pub idle_close_minutes: u32,
    /// `standard` unless the person turned HIPAA strict on in Settings
    /// (`privacy_chosen` records that they did).
    pub privacy: PrivacyMode,
    /// True once the person picked a privacy mode themselves. Older versions
    /// wrote `hipaa_strict` as an unchosen default, so a saved value without
    /// this flag is not trusted (see `load`).
    pub privacy_chosen: bool,
    pub autocomplete: bool,
    pub onboarding_done: bool,
    pub telemetry_opt_in: bool,
    pub pg_tools_dir: Option<String>,
    pub keymap_preset: String,
    /// On macOS, the modifier of the default shortcuts: `cmd`, or `ctrl` for
    /// the set Linux and Windows use. Anything else reads as `cmd`.
    pub mac_modifier: String,
    pub update_channel: UpdateChannel,
    /// Looks for a new release a few seconds after start and every few hours.
    pub auto_update_check: bool,
    /// Skips entrance transitions and sliding controls.
    pub reduce_motion: bool,
    pub ai: AiProviderConfig,
    /// Interface font family; empty is the system's.
    pub ui_font: String,
    pub ui_font_size: f32,
    /// Font of the editors and every other code; empty is the system's.
    pub editor_font: String,
    pub editor_font_size: f32,
    /// App zoom in percent.
    pub zoom: u32,
    pub indent_width: u32,
    pub indent_tabs: bool,
    pub word_wrap: bool,
    /// Formats SQL when a query or notebook is saved. Off unless asked for.
    pub format_on_save: bool,
    /// Asks for the values of `:name` and `$1` before running SQL that has
    /// them. Off sends the SQL as it is written.
    pub ask_parameters: bool,
    /// Rows kept for editor and notebook results when the connection's
    /// profile sets no Max rows. 0 keeps every row.
    pub default_row_limit: u32,
    /// A system notification when something long ends while NexQL is not
    /// focused.
    pub notify_long_queries: bool,
    /// How long it has to run to count as long.
    pub notify_after_secs: u32,
    /// Opens the last connection when NexQL starts. Off waits until the
    /// person connects.
    pub connect_at_startup: bool,
}

fn default_keymap_preset() -> String {
    "standard".to_string()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_VERSION,
            theme: DEFAULT_THEME.into(),
            theme_mode: "fixed".into(),
            theme_light: DEFAULT_LIGHT_THEME.into(),
            theme_dark: DEFAULT_THEME.into(),
            results_memory_mb: 128,
            idle_close_minutes: 30,
            privacy: PrivacyMode::Standard,
            privacy_chosen: false,
            autocomplete: true,
            onboarding_done: false,
            telemetry_opt_in: false,
            pg_tools_dir: None,
            keymap_preset: default_keymap_preset(),
            mac_modifier: "cmd".into(),
            update_channel: UpdateChannel::Stable,
            auto_update_check: true,
            reduce_motion: false,
            ai: AiProviderConfig::default(),
            ui_font: String::new(),
            ui_font_size: UI_FONT_SIZE,
            editor_font: String::new(),
            editor_font_size: EDITOR_FONT_SIZE,
            zoom: 100,
            indent_width: 2,
            indent_tabs: false,
            word_wrap: true,
            format_on_save: false,
            ask_parameters: true,
            default_row_limit: DEFAULT_ROW_LIMIT,
            notify_long_queries: true,
            notify_after_secs: 10,
            connect_at_startup: false,
        }
    }
}

impl Settings {
    /// What a first run starts with: the defaults, on NexQL AI's free models.
    /// Nothing leaves the machine until the person signs in there. Anyone who
    /// already has a settings file keeps the provider they chose.
    pub fn fresh_install() -> Self {
        Self {
            ai: AiProviderConfig::default().switched_to(AiProviderKind::NexqlFree),
            ..Self::default()
        }
    }

    /// Reads the settings file, each key on its own: a value this version
    /// cannot use falls back to its default, with a warning, and the rest
    /// stays. A file that is not JSON gives the defaults. The file itself is
    /// never overwritten silently.
    pub fn load(path: &Path) -> (Self, Option<String>) {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return (Self::fresh_install(), None);
            }
            Err(e) => {
                return (
                    Self::default(),
                    Some(format!("Could not read {}: {e}", path.display())),
                );
            }
        };
        let file = match serde_json::from_str::<Json>(&strip_jsonc(&raw)) {
            Ok(file) => file,
            Err(e) => {
                return (
                    Self::default(),
                    Some(format!(
                        "{} is not valid, using defaults: {e}",
                        path.display()
                    )),
                );
            }
        };
        let (usable, unusable) = usable_values(&file);
        let mut settings: Self = serde_json::from_value(usable.into()).unwrap_or_default();
        if !file.contains_key("schema_version") {
            settings.schema_version = 0;
        }
        // HipaaStrict used to be the default and was written to the file
        // without the person asking for it. Only a mode they picked
        // (privacy_chosen) is kept.
        if !settings.privacy_chosen {
            settings.privacy = PrivacyMode::Standard;
        } else if unusable.iter().any(|key| key == &["privacy"]) {
            // They asked for something this version does not know: be careful.
            settings.privacy = PrivacyMode::HipaaStrict;
        }
        settings.clamp_appearance();
        let warning = (!unusable.is_empty()).then(|| {
            format!(
                "{}: using the default for {}, because this version cannot use the value there.",
                path.display(),
                unusable
                    .iter()
                    .map(|key| format!("\"{}\"", key.join(".")))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        });
        (settings, warning)
    }

    /// Writes the file. An existing file is edited in place: only changed
    /// values are rewritten, so comments, layout, key order and keys this
    /// version does not know about are kept. Refuses to replace a file it
    /// cannot parse.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut ours = match serde_json::to_value(self).map_err(|e| e.to_string())? {
            serde_json::Value::Object(map) => map,
            _ => return Err("settings did not serialize to an object".into()),
        };
        ours.insert(
            "schema_version".into(),
            self.schema_version.max(SETTINGS_VERSION).into(),
        );
        let existing = match std::fs::read_to_string(path) {
            Ok(raw) if !raw.trim().is_empty() => Some(raw),
            Ok(_) => None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("could not read {}: {e}", path.display())),
        };
        let text = match existing {
            Some(raw) => {
                let mut defaults = match serde_json::to_value(Self::default()) {
                    Ok(serde_json::Value::Object(map)) => map,
                    _ => Json::new(),
                };
                // A value we could not use may come from a newer version:
                // unless it was set since, it stays in the file.
                if let Ok(file) = serde_json::from_str::<Json>(&strip_jsonc(&raw))
                    && let Ok(serde_json::Value::Object(loaded)) =
                        serde_json::to_value(Self::load(path).0)
                {
                    for key in usable_values(&file).1 {
                        if at(&ours, &key) == at(&loaded, &key) {
                            remove(&mut ours, &key);
                        }
                    }
                }
                // Defaults are not added to a file, but its version is.
                defaults.remove("schema_version");
                // A file nobody changed is not touched only for its version.
                if self.schema_version == 0 {
                    let mut only_values = ours.clone();
                    only_values.remove("schema_version");
                    if patch_jsonc(&raw, &only_values, &defaults).is_ok_and(|text| text == raw) {
                        return Ok(());
                    }
                }
                let patched = patch_jsonc(&raw, &ours, &defaults)
                    .map_err(|e| format!("not saving over an invalid {}: {e}", path.display()))?;
                if patched == raw {
                    return Ok(());
                }
                patched
            }
            None => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                let mut text = serde_json::to_string_pretty(&ours).map_err(|e| e.to_string())?;
                text.push('\n');
                text
            }
        };
        write_atomic_keeping_mode(path, text.as_bytes()).map_err(|e| e.to_string())
    }

    /// Someone who used a version before 0.3, on their first start since. The
    /// next save ends it.
    pub fn just_updated_to_0_3(&self) -> bool {
        self.schema_version == 0 && self.onboarding_done
    }

    pub fn follows_system_theme(&self) -> bool {
        self.theme_mode.eq_ignore_ascii_case("system")
    }

    /// The theme to show while the system is dark or light.
    pub fn theme_for(&self, system_dark: bool) -> &str {
        match (self.follows_system_theme(), system_dark) {
            (false, _) => &self.theme,
            (true, true) => &self.theme_dark,
            (true, false) => &self.theme_light,
        }
    }

    /// The default shortcuts in force on this machine.
    #[cfg(test)]
    pub fn key_set(&self) -> KeySet {
        self.key_set_on(cfg!(target_os = "macos"))
    }

    /// The default shortcuts in force, on a Mac or elsewhere.
    pub fn key_set_on(&self, mac: bool) -> KeySet {
        if mac && !self.mac_modifier.eq_ignore_ascii_case("ctrl") {
            KeySet::Cmd
        } else {
            KeySet::Ctrl
        }
    }

    /// Brings hand-edited sizes back into the range the window can draw.
    pub fn clamp_appearance(&mut self) {
        let size = |v: f32, (low, high): (f32, f32), or: f32| {
            if v.is_finite() {
                v.clamp(low, high)
            } else {
                or
            }
        };
        self.ui_font_size = size(self.ui_font_size, UI_FONT_SIZES, UI_FONT_SIZE);
        self.editor_font_size = size(self.editor_font_size, EDITOR_FONT_SIZES, EDITOR_FONT_SIZE);
        self.zoom = self
            .zoom
            .clamp(ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.len() - 1]);
        self.indent_width = self.indent_width.clamp(INDENT_WIDTHS.0, INDENT_WIDTHS.1);
    }

    /// One level of indentation, as the editors and the formatter write it.
    pub fn indent_unit(&self) -> String {
        if self.indent_tabs {
            "\t".into()
        } else {
            " ".repeat(self.indent_width as usize)
        }
    }

    pub fn results_budget_bytes(&self) -> usize {
        self.results_memory_mb as usize * 1024 * 1024
    }
}

pub(crate) type Json = serde_json::Map<String, serde_json::Value>;

/// The entries of a settings file this version can use, and the path of each
/// one it cannot. Values that are objects are looked at key by key too.
pub(crate) fn usable_values(file: &Json) -> (Json, Vec<Vec<String>>) {
    let fits = |map: &Json| serde_json::from_value::<Settings>(map.clone().into()).is_ok();
    if fits(file) {
        return (file.clone(), Vec::new());
    }
    let mut usable = Json::new();
    let mut unusable = Vec::new();
    for (key, value) in file {
        usable.insert(key.clone(), value.clone());
        if fits(&usable) {
            continue;
        }
        usable.remove(key);
        let Some(inner) = value.as_object() else {
            unusable.push(vec![key.clone()]);
            continue;
        };
        let mut kept = Json::new();
        usable.insert(key.clone(), Json::new().into());
        if !fits(&usable) {
            usable.remove(key);
            unusable.push(vec![key.clone()]);
            continue;
        }
        for (name, value) in inner {
            let mut with = kept.clone();
            with.insert(name.clone(), value.clone());
            usable.insert(key.clone(), with.clone().into());
            if fits(&usable) {
                kept = with;
            } else {
                unusable.push(vec![key.clone(), name.clone()]);
            }
        }
        usable.insert(key.clone(), kept.into());
    }
    (usable, unusable)
}

fn at<'a>(map: &'a Json, path: &[String]) -> Option<&'a serde_json::Value> {
    let (first, rest) = path.split_first()?;
    let value = map.get(first)?;
    if rest.is_empty() {
        Some(value)
    } else {
        at(value.as_object()?, rest)
    }
}

fn remove(map: &mut Json, path: &[String]) {
    match path {
        [key] => {
            map.remove(key);
        }
        [key, rest @ ..] => {
            if let Some(inner) = map.get_mut(key).and_then(|v| v.as_object_mut()) {
                remove(inner, rest);
            }
        }
        [] => {}
    }
}

/// Merges `keymap.json` (`{"run": "f5"}`) over the defaults. An empty value
/// takes a command's shortcut away. Returns the bindings and a message for
/// every entry that was ignored.
pub fn load_keymap(
    path: &Path,
    set: KeySet,
    is_valid: impl Fn(&str) -> bool,
) -> (Keymap, Vec<String>) {
    let mut keys = commands::default_keymap(set);
    let mut problems = Vec::new();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (keys, problems);
    };
    let user: BTreeMap<String, serde_json::Value> = match serde_json::from_str(&strip_jsonc(&raw)) {
        Ok(user) => user,
        Err(e) => {
            problems.push(format!("keymap.json is not valid, using defaults: {e}"));
            return (keys, problems);
        }
    };
    let mut chosen = Vec::new();
    for (command, keystrokes) in user {
        if commands::RETIRED.contains(&command.as_str()) {
            continue;
        }
        let Some(keystrokes) = keystrokes.as_str() else {
            problems.push(format!(
                "keymap.json: the keys of \"{command}\" are not text"
            ));
            continue;
        };
        let Some(known) = commands::find(&command) else {
            problems.push(format!("keymap.json: unknown command \"{command}\""));
            continue;
        };
        if keystrokes.split_whitespace().all(&is_valid) {
            keys.insert(known.id, commands::normalise_keys(keystrokes));
            chosen.push(known.id);
        } else {
            problems.push(format!(
                "keymap.json: \"{keystrokes}\" is not a key combination"
            ));
        }
    }
    // A key someone chose wins over a default that came with a later version.
    for id in &chosen {
        let mine = keys[id].clone();
        while let Some(other) =
            commands::conflict_among(&keys, id, &mine, |c| !chosen.contains(&c.id))
        {
            keys.insert(other.id, String::new());
        }
    }
    (keys, problems)
}

/// Writes shortcuts to `keymap.json`, all or none, editing the file in place
/// so comments and other entries are kept. Setting a command back to its
/// default key is how a binding is reset; an empty one removes it.
pub fn set_keymap_entries(path: &Path, entries: &[(&str, String)]) -> Result<(), String> {
    if let Some((unknown, _)) = entries.iter().find(|(id, _)| commands::find(id).is_none()) {
        return Err(format!("unknown command \"{unknown}\""));
    }
    let add = |map: &mut serde_json::Map<String, serde_json::Value>| {
        for (command, keystrokes) in entries {
            let keystrokes = keystrokes.split_whitespace().collect::<Vec<_>>().join(" ");
            map.insert((*command).into(), keystrokes.into());
        }
    };
    let existing = match std::fs::read_to_string(path) {
        Ok(raw) if !raw.trim().is_empty() => Some(raw),
        Ok(_) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("could not read {}: {e}", path.display())),
    };
    let text = match existing {
        Some(raw) => {
            let mut map: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(&strip_jsonc(&raw))
                    .map_err(|e| format!("not saving over an invalid {}: {e}", path.display()))?;
            add(&mut map);
            patch_jsonc(&raw, &map, &serde_json::Map::new())?
        }
        None => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut map = serde_json::Map::new();
            add(&mut map);
            let mut text = serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?;
            text.push('\n');
            text
        }
    };
    write_atomic_keeping_mode(path, text.as_bytes()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appearance_values_are_clamped_and_zoom_steps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            "{\"zoom\": 9000, \"ui_font_size\": 2, \"indent_width\": 0, \"editor_font\": \"Iosevka\"}",
        )
        .unwrap();
        let (s, warn) = Settings::load(&path);
        assert!(warn.is_none(), "{warn:?}");
        assert_eq!((s.zoom, s.ui_font_size, s.indent_width), (250, 11., 1));
        assert_eq!(s.editor_font, "Iosevka");
        assert!(s.word_wrap && !s.format_on_save);

        assert_eq!(zoom_step(100, true), 110);
        assert_eq!(zoom_step(100, false), 90);
        assert_eq!(zoom_step(105, false), 100);
        assert_eq!(zoom_step(250, true), 250);
        assert_eq!(zoom_step(70, false), 70);
        assert_eq!(Settings::default().indent_unit(), "  ");
        let tabs = Settings {
            indent_tabs: true,
            ..Default::default()
        };
        assert_eq!(tabs.indent_unit(), "\t");
    }

    #[test]
    fn one_bad_value_falls_back_alone_and_stays_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{
  "schema_version": 7, // from a newer version
  "theme": "dracula",
  "zoom": "huge",
  "update_channel": "weekly",
  "ai": { "model": "llama3", "monthly_budget_usd": [1], "kind": "telepathy" },
  "future_option": {"a": 1},
}"#,
        )
        .unwrap();
        let (mut s, warning) = Settings::load(&path);
        assert_eq!(s.theme, "dracula");
        assert_eq!(s.ai.model, "llama3");
        let default = Settings::default();
        assert_eq!((s.zoom, s.update_channel), (100, default.update_channel));
        assert_eq!(s.ai.monthly_budget_usd, default.ai.monthly_budget_usd);
        assert_eq!(s.schema_version, 7);
        let warning = warning.unwrap();
        for key in [
            "\"zoom\"",
            "\"update_channel\"",
            "\"ai.kind\"",
            "\"ai.monthly_budget_usd\"",
        ] {
            assert!(warning.contains(key), "{warning}");
        }
        assert!(!warning.contains("theme"), "{warning}");

        // Saving something else keeps what this version could not use.
        s.theme = "nord".into();
        s.ai.model = "qwen".into();
        s.save(&path).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        for part in [
            "\"schema_version\": 7, // from a newer version",
            "\"theme\": \"nord\"",
            "\"zoom\": \"huge\"",
            "\"weekly\"",
            "\"telepathy\"",
            "\"qwen\"",
            "\"monthly_budget_usd\": [1]",
            "\"future_option\"",
        ] {
            assert!(raw.contains(part), "{part} in {raw}");
        }

        // A value the person sets replaces it.
        s.zoom = 125;
        s.save(&path).unwrap();
        let (s, _) = Settings::load(&path);
        assert_eq!(s.zoom, 125);
    }

    #[test]
    fn a_privacy_mode_from_a_newer_version_is_read_as_the_strict_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"privacy": "sealed", "privacy_chosen": true, "zoom": 110}"#,
        )
        .unwrap();
        let (mut s, warning) = Settings::load(&path);
        assert_eq!(s.privacy, PrivacyMode::HipaaStrict);
        assert_eq!(s.zoom, 110);
        assert!(warning.unwrap().contains("privacy"));
        s.zoom = 90;
        s.save(&path).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("sealed"));
    }

    /// Every key 0.2.3 wrote, none at its default, and one only 0.2.0 had.
    const FROM_0_2: &str = r#"{
  "theme": "dracula",
  "collapse_other_databases": true,
  "results_memory_mb": 64,
  "idle_close_minutes": 5,
  "privacy": "hipaa_strict",
  "privacy_chosen": true,
  "autocomplete": false,
  "onboarding_done": true,
  "telemetry_opt_in": true,
  "pg_tools_dir": "/opt/pg/bin",
  "keymap_preset": "vim",
  "update_channel": "beta",
  "auto_update_check": false,
  "reduce_motion": true,
  "ai": {
    "kind": "anthropic",
    "model": "llama3",
    "base_url": "http://127.0.0.1:11434",
    "api_key_env": "MY_KEY",
    "monthly_budget_usd": 3.5,
    "allow_cloud_under_hipaa": true,
    "last_models": { "ollama": "qwen" },
    "agentic_max_steps": 7,
    "tool_profile": "query"
  },
  "ui_font": "Inter",
  "ui_font_size": 15.0,
  "editor_font": "Iosevka",
  "editor_font_size": 16.0,
  "zoom": 125,
  "indent_width": 4,
  "indent_tabs": true,
  "word_wrap": false,
  "format_on_save": true,
  "ask_parameters": false,
  "notify_long_queries": false,
  "notify_after_secs": 60
}"#;

    /// Updating keeps each value, and going back finds the same keys with the
    /// same values: 0.2.x gives up on the whole file when one type is wrong.
    #[test]
    fn a_file_from_0_2_survives_the_update_and_the_way_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, FROM_0_2).unwrap();
        let old: Json = serde_json::from_str(FROM_0_2).unwrap();
        let (mut settings, warning) = Settings::load(&path);
        assert_eq!(warning, None);

        let same = |now: &Json| {
            for (key, value) in &old {
                if key != "collapse_other_databases" {
                    assert_eq!(now.get(key), Some(value), "{key}");
                }
            }
        };
        let Ok(serde_json::Value::Object(read)) = serde_json::to_value(&settings) else {
            panic!("settings are an object");
        };
        same(&read);
        let default = serde_json::to_value(Settings::default()).unwrap();
        for key in old.keys() {
            assert_ne!(default.get(key), old.get(key), "{key} proves nothing");
        }

        settings.connect_at_startup = true;
        settings.save(&path).unwrap();
        let saved: Json = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        same(&saved);
        assert_eq!(saved["collapse_other_databases"], true);
        assert_eq!(saved["schema_version"], SETTINGS_VERSION);
    }

    #[test]
    fn the_first_save_adds_the_version_and_no_other_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{\n  \"theme\": \"dracula\"\n}\n").unwrap();
        let (mut s, _) = Settings::load(&path);
        assert_eq!(s.schema_version, 0, "from before versions");
        s.theme = "nord".into();
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).0.schema_version, SETTINGS_VERSION);
        let file: Json = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(file.len(), 2, "{file:?}");
        assert_eq!(file["schema_version"], SETTINGS_VERSION);
    }

    #[test]
    fn keymap_json_skips_retired_and_odd_entries_one_by_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keymap.json");
        std::fs::write(
            &path,
            r#"{"settings_account": "ctrl-g 7", "run": "f5", "find": 3, "nope": "f6"}"#,
        )
        .unwrap();
        let (keys, problems) = load_keymap(&path, KeySet::Ctrl, |_| true);
        assert_eq!(keys["run"], "f5");
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems.iter().all(|p| !p.contains("settings_account")));
        for id in commands::RETIRED {
            assert!(commands::find(id).is_none(), "{id} is retired and in use");
        }
    }

    #[test]
    fn keymap_entries_are_written_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keymap.json");
        set_keymap_entries(&path, &[("run", "f5".into())]).unwrap();
        let (keys, problems) = load_keymap(&path, KeySet::Ctrl, |_| true);
        assert!(problems.is_empty());
        assert_eq!(keys["run"], "f5");

        std::fs::write(&path, "{\n  // mine\n  \"run\": \"f5\",\n}\n").unwrap();
        set_keymap_entries(&path, &[("palette", "ctrl-p".into())]).unwrap();
        set_keymap_entries(&path, &[("run", "  ctrl-r  ".into())]).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("// mine"));
        let (keys, _) = load_keymap(&path, KeySet::Ctrl, |_| true);
        assert_eq!(keys["run"], "ctrl-r");
        assert_eq!(keys["palette"], "ctrl-p");

        // A default that now collides with a chosen key steps aside.
        assert_eq!(keys["find_object"], "");

        assert!(set_keymap_entries(&path, &[("nope", "f1".into())]).is_err());
        // Blank means no shortcut, and it stays that way.
        set_keymap_entries(&path, &[("run", "   ".into())]).unwrap();
        let (keys, problems) = load_keymap(&path, KeySet::Ctrl, |_| true);
        assert_eq!(keys["run"], "");
        assert!(problems.is_empty());
    }

    #[test]
    fn settings_load_with_comments_and_keep_unknown_keys_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            "{\n  // mine\n  \"theme\": \"dracula\",\n  \"future_option\": 3,\n}\n",
        )
        .unwrap();
        let (mut settings, warning) = Settings::load(&path);
        assert_eq!(warning, None);
        assert_eq!(settings.theme, "dracula");
        assert_eq!(settings.privacy, PrivacyMode::Standard);
        settings.onboarding_done = true;
        settings.save(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("future_option"));
        assert!(Settings::load(&path).0.onboarding_done);
    }

    const COMMENTED: &str = r#"// My NexQL settings.
{
  // Pick from themes/ or the built-in list.
  "theme": "dracula", // dark at night

  /* Spill big results early on this laptop. */
  "results_memory_mb": 128,
  "future_option": [1, 2,], // a newer version wrote this
  "ai": {
    "model": "llama3", // local
  },
}
"#;

    #[test]
    fn saving_edits_only_changed_values_and_keeps_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, COMMENTED).unwrap();
        let (mut settings, warning) = Settings::load(&path);
        assert_eq!(warning, None);

        // Nothing changed: the file is not touched at all.
        settings.save(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), COMMENTED);

        settings.theme = "nord".into();
        settings.onboarding_done = true;
        settings.ai.monthly_budget_usd = 40.0;
        settings.save(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        let expected = COMMENTED
            .replace(
                r#""theme": "dracula", // dark at night"#,
                r#""theme": "nord", // dark at night"#,
            )
            .replace(
                "    \"model\": \"llama3\", // local\n",
                "    \"model\": \"llama3\", // local\n    \"monthly_budget_usd\": 40.0,\n",
            )
            .replace(
                "  },\n}\n",
                "  },\n  \"schema_version\": 1,\n  \"onboarding_done\": true,\n}\n",
            );
        assert_eq!(saved, expected);
        settings.schema_version = SETTINGS_VERSION;

        let (reloaded, warning) = Settings::load(&path);
        assert_eq!(warning, None);
        assert_eq!(reloaded, settings);
    }

    #[test]
    fn a_new_settings_file_is_written_in_full() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("settings.json");
        Settings::default().save(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("\"theme\""));
        assert!(saved.ends_with("}\n"));
        assert_eq!(Settings::load(&path), (Settings::default(), None));
    }

    #[test]
    fn a_first_run_starts_on_nexql_ai_and_an_existing_file_keeps_its_provider() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");

        // No file yet: NexQL AI's free models, and the choice survives a save.
        let (fresh, problem) = Settings::load(&path);
        assert!(problem.is_none());
        assert_eq!(fresh.ai.kind, AiProviderKind::NexqlFree);
        assert_eq!(fresh.ai.model, "smart");
        fresh.save(&path).unwrap();
        assert_eq!(Settings::load(&path).0.ai.kind, AiProviderKind::NexqlFree);

        // A file from before NexQL AI existed keeps the offline advisor.
        std::fs::write(&path, "{\"theme\": \"dark\"}").unwrap();
        assert_eq!(Settings::load(&path).0.ai.kind, AiProviderKind::Offline);
    }

    // Unix modes and `std::os::unix::fs::symlink`; neither exists on Windows.
    #[cfg(unix)]
    #[test]
    fn saving_keeps_file_permissions_and_symlinks() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles-settings.json");
        let path = dir.path().join("settings.json");
        std::fs::write(&real, COMMENTED).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();

        let (mut settings, _) = Settings::load(&path);
        settings.autocomplete = false;
        settings.save(&path).unwrap();

        assert!(
            std::fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let mode = std::fs::metadata(&real).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
        let saved = std::fs::read_to_string(&real).unwrap();
        assert!(saved.contains("// a newer version wrote this"));
        assert!(!Settings::load(&path).0.autocomplete);
        assert!(!dir.path().join("dotfiles-settings.json.tmp").exists());
    }

    #[test]
    fn a_broken_settings_file_is_reported_and_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{ not json").unwrap();
        let (settings, warning) = Settings::load(&path);
        assert!(warning.is_some());
        assert!(settings.save(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn keymap_overrides_defaults_and_reports_mistakes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keymap.json");
        std::fs::write(&path, r#"{"run": "f5", "explain": "??", "fly": "f1"}"#).unwrap();
        let (keys, problems) = load_keymap(&path, KeySet::Ctrl, |k| k != "??");
        assert_eq!(keys["run"], "f5");
        assert_eq!(keys["explain"], "ctrl-shift-enter");
        assert_eq!(problems.len(), 2);
    }

    #[test]
    fn hipaa_strict_is_kept_only_when_the_person_chose_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // Written by an older version as an unchosen default.
        std::fs::write(&path, "{\"privacy\": \"hipaa_strict\"}").unwrap();
        assert_eq!(Settings::load(&path).0.privacy, PrivacyMode::Standard);
        std::fs::write(
            &path,
            "{\"privacy\": \"hipaa_strict\", \"privacy_chosen\": true}",
        )
        .unwrap();
        assert_eq!(Settings::load(&path).0.privacy, PrivacyMode::HipaaStrict);
        assert_eq!(Settings::default().privacy, PrivacyMode::Standard);
    }
}

#[cfg(test)]
mod privacy_tests {
    use super::*;

    #[test]
    fn switching_to_standard_survives_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for start in [
            None,
            Some("{}\n"),
            Some("{\n  // mine\n  \"theme\": \"x\"\n}\n"),
            Some("{\n  \"privacy\": \"hipaa_strict\"\n}\n"),
        ] {
            let _ = std::fs::remove_file(&path);
            if let Some(raw) = start {
                std::fs::write(&path, raw).unwrap();
            }
            let (mut s, warn) = Settings::load(&path);
            assert!(warn.is_none(), "{warn:?}");
            s.privacy = PrivacyMode::Standard;
            s.save(&path).unwrap();
            let raw = std::fs::read_to_string(&path).unwrap();
            let (back, warn) = Settings::load(&path);
            assert!(warn.is_none(), "{warn:?}");
            assert_eq!(
                back.privacy,
                PrivacyMode::Standard,
                "start={start:?}\nfile:\n{raw}"
            );
        }
    }

    #[test]
    fn keymap_entries_win_under_the_cmd_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keymap.json");
        std::fs::write(&path, r#"{"palette": "cmd-j", "run": "ctrl-enter"}"#).unwrap();
        let (keys, problems) = load_keymap(&path, KeySet::Cmd, |_| true);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(keys["palette"], "super-j");
        // Its default was on the chosen key.
        assert_eq!(keys["toggle_panel"], "");
        assert_eq!(keys["run"], "ctrl-enter");
        assert_eq!(keys["save_query"], "super-s");
    }

    #[test]
    fn the_mac_modifier_setting_picks_the_key_set() {
        for (text, on_mac) in [
            ("{}", KeySet::Cmd),
            (r#"{"mac_modifier": "cmd"}"#, KeySet::Cmd),
            (r#"{"mac_modifier": "ctrl"}"#, KeySet::Ctrl),
            (r#"{"mac_modifier": "Ctrl"}"#, KeySet::Ctrl),
            (r#"{"mac_modifier": "hyper"}"#, KeySet::Cmd),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("settings.json");
            std::fs::write(&path, text).unwrap();
            let (settings, warning) = Settings::load(&path);
            assert!(warning.is_none(), "{text}");
            assert_eq!(settings.key_set_on(true), on_mac, "{text}");
            assert_eq!(settings.key_set_on(false), KeySet::Ctrl, "{text}");
        }
    }

    /// docs/stable.md. The type counts too: a file with another one would
    /// lose that setting in the version before.
    #[test]
    fn every_setting_of_0_3_keeps_its_name_and_type() {
        fn kinds(prefix: &str, value: &serde_json::Value, out: &mut Vec<String>) {
            use serde_json::Value;
            let kind = match value {
                Value::Object(map) => {
                    for (key, value) in map {
                        kinds(&format!("{prefix}{key}."), value, out);
                    }
                    return;
                }
                Value::Null => "optional",
                Value::Bool(_) => "true or false",
                Value::Number(_) => "number",
                Value::String(_) => "text",
                Value::Array(_) => "list",
            };
            out.push(format!("{} {kind}", prefix.trim_end_matches('.')));
        }
        let mut now = Vec::new();
        let defaults = serde_json::to_value(Settings::default()).unwrap();
        kinds("", &defaults, &mut now);
        let listed: Vec<&str> = include_str!("../tests/stable-0.3.x/settings.txt")
            .lines()
            .filter(|l| !l.starts_with('#'))
            .collect();
        for line in &listed {
            assert!(now.iter().any(|n| n == line), "gone or changed: {line}");
        }
        let missing: Vec<&String> = now
            .iter()
            .filter(|line| !listed.contains(&line.as_str()))
            .collect();
        assert!(
            missing.is_empty(),
            "add to tests/stable-0.3.x/settings.txt: {missing:#?}"
        );
    }
}
