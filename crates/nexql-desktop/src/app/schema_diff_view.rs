//! The Schema Diff tab: a source schema (any saved connection and database)
//! compared with a target schema in the connected database, table by table,
//! with a script that makes the target match. The target is always the
//! connected database, so the script opens in an editor tab already pointed
//! at it and runs with the usual mode, policy and audit log.

use crate::access::{Control as _, Role};
use crate::kit::zpx;
use std::collections::HashSet;
use std::sync::Arc;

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
use nexql_desktop_engine::ActiveQueryRegistry;
use nexql_hub::read_desktop_profile;

use super::dba_view::DbaReply;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, UiEvent};
use crate::kit::Btn;
use crate::profiles::{self, ConnectRequest};
use crate::schema_compare::{Comparison, Part, Presence, Side, parts};

pub(super) struct SchemaDiffState {
    /// The source's saved connection; `None` is the connected one.
    pub source_profile: Option<String>,
    /// Blank: the source profile's own database (or the connected one).
    pub source_database: Entity<InputState>,
    pub source_schema: Entity<InputState>,
    pub target_schema: Entity<InputState>,
    pub running: bool,
    pub result: Option<Result<Comparison, String>>,
    /// Which tables the list shows.
    pub shown: HashSet<Presence>,
    /// Tables whose parts are open.
    pub open: HashSet<String>,
    /// Bumped per compare, so a slow old reply cannot land over a new one.
    pub request: u64,
}

impl SchemaDiffState {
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
            source_schema: input("schema", "public", window, cx),
            target_schema: input("schema", "public", window, cx),
            running: false,
            result: None,
            shown: [
                Presence::Different,
                Presence::SourceOnly,
                Presence::TargetOnly,
            ]
            .into_iter()
            .collect(),
            open: HashSet::new(),
            request: 0,
        }
    }

    pub(super) fn forget_server(&mut self) {
        self.result = None;
        self.open.clear();
        self.running = false;
        self.request += 1;
    }
}

/// What to tell the user when the source connection does not open. The
/// SSH prompts the main connection shows are not offered here: connect to
/// that profile once first.
fn connect_problem(err: profiles::ConnectError) -> String {
    match err {
        profiles::ConnectError::Failed(e) => format!("Source connection: {e}"),
        profiles::ConnectError::UnknownHost { host, .. } => format!(
            "Source connection: the SSH host {host} is not confirmed yet. Connect to that profile once to confirm it."
        ),
        profiles::ConnectError::KeyPassphrase { .. } => {
            "Source connection: its SSH key needs a passphrase. Connect to that profile once to enter it.".into()
        }
    }
}

fn value(input: &Entity<InputState>, cx: &gpui_kit::App) -> String {
    input.read(cx).value().trim().to_string()
}

impl NexqlDesktopApp {
    /// The database the editor is connected to.
    pub(super) fn connected_database(&self) -> Option<String> {
        let name = self.ws.profile.as_ref()?;
        Some(
            self.ws
                .database_override
                .clone()
                .unwrap_or_else(|| self.profile_database(name)),
        )
    }

    /// Reads both schemas and compares them.
    pub(super) fn run_schema_diff(&mut self, cx: &mut Context<Self>) {
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            self.ws
                .dba
                .log("Connect first: the target is the connected database.".into());
            cx.notify();
            return;
        };
        let (Some(active), Some(database)) = (self.ws.profile.clone(), self.connected_database())
        else {
            return;
        };
        let d = &self.ws.dba.diff;
        let source_schema = value(&d.source_schema, cx);
        let target_schema = value(&d.target_schema, cx);
        if source_schema.is_empty() || target_schema.is_empty() {
            self.ws.dba.diff.result = Some(Err("Name a schema on both sides.".into()));
            cx.notify();
            return;
        }
        let source_profile = d.source_profile.clone().unwrap_or_else(|| active.clone());
        let typed = value(&d.source_database, cx);
        let source_database = if !typed.is_empty() {
            typed
        } else if source_profile == active {
            database.clone()
        } else {
            self.profile_database(&source_profile)
        };
        let same_place = source_profile == active && source_database == database;
        if same_place && source_schema == target_schema {
            self.ws.dba.diff.result = Some(Err(
                "Source and target are the same schema. Pick another schema or database.".into(),
            ));
            cx.notify();
            return;
        }
        // Another database or connection gets a session of its own, opened
        // the way the connection itself is, and closed after the read.
        let request = if same_place {
            None
        } else {
            let Some(profile) = self.config.profiles.get(&source_profile).cloned() else {
                self.ws.dba.diff.result = Some(Err(format!(
                    "Connection \"{source_profile}\" was not found."
                )));
                cx.notify();
                return;
            };
            let desktop = match read_desktop_profile(&self.env.config_path, &source_profile) {
                Ok(desktop) => desktop,
                Err(err) => {
                    self.ws.dba.diff.result = Some(Err(format!(
                        "Could not read the settings of \"{source_profile}\": {err}"
                    )));
                    cx.notify();
                    return;
                }
            };
            Some(ConnectRequest {
                name: source_profile.clone(),
                profile,
                desktop,
                confirmed_fingerprints: self.confirmed_fingerprints.clone(),
                ssh_passphrase: self.ssh_passphrases.get(&source_profile).cloned(),
                database: Some(source_database.clone()),
            })
        };
        let source = Side {
            place: format!("{source_profile} / {source_database}"),
            schema: source_schema,
        };
        let target = Side {
            place: format!("{active} / {database}"),
            schema: target_schema,
        };
        let d = &mut self.ws.dba.diff;
        d.running = true;
        d.request += 1;
        let request_id = d.request;
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let result = async {
                let target_snap = meta
                    .schema_snapshot(&target.schema)
                    .await
                    .map_err(|e| format!("Target: {e}"))?;
                let source_snap = match request {
                    None => meta.schema_snapshot(&source.schema).await,
                    Some(request) => {
                        let session =
                            profiles::open_single(request, ActiveQueryRegistry::default())
                                .await
                                .map_err(connect_problem)?;
                        session.schema_snapshot(&source.schema).await
                    }
                }
                .map_err(|e| format!("Source: {e}"))?;
                if source_snap.tables.is_empty() && target_snap.tables.is_empty() {
                    return Err(format!(
                        "Neither {} nor {} has any table.",
                        source.label(),
                        target.label()
                    ));
                }
                Ok(Comparison::new(source, &source_snap, target, &target_snap))
            }
            .await;
            let _ = events.send(UiEvent::Dba {
                workspace,
                reply: DbaReply::SchemaDiff(request_id, Box::new(result)),
            });
        });
        cx.notify();
    }

    pub(super) fn on_schema_diff(&mut self, request: u64, result: Result<Comparison, String>) {
        let d = &mut self.ws.dba.diff;
        if request != d.request {
            return;
        }
        d.running = false;
        d.open.clear();
        // Open the first changed table, so there is something to read.
        if let Ok(c) = &result
            && let Some(first) = c
                .tables
                .iter()
                .find(|t| Comparison::presence(t) == Presence::Different)
        {
            d.open.insert(first.name.clone());
        }
        d.result = Some(result);
    }

    /// Opens the script that makes the target match, in a new tab.
    pub(super) fn open_schema_diff_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(c)) = &self.ws.dba.diff.result else {
            return;
        };
        crate::telemetry::track("feature_used", &[("feature", "schema_diff_script".into())]);
        let sql = c.script();
        self.active_rail = RailSection::Sql;
        self.open_tab(Some("schema_diff.sql".into()), sql, window, cx);
    }

    fn presence_color(&self, p: Presence) -> Hsla {
        let pal = &self.palette;
        match p {
            Presence::Different => self.c(pal.warn),
            Presence::SourceOnly => self.c(pal.ok),
            Presence::TargetOnly => self.c(pal.err),
            Presence::Identical => self.c(pal.fg_muted),
        }
    }

    fn presence_icon(p: Presence) -> LucideIcon {
        match p {
            Presence::Different => LucideIcon::Diff,
            Presence::SourceOnly => LucideIcon::CirclePlus,
            Presence::TargetOnly => LucideIcon::CircleMinus,
            Presence::Identical => LucideIcon::Equal,
        }
    }

    pub(super) fn render_schema_diff(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let d = &self.ws.dba.diff;
        let border = self.c(p.border);
        let active = self.ws.profile.clone().unwrap_or_default();
        let database = self.connected_database().unwrap_or_default();

        // The source's connection: the connected one, or another saved one.
        let mut profiles_row = h_flex().gap_1().flex_wrap();
        let names = super::connect::sorted_profile_names(&self.config);
        for (idx, name) in names.into_iter().enumerate() {
            let on = d.source_profile.as_deref().unwrap_or(&active) == name;
            let label = if name == active {
                format!("{name} (connected)")
            } else {
                name.clone()
            };
            profiles_row = profiles_row.child(
                self.toggle_chip(("diff-profile", idx), label, on)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let d = &mut this.ws.dba.diff;
                        d.source_profile =
                            (Some(&name) != this.ws.profile.as_ref()).then(|| name.clone());
                        cx.notify();
                    })),
            );
        }

        // Schemas of the connected database, to fill either side quickly.
        let mut schemas: Vec<String> = self
            .ws
            .schema_index
            .borrow()
            .objects
            .iter()
            .map(|o| o.schema.clone())
            .collect();
        schemas.sort();
        schemas.dedup();
        let schema_chips =
            |id: &'static str, input: &Entity<InputState>, cx: &mut Context<Self>| {
                let current = input.read(cx).value().trim().to_string();
                let mut row = h_flex().gap_1().flex_wrap();
                for (idx, schema) in schemas.iter().take(12).enumerate() {
                    let (input, text) = (input.clone(), schema.clone());
                    row = row.child(
                        self.toggle_chip((id, idx), schema.clone(), current == *schema)
                            .on_click(cx.listener(move |_, _, window, cx| {
                                input.update(cx, |i, cx| i.set_value(text.clone(), window, cx));
                                cx.notify();
                            })),
                    );
                }
                row
            };
        let same_server = d.source_profile.is_none();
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
        let source_box = side_box("Source", "the reference")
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
                                Input::new(&d.source_database)
                                    .aria_label("Source database")
                                    .small(),
                            ),
                    )
                    .child(
                        v_flex().flex_1().gap_1().child(self.label("SCHEMA")).child(
                            Input::new(&d.source_schema)
                                .aria_label("Source schema")
                                .small(),
                        ),
                    ),
            )
            .when(same_server, |el| {
                el.child(schema_chips("diff-src-schema", &d.source_schema, cx))
            });
        let target_box = side_box("Target", "changed by the script")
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
                v_flex().gap_1().child(self.label("SCHEMA")).child(
                    Input::new(&d.target_schema)
                        .aria_label("Target schema")
                        .small(),
                ),
            )
            .child(schema_chips("diff-tgt-schema", &d.target_schema, cx));

        let ready = matches!(d.result, Some(Ok(_)));
        let actions = v_flex()
            .gap_2()
            .justify_center()
            .child(
                self.icon_label_button(
                    "diff-compare",
                    LucideIcon::GitCompareArrows,
                    if d.running { "Comparing…" } else { "Compare" },
                    Btn::Primary,
                )
                .when(d.running || self.live().is_none(), |el| el.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.ws.dba.diff.running {
                        this.run_schema_diff(cx);
                    }
                })),
            )
            .child(
                self.icon_label_button(
                    "diff-script",
                    LucideIcon::FileCode,
                    "Open script",
                    Btn::Normal,
                )
                .when(!ready, |el| el.opacity(0.5))
                .on_click(
                    cx.listener(|this, _, window, cx| this.open_schema_diff_script(window, cx)),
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

        let body = match &d.result {
            _ if self.live().is_none() => self
                .muted("Connect to a database: it is the target of the comparison.")
                .into_any_element(),
            None => self
                .empty_state(
                    LucideIcon::GitCompareArrows,
                    "Compare two schemas",
                    "Tables, columns, constraints and indexes. The script makes the target match the source; drops stay commented out.",
                )
                .into_any_element(),
            Some(Err(e)) => div()
                .text_ui()
                .text_color(self.c(p.err))
                .child(e.clone())
                .into_any_element(),
            Some(Ok(c)) => self.diff_results(c, cx).into_any_element(),
        };

        v_flex().p_3().gap_3().child(header).child(body)
    }

    fn diff_results(&self, c: &Comparison, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let d = &self.ws.dba.diff;
        let counts = c.counts();
        let mut filters = h_flex().gap_1().items_center();
        for (idx, presence) in Presence::ALL.into_iter().enumerate() {
            let on = d.shown.contains(&presence);
            let color = self.presence_color(presence);
            filters = filters.child(
                self.toggle_chip(
                    ("diff-filter", idx),
                    format!("{} {}", presence.label(), counts[idx]),
                    on,
                )
                .child(
                    Icon::new(Self::presence_icon(presence))
                        .size(zpx(12.))
                        .text_color(color),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let shown = &mut this.ws.dba.diff.shown;
                    if !shown.remove(&presence) {
                        shown.insert(presence);
                    }
                    cx.notify();
                })),
            );
        }
        let summary = h_flex()
            .gap_2()
            .items_center()
            .child(filters)
            .child(div().flex_1())
            .child(self.muted(format!("{} → {}", c.source.label(), c.target.label())));

        let mut list = v_flex()
            .rounded(zpx(8.))
            .border_1()
            .border_color(self.c(p.border))
            .overflow_hidden();
        let mut any = false;
        for (idx, table) in c.tables.iter().enumerate() {
            let presence = Comparison::presence(table);
            if !d.shown.contains(&presence) {
                continue;
            }
            any = true;
            let open = d.open.contains(&table.name);
            let table_parts = parts(table);
            let differing = table_parts
                .iter()
                .filter(|p| p.presence != Presence::Identical)
                .count();
            let note = match presence {
                Presence::Different => format!("{differing} of {} parts differ", table_parts.len()),
                Presence::SourceOnly => "created by the script".to_string(),
                Presence::TargetOnly => "drop left commented out".to_string(),
                Presence::Identical => format!("{} parts", table_parts.len()),
            };
            let name = table.name.clone();
            let hover = self.hover_bg();
            let color = self.presence_color(presence);
            list = list.child(
                h_flex()
                    .id(("diff-table", idx))
                    .control(Role::Button, format!("{name}, {note}"))
                    .px_2()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .text_ui()
                    .cursor_pointer()
                    .when(idx > 0, |el| el.border_t_1().border_color(self.c(p.border)))
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let open = &mut this.ws.dba.diff.open;
                        if !open.remove(&name) {
                            open.insert(name.clone());
                        }
                        cx.notify();
                    }))
                    .child(
                        Icon::new(if open {
                            LucideIcon::ChevronDown
                        } else {
                            LucideIcon::ChevronRight
                        })
                        .size(zpx(12.))
                        .text_color(self.c(p.fg_muted)),
                    )
                    .child(
                        Icon::new(Self::presence_icon(presence))
                            .size(zpx(14.))
                            .text_color(color),
                    )
                    .child(div().w(zpx(260.)).truncate().child(table.name.clone()))
                    .child(
                        div()
                            .px_1p5()
                            .rounded(zpx(4.))
                            .text_xs()
                            .bg(color.opacity(0.15))
                            .text_color(color)
                            .child(presence.label()),
                    )
                    .child(self.muted(note)),
            );
            if open {
                list = list.child(self.diff_parts(idx, &table_parts, cx));
            }
        }
        if !any {
            list = list.child(
                div()
                    .p_3()
                    .child(self.muted("No table matches the filters.")),
            );
        }
        v_flex().gap_2().child(summary).child(list)
    }

    fn diff_parts(&self, table: usize, parts: &[Part], cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let mono = cx.theme().mono_font_family.clone();
        let muted = self.c(p.fg_muted);
        let head = |t: &'static str, w: Option<f32>| {
            let el = div().text_xs().text_color(muted).child(t);
            match w {
                Some(w) => el.w(zpx(w)).flex_shrink_0(),
                None => el.flex_1().min_w_0(),
            }
        };
        let mut rows = v_flex()
            .px_3()
            .py_2()
            .gap_0p5()
            .bg(self.c(p.bg0))
            .border_t_1()
            .border_color(self.c(p.border))
            .child(
                h_flex()
                    .gap_2()
                    .pl(zpx(20.))
                    .child(head("Part", Some(90.)))
                    .child(head("Name", Some(200.)))
                    .child(head("Source", None))
                    .child(head("Target", None)),
            );
        let identical = parts
            .iter()
            .filter(|p| p.presence == Presence::Identical)
            .count();
        for (idx, part) in parts
            .iter()
            .filter(|p| p.presence != Presence::Identical)
            .enumerate()
        {
            let color = self.presence_color(part.presence);
            let side = |text: &Option<String>| {
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono.clone())
                    .text_small()
                    .child(match text {
                        Some(t) => SharedString::from(t.clone()),
                        None => SharedString::from("—"),
                    })
                    .when(text.is_none(), |el| el.text_color(muted))
            };
            rows = rows.child(
                h_flex()
                    .id(SharedString::from(format!("diff-part-{table}-{idx}")))
                    .gap_2()
                    .items_center()
                    .text_ui()
                    .child(
                        Icon::new(Self::presence_icon(part.presence))
                            .size(zpx(12.))
                            .text_color(color),
                    )
                    .child(
                        div()
                            .w(zpx(90.))
                            .flex_shrink_0()
                            .text_color(muted)
                            .child(part.kind),
                    )
                    .child(
                        div()
                            .w(zpx(200.))
                            .flex_shrink_0()
                            .truncate()
                            .child(part.name.clone()),
                    )
                    .child(side(&part.source))
                    .child(side(&part.target)),
            );
        }
        if identical > 0 {
            rows = rows.child(
                div()
                    .pl(zpx(20.))
                    .child(self.muted(format!("{identical} identical parts not shown"))),
            );
        }
        rows
    }
}
