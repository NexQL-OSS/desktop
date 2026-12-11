//! `~/.config/nexql/settings.json` and `keymap.json`. Both accept comments and
//! trailing commas.

use std::collections::BTreeMap;
use std::path::Path;

use nexql_account::UpdateChannel;
use nexql_ai::AiProviderConfig;
use nexql_hub::{strip_jsonc, write_private_atomic};
use nexql_state::PrivacyMode;
use serde::{Deserialize, Serialize};

pub const DEFAULT_THEME: &str = "nexql-sentinel-prod";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: String,
    /// Result rows kept in memory before they spill to an encrypted file.
    pub results_memory_mb: u32,
    pub privacy: PrivacyMode,
    pub autocomplete: bool,
    pub onboarding_done: bool,
    pub telemetry_opt_in: bool,
    pub pg_tools_dir: Option<String>,
    pub keymap_preset: String,
    pub update_channel: UpdateChannel,
    pub ai: AiProviderConfig,
}

fn default_keymap_preset() -> String {
    "standard".to_string()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: DEFAULT_THEME.into(),
            results_memory_mb: 256,
            privacy: PrivacyMode::HipaaStrict,
            autocomplete: true,
            onboarding_done: false,
            telemetry_opt_in: false,
            pg_tools_dir: None,
            keymap_preset: default_keymap_preset(),
            update_channel: UpdateChannel::Stable,
            ai: AiProviderConfig::default(),
        }
    }
}

impl Settings {
    /// Reads the settings file. A broken file gives the defaults and a warning;
    /// it is never overwritten silently.
    pub fn load(path: &Path) -> (Self, Option<String>) {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => {
                return (
                    Self::default(),
                    Some(format!("Could not read {}: {e}", path.display())),
                );
            }
        };
        match serde_json::from_str(&strip_jsonc(&raw)) {
            Ok(settings) => (settings, None),
            Err(e) => (
                Self::default(),
                Some(format!(
                    "{} is not valid, using defaults: {e}",
                    path.display()
                )),
            ),
        }
    }

    /// Writes the file, keeping keys this version does not know about. Refuses
    /// to replace a file it cannot parse.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut merged = match std::fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(
                &strip_jsonc(&raw),
            )
            .map_err(|e| format!("not saving over an invalid {}: {e}", path.display()))?,
            Err(_) => serde_json::Map::new(),
        };
        let ours = serde_json::to_value(self).map_err(|e| e.to_string())?;
        if let serde_json::Value::Object(ours) = ours {
            merged.extend(ours);
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(&merged).map_err(|e| e.to_string())?;
        write_private_atomic(path, text.as_bytes()).map_err(|e| e.to_string())
    }

    pub fn results_budget_bytes(&self) -> usize {
        self.results_memory_mb as usize * 1024 * 1024
    }
}

/// Commands that can be bound to keys, with their default keystrokes.
pub const DEFAULT_KEYS: &[(&str, &str)] = &[
    ("palette", "ctrl-k"),
    ("run", "ctrl-enter"),
    ("explain", "ctrl-shift-enter"),
    ("save_query", "ctrl-s"),
    ("new_tab", "ctrl-t"),
    ("close_tab", "ctrl-w"),
    ("close_overlay", "escape"),
    ("toggle_sidebar", "ctrl-b"),
    ("toggle_panel", "ctrl-j"),
];

/// Merges `keymap.json` (`{"run": "f5"}`) over the defaults. Returns the
/// bindings and a message for every entry that was ignored.
pub fn load_keymap(
    path: &Path,
    is_valid: impl Fn(&str) -> bool,
) -> (BTreeMap<&'static str, String>, Vec<String>) {
    let mut keys: BTreeMap<&'static str, String> = DEFAULT_KEYS
        .iter()
        .map(|(command, key)| (*command, (*key).to_string()))
        .collect();
    let mut problems = Vec::new();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (keys, problems);
    };
    let user: BTreeMap<String, String> = match serde_json::from_str(&strip_jsonc(&raw)) {
        Ok(user) => user,
        Err(e) => {
            problems.push(format!("keymap.json is not valid, using defaults: {e}"));
            return (keys, problems);
        }
    };
    for (command, keystrokes) in user {
        let Some((known, _)) = DEFAULT_KEYS.iter().find(|(c, _)| *c == command) else {
            problems.push(format!("keymap.json: unknown command \"{command}\""));
            continue;
        };
        if keystrokes.split_whitespace().all(&is_valid) && !keystrokes.trim().is_empty() {
            keys.insert(known, keystrokes);
        } else {
            problems.push(format!(
                "keymap.json: \"{keystrokes}\" is not a key combination"
            ));
        }
    }
    (keys, problems)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(settings.privacy, PrivacyMode::HipaaStrict);
        settings.onboarding_done = true;
        settings.save(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("future_option"));
        assert!(Settings::load(&path).0.onboarding_done);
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
        let (keys, problems) = load_keymap(&path, |k| k != "??");
        assert_eq!(keys["run"], "f5");
        assert_eq!(keys["explain"], "ctrl-shift-enter");
        assert_eq!(problems.len(), 2);
    }
}
