//! The Scheduled Jobs tab: pg_cron jobs and recent runs (with New, Edit,
//! Enable, Disable and Delete, each previewing its SQL and running through the
//! normal WRITE + audit path), plus a read-only view of pgAgent jobs when that
//! schema exists.

use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use nexql_policy::AccessMode;

use super::dba_view::{DbaReply, execute};
use super::query::audit;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, UiEvent};
use crate::access::{Control as _, Role};
use crate::cron_jobs::{
    AGENT_SQL, AgentJob, CronJob, JOBS_SQL, JobSpec, Notice, PROBE_SQL, Probe, RUNS_SQL,
    active_sql, create_sql, delete_sql, edit_sql, notice, parse_agent_jobs, parse_jobs,
    parse_probe,
};
use crate::dashboard::fmt_duration;
use crate::kit::{Btn, zpx};

pub(super) struct CronLoad {
    pub request: u64,
    pub probe: Probe,
    pub jobs: Vec<CronJob>,
    pub agent_jobs: Vec<AgentJob>,
    pub runs_error: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum JobFormMode {
    New,
    Edit(i64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingAction {
    title: String,
    sql: String,
    danger: bool,
}

pub(super) struct CronState {
    pub probe: Probe,
    pub jobs: Vec<CronJob>,
    pub agent_jobs: Vec<AgentJob>,
    pub runs_error: Option<String>,
    pub error: Option<String>,
    pub loaded: bool,
    pub in_flight: bool,
    pub expanded: Option<i64>,
    pub request: u64,
    form: Option<JobFormMode>,
    pub name_input: Entity<InputState>,
    pub schedule_input: Entity<InputState>,
    pub command_input: Entity<InputState>,
    pub database_input: Entity<InputState>,
    pending: Option<PendingAction>,
}

impl CronState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<NexqlDesktopApp>) -> Self {
        let make =
            |placeholder: &'static str, window: &mut Window, cx: &mut Context<NexqlDesktopApp>| {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
                cx.subscribe(&input, |_, _, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                })
                .detach();
                input
            };
        Self {
            probe: Probe::default(),
            jobs: Vec::new(),
            agent_jobs: Vec::new(),
            runs_error: None,
            error: None,
            loaded: false,
            in_flight: false,
            expanded: None,
            request: 0,
            form: None,
            name_input: make("optional job name", window, cx),
            schedule_input: make("0 3 * * * or 30 seconds", window, cx),
            command_input: make("SQL to run, e.g. VACUUM ANALYZE public.events", window, cx),
            database_input: make("same database", window, cx),
            pending: None,
        }
    }

    pub(super) fn forget_server(&mut self) {
        self.probe = Probe::default();
        self.jobs.clear();
        self.agent_jobs.clear();
        self.runs_error = None;
        self.error = None;
        self.loaded = false;
        self.in_flight = false;
        self.expanded = None;
        self.form = None;
        self.pending = None;
        self.request += 1;
    }

    fn current_spec(&self, cx: &gpui_kit::App) -> JobSpec {
        JobSpec {
            name: self.name_input.read(cx).value().to_string(),
            schedule: self.schedule_input.read(cx).value().to_string(),
            command: self.command_input.read(cx).value().to_string(),
            database: self.database_input.read(cx).value().to_string(),
        }
    }
}

impl NexqlDesktopApp {
    pub(super) fn refresh_cron_jobs(&mut self) {
        if self.ws.dba.cron.in_flight {
            return;
        }
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        let state = &mut self.ws.dba.cron;
        state.in_flight = true;
        state.request += 1;
        let request = state.request;
        let (events, workspace) = (self.events.clone(), self.ws.id);

        self.env.runtime.spawn(async move {
            let load = match meta.query_rows(PROBE_SQL).await {
                Err(err) => CronLoad {
                    request,
                    probe: Probe::default(),
                    jobs: Vec::new(),
                    agent_jobs: Vec::new(),
                    runs_error: None,
                    error: Some(err.to_string()),
                },
                Ok(probe_rows) => {
                    let probe = parse_probe(&probe_rows);
                    let mut error = None;
                    let mut runs_error = None;
                    let mut jobs = Vec::new();
                    let mut agent_jobs = Vec::new();

                    if probe.installed {
                        match meta.query_rows(JOBS_SQL).await {
                            Ok(job_rows) => {
                                let run_rows = if probe.has_runs {
                                    match meta.query_rows(RUNS_SQL).await {
                                        Ok(rows) => rows,
                                        Err(err) => {
                                            runs_error = Some(err.to_string());
                                            Vec::new()
                                        }
                                    }
                                } else {
                                    Vec::new()
                                };
                                jobs = parse_jobs(&job_rows, &run_rows);
                            }
                            Err(err) => error = Some(err.to_string()),
                        }
                    }

                    if probe.pgagent {
                        match meta.query_rows(AGENT_SQL).await {
                            Ok(rows) => agent_jobs = parse_agent_jobs(&rows),
                            Err(err) if error.is_none() => error = Some(err.to_string()),
                            Err(_) => {}
                        }
                    }

                    CronLoad {
                        request,
                        probe,
                        jobs,
                        agent_jobs,
                        runs_error,
                        error,
                    }
                }
            };

            let _ = events.send(UiEvent::Dba {
                workspace,
                reply: DbaReply::Cron(Box::new(load)),
            });
        });
    }

    pub(super) fn on_cron_jobs(&mut self, load: CronLoad) {
        let state = &mut self.ws.dba.cron;
        if load.request != state.request {
            return;
        }
        state.in_flight = false;
        state.loaded = true;
        state.probe = load.probe;
        state.jobs = load.jobs;
        state.agent_jobs = load.agent_jobs;
        state.runs_error = load.runs_error;
        state.error = load.error;
        if let Some(id) = state.expanded
            && !state.jobs.iter().any(|j| j.id == id)
        {
            state.expanded = None;
        }
    }

    fn open_new_cron_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let c = &mut self.ws.dba.cron;
        c.pending = None;
        c.form = Some(JobFormMode::New);
        let db = c.probe.database.clone();
        c.name_input.update(cx, |i, cx| i.set_value("", window, cx));
        c.schedule_input
            .update(cx, |i, cx| i.set_value("0 3 * * *", window, cx));
        c.command_input
            .update(cx, |i, cx| i.set_value("", window, cx));
        c.database_input
            .update(cx, |i, cx| i.set_value(db, window, cx));
        cx.notify();
    }

    fn open_edit_cron_form(&mut self, job: &CronJob, window: &mut Window, cx: &mut Context<Self>) {
        let c = &mut self.ws.dba.cron;
        c.pending = None;
        c.form = Some(JobFormMode::Edit(job.id));
        c.name_input
            .update(cx, |i, cx| i.set_value(job.name.clone(), window, cx));
        c.schedule_input
            .update(cx, |i, cx| i.set_value(job.schedule.clone(), window, cx));
        c.command_input
            .update(cx, |i, cx| i.set_value(job.command.clone(), window, cx));
        c.database_input
            .update(cx, |i, cx| i.set_value(job.database.clone(), window, cx));
        cx.notify();
    }

    fn run_cron_sql(&mut self, sql: String, cx: &mut Context<Self>) {
        if self.ws.access_mode == AccessMode::Read {
            self.ws
                .dba
                .log("Switch from READ to WRITE to change scheduled jobs.".into());
            self.offer_mode(
                AccessMode::Write,
                "Changing scheduled jobs needs WRITE mode.",
                None,
                cx,
            );
            return;
        }
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        let mode = self.ws.access_mode;
        let profile = self.ws.profile.clone().unwrap_or_default();
        let database = self.database_name();
        if let Err(why) = audit(
            &self.env.state_store,
            &profile,
            &database,
            mode,
            "cron_job",
            &sql,
        ) {
            self.ws.dba.log(format!("Audit log failed: {why}"));
        }
        self.ws.dba.cron.form = None;
        self.ws.dba.cron.pending = None;
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let result = execute(&meta, &sql, mode).await;
            let _ = events.send(UiEvent::Dba {
                workspace,
                reply: DbaReply::Signal { sql, result },
            });
        });
        cx.notify();
    }

    pub(super) fn render_cron(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let c = &self.ws.dba.cron;
        let mono = cx.theme().mono_font_family.clone();

        let mut toolbar = h_flex().gap_2().items_center().flex_wrap().child(
            div()
                .text_ui()
                .text_color(self.c(p.fg0))
                .child("Scheduled jobs"),
        );
        if c.probe.installed {
            toolbar = toolbar
                .child(self.icon_chip(
                    "cron-count",
                    LucideIcon::Clock,
                    format!("{} jobs", c.jobs.len()),
                    "pg_cron jobs in this database",
                    self.c(p.accent),
                ))
                .child(
                    self.icon_label_button("cron-new", LucideIcon::Plus, "New job", Btn::Primary)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_new_cron_form(window, cx);
                        })),
                );
        }
        toolbar = toolbar.child(div().flex_1()).child(
            self.icon_button(
                "cron-refresh",
                LucideIcon::RefreshCw,
                "Read scheduled jobs again",
                false,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.refresh_cron_jobs();
                cx.notify();
            })),
        );

        let mut content = v_flex().p_3().gap_3().child(toolbar);

        if self.live().is_none() {
            return content.child(self.muted("Connect to a server to view scheduled jobs."));
        }
        if !c.loaded {
            return content.child(self.muted("Loading…"));
        }
        if let Some(err) = &c.error {
            content = content.child(self.muted(format!("Could not read scheduled jobs: {err}")));
        }

        if let Some(pending) = &c.pending {
            content = content.child(self.render_cron_pending(pending, mono.clone(), cx));
        }
        if let Some(mode) = &c.form {
            content = content.child(self.render_cron_form(mode, mono.clone(), cx));
        }

        if c.probe.installed {
            if let Some(runs_err) = &c.runs_error {
                content = content
                    .child(self.muted(format!("Could not read cron.job_run_details: {runs_err}")));
            }
            if c.jobs.is_empty() {
                content = content
                    .child(self.muted("No pg_cron jobs yet. Click New job to schedule one."));
            } else {
                content = content.child(self.render_cron_table(mono.clone(), cx));
            }
        } else if let Some(n) = notice(&c.probe) {
            let elsewhere = c
                .probe
                .home
                .as_ref()
                .is_some_and(|h| *h != c.probe.database);
            if !c.probe.pgagent || elsewhere {
                content = content.child(self.render_cron_notice(&n, mono.clone(), cx));
            }
        }

        if c.probe.pgagent {
            content = content.child(self.render_pgagent_table(cx));
        }

        content
    }

    fn render_cron_notice(
        &self,
        n: &Notice,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = &self.palette;
        let mut card = v_flex()
            .p_3()
            .gap_2()
            .rounded(zpx(6.))
            .bg(self.c(p.bg1))
            .border_1()
            .border_color(self.c(p.border))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Icon::new(LucideIcon::Info)
                            .size(zpx(15.))
                            .text_color(self.c(p.accent)),
                    )
                    .child(
                        div()
                            .text_ui()
                            .text_color(self.c(p.fg0))
                            .child(n.title.clone()),
                    ),
            )
            .child(
                div()
                    .text_ui()
                    .text_color(self.c(p.fg_muted))
                    .child(n.help.clone()),
            );
        if let Some(sql) = &n.sql {
            let open_sql = sql.clone();
            card = card
                .child(self.code_block("cron-notice-sql".into(), sql.clone(), mono))
                .child(
                    h_flex().gap_2().child(
                        self.icon_label_button(
                            "cron-notice-open",
                            LucideIcon::FileCode,
                            "Open in editor",
                            Btn::Normal,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open_script_tab(
                                    "pg_cron_setup.sql".into(),
                                    open_sql.clone(),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    ),
                );
        }
        card
    }

    fn render_cron_pending(
        &self,
        pending: &PendingAction,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = &self.palette;
        let run_sql = pending.sql.clone();
        let edit_sql_str = pending.sql.clone();
        v_flex()
            .p_3()
            .gap_2()
            .rounded(zpx(6.))
            .bg(self.c(p.bg1))
            .border_1()
            .border_color(if pending.danger {
                self.c(p.err)
            } else {
                self.c(p.accent)
            })
            .child(
                div()
                    .text_ui()
                    .text_color(self.c(p.fg0))
                    .child(pending.title.clone()),
            )
            .child(self.code_block("cron-pending-sql".into(), pending.sql.clone(), mono))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        self.icon_label_button(
                            "cron-pending-run",
                            LucideIcon::Play,
                            "Run SQL",
                            if pending.danger {
                                Btn::Danger
                            } else {
                                Btn::Primary
                            },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.run_cron_sql(run_sql.clone(), cx);
                        })),
                    )
                    .child(
                        self.icon_label_button(
                            "cron-pending-editor",
                            LucideIcon::FileCode,
                            "Open in editor",
                            Btn::Ghost,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open_script_tab(
                                    "cron_job.sql".into(),
                                    edit_sql_str.clone(),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(
                        self.button("cron-pending-cancel", "Cancel", Btn::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ws.dba.cron.pending = None;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_cron_form(
        &self,
        mode: &JobFormMode,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = &self.palette;
        let c = &self.ws.dba.cron;
        let spec = c.current_spec(cx);
        let (heading, preview) = match mode {
            JobFormMode::New => (
                "New pg_cron job".to_string(),
                create_sql(&spec, &c.probe.database),
            ),
            JobFormMode::Edit(id) => {
                let job = c.jobs.iter().find(|j| j.id == *id);
                let title = job
                    .map(|j| format!("Edit {} (id {})", j.title(), j.id))
                    .unwrap_or_else(|| format!("Edit job {id}"));
                let sql = match job {
                    Some(j) => edit_sql(j, &spec),
                    None => Err("This job no longer exists.".into()),
                };
                (title, sql)
            }
        };

        let field = |label: &'static str, input: &Entity<InputState>| {
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .w(zpx(90.))
                        .text_xs()
                        .text_color(self.c(p.fg_muted))
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(input).aria_label(label).small()),
                )
        };

        let mut card = v_flex()
            .p_3()
            .gap_2()
            .rounded(zpx(6.))
            .bg(self.c(p.bg1))
            .border_1()
            .border_color(self.c(p.accent))
            .child(div().text_ui().text_color(self.c(p.fg0)).child(heading));

        if matches!(mode, JobFormMode::New) {
            card = card.child(field("Name", &c.name_input));
        }
        card = card
            .child(field("Schedule", &c.schedule_input))
            .child(field("Command", &c.command_input))
            .child(field("Database", &c.database_input));

        match preview {
            Ok(sql) => {
                let run_sql = sql.clone();
                let open_sql = sql.clone();
                card = card
                    .child(self.code_block("cron-form-sql".into(), sql, mono))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                self.icon_label_button(
                                    "cron-form-run",
                                    LucideIcon::Play,
                                    "Run SQL",
                                    Btn::Primary,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.run_cron_sql(run_sql.clone(), cx);
                                    },
                                )),
                            )
                            .child(
                                self.icon_label_button(
                                    "cron-form-editor",
                                    LucideIcon::FileCode,
                                    "Open in editor",
                                    Btn::Ghost,
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.open_script_tab(
                                            "cron_job.sql".into(),
                                            open_sql.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                self.button("cron-form-cancel", "Cancel", Btn::Ghost)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ws.dba.cron.form = None;
                                        cx.notify();
                                    })),
                            ),
                    );
            }
            Err(err) => {
                card = card
                    .child(div().text_xs().text_color(self.c(p.warn)).child(err))
                    .child(
                        h_flex().gap_2().child(
                            self.button("cron-form-cancel", "Cancel", Btn::Ghost)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ws.dba.cron.form = None;
                                    cx.notify();
                                })),
                        ),
                    );
            }
        }
        card
    }

    fn render_cron_table(&self, mono: SharedString, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let c = &self.ws.dba.cron;
        let fg_muted = self.c(p.fg_muted);
        let hover = self.hover_bg();

        let cell = |w: Option<f32>| {
            let el = div().min_w_0().px_1().truncate();
            match w {
                Some(w) => el.w(zpx(w)).flex_shrink_0(),
                None => el.flex_1(),
            }
        };
        let widths = [
            Some(160.),
            Some(80.),
            Some(120.),
            Some(110.),
            None,
            Some(180.),
            Some(210.),
        ];
        let mut header = h_flex().pb_1().border_b_1().border_color(self.c(p.border));
        for (w, title) in widths.iter().zip([
            "Job", "State", "Schedule", "Database", "Command", "Last run", "Actions",
        ]) {
            header = header.child(cell(*w).text_xs().text_color(fg_muted).child(title));
        }

        let mut table = v_flex().min_w(zpx(1060.)).child(header);
        for (idx, job) in c.jobs.iter().enumerate() {
            let job_id = job.id;
            let open = c.expanded == Some(job_id);
            let last_run = job.runs.first();
            let last_label = match last_run {
                Some(r) => format!("{} · {}", r.status, r.started),
                None => "—".into(),
            };
            let last_tone = match last_run.map(|r| r.status.as_str()) {
                Some("succeeded") => p.ok,
                Some("failed") => p.err,
                Some("running" | "starting") => p.accent,
                _ => p.fg_muted,
            };
            let job_for_edit = job.clone();
            let toggle_active = !job.active;
            let toggle_title = if toggle_active {
                format!("Enable {} (id {})", job.title(), job.id)
            } else {
                format!("Disable {} (id {})", job.title(), job.id)
            };
            let delete_title = format!("Delete {} (id {})", job.title(), job.id);

            let mut row = h_flex()
                .id(("cron-job", idx))
                .control(Role::ListItem, job.title())
                .py_1()
                .items_center()
                .text_ui()
                .cursor_pointer()
                .hover(move |st| st.bg(hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let st = &mut this.ws.dba.cron;
                    st.expanded = if st.expanded == Some(job_id) {
                        None
                    } else {
                        Some(job_id)
                    };
                    cx.notify();
                }));
            if idx % 2 == 1 {
                row = row.bg(self.ca(p.bg2, 0.5));
            }

            row = row
                .child(
                    cell(widths[0])
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Icon::new(if open {
                                LucideIcon::ChevronDown
                            } else {
                                LucideIcon::ChevronRight
                            })
                            .size(zpx(12.))
                            .text_color(fg_muted),
                        )
                        .child(job.title()),
                )
                .child(
                    cell(widths[1]).flex().child(
                        div()
                            .px_1p5()
                            .rounded(zpx(4.))
                            .text_xs()
                            .bg(self.ca(if job.active { p.ok } else { p.fg_muted }, 0.16))
                            .text_color(self.c(if job.active { p.ok } else { p.fg_muted }))
                            .child(if job.active { "active" } else { "disabled" }),
                    ),
                )
                .child(
                    cell(widths[2])
                        .font_family(mono.clone())
                        .text_xs()
                        .child(job.schedule.clone()),
                )
                .child(
                    cell(widths[3])
                        .text_xs()
                        .text_color(fg_muted)
                        .child(job.database.clone()),
                )
                .child(
                    cell(widths[4])
                        .font_family(mono.clone())
                        .text_xs()
                        .child(job.command.replace('\n', " ")),
                )
                .child(
                    cell(widths[5])
                        .text_xs()
                        .text_color(self.c(last_tone))
                        .child(last_label),
                )
                .child(
                    cell(widths[6])
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            self.button(("cron-edit", idx), "Edit", Btn::Ghost)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.open_edit_cron_form(&job_for_edit, window, cx);
                                })),
                        )
                        .child(
                            self.button(
                                ("cron-toggle", idx),
                                if job.active { "Disable" } else { "Enable" },
                                Btn::Ghost,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.ws.dba.cron.form = None;
                                    this.ws.dba.cron.pending = Some(PendingAction {
                                        title: toggle_title.clone(),
                                        sql: active_sql(job_id, toggle_active),
                                        danger: false,
                                    });
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            self.button(("cron-del", idx), "Delete", Btn::Ghost)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.ws.dba.cron.form = None;
                                    this.ws.dba.cron.pending = Some(PendingAction {
                                        title: delete_title.clone(),
                                        sql: delete_sql(job_id),
                                        danger: true,
                                    });
                                    cx.notify();
                                })),
                        ),
                );

            table = table.child(row);
            if open {
                table = table.child(self.render_cron_details(job, mono.clone()));
            }
        }
        div().id("cron-table").overflow_x_scroll().child(table)
    }

    fn render_cron_details(&self, job: &CronJob, mono: SharedString) -> impl IntoElement {
        let p = &self.palette;
        let mut detail = v_flex()
            .ml_5()
            .my_1()
            .p_2()
            .gap_2()
            .rounded(zpx(6.))
            .bg(self.c(p.bg1))
            .border_1()
            .border_color(self.c(p.border))
            .child(self.muted(format!(
                "Job #{} · runs as {} on database {}",
                job.id, job.username, job.database
            )))
            .child(self.code_block(
                format!("cron-cmd-{}", job.id),
                job.command.clone(),
                mono.clone(),
            ));

        if job.runs.is_empty() {
            detail = detail.child(self.muted("No recent runs recorded in cron.job_run_details."));
        } else {
            let mut runs_box = v_flex().gap_1().child(
                div()
                    .text_xs()
                    .text_color(self.c(p.fg_muted))
                    .child("Last runs"),
            );
            for run in &job.runs {
                let tone = match run.status.as_str() {
                    "succeeded" => p.ok,
                    "failed" => p.err,
                    "running" | "starting" => p.accent,
                    _ => p.fg_muted,
                };
                let dur = run
                    .seconds
                    .map(|s| fmt_duration(s.max(0.0)))
                    .unwrap_or_else(|| "—".into());
                runs_box = runs_box.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .child(
                            div()
                                .w(zpx(150.))
                                .font_family(mono.clone())
                                .text_color(self.c(p.fg_muted))
                                .child(run.started.clone()),
                        )
                        .child(
                            div()
                                .w(zpx(76.))
                                .text_color(self.c(tone))
                                .child(run.status.clone()),
                        )
                        .child(div().w(zpx(64.)).text_color(self.c(p.fg_muted)).child(dur))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono.clone())
                                .text_color(self.c(p.fg0))
                                .child(run.message.clone()),
                        ),
                );
            }
            detail = detail.child(runs_box);
        }
        detail
    }

    fn render_pgagent_table(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let c = &self.ws.dba.cron;
        let fg_muted = self.c(p.fg_muted);
        let mono = cx.theme().mono_font_family.clone();

        let cell = |w: Option<f32>| {
            let el = div().min_w_0().px_1().truncate();
            match w {
                Some(w) => el.w(zpx(w)).flex_shrink_0(),
                None => el.flex_1(),
            }
        };
        let widths = [
            Some(180.),
            Some(80.),
            Some(160.),
            Some(160.),
            Some(100.),
            None,
        ];
        let mut header = h_flex().pb_1().border_b_1().border_color(self.c(p.border));
        for (w, title) in widths.iter().zip([
            "Job",
            "State",
            "Next run",
            "Last run",
            "Last status",
            "Description",
        ]) {
            header = header.child(cell(*w).text_xs().text_color(fg_muted).child(title));
        }

        let mut table = v_flex().min_w(zpx(860.)).child(header);
        for (idx, job) in c.agent_jobs.iter().enumerate() {
            let status_tone = match job.status.as_str() {
                "succeeded" => p.ok,
                "failed" | "aborted" => p.err,
                "running" => p.accent,
                _ => p.fg_muted,
            };
            let mut row = h_flex().py_1().items_center().text_ui();
            if idx % 2 == 1 {
                row = row.bg(self.ca(p.bg2, 0.5));
            }
            row = row
                .child(cell(widths[0]).child(job.name.clone()))
                .child(
                    cell(widths[1]).flex().child(
                        div()
                            .px_1p5()
                            .rounded(zpx(4.))
                            .text_xs()
                            .bg(self.ca(if job.enabled { p.ok } else { p.fg_muted }, 0.16))
                            .text_color(self.c(if job.enabled { p.ok } else { p.fg_muted }))
                            .child(if job.enabled { "enabled" } else { "disabled" }),
                    ),
                )
                .child(
                    cell(widths[2])
                        .font_family(mono.clone())
                        .text_xs()
                        .text_color(fg_muted)
                        .child(job.next_run.clone()),
                )
                .child(
                    cell(widths[3])
                        .font_family(mono.clone())
                        .text_xs()
                        .text_color(fg_muted)
                        .child(job.last_run.clone()),
                )
                .child(
                    cell(widths[4])
                        .text_xs()
                        .text_color(self.c(status_tone))
                        .child(if job.status.is_empty() {
                            "—".into()
                        } else {
                            job.status.clone()
                        }),
                )
                .child(
                    cell(widths[5])
                        .text_xs()
                        .text_color(fg_muted)
                        .child(job.description.clone()),
                );
            table = table.child(row);
        }

        v_flex()
            .gap_2()
            .pt_2()
            .child(
                div()
                    .text_ui()
                    .text_color(self.c(p.fg0))
                    .child(format!("pgAgent jobs (read-only · {})", c.agent_jobs.len())),
            )
            .child(div().id("pgagent-table").overflow_x_scroll().child(table))
    }
}
