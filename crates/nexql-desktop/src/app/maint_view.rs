//! The Maintenance and Backup / Restore tabs of the DBA panel, in the
//! dashboard's card style with icon controls.

use crate::access::FollowsFocus as _;
use crate::kit::zpx;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, input::Input, v_flex};
use gpui_kit::{
    Context, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, relative,
};
use nexql_policy::AccessMode;

use super::dba_view::{DbaReply, DbaTab};
use super::ui::Btn;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection};
use crate::commands::primary_held;
use crate::dba::{BackupFormat, MaintenanceOp, PROGRESS_VACUUM_SQL, build_maintenance_sql};

const OPS: [MaintenanceOp; 5] = [
    MaintenanceOp::Vacuum,
    MaintenanceOp::VacuumAnalyze,
    MaintenanceOp::VacuumFull,
    MaintenanceOp::Analyze,
    MaintenanceOp::ReindexTable,
];

fn op_icon(op: MaintenanceOp) -> LucideIcon {
    match op {
        MaintenanceOp::Vacuum => LucideIcon::Brush,
        MaintenanceOp::VacuumAnalyze => LucideIcon::Sparkles,
        MaintenanceOp::VacuumFull => LucideIcon::Maximize2,
        MaintenanceOp::Analyze => LucideIcon::ChartColumn,
        MaintenanceOp::ReindexTable => LucideIcon::ListTree,
    }
}

fn op_tip(op: MaintenanceOp) -> &'static str {
    match op {
        MaintenanceOp::Vacuum => "VACUUM: reclaims dead rows; the table stays usable",
        MaintenanceOp::VacuumAnalyze => {
            "VACUUM ANALYZE: reclaims dead rows and refreshes planner statistics"
        }
        MaintenanceOp::VacuumFull => {
            "VACUUM FULL: rewrites the table to give space back; locks it for the whole run"
        }
        MaintenanceOp::Analyze => "ANALYZE: refreshes planner statistics only",
        MaintenanceOp::ReindexTable => "REINDEX: rebuilds the table's indexes; blocks writes",
    }
}

const FORMATS: [BackupFormat; 4] = [
    BackupFormat::Custom,
    BackupFormat::PlainSql,
    BackupFormat::Directory,
    BackupFormat::Tar,
];

fn format_icon(f: BackupFormat) -> LucideIcon {
    match f {
        BackupFormat::Custom => LucideIcon::Package,
        BackupFormat::PlainSql => LucideIcon::FileCode,
        BackupFormat::Directory => LucideIcon::Folder,
        BackupFormat::Tar => LucideIcon::Archive,
    }
}

fn format_tip(f: BackupFormat) -> &'static str {
    match f {
        BackupFormat::Custom => "Custom (.dump): compressed, restore with pg_restore",
        BackupFormat::PlainSql => "Plain SQL (.sql): a script; restore it with psql",
        BackupFormat::Directory => "Directory: one file per table, can dump in parallel",
        BackupFormat::Tar => "Tar (.tar): an archive pg_restore can read",
    }
}

/// How a log line reads: failed, done, or just information.
pub(super) fn log_tone(line: &str) -> (LucideIcon, Tone) {
    let lower = line.to_ascii_lowercase();
    if lower.contains("fail") || lower.contains("error") || lower.contains("could not") {
        (LucideIcon::CircleX, Tone::Bad)
    } else if lower.contains("needs") || lower.contains("press") || lower.contains("already") {
        (LucideIcon::TriangleAlert, Tone::Warn)
    } else if lower.starts_with("done") || lower.contains("finished") || lower.contains("copied") {
        (LucideIcon::CircleCheck, Tone::Good)
    } else {
        (LucideIcon::Info, Tone::Plain)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tone {
    Good,
    Warn,
    Bad,
    Plain,
}

impl NexqlDesktopApp {
    pub(super) fn tone(&self, tone: Tone) -> Hsla {
        let p = &self.palette;
        self.c(match tone {
            Tone::Good => p.ok,
            Tone::Warn => p.warn,
            Tone::Bad => p.err,
            Tone::Plain => p.fg_muted,
        })
    }

    /// Reads VACUUM progress, unless a read is already running.
    pub(super) fn refresh_vacuum_progress(&mut self) {
        if self.ws.dba.progress_in_flight || self.live().is_none() {
            return;
        }
        self.ws.dba.progress_in_flight = true;
        self.ws.dba.progress_last = Some(Instant::now());
        self.read_on_meta(PROGRESS_VACUUM_SQL, DbaReply::Progress);
    }

    /// Called by the dashboard's ticker: keeps vacuum progress current while
    /// the Maintenance tab is open.
    pub(super) fn maintenance_tick(&mut self, every: u64) {
        if every == 0
            || self.active_rail != RailSection::Dashboard
            || self.ws.dba.tab != DbaTab::Maintenance
            || self.live().is_none()
        {
            return;
        }
        let due =
            self.ws.dba.progress_last.is_none_or(|t| {
                t.elapsed() + Duration::from_millis(300) >= Duration::from_secs(every)
            });
        if due {
            self.refresh_vacuum_progress();
        }
    }

    pub(super) fn render_maintenance(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let mono = cx.theme().mono_font_family.clone();
        let table = self.ws.dba.maint_table_input.read(cx).value().to_string();
        let preview =
            build_maintenance_sql(self.ws.dba.maint_op, &table, self.ws.dba.maint_verbose);

        let mut ops = h_flex().gap_1().flex_wrap();
        for (idx, op) in OPS.into_iter().enumerate() {
            let kind = if self.ws.dba.maint_op == op {
                Btn::Active
            } else {
                Btn::Ghost
            };
            ops = ops.child(
                self.icon_label_button(("maint-op", idx), op_icon(op), op.label(), kind)
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(op_tip(op)).build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ws.dba.maint_op = op;
                        cx.notify();
                    })),
            );
        }

        let selected_table = self
            .ws
            .selected_object
            .as_ref()
            .filter(|o| o.kind.is_relation())
            .map(|o| format!("{}.{}", o.schema, o.name));
        let target = h_flex()
            .gap_1()
            .items_center()
            .child(
                Icon::new(LucideIcon::Table)
                    .size(zpx(14.))
                    .text_color(muted),
            )
            .child(
                div().w(zpx(300.)).child(
                    Input::new(&self.ws.dba.maint_table_input)
                        .aria_label("Table")
                        .small(),
                ),
            )
            .when_some(selected_table, |el, name| {
                el.child(
                    self.icon_button(
                        "maint-use-selected",
                        LucideIcon::Crosshair,
                        "Use the table selected in the sidebar",
                        false,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let name = name.clone();
                        this.ws
                            .dba
                            .maint_table_input
                            .update(cx, |input, cx| input.set_value(name, window, cx));
                        cx.notify();
                    })),
                )
            });

        let read_only = self.ws.access_mode == AccessMode::Read;
        let run = h_flex()
            .gap_2()
            .items_center()
            .child(
                self.icon_label_button(
                    "maint-run-btn",
                    LucideIcon::Play,
                    "Run",
                    if read_only || preview.is_err() {
                        Btn::Disabled
                    } else {
                        Btn::Primary
                    },
                )
                .tooltip({
                    let tip = format!("Run ({}+Enter)", self.mod_name());
                    move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                    }
                })
                .on_click(cx.listener(|this, _, _, cx| this.run_maintenance(cx))),
            )
            .child(
                self.icon_button(
                    "maint-verbose-btn",
                    LucideIcon::ScrollText,
                    "VERBOSE: report progress in Messages",
                    self.ws.dba.maint_verbose,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ws.dba.maint_verbose = !this.ws.dba.maint_verbose;
                    cx.notify();
                })),
            )
            .when(read_only, |el| {
                el.child(self.hint_icon(
                    "maint-read-only",
                    LucideIcon::ShieldAlert,
                    "READ mode: switch to WRITE to run maintenance",
                    self.c(p.warn),
                ))
            });

        let preview_el = match &preview {
            Ok(sql) => div()
                .p_2()
                .rounded(zpx(4.))
                .bg(self.c(p.bg0))
                .border_1()
                .border_color(self.c(p.border))
                .child(self.sql_line(sql, mono))
                .into_any_element(),
            Err(why) => h_flex()
                .gap_2()
                .items_center()
                .text_small()
                .text_color(muted)
                .child(Icon::new(LucideIcon::Info).size(zpx(13.)))
                .child(why.clone())
                .into_any_element(),
        };

        let command = v_flex()
            .gap_2()
            .child(target)
            .child(ops)
            .child(preview_el)
            .child(run);

        v_flex()
            .id("maintenance")
            .p_3()
            .gap_3()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let k = &event.keystroke;
                if k.key == "enter" && primary_held(&k.modifiers, this.mac) && !k.modifiers.shift {
                    this.run_maintenance(cx);
                    cx.stop_propagation();
                }
            }))
            .child(self.card("Run maintenance", command.into_any_element()))
            .child(self.vacuum_progress_card(cx))
    }

    fn vacuum_progress_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let header = h_flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .text_ui()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child("Vacuum progress"),
            )
            .child(self.render_refresh_rate(cx))
            .child(
                self.icon_button(
                    "maint-progress-btn",
                    LucideIcon::RefreshCw,
                    "Check vacuum progress now",
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.refresh_vacuum_progress();
                    cx.notify();
                })),
            );
        let body = match &self.ws.dba.progress {
            None => self.muted("Loading…").into_any_element(),
            Some(rows) if rows.is_empty() => h_flex()
                .gap_2()
                .items_center()
                .child(
                    Icon::new(LucideIcon::CircleCheck)
                        .size(zpx(13.))
                        .text_color(muted),
                )
                .child(self.muted("No vacuum is running."))
                .into_any_element(),
            Some(rows) => {
                let head = |t: &'static str, w: Option<f32>| {
                    let el = div().px_1().text_xs().text_color(muted).child(t);
                    match w {
                        Some(w) => el.w(zpx(w)).flex_shrink_0(),
                        None => el.flex_1(),
                    }
                };
                let mut table = v_flex().child(
                    h_flex()
                        .pb_1()
                        .border_b_1()
                        .border_color(self.c(p.border))
                        .child(head("PID", Some(64.)))
                        .child(head("Table", Some(220.)))
                        .child(head("Phase", Some(200.)))
                        .child(head("Progress", None))
                        .child(head("Index passes", Some(96.)))
                        .child(head("Dead items", Some(96.))),
                );
                for v in rows {
                    let frac = v.fraction();
                    table = table.child(
                        h_flex()
                            .py_1()
                            .items_center()
                            .text_ui()
                            .child(div().w(zpx(64.)).px_1().child(v.pid.to_string()))
                            .child(div().w(zpx(220.)).px_1().truncate().child(v.table.clone()))
                            .child(
                                div()
                                    .w(zpx(200.))
                                    .px_1()
                                    .truncate()
                                    .text_color(self.c(p.accent))
                                    .child(v.phase.clone()),
                            )
                            .child(
                                h_flex()
                                    .flex_1()
                                    .px_1()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .h(zpx(6.))
                                            .rounded(zpx(3.))
                                            .bg(self.c(p.bg2))
                                            .child(
                                                div()
                                                    .h_full()
                                                    .w(relative(frac as f32))
                                                    .rounded(zpx(3.))
                                                    .bg(self.c(p.accent)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .w(zpx(44.))
                                            .text_right()
                                            .text_small()
                                            .child(format!("{:.0}%", frac * 100.)),
                                    ),
                            )
                            .child(
                                div()
                                    .w(zpx(96.))
                                    .px_1()
                                    .text_right()
                                    .child(v.index_passes.to_string()),
                            )
                            .child(
                                div()
                                    .w(zpx(96.))
                                    .px_1()
                                    .text_right()
                                    .child(crate::dashboard::fmt_count(v.dead_items as f64)),
                            ),
                    );
                }
                table.into_any_element()
            }
        };
        v_flex()
            .gap_1p5()
            .p_3()
            .rounded(zpx(6.))
            .bg(self.c(p.bg1))
            .border_1()
            .border_color(self.c(p.border))
            .child(header)
            .child(body)
    }

    pub(super) fn render_backup(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let mut formats = h_flex().gap_1().flex_wrap();
        for (idx, format) in FORMATS.into_iter().enumerate() {
            let kind = if self.ws.dba.backup_format == format {
                Btn::Active
            } else {
                Btn::Ghost
            };
            let label = format.label();
            formats = formats.child(
                self.icon_label_button(("bak-fmt", idx), format_icon(format), label, kind)
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(format_tip(format))
                            .build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ws.dba.backup_format = format;
                        cx.notify();
                    })),
            );
        }
        let admin = self.ws.access_mode == AccessMode::Admin;
        let running = self.ws.dba.tool_running;
        let actions = h_flex()
            .gap_2()
            .items_center()
            .child(
                self.icon_label_button(
                    "bak-dump-btn",
                    if running {
                        LucideIcon::LoaderCircle
                    } else {
                        LucideIcon::Download
                    },
                    if running { "Running" } else { "Back up" },
                    if running { Btn::Disabled } else { Btn::Primary },
                )
                .tooltip(|window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new("Back up with pg_dump")
                        .build(window, cx)
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.run_backup_tool(super::backup_view::BackupAction::Backup, cx)
                })),
            )
            .child(
                self.icon_label_button(
                    "bak-restore-btn",
                    LucideIcon::Upload,
                    if self.ws.dba.restore_armed {
                        "Confirm restore"
                    } else {
                        "Restore"
                    },
                    if running || !admin {
                        Btn::Disabled
                    } else {
                        Btn::Danger
                    },
                )
                .tooltip(|window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(
                        "Restore into this database with pg_restore (ADMIN, press twice)",
                    )
                    .build(window, cx)
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.run_backup_tool(super::backup_view::BackupAction::Restore, cx)
                })),
            )
            .child(self.hint_icon(
                "bak-tools",
                LucideIcon::Info,
                "Uses pg_dump, pg_restore, pg_dumpall and psql from Settings → Connections, \
                 or your PATH. A .sql file is restored with psql.",
                muted,
            ));
        let form = v_flex()
            .gap_2()
            .child(formats)
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        Icon::new(LucideIcon::FolderOpen)
                            .size(zpx(14.))
                            .text_color(muted),
                    )
                    .child(
                        div().w(zpx(520.)).child(
                            Input::new(&self.ws.dba.backup_path_input)
                                .aria_label("File")
                                .small(),
                        ),
                    ),
            )
            .child(actions);

        let mono = cx.theme().mono_font_family.clone();
        let tool_lines: Vec<&String> = self
            .ws
            .dba
            .log
            .iter()
            .filter(|l| {
                l.starts_with("[pg_dump]")
                    || l.starts_with("[pg_restore]")
                    || l.starts_with("[pg_dumpall]")
                    || l.starts_with("[psql]")
                    || l.starts_with("pg_dump")
                    || l.starts_with("pg_restore")
                    || l.contains("/pg_dump ")
                    || l.contains("/pg_restore ")
                    || l.contains("/pg_dumpall ")
                    || l.contains("/psql ")
            })
            .collect();
        let mut output = v_flex()
            .id("bak-output")
            .max_h(zpx(280.))
            .scrolls("bak-output")
            .p_2()
            .rounded(zpx(4.))
            .bg(self.c(p.bg0))
            .border_1()
            .border_color(self.c(p.border))
            .font_family(mono)
            .text_small();
        if tool_lines.is_empty() {
            output = output.child(self.muted("pg_dump and pg_restore output appears here."));
        }
        for line in tool_lines.iter().rev().take(200).rev() {
            let (icon, tone) = log_tone(line);
            output = output.child(
                h_flex()
                    .gap_1p5()
                    .items_start()
                    .child(
                        div()
                            .pt(zpx(2.))
                            .child(Icon::new(icon).size(zpx(12.)).text_color(self.tone(tone))),
                    )
                    .child(div().flex_1().min_w_0().child((*line).clone())),
            );
        }
        v_flex()
            .p_3()
            .gap_3()
            .child(self.card("Backup and restore", form.into_any_element()))
            .child(self.render_backup_extras(cx))
            .child(self.card("Output", output.into_any_element()))
    }
}

#[cfg(test)]
mod tests {
    use super::{Tone, log_tone};

    #[test]
    fn log_lines_get_a_tone() {
        assert_eq!(log_tone("pg_dump finished.").1, Tone::Good);
        assert_eq!(log_tone("Failed: SELECT 1: boom").1, Tone::Bad);
        assert_eq!(log_tone("This needs ADMIN mode.").1, Tone::Warn);
        assert_eq!(log_tone("VACUUM ANALYZE public.t").1, Tone::Plain);
    }
}
