//! The Activity and Locks tabs of the DBA panel. Both show sessions in the
//! dashboard's table style, refresh at the dashboard's rate while on screen,
//! and act on a session from its own row or from the keyboard. The SQL and
//! parsing live in `crate::dba`; the query layout in `crate::sql_pretty`.

use crate::access::{Control as _, Role};
use crate::kit::zpx;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::{
    AnyElement, Context, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use nexql_policy::AccessMode;

use super::dba_view::{DbaReply, DbaTab, execute};
use super::object_menu::{self, SessionCommand};
use super::query::audit;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, UiEvent};
use crate::commands::primary_held;
use crate::dashboard::fmt_duration;
use crate::dba::{
    ACTIVITY_QUERY_SQL, LOCKS_SQL, SessionLevel, SessionRow, cancel_backend_sql, count_sessions,
    lock_tree, parse_sessions, terminate_backend_sql,
};
use crate::sql_pretty;

type Rows = Vec<Vec<Option<String>>>;

/// The keys the session table answers to, for its help tooltip.
const SHORTCUTS: &str = "↑ ↓ or J K  select a session\n\
Enter  show or hide its query\n\
Esc  hide the query\n\
Ctrl+C  copy the query\n\
E  open the query in the editor\n\
X  cancel the running query\n\
Shift+X  terminate the session (twice)\n\
R  refresh now\n\
I  hide idle sessions";

#[derive(Default)]
pub(super) struct SessionsState {
    pub activity: Vec<SessionRow>,
    pub locks: Vec<(usize, SessionRow)>,
    /// The row the keyboard acts on.
    pub selected: Option<i32>,
    /// The row whose query is open.
    pub expanded: Option<i32>,
    pub hide_idle: bool,
    /// Terminate needs a second press on the same row.
    pub terminate_armed: Option<i32>,
    pub in_flight: bool,
    pub last_read: Option<Instant>,
    pub updated: Option<String>,
    pub error: Option<String>,
}

impl SessionsState {
    /// Forgets the previous server's sessions, keeping the idle filter.
    pub fn forget_server(&mut self) {
        *self = Self {
            hide_idle: self.hide_idle,
            ..Self::default()
        };
    }
}

/// A column of the session table.
#[derive(Clone, Copy)]
enum Col {
    Pid,
    Role,
    User,
    Application,
    Client,
    State,
    Duration,
    WaitingOn,
    Query,
    Actions,
}

impl Col {
    fn title(self) -> &'static str {
        match self {
            Col::Pid => "PID",
            Col::Role => "Role",
            Col::User => "User",
            Col::Application => "Application",
            Col::Client => "Client",
            Col::State => "State",
            Col::Duration => "Duration",
            Col::WaitingOn => "Waiting on",
            Col::Query => "Query",
            Col::Actions => "",
        }
    }

    /// Fixed width; `None` takes what is left.
    fn width(self, tree: bool) -> Option<f32> {
        Some(match self {
            Col::Pid if tree => 124.,
            Col::Pid => 80.,
            Col::Role => 120.,
            Col::User => 96.,
            Col::Application => 124.,
            Col::Client => 104.,
            Col::State => 136.,
            Col::Duration => 76.,
            Col::WaitingOn => 200.,
            Col::Query => return None,
            Col::Actions => 64.,
        })
    }

    fn right(self) -> bool {
        matches!(self, Col::Duration)
    }
}

const ACTIVITY_COLS: &[Col] = &[
    Col::Pid,
    Col::User,
    Col::Application,
    Col::Client,
    Col::State,
    Col::Duration,
    Col::WaitingOn,
    Col::Query,
    Col::Actions,
];

const LOCK_COLS: &[Col] = &[
    Col::Pid,
    Col::Role,
    Col::User,
    Col::Application,
    Col::State,
    Col::Duration,
    Col::WaitingOn,
    Col::Query,
    Col::Actions,
];

/// The narrowest the table gets before it scrolls sideways.
const TABLE_MIN_W: f32 = 1040.;

/// What a blocked session waits on, else its wait event.
fn waiting_on(s: &SessionRow) -> String {
    if s.blocked_by.is_empty() {
        return s.wait();
    }
    // The blocker first: it is what a person acts on.
    match &s.waiting_for {
        Some(lock) => format!("pid {} · {lock}", pids(&s.blocked_by)),
        None => format!("blocked by pid {}", pids(&s.blocked_by)),
    }
}

fn pids(pids: &[i32]) -> String {
    pids.iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// How many sessions in `sessions` wait directly on `pid`.
fn blocks(sessions: &[(usize, SessionRow)], pid: i32) -> usize {
    sessions
        .iter()
        .filter(|(_, s)| s.blocked_by.contains(&pid))
        .count()
}

/// What a key press in the session table does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionKey {
    Up,
    Down,
    Toggle,
    Close,
    Copy,
    OpenInEditor,
    Cancel,
    Terminate,
    Refresh,
    HideIdle,
}

impl SessionKey {
    pub(super) fn from_keystroke(key: &str, ctrl: bool, shift: bool) -> Option<Self> {
        Some(match (key, ctrl, shift) {
            ("up" | "k", false, false) => Self::Up,
            ("down" | "j", false, false) => Self::Down,
            ("enter" | "space", false, false) => Self::Toggle,
            ("escape", false, false) => Self::Close,
            ("c", true, false) | ("y", false, false) => Self::Copy,
            ("e", false, false) => Self::OpenInEditor,
            ("x", false, false) => Self::Cancel,
            ("x", false, true) => Self::Terminate,
            ("r", false, false) => Self::Refresh,
            ("i", false, false) => Self::HideIdle,
            _ => return None,
        })
    }
}

impl NexqlDesktopApp {
    fn sessions_visible(&self) -> bool {
        self.active_rail == RailSection::Dashboard
            && matches!(self.ws.dba.tab, DbaTab::Activity | DbaTab::Locks)
            && self.live().is_some()
    }

    /// Called by the dashboard's once-a-second ticker.
    pub(super) fn sessions_tick(&mut self, every: u64) {
        if every == 0 || !self.sessions_visible() {
            return;
        }
        let due =
            self.ws.dba.sessions.last_read.is_none_or(|t| {
                t.elapsed() + Duration::from_millis(300) >= Duration::from_secs(every)
            });
        if due {
            self.refresh_sessions();
        }
    }

    /// Reads the open tab's sessions, unless a read is already running.
    pub(super) fn refresh_sessions(&mut self) {
        let sql = match self.ws.dba.tab {
            DbaTab::Activity => ACTIVITY_QUERY_SQL,
            DbaTab::Locks => LOCKS_SQL,
            _ => return,
        };
        let tab = self.ws.dba.tab;
        if self.ws.dba.sessions.in_flight {
            return;
        }
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        self.ws.dba.sessions.in_flight = true;
        self.ws.dba.sessions.last_read = Some(Instant::now());
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let result = meta.query_rows(sql).await.map_err(|e| e.to_string());
            let reply = if tab == DbaTab::Locks {
                DbaReply::Locks(result)
            } else {
                DbaReply::Activity(result)
            };
            let _ = events.send(UiEvent::Dba { workspace, reply });
        });
    }

    pub(super) fn on_sessions_reply(&mut self, locks: bool, result: Result<Rows, String>) {
        let s = &mut self.ws.dba.sessions;
        s.in_flight = false;
        match result {
            Ok(rows) => {
                let sessions = parse_sessions(&rows);
                if locks {
                    s.locks = lock_tree(&sessions);
                } else {
                    s.activity = sessions;
                }
                s.error = None;
                s.updated = Some(chrono::Local::now().format("%H:%M:%S").to_string());
            }
            Err(e) => s.error = Some(e),
        }
    }

    /// The rows the open tab shows, in order.
    pub(super) fn shown_sessions(&self) -> Vec<(usize, &SessionRow)> {
        let s = &self.ws.dba.sessions;
        match self.ws.dba.tab {
            DbaTab::Activity => s
                .activity
                .iter()
                .filter(|r| !(s.hide_idle && r.is_idle()))
                .map(|r| (0, r))
                .collect(),
            DbaTab::Locks => s.locks.iter().map(|(d, r)| (*d, r)).collect(),
            _ => Vec::new(),
        }
    }

    fn selected_session(&self) -> Option<&SessionRow> {
        let pid = self.ws.dba.sessions.selected?;
        self.shown_sessions()
            .into_iter()
            .map(|(_, r)| r)
            .find(|r| r.pid == pid)
    }

    /// Does what `key` asks; false if the table has nothing to do with it.
    pub(super) fn session_key(
        &mut self,
        key: SessionKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let pids: Vec<i32> = self.shown_sessions().iter().map(|(_, r)| r.pid).collect();
        let at = self
            .ws
            .dba
            .sessions
            .selected
            .and_then(|p| pids.iter().position(|q| *q == p));
        let selected = at.map(|i| pids[i]);
        let s = &mut self.ws.dba.sessions;
        match key {
            SessionKey::Up | SessionKey::Down => {
                if pids.is_empty() {
                    return false;
                }
                let next = match (key, at) {
                    (SessionKey::Up, Some(i)) => i.saturating_sub(1),
                    (SessionKey::Down, Some(i)) => (i + 1).min(pids.len() - 1),
                    (SessionKey::Up, None) => pids.len() - 1,
                    _ => 0,
                };
                s.selected = Some(pids[next]);
                // An open query follows the selection.
                if s.expanded.is_some() {
                    s.expanded = s.selected;
                }
                s.terminate_armed = None;
            }
            SessionKey::Toggle => {
                let Some(pid) = selected else { return false };
                s.expanded = if s.expanded == Some(pid) {
                    None
                } else {
                    Some(pid)
                };
            }
            SessionKey::Close => {
                if s.expanded.is_some() || s.terminate_armed.is_some() {
                    s.expanded = None;
                    s.terminate_armed = None;
                } else if s.selected.take().is_none() {
                    return false;
                }
            }
            SessionKey::Copy => {
                let Some(query) = self.selected_session().map(|r| r.query.clone()) else {
                    return false;
                };
                self.copy_query(query, cx);
            }
            SessionKey::OpenInEditor => {
                let Some(row) = self.selected_session() else {
                    return false;
                };
                let (pid, query) = (row.pid, row.query.clone());
                self.open_query_in_editor(pid, &query, window, cx);
            }
            SessionKey::Cancel | SessionKey::Terminate => {
                let Some(pid) = selected else { return false };
                self.signal_pid(pid, key == SessionKey::Terminate, cx);
            }
            SessionKey::Refresh => {
                s.last_read = None;
                self.refresh_sessions();
            }
            SessionKey::HideIdle => {
                if self.ws.dba.tab != DbaTab::Activity {
                    return false;
                }
                s.hide_idle = !s.hide_idle;
            }
        }
        cx.notify();
        true
    }

    pub(super) fn copy_query(&mut self, query: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(query));
        self.ws.dba.log("Query copied.".into());
        cx.notify();
    }

    /// Opens `query`, laid out for reading, in a new editor tab.
    pub(super) fn open_query_in_editor(
        &mut self,
        pid: i32,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if query.trim().is_empty() {
            self.ws.dba.log(format!("Process {pid} has no query."));
            cx.notify();
            return;
        }
        let mut sql = sql_pretty::format(query);
        if query.len() >= 4000 {
            sql.insert_str(0, "-- Cut at 4000 characters by pg_stat_activity.\n");
        }
        self.active_rail = RailSection::Sql;
        self.open_tab(Some(format!("pid_{pid}.sql")), sql, window, cx);
    }

    /// Cancels the statement of, or terminates, session `pid`.
    pub(super) fn signal_pid(&mut self, pid: i32, terminate: bool, cx: &mut Context<Self>) {
        let allowed = match self.ws.access_mode {
            AccessMode::Admin => true,
            AccessMode::Write => !terminate,
            AccessMode::Read => false,
        };
        if !allowed {
            let needs = if terminate { "ADMIN" } else { "WRITE or ADMIN" };
            self.ws.dba.log(format!("This needs {needs} mode."));
            let (mode, why) = if terminate {
                (AccessMode::Admin, "Terminating a session needs ADMIN mode.")
            } else {
                (AccessMode::Write, "Cancelling a query needs WRITE mode.")
            };
            self.offer_mode(mode, why, None, cx);
            return;
        }
        if terminate && self.ws.dba.sessions.terminate_armed != Some(pid) {
            self.ws.dba.sessions.terminate_armed = Some(pid);
            self.ws
                .dba
                .log(format!("Press again to disconnect process {pid}."));
            cx.notify();
            return;
        }
        self.ws.dba.sessions.terminate_armed = None;
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        let sql = if terminate {
            terminate_backend_sql(pid)
        } else {
            cancel_backend_sql(pid)
        };
        let mode = self.ws.access_mode;
        let profile = self.ws.profile.clone().unwrap_or_default();
        let database = self.database_name();
        if let Err(why) = audit(
            &self.env.state_store,
            &profile,
            &database,
            mode,
            "backend_signal",
            &sql,
        ) {
            self.ws.dba.log(format!("Audit log failed: {why}"));
        }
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

    /// Runs an entry of a session's right-click menu.
    pub(super) fn run_session_command(
        &mut self,
        pid: i32,
        command: SessionCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sessions = &self.ws.dba.sessions;
        let row = sessions
            .activity
            .iter()
            .chain(sessions.locks.iter().map(|(_, s)| s))
            .find(|s| s.pid == pid)
            .cloned();
        match command {
            SessionCommand::OpenQuery => {
                let query = row.map(|s| s.query).unwrap_or_default();
                self.open_query_in_editor(pid, &query, window, cx);
            }
            SessionCommand::CopyQuery => {
                self.copy_query(row.map(|s| s.query).unwrap_or_default(), cx)
            }
            SessionCommand::CopyPid => {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(pid.to_string()));
                self.ws.dba.log(format!("Copied process id {pid}."));
            }
            SessionCommand::GoToBlocker => {
                if let Some(blocker) = row.and_then(|s| s.blocked_by.first().copied()) {
                    let s = &mut self.ws.dba.sessions;
                    s.selected = Some(blocker);
                    s.expanded = Some(blocker);
                }
            }
            SessionCommand::Cancel => self.signal_pid(pid, false, cx),
            SessionCommand::Terminate => self.signal_pid(pid, true, cx),
        }
        cx.notify();
    }

    // ------------------------------------------------------------ drawing

    fn state_color(&self, s: &SessionRow) -> Hsla {
        let p = &self.palette;
        self.c(
            if !s.blocked_by.is_empty() || s.state == "idle in transaction (aborted)" {
                p.err
            } else if s.is_idle_in_transaction() {
                p.warn
            } else if s.state == "active" {
                p.ok
            } else {
                p.fg_muted
            },
        )
    }

    fn sessions_toolbar(&self, summary: AnyElement, cx: &mut Context<Self>) -> impl IntoElement {
        let s = &self.ws.dba.sessions;
        let muted = self.c(self.palette.fg_muted);
        let mut bar = h_flex()
            .gap_3()
            .flex_wrap()
            .items_center()
            .child(
                self.icon_button(
                    "sessions-refresh",
                    LucideIcon::RefreshCw,
                    "Refresh now (R)",
                    false,
                )
                .debug_selector(|| "sessions-refresh".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ws.dba.sessions.last_read = None;
                    this.refresh_sessions();
                    cx.notify();
                })),
            )
            .child(self.render_refresh_rate(cx));
        if self.ws.dba.tab == DbaTab::Activity {
            bar = bar.child(
                self.icon_button(
                    "activity-hide-idle",
                    if s.hide_idle {
                        LucideIcon::EyeOff
                    } else {
                        LucideIcon::Eye
                    },
                    if s.hide_idle {
                        "Show idle sessions (I)"
                    } else {
                        "Hide idle sessions (I)"
                    },
                    s.hide_idle,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ws.dba.sessions.hide_idle = !this.ws.dba.sessions.hide_idle;
                    cx.notify();
                })),
            );
        }
        if let Some(t) = &s.updated {
            let tip = if self.ws.dba.dash.refresh_secs == 0 {
                "Last updated; auto-refresh is off"
            } else {
                "Last updated"
            };
            bar = bar.child(
                h_flex()
                    .id("sessions-updated")
                    .gap_1()
                    .items_center()
                    .text_color(muted)
                    .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                    .child(Icon::new(LucideIcon::Clock).size(zpx(13.)))
                    .child(div().text_small().child(t.clone())),
            );
        }
        let mut right = h_flex().gap_2().items_center();
        match self.ws.access_mode {
            AccessMode::Read => {
                right = right.child(self.hint_icon(
                    "sessions-read-only",
                    LucideIcon::ShieldAlert,
                    "READ mode: switch to WRITE to cancel queries, or ADMIN to terminate sessions",
                    self.c(self.palette.warn),
                ))
            }
            AccessMode::Write => {
                right = right.child(self.hint_icon(
                    "sessions-write",
                    LucideIcon::ShieldAlert,
                    "WRITE mode: queries can be cancelled; switch to ADMIN to terminate sessions",
                    muted,
                ))
            }
            AccessMode::Admin => {}
        }
        right = right.child(self.hint_icon(
            "sessions-shortcuts",
            LucideIcon::Keyboard,
            SHORTCUTS.replace("Ctrl", self.mod_name()),
            muted,
        ));
        h_flex()
            .gap_3()
            .flex_wrap()
            .items_center()
            .child(bar)
            .child(summary)
            .child(div().flex_1())
            .child(right)
    }

    fn error_banner(&self) -> Option<impl IntoElement> {
        let err = self.ws.dba.sessions.error.as_ref()?;
        Some(
            h_flex()
                .gap_2()
                .p_2()
                .rounded(zpx(6.))
                .text_ui()
                .bg(self.ca(self.palette.err, 0.10))
                .border_1()
                .border_color(self.ca(self.palette.err, 0.4))
                .child(
                    Icon::new(LucideIcon::CircleAlert)
                        .size(zpx(14.))
                        .text_color(self.c(self.palette.err)),
                )
                .child(format!("Could not refresh: {err}")),
        )
    }

    pub(super) fn render_activity(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = &self.ws.dba.sessions;
        let n = count_sessions(&s.activity);
        let p = &self.palette;
        let summary = h_flex()
            .gap_1p5()
            .flex_wrap()
            .child(self.icon_chip(
                "sum-total",
                LucideIcon::Users,
                n.total.to_string(),
                "Sessions on this database",
                self.c(p.accent),
            ))
            .child(self.icon_chip(
                "sum-active",
                LucideIcon::Zap,
                n.active.to_string(),
                "Running a query",
                self.c(p.ok),
            ))
            .child(self.icon_chip(
                "sum-idle",
                LucideIcon::Pause,
                n.idle.to_string(),
                "Idle",
                self.c(p.fg_muted),
            ))
            .child(self.icon_chip(
                "sum-idle-tx",
                LucideIcon::Hourglass,
                n.idle_in_transaction.to_string(),
                "Idle in an open transaction",
                if n.idle_in_transaction > 0 {
                    self.c(p.warn)
                } else {
                    self.c(p.fg_muted)
                },
            ))
            .child(self.icon_chip(
                "sum-blocked",
                LucideIcon::Lock,
                n.blocked.to_string(),
                "Blocked by another session",
                if n.blocked > 0 {
                    self.c(p.err)
                } else {
                    self.c(p.fg_muted)
                },
            ))
            .into_any_element();
        let rows = self.shown_sessions();
        let body = if self.live().is_none() {
            self.muted("Connect to a database to see its sessions.")
                .into_any_element()
        } else if s.updated.is_none() && s.error.is_none() {
            self.muted("Loading…").into_any_element()
        } else if rows.is_empty() {
            self.muted(if s.hide_idle {
                "No other sessions are doing anything. Press I to show idle ones."
            } else {
                "No other sessions are connected to this database."
            })
            .into_any_element()
        } else {
            self.session_table("activity", ACTIVITY_COLS, &rows, &[], cx)
                .into_any_element()
        };
        v_flex()
            .p_3()
            .gap_3()
            .child(self.sessions_toolbar(summary, cx))
            .children(self.error_banner())
            .child(body)
    }

    pub(super) fn render_locks(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = &self.ws.dba.sessions;
        let waiting = s
            .locks
            .iter()
            .filter(|(_, r)| !r.blocked_by.is_empty())
            .count();
        let blockers = s.locks.iter().filter(|(d, _)| *d == 0).count();
        let longest = s
            .locks
            .iter()
            .filter(|(_, r)| !r.blocked_by.is_empty())
            .filter_map(|(_, r)| r.query_secs)
            .fold(None::<f64>, |m, v| Some(m.map_or(v, |m| m.max(v))));
        let p = &self.palette;
        let summary = h_flex()
            .gap_1p5()
            .flex_wrap()
            .child(self.icon_chip(
                "sum-blocking",
                LucideIcon::Lock,
                blockers.to_string(),
                "Sessions at the head of a chain, holding what others wait for",
                if blockers > 0 {
                    self.c(p.warn)
                } else {
                    self.c(p.fg_muted)
                },
            ))
            .child(self.icon_chip(
                "sum-waiting",
                LucideIcon::Hourglass,
                waiting.to_string(),
                "Sessions waiting for a lock",
                if waiting > 0 {
                    self.c(p.err)
                } else {
                    self.c(p.fg_muted)
                },
            ))
            .when_some(longest, |el, secs| {
                el.child(self.icon_chip(
                    "sum-longest",
                    LucideIcon::Timer,
                    fmt_duration(secs),
                    "Longest wait",
                    self.c(p.err),
                ))
            })
            .into_any_element();
        let rows = self.shown_sessions();
        let body = if self.live().is_none() {
            self.muted("Connect to a database to see its locks.")
                .into_any_element()
        } else if s.updated.is_none() && s.error.is_none() {
            self.muted("Loading…").into_any_element()
        } else if rows.is_empty() {
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    Icon::new(LucideIcon::Check)
                        .size(zpx(14.))
                        .text_color(self.c(p.ok)),
                )
                .child(self.muted("No sessions are blocking each other."))
                .into_any_element()
        } else {
            self.session_table("locks", LOCK_COLS, &rows, &s.locks, cx)
                .into_any_element()
        };
        v_flex()
            .p_3()
            .gap_3()
            .child(self.sessions_toolbar(summary, cx))
            .children(self.error_banner())
            .child(body)
    }

    /// The table both tabs share. `tree` is the whole lock tree, for the
    /// Role column; it is empty on the Activity tab.
    fn session_table(
        &self,
        id: &'static str,
        cols: &'static [Col],
        rows: &[(usize, &SessionRow)],
        tree: &[(usize, SessionRow)],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_tree = !tree.is_empty();
        let cell = |col: Col| {
            let el = div().min_w_0().px_1().truncate();
            let el = match col.width(is_tree) {
                Some(w) => el.w(zpx(w)).flex_shrink_0(),
                None => el.flex_1(),
            };
            if col.right() { el.text_right() } else { el }
        };
        let p = &self.palette;
        let fg_muted = self.c(p.fg_muted);
        let mut header = h_flex().pb_1().border_b_1().border_color(self.c(p.border));
        for col in cols {
            header = header.child(cell(*col).text_xs().text_color(fg_muted).child(col.title()));
        }
        let mut table = v_flex().min_w(zpx(TABLE_MIN_W)).child(header);
        let hover = self.hover_bg();
        let mono = cx.theme().mono_font_family.clone();
        let focus = self.ws.dba.sessions_focus.clone();
        let weak = cx.entity().downgrade();
        for (r, (depth, s)) in rows.iter().enumerate() {
            let pid = s.pid;
            let open = self.ws.dba.sessions.expanded == Some(pid);
            let selected = self.ws.dba.sessions.selected == Some(pid);
            let focus = focus.clone();
            let mut line = h_flex()
                .id(SharedString::from(format!("{id}-row-{pid}")))
                .row(
                    Role::ListItem,
                    format!("Process {pid}, {}, {}", s.user, s.state),
                )
                // The arrow keys go from row to row in this list.
                .tab_stop(false)
                .aria_selected(selected)
                .aria_expanded(open)
                .debug_selector(|| format!("{id}-row-{pid}"))
                .py_1()
                .items_center()
                .text_ui()
                .cursor_pointer()
                .border_l_2()
                .hover(move |st| st.bg(hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    focus.focus(window, cx);
                    let s = &mut this.ws.dba.sessions;
                    s.selected = Some(pid);
                    s.expanded = if s.expanded == Some(pid) {
                        None
                    } else {
                        Some(pid)
                    };
                    cx.notify();
                }));
            let edge = match s.level() {
                SessionLevel::Problem => Some(p.err),
                SessionLevel::Attention => Some(p.warn),
                SessionLevel::Normal => None,
            };
            line = if selected {
                line.bg(self.selected_bg())
                    .border_color(self.c(edge.unwrap_or(p.accent)))
            } else if let Some(edge) = edge {
                line.bg(self.ca(edge, 0.08)).border_color(self.c(edge))
            } else if r % 2 == 1 {
                line.bg(self.ca(p.bg2, 0.5))
                    .border_color(gpui_kit::transparent_black())
            } else {
                line.border_color(gpui_kit::transparent_black())
            };
            for col in cols {
                let el = cell(*col);
                let el: AnyElement = match col {
                    Col::Pid => el
                        .flex()
                        .items_center()
                        .gap_1()
                        .when(*depth > 0, |el| {
                            el.child(
                                div()
                                    .pl(zpx((*depth - 1) as f32 * 14.))
                                    .text_color(fg_muted)
                                    .child("└"),
                            )
                        })
                        .child(
                            Icon::new(if open {
                                LucideIcon::ChevronDown
                            } else {
                                LucideIcon::ChevronRight
                            })
                            .size(zpx(12.))
                            .text_color(fg_muted),
                        )
                        .child(pid.to_string())
                        .into_any_element(),
                    Col::Role => {
                        let n = blocks(tree, pid);
                        let (label, color) = if n > 0 && s.blocked_by.is_empty() {
                            (format!("blocks {n}"), p.warn)
                        } else if n > 0 {
                            (format!("waits · blocks {n}"), p.err)
                        } else {
                            ("waiting".to_string(), p.err)
                        };
                        el.child(
                            div()
                                .px_1p5()
                                .rounded(zpx(4.))
                                .text_xs()
                                .bg(self.ca(color, 0.15))
                                .text_color(self.c(color))
                                .child(label),
                        )
                        .into_any_element()
                    }
                    Col::User => el.child(s.user.clone()).into_any_element(),
                    Col::Application => el
                        .text_color(fg_muted)
                        .child(s.application.clone())
                        .into_any_element(),
                    Col::Client => el
                        .text_color(fg_muted)
                        .child(s.client.clone())
                        .into_any_element(),
                    Col::State => el
                        .text_color(self.state_color(s))
                        .child(s.state.clone())
                        .into_any_element(),
                    Col::Duration => el
                        .child(s.shown_secs().map(fmt_duration).unwrap_or_default())
                        .into_any_element(),
                    Col::WaitingOn => el
                        .when(!s.blocked_by.is_empty(), |el| el.text_color(self.c(p.err)))
                        .child(waiting_on(s))
                        .into_any_element(),
                    Col::Query => el
                        .font_family(mono.clone())
                        .text_small()
                        .child(sql_pretty::one_line(&s.query))
                        .into_any_element(),
                    Col::Actions => el.child(self.session_actions(id, s, cx)).into_any_element(),
                };
                line = line.child(el);
            }
            let line = line.context_menu(object_menu::session_menu(
                weak.clone(),
                pid,
                !s.blocked_by.is_empty(),
            ));
            table = table.child(line);
            if open {
                table = table.child(self.session_details(id, s, mono.clone(), cx));
            }
        }
        div()
            .id(SharedString::from(format!("{id}-table")))
            .track_focus(&self.ws.dba.sessions_focus)
            .key_context("SessionTable")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let k = &event.keystroke;
                if (k.modifiers.platform && !this.mac) || k.modifiers.alt {
                    return;
                }
                let ctrl = primary_held(&k.modifiers, this.mac);
                if let Some(key) = SessionKey::from_keystroke(&k.key, ctrl, k.modifiers.shift)
                    && this.session_key(key, window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .overflow_x_scroll()
            .child(table)
    }

    fn session_actions(
        &self,
        id: &'static str,
        s: &SessionRow,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pid = s.pid;
        let mut actions = h_flex().gap_0p5().justify_end();
        if self.ws.access_mode == AccessMode::Read {
            return actions;
        }
        if s.state == "active" {
            actions = actions.child(
                self.icon_button_sized(
                    SharedString::from(format!("{id}-cancel-{pid}")),
                    LucideIcon::CircleStop,
                    "Cancel query (X)",
                    false,
                    24.,
                    14.,
                )
                .debug_selector(|| format!("{id}-cancel-{pid}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.ws.dba.sessions.selected = Some(pid);
                    this.signal_pid(pid, false, cx);
                })),
            );
        }
        if self.ws.access_mode == AccessMode::Admin {
            let armed = self.ws.dba.sessions.terminate_armed == Some(pid);
            let mut button = self
                .icon_button_sized(
                    SharedString::from(format!("{id}-terminate-{pid}")),
                    LucideIcon::Power,
                    if armed {
                        "Press again to terminate"
                    } else {
                        "Terminate session (Shift+X)"
                    },
                    false,
                    24.,
                    14.,
                )
                .debug_selector(|| format!("{id}-terminate-{pid}"));
            if armed {
                button = button
                    .bg(self.ca(self.palette.err, 0.25))
                    .text_color(self.c(self.palette.err));
            }
            actions = actions.child(button.on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.ws.dba.sessions.selected = Some(pid);
                this.signal_pid(pid, true, cx);
            })));
        }
        actions
    }

    fn session_details(
        &self,
        id: &'static str,
        s: &SessionRow,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pid = s.pid;
        let p = &self.palette;
        let fid = |name: &str| format!("{id}-{pid}-{name}");
        let mut facts = h_flex().gap_4().flex_wrap().items_center();
        if !s.user.is_empty() {
            facts = facts.child(self.fact(
                fid("user"),
                LucideIcon::User,
                s.user.clone(),
                "Database user".into(),
                None,
            ));
        }
        if !s.application.is_empty() {
            facts = facts.child(self.fact(
                fid("app"),
                LucideIcon::AppWindow,
                s.application.clone(),
                "Application name".into(),
                None,
            ));
        }
        if !s.client.is_empty() {
            facts = facts.child(self.fact(
                fid("client"),
                LucideIcon::Monitor,
                s.client.clone(),
                "Client address".into(),
                None,
            ));
        }
        if let Some(q) = s.query_secs {
            let tip = if s.state == "active" {
                "Statement running for"
            } else {
                "Since the last statement started"
            };
            facts = facts.child(self.fact(
                fid("query-age"),
                LucideIcon::Clock,
                fmt_duration(q),
                tip.into(),
                None,
            ));
        }
        if let Some(x) = s.xact_secs {
            facts = facts.child(self.fact(
                fid("xact-age"),
                LucideIcon::Timer,
                fmt_duration(x),
                "Transaction open for".into(),
                (s.is_idle_in_transaction() && x >= crate::dba::SLOW_SECS).then(|| self.c(p.warn)),
            ));
        }
        let wait = s.wait();
        if !wait.is_empty() {
            facts = facts.child(self.fact(
                fid("wait"),
                LucideIcon::Hourglass,
                wait,
                "Wait event".into(),
                None,
            ));
        }
        if !s.blocked_by.is_empty() {
            let value = match &s.waiting_for {
                Some(lock) => format!("{} · {lock}", pids(&s.blocked_by)),
                None => pids(&s.blocked_by),
            };
            facts = facts.child(self.fact(
                fid("blocked"),
                LucideIcon::Lock,
                value,
                "Blocked by these processes, waiting for this lock".into(),
                Some(self.c(p.err)),
            ));
        }

        let raw = s.query.clone();
        let truncated = raw.len() >= 4000;
        let tools = h_flex()
            .gap_0p5()
            .child(
                self.icon_button_sized(
                    SharedString::from(fid("copy")),
                    LucideIcon::Copy,
                    format!("Copy query ({}+C)", self.mod_name()),
                    false,
                    24.,
                    14.,
                )
                .on_click(cx.listener({
                    let raw = raw.clone();
                    move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.copy_query(raw.clone(), cx);
                    }
                })),
            )
            .child(
                self.icon_button_sized(
                    SharedString::from(fid("open")),
                    LucideIcon::SquarePen,
                    "Open in the editor (E)",
                    false,
                    24.,
                    14.,
                )
                .debug_selector(move || format!("{id}-open-{pid}"))
                .on_click(cx.listener({
                    let raw = raw.clone();
                    move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.open_query_in_editor(pid, &raw, window, cx);
                    }
                })),
            );

        v_flex()
            .ml(zpx(22.))
            .mr_1()
            .my_1()
            .p_2()
            .gap_2()
            .rounded(zpx(6.))
            .bg(self.c(p.bg1))
            .border_1()
            .border_color(self.c(p.border))
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(facts.flex_1())
                    .child(tools),
            )
            .child(self.sql_block(fid("sql"), &raw, mono))
            .when(truncated, |el| {
                el.child(self.muted(
                    "PostgreSQL keeps the first 4000 characters of a query here (track_activity_query_size).",
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::SessionKey;

    #[test]
    fn keystrokes_map_to_actions() {
        let k = SessionKey::from_keystroke;
        assert_eq!(k("down", false, false), Some(SessionKey::Down));
        assert_eq!(k("j", false, false), Some(SessionKey::Down));
        assert_eq!(k("enter", false, false), Some(SessionKey::Toggle));
        assert_eq!(k("c", true, false), Some(SessionKey::Copy));
        assert_eq!(k("c", false, false), None);
        assert_eq!(k("x", false, false), Some(SessionKey::Cancel));
        assert_eq!(k("x", false, true), Some(SessionKey::Terminate));
        assert_eq!(k("x", true, false), None);
    }
}
