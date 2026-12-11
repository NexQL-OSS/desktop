use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use nexql_account::detect_package_manager;
use nexql_conn::ConfigFile;
use nexql_hub::write_private_atomic;
use nexql_theme::builtin_themes;
use serde_json::json;

use crate::pg_tools::{cached_pg_tool_majors, resolve_tool};
use crate::settings::Settings;

pub fn read_vm_rss_mb() -> Option<f64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: f64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb / 1024.0);
        }
    }
    None
}

pub fn nexql_config_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    let primary = PathBuf::from(&home).join(".config/nexql/config.toml");
    if primary.exists() {
        return primary;
    }
    let legacy = PathBuf::from(&home).join(".config/nexql-mcp/config.toml");
    if legacy.exists() {
        return legacy;
    }
    primary
}

pub fn nexql_data_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".local/share/nexql")
}

pub fn nexql_hub_socket_path() -> PathBuf {
    if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime).join("nexql/mcp.sock");
    }
    std::env::temp_dir().join("nexql-mcp.sock")
}

pub fn print_gpu_info() {
    println!("=== NexQL Desktop GPU & Session Diagnostics ===");
    for var in [
        "XDG_SESSION_TYPE",
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "DRI_PRIME",
        "VK_ICD_FILENAMES",
    ] {
        let val = std::env::var(var).unwrap_or_else(|_| "<unset>".to_string());
        println!("{var}={val}");
    }

    println!("\n-- /dev/dri --");
    match fs::read_dir("/dev/dri") {
        Ok(entries) => {
            let mut names: Vec<String> = entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            for name in names {
                println!("  /dev/dri/{name}");
            }
        }
        Err(err) => println!("  unavailable: {err}"),
    }

    println!("\n-- Vulkan ICD manifests --");
    for dir in ["/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d"] {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.filter_map(|e| e.ok()) {
                println!("  {}", entry.path().display());
            }
        }
    }

    println!("\n-- vulkaninfo --summary --");
    match Command::new("vulkaninfo").arg("--summary").output() {
        Ok(out) if out.status.success() => print!("{}", String::from_utf8_lossy(&out.stdout)),
        Ok(out) => println!(
            "vulkaninfo exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Err(err) => println!("vulkaninfo not available: {err}"),
    }
}

pub fn print_doctor() {
    println!("=== NexQL Desktop Doctor ===");
    println!("version={}", env!("CARGO_PKG_VERSION"));
    println!("themes_compiled={}", builtin_themes().len());
    println!("config_path={}", nexql_config_path().display());
    println!("data_dir={}", nexql_data_dir().display());
    println!("hub_socket={}", nexql_hub_socket_path().display());

    let cfg_path = nexql_config_path();
    if cfg_path.exists() {
        match nexql_conn::load_path_migrated(&cfg_path) {
            Ok((cfg, report)) => {
                println!("profiles_loaded={}", cfg.profiles.len());
                if !report.migrated.is_empty() {
                    println!("migrated_plaintext_secrets={}", report.migrated.join(","));
                }
            }
            Err(err) => println!("config_error={err}"),
        }
    } else {
        let empty = ConfigFile::default();
        println!(
            "profiles_loaded={} (no config.toml yet)",
            empty.profiles.len()
        );
    }

    let data_dir = nexql_data_dir();
    let cfg_dir = cfg_path
        .parent()
        .map_or_else(|| Path::new(".").to_path_buf(), Path::to_path_buf);
    let (settings, _) = Settings::load(&cfg_dir.join("settings.json"));
    let user_tools_dir = settings
        .pg_tools_dir
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    for tool in ["psql", "pg_dump", "pg_restore"] {
        match resolve_tool(tool, user_tools_dir.as_deref(), &data_dir, None) {
            Some(resolved) => {
                let ver = resolved
                    .version_line
                    .as_deref()
                    .unwrap_or("version unknown");
                println!(
                    "tool_{tool}={} ({}, source={})",
                    ver,
                    resolved.binary.display(),
                    resolved.source.label()
                );
            }
            None => println!("tool_{tool}=not_found (install or set pg_tools_dir)"),
        }
    }
    println!("telemetry_opt_in={}", settings.telemetry_opt_in);
    println!("update_channel={}", settings.update_channel.as_str());
    let pm_guard = std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(detect_package_manager)
        .map_or("none", |pm| pm.label());
    println!("package_manager_guard={pm_guard}");
    println!();
    print_gpu_info();
}

/// Writes a secret-free diagnostics JSON report (`0600`) for support & CI.
/// Never reads `config.toml` credentials, SQL history, hostnames, or PHI.
pub fn write_diagnostics_bundle(
    output_path: &Path,
    config_dir: &Path,
    data_dir: &Path,
) -> Result<PathBuf, String> {
    let (settings, settings_warn) = Settings::load(&config_dir.join("settings.json"));
    let user_dir = settings
        .pg_tools_dir
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);

    let mut tools = serde_json::Map::new();
    for tool in ["psql", "pg_dump", "pg_restore"] {
        let entry = match resolve_tool(tool, user_dir.as_deref(), data_dir, None) {
            Some(r) => json!({
                "found": true,
                "source": r.source.label(),
                "major": r.major,
                "version": r.version_line,
            }),
            None => json!({ "found": false }),
        };
        tools.insert(tool.to_string(), entry);
    }

    let report = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "themes_compiled": builtin_themes().len(),
        "privacy_mode": settings.privacy,
        "telemetry_opt_in": settings.telemetry_opt_in,
        "update_channel": settings.update_channel.as_str(),
        "keymap_preset": settings.keymap_preset,
        "ai_provider": settings.ai.kind,
        "settings_warning": settings_warn,
        "cached_pg_tool_majors": cached_pg_tool_majors(data_dir),
        "pg_tools": tools,
        "session": {
            "xdg_session_type": std::env::var("XDG_SESSION_TYPE").ok(),
            "wayland_display": std::env::var("WAYLAND_DISPLAY").ok(),
        },
        "vm_rss_mb": read_vm_rss_mb(),
    });

    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    write_private_atomic(output_path, body.as_bytes()).map_err(|e| e.to_string())?;
    Ok(output_path.to_path_buf())
}

/// Builds a secret-free Markdown bug-report / environment summary suitable for
/// `https://github.com/NexQL-OSS/desktop/issues/new`.
pub fn issue_prefill_markdown(settings: &Settings) -> String {
    let pm_guard = std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(detect_package_manager)
        .map_or("none", |pm| pm.label());
    format!(
        "### Environment\n\
         - **NexQL Desktop**: v{version} ({os}/{arch})\n\
         - **Themes Compiled**: {themes}\n\
         - **Privacy Mode**: `{privacy:?}`\n\
         - **Update Channel**: `{channel}`\n\
         - **Keymap Preset**: `{keymap}`\n\
         - **Telemetry Opt-In**: `{telemetry}`\n\
         - **Package Manager Guard**: `{pm_guard}`\n\n\
         ### Steps to Reproduce\n\
         1. \n\n\
         ### Expected vs Actual Behavior\n\
         - Expected:\n\
         - Actual:\n",
        version = env!("CARGO_PKG_VERSION"),
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        themes = builtin_themes().len(),
        privacy = settings.privacy,
        channel = settings.update_channel.as_str(),
        keymap = settings.keymap_preset,
        telemetry = settings.telemetry_opt_in,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_bundle_is_0600_and_contains_no_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_dir = tmp.path().join("cfg");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            cfg_dir.join("config.toml"),
            "[profiles.prod]\nhost = \"secret.db.internal\"\npassword = \"TOP_SECRET_PW\"\n",
        )
        .unwrap();

        let out_path = tmp.path().join("diag/bundle.json");
        let written = write_diagnostics_bundle(&out_path, &cfg_dir, &data_dir).unwrap();
        let raw = std::fs::read_to_string(&written).unwrap();
        assert!(!raw.contains("TOP_SECRET_PW"));
        assert!(!raw.contains("secret.db.internal"));
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["themes_compiled"], 39);
        assert_eq!(parsed["telemetry_opt_in"], false);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&written).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn issue_prefill_markdown_is_secret_free_and_includes_env() {
        let settings = Settings {
            keymap_preset: "vim".to_string(),
            ..Default::default()
        };
        let md = issue_prefill_markdown(&settings);
        assert!(md.contains("### Environment"));
        assert!(md.contains("`stable`"));
        assert!(md.contains("`vim`"));
        assert!(md.contains("`false`"));
        assert!(!md.contains("postgres://"));
        assert!(!md.contains("password"));
    }
}
