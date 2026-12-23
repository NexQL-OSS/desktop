//! The Server Log tab: tails the server's active log file over SQL in bounded
//! chunks, parses csvlog/jsonlog/stderr, filters by severity and text, and
//! supports refresh and follow. Log contents stay in memory only and are never
//! written to disk, history, or the bot.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};

use super::dba_view::{DbaReply, DbaTab};
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, UiEvent};
use crate::access::{Control as _, Role};
use crate::dashboard::fmt_bytes;
use crate::kit::{Btn, zpx};
use crate::server_log::{
    CHUNK, FILES_SQL, Level, LogEntry, LogFile, MAX_TAIL, PROBE_SQL, Problem, Tail, choose_file,
    current_files_sql, decode_hex, parse_files, parse_probe, problem, read_sql,
};

pub(super) enum ServerLogReply {
    Problem {
        request: u64,
        problem: Problem,
    },
    Loaded {
        request: u64,
        files: Vec<LogFile>,
        chosen: Option<LogFile>,
        tail: Tail,
        entries: Vec<LogEntry>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeverityFilter {
    All,
    Warning,
    Error,
    Fatal,
}

impl SeverityFilter {
    const ALL: [Self; 4] = [Self::All, Self::Warning, Self::Error, Self::Fatal];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Warning => "Warning+",
            Self::Error => "Error+",
            Self::Fatal => "Fatal",
        }
    }

    fn keeps(self, level: Level) -> bool {
        match self {
            Self::All => true,
            Self::Warning => level >= Level::Warning,
            Self::Error => level >= Level::Error,
            Self::Fatal => level >= Level::Fatal,
        }
    }
}

pub(super) struct ServerLogState {
    pub search: Entity<InputState>,
    pub needle: String,
    filter: SeverityFilter,
    pub follow: bool,
    pub wanted_file: Option<String>,
    pub files: Vec<LogFile>,
    pub chosen: Option<LogFile>,
    pub tail: Tail,
    pub entries: Vec<LogEntry>,
    pub problem: Option<Problem>,
    pub loaded: bool,
    pub in_flight: bool,
    pub last_read: Option<Instant>,
    /// Index into `entries` whose extra fields (DETAIL, HINT, STATEMENT) are open.
    pub expanded: Option<usize>,
    pub request: u64,
}

impl ServerLogState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<NexqlDesktopApp>) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Filter message, detail, user or PID")
        });
        cx.subscribe(&search, |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.ws.dba.server_log.needle = input.read(cx).value().to_string();
                cx.notify();
            }
        })
        .detach();
        Self {
            search,
            needle: String::new(),
            filter: SeverityFilter::All,
            follow: false,
            wanted_file: None,
            files: Vec::new(),
            chosen: None,
            tail: Tail::default(),
            entries: Vec::new(),
            problem: None,
            loaded: false,
            in_flight: false,
            last_read: None,
            expanded: None,
            request: 0,
        }
    }

    pub(super) fn forget_server(&mut self) {
        self.follow = false;
        self.wanted_file = None;
        self.files.clear();
        self.chosen = None;
        self.tail = Tail::default();
        self.entries.clear();
        self.problem = None;
        self.loaded = false;
        self.in_flight = false;
        self.last_read = None;
        self.expanded = None;
        self.request += 1;
    }

    fn shown_indices(&self) -> Vec<usize> {
        let needle = self.needle.trim().to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, e)| self.filter.keeps(e.level()) && e.matches(&needle))
            .map(|(i, _)| i)
            .collect()
    }
}

impl NexqlDesktopApp {
    fn server_log_visible(&self) -> bool {
        self.active_rail == RailSection::Dashboard
            && self.ws.dba.tab == DbaTab::ServerLog
            && self.live().is_some()
    }

    /// Called once a second by the dashboard ticker. Reads new bytes when
    /// Follow is on and the Server Log tab is visible.
    pub(super) fn server_log_tick(&mut self) {
        if !self.ws.dba.server_log.follow || !self.server_log_visible() {
            return;
        }
        let due = self
            .ws
            .dba
            .server_log
            .last_read
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
        if due {
            self.refresh_server_log();
        }
    }

    pub(super) fn refresh_server_log(&mut self) {
        if self.ws.dba.server_log.in_flight {
            return;
        }
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        let state = &mut self.ws.dba.server_log;
        state.in_flight = true;
        state.last_read = Some(Instant::now());
        state.request += 1;
        let request = state.request;
        let wanted = state.wanted_file.clone();
        let mut tail = state.tail.clone();
        let (events, workspace) = (self.events.clone(), self.ws.id);

        self.env.runtime.spawn(async move {
            let reply = async {
                let probe_rows = meta
                    .query_rows(PROBE_SQL)
                    .await
                    .map_err(|e| Problem::failed(e.to_string()))?;
                let probe = parse_probe(&probe_rows);
                if let Some(prob) = problem(&probe) {
                    return Err(prob);
                }
                let current_sql = current_files_sql(probe.version);
                let current_rows = meta
                    .query_rows(&current_sql)
                    .await
                    .map_err(|e| Problem::failed(e.to_string()))?;
                let file_rows = meta
                    .query_rows(FILES_SQL)
                    .await
                    .map_err(|e| Problem::failed(e.to_string()))?;
                let files = parse_files(&file_rows);
                let Some((path, chosen)) = choose_file(
                    wanted.as_deref(),
                    &current_rows,
                    &files,
                    probe.directory.as_deref(),
                ) else {
                    return Ok(ServerLogReply::Loaded {
                        request,
                        files,
                        chosen: None,
                        tail: Tail::default(),
                        entries: Vec::new(),
                    });
                };

                if !tail.continues(&path, chosen.size) {
                    tail = Tail::new(&path, chosen.size, CHUNK);
                }
                let binary = probe.may_read_binary;
                let max_chunks = (MAX_TAIL / CHUNK) + 1;
                for _ in 0..max_chunks {
                    if tail.next >= chosen.size {
                        break;
                    }
                    let len = (chosen.size - tail.next).min(CHUNK);
                    let sql = read_sql(&path, tail.next, len, binary);
                    let rows = meta
                        .query_rows(&sql)
                        .await
                        .map_err(|e| Problem::failed(e.to_string()))?;
                    let cell = rows
                        .first()
                        .and_then(|r| r.first())
                        .and_then(|c| c.as_deref())
                        .unwrap_or("");
                    let chunk = if binary {
                        decode_hex(cell).ok_or_else(|| {
                            Problem::failed(
                                "Unexpected hex output from pg_read_binary_file.".into(),
                            )
                        })?
                    } else {
                        cell.as_bytes().to_vec()
                    };
                    if chunk.is_empty() {
                        break;
                    }
                    tail.push(&chunk);
                }
                let entries = tail.entries();
                Ok(ServerLogReply::Loaded {
                    request,
                    files,
                    chosen: Some(chosen),
                    tail,
                    entries,
                })
            }
            .await
            .unwrap_or_else(|prob| ServerLogReply::Problem {
                request,
                problem: prob,
            });

            let _ = events.send(UiEvent::Dba {
                workspace,
                reply: DbaReply::ServerLog(Box::new(reply)),
            });
        });
    }

    pub(super) fn on_server_log(&mut self, reply: ServerLogReply) {
        let state = &mut self.ws.dba.server_log;
        let req = match &reply {
            ServerLogReply::Problem { request, .. } => *request,
            ServerLogReply::Loaded { request, .. } => *request,
        };
        if req != state.request {
            return;
        }
        state.in_flight = false;
        state.loaded = true;
        match reply {
            ServerLogReply::Problem { problem, .. } => {
                state.problem = Some(problem);
                state.follow = false;
            }
            ServerLogReply::Loaded {
                files,
                chosen,
                tail,
                entries,
                ..
            } => {
                state.problem = None;
                state.files = files;
                state.chosen = chosen;
                state.tail = tail;
                state.entries = entries;
                if let Some(exp) = state.expanded
                    && exp >= state.entries.len()
                {
                    state.expanded = None;
                }
            }
        }
    }

    pub(super) fn render_server_log(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let s = &self.ws.dba.server_log;
        let mono = cx.theme().mono_font_family.clone();

        let mut sev_filters = h_flex().gap_1();
        for (idx, f) in SeverityFilter::ALL.into_iter().enumerate() {
            let kind = if s.filter == f {
                Btn::Active
            } else {
                Btn::Ghost
            };
            sev_filters = sev_filters.child(
                self.button(("log-sev", idx), f.label(), kind)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ws.dba.server_log.filter = f;
                        cx.notify();
                    })),
            );
        }

        let toolbar = h_flex()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(
                div()
                    .w(zpx(300.))
                    .child(Input::new(&s.search).aria_label("Search the log").small()),
            )
            .child(sev_filters)
            .child(div().flex_1())
            .child(
                self.icon_label_button(
                    "log-follow",
                    if s.follow {
                        LucideIcon::Square
                    } else {
                        LucideIcon::Play
                    },
                    if s.follow { "Following" } else { "Follow" },
                    if s.follow { Btn::Active } else { Btn::Ghost },
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ws.dba.server_log.follow = !this.ws.dba.server_log.follow;
                    if this.ws.dba.server_log.follow {
                        this.refresh_server_log();
                    }
                    cx.notify();
                })),
            )
            .child(
                self.icon_button(
                    "log-refresh",
                    LucideIcon::RefreshCw,
                    "Read the log tail again",
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.refresh_server_log();
                    cx.notify();
                })),
            );

        let mut file_bar = h_flex().gap_1().items_center().flex_wrap();
        if !s.files.is_empty() {
            file_bar = file_bar.child(self.muted("File:"));
            for (idx, file) in s.files.iter().take(6).enumerate() {
                let active = s.chosen.as_ref().is_some_and(|c| c.name == file.name);
                let name = file.name.clone();
                let label = format!("{} ({})", file.name, fmt_bytes(file.size as f64));
                file_bar = file_bar.child(
                    self.button(
                        ("log-file", idx),
                        label,
                        if active { Btn::Active } else { Btn::Ghost },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let st = &mut this.ws.dba.server_log;
                        st.wanted_file = Some(name.clone());
                        st.tail = Tail::default();
                        st.expanded = None;
                        this.refresh_server_log();
                        cx.notify();
                    })),
                );
            }
        }

        let shown = s.shown_indices();
        let body = if self.live().is_none() {
            self.muted("Connect to a server to read its log.")
                .into_any_element()
        } else if let Some(prob) = &s.problem {
            self.render_log_problem(prob, mono.clone(), cx)
                .into_any_element()
        } else if !s.loaded {
            self.muted("Loading…").into_any_element()
        } else if s.chosen.is_none() {
            self.muted("No log files found in the log directory.")
                .into_any_element()
        } else if shown.is_empty() {
            self.muted("No log entries match.").into_any_element()
        } else {
            self.render_log_entries(&shown, mono.clone(), cx)
                .into_any_element()
        };

        let status = if let Some(file) = &s.chosen {
            format!(
                "Newest first · {} of {} entries from {} ({} read). Kept in memory only.",
                shown.len(),
                s.entries.len(),
                file.name,
                fmt_bytes(s.tail.bytes.len() as f64)
            )
        } else {
            "Server logs stay in memory only and are never saved or sent to NexQL Bot.".into()
        };

        v_flex()
            .p_3()
            .gap_3()
            .child(toolbar)
            .when(!s.files.is_empty(), |el| el.child(file_bar))
            .child(div().text_xs().text_color(self.c(p.fg_muted)).child(status))
            .child(body)
    }

    fn render_log_problem(
        &self,
        prob: &Problem,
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
                        Icon::new(LucideIcon::TriangleAlert)
                            .size(zpx(15.))
                            .text_color(self.c(p.warn)),
                    )
                    .child(
                        div()
                            .text_ui()
                            .text_color(self.c(p.fg0))
                            .child(prob.title.clone()),
                    ),
            )
            .child(
                div()
                    .text_ui()
                    .text_color(self.c(p.fg_muted))
                    .child(prob.help.clone()),
            );
        if let Some(sql) = &prob.sql {
            let open_sql = sql.clone();
            card = card
                .child(self.code_block("log-problem-sql".into(), sql.clone(), mono))
                .child(
                    h_flex().gap_2().child(
                        self.icon_label_button(
                            "log-problem-open",
                            LucideIcon::FileCode,
                            "Open in editor",
                            Btn::Normal,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open_script_tab(
                                    "server_log_setup.sql".into(),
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

    fn render_log_entries(
        &self,
        shown: &[usize],
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = &self.palette;
        let s = &self.ws.dba.server_log;
        let fg_muted = self.c(p.fg_muted);
        let hover = self.hover_bg();

        let cell = |w: Option<f32>| {
            let el = div().min_w_0().px_1().truncate();
            match w {
                Some(w) => el.w(zpx(w)).flex_shrink_0(),
                None => el.flex_1(),
            }
        };
        let widths = [Some(190.), Some(84.), Some(120.), None];
        let mut header = h_flex().pb_1().border_b_1().border_color(self.c(p.border));
        for (w, title) in widths
            .iter()
            .zip(["Time", "Severity", "Session", "Message"])
        {
            header = header.child(cell(*w).text_xs().text_color(fg_muted).child(title));
        }

        let mut table = v_flex().min_w(zpx(860.)).child(header);
        for (row_idx, &entry_idx) in shown.iter().enumerate() {
            let entry = &s.entries[entry_idx];
            let open = s.expanded == Some(entry_idx);
            let tone = match entry.level() {
                Level::Fatal | Level::Error => p.err,
                Level::Warning => p.warn,
                Level::Info => p.accent,
                Level::Debug => p.fg_muted,
            };
            let session = match (entry.pid.is_empty(), entry.who.is_empty()) {
                (true, true) => String::new(),
                (false, true) => format!("pid {}", entry.pid),
                (true, false) => entry.who.clone(),
                (false, false) => format!("{} [{}]", entry.who, entry.pid),
            };
            let first_line = entry
                .message
                .lines()
                .next()
                .unwrap_or(&entry.message)
                .to_string();

            let mut line = h_flex()
                .id(("log-entry", entry_idx))
                .control(Role::ListItem, format!("{}, {first_line}", entry.severity))
                .py_1()
                .items_center()
                .text_ui()
                .cursor_pointer()
                .border_l_2()
                .hover(move |st| st.bg(hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let st = &mut this.ws.dba.server_log;
                    st.expanded = if st.expanded == Some(entry_idx) {
                        None
                    } else {
                        Some(entry_idx)
                    };
                    cx.notify();
                }));

            line = if entry.level() >= Level::Error {
                line.bg(self.ca(p.err, 0.08)).border_color(self.c(p.err))
            } else if entry.level() == Level::Warning {
                line.bg(self.ca(p.warn, 0.06)).border_color(self.c(p.warn))
            } else if row_idx % 2 == 1 {
                line.bg(self.ca(p.bg2, 0.5))
                    .border_color(gpui_kit::transparent_black())
            } else {
                line.border_color(gpui_kit::transparent_black())
            };

            line = line
                .child(
                    cell(widths[0])
                        .flex()
                        .items_center()
                        .gap_1()
                        .font_family(mono.clone())
                        .text_xs()
                        .text_color(fg_muted)
                        .child(
                            Icon::new(if open {
                                LucideIcon::ChevronDown
                            } else {
                                LucideIcon::ChevronRight
                            })
                            .size(zpx(12.))
                            .text_color(fg_muted),
                        )
                        .child(entry.time.clone()),
                )
                .child(
                    cell(widths[1]).flex().child(
                        div()
                            .px_1p5()
                            .rounded(zpx(4.))
                            .text_xs()
                            .bg(self.ca(tone, 0.16))
                            .text_color(self.c(tone))
                            .child(if entry.severity.is_empty() {
                                "LOG".to_string()
                            } else {
                                entry.severity.clone()
                            }),
                    ),
                )
                .child(
                    cell(widths[2])
                        .text_xs()
                        .text_color(fg_muted)
                        .child(session),
                )
                .child(cell(widths[3]).font_family(mono.clone()).child(first_line));

            table = table.child(line);
            if open {
                let copy_text = entry.as_text();
                let mut detail = v_flex()
                    .ml_5()
                    .my_1()
                    .p_2()
                    .gap_1p5()
                    .rounded(zpx(6.))
                    .bg(self.c(p.bg1))
                    .border_1()
                    .border_color(self.c(p.border))
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_small()
                            .text_color(self.c(p.fg0))
                            .child(entry.message.clone()),
                    );
                for (label, value) in &entry.extra {
                    detail = detail.child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.c(p.accent))
                                    .child(label.clone()),
                            )
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_small()
                                    .text_color(self.c(p.fg_muted))
                                    .child(value.clone()),
                            ),
                    );
                }
                detail = detail.child(
                    h_flex().pt_1().child(
                        self.icon_label_button(
                            ("log-copy", entry_idx),
                            LucideIcon::Copy,
                            "Copy entry",
                            Btn::Ghost,
                        )
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                        })),
                    ),
                );
                table = table.child(detail);
            }
        }

        div()
            .id("server-log-table")
            .overflow_x_scroll()
            .child(table)
    }
}
