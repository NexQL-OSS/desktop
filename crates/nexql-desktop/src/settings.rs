//! `~/.config/nexql/settings.json` and `keymap.json`. Both accept comments and
//! trailing commas.

use std::collections::BTreeMap;
use std::path::Path;

use nexql_account::UpdateChannel;
use nexql_ai::AiProviderConfig;
use nexql_hub::{patch_jsonc, strip_jsonc, write_atomic_keeping_mode};
use nexql_state::PrivacyMode;
use serde::{Deserialize, Serialize};

use crate::commands::{self, KeySet, Keymap};

pub const DEFAULT_THEME: &str = "nexql-sentinel-prod";

pub const UI_FONT_SIZE: f32 = 13.;
pub const UI_FONT_SIZES: (f32, f32) = (11., 18.);
pub const EDITOR_FONT_SIZE: f32 = 13.5;
pub const EDITOR_FONT_SIZES: (f32, f32) = (9., 28.);
pub const INDENT_WIDTHS: (u32, u32) = (1, 8);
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
    pub theme: String,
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
            theme: DEFAULT_THEME.into(),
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
            notify_long_queries: true,
            notify_after_secs: 10,
            connect_at_startup: false,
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
        match serde_json::from_str::<Settings>(&strip_jsonc(&raw)) {
            Ok(mut settings) => {
                // HipaaStrict used to be the default and was written to the
                // file without the person asking for it. Only a mode they
                // picked (privacy_chosen) is kept.
                if !settings.privacy_chosen {
                    settings.privacy = PrivacyMode::Standard;
                }
                settings.clamp_appearance();
                (settings, None)
            }
            Err(e) => (
                Self::default(),
                Some(format!(
                    "{} is not valid, using defaults: {e}",
                    path.display()
                )),
            ),
        }
    }

    /// Writes the file. An existing file is edited in place: only changed
    /// values are rewritten, so comments, layout, key order and keys this
    /// version does not know about are kept. Refuses to replace a file it
    /// cannot parse.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let ours = match serde_json::to_value(self).map_err(|e| e.to_string())? {
            serde_json::Value::Object(map) => map,
            _ => return Err("settings did not serialize to an object".into()),
        };
        let existing = match std::fs::read_to_string(path) {
            Ok(raw) if !raw.trim().is_empty() => Some(raw),
            Ok(_) => None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("could not read {}: {e}", path.display())),
        };
        let text = match existing {
            Some(raw) => {
                let defaults = match serde_json::to_value(Self::default()) {
                    Ok(serde_json::Value::Object(map)) => map,
                    _ => serde_json::Map::new(),
                };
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
    let user: BTreeMap<String, String> = match serde_json::from_str(&strip_jsonc(&raw)) {
        Ok(user) => user,
        Err(e) => {
            problems.push(format!("keymap.json is not valid, using defaults: {e}"));
            return (keys, problems);
        }
    };
    let mut chosen = Vec::new();
    for (command, keystrokes) in user {
        let Some(known) = commands::find(&command) else {
            problems.push(format!("keymap.json: unknown command \"{command}\""));
            continue;
        };
        if keystrokes.split_whitespace().all(&is_valid) {
            keys.insert(known.id, commands::normalise_keys(&keystrokes));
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
            .replace("  },\n}\n", "  },\n  \"onboarding_done\": true,\n}\n");
        assert_eq!(saved, expected);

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
}
