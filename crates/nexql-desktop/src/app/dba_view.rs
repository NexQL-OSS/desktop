//! The DBA panel: dashboard, activity, lock tree, maintenance and backup.

use crate::access::{Control as _, FollowsFocus as _, Role};
use crate::kit::zpx;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use gpui_kit::component::{h_flex, input::InputState, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use nexql_desktop_engine::{PinnedSession, QueryEvent};
use nexql_policy::AccessMode;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::backup_view::{BackupAction, BackupForm};
use super::conn_workspace::WorkspaceId;
use super::notify::{Finished, Job};
use super::query::Origin;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, ResultTab, UiEvent};
use crate::dba::{
    BackupFormat, MaintenanceOp, PgPassTempFile, build_maintenance_sql, build_pg_dump_args,
    build_pg_dumpall_globals_args, build_pg_restore_args, build_psql_restore_args,
    create_private_file, database_name, is_plain_sql_file, libpq_env,
};

type Rows = Vec<Vec<Option<String>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DbaTab {
    Dashboard,
    Health,
    Notifications,
    Activity,
    Locks,
    Maintenance,
    Backup,
    Config,
    SchemaDiff,
    ServerLog,
    ScheduledJobs,
    DataSearch,
    DataCompare,
    Transfer,
}

const TABS: &[(DbaTab, &str)] = &[
    (DbaTab::Dashboard, "Dashboard"),
    (DbaTab::Health, "Health"),
    (DbaTab::Notifications, "Notifications"),
    (DbaTab::Activity, "Activity"),
    (DbaTab::Locks, "Locks"),
    (DbaTab::Maintenance, "Maintenance"),
    (DbaTab::Backup, "Backup / Restore"),
    (DbaTab::Config, "Configuration"),
    (DbaTab::SchemaDiff, "Schema diff"),
    (DbaTab::ServerLog, "Server log"),
    (DbaTab::ScheduledJobs, "Jobs"),
    (DbaTab::DataSearch, "Data search"),
    (DbaTab::DataCompare, "Data compare"),
    (DbaTab::Transfer, "Transfer"),
];

pub(super) enum DbaReply {
    /// The graphs' sample and the tiles' numbers, read together.
    Pulse {
        scope: crate::dashboard::Scope,
        sample: Result<crate::dashboard::Sample, String>,
        kpis: Box<Result<crate::dashboard::Kpis, String>>,
    },
    Panels(Vec<super::dashboard_view::PanelReply>),
    Health(Box<crate::health::Report>),
    Activity(Result<Rows, String>),
    Locks(Result<Rows, String>),
    Progress(Result<Rows, String>),
    Settings(Result<Rows, String>),
    /// A finished schema comparison, for compare request `0`.
    SchemaDiff(u64, Box<Result<crate::schema_compare::Comparison, String>>),
    ServerLog(Box<super::server_log_view::ServerLogReply>),
    Cron(Box<super::cron_view::CronLoad>),
    DataSearch(Box<super::data_search_view::DataSearchReply>),
    DataCompare(
        u64,
        Box<Result<crate::data_compare::DataComparison, String>>,
    ),
    Transfer(u64, Box<Result<crate::transfer::TransferOutcome, String>>),
    Signal {
        sql: String,
        result: Result<(), String>,
    },
}

pub(super) struct DbaState {
    pub tab: DbaTab,
    pub maint_table_input: Entity<InputState>,
    pub maint_op: MaintenanceOp,
    pub maint_verbose: bool,
    pub backup_format: BackupFormat,
    pub backup_path_input: Entity<InputState>,
    /// The options, picked objects and roles file of the backup page.
    pub backup: BackupForm,
    /// Destructive buttons need a second press.
    pub restore_armed: bool,
    pub tool_running: bool,
    pub log: Vec<String>,
    pub dash: super::dashboard_view::DashState,
    pub health: super::health_view::HealthState,
    pub notify: super::notifications_view::NotifyState,
    pub sessions: super::sessions_view::SessionsState,
    /// Lets the session table take keyboard shortcuts.
    pub sessions_focus: gpui_kit::FocusHandle,
    pub progress: Option<Vec<crate::dba::VacuumProgress>>,
    pub progress_in_flight: bool,
    pub progress_last: Option<std::time::Instant>,
    pub config: super::config_view::ConfigState,
    pub diff: super::schema_diff_view::SchemaDiffState,
    pub server_log: super::server_log_view::ServerLogState,
    pub cron: super::cron_view::CronState,
    pub data_search: super::data_search_view::DataSearchState,
    pub data_compare: super::data_compare_view::DataCompareState,
    pub transfer: super::transfer_view::TransferState,
}

impl DbaState {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<NexqlDesktopApp>,
        data_dir: &Path,
    ) -> Self {
        let default_backup = data_dir
            .join("backups")
            .join("nexql_backup.dump")
            .display()
            .to_string();
        Self {
            tab: DbaTab::Dashboard,
            maint_table_input: cx.new(|cx| InputState::new(window, cx).placeholder("schema.table")),
            maint_op: MaintenanceOp::VacuumAnalyze,
            maint_verbose: false,
            backup_format: BackupFormat::Custom,
            backup_path_input: cx
                .new(|cx| InputState::new(window, cx).default_value(default_backup)),
            backup: BackupForm::new(window, cx, data_dir),
            restore_armed: false,
            tool_running: false,
            log: Vec::new(),
            dash: Default::default(),
            health: Default::default(),
            notify: super::notifications_view::NotifyState::new(window, cx),
            sessions: Default::default(),
            sessions_focus: cx.focus_handle(),
            progress: None,
            progress_in_flight: false,
            progress_last: None,
            config: super::config_view::ConfigState::new(window, cx),
            diff: super::schema_diff_view::SchemaDiffState::new(window, cx),
            server_log: super::server_log_view::ServerLogState::new(window, cx),
            cron: super::cron_view::CronState::new(window, cx),
            data_search: super::data_search_view::DataSearchState::new(window, cx),
            data_compare: super::data_compare_view::DataCompareState::new(window, cx),
            transfer: super::transfer_view::TransferState::new(window, cx),
        }
    }

    pub(super) fn log(&mut self, line: String) {
        self.log.push(line);
        if self.log.len() > 200 {
            self.log.drain(..50);
        }
    }

    /// Clears everything read from the previous server.
    pub(super) fn forget_server(&mut self) {
        self.dash.forget_server();
        self.health = Default::default();
        self.notify.forget_server();
        self.sessions.forget_server();
        self.progress = None;
        self.restore_armed = false;
        self.backup.forget_server();
        self.config.forget_server();
        self.diff.forget_server();
        self.server_log.forget_server();
        self.cron.forget_server();
        self.data_search.forget_server();
        self.data_compare.forget_server();
        self.transfer.forget_server();
    }
}

/// Runs one statement on `session` in the given mode and discards its rows.
pub(super) async fn execute(
    session: &PinnedSession,
    sql: &str,
    mode: AccessMode,
) -> Result<(), String> {
    let (tx, mut rx) = mpsc::channel::<QueryEvent>(8);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let result = session.execute_script(Uuid::new_v4(), sql, mode, tx).await;
    let _ = drain.await;
    result.map_err(|e| e.to_string())
}

fn stream_lines(
    stream: impl AsyncRead + Unpin + Send + 'static,
    tool: &'static str,
    events: mpsc::UnboundedSender<UiEvent>,
    workspace: WorkspaceId,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stream).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let line = format!("[{tool}] {line}");
            let _ = events.send(UiEvent::ToolLog { workspace, line });
        }
    })
}

impl NexqlDesktopApp {
    pub(super) fn read_on_meta(
        &mut self,
        sql: &'static str,
        reply: fn(Result<Rows, String>) -> DbaReply,
    ) {
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            self.ws.dba.log("Not connected.".into());
            return;
        };
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let result = meta.query_rows(sql).await.map_err(|e| e.to_string());
            let _ = events.send(UiEvent::Dba {
                workspace,
                reply: reply(result),
            });
        });
    }

    pub(super) fn open_dba_tab(&mut self, tab: DbaTab, cx: &mut Context<Self>) {
        crate::telemetry::track(
            "feature_used",
            &[("feature", format!("dba_{tab:?}").to_lowercase().into())],
        );
        self.ws.dba.tab = tab;
        // If another tab's read is still running, the ticker reads this
        // one as soon as it lands.
        self.ws.dba.sessions.last_read = None;
        self.refresh_dba_tab();
        cx.notify();
    }

    pub(super) fn refresh_dba_tab(&mut self) {
        if self.live().is_none() {
            return;
        }
        match self.ws.dba.tab {
            DbaTab::Dashboard => self.refresh_dashboard(),
            DbaTab::Health => self.refresh_health(),
            DbaTab::Activity | DbaTab::Locks => {
                self.ws.dba.sessions.terminate_armed = None;
                self.refresh_sessions();
            }
            DbaTab::Maintenance => self.refresh_vacuum_progress(),
            DbaTab::Backup | DbaTab::Notifications => {}
            DbaTab::Config => self.refresh_settings(),
            DbaTab::SchemaDiff => {}
            DbaTab::ServerLog => self.refresh_server_log(),
            DbaTab::ScheduledJobs => self.refresh_cron_jobs(),
            DbaTab::DataSearch | DbaTab::DataCompare | DbaTab::Transfer => {}
        }
    }

    pub(super) fn on_dba_reply(&mut self, reply: DbaReply) {
        match reply {
            DbaReply::Pulse {
                scope,
                sample,
                kpis,
            } => self.on_dashboard_pulse(scope, sample, kpis),
            DbaReply::Panels(replies) => self.on_dashboard_panels(replies),
            DbaReply::Health(report) => self.on_health(*report),
            DbaReply::Activity(result) => self.on_sessions_reply(false, result),
            DbaReply::Locks(result) => self.on_sessions_reply(true, result),
            DbaReply::Progress(result) => {
                self.ws.dba.progress_in_flight = false;
                match result {
                    Ok(rows) => {
                        self.ws.dba.progress = Some(crate::dba::parse_vacuum_progress(&rows))
                    }
                    Err(e) => self.ws.dba.log(e),
                }
            }
            DbaReply::Settings(result) => self.on_settings(result),
            DbaReply::SchemaDiff(request, result) => self.on_schema_diff(request, *result),
            DbaReply::ServerLog(reply) => self.on_server_log(*reply),
            DbaReply::Cron(load) => self.on_cron_jobs(*load),
            DbaReply::DataSearch(reply) => self.on_data_search(*reply),
            DbaReply::DataCompare(request, result) => self.on_data_compare(request, *result),
            DbaReply::Transfer(request, result) => self.on_transfer(request, *result),
            DbaReply::Signal { sql, result } => {
                match result {
                    Ok(()) => self.ws.dba.log(format!("Done: {sql}")),
                    Err(e) => self.ws.dba.log(format!("Failed: {sql}: {e}")),
                }
                // Read again even if a refresh is already on its way: it
                // may have started before the signal landed.
                self.ws.dba.sessions.last_read = None;
                self.refresh_dba_tab();
            }
        }
    }

    pub(super) fn run_maintenance(&mut self, cx: &mut Context<Self>) {
        if self.ws.access_mode == AccessMode::Read {
            self.ws
                .dba
                .log("Switch from READ to WRITE to run maintenance.".into());
            self.offer_mode(AccessMode::Write, "Maintenance needs WRITE mode.", None, cx);
            return;
        }
        let table = self.ws.dba.maint_table_input.read(cx).value().to_string();
        match build_maintenance_sql(self.ws.dba.maint_op, &table, self.ws.dba.maint_verbose) {
            Ok(sql) => {
                self.ws.dba.log(sql.clone());
                if self.run(sql, self.ws.access_mode, Origin::Maintenance, cx) {
                    // Server NOTICEs (VERBOSE output) land in Messages.
                    self.show_result_tab(ResultTab::Messages);
                }
            }
            Err(why) => self.ws.dba.log(why),
        }
        cx.notify();
    }

    pub(super) fn run_backup_tool(&mut self, action: BackupAction, cx: &mut Context<Self>) {
        let Some(session) = self.live().map(|l| Arc::clone(&l.session)) else {
            self.ws.dba.log("Not connected.".into());
            cx.notify();
            return;
        };
        if self.ws.dba.tool_running {
            self.ws
                .dba
                .log("A backup or restore is already running.".into());
            cx.notify();
            return;
        }
        let restore = action == BackupAction::Restore;
        let path_input = if action == BackupAction::Roles {
            &self.ws.dba.backup.roles_path_input
        } else {
            &self.ws.dba.backup_path_input
        };
        let path = PathBuf::from(path_input.read(cx).value().trim());
        let params = session.params().clone();
        // The file a failed run leaves half written, to remove again.
        let mut partial: Option<PathBuf> = None;
        let (tool, args) = if restore {
            if self.ws.access_mode != AccessMode::Admin {
                self.ws.dba.log("Restore needs ADMIN mode.".into());
                cx.notify();
                return;
            }
            if !path.exists() {
                self.ws
                    .dba
                    .log(format!("{} does not exist.", path.display()));
                cx.notify();
                return;
            }
            let database = database_name(&params);
            if !self.ws.dba.restore_armed {
                self.ws.dba.restore_armed = true;
                self.ws.dba.log(format!(
                    "Press Restore again to load {} into database \"{database}\".",
                    path.display()
                ));
                cx.notify();
                return;
            }
            self.ws.dba.restore_armed = false;
            let options = self.ws.dba.backup.restore_options();
            if is_plain_sql_file(&path) {
                if options.no_owner
                    || options.no_privileges
                    || options.schema_only
                    || options.data_only
                    || !options.schemas.is_empty()
                    || !options.tables.is_empty()
                {
                    self.ws.dba.log(
                        "A SQL script is run as written by psql. Only Single transaction applies; \
                         the other restore options are ignored."
                            .into(),
                    );
                }
                (
                    "psql",
                    build_psql_restore_args(&database, &path, options.single_transaction),
                )
            } else {
                (
                    "pg_restore",
                    build_pg_restore_args(&database, &path, &options),
                )
            }
        } else {
            if path.exists() {
                self.ws.dba.log(format!(
                    "{} already exists. Choose a new file name.",
                    path.display()
                ));
                cx.notify();
                return;
            }
            if let Some(parent) = path.parent()
                && let Err(err) = std::fs::create_dir_all(parent)
            {
                self.ws
                    .dba
                    .log(format!("Cannot create {}: {err}", parent.display()));
                cx.notify();
                return;
            }
            let args = if action == BackupAction::Roles {
                build_pg_dumpall_globals_args(&path, self.ws.dba.backup.roles_no_passwords)
            } else {
                let options = self
                    .ws
                    .dba
                    .backup
                    .dump_options(self.ws.dba.backup_format, path.clone());
                build_pg_dump_args(&options)
            };
            // A directory backup is made by pg_dump itself. Every other
            // backup file is created private before anything is written.
            if action == BackupAction::Roles || self.ws.dba.backup_format != BackupFormat::Directory
            {
                if let Err(err) = create_private_file(&path) {
                    self.ws
                        .dba
                        .log(format!("Cannot create {}: {err}", path.display()));
                    cx.notify();
                    return;
                }
                partial = Some(path.clone());
            }
            (
                if action == BackupAction::Roles {
                    "pg_dumpall"
                } else {
                    "pg_dump"
                },
                args,
            )
        };

        let tunneled = session.is_tunneled();
        let user_dir = crate::pg_tools::user_tools_dir(self.env.settings.pg_tools_dir.as_deref());
        let server_ver = self
            .ws
            .dba
            .dash
            .kpis
            .as_ref()
            .map(|k| k.version.as_str())
            .filter(|v| !v.is_empty());
        let server_major = server_ver.and_then(crate::pg_tools::server_major);
        // A copy at least as new as the server is preferred; an older one is
        // still found so the version check below can say what is wrong.
        let resolved = crate::pg_tools::resolve_tool(
            tool,
            user_dir.as_deref(),
            &self.env.data_dir,
            server_major,
        )
        .or_else(|| {
            crate::pg_tools::resolve_tool(tool, user_dir.as_deref(), &self.env.data_dir, None)
        });
        let problem = match &resolved {
            None => Some(format!(
                "{tool} was not found. Download the PostgreSQL client tools below, or set their folder in Settings."
            )),
            Some(r) => crate::pg_tools::ensure_tool_for_server(r, server_ver).err(),
        };
        if let Some(err) = problem {
            if let Some(file) = &partial {
                let _ = std::fs::remove_file(file);
            }
            self.note_missing_pg_tool(tool, server_major);
            self.ws.dba.log(err);
            cx.notify();
            return;
        }
        let Some(binary) = resolved.map(|r| r.binary) else {
            return;
        };

        let (events, workspace) = (self.events.clone(), self.ws.id);
        let job = if restore { Job::Restore } else { Job::Backup };
        let connection = self.ws.profile.clone().unwrap_or_default();
        let profile = self.config.profiles.get(&connection).cloned();
        let started = std::time::Instant::now();
        self.ws.dba.tool_running = true;
        self.ws.tool_id = Some(workspace);
        self.ws
            .dba
            .log(format!("{} {}", binary.display(), args.join(" ")));
        self.env.runtime.spawn(async move {
            // The session is kept alive so an SSH or proxy forward stays open.
            let _session = session;
            let outcome = async {
                let params = crate::profiles::refresh_login(&connection, profile.as_ref(), params)
                    .await
                    .map_err(std::io::Error::other)?;
                let pgpass = PgPassTempFile::create(&params)?;
                let env = libpq_env(&params, tunneled, pgpass.as_ref().map(PgPassTempFile::path));
                let mut command = Command::new(&binary);
                crate::win_console::hide_window(command.as_std_mut());
                let mut child = command
                    .args(&args)
                    .env_remove("PGPASSWORD")
                    .envs(env)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true)
                    .spawn()?;
                let readers = [
                    child
                        .stdout
                        .take()
                        .map(|s| stream_lines(s, tool, events.clone(), workspace)),
                    child
                        .stderr
                        .take()
                        .map(|s| stream_lines(s, tool, events.clone(), workspace)),
                ];
                let status = child.wait().await?;
                for reader in readers.into_iter().flatten() {
                    let _ = reader.await;
                }
                Ok::<_, std::io::Error>(status)
            }
            .await;
            let done = Finished {
                job,
                connection,
                ok: outcome.as_ref().is_ok_and(|status| status.success()),
                took: started.elapsed(),
            };
            if !outcome.as_ref().is_ok_and(|status| status.success())
                && let Some(file) = partial
            {
                let _ = std::fs::remove_file(file);
            }
            let line = match outcome {
                Ok(status) if status.success() => format!("{tool} finished."),
                Ok(status) => format!("{tool} failed: {status}"),
                Err(err) => format!("Could not run {tool}: {err}"),
            };
            let _ = events.send(UiEvent::ToolLog { workspace, line });
            let _ = events.send(UiEvent::ToolFinished { workspace, done });
        });
        cx.notify();
    }

    pub(super) fn render_dba_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let border = self.c(self.palette.border);

        let fg0 = self.c(self.palette.fg0);
        let fg_muted = self.c(self.palette.fg_muted);
        let accent = self.c(self.palette.accent);
        let mut strip = h_flex()
            .id("dba-tabs")
            .overflow_x_scroll()
            .h(zpx(super::ui::TAB_BAR_H))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .items_center()
            .bg(self.c(self.palette.bg1))
            .border_b_1()
            .border_color(border);
        for (idx, (tab, label)) in TABS.iter().enumerate() {
            let tab = *tab;
            let active = self.ws.dba.tab == tab;
            strip = strip.child(
                div()
                    .id(("dba-tab", idx))
                    .control(Role::Tab, *label)
                    .aria_selected(active)
                    .relative()
                    .h_full()
                    .flex_shrink_0()
                    .px_2p5()
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_ui()
                    .text_color(if active { fg0 } else { fg_muted })
                    .hover(move |s| s.text_color(fg0))
                    .when(active, |el| {
                        el.child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left_2()
                                .right_2()
                                .h(zpx(2.))
                                .bg(accent),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.open_dba_tab(tab, cx)))
                    .child(*label),
            );
        }

        let body = match self.ws.dba.tab {
            DbaTab::Dashboard => self.render_dashboard(cx).into_any_element(),
            DbaTab::Health => self.render_health(cx).into_any_element(),
            DbaTab::Notifications => self.render_notifications(cx).into_any_element(),
            DbaTab::Activity => self.render_activity(cx).into_any_element(),
            DbaTab::Locks => self.render_locks(cx).into_any_element(),
            DbaTab::Maintenance => self.render_maintenance(cx).into_any_element(),
            DbaTab::Backup => self.render_backup(cx).into_any_element(),
            DbaTab::Config => self.render_config(cx).into_any_element(),
            DbaTab::SchemaDiff => self.render_schema_diff(cx).into_any_element(),
            DbaTab::ServerLog => self.render_server_log(cx).into_any_element(),
            DbaTab::ScheduledJobs => self.render_cron(cx).into_any_element(),
            DbaTab::DataSearch => self.render_data_search(cx).into_any_element(),
            DbaTab::DataCompare => self.render_data_compare(cx).into_any_element(),
            DbaTab::Transfer => self.render_transfer(cx).into_any_element(),
        };

        let mut log = v_flex()
            .p_2()
            .gap_0p5()
            .border_t_1()
            .border_color(border)
            .flex_shrink_0();
        for line in self.ws.dba.log.iter().rev().take(4).rev() {
            let (icon, tone) = super::maint_view::log_tone(line);
            log = log.child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        gpui_kit::component::Icon::new(icon)
                            .size(zpx(12.))
                            .text_color(self.tone(tone)),
                    )
                    .child(self.muted(line.clone()).truncate()),
            );
        }

        v_flex()
            .size_full()
            .bg(self.c(self.palette.bg0))
            .child(strip)
            .child(
                div()
                    .id("dba-scroll")
                    .flex_1()
                    .min_h_0()
                    // The notification list scrolls by itself.
                    .when(self.ws.dba.tab != DbaTab::Notifications, |el| {
                        el.scrolls("dba-scroll")
                    })
                    .child(body),
            )
            .child(log)
    }
}
