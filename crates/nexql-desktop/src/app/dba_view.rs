//! The DBA panel: dashboard, activity, lock tree, maintenance and backup.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use gpui_kit::component::{
    Sizable as _, h_flex,
    input::{Input, InputState},
    v_flex,
};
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

use super::query::{Origin, audit};
use super::ui::Btn;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, ResultTab, UiEvent};
use crate::dba::{
    ACTIVITY_QUERY_SQL, BackupFormat, BackupOptions, DASHBOARD_SQL, LOCKS_SQL, LockSession,
    MaintenanceOp, PROGRESS_VACUUM_SQL, PgPassTempFile, build_maintenance_sql, build_pg_dump_args,
    build_pg_restore_args, cancel_backend_sql, database_name, libpq_env, lock_tree,
    parse_lock_rows, terminate_backend_sql,
};

type Rows = Vec<Vec<Option<String>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DbaTab {
    Dashboard,
    Activity,
    Locks,
    Maintenance,
    Backup,
}

const TABS: &[(DbaTab, &str)] = &[
    (DbaTab::Dashboard, "Dashboard"),
    (DbaTab::Activity, "Activity"),
    (DbaTab::Locks, "Locks"),
    (DbaTab::Maintenance, "Maintenance"),
    (DbaTab::Backup, "Backup / Restore"),
];

pub(super) enum DbaReply {
    Dashboard(Result<Rows, String>),
    Activity(Result<Rows, String>),
    Locks(Result<Rows, String>),
    Progress(Result<Rows, String>),
    Signal {
        sql: String,
        result: Result<(), String>,
    },
}

pub(super) struct DbaState {
    pub tab: DbaTab,
    pid_input: Entity<InputState>,
    pub maint_table_input: Entity<InputState>,
    maint_op: MaintenanceOp,
    maint_verbose: bool,
    backup_format: BackupFormat,
    backup_path_input: Entity<InputState>,
    /// Destructive buttons need a second press.
    restore_armed: bool,
    terminate_armed: Option<i32>,
    pub tool_running: bool,
    log: Vec<String>,
    pub dashboard: Vec<(String, String)>,
    pub activity: Rows,
    pub locks: Vec<(usize, LockSession)>,
    progress: Option<Rows>,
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
            pid_input: cx.new(|cx| InputState::new(window, cx).placeholder("PID")),
            maint_table_input: cx.new(|cx| InputState::new(window, cx).placeholder("schema.table")),
            maint_op: MaintenanceOp::VacuumAnalyze,
            maint_verbose: false,
            backup_format: BackupFormat::Custom,
            backup_path_input: cx
                .new(|cx| InputState::new(window, cx).default_value(default_backup)),
            restore_armed: false,
            terminate_armed: None,
            tool_running: false,
            log: Vec::new(),
            dashboard: Vec::new(),
            activity: Vec::new(),
            locks: Vec::new(),
            progress: None,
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
        self.dashboard.clear();
        self.activity.clear();
        self.locks.clear();
        self.progress = None;
        self.restore_armed = false;
        self.terminate_armed = None;
    }
}

/// Runs one statement on `session` in the given mode and discards its rows.
async fn execute(session: &PinnedSession, sql: &str, mode: AccessMode) -> Result<(), String> {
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
    fn read_on_meta(&mut self, sql: &'static str, reply: fn(Result<Rows, String>) -> DbaReply) {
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
        self.dba.tab = tab;
        self.refresh_dba_tab();
        cx.notify();
    }

    pub(super) fn refresh_dba_tab(&mut self) {
        if self.live().is_none() {
            return;
        }
        match self.dba.tab {
            DbaTab::Dashboard => self.read_on_meta(DASHBOARD_SQL, DbaReply::Dashboard),
            DbaTab::Activity => self.read_on_meta(ACTIVITY_QUERY_SQL, DbaReply::Activity),
            DbaTab::Locks => self.read_on_meta(LOCKS_SQL, DbaReply::Locks),
            DbaTab::Maintenance | DbaTab::Backup => {}
        }
    }

    pub(super) fn on_dba_reply(&mut self, reply: DbaReply) {
        match reply {
            DbaReply::Dashboard(Ok(rows)) => {
                self.dba.dashboard = rows
                    .into_iter()
                    .map(|r| {
                        let mut cells = r.into_iter().map(Option::unwrap_or_default);
                        (
                            cells.next().unwrap_or_default(),
                            cells.next().unwrap_or_default(),
                        )
                    })
                    .collect();
            }
            DbaReply::Activity(Ok(rows)) => self.dba.activity = rows,
            DbaReply::Locks(Ok(rows)) => self.dba.locks = lock_tree(&parse_lock_rows(&rows)),
            DbaReply::Progress(Ok(rows)) => self.dba.progress = Some(rows),
            DbaReply::Dashboard(Err(e))
            | DbaReply::Activity(Err(e))
            | DbaReply::Locks(Err(e))
            | DbaReply::Progress(Err(e)) => self.dba.log(e),
            DbaReply::Signal { sql, result } => {
                match result {
                    Ok(()) => self.dba.log(format!("Done: {sql}")),
                    Err(e) => self.dba.log(format!("Failed: {sql}: {e}")),
                }
                self.refresh_dba_tab();
            }
        }
    }

    fn signal_backend(&mut self, terminate: bool, cx: &mut Context<Self>) {
        let raw = self.dba.pid_input.read(cx).value().trim().to_string();
        let Ok(pid) = raw.parse::<i32>() else {
            self.dba.log(format!("\"{raw}\" is not a process id."));
            cx.notify();
            return;
        };
        let allowed = match self.access_mode {
            AccessMode::Admin => true,
            AccessMode::Write => !terminate,
            AccessMode::Read => false,
        };
        if !allowed {
            let needs = if terminate { "ADMIN" } else { "WRITE or ADMIN" };
            self.dba.log(format!("This needs {needs} mode."));
            cx.notify();
            return;
        }
        if terminate && self.dba.terminate_armed != Some(pid) {
            self.dba.terminate_armed = Some(pid);
            self.dba.log(format!(
                "Press Terminate again to disconnect process {pid}."
            ));
            cx.notify();
            return;
        }
        self.dba.terminate_armed = None;
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        let sql = if terminate {
            terminate_backend_sql(pid)
        } else {
            cancel_backend_sql(pid)
        };
        let mode = self.access_mode;
        let profile = self.active_profile.clone().unwrap_or_default();
        let database = self.database_name();
        if let Err(why) = audit(
            &self.env.state_store,
            &profile,
            &database,
            mode,
            "backend_signal",
            &sql,
        ) {
            self.dba.log(format!("Audit log failed: {why}"));
        }
        let (events, generation) = (self.events.clone(), self.generation);
        self.env.runtime.spawn(async move {
            let result = execute(&meta, &sql, mode).await;
            let _ = events.send(UiEvent::Dba {
                generation,
                reply: DbaReply::Signal { sql, result },
            });
        });
        cx.notify();
    }

    fn run_maintenance(&mut self, cx: &mut Context<Self>) {
        if self.access_mode == AccessMode::Read {
            self.dba
                .log("Switch from READ to WRITE to run maintenance.".into());
            cx.notify();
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

    fn run_backup_tool(&mut self, restore: bool, cx: &mut Context<Self>) {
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
            .dashboard
            .iter()
            .find(|(k, _)| k == "Server version")
            .map(|(_, v)| v.as_str());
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
                let mut child = Command::new(&binary)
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
        };

        let mut log = v_flex()
            .p_2()
            .gap_0p5()
            .border_t_1()
            .border_color(border)
            .flex_shrink_0();
        for line in self.dba.log.iter().rev().take(4).rev() {
            log = log.child(self.muted(line.clone()));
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

    fn refresh_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex().child(
            self.button("dba-refresh-btn", "Refresh", Btn::Primary)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.refresh_dba_tab();
                    cx.notify();
                })),
        )
    }

    fn render_dashboard(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut cards = h_flex().flex_wrap().gap_2();
        for (label, value) in &self.dba.dashboard {
            cards = cards.child(
                v_flex()
                    .w(px(190.))
                    .p_2()
                    .border_1()
                    .border_color(self.c(self.palette.border_strong))
                    .child(self.muted(label.clone()))
                    .child(div().text_sm().child(value.clone())),
            );
        }
        v_flex()
            .p_3()
            .gap_2()
            .child(self.refresh_button(cx))
            .child(cards)
    }

    fn signal_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .w(px(110.))
                    .child(Input::new(&self.dba.pid_input).small()),
            )
            .child(
                self.button("dba-cancel-pid-btn", "Cancel query", Btn::Normal)
                    .on_click(cx.listener(|this, _, _, cx| this.signal_backend(false, cx))),
            )
            .child(
                self.button("dba-term-pid-btn", "Terminate", Btn::Danger)
                    .on_click(cx.listener(|this, _, _, cx| this.signal_backend(true, cx))),
            )
            .child(self.muted("Click a row to fill in its PID."))
    }

    /// A clickable row that copies its PID into the input.
    fn pid_row(
        &self,
        id: (&'static str, usize),
        pid: String,
        text: String,
        indent: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .pl(px(indent as f32 * 18.))
            .py_0p5()
            .cursor_pointer()
            .text_ui()
            .whitespace_nowrap()
            .on_click(cx.listener(move |this, _, window, cx| {
                let pid = pid.clone();
                this.dba
                    .pid_input
                    .update(cx, |input, cx| input.set_value(pid, window, cx));
            }))
            .child(text)
    }

    fn render_activity(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = v_flex()
            .p_3()
            .gap_2()
            .child(self.refresh_button(cx))
            .child(self.signal_controls(cx));
        for (idx, row) in self.dba.activity.iter().enumerate() {
            let cells: Vec<&str> = row.iter().map(|v| v.as_deref().unwrap_or("-")).collect();
            let pid = cells.first().copied().unwrap_or_default().to_string();
            let text = cells.join("  ·  ").replace('\n', " ");
            list = list.child(self.pid_row(("activity-row", idx), pid, text, 0, cx));
        }
        list
    }

    fn render_locks(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = v_flex()
            .p_3()
            .gap_2()
            .child(self.refresh_button(cx))
            .child(self.signal_controls(cx));
        if self.dba.locks.is_empty() {
            list = list.child(self.muted("No sessions are blocking each other."));
        }
        for (idx, (depth, lock)) in self.dba.locks.iter().enumerate() {
            let marker = if *depth == 0 { "blocker" } else { "waiting" };
            let text = format!(
                "{marker} {} · {} · {} · {} · {}",
                lock.pid,
                lock.user,
                lock.state,
                lock.duration,
                lock.query.replace('\n', " ")
            );
            list =
                list.child(self.pid_row(("lock-row", idx), lock.pid.to_string(), text, *depth, cx));
        }
        list
    }

    fn render_maintenance(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let table = self.dba.maint_table_input.read(cx).value().to_string();
        let preview = build_maintenance_sql(self.dba.maint_op, &table, self.dba.maint_verbose)
            .unwrap_or_else(|why| why);
        let mut ops = h_flex().gap_1p5();
        for (idx, op) in [
            MaintenanceOp::Vacuum,
            MaintenanceOp::VacuumAnalyze,
            MaintenanceOp::VacuumFull,
            MaintenanceOp::Analyze,
            MaintenanceOp::ReindexTable,
        ]
        .into_iter()
        .enumerate()
        {
            let kind = if self.dba.maint_op == op {
                Btn::Active
            } else {
                Btn::Normal
            };
            ops = ops.child(self.button(("maint-op", idx), op.label(), kind).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.dba.maint_op = op;
                    cx.notify();
                }),
            ));
        }
        let verbose = if self.dba.maint_verbose {
            Btn::Active
        } else {
            Btn::Normal
        };

        v_flex()
            .p_3()
            .gap_2()
            .child(
                div()
                    .w(px(260.))
                    .child(Input::new(&self.dba.maint_table_input).small()),
            )
            .child(
                ops.child(
                    self.button("maint-verbose-btn", "VERBOSE", verbose)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.dba.maint_verbose = !this.dba.maint_verbose;
                            cx.notify();
                        })),
                ),
            )
            .child(self.muted(preview))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        self.button("maint-run-btn", "Run", Btn::Primary)
                            .on_click(cx.listener(|this, _, _, cx| this.run_maintenance(cx))),
                    )
                    .child(
                        self.button("maint-progress-btn", "Check vacuum progress", Btn::Normal)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.read_on_meta(PROGRESS_VACUUM_SQL, DbaReply::Progress);
                                cx.notify();
                            })),
                    ),
            )
            .when_some(self.dba.progress.as_ref(), |el, rows| {
                let mut list = v_flex().gap_0p5();
                if rows.is_empty() {
                    list = list.child(self.muted("No vacuum is running."));
                }
                for row in rows {
                    let cells: Vec<&str> =
                        row.iter().map(|v| v.as_deref().unwrap_or("-")).collect();
                    list = list.child(div().text_ui().child(cells.join("  ·  ")));
                }
                el.child(list)
            })
    }

    fn render_backup(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut formats = h_flex().gap_1p5();
        for (idx, format) in [
            BackupFormat::Custom,
            BackupFormat::PlainSql,
            BackupFormat::Directory,
            BackupFormat::Tar,
        ]
        .into_iter()
        .enumerate()
        {
            let kind = if self.dba.backup_format == format {
                Btn::Active
            } else {
                Btn::Normal
            };
            formats = formats.child(
                self.button(("bak-fmt", idx), format.label(), kind)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.dba.backup_format = format;
                        cx.notify();
                    })),
            );
        }
        v_flex()
            .p_3()
            .gap_2()
            .child(formats)
            .child(
                div()
                    .w(px(460.))
                    .child(Input::new(&self.dba.backup_path_input).small()),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        self.button("bak-dump-btn", "Back up", Btn::Primary)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.run_backup_tool(false, cx)),
                            ),
                    )
                    .child(
                        self.button(
                            "bak-restore-btn",
                            if self.dba.restore_armed {
                                "Confirm restore"
                            } else {
                                "Restore"
                            },
                            Btn::Danger,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.run_backup_tool(true, cx))),
                    ),
            )
            .child(self.muted(
                "Uses pg_dump and pg_restore from your PATH. Restore plain SQL files with psql.",
            ))
    }
}
