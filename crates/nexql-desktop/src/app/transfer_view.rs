//! The Transfer tab: copies a table's rows from any saved connection or
//! database into a table on the connected database, streaming `COPY TO` into
//! `COPY FROM` in one target transaction with progress, cancellation, access
//! mode & ceiling enforcement, audit logging, optional `TRUNCATE`, and
//! post-transfer sequence reminders.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use nexql_hub::read_desktop_profile;
use nexql_policy::AccessMode;

use super::dba_view::DbaReply;
use super::query::audit;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, UiEvent};
use crate::cancel::CancelHandle;
use crate::kit::{Btn, zpx};
use crate::profiles::{self, ConnectRequest};
use crate::table_columns::{load_table_layout, parse_table_spec};
use crate::transfer::{
    TransferOutcome, build_transfer_plan, check_target_write_allowed, run_streaming_transfer,
};

pub(super) struct TransferState {
    /// Source connection; `None` is the currently connected profile.
    pub source_profile: Option<String>,
    pub source_database: Entity<InputState>,
    pub source_table: Entity<InputState>,
    pub target_table: Entity<InputState>,
    pub truncate_first: bool,
    pub running: bool,
    pub progress: Arc<AtomicU64>,
    pub cancel: Option<CancelHandle>,
    pub result: Option<Result<TransferOutcome, String>>,
    pub request: u64,
}

impl TransferState {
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
            source_profile: None,
            source_database: input("same database", "", window, cx),
            source_table: input("schema.table", "public.", window, cx),
            target_table: input("same as source", "", window, cx),
            truncate_first: false,
            running: false,
            progress: Arc::new(AtomicU64::new(0)),
            cancel: None,
            result: None,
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

impl NexqlDesktopApp {
    pub(super) fn cancel_transfer(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.ws.dba.transfer.cancel.take() {
            self.env.runtime.spawn(async move {
                cancel.cancel_server_queries().await;
            });
            self.ws.dba.log("Cancelling transfer…".into());
            cx.notify();
        }
    }

    pub(super) fn run_transfer(&mut self, cx: &mut Context<Self>) {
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

        // Safety: target must be in WRITE (or ADMIN) mode and allowed by its profile ceiling.
        let target_profile_cfg = self.config.profiles.get(&active).cloned();
        let ceiling_str = target_profile_cfg
            .as_ref()
            .and_then(|p| p.access_mode.as_deref());
        if self.ws.access_mode == AccessMode::Read {
            self.ws
                .dba
                .log("Switch from READ to WRITE before transferring.".into());
            self.offer_mode(
                AccessMode::Write,
                "Transferring rows needs WRITE mode on the target.",
                None,
                cx,
            );
            cx.notify();
            return;
        }
        if let Err(why) = check_target_write_allowed(self.ws.access_mode, ceiling_str, &active) {
            self.ws.dba.transfer.result = Some(Err(why));
            cx.notify();
            return;
        }

        let t = &self.ws.dba.transfer;
        let source_profile = t.source_profile.clone().unwrap_or_else(|| active.clone());
        let typed_db = value(&t.source_database, cx);
        let source_database = if !typed_db.is_empty() {
            typed_db
        } else if source_profile == active {
            database.clone()
        } else {
            self.profile_database(&source_profile)
        };
        let source_table_raw = value(&t.source_table, cx);
        let target_table_raw = value(&t.target_table, cx);
        let truncate_first = t.truncate_first;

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
                self.ws.dba.transfer.result = Some(Err(e));
                cx.notify();
                return;
            }
        };
        let target_req = match build_req(&active, &database) {
            Ok(r) => r,
            Err(e) => {
                self.ws.dba.transfer.result = Some(Err(e));
                cx.notify();
                return;
            }
        };

        let cancel = CancelHandle::new();
        let progress = Arc::new(AtomicU64::new(0));
        let t = &mut self.ws.dba.transfer;
        t.running = true;
        t.progress = Arc::clone(&progress);
        t.cancel = Some(cancel.clone());
        t.request += 1;
        let request_id = t.request;

        let mode = self.ws.access_mode;
        let (events, workspace, store) = (
            self.events.clone(),
            self.ws.id,
            Arc::clone(&self.env.state_store),
        );
        self.ws.dba.log(format!(
            "Transferring from {source_profile}/{source_database} into {active}/{database}…"
        ));

        self.env.runtime.spawn(async move {
            let result = async {
                let (src_schema, src_tbl) = parse_table_spec(&source_table_raw)?;
                let (tgt_schema, tgt_tbl) = if target_table_raw.is_empty() {
                    (src_schema.clone(), src_tbl.clone())
                } else {
                    parse_table_spec(&target_table_raw)?
                };
                let source_session = Arc::new(
                    profiles::open_single(source_req, cancel.registry())
                        .await
                        .map_err(|e| connect_problem("Source", e))?,
                );
                let target_session = Arc::new(
                    profiles::open_single(target_req, cancel.registry())
                        .await
                        .map_err(|e| connect_problem("Target", e))?,
                );
                let source_layout = load_table_layout(&source_session, &src_schema, &src_tbl)
                    .await
                    .map_err(|e| format!("Source: {e}"))?;
                let target_layout = load_table_layout(&target_session, &tgt_schema, &tgt_tbl)
                    .await
                    .map_err(|e| format!("Target: {e}"))?;

                let plan = build_transfer_plan(&source_layout, &target_layout, truncate_first)?;
                let outcome = run_streaming_transfer(
                    source_session,
                    target_session,
                    plan,
                    &target_layout,
                    progress,
                    cancel,
                )
                .await?;
                let _ = audit(
                    &store,
                    &active,
                    &database,
                    mode,
                    "transfer_table",
                    &outcome.audit_sql,
                );
                Ok(outcome)
            }
            .await;

            let _ = events.send(UiEvent::Dba {
                workspace,
                reply: DbaReply::Transfer(request_id, Box::new(result)),
            });
        });
        cx.notify();
    }

    pub(super) fn on_transfer(&mut self, request: u64, result: Result<TransferOutcome, String>) {
        if request != self.ws.dba.transfer.request {
            return;
        }
        self.ws.dba.transfer.running = false;
        self.ws.dba.transfer.cancel = None;
        let msg = match &result {
            Ok(out) => format!("Transferred {} row(s).", out.rows_copied),
            Err(why) => format!("Transfer failed: {why}"),
        };
        self.ws.dba.transfer.result = Some(result);
        self.ws.dba.log(msg);
    }

    pub(super) fn open_transfer_sequence_sql(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Ok(out)) = &self.ws.dba.transfer.result else {
            return;
        };
        let Some(ref rem) = out.sequence_reminder else {
            return;
        };
        self.active_rail = RailSection::Sql;
        self.open_tab(
            Some("advance_sequences.sql".into()),
            format!("-- {rem}\n"),
            window,
            cx,
        );
    }

    pub(super) fn render_transfer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let t = &self.ws.dba.transfer;
        let border = self.c(p.border);
        let active = self.ws.profile.clone().unwrap_or_default();
        let database = self.connected_database().unwrap_or_default();

        let mut profiles_row = h_flex().gap_1().flex_wrap();
        for (idx, name) in super::connect::sorted_profile_names(&self.config)
            .into_iter()
            .enumerate()
        {
            let on = t.source_profile.as_deref().unwrap_or(&active) == name;
            let label = if name == active {
                format!("{name} (connected)")
            } else {
                name.clone()
            };
            profiles_row = profiles_row.child(
                self.toggle_chip(("tr-profile", idx), label, on)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ws.dba.transfer.source_profile =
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

        let source_box = side_box("Source", "read-only transaction")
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
                                Input::new(&t.source_database)
                                    .aria_label("Source database")
                                    .small(),
                            ),
                    )
                    .child(
                        v_flex().flex_1().gap_1().child(self.label("TABLE")).child(
                            Input::new(&t.source_table)
                                .aria_label("Source table")
                                .small(),
                        ),
                    ),
            );

        let target_box = side_box("Target", "single WRITE transaction")
            .child(self.label("CONNECTION"))
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .text_ui()
                    .child(Icon::new(LucideIcon::Database).size(zpx(13.)))
                    .child(format!("{active} / {database}")),
            )
            .child(
                v_flex().gap_1().child(self.label("TABLE")).child(
                    Input::new(&t.target_table)
                        .aria_label("Target table")
                        .small(),
                ),
            )
            .child(
                self.toggle_chip("tr-truncate", "Truncate target first", t.truncate_first)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ws.dba.transfer.truncate_first ^= true;
                        cx.notify();
                    })),
            );

        let rows_seen = t.progress.load(Ordering::Relaxed);
        let read_only = self.ws.access_mode == AccessMode::Read;
        let actions = v_flex()
            .gap_2()
            .justify_center()
            .child(
                self.icon_label_button(
                    "tr-run",
                    LucideIcon::Play,
                    if t.running {
                        format!("Transferring ({rows_seen})…")
                    } else {
                        "Transfer".into()
                    },
                    Btn::Primary,
                )
                .when(t.running || self.live().is_none(), |el| el.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.ws.dba.transfer.running {
                        this.run_transfer(cx);
                    }
                })),
            )
            .when(t.running, |el| {
                el.child(
                    self.icon_label_button("tr-cancel", LucideIcon::Square, "Cancel", Btn::Normal)
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_transfer(cx))),
                )
            });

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

        let warn_banner = t.truncate_first.then(|| {
            h_flex()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(zpx(6.))
                .bg(self.c(p.warn).opacity(0.15))
                .text_small()
                .text_color(self.c(p.warn))
                .child(Icon::new(LucideIcon::ShieldAlert).size(zpx(14.)))
                .child("Warning: TRUNCATE TABLE will delete all existing rows in the target table before copying (rolled back if COPY fails).")
        });

        let ro_banner = (read_only && self.live().is_some()).then(|| {
            div()
                .px_3()
                .py_1p5()
                .rounded(zpx(6.))
                .bg(self.c(p.accent).opacity(0.12))
                .text_small()
                .child("Target is in READ mode. Switch to WRITE mode to run a transfer.")
        });

        let body = match &t.result {
            _ if self.live().is_none() => self
                .muted("Connect to a database: it is the target of the transfer.")
                .into_any_element(),
            None => self
                .empty_state(
                    LucideIcon::ArrowLeftRight,
                    "Transfer table rows",
                    "Streams COPY TO STDOUT from the source (read-only) into COPY FROM STDIN on the target in a single atomic transaction.",
                )
                .into_any_element(),
            Some(Err(e)) => div()
                .text_ui()
                .text_color(self.c(p.err))
                .child(e.clone())
                .into_any_element(),
            Some(Ok(out)) => {
                let mut box_el = v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(zpx(8.))
                    .border_1()
                    .border_color(border)
                    .bg(self.c(p.bg1))
                    .child(
                        div()
                            .text_ui()
                            .text_color(self.c(p.ok))
                            .child(format!(
                                "Transferred {} row(s){}.",
                                out.rows_copied,
                                if out.truncated {
                                    " (target was truncated first)"
                                } else {
                                    ""
                                }
                            )),
                    );
                if let Some(ref rem) = out.sequence_reminder {
                    box_el = box_el
                        .child(
                            div()
                                .p_2()
                                .rounded(zpx(6.))
                                .bg(self.c(p.warn).opacity(0.12))
                                .text_small()
                                .text_color(self.c(p.warn))
                                .child(rem.clone()),
                        )
                        .child(
                            h_flex().child(
                                self.icon_label_button(
                                    "tr-open-seq",
                                    LucideIcon::FileCode,
                                    "Open setval SQL in editor",
                                    Btn::Normal,
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_transfer_sequence_sql(window, cx);
                                })),
                            ),
                        );
                }
                box_el.into_any_element()
            }
        };

        v_flex()
            .p_3()
            .gap_3()
            .child(header)
            .children(warn_banner)
            .children(ro_banner)
            .child(body)
    }
}
