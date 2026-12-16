//! The DBA panel: dashboard, activity, lock tree, maintenance and backup.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use gpui_kit::component::{h_flex, input::InputState, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use nexql_desktop_engine::{PinnedSession, QueryEvent};
use nexql_policy::AccessMode;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::query::Origin;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, ResultTab, UiEvent};
use crate::dba::{
    BackupFormat, BackupOptions, MaintenanceOp, PgPassTempFile, build_maintenance_sql,
    build_pg_dump_args, build_pg_restore_args, database_name, libpq_env,
};

type Rows = Vec<Vec<Option<String>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DbaTab {
    Dashboard,
    Activity,
    Locks,
    Maintenance,
    Backup,
    Config,
    SchemaDiff,
}

const TABS: &[(DbaTab, &str)] = &[
    (DbaTab::Dashboard, "Dashboard"),
    (DbaTab::Activity, "Activity"),
    (DbaTab::Locks, "Locks"),
    (DbaTab::Maintenance, "Maintenance"),
    (DbaTab::Backup, "Backup / Restore"),
    (DbaTab::Config, "Configuration"),
    (DbaTab::SchemaDiff, "Schema diff"),
];

pub(super) enum DbaReply {
    /// The graphs' sample and the tiles' numbers, read together.
    Pulse {
        scope: crate::dashboard::Scope,
        sample: Result<crate::dashboard::Sample, String>,
        kpis: Box<Result<crate::dashboard::Kpis, String>>,
    },
    Panels(Vec<super::dashboard_view::PanelReply>),
    Activity(Result<Rows, String>),
    Locks(Result<Rows, String>),
    Progress(Result<Rows, String>),
    Settings(Result<Rows, String>),
    /// A finished schema comparison, for compare request `0`.
    SchemaDiff(u64, Box<Result<crate::schema_compare::Comparison, String>>),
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
    /// Destructive buttons need a second press.
    pub restore_armed: bool,
    pub tool_running: bool,
    pub log: Vec<String>,
    pub dash: super::dashboard_view::DashState,
    pub sessions: super::sessions_view::SessionsState,
    /// Lets the session table take keyboard shortcuts.
    pub sessions_focus: gpui_kit::FocusHandle,
    pub progress: Option<Vec<crate::dba::VacuumProgress>>,
    pub progress_in_flight: bool,
    pub progress_last: Option<std::time::Instant>,
    pub config: super::config_view::ConfigState,
    pub diff: super::schema_diff_view::SchemaDiffState,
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
            restore_armed: false,
            tool_running: false,
            log: Vec::new(),
            dash: Default::default(),
            sessions: Default::default(),
            sessions_focus: cx.focus_handle(),
            progress: None,
            progress_in_flight: false,
            progress_last: None,
            config: super::config_view::ConfigState::new(window, cx),
            diff: super::schema_diff_view::SchemaDiffState::new(window, cx),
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
        self.sessions.forget_server();
        self.progress = None;
        self.restore_armed = false;
        self.config.forget_server();
        self.diff.forget_server();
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
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stream).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let _ = events.send(UiEvent::ToolLog(format!("[{tool}] {line}")));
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
            self.dba.log("Not connected.".into());
            return;
        };
        let (events, generation) = (self.events.clone(), self.generation);
        self.env.runtime.spawn(async move {
            let result = meta.query_rows(sql).await.map_err(|e| e.to_string());
            let _ = events.send(UiEvent::Dba {
                generation,
                reply: reply(result),
            });
        });
    }

    pub(super) fn open_dba_tab(&mut self, tab: DbaTab, cx: &mut Context<Self>) {
        crate::telemetry::track(
            "feature_used",
            &[("feature", format!("dba_{tab:?}").to_lowercase().into())],
        );
        self.dba.tab = tab;
        // If another tab's read is still running, the ticker reads this
        // one as soon as it lands.
        self.dba.sessions.last_read = None;
        self.refresh_dba_tab();
        cx.notify();
    }

    pub(super) fn refresh_dba_tab(&mut self) {
        if self.live().is_none() {
            return;
        }
        match self.dba.tab {
            DbaTab::Dashboard => self.refresh_dashboard(),
            DbaTab::Activity | DbaTab::Locks => {
                self.dba.sessions.terminate_armed = None;
                self.refresh_sessions();
            }
            DbaTab::Maintenance => self.refresh_vacuum_progress(),
            DbaTab::Backup => {}
            DbaTab::Config => self.refresh_settings(),
            DbaTab::SchemaDiff => {}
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
            DbaReply::Activity(result) => self.on_sessions_reply(false, result),
            DbaReply::Locks(result) => self.on_sessions_reply(true, result),
            DbaReply::Progress(result) => {
                self.dba.progress_in_flight = false;
                match result {
                    Ok(rows) => self.dba.progress = Some(crate::dba::parse_vacuum_progress(&rows)),
                    Err(e) => self.dba.log(e),
                }
            }
            DbaReply::Settings(result) => self.on_settings(result),
            DbaReply::SchemaDiff(request, result) => self.on_schema_diff(request, *result),
            DbaReply::Signal { sql, result } => {
                match result {
                    Ok(()) => self.dba.log(format!("Done: {sql}")),
                    Err(e) => self.dba.log(format!("Failed: {sql}: {e}")),
                }
                // Read again even if a refresh is already on its way: it
                // may have started before the signal landed.
                self.dba.sessions.last_read = None;
                self.refresh_dba_tab();
            }
        }
    }

    pub(super) fn run_maintenance(&mut self, cx: &mut Context<Self>) {
        if self.access_mode == AccessMode::Read {
            self.dba
                .log("Switch from READ to WRITE to run maintenance.".into());
            self.offer_mode(AccessMode::Write, "Maintenance needs WRITE mode.", None, cx);
            return;
        }
        let table = self.dba.maint_table_input.read(cx).value().to_string();
        match build_maintenance_sql(self.dba.maint_op, &table, self.dba.maint_verbose) {
            Ok(sql) => {
                self.dba.log(sql.clone());
                if self.run(sql, self.access_mode, Origin::Maintenance, cx) {
                    // Server NOTICEs (VERBOSE output) land in Messages.
                    self.show_result_tab(ResultTab::Messages);
                }
            }
            Err(why) => self.dba.log(why),
        }
        cx.notify();
    }

    pub(super) fn run_backup_tool(&mut self, restore: bool, cx: &mut Context<Self>) {
        let Some(session) = self.live().map(|l| Arc::clone(&l.session)) else {
            self.dba.log("Not connected.".into());
            cx.notify();
            return;
        };
        if self.dba.tool_running {
            self.dba
                .log("A backup or restore is already running.".into());
            cx.notify();
            return;
        }
        let path = PathBuf::from(self.dba.backup_path_input.read(cx).value().trim());
        let params = session.params().clone();
        let (tool, args) = if restore {
            if self.access_mode != AccessMode::Admin {
                self.dba.log("Restore needs ADMIN mode.".into());
                cx.notify();
                return;
            }
            if !path.exists() {
                self.dba.log(format!("{} does not exist.", path.display()));
                cx.notify();
                return;
            }
            let database = database_name(&params);
            if !self.dba.restore_armed {
                self.dba.restore_armed = true;
                self.dba.log(format!(
                    "Press Restore again to load {} into database \"{database}\".",
                    path.display()
                ));
                cx.notify();
                return;
            }
            self.dba.restore_armed = false;
            (
                "pg_restore",
                build_pg_restore_args(&database, &path, false, 1),
            )
        } else {
            if path.exists() {
                self.dba.log(format!(
                    "{} already exists. Choose a new file name.",
                    path.display()
                ));
                cx.notify();
                return;
            }
            if let Some(parent) = path.parent()
                && let Err(err) = std::fs::create_dir_all(parent)
            {
                self.dba
                    .log(format!("Cannot create {}: {err}", parent.display()));
                cx.notify();
                return;
            }
            let options = BackupOptions {
                format: self.dba.backup_format,
                schema_only: false,
                data_only: false,
                jobs: 1,
                output_path: path,
            };
            ("pg_dump", build_pg_dump_args(&options))
        };

        let tunneled = session.is_tunneled();
        let user_dir = self
            .env
            .settings
            .pg_tools_dir
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let server_ver = self
            .dba
            .dash
            .kpis
            .as_ref()
            .map(|k| k.version.as_str())
            .filter(|v| !v.is_empty());
        let resolved =
            crate::pg_tools::resolve_tool(tool, user_dir.as_deref(), &self.env.data_dir, None);
        if let Some(ref r) = resolved
            && let Err(err) = crate::pg_tools::ensure_tool_for_server(r, server_ver)
        {
            self.dba.log(err);
            cx.notify();
            return;
        }
        let binary = resolved
            .as_ref()
            .map(|r| r.binary.clone())
            .unwrap_or_else(|| PathBuf::from(tool));

        let events = self.events.clone();
        self.dba.tool_running = true;
        self.dba
            .log(format!("{} {}", binary.display(), args.join(" ")));
        self.env.runtime.spawn(async move {
            // The session is kept alive so an SSH tunnel stays open.
            let _session = session;
            let outcome = async {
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
                        .map(|s| stream_lines(s, tool, events.clone())),
                    child
                        .stderr
                        .take()
                        .map(|s| stream_lines(s, tool, events.clone())),
                ];
                let status = child.wait().await?;
                for reader in readers.into_iter().flatten() {
                    let _ = reader.await;
                }
                Ok::<_, std::io::Error>(status)
            }
            .await;
            let line = match outcome {
                Ok(status) if status.success() => format!("{tool} finished."),
                Ok(status) => format!("{tool} failed: {status}"),
                Err(err) => format!("Could not run {tool}: {err}"),
            };
            let _ = events.send(UiEvent::ToolLog(line));
            let _ = events.send(UiEvent::ToolFinished);
        });
        cx.notify();
    }

    pub(super) fn render_dba_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let border = self.c(self.palette.border);

        let fg0 = self.c(self.palette.fg0);
        let fg_muted = self.c(self.palette.fg_muted);
        let accent = self.c(self.palette.accent);
        let mut strip = h_flex()
            .h(px(super::ui::TAB_BAR_H))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .items_center()
            .bg(self.c(self.palette.bg1))
            .border_b_1()
            .border_color(border);
        for (idx, (tab, label)) in TABS.iter().enumerate() {
            let tab = *tab;
            let active = self.dba.tab == tab;
            strip = strip.child(
                div()
                    .id(("dba-tab", idx))
                    .relative()
                    .h_full()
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
                                .h(px(2.))
                                .bg(accent),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.open_dba_tab(tab, cx)))
                    .child(*label),
            );
        }

        let body = match self.dba.tab {
            DbaTab::Dashboard => self.render_dashboard(cx).into_any_element(),
            DbaTab::Activity => self.render_activity(cx).into_any_element(),
            DbaTab::Locks => self.render_locks(cx).into_any_element(),
            DbaTab::Maintenance => self.render_maintenance(cx).into_any_element(),
            DbaTab::Backup => self.render_backup(cx).into_any_element(),
            DbaTab::Config => self.render_config(cx).into_any_element(),
            DbaTab::SchemaDiff => self.render_schema_diff(cx).into_any_element(),
        };

        let mut log = v_flex()
            .p_2()
            .gap_0p5()
            .border_t_1()
            .border_color(border)
            .flex_shrink_0();
        for line in self.dba.log.iter().rev().take(4).rev() {
            let (icon, tone) = super::maint_view::log_tone(line);
            log = log.child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        gpui_kit::component::Icon::new(icon)
                            .size(px(12.))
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
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(log)
    }
}
