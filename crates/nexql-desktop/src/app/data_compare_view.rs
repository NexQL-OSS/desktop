//! The Data Compare tab: compares the rows of one table or read-only query
//! between two saved connections or databases, matched by primary key (or
//! chosen key columns), streaming both sides in key order with bounded memory.
//! Produces a sync script that opens in an editor tab and is never run by itself.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use nexql_desktop_engine::{PinnedSession, QueryEvent, ensure_read_only};
use nexql_hub::read_desktop_profile;
use nexql_policy::AccessMode;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::dba_view::DbaReply;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, UiEvent};
use crate::cancel::CancelHandle;
use crate::data_compare::{
    CompareSide, DataComparison, DiffKind, DiffRow, MAX_DIFF_ROWS, build_query_copy_sql,
    build_table_copy_sql, run_streaming_compare,
};
use crate::data_sync::sync_script;
use crate::kit::{Btn, zpx};
use crate::profiles::{self, ConnectRequest};
use crate::table_columns::{TableColumn, load_table_layout, parse_table_spec};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CompareMode {
    Table,
    Query,
}

pub(super) struct DataCompareState {
    pub mode: CompareMode,
    /// Source connection; `None` is the currently connected profile.
    pub source_profile: Option<String>,
    pub source_database: Entity<InputState>,
    pub source_table: Entity<InputState>,
    pub target_table: Entity<InputState>,
    pub source_query: Entity<InputState>,
    pub target_query: Entity<InputState>,
    pub key_columns: Entity<InputState>,
    pub running: bool,
    pub progress: Arc<AtomicU64>,
    pub cancel: Option<CancelHandle>,
    pub result: Option<Result<DataComparison, String>>,
    pub shown: HashSet<DiffKind>,
    pub request: u64,
}

impl DataCompareState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<NexqlDesktopApp>) -> Self {
        let input = |placeholder: &'static str,
                     value: &'static str,
                     window: &mut Window,
                     cx: &mut Context<NexqlDesktopApp>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        Self {
            mode: CompareMode::Table,
            source_profile: None,
            source_database: input("same database", "", window, cx),
            source_table: input("schema.table", "public.", window, cx),
            target_table: input("same as source", "", window, cx),
            source_query: input("SELECT id, ... FROM ...", "", window, cx),
            target_query: input("same query as source", "", window, cx),
            key_columns: input("key columns, e.g. id", "id", window, cx),
            running: false,
            progress: Arc::new(AtomicU64::new(0)),
            cancel: None,
            result: None,
            shown: DiffKind::ALL.into_iter().collect(),
            request: 0,
        }
    }

    pub(super) fn forget_server(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.request_cancel();
        }
        self.result = None;
        self.running = false;
        self.request += 1;
    }
}

fn connect_problem(side: &str, err: profiles::ConnectError) -> String {
    match err {
        profiles::ConnectError::Failed(e) => format!("{side} connection: {e}"),
        profiles::ConnectError::UnknownHost { host, .. } => format!(
            "{side} connection: the SSH host {host} is not confirmed yet. Connect to that profile once to confirm it."
        ),
        profiles::ConnectError::KeyPassphrase { .. } => {
            format!(
                "{side} connection: its SSH key needs a passphrase. Connect to that profile once to enter it."
            )
        }
    }
}

fn value(input: &Entity<InputState>, cx: &gpui_kit::App) -> String {
    input.read(cx).value().trim().to_string()
}

/// Probes the column names and PostgreSQL types of a read-only query without
/// transferring any rows (`LIMIT 0`).
async fn probe_query_columns(
    session: &PinnedSession,
    query: &str,
) -> Result<Vec<TableColumn>, String> {
    let trimmed = query.trim().trim_end_matches(';').trim();
    ensure_read_only(trimmed).map_err(|e| format!("Compare query must be read-only: {e}"))?;
    let probe = format!("SELECT * FROM ({trimmed}) AS _nexql_probe LIMIT 0");
    let (tx, mut rx) = mpsc::channel::<QueryEvent>(8);
    let collector = tokio::spawn(async move {
        let mut cols = Vec::new();
        while let Some(ev) = rx.recv().await {
            if let QueryEvent::Columns { schema, .. } = ev {
                cols = schema
                    .into_iter()
                    .map(|c| TableColumn {
                        name: c.name,
                        pg_type: c.pg_type,
                        not_null: false,
                        default: None,
                        pk_position: None,
                        sequence: None,
                    })
                    .collect();
            }
        }
        cols
    });
    session
        .execute_script(Uuid::new_v4(), &probe, AccessMode::Read, tx)
        .await
        .map_err(|e| format!("Could not inspect query columns: {e}"))?;
    let cols = collector
        .await
        .map_err(|e| format!("Column probe failed: {e}"))?;
    if cols.is_empty() {
        return Err("The query returned no columns.".into());
    }
    Ok(cols)
}

impl NexqlDesktopApp {
    pub(super) fn cancel_data_compare(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.ws.dba.data_compare.cancel.take() {
            self.env.runtime.spawn(async move {
                cancel.cancel_server_queries().await;
            });
            self.ws.dba.log("Cancelling data compare…".into());
            cx.notify();
        }
    }

    pub(super) fn run_data_compare(&mut self, cx: &mut Context<Self>) {
        if self.live().is_none() {
            self.ws
                .dba
                .log("Connect first: the target is the connected database.".into());
            cx.notify();
            return;
        }
        let (Some(active), Some(database)) = (self.ws.profile.clone(), self.connected_database())
        else {
            return;
        };
        let dc = &self.ws.dba.data_compare;
        let mode = dc.mode;
        let source_profile = dc.source_profile.clone().unwrap_or_else(|| active.clone());
        let typed_db = value(&dc.source_database, cx);
        let source_database = if !typed_db.is_empty() {
            typed_db
        } else if source_profile == active {
            database.clone()
        } else {
            self.profile_database(&source_profile)
        };

        let source_table_raw = value(&dc.source_table, cx);
        let target_table_raw = value(&dc.target_table, cx);
        let source_query_raw = value(&dc.source_query, cx);
        let target_query_raw = value(&dc.target_query, cx);
        let key_cols_raw = value(&dc.key_columns, cx);

        let build_req = |profile_name: &str, db: &str| -> Result<ConnectRequest, String> {
            let profile = self
                .config
                .profiles
                .get(profile_name)
                .cloned()
                .ok_or_else(|| format!("Connection \"{profile_name}\" was not found."))?;
            let desktop = read_desktop_profile(&self.env.config_path, profile_name)
                .map_err(|e| format!("Could not read settings of \"{profile_name}\": {e}"))?;
            Ok(ConnectRequest {
                name: profile_name.to_string(),
                profile,
                desktop,
                confirmed_fingerprints: self.confirmed_fingerprints.clone(),
                ssh_passphrase: self.ssh_passphrases.get(profile_name).cloned(),
                database: Some(db.to_string()),
            })
        };

        let source_req = match build_req(&source_profile, &source_database) {
            Ok(r) => r,
            Err(e) => {
                self.ws.dba.data_compare.result = Some(Err(e));
                cx.notify();
                return;
            }
        };
        let target_req = match build_req(&active, &database) {
            Ok(r) => r,
            Err(e) => {
                self.ws.dba.data_compare.result = Some(Err(e));
                cx.notify();
                return;
            }
        };

        let cancel = CancelHandle::new();
        let progress = Arc::new(AtomicU64::new(0));
        let dc = &mut self.ws.dba.data_compare;
        dc.running = true;
        dc.progress = Arc::clone(&progress);
        dc.cancel = Some(cancel.clone());
        dc.request += 1;
        let request_id = dc.request;

        let source_label = format!("{source_profile} / {source_database}");
        let target_label = format!("{active} / {database}");
        let (events, workspace) = (self.events.clone(), self.ws.id);

        self.env.runtime.spawn(async move {
            let result = async {
                let left_session = Arc::new(
                    profiles::open_single(source_req, cancel.registry())
                        .await
                        .map_err(|e| connect_problem("Source", e))?,
                );
                let right_session = Arc::new(
                    profiles::open_single(target_req, cancel.registry())
                        .await
                        .map_err(|e| connect_problem("Target", e))?,
                );

                match mode {
                    CompareMode::Table => {
                        let (src_schema, src_tbl) = parse_table_spec(&source_table_raw)?;
                        let (tgt_schema, tgt_tbl) = if target_table_raw.is_empty() {
                            (src_schema.clone(), src_tbl.clone())
                        } else {
                            parse_table_spec(&target_table_raw)?
                        };
                        let left_layout = load_table_layout(&left_session, &src_schema, &src_tbl)
                            .await
                            .map_err(|e| format!("Source: {e}"))?;
                        let right_layout = load_table_layout(&right_session, &tgt_schema, &tgt_tbl)
                            .await
                            .map_err(|e| format!("Target: {e}"))?;

                        if left_layout.primary_key.is_empty() || right_layout.primary_key.is_empty()
                        {
                            return Err(
                                "Both tables must have a primary key to compare rows. Use Query mode to specify custom key columns."
                                    .into(),
                            );
                        }
                        if left_layout.primary_key != right_layout.primary_key {
                            return Err(format!(
                                "Primary keys differ: source has ({}) while target has ({}).",
                                left_layout.primary_key.join(", "),
                                right_layout.primary_key.join(", ")
                            ));
                        }

                        let right_names: HashSet<&str> =
                            right_layout.columns.iter().map(|c| c.name.as_str()).collect();
                        let shared: Vec<TableColumn> = left_layout
                            .columns
                            .iter()
                            .filter(|c| right_names.contains(c.name.as_str()))
                            .cloned()
                            .collect();
                        let key_indices: Vec<usize> = left_layout
                            .primary_key
                            .iter()
                            .map(|pk| {
                                shared
                                    .iter()
                                    .position(|c| c.name == *pk)
                                    .ok_or_else(|| format!("Primary key column \"{pk}\" missing."))
                            })
                            .collect::<Result<_, _>>()?;
                        let key_cols: Vec<TableColumn> =
                            key_indices.iter().map(|&i| shared[i].clone()).collect();

                        let left_sql =
                            build_table_copy_sql(&left_layout.qualified_name(), &shared, &key_cols)?;
                        let right_sql = build_table_copy_sql(
                            &right_layout.qualified_name(),
                            &shared,
                            &key_cols,
                        )?;

                        let source = CompareSide {
                            label: format!("{source_label} · {}", left_layout.qualified_name()),
                            target_table: Some(left_layout.qualified_name()),
                        };
                        let target = CompareSide {
                            label: format!("{target_label} · {}", right_layout.qualified_name()),
                            target_table: Some(right_layout.qualified_name()),
                        };

                        run_streaming_compare(
                            left_session,
                            right_session,
                            source,
                            target,
                            shared,
                            key_indices,
                            left_sql,
                            right_sql,
                            Some(progress),
                            cancel,
                        )
                        .await
                    }
                    CompareMode::Query => {
                        let right_q = if target_query_raw.is_empty() {
                            source_query_raw.clone()
                        } else {
                            target_query_raw.clone()
                        };
                        let left_cols = probe_query_columns(&left_session, &source_query_raw)
                            .await
                            .map_err(|e| format!("Source: {e}"))?;
                        let right_cols = probe_query_columns(&right_session, &right_q)
                            .await
                            .map_err(|e| format!("Target: {e}"))?;
                        let right_names: HashSet<&str> =
                            right_cols.iter().map(|c| c.name.as_str()).collect();
                        let shared: Vec<TableColumn> = left_cols
                            .into_iter()
                            .filter(|c| right_names.contains(c.name.as_str()))
                            .collect();
                        if shared.is_empty() {
                            return Err("The two queries share no column names.".into());
                        }
                        let keys: Vec<String> = key_cols_raw
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        if keys.is_empty() {
                            return Err("Specify at least one key column name.".into());
                        }
                        let key_indices: Vec<usize> = keys
                            .iter()
                            .map(|k| {
                                shared.iter().position(|c| c.name == *k).ok_or_else(|| {
                                    format!("Key column \"{k}\" was not found in both queries.")
                                })
                            })
                            .collect::<Result<_, _>>()?;
                        let key_cols: Vec<TableColumn> =
                            key_indices.iter().map(|&i| shared[i].clone()).collect();

                        let left_sql = build_query_copy_sql(&source_query_raw, &shared, &key_cols)?;
                        let right_sql = build_query_copy_sql(&right_q, &shared, &key_cols)?;

                        let source = CompareSide {
                            label: format!("{source_label} (query)"),
                            target_table: None,
                        };
                        let target = CompareSide {
                            label: format!("{target_label} (query)"),
                            target_table: None,
                        };

                        run_streaming_compare(
                            left_session,
                            right_session,
                            source,
                            target,
                            shared,
                            key_indices,
                            left_sql,
                            right_sql,
                            Some(progress),
                            cancel,
                        )
                        .await
                    }
                }
            }
            .await;

            let _ = events.send(UiEvent::Dba {
                workspace,
                reply: DbaReply::DataCompare(request_id, Box::new(result)),
            });
        });
        cx.notify();
    }

    pub(super) fn on_data_compare(&mut self, request: u64, result: Result<DataComparison, String>) {
        let dc = &mut self.ws.dba.data_compare;
        if request != dc.request {
            return;
        }
        dc.running = false;
        dc.cancel = None;
        dc.result = Some(result);
    }

    /// Opens the generated sync script in a new SQL editor tab (never runs it).
    pub(super) fn open_data_sync_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(c)) = &self.ws.dba.data_compare.result else {
            return;
        };
        let sql = sync_script(c);
        self.active_rail = RailSection::Sql;
        self.open_tab(Some("data_sync.sql".into()), sql, window, cx);
    }

    fn diff_kind_color(&self, k: DiffKind) -> Hsla {
        let pal = &self.palette;
        match k {
            DiffKind::Changed => self.c(pal.warn),
            DiffKind::OnlyLeft => self.c(pal.ok),
            DiffKind::OnlyRight => self.c(pal.err),
        }
    }

    pub(super) fn render_data_compare(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let dc = &self.ws.dba.data_compare;
        let border = self.c(p.border);
        let active = self.ws.profile.clone().unwrap_or_default();
        let database = self.connected_database().unwrap_or_default();

        let mode_row = h_flex()
            .gap_1()
            .items_center()
            .child(self.label("COMPARE"))
            .child(
                self.toggle_chip("dc-mode-table", "Table", dc.mode == CompareMode::Table)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ws.dba.data_compare.mode = CompareMode::Table;
                        cx.notify();
                    })),
            )
            .child(
                self.toggle_chip("dc-mode-query", "Query", dc.mode == CompareMode::Query)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ws.dba.data_compare.mode = CompareMode::Query;
                        cx.notify();
                    })),
            );

        let mut profiles_row = h_flex().gap_1().flex_wrap();
        for (idx, name) in super::connect::sorted_profile_names(&self.config)
            .into_iter()
            .enumerate()
        {
            let on = dc.source_profile.as_deref().unwrap_or(&active) == name;
            let label = if name == active {
                format!("{name} (connected)")
            } else {
                name.clone()
            };
            profiles_row = profiles_row.child(
                self.toggle_chip(("dc-profile", idx), label, on)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ws.dba.data_compare.source_profile =
                            (Some(&name) != this.ws.profile.as_ref()).then(|| name.clone());
                        cx.notify();
                    })),
            );
        }

        let side_box = |title: &'static str, hint: &'static str| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .p_3()
                .rounded(zpx(8.))
                .border_1()
                .border_color(border)
                .bg(self.c(p.bg1))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .text_ui()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(self.muted(hint)),
                )
        };

        let source_box = side_box("Source (left)", "the reference")
            .child(self.label("CONNECTION"))
            .child(profiles_row)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_1()
                            .child(self.label("DATABASE"))
                            .child(
                                Input::new(&dc.source_database)
                                    .aria_label("Source database")
                                    .small(),
                            ),
                    )
                    .when(dc.mode == CompareMode::Table, |el| {
                        el.child(
                            v_flex().flex_1().gap_1().child(self.label("TABLE")).child(
                                Input::new(&dc.source_table)
                                    .aria_label("Source table")
                                    .small(),
                            ),
                        )
                    }),
            )
            .when(dc.mode == CompareMode::Query, |el| {
                el.child(
                    v_flex().gap_1().child(self.label("READ-ONLY QUERY")).child(
                        Input::new(&dc.source_query)
                            .aria_label("Source query")
                            .small(),
                    ),
                )
                .child(
                    v_flex().gap_1().child(self.label("KEY COLUMN(S)")).child(
                        Input::new(&dc.key_columns)
                            .aria_label("Key columns")
                            .small(),
                    ),
                )
            });

        let target_box = side_box("Target (right)", "updated by the sync script")
            .child(self.label("CONNECTION"))
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .text_ui()
                    .child(Icon::new(LucideIcon::Database).size(zpx(13.)))
                    .child(format!("{active} / {database}")),
            )
            .when(dc.mode == CompareMode::Table, |el| {
                el.child(
                    v_flex().gap_1().child(self.label("TABLE")).child(
                        Input::new(&dc.target_table)
                            .aria_label("Target table")
                            .small(),
                    ),
                )
            })
            .when(dc.mode == CompareMode::Query, |el| {
                el.child(
                    v_flex().gap_1().child(self.label("READ-ONLY QUERY")).child(
                        Input::new(&dc.target_query)
                            .aria_label("Target query")
                            .small(),
                    ),
                )
            });

        let ready = matches!(dc.result, Some(Ok(_)));
        let rows_seen = dc.progress.load(Ordering::Relaxed);
        let actions = v_flex()
            .gap_2()
            .justify_center()
            .child(
                self.icon_label_button(
                    "dc-run",
                    LucideIcon::GitCompareArrows,
                    if dc.running {
                        format!("Comparing ({rows_seen})…")
                    } else {
                        "Compare".into()
                    },
                    Btn::Primary,
                )
                .when(dc.running || self.live().is_none(), |el| el.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.ws.dba.data_compare.running {
                        this.run_data_compare(cx);
                    }
                })),
            )
            .when(dc.running, |el| {
                el.child(
                    self.icon_label_button("dc-cancel", LucideIcon::Square, "Cancel", Btn::Normal)
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_data_compare(cx))),
                )
            })
            .child(
                self.icon_label_button(
                    "dc-script",
                    LucideIcon::FileCode,
                    "Open sync script",
                    Btn::Normal,
                )
                .when(!ready, |el| el.opacity(0.5))
                .on_click(
                    cx.listener(|this, _, window, cx| this.open_data_sync_script(window, cx)),
                ),
            );

        let header = h_flex()
            .gap_3()
            .items_stretch()
            .child(source_box)
            .child(
                div().flex().items_center().child(
                    Icon::new(LucideIcon::MoveRight)
                        .size(zpx(18.))
                        .text_color(self.c(p.fg_muted)),
                ),
            )
            .child(target_box)
            .child(actions);

        let body = match &dc.result {
            _ if self.live().is_none() => self
                .muted("Connect to a database: it is the target of the comparison.")
                .into_any_element(),
            None => self
                .empty_state(
                    LucideIcon::GitCompareArrows,
                    "Compare table or query rows",
                    "Streams both sides in primary-key order with COLLATE \"C\" and canonical formatting. Produces a reviewable sync script that never runs by itself.",
                )
                .into_any_element(),
            Some(Err(e)) => div()
                .text_ui()
                .text_color(self.c(p.err))
                .child(e.clone())
                .into_any_element(),
            Some(Ok(c)) => self.render_data_compare_results(c, cx).into_any_element(),
        };

        v_flex()
            .p_3()
            .gap_3()
            .child(mode_row)
            .child(header)
            .child(body)
    }

    fn render_data_compare_results(
        &self,
        c: &DataComparison,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = &self.palette;
        let dc = &self.ws.dba.data_compare;
        let mono = cx.theme().mono_font_family.clone();
        let muted = self.c(p.fg_muted);

        let mut filters = h_flex().gap_1().items_center();
        for (idx, kind) in DiffKind::ALL.into_iter().enumerate() {
            let on = dc.shown.contains(&kind);
            let color = self.diff_kind_color(kind);
            filters = filters.child(
                self.toggle_chip(
                    ("dc-filter", idx),
                    format!("{} {}", kind.label(), c.count(kind)),
                    on,
                )
                .text_color(color)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let shown = &mut this.ws.dba.data_compare.shown;
                    if !shown.remove(&kind) {
                        shown.insert(kind);
                    }
                    cx.notify();
                })),
            );
        }

        let summary = h_flex()
            .gap_2()
            .items_center()
            .child(filters)
            .child(self.muted(format!("Identical: {}", c.identical)))
            .child(div().flex_1())
            .child(self.muted(format!(
                "Source {} rows · Target {} rows",
                c.left_total, c.right_total
            )));

        let cap_banner = c.capped.then(|| {
            div()
                .px_3()
                .py_1()
                .rounded(zpx(6.))
                .bg(self.c(p.warn).opacity(0.15))
                .text_small()
                .text_color(self.c(p.warn))
                .child(format!(
                    "Showing the first {MAX_DIFF_ROWS} differing rows of {} total differences.",
                    c.total_diffs()
                ))
        });

        let mut list = v_flex()
            .rounded(zpx(8.))
            .border_1()
            .border_color(self.c(p.border))
            .overflow_hidden();

        let mut any = false;
        for (idx, row) in c.rows.iter().enumerate() {
            let kind = row.kind();
            if !dc.shown.contains(&kind) {
                continue;
            }
            any = true;
            let color = self.diff_kind_color(kind);
            let key_text: String = c
                .key_indices
                .iter()
                .enumerate()
                .map(|(k_pos, &col_idx)| {
                    let val = row
                        .key()
                        .get(k_pos)
                        .and_then(|v| v.as_deref())
                        .unwrap_or("NULL");
                    format!("{}={val}", c.columns[col_idx].name)
                })
                .collect::<Vec<_>>()
                .join(", ");

            let detail = match row {
                DiffRow::OnlyLeft { values, .. } | DiffRow::OnlyRight { values, .. } => c
                    .columns
                    .iter()
                    .enumerate()
                    .take(6)
                    .map(|(i, col)| {
                        let v = values.get(i).and_then(|v| v.as_deref()).unwrap_or("NULL");
                        format!("{}={v}", col.name)
                    })
                    .collect::<Vec<_>>()
                    .join(" · "),
                DiffRow::Changed {
                    left,
                    right,
                    changed_cols,
                    ..
                } => changed_cols
                    .iter()
                    .take(5)
                    .map(|&i| {
                        let lv = left.get(i).and_then(|v| v.as_deref()).unwrap_or("NULL");
                        let rv = right.get(i).and_then(|v| v.as_deref()).unwrap_or("NULL");
                        format!("{}: {rv} → {lv}", c.columns[i].name)
                    })
                    .collect::<Vec<_>>()
                    .join(" · "),
            };

            list = list.child(
                h_flex()
                    .id(("dc-row", idx))
                    .px_2()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .text_small()
                    .when(idx > 0, |el| el.border_t_1().border_color(self.c(p.border)))
                    .child(
                        div()
                            .px_1p5()
                            .rounded(zpx(4.))
                            .text_xs()
                            .bg(color.opacity(0.15))
                            .text_color(color)
                            .child(kind.label()),
                    )
                    .child(
                        div()
                            .w(zpx(180.))
                            .flex_shrink_0()
                            .truncate()
                            .font_family(mono.clone())
                            .child(SharedString::from(key_text)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_color(muted)
                            .child(SharedString::from(detail)),
                    ),
            );
        }

        if !any {
            list = list.child(div().p_3().child(self.muted(if c.rows.is_empty() {
                "Both sides are identical."
            } else {
                "No rows match the active filters."
            })));
        }

        v_flex()
            .gap_2()
            .child(summary)
            .children(cap_banner)
            .child(list)
    }
}
