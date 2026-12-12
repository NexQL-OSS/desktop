//! Build-time 39-theme VS Code compiler, runtime custom JSON loader, and
//! GPUI theme synchronization for NexQL Desktop.

pub mod contrast;
pub mod gpui_sync;

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use contrast::{contrast_ratio, relative_luminance};
pub use gpui_sync::{apply_palette_to_gpui, rgba_to_hsla, with_alpha};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeKind {
    Dark,
    Light,
    HighContrastDark,
    HighContrastLight,
}

impl ThemeKind {
    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark | Self::HighContrastDark)
    }

    pub fn is_high_contrast(self) -> bool {
        matches!(self, Self::HighContrastDark | Self::HighContrastLight)
    }
}

/// Static compile-time theme entry generated from `vsc-themes/themes/*.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: ThemeKind,
    pub bg0: u32,
    pub bg1: u32,
    pub bg2: u32,
    pub border: u32,
    pub border_strong: u32,
    pub fg0: u32,
    pub fg1: u32,
    pub fg_muted: u32,
    pub accent: u32,
    pub accent_fg: u32,
    pub status_bg: u32,
    pub status_fg: u32,
    pub ok: u32,
    pub warn: u32,
    pub err: u32,
}

/// Owned theme palette usable for both built-in and user-supplied JSON themes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemePalette {
    pub id: String,
    pub label: String,
    pub kind: ThemeKind,
    pub bg0: u32,
    pub bg1: u32,
    pub bg2: u32,
    pub border: u32,
    pub border_strong: u32,
    pub fg0: u32,
    pub fg1: u32,
    pub fg_muted: u32,
    pub accent: u32,
    pub accent_fg: u32,
    pub status_bg: u32,
    pub status_fg: u32,
    pub ok: u32,
    pub warn: u32,
    pub err: u32,
}

impl From<&ThemeSpec> for ThemePalette {
    fn from(spec: &ThemeSpec) -> Self {
        Self {
            id: spec.id.to_string(),
            label: spec.label.to_string(),
            kind: spec.kind,
            bg0: spec.bg0,
            bg1: spec.bg1,
            bg2: spec.bg2,
            border: spec.border,
            border_strong: spec.border_strong,
            fg0: spec.fg0,
            fg1: spec.fg1,
            fg_muted: spec.fg_muted,
            accent: spec.accent,
            accent_fg: spec.accent_fg,
            status_bg: spec.status_bg,
            status_fg: spec.status_fg,
            ok: spec.ok,
            warn: spec.warn,
            err: spec.err,
        }
    }
}

include!(concat!(env!("OUT_DIR"), "/generated_themes.rs"));

/// Returns all built-in NexQL themes compiled from `vsc-themes/package.json` (`contributes.themes`).
pub fn builtin_themes() -> &'static [ThemeSpec] {
    BUILTIN_THEMES
}

/// Finds a built-in theme by id (e.g. `"nexql-sentinel-prod"`) or label.
pub fn find_theme(id_or_label: &str) -> Option<&'static ThemeSpec> {
    let q = id_or_label.trim();
    BUILTIN_THEMES
        .iter()
        .find(|t| t.id.eq_ignore_ascii_case(q) || t.label.eq_ignore_ascii_case(q))
}

/// Parses a single VS Code theme JSON string at runtime.
pub fn parse_vsc_theme_json(id: &str, raw: &str) -> Result<ThemePalette, String> {
    let parsed: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid theme json: {e}"))?;
    let label = parsed
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(id)
        .to_string();
    let theme_type = parsed.get("type").and_then(Value::as_str).unwrap_or("dark");
    let kind = match theme_type {
        "light" => ThemeKind::Light,
        "hc" | "hcDark" => ThemeKind::HighContrastDark,
        "hcLight" => ThemeKind::HighContrastLight,
        _ => ThemeKind::Dark,
    };
    let colors = parsed
        .get("colors")
        .and_then(Value::as_object)
        .ok_or_else(|| "missing `colors` object".to_string())?;

    let pick = |keys: &[&str], fallback: u32| -> u32 {
        for key in keys {
            if let Some(hex) = colors.get(*key).and_then(Value::as_str)
                && let Some(val) = parse_hex_rgba(hex)
            {
                return val;
            }
        }
        fallback
    };

    let is_light = !kind.is_dark();
    let bg0 = pick(
        &["editor.background"],
        if is_light { 0xF8F9FCFF } else { 0x0B0E14FF },
    );
    let sidebar = pick(&["sideBar.background"], bg0);
    let bg1 = if kind.is_high_contrast() {
        bg0
    } else if sidebar != bg0 {
        sidebar
    } else {
        pick(
            &["banner.background", "editorWidget.background"],
            if is_light { 0xECEEF4FF } else { 0x161B22FF },
        )
    };
    let bg2 = if kind.is_high_contrast() {
        bg0
    } else {
        pick(
            &[
                "commandCenter.activeBackground",
                "editorGroupHeader.tabsBackground",
                "list.hoverBackground",
                "banner.background",
            ],
            if is_light { 0xE2E5EEFF } else { 0x1C2128FF },
        )
    };
    let border = pick(
        &["contrastBorder", "activityBar.border", "panel.border"],
        if is_light { 0xD0D7DEFF } else { 0x21262DFF },
    );
    let border_strong = pick(
        &["contrastActiveBorder", "panel.border", "focusBorder"],
        border,
    );
    let fg0 = pick(
        &["editor.foreground", "foreground"],
        if is_light { 0x111827FF } else { 0xE6EDF3FF },
    );
    let fg1 = pick(&["sideBar.foreground", "editor.foreground"], fg0);
    let fg_muted = pick(
        &["activityBar.inactiveForeground", "descriptionForeground"],
        fg1,
    );
    let accent = pick(
        &["button.background", "focusBorder"],
        if is_light { 0x882D5AFF } else { 0xE0A4CCFF },
    );
    let accent_fg = pick(
        &["button.foreground"],
        if is_light { 0xF8F9FCFF } else { 0x0B0E14FF },
    );
    let status_bg = pick(&["statusBar.background"], bg2);
    let status_fg = pick(&["statusBar.foreground", "activityBar.foreground"], fg0);

    Ok(ThemePalette {
        id: id.to_string(),
        label,
        kind,
        bg0,
        bg1,
        bg2,
        border,
        border_strong,
        fg0,
        fg1,
        fg_muted,
        accent,
        accent_fg,
        status_bg,
        status_fg,
        ok: pick(&["charts.green"], 0x7EE8A8FF),
        warn: pick(&["charts.orange"], 0xFFA588FF),
        err: pick(&["charts.red"], 0xFF4D6DFF),
    })
}

/// Loads custom `*.json` VS Code themes from `dir` (e.g. `~/.config/nexql/themes`).
pub fn load_custom_themes(dir: &Path) -> Vec<ThemePalette> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(palette) = parse_vsc_theme_json(stem, &raw)
        {
            out.push(palette);
        }
    }
    out.sort_by(|a, b| a.label.cmp(&b.label));
    out
}

fn parse_hex_rgba(hex: &str) -> Option<u32> {
    let clean = hex.trim().trim_start_matches('#');
    match clean.len() {
        6 => u32::from_str_radix(clean, 16)
            .ok()
            .map(|rgb| (rgb << 8) | 0xFF),
        8 => u32::from_str_radix(clean, 16).ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_39_vsc_themes_compile_and_have_valid_contrast() {
        let themes = builtin_themes();
        assert_eq!(
            themes.len(),
            39,
            "expected all 39 themes from vsc-themes/package.json"
        );

        assert!(find_theme("nexql-sentinel-prod").is_some());
        assert!(find_theme("nexql-sentinel-staging").is_some());
        assert!(find_theme("nexql-sentinel-dev").is_some());
        assert!(find_theme("nexql-contrast-dark").is_some());
        assert!(find_theme("nexql-contrast-light").is_some());

        for t in themes {
            let ratio = contrast_ratio(t.fg0, t.bg0);
            assert!(
                ratio >= 4.5,
                "theme {} ({}) fg0/bg0 contrast {:.2} below WCAG AA 4.5",
                t.id,
                t.label,
                ratio
            );
            if t.kind.is_high_contrast() {
                assert_eq!(t.bg0, t.bg1, "HC theme {} must stay flat", t.id);
                assert_eq!(t.bg0, t.bg2, "HC theme {} must stay flat", t.id);
            }
        }
    }

    #[test]
    fn custom_theme_json_loads_at_runtime() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("custom-midnight.json"),
            r##"{
                "name": "Custom Midnight",
                "type": "dark",
                "colors": {
                    "editor.background": "#101218",
                    "editor.foreground": "#F0F4F8",
                    "button.background": "#38BDF8",
                    "button.foreground": "#0B0E14"
                }
            }"##,
        )
        .unwrap();

        let loaded = load_custom_themes(dir.path());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].label, "Custom Midnight");
        assert_eq!(loaded[0].bg0, 0x101218FF);
        assert_eq!(loaded[0].accent, 0x38BDF8FF);
    }
}
