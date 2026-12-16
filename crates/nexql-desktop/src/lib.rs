//! NexQL Desktop as a library: [`run`] starts the app. The `nexql-desktop`
//! binary calls it with no extensions; other builds pass theirs (see [`ext`]).

mod access_memory;
mod ai_keys;
mod app;
mod completion;
mod copy_options;
mod dashboard;
mod dba;
mod ddl;
mod ddl_access;
mod diagnostics;
pub mod ext;
mod grid;
pub mod kit;
mod local_state;
mod notebook;
mod notebook_text;
mod palette;
mod pg_tools;
mod profiles;
mod psql;
mod result_analysis;
mod row_filter;
mod row_text;
mod schema_compare;
mod scripts;
mod server_config;
mod server_objects;
mod settings;
mod sql_pretty;
mod staging;
mod telemetry;
pub mod updater;
mod vim;
mod win_console;
mod window_state;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use app::harness as testing;

use std::path::Path;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::assets::AllAssets;
use gpui_kit::{
    Action, App, AppContext as _, KeyBinding, KeyBindingContextPredicate, NoAction, TaskExt as _,
    WindowBounds, WindowOptions, px, size,
};
use nexql_account::{BootGuard, BootStatus};
use nexql_conn::ConfigFile;
use nexql_hub::{
    BackendFactory, ClientAllowlist, McpHubServer, McpSessionContext, ScopedToolBackend,
    attach_stream, current_uid,
};
use nexql_policy::{AccessMode, PolicyCaps};
use nexql_state::StateStore;
use nexql_tools::{ConnectionInfo, ToolRouter, ToolSession, policy_from_profile};
use tokio::runtime::Runtime;

use crate::app::{
    AppEnv, CloseOverlay, CloseQueryTab, ExplainActiveQuery, NewQueryTab, NexqlDesktopApp,
    RunActiveQuery, SaveActiveQuery, TogglePalette, TogglePanel, ToggleSidebar,
};
use crate::diagnostics::{
    nexql_config_path, nexql_data_dir, nexql_hub_socket_path, print_doctor, print_gpu_info,
    write_diagnostics_bundle,
};
use crate::settings::{Settings, load_keymap};

const KEY_CONTEXT: &str = "NexqlWorkspace";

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
) -> Result<Arc<McpHubServer>, String> {
    let _guard = runtime.enter();
    let session = runtime
        .block_on(build_tool_session(config))
        .ok_or("MCP is off: add a connection, then restart.")?;
    let factory: BackendFactory = Arc::new(move |client_id| {
        let context = McpSessionContext::new(client_id, None, None);
        let router = ToolRouter::new(Arc::clone(&session));
        Arc::new(ScopedToolBackend::new(
            Arc::clone(&session),
            router,
            context,
        ))
    });
    McpHubServer::bind(
        nexql_hub_socket_path(),
        current_uid(),
        allowlist.clone(),
        factory,
    )
    .map(Arc::new)
    .map_err(|e| format!("MCP is off: {e}"))
}

/// `nexql-desktop attach`: the stdio server an MCP client launches. It forwards
/// to the running app.
fn attach(runtime: &Runtime) -> ExitCode {
    let stdio = tokio::io::join(tokio::io::stdin(), tokio::io::stdout());
    match runtime.block_on(attach_stream(nexql_hub_socket_path(), stdio)) {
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

fn bind_keys(config_dir: &Path, cx: &mut App) -> Vec<String> {
    let (keys, mut problems) = load_keymap(&config_dir.join("keymap.json"), |k| {
        KeyBinding::load(k, Box::new(NoAction), None, false, None, cx).is_ok()
    });
    let mut bindings = Vec::new();
    for (command, keystrokes) in &keys {
        let action: Box<dyn Action> = match *command {
            "palette" => Box::new(TogglePalette),
            "run" => Box::new(RunActiveQuery),
            "explain" => Box::new(ExplainActiveQuery),
            "save_query" => Box::new(SaveActiveQuery),
            "new_tab" => Box::new(NewQueryTab),
            "close_tab" => Box::new(CloseQueryTab),
            "close_overlay" => Box::new(CloseOverlay),
            "toggle_sidebar" => Box::new(ToggleSidebar),
            "toggle_panel" => Box::new(TogglePanel),
            _ => continue,
        };
        // The second binding hands these keys to psql while it has focus.
        let none: Box<dyn Action> = Box::new(NoAction);
        for (context, action) in [(KEY_CONTEXT, action), ("PsqlTerminal", none)] {
            let predicate = KeyBindingContextPredicate::parse(context).ok().map(Rc::new);
            match KeyBinding::load(keystrokes, action, predicate, false, None, cx) {
                Ok(binding) => bindings.push(binding),
                Err(err) => problems.push(format!("keymap.json: {keystrokes}: {err}")),
            }
        }
    }
    cx.bind_keys(bindings);
    problems
}

/// Starts NexQL Desktop: command-line modes first, then the window.
pub fn run(extensions: ext::Extensions) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        win_console::attach_parent();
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
        return attach(&runtime);
    }
    let smoke_mode = args.iter().any(|a| a == "--smoke-exit-after-first-frame");

    let config_path = nexql_config_path();
    let config_dir = config_path
        .parent()
        .map_or_else(|| ".".into(), Path::to_path_buf);
    let data_dir = nexql_data_dir();
    let mut startup_messages = Vec::new();

    let (settings, warning) = Settings::load(&config_dir.join("settings.json"));
    startup_messages.extend(warning);

    // A smoke run must not touch the keyring, the database or the socket.
    let opened = if smoke_mode {
        StateStore::open_in_memory(settings.privacy)
            .map(|store| (store, None))
            .map_err(|e| e.to_string())
    } else {
        match BootGuard::record_boot_start(&data_dir, env!("CARGO_PKG_VERSION")) {
            Ok(BootStatus::RollbackRequired { attempts }) => {
                startup_messages.push(format!(
                    "Detected {attempts} consecutive interrupted starts; crash-loop rollback guard triggered."
                ));
            }
            Ok(BootStatus::PreviousCrashDetected { attempts }) => {
                startup_messages.push(format!(
                    "Recovered from a previous interrupted start (attempts={attempts})."
                ));
            }
            Ok(BootStatus::Clean) => {}
            Err(err) => {
                startup_messages.push(format!("Boot guard warning: {err}"));
            }
        }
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
        match start_hub(&runtime, &config, &allowlist) {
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

    gpui_kit::application()
        .with_assets(AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let mut env = env;
            env.startup_messages.extend(bind_keys(&config_dir, cx));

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
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(bounds),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    let env = env.take().expect("the window is opened once");
                    cx.new(|cx| NexqlDesktopApp::new(window, cx, env))
                },
            )
            .detach_and_log_err(cx);
        });
    telemetry::shutdown();
    ExitCode::SUCCESS
}
