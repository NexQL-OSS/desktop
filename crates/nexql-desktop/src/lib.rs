//! NexQL Desktop as a library: [`run`] starts the app. The `nexql-desktop`
//! binary calls it with no extensions; other builds pass theirs (see [`ext`]).

pub mod access;
mod access_memory;
mod ai_keys;
mod ai_session;
mod app;
mod cancel;
mod cell_value;
pub mod changelog;
mod cloud_login;
mod column_layout;
mod commands;
mod completion;
mod connection_marks;
mod copy_options;
mod cron_jobs;
mod dashboard;
mod data_compare;
mod data_search;
mod data_sync;
mod dba;
mod ddl;
mod ddl_access;
mod ddl_more;
mod demo_db;
mod diagnostics;
pub mod drag_drop;
pub mod editor_ops;
mod erd_svg;
pub mod ext;
mod file_import;
mod first_run;
mod grid;
mod health;
mod heap;
pub mod kit;
mod local_discovery;
mod local_state;
mod mac_bundle;
mod notebook;
mod notebook_text;
mod notifications;
mod open_files;
mod palette;
mod pg_tools;
mod pg_tools_fetch;
mod previous_build;
mod profiles;
mod psql;
mod result_analysis;
mod result_where;
mod row_export;
mod row_filter;
mod row_limit;
mod row_text;
mod saved_query_file;
mod schema_compare;
mod scripts;
mod search;
mod sent_sql;
mod server_config;
mod server_log;
mod server_objects;
mod settings;
mod settings_backup;
mod snippets;
mod sql_format;
mod sql_params;
mod sql_pretty;
mod staging;
mod table_columns;
mod telemetry;
mod transfer;
pub mod update_signature;
mod updater;
mod vim;
mod win_console;
mod window_state;
mod xlsx_export;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use app::harness as testing;

use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::assets::AllAssets;
use gpui_kit::{App, AppContext as _, TaskExt as _, WindowBounds, px, size};
use nexql_account::{BootGuard, BootStatus};
use nexql_conn::ConfigFile;
use nexql_hub::{
    BackendFactory, ClientAllowlist, HubExtras, HubPromptBackend, HubResourceBackend, McpHubServer,
    McpSessionContext, ScopedToolBackend, attach_stream, current_uid,
};
use nexql_policy::{AccessMode, PolicyCaps};
use nexql_state::StateStore;
use nexql_tools::{ConnectionInfo, ToolRouter, ToolSession, policy_from_profile};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use crate::app::{AppEnv, ControlBackend, ControlCall, ControlClient, NexqlDesktopApp};
use crate::diagnostics::{
    nexql_config_path, nexql_data_dir, nexql_hub_socket_path, print_doctor, print_gpu_info,
    write_diagnostics_bundle,
};
use crate::settings::{Settings, load_keymap};

/// Connections offered to MCP clients. They are always read-only.
async fn build_tool_session(config: &ConfigFile) -> Option<Arc<ToolSession>> {
    let mut connections = Vec::new();
    for (id, profile) in &config.profiles {
        if let Ok(params) = nexql_conn::resolve_profile(id, profile) {
            connections.push(ConnectionInfo {
                id: id.clone(),
                name: id.clone(),
                host: params.host.clone(),
                port: params.port,
                database: params.dbname.clone(),
                params,
                policy: policy_from_profile(Some(profile), AccessMode::Read, PolicyCaps::default()),
            });
        }
    }
    let active = config
        .default_profile
        .clone()
        .or_else(|| connections.first().map(|c| c.id.clone()))?;
    ToolSession::from_connections(connections, Some(active))
        .await
        .ok()
}

fn start_hub(
    runtime: &Runtime,
    config: &ConfigFile,
    allowlist: &ClientAllowlist,
    control: mpsc::UnboundedSender<ControlCall>,
) -> Result<Arc<McpHubServer>, String> {
    let _guard = runtime.enter();
    let session = runtime
        .block_on(build_tool_session(config))
        .ok_or("MCP is off: add a connection, then restart.")?;
    let extras = HubExtras {
        resources: Some(Arc::new(HubResourceBackend::new(Arc::clone(&session)))),
        prompts: Some(Arc::new(HubPromptBackend)),
    };
    let grants = allowlist.clone();
    let factory: BackendFactory = Arc::new(move |client| {
        let context = McpSessionContext::new(client.id.clone(), None, None);
        let router = ToolRouter::new(Arc::clone(&session));
        let database = ScopedToolBackend::new(Arc::clone(&session), router, context);
        let label = Path::new(&client.key)
            .file_name()
            .map_or_else(|| client.key.clone(), |n| n.to_string_lossy().into_owned());
        let (client, grants) = (client.clone(), grants.clone());
        let calls = control.clone();
        Arc::new(ControlBackend::new(
            ControlClient::new(label, move || {
                grants.may_control(&client.key) && client.is_running()
            }),
            Some(Arc::new(database)),
            move |call| calls.send(call).is_ok(),
        ))
    });
    McpHubServer::bind_with_extras(
        nexql_hub_socket_path(),
        current_uid(),
        allowlist.clone(),
        factory,
        extras,
    )
    .map(Arc::new)
    .map_err(|e| format!("MCP is off: {e}"))
}

/// `nexql-desktop attach`: the stdio server an MCP client launches. It forwards
/// to the running app. `--socket` names the one of a single chat answer.
fn attach(runtime: &Runtime, args: &[String]) -> ExitCode {
    let socket = match args {
        [flag, path, ..] if flag == "--socket" => path.into(),
        _ => nexql_hub_socket_path(),
    };
    let stdio = tokio::io::join(tokio::io::stdin(), tokio::io::stdout());
    match runtime.block_on(attach_stream(socket, stdio)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("nexql-desktop attach: {err}. Is NexQL Desktop running?");
            ExitCode::FAILURE
        }
    }
}

/// Removes spill files a crashed run left behind. Their key died with it.
fn clean_old_spill(dir: &Path) {
    let week = Duration::from_secs(7 * 24 * 3600);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age > week);
        if old && entry.file_name().to_string_lossy().starts_with("result-") {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn bind_keys(config_dir: &Path, settings: &Settings, cx: &mut App) -> Vec<String> {
    let mac = cfg!(target_os = "macos");
    let set = settings.key_set_on(mac);
    let (keys, mut problems) = load_keymap(&config_dir.join("keymap.json"), set, |k| {
        commands::is_stroke(k, cx)
    });
    problems.extend(commands::apply_keymap(&keys, set, mac, cx));
    problems
}

/// The previous version was put back and is starting: this one has to end.
struct Restarted;

/// Counts this start until the app runs well, and offers the way back after
/// too many that did not. Returns what to tell in the message log.
fn count_start(data_dir: &Path, args: &[String]) -> Result<Option<String>, Restarted> {
    let version = updater::CURRENT_VERSION;
    let failed = match BootGuard::record_boot_start(data_dir, version) {
        Ok(BootStatus::Clean) => return Ok(None),
        Ok(BootStatus::PreviousCrashDetected { failed }) => {
            return Ok(Some(format!(
                "NexQL did not close normally last time (failed starts: {failed})."
            )));
        }
        Ok(BootStatus::RollbackRequired { failed }) => failed,
        Err(err) => return Ok(Some(format!("Starts cannot be counted: {err}"))),
    };
    let went_back = previous_build::current_exe().and_then(|exe| {
        let ask = previous_build::ask_with_system_dialog;
        let back = previous_build::offer(&exe, data_dir, version, failed, ask)?;
        // Whatever the answer was, the count starts again from here.
        let _ = BootGuard::confirm_boot_healthy(data_dir);
        if back {
            updater::relaunch_with(&exe, args)?;
        } else {
            let _ = BootGuard::record_boot_start(data_dir, version);
        }
        Ok(back)
    });
    match went_back {
        Ok(true) => Err(Restarted),
        Ok(false) => Ok(Some(format!(
            "NexQL did not start {failed} times in a row."
        ))),
        Err(why) => Ok(Some(format!(
            "NexQL could not go back to the previous version: {why}"
        ))),
    }
}

const HELP: &str = "\
NexQL Desktop, a PostgreSQL workbench

Usage: nexql-desktop [FILE | LINK]...
       nexql-desktop attach [--socket PATH]
       nexql-desktop OPTION

  FILE    A .sql file or .pgsql notebook to open. Nothing in it runs.
  LINK    nexql://connection/database/object/schema/name

  attach  Connects an AI tool to the running app (MCP over stdin and stdout)

Options:
  -h, --help                   Show this help
      --version                Show the version
      --doctor                 Show folders, profiles and PostgreSQL tools found
      --diagnostics-bundle [PATH]
                               Write a report without secrets for a bug report
      --gpu-info               Show the graphics card and display server
      --rollback               Go back to the version before the last update
";

/// Starts NexQL Desktop: command-line modes first, then the window.
pub fn run(extensions: ext::Extensions) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The bridge talks over the pipes it was given, never a console.
    if args.first().is_some_and(|a| a != "attach") {
        win_console::attach_parent();
    }
    // An older version runs this to see that an update works here
    // (`updater::install`), so it must stay as it is.
    if args.iter().any(|a| a == "--version") {
        println!("{}", updater::version_line(updater::CURRENT_VERSION));
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--rollback") {
        let done = previous_build::current_exe()
            .and_then(|exe| previous_build::roll_back_now(&exe, &nexql_data_dir()));
        return match done {
            Ok(said) => {
                println!("{said}");
                ExitCode::SUCCESS
            }
            Err(why) => {
                eprintln!("nexql-desktop --rollback: {why}");
                ExitCode::FAILURE
            }
        };
    }
    if args.iter().any(|a| a == "--gpu-info") {
        print_gpu_info();
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--doctor") {
        print_doctor();
        return ExitCode::SUCCESS;
    }
    if let Some(pos) = args.iter().position(|a| a == "--diagnostics-bundle") {
        let cfg_path = nexql_config_path();
        let cfg_dir = cfg_path
            .parent()
            .map_or_else(|| Path::new(".").to_path_buf(), Path::to_path_buf);
        let data_dir = nexql_data_dir();
        let out_path = args
            .get(pos + 1)
            .filter(|s| !s.starts_with('-'))
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                let ts = chrono::Utc::now().format("%Y%m%d_%H%M%S");
                data_dir
                    .join("diagnostics")
                    .join(format!("nexql-diagnostics-{ts}.json"))
            });
        return match write_diagnostics_bundle(&out_path, &cfg_dir, &data_dir) {
            Ok(written) => {
                println!("diagnostics_bundle={}", written.display());
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("diagnostics bundle failed: {err}");
                ExitCode::FAILURE
            }
        };
    }

    let startup_at = Instant::now();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(runtime) => Arc::new(runtime),
        Err(err) => {
            eprintln!("could not start the async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    if args.first().is_some_and(|a| a == "attach") {
        return attach(&runtime, &args[1..]);
    }
    let smoke_mode = args.iter().any(|a| a == "--smoke-exit-after-first-frame");

    let config_path = nexql_config_path();
    let config_dir = config_path
        .parent()
        .map_or_else(|| ".".into(), Path::to_path_buf);
    let data_dir = nexql_data_dir();
    let mut startup_messages = Vec::new();

    // A double-clicked file goes to the running app, if there is one.
    let files = open_files::files_in(&args);
    let mut inbox = open_files::Inbox::new(&data_dir);
    // False when another window of the app is a process of its own.
    let first = !smoke_mode && inbox.claim();
    if !smoke_mode && !first && !files.is_empty() {
        win_console::let_others_take_focus();
        match inbox.send(&files) {
            Ok(()) => return ExitCode::SUCCESS,
            Err(why) => {
                startup_messages.push(format!("Could not reach the running window: {why}"));
            }
        }
    }

    // Before anything that may be what fails. A second process says nothing
    // about whether this version starts, so only the first one counts.
    if first {
        match count_start(&data_dir, &args) {
            Ok(message) => startup_messages.extend(message),
            Err(Restarted) => return ExitCode::SUCCESS,
        }
    }

    let (settings, warning) = Settings::load(&config_dir.join("settings.json"));
    startup_messages.extend(warning);

    // A smoke run must not touch the keyring, the database or the socket.
    let opened = if smoke_mode {
        StateStore::open_in_memory(settings.privacy)
            .map(|store| (store, None))
            .map_err(|e| e.to_string())
    } else {
        clean_old_spill(&data_dir.join("spill"));
        local_state::open(&data_dir, settings.privacy)
    };
    let state_store = match opened {
        Ok((store, warning)) => {
            startup_messages.extend(warning);
            Arc::new(store)
        }
        Err(err) => {
            eprintln!("could not open local state: {err}");
            return ExitCode::FAILURE;
        }
    };
    let _ = state_store.purge_expired(chrono::Utc::now().timestamp());

    let allowlist = ClientAllowlist::load(config_dir.join("mcp-clients.json"));
    let (control_tx, control_rx) = mpsc::unbounded_channel();
    let (hub, hub_note) = if smoke_mode {
        (None, "MCP is off in smoke mode.".to_string())
    } else {
        let config = if config_path.exists() {
            nexql_conn::load_path_migrated(&config_path)
                .map(|(c, _)| c)
                .unwrap_or_default()
        } else {
            ConfigFile::default()
        };
        match start_hub(&runtime, &config, &allowlist, control_tx) {
            Ok(hub) => (Some(hub), String::new()),
            Err(why) => (None, why),
        }
    };

    telemetry::init(
        runtime.clone(),
        &data_dir,
        env!("CARGO_PKG_VERSION"),
        !smoke_mode
            && telemetry::allowed(
                settings.telemetry_opt_in,
                settings.privacy == nexql_state::PrivacyMode::HipaaStrict,
            ),
    );
    telemetry::track("app_started", &[]);
    telemetry::track_daily_active();

    let env = AppEnv {
        config_path,
        config_dir: config_dir.clone(),
        data_dir,
        runtime,
        state_store,
        hub,
        hub_note,
        allowlist,
        settings,
        startup_messages,
        smoke_mode,
        startup_at,
        extensions,
    };

    if cfg!(feature = "crash-at-start") {
        std::process::abort();
    }

    // macOS sends double-clicked files and links to the running app, not as
    // arguments.
    let from_system = Arc::new(Mutex::new(Vec::new()));
    let application = gpui_kit::application().with_assets(AllAssets);
    application.on_open_urls({
        let from_system = from_system.clone();
        move |urls| {
            if let Ok(mut opened) = from_system.lock() {
                opened.extend(urls);
            }
        }
    });
    application.run(move |cx| {
        gpui_kit::init(cx);
        // Names the app on system notifications; Windows needs it to show
        // them at all.
        cx.set_app_identity("dev.nexql.desktop", "NexQL Desktop");
        // Also on macOS, where the default is to stay running.
        cx.set_quit_mode(gpui_kit::QuitMode::LastWindowClosed);
        app::serve_control(control_rx, cx);
        if !smoke_mode {
            app::serve_files(inbox, files, from_system, cx);
        }
        let mut env = env;
        env.startup_messages
            .extend(bind_keys(&config_dir, &env.settings, cx));

        let bounds = window_state::load(&env.state_store)
            .map(|saved| saved.to_options(cx))
            .unwrap_or_else(|| {
                WindowBounds::Windowed(gpui_kit::Bounds::centered(
                    None,
                    size(px(1440.), px(900.)),
                    cx,
                ))
            });
        let mut env = Some(env);
        gpui_kit::open_window(app::window_options(bounds), cx, move |window, cx| {
            let env = env.take().expect("the window is opened once");
            cx.new(|cx| NexqlDesktopApp::new(window, cx, env))
        })
        .detach_and_log_err(cx);
    });
    telemetry::shutdown();
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spill_cleanup_removes_only_week_old_result_folders() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("result-old");
        let fresh = dir.path().join("result-fresh");
        let other = dir.path().join("keep-old");
        for path in [&old, &fresh, &other] {
            std::fs::create_dir(path).unwrap();
        }
        let ten_days_ago = SystemTime::now() - Duration::from_secs(10 * 24 * 3600);
        for path in [&old, &other] {
            let mut open = std::fs::OpenOptions::new();
            #[cfg(unix)]
            open.read(true);
            // FILE_FLAG_BACKUP_SEMANTICS: Windows opens a folder only with it.
            #[cfg(windows)]
            std::os::windows::fs::OpenOptionsExt::custom_flags(open.write(true), 0x0200_0000);
            open.open(path).unwrap().set_modified(ten_days_ago).unwrap();
        }

        clean_old_spill(dir.path());
        assert!(!old.exists(), "a week-old spill folder is removed");
        assert!(fresh.exists(), "a recent spill folder is kept");
        assert!(other.exists(), "folders that are not spills are kept");

        // A missing folder is not an error.
        clean_old_spill(&dir.path().join("missing"));
    }

    #[tokio::test]
    async fn mcp_sessions_need_a_profile_that_resolves() {
        let none = ConfigFile::parse_str("").unwrap();
        assert!(build_tool_session(&none).await.is_none());

        let broken = ConfigFile::parse_str("[profiles.bad]\nurl = \"not a url\"\n").unwrap();
        assert!(build_tool_session(&broken).await.is_none());

        if let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") {
            let live = ConfigFile::parse_str(&format!(
                "default_profile = \"local\"\n[profiles.local]\nurl = \"{url}\"\n"
            ))
            .unwrap();
            let session = build_tool_session(&live).await.expect("session");
            drop(session);
        }
    }
}
