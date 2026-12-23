use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

/// One `contributes.themes` entry from `vsc-themes/package.json`.
///
/// `package.json` is committed and regenerated from the same `DIRECTIONS` list
/// as the site's `themes/manifest.json`, in the same order. The manifest is a
/// gitignored site-build output, so a fresh checkout doesn't have it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContributedTheme {
    /// What VS Code saves in its settings, since themes 0.2.
    id: Option<String>,
    label: String,
    path: String,
    ui_theme: String,
}

#[derive(Deserialize)]
struct Contributes {
    themes: Vec<ContributedTheme>,
}

#[derive(Deserialize)]
struct ExtensionManifest {
    contributes: Contributes,
}

struct ManifestEntry {
    vsc_id: String,
    label: String,
    filename: String,
    ui_theme: String,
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

fn pick_color(colors: &serde_json::Map<String, Value>, keys: &[&str], fallback: u32) -> u32 {
    for key in keys {
        if let Some(hex) = colors.get(*key).and_then(Value::as_str)
            && let Some(val) = parse_hex_rgba(hex)
        {
            return val;
        }
    }
    fallback
}

fn theme_kind_expr(ui_theme: &str) -> &'static str {
    match ui_theme {
        "vs" => "ThemeKind::Light",
        "hc-black" => "ThemeKind::HighContrastDark",
        "hc-light" => "ThemeKind::HighContrastLight",
        _ => "ThemeKind::Dark",
    }
}

/// `(id, replacement)` of each theme that leaves or has left the package, from
/// the one-line entries of `src/retired.mjs`. Older themes have no such file.
fn retired_themes(source: &str) -> Vec<(&str, &str)> {
    let value = |line: &'_ str, key: &str| -> Option<(usize, usize)> {
        let start = line.find(&format!("{key}: \""))? + key.len() + 3;
        Some((start, start + line[start..].find('"')?))
    };
    source
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("{ id:"))
        .map(|line| {
            let field = |key| {
                let (from, to) = value(line, key)
                    .unwrap_or_else(|| panic!("no {key} in vsc-themes/src/retired.mjs: {line}"));
                &line[from..to]
            };
            (field("id"), field("replacement"))
        })
        .collect()
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    // The vsc-themes checkout: a sibling of this repository, at the commit in
    // vsc-themes.ref, unless NEXQL_THEMES_DIR names another folder.
    println!("cargo:rerun-if-env-changed=NEXQL_THEMES_DIR");
    let themes_root = match env::var_os("NEXQL_THEMES_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => manifest_dir.join("../../../vsc-themes"),
    };
    let themes_dir = themes_root.join("themes");
    let manifest_path = themes_root.join("package.json");

    println!("cargo:rerun-if-changed={}", manifest_path.display());

    let manifest_raw = fs::read_to_string(&manifest_path).unwrap_or_else(|e| {
        panic!(
            "failed to read {}: {e}. Check out nexql-oss/vsc-themes there, or set NEXQL_THEMES_DIR",
            manifest_path.display()
        )
    });
    let manifest: ExtensionManifest = serde_json::from_str(&manifest_raw)
        .expect("vsc-themes/package.json must have contributes.themes");
    let entries: Vec<ManifestEntry> = manifest
        .contributes
        .themes
        .into_iter()
        .map(|t| {
            let filename = Path::new(&t.path)
                .file_name()
                .and_then(|f| f.to_str())
                .unwrap_or_else(|| panic!("bad theme path {:?} in vsc-themes/package.json", t.path))
                .to_string();
            ManifestEntry {
                vsc_id: t.id.unwrap_or_else(|| t.label.clone()),
                label: t.label,
                filename,
                ui_theme: t.ui_theme,
            }
        })
        .collect();

    let mut out = String::from("pub static BUILTIN_THEMES: &[ThemeSpec] = &[\n");

    for entry in &entries {
        let theme_path = themes_dir.join(&entry.filename);
        println!("cargo:rerun-if-changed={}", theme_path.display());
        let raw = fs::read_to_string(&theme_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", theme_path.display()));
        let parsed: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", theme_path.display()));
        let colors = parsed
            .get("colors")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("missing `colors` object in {}", theme_path.display()));

        let is_light = matches!(entry.ui_theme.as_str(), "vs" | "hc-light");
        let is_hc = matches!(entry.ui_theme.as_str(), "hc-black" | "hc-light");

        let default_bg = if is_light { 0xF8F9FCFF } else { 0x0B0E14FF };
        let default_bg1 = if is_light { 0xECEEF4FF } else { 0x161B22FF };
        let default_bg2 = if is_light { 0xE2E5EEFF } else { 0x1C2128FF };
        let default_fg = if is_light { 0x111827FF } else { 0xE6EDF3FF };
        let default_border = if is_hc {
            if is_light { 0x000000FF } else { 0xFFFFFFFF }
        } else if is_light {
            0xD0D7DEFF
        } else {
            0x21262DFF
        };
        let default_accent = if is_light { 0x882D5AFF } else { 0xE0A4CCFF };
        let default_accent_fg = if is_light { 0xF8F9FCFF } else { 0x0B0E14FF };

        let bg0 = pick_color(colors, &["editor.background"], default_bg);
        let sidebar_raw = pick_color(colors, &["sideBar.background"], bg0);
        let bg1 = if is_hc {
            bg0
        } else if sidebar_raw != bg0 {
            sidebar_raw
        } else {
            pick_color(
                colors,
                &["banner.background", "editorWidget.background"],
                default_bg1,
            )
        };
        let bg2 = if is_hc {
            bg0
        } else {
            pick_color(
                colors,
                &[
                    "commandCenter.activeBackground",
                    "editorGroupHeader.tabsBackground",
                    "list.hoverBackground",
                    "banner.background",
                ],
                default_bg2,
            )
        };
        let border = pick_color(
            colors,
            &["contrastBorder", "activityBar.border", "panel.border"],
            default_border,
        );
        let border_strong = pick_color(
            colors,
            &["contrastActiveBorder", "panel.border", "focusBorder"],
            border,
        );
        let fg0 = pick_color(colors, &["editor.foreground", "foreground"], default_fg);
        let fg1 = pick_color(colors, &["sideBar.foreground", "editor.foreground"], fg0);
        let fg_muted = pick_color(
            colors,
            &[
                "activityBar.inactiveForeground",
                "descriptionForeground",
                "tab.inactiveForeground",
            ],
            fg1,
        );
        let accent = pick_color(
            colors,
            &["button.background", "focusBorder", "textLink.foreground"],
            default_accent,
        );
        let accent_fg = pick_color(colors, &["button.foreground"], default_accent_fg);
        let status_bg = pick_color(colors, &["statusBar.background"], bg2);
        let status_fg = pick_color(
            colors,
            &["statusBar.foreground", "activityBar.foreground"],
            fg0,
        );
        let ok = pick_color(
            colors,
            &["charts.green", "gitDecoration.addedResourceForeground"],
            0x7EE8A8FF,
        );
        let warn = pick_color(
            colors,
            &["charts.orange", "editorWarning.foreground"],
            0xFFA588FF,
        );
        let err = pick_color(
            colors,
            &["charts.red", "editorError.foreground"],
            0xFF4D6DFF,
        );

        let id = entry
            .filename
            .strip_suffix("-color-theme.json")
            .unwrap_or(entry.filename.trim_end_matches(".json"));
        let kind = theme_kind_expr(&entry.ui_theme);

        out.push_str(&format!(
            "    ThemeSpec {{\n        id: {id:?},\n        vsc_id: {:?},\n        label: {:?},\n        kind: {kind},\n        bg0: 0x{bg0:08X},\n        bg1: 0x{bg1:08X},\n        bg2: 0x{bg2:08X},\n        border: 0x{border:08X},\n        border_strong: 0x{border_strong:08X},\n        fg0: 0x{fg0:08X},\n        fg1: 0x{fg1:08X},\n        fg_muted: 0x{fg_muted:08X},\n        accent: 0x{accent:08X},\n        accent_fg: 0x{accent_fg:08X},\n        status_bg: 0x{status_bg:08X},\n        status_fg: 0x{status_fg:08X},\n        ok: 0x{ok:08X},\n        warn: 0x{warn:08X},\n        err: 0x{err:08X},\n    }},\n",
            entry.vsc_id, entry.label
        ));
    }

    out.push_str("];\n");

    let retired_path = themes_root.join("src/retired.mjs");
    println!("cargo:rerun-if-changed={}", retired_path.display());
    let retired = fs::read_to_string(&retired_path).unwrap_or_default();
    out.push_str("pub static RETIRED_THEMES: &[(&str, &str)] = &[\n");
    for (id, replacement) in retired_themes(&retired) {
        out.push_str(&format!("    ({id:?}, {replacement:?}),\n"));
    }
    out.push_str("];\n");
    out.push_str(&format!(
        "#[cfg(test)]\nconst THEMES_IN_PACKAGE: usize = {};\n",
        manifest_raw.matches("\"uiTheme\"").count()
    ));

    let out_dir = Path::new(&env::var("OUT_DIR").expect("OUT_DIR")).join("generated_themes.rs");
    fs::write(&out_dir, out).expect("write generated_themes.rs");
}
