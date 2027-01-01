//! The History tab of the results panel: past queries as rows that open to
//! show the query laid out and coloured, with icon actions and keys.

use crate::access::{Control as _, Role};
use crate::kit::zpx;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    v_flex,
};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use nexql_state::HistoryEntry;

use super::object_menu;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection};
use crate::commands::primary_held;
use crate::dashboard::fmt_duration;
use crate::sql_pretty;
use gpui_kit::base::{Disableable as _, Selectable as _};
use gpui_kit::component::menu::ContextMenuExt as _;

const SHORTCUTS: &str = "↑ ↓ or J K  select a query\n\
Enter  show or hide it\n\
Esc  hide it, or clear the search box\n\
/  search the history\n\
E  open it in a new editor tab\n\
Ctrl+Enter  open it and run it again\n\
Ctrl+C or Y  copy it\n\
F  show only failed queries";

pub(super) struct HistoryUi {
    pub selected: Option<String>,
    pub expanded: Option<String>,
    pub failed_only: bool,
    pub search: String,
    /// Filters the search to the connection on screen; all by default.
    pub all_connections: bool,
    /// Results from `StateStore::search_history` while a search or filter is on.
    pub results: Option<Vec<HistoryEntry>>,
    pub truncated: bool,
    pub(super) search_gen: u64,
}

impl Default for HistoryUi {
    fn default() -> Self {
        Self {
            selected: None,
            expanded: None,
            failed_only: false,
            search: String::new(),
            all_connections: true,
            results: None,
            truncated: false,
            search_gen: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HistoryKey {
    Up,
    Down,
    Toggle,
    Close,
    Open,
    RunAgain,
    Copy,
    FailedOnly,
}

impl HistoryKey {
    pub(super) fn from_keystroke(key: &str, ctrl: bool, shift: bool) -> Option<Self> {
        Some(match (key, ctrl, shift) {
            ("up" | "k", false, false) => Self::Up,
            ("down" | "j", false, false) => Self::Down,
            ("enter" | "space", false, false) => Self::Toggle,
            ("escape", false, false) => Self::Close,
            ("e", false, false) => Self::Open,
            ("enter", true, false) => Self::RunAgain,
            ("c", true, false) | ("y", false, false) => Self::Copy,
            ("f", false, false) => Self::FailedOnly,
            _ => return None,
        })
    }
}

/// "12s ago", "3m 4s ago", for a timestamp in epoch seconds.
pub(super) fn ago(created_at: i64, now: i64) -> String {
    let secs = (now - created_at).max(0);
    if secs < 5 {
        "just now".into()
    } else if secs >= 86_400 {
        format!("{}d ago", secs / 86_400)
    } else {
        format!("{} ago", fmt_duration(secs as f64))
    }
}

impl NexqlDesktopApp {
    /// True when the list is read from the store instead of the newest 50.
    fn history_search_active(&self) -> bool {
        !self.history_ui.search.trim().is_empty()
            || self.history_ui.failed_only
            || (!self.history_ui.all_connections && self.ws.profile.is_some())
    }

    pub(super) fn shown_history(&self) -> Vec<&HistoryEntry> {
        let ui = &self.history_ui;
        if let Some(rows) = ui.results.as_ref().filter(|_| self.history_search_active()) {
            return rows.iter().collect();
        }
        if !ui.search.trim().is_empty() {
            return Vec::new();
        }
        // The newest ones answer a filter at once, until all kept ones are read.
        let profile = self.ws.profile.as_ref().filter(|_| !ui.all_connections);
        self.history_rows
            .iter()
            .filter(|e| !(ui.failed_only && e.succeeded))
            .filter(|e| profile.is_none_or(|p| &e.profile_id == p))
            .collect()
    }

    fn selected_history(&self) -> Option<&HistoryEntry> {
        let id = self.history_ui.selected.as_ref()?;
        self.shown_history().into_iter().find(|e| &e.id == id)
    }

    /// Searches every kept entry after typing settles. A newer change makes
    /// the answer of an older search stale and it is dropped.
    pub(super) fn refresh_history_search(&mut self, cx: &mut Context<Self>) {
        if !self.history_ui.all_connections && self.ws.profile.is_none() {
            self.history_ui.all_connections = true;
        }
        self.history_ui.search_gen += 1;
        let generation = self.history_ui.search_gen;
        if !self.history_search_active() {
            self.history_ui.results = None;
            self.history_ui.truncated = false;
            cx.notify();
            return;
        }
        if self.history_ui.search.trim().is_empty() {
            self.history_ui.results = None;
            self.history_ui.truncated = false;
        }
        let text = self.history_ui.search.clone();
        let profile = if self.history_ui.all_connections {
            None
        } else {
            self.ws.profile.clone()
        };
        let failed_only = self.history_ui.failed_only;
        let store = std::sync::Arc::clone(&self.env.state_store);
        let events = self.events.clone();
        self.env.runtime.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            let rows = tokio::task::spawn_blocking(move || {
                store
                    .search_history(&text, profile.as_deref(), failed_only, 200)
                    .unwrap_or_default()
            })
            .await
            .unwrap_or_default();
            let _ = events.send(super::UiEvent::HistorySearch { generation, rows });
        });
        cx.notify();
    }

    /// Opens `sql` in a new editor tab, and runs it when `run` is set.
    pub(super) fn reopen_query(
        &mut self,
        sql: String,
        run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_rail = RailSection::Sql;
        self.open_tab(None, sql, window, cx);
        if run {
            self.run_whole_tab(cx);
        }
        cx.notify();
    }

    pub(super) fn history_key(
        &mut self,
        key: HistoryKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let ids: Vec<String> = self.shown_history().iter().map(|e| e.id.clone()).collect();
        let at = self
            .history_ui
            .selected
            .as_ref()
            .and_then(|s| ids.iter().position(|i| i == s));
        match key {
            HistoryKey::Up | HistoryKey::Down => {
                if ids.is_empty() {
                    return false;
                }
                let next = match (key, at) {
                    (HistoryKey::Up, Some(i)) => i.saturating_sub(1),
                    (HistoryKey::Down, Some(i)) => (i + 1).min(ids.len() - 1),
                    (HistoryKey::Up, None) => ids.len() - 1,
                    _ => 0,
                };
                let ui = &mut self.history_ui;
                ui.selected = Some(ids[next].clone());
                if ui.expanded.is_some() {
                    ui.expanded = ui.selected.clone();
                }
            }
            HistoryKey::Toggle => {
                let Some(i) = at else { return false };
                let ui = &mut self.history_ui;
                ui.expanded = if ui.expanded.as_ref() == Some(&ids[i]) {
                    None
                } else {
                    Some(ids[i].clone())
                };
            }
            HistoryKey::Close => {
                let ui = &mut self.history_ui;
                if ui.expanded.take().is_none() && ui.selected.take().is_none() {
                    return false;
                }
            }
            HistoryKey::Open | HistoryKey::RunAgain => {
                let Some(sql) = self.selected_history().map(|e| e.sql_text.clone()) else {
                    return false;
                };
                self.reopen_query(sql, key == HistoryKey::RunAgain, window, cx);
            }
            HistoryKey::Copy => {
                let Some(sql) = self.selected_history().map(|e| e.sql_text.clone()) else {
                    return false;
                };
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(sql));
            }
            HistoryKey::FailedOnly => {
                self.history_ui.failed_only = !self.history_ui.failed_only;
                self.refresh_history_search(cx);
            }
        }
        cx.notify();
        true
    }

    pub(super) fn render_history(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.history_search_active();
        if !active && self.history_rows.is_empty() {
            return v_flex().size_full().child(self.empty_state(
                LucideIcon::Clock,
                "No history yet",
                "Queries you run appear here.",
            ));
        }
        let p = &self.palette;
        let now = chrono::Utc::now().timestamp();
        let shown = self.shown_history();
        let failed = shown.iter().filter(|e| !e.succeeded).count();
        let muted = self.c(p.fg_muted);

        let toolbar = h_flex()
            .px_3()
            .py_1p5()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(self.ca(p.border, 0.6))
            .child(self.icon_chip(
                "history-count",
                LucideIcon::Clock,
                shown.len().to_string(),
                "Queries kept (newest first)",
                self.c(p.accent),
            ))
            .child(self.icon_chip(
                "history-failed",
                LucideIcon::CircleX,
                failed.to_string(),
                "Queries that failed",
                if failed > 0 { self.c(p.err) } else { muted },
            ))
            .child(
                self.icon_button(
                    "history-failed-only",
                    LucideIcon::ListFilter,
                    if self.history_ui.failed_only {
                        "Show every query (F)"
                    } else {
                        "Show only failed queries (F)"
                    },
                    self.history_ui.failed_only,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.history_ui.failed_only = !this.history_ui.failed_only;
                    this.refresh_history_search(cx);
                })),
            )
            .child(
                div()
                    .id("history-search-box")
                    .w(zpx(190.))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let k = &event.keystroke;
                        if k.key == "escape" && !k.modifiers.platform && !k.modifiers.alt {
                            this.history_ui.search.clear();
                            this.history_search_input.update(cx, |input, cx| {
                                input.set_value("", window, cx);
                            });
                            this.refresh_history_search(cx);
                            this.history_focus.focus(window, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
                    .child(
                        Input::new(&self.history_search_input)
                            .small()
                            .aria_label("Search history"),
                    ),
            )
            .child(
                Button::new("history-this-connection")
                    .ghost()
                    .small()
                    .label("This connection")
                    .selected(!self.history_ui.all_connections)
                    .disabled(self.ws.profile.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.ws.profile.is_some() {
                            this.history_ui.all_connections = false;
                            this.refresh_history_search(cx);
                        }
                    })),
            )
            .child(
                Button::new("history-all-connections")
                    .ghost()
                    .small()
                    .label("All connections")
                    .selected(self.history_ui.all_connections)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.history_ui.all_connections = true;
                        this.refresh_history_search(cx);
                    })),
            )
            .child(div().flex_1())
            .child(self.hint_icon(
                "history-shortcuts",
                LucideIcon::Keyboard,
                SHORTCUTS.replace("Ctrl", self.mod_name()),
                muted,
            ));

        let hover = self.hover_bg();
        let border = self.ca(p.border, 0.6);
        let mono = cx.theme().mono_font_family.clone();
        let focus = self.history_focus.clone();
        let mut list = v_flex();
        if shown.is_empty() {
            let empty = if active && self.history_ui.results.is_none() {
                "Searching…"
            } else if active {
                "No matches."
            } else {
                "No failed queries."
            };
            list = list.child(div().p_3().child(self.muted(empty)));
        }
        let weak = cx.entity().downgrade();
        for entry in shown {
            let id = entry.id.clone();
            let open = self.history_ui.expanded.as_ref() == Some(&id);
            let selected = self.history_ui.selected.as_ref() == Some(&id);
            let (icon, color) = if entry.succeeded {
                (LucideIcon::CircleCheck, p.ok)
            } else {
                (LucideIcon::CircleX, p.err)
            };
            let row_id = SharedString::from(format!("history-row-{id}"));
            let focus = focus.clone();
            let click_id = id.clone();
            let mut row = h_flex()
                .id(row_id.clone())
                .row(
                    Role::ListItem,
                    format!(
                        "{}, {}",
                        crate::grid::one_line(&entry.sql_text),
                        if entry.succeeded { "ran" } else { "failed" }
                    ),
                )
                // The arrow keys go from row to row in this list.
                .tab_stop(false)
                .aria_selected(selected)
                .aria_expanded(open)
                .debug_selector(move || row_id.to_string())
                .px_3()
                .h(zpx(30.))
                .gap_2()
                .items_center()
                .cursor_pointer()
                .border_b_1()
                .border_color(border)
                .hover(move |s| s.bg(hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    focus.focus(window, cx);
                    let ui = &mut this.history_ui;
                    ui.selected = Some(click_id.clone());
                    ui.expanded = if ui.expanded.as_ref() == Some(&click_id) {
                        None
                    } else {
                        Some(click_id.clone())
                    };
                    cx.notify();
                }));
            if selected {
                row = row.bg(self.selected_bg());
            }
            let duration = if entry.duration_ms >= 1000 {
                fmt_duration(entry.duration_ms as f64 / 1000.)
            } else {
                format!("{} ms", entry.duration_ms)
            };
            row = row
                .child(
                    Icon::new(if open {
                        LucideIcon::ChevronDown
                    } else {
                        LucideIcon::ChevronRight
                    })
                    .size(zpx(12.))
                    .text_color(muted),
                )
                .child(Icon::new(icon).size(zpx(13.)).text_color(self.c(color)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_small()
                        .font_family(mono.clone())
                        .child(sql_pretty::one_line(&entry.sql_text)),
                )
                .when_some(entry.row_count.filter(|_| entry.succeeded), |el, n| {
                    el.child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .text_small()
                            .text_color(muted)
                            .child(Icon::new(LucideIcon::Rows3).size(zpx(12.)))
                            .child(n.to_string()),
                    )
                })
                .when(!entry.succeeded, |el| {
                    el.child(
                        div()
                            .text_small()
                            .text_color(self.c(p.err))
                            .child(entry.error_code.clone().unwrap_or_else(|| "error".into())),
                    )
                })
                .child(
                    h_flex()
                        .w(zpx(72.))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .justify_end()
                        .gap_1()
                        .items_center()
                        .text_small()
                        .text_color(muted)
                        .child(Icon::new(LucideIcon::Timer).size(zpx(12.)))
                        .child(duration),
                )
                .child(
                    div()
                        // Wide enough for "59m 59s ago" on its one line.
                        .w(zpx(96.))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_right()
                        .text_small()
                        .text_color(muted)
                        .child(ago(entry.created_at, now)),
                )
                .child(self.history_actions(entry, cx));
            let row = row.context_menu(object_menu::history_menu(
                weak.clone(),
                entry.sql_text.clone(),
            ));
            list = list.child(row);
            if open {
                list = list.child(self.history_details(entry, mono.clone()));
            }
        }
        v_flex()
            .child(toolbar)
            .when(self.history_ui.truncated, |el| {
                el.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_small()
                        .text_color(muted)
                        .child("Showing the newest 200"),
                )
            })
            .child(
                div()
                    .id("history-list")
                    .track_focus(&self.history_focus)
                    .key_context("HistoryList")
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let k = &event.keystroke;
                        if (k.modifiers.platform && !this.mac) || k.modifiers.alt {
                            return;
                        }
                        let ctrl = primary_held(&k.modifiers, this.mac);
                        if k.key == "/" && !ctrl && !k.modifiers.shift {
                            this.history_search_input
                                .update(cx, |input, cx| input.focus(window, cx));
                            cx.stop_propagation();
                            return;
                        }
                        if let Some(key) =
                            HistoryKey::from_keystroke(&k.key, ctrl, k.modifiers.shift)
                            && this.history_key(key, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .child(list),
            )
    }

    fn history_actions(&self, entry: &HistoryEntry, cx: &mut Context<Self>) -> impl IntoElement {
        let id = entry.id.clone();
        let sql = entry.sql_text.clone();
        let button = |name: &str, icon, tip| {
            self.icon_button_sized(
                SharedString::from(format!("history-{name}-{id}")),
                icon,
                tip,
                false,
                24.,
                14.,
            )
        };
        h_flex()
            .gap_0p5()
            .flex_shrink_0()
            .child(
                button(
                    "copy",
                    LucideIcon::Copy,
                    format!("Copy ({}+C)", self.mod_name()),
                )
                .on_click(cx.listener({
                    let sql = sql.clone();
                    move |_, _, _, cx| {
                        cx.stop_propagation();
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(sql.clone()));
                    }
                })),
            )
            .child(
                button(
                    "open",
                    LucideIcon::SquarePen,
                    "Open in a new tab (E)".into(),
                )
                .on_click(cx.listener({
                    let sql = sql.clone();
                    move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.reopen_query(sql.clone(), false, window, cx);
                    }
                })),
            )
            .child(
                button(
                    "run",
                    LucideIcon::Play,
                    format!("Open and run again ({}+Enter)", self.mod_name()),
                )
                .debug_selector({
                    let id = id.clone();
                    move || format!("history-run-{id}")
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.reopen_query(sql.clone(), true, window, cx);
                })),
            )
    }

    fn history_details(&self, entry: &HistoryEntry, mono: SharedString) -> impl IntoElement {
        let p = &self.palette;
        let fid = |name: &str| format!("history-{}-{name}", entry.id);
        let when = chrono::DateTime::from_timestamp(entry.created_at, 0)
            .map(|t| {
                t.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_default();
        let mut facts = h_flex()
            .gap_4()
            .flex_wrap()
            .items_center()
            .child(self.fact(
                fid("profile"),
                LucideIcon::Server,
                entry.profile_id.clone(),
                "Connection".into(),
                None,
            ))
            .child(self.fact(
                fid("db"),
                LucideIcon::Database,
                entry.database_name.clone(),
                "Database".into(),
                None,
            ))
            .child(self.fact(
                fid("when"),
                LucideIcon::CalendarClock,
                when,
                "When it ran".into(),
                None,
            ))
            .child(self.fact(
                fid("time"),
                LucideIcon::Timer,
                format!("{} ms", entry.duration_ms),
                "How long it took".into(),
                None,
            ))
            .child(self.fact(
                fid("stmts"),
                LucideIcon::Hash,
                entry.statement_count.to_string(),
                "Statements".into(),
                None,
            ));
        if let Some(n) = entry.row_count {
            facts = facts.child(self.fact(
                fid("rows"),
                LucideIcon::Rows3,
                n.to_string(),
                "Rows returned or changed".into(),
                None,
            ));
        }
        if !entry.succeeded {
            facts = facts.child(self.fact(
                fid("error"),
                LucideIcon::CircleX,
                entry.error_code.clone().unwrap_or_else(|| "failed".into()),
                "SQLSTATE of the error".into(),
                Some(self.c(p.err)),
            ));
        }
        v_flex()
            .mx_3()
            .ml(zpx(36.))
            .my_1()
            .p_2()
            .gap_2()
            .rounded(zpx(6.))
            .bg(self.c(p.bg1))
            .border_1()
            .border_color(self.c(p.border))
            .child(facts)
            .child(self.sql_block(fid("sql"), &entry.sql_text, mono))
    }
}

#[cfg(test)]
mod tests {
    use super::{HistoryKey, ago};

    #[test]
    fn ages_read_naturally() {
        assert_eq!(ago(100, 102), "just now");
        assert_eq!(ago(100, 160), "1m 0s ago");
        assert_eq!(ago(0, 90_000), "1d ago");
        assert_eq!(ago(200, 100), "just now");
    }

    #[test]
    fn keystrokes_map_to_actions() {
        let k = HistoryKey::from_keystroke;
        assert_eq!(k("enter", false, false), Some(HistoryKey::Toggle));
        assert_eq!(k("enter", true, false), Some(HistoryKey::RunAgain));
        assert_eq!(k("f", false, false), Some(HistoryKey::FailedOnly));
        assert_eq!(k("q", false, false), None);
    }
}
