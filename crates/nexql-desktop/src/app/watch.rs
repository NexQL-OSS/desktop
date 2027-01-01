//! Re-running the active read-only query every few seconds.

use std::time::{Duration, Instant};

use gpui_kit::Anchor;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use nexql_desktop_engine::ensure_read_only;
use nexql_policy::AccessMode;
use uuid::Uuid;

use super::conn_workspace::WorkspaceKey;
use super::params_prompt::ParamRunKind;
use super::query::{Origin, WatchRun};
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, ResultTab};
use crate::grid::GridView;
use crate::kit::zpx;
use crate::sent_sql::SentSql;

pub(super) const WATCH_SECONDS: &[u64] = &[2, 5, 10, 30, 60];

/// What a tick of an active watch should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WatchTick {
    Run,
    Skip,
    Stop,
}

/// Everything a tick looks at, so the decision can be tested without a window.
pub(super) struct WatchCheck {
    pub same_tab: bool,
    pub same_text: bool,
    pub same_connection: bool,
    pub connected: bool,
    /// A dialog is open, a transaction is open or edits are staged.
    pub blocked: bool,
    pub running: bool,
    pub due: bool,
}

pub(super) fn decide_watch(check: &WatchCheck) -> WatchTick {
    if !check.same_tab || !check.same_text || !check.same_connection || !check.connected {
        return WatchTick::Stop;
    }
    if check.blocked || check.running || !check.due {
        return WatchTick::Skip;
    }
    WatchTick::Run
}

/// How the grid looked before a repeated run replaced its rows.
pub(super) struct WatchKeep {
    view: GridView,
    /// The selected cell: row and result column.
    selected: Option<(usize, usize)>,
    vertical: gpui_kit::Point<gpui_kit::Pixels>,
    horizontal: gpui_kit::Point<gpui_kit::Pixels>,
}

pub(super) struct Watch {
    /// Identifies the ticker that belongs to this watch.
    pub ticker: u64,
    /// The run this watch started or is waiting for.
    pub run_id: Option<Uuid>,
    pub tab: Uuid,
    pub sql: String,
    pub connection: WorkspaceKey,
    pub every_secs: u64,
    /// When the next run is due; `None` until the first run ends.
    pub next_at: Option<Instant>,
}

impl NexqlDesktopApp {
    /// The button next to Run: the current chip and the interval menu.
    pub(super) fn render_watch_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let selected = self.watch.as_ref().map(|w| w.every_secs);
        let weak = cx.weak_entity();
        let button = Button::new("watch-menu-btn")
            .ghost()
            .small()
            .icon(Icon::new(LucideIcon::Timer).size(zpx(14.)))
            .label("Every…")
            .tooltip("Run again every…")
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                let off = weak.clone();
                menu = menu.item(
                    PopupMenuItem::new("Off")
                        .checked(selected.is_none())
                        .on_click(move |_, _, cx| {
                            let _ = off.update(cx, |app, cx| app.set_watch_interval(None, cx));
                        }),
                );
                for secs in WATCH_SECONDS.iter().copied() {
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("Every {secs} s"))
                            .checked(selected == Some(secs))
                            .on_click(move |_, _, cx| {
                                let _ = weak
                                    .update(cx, |app, cx| app.set_watch_interval(Some(secs), cx));
                            }),
                    );
                }
                menu
            });
        let chip = self.watch.as_ref().map(|w| {
            let stop = self.icon_button_sized(
                "watch-stop-btn",
                LucideIcon::Square,
                "Stop watching",
                false,
                22.,
                12.,
            );
            h_flex()
                .id("watch-chip")
                .gap_1()
                .items_center()
                .px_1p5()
                .h(zpx(24.))
                .rounded(zpx(8.))
                .bg(self.ca(p.accent, 0.14))
                .text_color(self.c(p.accent))
                .text_small()
                .child(Icon::new(LucideIcon::Timer).size(zpx(12.)))
                .child(format!("Every {} s", w.every_secs))
                .child(stop.on_click(cx.listener(|this, _, _, cx| {
                    this.stop_watch("stopped", cx);
                })))
        });
        h_flex()
            .gap_0p5()
            .items_center()
            .child(
                div()
                    .debug_selector(|| "watch-menu-btn".into())
                    .child(button),
            )
            .when_some(chip, |el, chip| el.child(chip))
    }

    /// The palette command: stop a running watch, or start one at the last
    /// interval (5 s first).
    pub(super) fn watch_command(&mut self, cx: &mut Context<Self>) {
        if self.active_rail != RailSection::Sql {
            self.warn("Watching works on the active SQL tab.", cx);
            return;
        }
        if self.watch.is_some() {
            self.stop_watch("stopped", cx);
            return;
        }
        let secs = self.watch_last_secs;
        self.set_watch_interval(Some(secs), cx);
    }

    /// Turns the watch on for the active SQL tab, or turns it off.
    pub(super) fn set_watch_interval(&mut self, secs: Option<u64>, cx: &mut Context<Self>) {
        let Some(secs) = secs else {
            self.stop_watch("stopped", cx);
            return;
        };
        if self.active_rail != RailSection::Sql {
            self.warn("Watching works on the active SQL tab.", cx);
            return;
        }
        let Some(tab) = self.tabs.get(self.active_tab).map(|t| t.id) else {
            self.warn("There is no SQL tab to watch.", cx);
            return;
        };
        // As for Run: never on another connection than the tab's.
        if !self.tab_matches(cx) {
            return;
        }
        let sql = self.tabs[self.active_tab].sql.clone();
        if sql.trim().is_empty() {
            self.warn("There is nothing to run.", cx);
            return;
        }
        if let Err(why) = ensure_read_only(&sql) {
            self.warn(format!("Watching only runs read-only queries: {why}"), cx);
            return;
        }
        if self.live().is_none() {
            self.warn("Not connected. Connect before watching a query.", cx);
            return;
        }
        self.watch_last_secs = secs;
        let connection = self.ws.key();
        // Another interval for the query already watched only moves its next run.
        if let Some(watch) = self
            .watch
            .as_mut()
            .filter(|w| w.tab == tab && w.sql == sql && w.connection == connection)
        {
            watch.every_secs = secs;
            if watch.next_at.is_some() {
                watch.next_at = Some(Instant::now() + Duration::from_secs(secs));
            }
            cx.notify();
            return;
        }
        self.watch_gen += 1;
        let ticker = self.watch_gen;
        self.watch = Some(Watch {
            ticker,
            run_id: None,
            tab,
            sql,
            connection,
            every_secs: secs,
            next_at: None,
        });
        self.start_watch_ticker(ticker, cx);
        self.run_watch(cx);
        cx.notify();
    }

    fn start_watch_ticker(&mut self, ticker: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep_going = this.update(cx, |app, cx| {
                    if app.watch.as_ref().is_some_and(|w| w.ticker == ticker) {
                        app.watch_tick(cx)
                    } else {
                        false
                    }
                });
                if !matches!(keep_going, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn watch_blocked(&self) -> bool {
        self.ddl_dialog.is_some()
            || self.conn_form.open
            || self.params_prompt.is_some()
            || self.ws.whole_table.is_some()
            || self.ws.dry_run.is_some()
            || self.ws.lock_forecast.is_some()
            || self.quit_prompt.is_some()
            || self.live().is_some_and(|l| l.session.in_transaction())
            || !self.ws.pane.staging.is_empty()
            || self.ws.pane.edit_mode
            || self.ws.committing()
    }

    fn watch_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(watch) = self.watch.as_ref() else {
            return false;
        };
        let tab = self.tabs.get(self.active_tab);
        let same_tab =
            self.active_rail == RailSection::Sql && tab.is_some_and(|t| t.id == watch.tab);
        let same_text = same_tab && tab.is_some_and(|t| t.sql == watch.sql);
        let same_connection = self.ws.key() == watch.connection;
        let connected = self.live().is_some();
        let check = WatchCheck {
            same_tab,
            same_text,
            same_connection,
            connected,
            blocked: self.watch_blocked(),
            running: self.ws.running.is_some(),
            due: watch.next_at.is_none_or(|at| Instant::now() >= at),
        };
        match decide_watch(&check) {
            WatchTick::Stop => {
                let reason = if !same_tab || !same_text {
                    "the tab changed"
                } else if !same_connection {
                    "another connection became active"
                } else {
                    "the connection dropped"
                };
                self.stop_watch(reason, cx);
                false
            }
            WatchTick::Skip => true,
            WatchTick::Run => {
                self.run_watch(cx);
                true
            }
        }
    }

    /// Stops the watch with a short line in Messages.
    pub(super) fn stop_watch(&mut self, reason: &str, cx: &mut Context<Self>) {
        if self.watch.take().is_some() {
            self.log(format!("Watch stopped: {reason}."));
            cx.notify();
        }
    }

    /// Runs the watched SQL once. Later runs are silent to history, notices
    /// and the panel's page.
    fn run_watch(&mut self, cx: &mut Context<Self>) {
        let Some(watch) = self.watch.as_ref() else {
            return;
        };
        let first = watch.next_at.is_none();
        let Some((sql, sent)) = self.watch_sql_to_send(cx) else {
            return;
        };
        let started = self.run_watch_with_sent(
            sql,
            AccessMode::Read,
            Origin::Editor,
            sent,
            if first {
                WatchRun::First
            } else {
                WatchRun::Repeat
            },
            cx,
        );
        if !started {
            self.stop_watch("it could not run", cx);
            return;
        }
        if first {
            self.show_result_tab(ResultTab::Results);
        }
        cx.notify();
    }

    /// Fills in remembered parameter values. New parameters are asked once.
    fn watch_sql_to_send(&mut self, cx: &mut Context<Self>) -> Option<(String, Option<SentSql>)> {
        let watch = self.watch.as_ref()?;
        let tab = watch.tab;
        let text = watch.sql.clone();
        let range = 0..text.len();
        if self.env.settings.ask_parameters {
            let found = crate::sql_params::scan(&text);
            if !found.is_empty() {
                let names = crate::sql_params::names(&found);
                let values = self.tab_params.get(&tab).cloned().unwrap_or_default();
                if names.iter().all(|name| values.contains_key(name)) {
                    match SentSql::with_values(tab, text.clone(), range, &found, &values) {
                        Ok((filled, sent)) => return Some((filled, Some(sent))),
                        Err(why) => {
                            self.warn(format!("Watching stopped: {why}"), cx);
                            self.stop_watch("the parameters could not be filled in", cx);
                            return None;
                        }
                    }
                }
                self.open_params_prompt(ParamRunKind::Watch, tab, text, range, found, cx);
                return None;
            }
        }
        let sent = SentSql::copied(tab, text.clone(), range);
        Some((text, Some(sent)))
    }

    /// Called when the parameter prompt for the first watched run was answered.
    pub(super) fn execute_watch_sql(
        &mut self,
        sql: String,
        sent: Option<SentSql>,
        cx: &mut Context<Self>,
    ) {
        if self.watch.is_none() {
            return;
        }
        let first = self.watch.as_ref().is_some_and(|w| w.next_at.is_none());
        if self.run_watch_with_sent(
            sql,
            AccessMode::Read,
            Origin::Editor,
            sent,
            if first {
                WatchRun::First
            } else {
                WatchRun::Repeat
            },
            cx,
        ) && first
        {
            self.show_result_tab(ResultTab::Results);
        } else if self.watch.is_some() && self.ws.running.is_none() {
            self.stop_watch("it could not run", cx);
        }
        cx.notify();
    }

    /// Takes the grid's view out before its rows are replaced.
    pub(super) fn capture_watch_keep(&self, cx: &mut Context<Self>) -> WatchKeep {
        let selected = self.ws.pane.selected_cell;
        self.ws.pane.table.update(cx, |table, _| WatchKeep {
            view: table.delegate_mut().take_view(),
            selected,
            vertical: table.vertical_scroll_handle.0.borrow().base_handle.offset(),
            horizontal: table.horizontal_scroll_handle.offset(),
        })
    }

    /// Puts the view back on the new rows: the result set, sort, filters,
    /// selection and scroll position. Nothing is put back when the columns are
    /// no longer the same.
    pub(super) fn restore_watch_keep(
        &mut self,
        keep: WatchKeep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let WatchKeep {
            view,
            selected,
            vertical,
            horizontal,
        } = keep;
        let block = view.block();
        let restored = self.ws.pane.table.update(cx, |table, cx| {
            let restored = table.delegate_mut().restore_view(view);
            table.refresh(cx);
            restored
        });
        let place = selected.filter(|_| restored).and_then(|(row, col)| {
            let delegate = self.ws.pane.table.read(cx).delegate();
            let place = delegate.layout().place(col)?;
            (row < delegate.visible_rows_count()).then_some((row, col, place))
        });
        self.ws.pane.table.update(cx, |table, cx| {
            match place {
                Some((row, _, place)) if table.selected_cell() != Some((row, place)) => {
                    table.delegate_mut().keep_block_once();
                    table.set_selected_cell(row, place, cx);
                }
                Some(_) => {}
                None if table.selected_cell().is_some() => table.clear_selection(cx),
                None => {}
            }
            if restored {
                table
                    .vertical_scroll_handle
                    .0
                    .borrow()
                    .base_handle
                    .set_offset(vertical);
                table.horizontal_scroll_handle.set_offset(horizontal);
            }
            cx.notify();
        });
        if let Some((row, col, _)) = place {
            self.select_cell(row, col, false, window, cx);
            if let Some(block) = block {
                self.ws.pane.table.update(cx, |table, _| {
                    table.delegate_mut().set_block(
                        (block.anchor_row, block.anchor_col),
                        (block.lead_row, block.lead_col),
                    );
                });
            }
        }
    }

    /// Called when a query finished; only the watch's own run counts.
    pub(super) fn watch_run_ended(&mut self, run_id: Uuid, ok: bool, cx: &mut Context<Self>) {
        let Some(watch) = self.watch.as_mut() else {
            return;
        };
        if watch.run_id != Some(run_id) {
            return;
        }
        watch.run_id = None;
        let every = watch.every_secs;
        if !ok {
            self.stop_watch("the run failed", cx);
            return;
        }
        if let Some(watch) = self.watch.as_mut() {
            watch.next_at = Some(Instant::now() + Duration::from_secs(every));
        }
    }

    /// Stops the watch when the editor text of its tab changes.
    pub(super) fn watch_text_changed(&mut self, tab: Uuid, sql: &str, cx: &mut Context<Self>) {
        if self
            .watch
            .as_ref()
            .is_some_and(|w| w.tab == tab && w.sql != sql)
        {
            self.stop_watch("the query text changed", cx);
        }
    }

    /// Stops the watch when another tab becomes active.
    pub(super) fn watch_tab_changed(&mut self, tab: Option<Uuid>, cx: &mut Context<Self>) {
        if self.watch.as_ref().is_some_and(|w| Some(w.tab) != tab) {
            self.stop_watch("another tab became active", cx);
        }
    }

    /// Stops the watch when another connection becomes active.
    pub(super) fn watch_connection_changed(&mut self, cx: &mut Context<Self>) {
        if self
            .watch
            .as_ref()
            .is_some_and(|w| w.connection != self.ws.key())
        {
            self.stop_watch("another connection became active", cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check() -> WatchCheck {
        WatchCheck {
            same_tab: true,
            same_text: true,
            same_connection: true,
            connected: true,
            blocked: false,
            running: false,
            due: true,
        }
    }

    #[test]
    fn a_due_watch_runs_and_a_busy_one_skips() {
        assert_eq!(decide_watch(&check()), WatchTick::Run);
        for alter in [
            |c: &mut WatchCheck| c.blocked = true,
            |c: &mut WatchCheck| c.running = true,
            |c: &mut WatchCheck| c.due = false,
        ] {
            let mut c = check();
            alter(&mut c);
            assert_eq!(decide_watch(&c), WatchTick::Skip);
        }
    }

    #[test]
    fn a_changed_context_or_lost_connection_stops() {
        for alter in [
            |c: &mut WatchCheck| c.same_tab = false,
            |c: &mut WatchCheck| c.same_text = false,
            |c: &mut WatchCheck| c.same_connection = false,
            |c: &mut WatchCheck| c.connected = false,
        ] {
            let mut c = check();
            alter(&mut c);
            assert_eq!(decide_watch(&c), WatchTick::Stop);
        }
    }
}
