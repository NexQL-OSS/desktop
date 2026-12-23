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

pub use nexql_hub::paths::{nexql_config_path, nexql_data_dir};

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
    for tool in ["psql", "pg_dump", "pg_restore", "pg_dumpall"] {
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
            None => println!(
                "tool_{tool}=not_found (download from Settings > PostgreSQL client tools, install, or set pg_tools_dir)"
            ),
        }
    }
    println!(
        "pg_tools_managed_dir={} (majors: {:?})",
        crate::pg_tools::managed_tools_root(&data_dir).display(),
        cached_pg_tool_majors(&data_dir)
    );
    println!(
        "pg_tools_download_target={}",
        crate::pg_tools_fetch::current_target().unwrap_or("unsupported")
    );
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
    for tool in ["psql", "pg_dump", "pg_restore", "pg_dumpall"] {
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
        assert_eq!(parsed["themes_compiled"], builtin_themes().len());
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

    #[test]
    fn issue_prefill_reflects_the_chosen_settings() {
        let settings = Settings {
            telemetry_opt_in: true,
            keymap_preset: "emacs".to_string(),
            ..Default::default()
        };
        let md = issue_prefill_markdown(&settings);
        assert!(md.contains("`true`"));
        assert!(md.contains("`emacs`"));
        assert!(md.contains("### Steps to Reproduce"));
        assert!(md.contains(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn socket_path_lives_in_the_runtime_dir_or_temp_dir() {
        let path = nexql_hub_socket_path();
        let runtime = std::env::var("XDG_RUNTIME_DIR");
        match runtime {
            Ok(dir) => assert_eq!(path, PathBuf::from(dir).join("nexql/mcp.sock")),
            Err(_) => assert_eq!(path, std::env::temp_dir().join("nexql-mcp.sock")),
        }
    }

    #[test]
    fn resident_memory_is_reported_on_linux() {
        if Path::new("/proc/self/status").exists() {
            let mb = read_vm_rss_mb().expect("VmRSS present");
            assert!(mb > 0.0);
        }
    }

    #[test]
    fn gpu_report_runs_without_a_display() {
        // Prints the session and device summary; must not panic when tools are absent.
        print_gpu_info();
    }

    #[test]
    fn bundle_reports_user_tools_and_settings_problems_without_paths_or_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let tools_dir = tmp.path().join("tools");
        std::fs::create_dir_all(&tools_dir).unwrap();
        for tool in ["psql", "pg_dump", "pg_restore", "pg_dumpall"] {
            let script = tools_dir.join(tool);
            std::fs::write(
                &script,
                format!("#!/bin/sh\necho \"{tool} (PostgreSQL) 18.1\"\n"),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let cfg_dir = tmp.path().join("cfg");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            cfg_dir.join("settings.json"),
            format!(
                "{{\"pg_tools_dir\": \"{}\", \"telemetry_opt_in\": true, \"keymap_preset\": \"vim\"}}",
                tools_dir.display()
            ),
        )
        .unwrap();
        let data_dir = tmp.path().join("data");
        let out = tmp.path().join("report").join("diag.json");
        write_diagnostics_bundle(&out, &cfg_dir, &data_dir).unwrap();

        let report: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(report["telemetry_opt_in"], json!(true));
        assert_eq!(report["keymap_preset"], "vim");
        assert!(report["settings_warning"].is_null());
        assert_eq!(report["pg_tools"]["psql"]["found"], true);
        assert_eq!(report["pg_tools"]["psql"]["major"], 18);
        assert!(
            report["pg_tools"]["psql"]["version"]
                .as_str()
                .unwrap()
                .contains("18.1")
        );
        assert_eq!(report["os"], std::env::consts::OS);
        assert!(report["session"].is_object());
    }

    #[test]
    fn a_broken_settings_file_is_reported_as_a_warning() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_dir = tmp.path().join("cfg");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(cfg_dir.join("settings.json"), "{ not json").unwrap();
        let out = tmp.path().join("diag.json");
        write_diagnostics_bundle(&out, &cfg_dir, &tmp.path().join("data")).unwrap();
        let report: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert!(report["settings_warning"].is_string());
        // Defaults apply when settings are unreadable.
        assert_eq!(report["telemetry_opt_in"], false);
    }

    #[test]
    fn a_bundle_cannot_be_written_under_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let blocker = tmp.path().join("blocker");
        std::fs::write(&blocker, b"file, not folder").unwrap();
        let out = blocker.join("diag.json");
        let err = write_diagnostics_bundle(&out, tmp.path(), tmp.path()).unwrap_err();
        assert!(!err.is_empty());
    }
}
