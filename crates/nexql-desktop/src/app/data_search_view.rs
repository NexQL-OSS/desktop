//! The Data Search tab: searches rows across chosen schemas or tables, one
//! table at a time in read-only transactions with per-table limit and timeout,
//! progress, cancel, large-table warning, and grouped hits that open as SELECT
//! in a new SQL tab.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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
use uuid::Uuid;

use super::dba_view::DbaReply;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, UiEvent};
use crate::access::{Control as _, Role};
use crate::dashboard::fmt_bytes;
use crate::data_search::{
    Hit, MAX_HITS, MatchMode, SearchOptions, TablePlan, not_found, number, open_sql, parse_hits,
    parse_plan, parse_scope, plan_sql, search_sql,
};
use crate::kit::{Btn, zpx};

pub(super) enum DataSearchReply {
    Planned {
        request: u64,
        options: SearchOptions,
        tables: Vec<TablePlan>,
        missing: Vec<String>,
    },
    PlanError {
        request: u64,
        error: String,
    },
    Progress {
        request: u64,
        done: usize,
        table: String,
    },
    TableDone {
        request: u64,
        table: TablePlan,
        hits: Vec<Hit>,
        error: Option<String>,
    },
    Finished {
        request: u64,
        cancelled: bool,
        truncated: bool,
    },
}

struct PendingSearch {
    options: SearchOptions,
    tables: Vec<TablePlan>,
}

struct TableGroup {
    table: TablePlan,
    hits: Vec<Hit>,
    error: Option<String>,
}

pub(super) struct DataSearchState {
    pub needle_input: Entity<InputState>,
    pub scope_input: Entity<InputState>,
    pub limit_input: Entity<InputState>,
    pub timeout_input: Entity<InputState>,
    pub mode: MatchMode,
    pub match_case: bool,
    pub all_types: bool,
    pub planning: bool,
    pub running: bool,
    pub request: u64,
    cancel_flag: Option<Arc<AtomicBool>>,
    cancel_query_id: Option<Uuid>,
    warning: Option<PendingSearch>,
    last_options: Option<SearchOptions>,
    pub missing: Vec<String>,
    pub error: Option<String>,
    pub total_tables: usize,
    pub done_tables: usize,
    pub current_table: Option<String>,
    groups: Vec<TableGroup>,
    collapsed: HashSet<String>,
    pub total_hits: usize,
    pub cancelled: bool,
    pub truncated: bool,
    pub searched: bool,
}

impl DataSearchState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<NexqlDesktopApp>) -> Self {
        let needle_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Text to find in rows"));
        cx.subscribe(&needle_input, |this, _, event, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.start_data_search(cx);
            }
        })
        .detach();
        let scope_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("All schemas, or e.g. public, sales.orders")
        });
        let limit_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("20")
                .default_value("20")
        });
        let timeout_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("10")
                .default_value("10")
        });
        Self {
            needle_input,
            scope_input,
            limit_input,
            timeout_input,
            mode: MatchMode::Contains,
            match_case: false,
            all_types: false,
            planning: false,
            running: false,
            request: 0,
            cancel_flag: None,
            cancel_query_id: None,
            warning: None,
            last_options: None,
            missing: Vec::new(),
            error: None,
            total_tables: 0,
            done_tables: 0,
            current_table: None,
            groups: Vec::new(),
            collapsed: HashSet::new(),
            total_hits: 0,
            cancelled: false,
            truncated: false,
            searched: false,
        }
    }

    pub(super) fn forget_server(&mut self) {
        if let Some(flag) = self.cancel_flag.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.cancel_query_id = None;
        self.planning = false;
        self.running = false;
        self.warning = None;
        self.last_options = None;
        self.missing.clear();
        self.error = None;
        self.total_tables = 0;
        self.done_tables = 0;
        self.current_table = None;
        self.groups.clear();
        self.collapsed.clear();
        self.total_hits = 0;
        self.cancelled = false;
        self.truncated = false;
        self.searched = false;
        self.request += 1;
    }
}

impl NexqlDesktopApp {
    pub(super) fn cancel_data_search(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.ws.dba.data_search;
        if let Some(flag) = &state.cancel_flag {
            flag.store(true, Ordering::Relaxed);
        }
        if let Some(id) = state.cancel_query_id {
            let registry = self.registry.clone();
            self.env.runtime.spawn(async move {
                let _ = registry.cancel(id).await;
            });
        }
        cx.notify();
    }

    pub(super) fn start_data_search(&mut self, cx: &mut Context<Self>) {
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            self.ws.dba.data_search.error = Some("Connect to a server first.".into());
            cx.notify();
            return;
        };

        let s = &self.ws.dba.data_search;
        let options = SearchOptions {
            needle: s.needle_input.read(cx).value().to_string(),
            mode: s.mode,
            match_case: s.match_case,
            all_types: s.all_types,
            limit: number(&s.limit_input.read(cx).value(), 20, 500),
            timeout: number(&s.timeout_input.read(cx).value(), 10, 120),
        };
        if let Err(err) = options.check() {
            self.ws.dba.data_search.error = Some(err);
            cx.notify();
            return;
        }
        let scope_text = s.scope_input.read(cx).value().to_string();
        let scope = match parse_scope(&scope_text) {
            Ok(scope) => scope,
            Err(err) => {
                self.ws.dba.data_search.error = Some(err);
                cx.notify();
                return;
            }
        };

        // Cancel any previous run cleanly.
        self.cancel_data_search(cx);

        let state = &mut self.ws.dba.data_search;
        state.request += 1;
        let request = state.request;
        state.planning = true;
        state.running = false;
        state.warning = None;
        state.error = None;
        state.missing.clear();
        state.groups.clear();
        state.collapsed.clear();
        state.total_tables = 0;
        state.done_tables = 0;
        state.current_table = None;
        state.total_hits = 0;
        state.cancelled = false;
        state.truncated = false;
        state.searched = false;

        let sql = plan_sql(&scope, options.all_types);
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let reply = match meta.query_rows(&sql).await {
                Ok(rows) => {
                    let tables = parse_plan(&rows);
                    let missing = not_found(&scope, &tables);
                    DataSearchReply::Planned {
                        request,
                        options,
                        tables,
                        missing,
                    }
                }
                Err(err) => DataSearchReply::PlanError {
                    request,
                    error: err.to_string(),
                },
            };
            let _ = events.send(UiEvent::Dba {
                workspace,
                reply: DbaReply::DataSearch(Box::new(reply)),
            });
        });
        cx.notify();
    }

    fn run_planned_search(&mut self, options: SearchOptions, tables: Vec<TablePlan>) {
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        let state = &mut self.ws.dba.data_search;
        state.warning = None;
        state.planning = false;
        state.running = true;
        state.searched = true;
        state.error = None;
        state.groups.clear();
        state.collapsed.clear();
        state.total_tables = tables.len();
        state.done_tables = 0;
        state.current_table = None;
        state.total_hits = 0;
        state.cancelled = false;
        state.truncated = false;
        state.last_options = Some(options.clone());

        if tables.is_empty() {
            state.running = false;
            return;
        }

        let request = state.request;
        let cancel = Arc::new(AtomicBool::new(false));
        let query_id = Uuid::new_v4();
        state.cancel_flag = Some(Arc::clone(&cancel));
        state.cancel_query_id = Some(query_id);

        let registry = self.registry.clone();
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            registry.register(query_id, meta.cancel_token(), meta.params().clone());
            let mut total_hits = 0usize;
            let mut cancelled = false;
            let mut truncated = false;

            for (idx, table) in tables.into_iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }
                let _ = events.send(UiEvent::Dba {
                    workspace,
                    reply: DbaReply::DataSearch(Box::new(DataSearchReply::Progress {
                        request,
                        done: idx,
                        table: table.label(),
                    })),
                });

                let sql = search_sql(&table, &options);
                match meta.query_rows(&sql).await {
                    Ok(rows) => {
                        let mut hits = parse_hits(&table, &rows);
                        if !hits.is_empty() {
                            if total_hits + hits.len() > MAX_HITS {
                                hits.truncate(MAX_HITS.saturating_sub(total_hits));
                                truncated = true;
                            }
                            total_hits += hits.len();
                            if !hits.is_empty() {
                                let _ = events.send(UiEvent::Dba {
                                    workspace,
                                    reply: DbaReply::DataSearch(Box::new(
                                        DataSearchReply::TableDone {
                                            request,
                                            table,
                                            hits,
                                            error: None,
                                        },
                                    )),
                                });
                            }
                        }
                        if truncated {
                            break;
                        }
                    }
                    Err(err) => {
                        if cancel.load(Ordering::Relaxed) {
                            cancelled = true;
                            break;
                        }
                        let _ = events.send(UiEvent::Dba {
                            workspace,
                            reply: DbaReply::DataSearch(Box::new(DataSearchReply::TableDone {
                                request,
                                table,
                                hits: Vec::new(),
                                error: Some(err.to_string()),
                            })),
                        });
                    }
                }
            }

            registry.unregister(query_id);
            let _ = events.send(UiEvent::Dba {
                workspace,
                reply: DbaReply::DataSearch(Box::new(DataSearchReply::Finished {
                    request,
                    cancelled,
                    truncated,
                })),
            });
        });
    }

    pub(super) fn on_data_search(&mut self, reply: DataSearchReply) {
        let req = match &reply {
            DataSearchReply::Planned { request, .. }
            | DataSearchReply::PlanError { request, .. }
            | DataSearchReply::Progress { request, .. }
            | DataSearchReply::TableDone { request, .. }
            | DataSearchReply::Finished { request, .. } => *request,
        };
        if req != self.ws.dba.data_search.request {
            return;
        }
        match reply {
            DataSearchReply::PlanError { error, .. } => {
                let s = &mut self.ws.dba.data_search;
                s.planning = false;
                s.error = Some(error);
            }
            DataSearchReply::Planned {
                options,
                tables,
                missing,
                ..
            } => {
                self.ws.dba.data_search.planning = false;
                self.ws.dba.data_search.missing = missing;
                if tables.iter().any(TablePlan::is_large) {
                    self.ws.dba.data_search.warning = Some(PendingSearch { options, tables });
                } else {
                    self.run_planned_search(options, tables);
                }
            }
            DataSearchReply::Progress { done, table, .. } => {
                let s = &mut self.ws.dba.data_search;
                s.done_tables = done;
                s.current_table = Some(table);
            }
            DataSearchReply::TableDone {
                table, hits, error, ..
            } => {
                let s = &mut self.ws.dba.data_search;
                s.total_hits += hits.len();
                s.groups.push(TableGroup { table, hits, error });
            }
            DataSearchReply::Finished {
                cancelled,
                truncated,
                ..
            } => {
                let s = &mut self.ws.dba.data_search;
                s.running = false;
                s.cancel_flag = None;
                s.cancel_query_id = None;
                s.current_table = None;
                if !cancelled && !truncated {
                    s.done_tables = s.total_tables;
                }
                s.cancelled = cancelled;
                s.truncated = truncated;
            }
        }
    }

    pub(super) fn render_data_search(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let s = &self.ws.dba.data_search;
        let mono = cx.theme().mono_font_family.clone();

        let mut mode_btns = h_flex().gap_1();
        for (idx, m) in MatchMode::ALL.into_iter().enumerate() {
            let kind = if s.mode == m { Btn::Active } else { Btn::Ghost };
            mode_btns = mode_btns.child(self.button(("ds-mode", idx), m.label(), kind).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.ws.dba.data_search.mode = m;
                    cx.notify();
                }),
            ));
        }

        let search_row = h_flex()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(
                div()
                    .w(zpx(280.))
                    .child(Input::new(&s.needle_input).aria_label("Search for").small()),
            )
            .child(
                div().w(zpx(260.)).child(
                    Input::new(&s.scope_input)
                        .aria_label("Schemas and tables")
                        .small(),
                ),
            )
            .child(if s.running || s.planning {
                self.icon_label_button("ds-cancel", LucideIcon::Square, "Cancel", Btn::Danger)
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_data_search(cx)))
            } else {
                self.icon_label_button("ds-run", LucideIcon::Play, "Search", Btn::Primary)
                    .on_click(cx.listener(|this, _, _, cx| this.start_data_search(cx)))
            });

        let options_row = h_flex()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(mode_btns)
            .child(
                self.button(
                    "ds-case",
                    "Match case",
                    if s.match_case {
                        Btn::Active
                    } else {
                        Btn::Ghost
                    },
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ws.dba.data_search.match_case = !this.ws.dba.data_search.match_case;
                    cx.notify();
                })),
            )
            .child(
                self.button(
                    "ds-types",
                    if s.all_types {
                        "All column types"
                    } else {
                        "Text-like columns"
                    },
                    if s.all_types { Btn::Active } else { Btn::Ghost },
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ws.dba.data_search.all_types = !this.ws.dba.data_search.all_types;
                    cx.notify();
                })),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(self.muted("Rows/table"))
                    .child(
                        div().w(zpx(64.)).child(
                            Input::new(&s.limit_input)
                                .aria_label("Rows per table")
                                .small(),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(self.muted("Timeout (s)"))
                    .child(
                        div().w(zpx(64.)).child(
                            Input::new(&s.timeout_input)
                                .aria_label("Timeout in seconds")
                                .small(),
                        ),
                    ),
            );

        let mut content = v_flex().p_3().gap_3().child(search_row).child(options_row);

        if self.live().is_none() {
            return content.child(self.muted("Connect to a server to search table data."));
        }

        if let Some(err) = &s.error {
            content = content.child(div().text_ui().text_color(self.c(p.err)).child(err.clone()));
        }

        if let Some(pending) = &s.warning {
            content = content.child(self.render_large_table_warning(pending, cx));
        }

        if s.planning {
            content = content.child(self.muted("Listing tables and estimating sizes…"));
        } else if s.running {
            let label = match &s.current_table {
                Some(t) => format!(
                    "Searching {t} ({} of {} tables · {} hits)…",
                    s.done_tables + 1,
                    s.total_tables,
                    s.total_hits
                ),
                None => format!("Searching {} tables…", s.total_tables),
            };
            content = content.child(self.muted(label));
        } else if s.searched {
            let mut summary = format!(
                "{} hits in {} of {} tables.",
                s.total_hits,
                s.groups.iter().filter(|g| !g.hits.is_empty()).count(),
                s.total_tables
            );
            if s.cancelled {
                summary.push_str(" Cancelled.");
            }
            if s.truncated {
                summary.push_str(&format!(" Stopped at {MAX_HITS} hits."));
            }
            if !s.missing.is_empty() {
                summary.push_str(&format!(" Not found: {}.", s.missing.join(", ")));
            }
            content = content.child(self.muted(summary));
        }

        if s.groups.is_empty() && s.searched && !s.running && s.error.is_none() {
            content = content.child(self.muted("No matching rows."));
        } else if !s.groups.is_empty() {
            content = content.child(self.render_search_results(mono, cx));
        }

        content
    }

    fn render_large_table_warning(
        &self,
        pending: &PendingSearch,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = &self.palette;
        let large: Vec<&TablePlan> = pending.tables.iter().filter(|t| t.is_large()).collect();
        let small_count = pending.tables.len().saturating_sub(large.len());

        let mut list = v_flex().gap_0p5();
        for t in large.iter().take(8) {
            let rows_str = t
                .rows
                .map(|r| format!("~{r} rows"))
                .unwrap_or_else(|| "unknown rows".into());
            list = list.child(self.muted(format!(
                "• {} ({}, {rows_str})",
                t.label(),
                fmt_bytes(t.bytes as f64)
            )));
        }
        if large.len() > 8 {
            list = list.child(self.muted(format!("… and {} more large tables.", large.len() - 8)));
        }

        let mut actions = h_flex().gap_2().child(
            self.icon_label_button(
                "ds-warn-all",
                LucideIcon::Play,
                format!("Search all {} tables", pending.tables.len()),
                Btn::Primary,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(p) = this.ws.dba.data_search.warning.take() {
                    this.run_planned_search(p.options, p.tables);
                    cx.notify();
                }
            })),
        );
        if small_count > 0 {
            actions = actions.child(
                self.button(
                    "ds-warn-skip",
                    format!("Skip large ({small_count} tables)"),
                    Btn::Normal,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(p) = this.ws.dba.data_search.warning.take() {
                        let small: Vec<_> =
                            p.tables.into_iter().filter(|t| !t.is_large()).collect();
                        this.run_planned_search(p.options, small);
                        cx.notify();
                    }
                })),
            );
        }
        actions = actions.child(
            self.button("ds-warn-cancel", "Cancel", Btn::Ghost)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ws.dba.data_search.warning = None;
                    cx.notify();
                })),
        );

        v_flex()
            .p_3()
            .gap_2()
            .rounded(zpx(6.))
            .bg(self.ca(p.warn, 0.08))
            .border_1()
            .border_color(self.c(p.warn))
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
                            .child(format!(
                                "{} large {} in scope (estimated >= 1 GiB or 5M rows)",
                                large.len(),
                                if large.len() == 1 { "table" } else { "tables" }
                            )),
                    ),
            )
            .child(self.muted(
                "Each table runs in a read-only transaction with your statement timeout, but scanning large tables can still load the server.",
            ))
            .child(list)
            .child(actions)
    }

    fn render_search_results(
        &self,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = &self.palette;
        let s = &self.ws.dba.data_search;
        let fg_muted = self.c(p.fg_muted);
        let hover = self.hover_bg();

        let mut list = v_flex().gap_2();
        for (g_idx, group) in s.groups.iter().enumerate() {
            let label = group.table.label();
            let collapsed = s.collapsed.contains(&label);
            let toggle_label = label.clone();

            let badge = if let Some(err) = &group.error {
                div()
                    .px_1p5()
                    .rounded(zpx(4.))
                    .text_xs()
                    .bg(self.ca(p.err, 0.16))
                    .text_color(self.c(p.err))
                    .child(format!("error: {err}"))
            } else {
                div()
                    .px_1p5()
                    .rounded(zpx(4.))
                    .text_xs()
                    .bg(self.ca(p.accent, 0.16))
                    .text_color(self.c(p.accent))
                    .child(format!(
                        "{} {}",
                        group.hits.len(),
                        if group.hits.len() == 1 { "row" } else { "rows" }
                    ))
            };

            let header = h_flex()
                .id(("ds-group", g_idx))
                .control(
                    Role::Button,
                    format!("{label}, {} rows found", group.hits.len()),
                )
                .px_2()
                .py_1()
                .gap_2()
                .items_center()
                .cursor_pointer()
                .rounded(zpx(4.))
                .bg(self.c(p.bg1))
                .border_1()
                .border_color(self.c(p.border))
                .hover(move |st| st.bg(hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let set = &mut this.ws.dba.data_search.collapsed;
                    if !set.remove(&toggle_label) {
                        set.insert(toggle_label.clone());
                    }
                    cx.notify();
                }))
                .child(
                    Icon::new(if collapsed {
                        LucideIcon::ChevronRight
                    } else {
                        LucideIcon::ChevronDown
                    })
                    .size(zpx(12.))
                    .text_color(fg_muted),
                )
                .child(
                    div()
                        .font_family(mono.clone())
                        .text_ui()
                        .text_color(self.c(p.fg0))
                        .child(label.clone()),
                )
                .child(badge)
                .child(div().flex_1())
                .child(
                    div()
                        .text_xs()
                        .text_color(fg_muted)
                        .child(fmt_bytes(group.table.bytes as f64)),
                );

            let mut card = v_flex().gap_1().child(header);
            if !collapsed && !group.hits.is_empty() {
                let mut rows_box = v_flex().ml_4().gap_1();
                for (h_idx, hit) in group.hits.iter().enumerate() {
                    let key_text =
                        if !group.table.key.is_empty() && hit.key.len() == group.table.key.len() {
                            group
                                .table
                                .key
                                .iter()
                                .zip(&hit.key)
                                .map(|(k, v)| format!("{k}={v}"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        } else {
                            format!("row #{}", h_idx + 1)
                        };

                    let table_for_open = group.table.clone();
                    let hit_for_open = hit.clone();

                    let mut cols = v_flex().flex_1().min_w_0().gap_0p5();
                    for (col_idx, snippet) in &hit.matches {
                        let col_name = group
                            .table
                            .columns
                            .get(*col_idx)
                            .map(String::as_str)
                            .unwrap_or("?");
                        cols = cols.child(
                            h_flex()
                                .gap_1p5()
                                .min_w_0()
                                .text_xs()
                                .child(
                                    div()
                                        .font_family(mono.clone())
                                        .text_color(self.c(p.accent))
                                        .flex_shrink_0()
                                        .child(format!("{col_name}:")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(mono.clone())
                                        .text_color(self.c(p.fg0))
                                        .child(snippet.replace('\n', " ")),
                                ),
                        );
                    }

                    rows_box = rows_box.child(
                        h_flex()
                            .id(SharedString::from(format!("ds-hit-{g_idx}-{h_idx}")))
                            .control(Role::ListItem, format!("{key_text}, open the row"))
                            .px_2()
                            .py_1()
                            .gap_2()
                            .items_start()
                            .rounded(zpx(4.))
                            .cursor_pointer()
                            .border_1()
                            .border_color(self.c(p.border))
                            .hover(move |st| st.bg(hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(opts) = this.ws.dba.data_search.last_options.clone() {
                                    let sql = open_sql(&table_for_open, &hit_for_open, &opts);
                                    this.open_script_tab(
                                        format!("{}_hit.sql", table_for_open.name),
                                        sql,
                                        window,
                                        cx,
                                    );
                                }
                            }))
                            .child(
                                div()
                                    .w(zpx(160.))
                                    .flex_shrink_0()
                                    .truncate()
                                    .font_family(mono.clone())
                                    .text_xs()
                                    .text_color(fg_muted)
                                    .child(key_text),
                            )
                            .child(cols)
                            .child(
                                Icon::new(LucideIcon::FileCode)
                                    .size(zpx(13.))
                                    .text_color(fg_muted),
                            ),
                    );
                }
                card = card.child(rows_box);
            }
            list = list.child(card);
        }
        list
    }
}
