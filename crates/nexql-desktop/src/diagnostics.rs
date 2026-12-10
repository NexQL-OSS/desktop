use std::fs;
use std::path::PathBuf;
use std::process::Command;

use nexql_conn::ConfigFile;
use nexql_theme::builtin_themes;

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

    for tool in ["psql", "pg_dump", "pg_restore"] {
        match Command::new(tool).arg("--version").output() {
            Ok(out) if out.status.success() => {
                println!(
                    "tool_{}={}",
                    tool,
                    String::from_utf8_lossy(&out.stdout).trim()
                );
            }
            _ => println!("tool_{tool}=not_in_path (on-demand download available)"),
        }
    }
    println!();
    print_gpu_info();
}
