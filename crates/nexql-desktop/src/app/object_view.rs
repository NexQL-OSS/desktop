//! The Object tab of the results panel: the selected table, view, sequence
//! or function, with its actions as icons and keys, its columns as a table,
//! and its definition coloured.

use crate::access::{Control as _, Role};
use crate::kit::zpx;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use nexql_desktop_engine::ObjectKind;

use super::chat_links::Part;
use super::ddl_dialog::DialogKind;
use super::dep_trail::{Crumb, TrailEntry};
use super::explorer::object_crumb;
use super::ui::Btn;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection};
use crate::scripts::ChildKind;

/// Something the Object tab can do with the selected object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ObjectAction {
    Preview,
    Filter,
    Definition,
    Export,
    Import,
    AlterTable,
    CreateIndex,
    AlterSequence,
}

impl ObjectAction {
    const ALL: [Self; 8] = [
        Self::Preview,
        Self::Filter,
        Self::Definition,
        Self::Export,
        Self::Import,
        Self::AlterTable,
        Self::CreateIndex,
        Self::AlterSequence,
    ];

    fn icon(self) -> LucideIcon {
        match self {
            Self::Preview => LucideIcon::Eye,
            Self::Filter => LucideIcon::Funnel,
            Self::Definition => LucideIcon::FileCode,
            Self::Export => LucideIcon::Download,
            Self::Import => LucideIcon::Upload,
            Self::AlterTable | Self::AlterSequence => LucideIcon::Pencil,
            Self::CreateIndex => LucideIcon::ListTree,
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Self::Preview => "Preview rows (P)",
            Self::Filter => "View filtered rows (F)",
            Self::Definition => "Open the definition in the editor (D)",
            Self::Export => "Export data (E)",
            Self::Import => "Import data (I)",
            Self::AlterTable => "Alter table (A)",
            Self::CreateIndex => "Create an index (N)",
            Self::AlterSequence => "Alter sequence (A)",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Preview => "object-preview-btn",
            Self::Filter => "object-filter-btn",
            Self::Definition => "object-definition-btn",
            Self::Export => "object-export-btn",
            Self::Import => "object-import-btn",
            Self::AlterTable => "object-alter-btn",
            Self::CreateIndex => "object-index-btn",
            Self::AlterSequence => "object-alter-seq-btn",
        }
    }

    /// Whether it applies to `kind`; `has_definition` when the server gave
    /// one.
    pub(super) fn applies(self, kind: ObjectKind, has_definition: bool) -> bool {
        let table = matches!(kind, ObjectKind::Table | ObjectKind::PartitionedTable);
        match self {
            Self::Preview | Self::Filter => kind.is_relation() && kind != ObjectKind::Sequence,
            Self::Definition => has_definition,
            Self::Export | Self::Import | Self::AlterTable | Self::CreateIndex => table,
            Self::AlterSequence => kind == ObjectKind::Sequence,
        }
    }

    pub(super) fn from_key(key: &str, kind: ObjectKind) -> Option<Self> {
        Some(match key {
            "p" => Self::Preview,
            "f" => Self::Filter,
            "d" => Self::Definition,
            "e" => Self::Export,
            "i" => Self::Import,
            "a" if kind == ObjectKind::Sequence => Self::AlterSequence,
            "a" => Self::AlterTable,
            "n" => Self::CreateIndex,
            _ => return None,
        })
    }
}

/// A transitive row's full chain, `root › name (cols) › target`, or `None`
/// when the row has no path.
pub(super) fn dependency_path_text(
    d: &nexql_desktop_engine::catalog::Dependency,
) -> Option<String> {
    let text = d
        .path
        .iter()
        .map(|step| {
            let (_, short) = super::dep_trail::split_identity(&step.identity);
            if step.columns.is_empty() {
                short
            } else {
                format!("{short} ({})", step.columns.join(", "))
            }
        })
        .collect::<Vec<_>>()
        .join(" › ");
    (!text.is_empty()).then_some(text)
}

impl NexqlDesktopApp {
    fn object_definition(&self) -> Option<String> {
        self.ws.object_detail.as_ref()?.definition.clone()
    }

    /// Does `action` for the selected object; false if it does not apply.
    pub(super) fn object_action(
        &mut self,
        action: ObjectAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(object) = self.ws.selected_object.clone() else {
            return false;
        };
        let definition = self.object_definition();
        if !action.applies(object.kind, definition.is_some()) {
            return false;
        }
        match action {
            ObjectAction::Preview => self.preview_rows(&object, window, cx),
            ObjectAction::Filter => self.open_filter_dialog(object, window, cx),
            ObjectAction::Definition => {
                let sql = definition.unwrap_or_default();
                self.open_tab(Some(format!("{}.sql", object.name)), sql, window, cx);
                self.active_rail = RailSection::Sql;
            }
            ObjectAction::Export => self.open_copy_dialog(object, false, window, cx),
            ObjectAction::Import => self.open_copy_dialog(object, true, window, cx),
            ObjectAction::AlterTable => self.open_ddl_dialog(
                DialogKind::AlterTable,
                &object.schema,
                &object.name,
                window,
                cx,
            ),
            ObjectAction::CreateIndex => self.open_ddl_dialog(
                DialogKind::CreateIndex,
                &object.schema,
                &object.name,
                window,
                cx,
            ),
            ObjectAction::AlterSequence => self.open_ddl_dialog(
                DialogKind::AlterSequence,
                &object.schema,
                &object.name,
                window,
                cx,
            ),
        }
        cx.notify();
        true
    }

    pub(super) fn render_object_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(object) = &self.ws.selected_object else {
            if let Some(focus) = &self.ws.named_focus {
                return v_flex()
                    .size_full()
                    .child(self.render_named_card(focus, cx));
            }
            return v_flex().size_full().child(self.empty_state(
                LucideIcon::Table,
                "Nothing selected",
                "Select a table, view or function in the sidebar.",
            ));
        };
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let mono = cx.theme().mono_font_family.clone();
        let definition = self.object_definition();
        let info = self.ws.object_detail.as_ref().and_then(|d| d.info.as_ref());
        let (kind_icon, kind_color) = self.kind_icon(object.kind);

        // Name, kind and counts.
        let mut header = h_flex()
            .gap_2()
            .flex_wrap()
            .items_center()
            .child(Icon::new(kind_icon).size(zpx(16.)).text_color(kind_color))
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(format!("{}.{}", object.schema, object.name)),
            )
            .child(self.muted(object.kind.label()));
        if let Some(rows) = object.row_estimate {
            header = header.child(self.icon_chip(
                "object-rows",
                LucideIcon::Rows3,
                crate::dashboard::fmt_count(rows as f64),
                "Estimated rows (from the planner's statistics)",
                muted,
            ));
        }
        if let Some(info) = info {
            header = header.child(self.icon_chip(
                "object-cols",
                LucideIcon::Columns3,
                info.columns.len().to_string(),
                "Columns",
                muted,
            ));
            if !info.indexes.is_empty() {
                header = header.child(self.icon_chip(
                    "object-indexes",
                    LucideIcon::ListTree,
                    info.indexes.len().to_string(),
                    "Indexes",
                    muted,
                ));
            }
        }

        let mut tools = h_flex().gap_0p5().items_center();
        for action in ObjectAction::ALL {
            if !action.applies(object.kind, definition.is_some()) {
                continue;
            }
            tools = tools.child(
                self.icon_button(action.id(), action.icon(), action.tip(), false)
                    .debug_selector(move || action.id().into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.object_action(action, window, cx);
                    })),
            );
        }

        let mut panel = v_flex().p_3().gap_3().child(
            h_flex()
                .gap_3()
                .items_center()
                .child(header.flex_1())
                .child(tools),
        );

        match &self.ws.object_detail {
            None => panel = panel.child(self.muted("Loading…")),
            Some(detail) => {
                if let Some(error) = &detail.error {
                    panel = panel.child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_ui()
                            .text_color(self.c(p.err))
                            .child(Icon::new(LucideIcon::CircleAlert).size(zpx(14.)))
                            .child(error.clone()),
                    );
                }
            }
        }

        if let Some(focus) = self.ws.focus.as_ref().filter(|f| f.oid == object.oid) {
            panel = panel.child(self.focus_card(focus, info, mono.clone()));
        }

        if let Some(info) = info {
            panel = panel.child(self.card(
                "Columns",
                self.columns_table(info, mono.clone()).into_any_element(),
            ));
            for (title, entries) in [
                ("Indexes", &info.indexes),
                ("Constraints", &info.constraints),
            ] {
                if entries.is_empty() {
                    continue;
                }
                let mut list = v_flex();
                for (r, (name, def)) in entries.iter().enumerate() {
                    list = list.child(
                        h_flex()
                            .py_0p5()
                            .gap_3()
                            .items_center()
                            .when(r % 2 == 1, |el| el.bg(self.ca(p.bg2, 0.5)))
                            .child(
                                div()
                                    .w(zpx(220.))
                                    .flex_shrink_0()
                                    .px_1()
                                    .truncate()
                                    .text_ui()
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(self.sql_line(def, mono.clone())),
                            ),
                    );
                }
                panel = panel.child(self.card(title, list.into_any_element()));
            }
        }
        if let Some(detail) = &self.ws.object_detail
            && (detail.transitive || !detail.dependencies.is_empty())
        {
            panel = panel.child(
                self.card(
                    "Dependencies",
                    self.dependencies_view(
                        &detail.dependencies,
                        detail.transitive,
                        detail.dependencies_loading,
                        cx,
                    )
                    .into_any_element(),
                ),
            );
        }
        if let Some(definition) = definition {
            panel = panel.child(
                self.card(
                    "Definition",
                    self.code_block("object-definition".into(), definition, mono)
                        .into_any_element(),
                ),
            );
        }
        let kind = object.kind;
        v_flex().child(
            div()
                .id("object-panel")
                .track_focus(&self.object_focus)
                .key_context("ObjectPanel")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.object_focus.focus(window, cx)),
                )
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                    let k = &event.keystroke;
                    let m = k.modifiers;
                    if m.platform || m.alt || m.control || m.shift {
                        return;
                    }
                    if let Some(action) = ObjectAction::from_key(&k.key, kind)
                        && this.object_action(action, window, cx)
                    {
                        cx.stop_propagation();
                    }
                }))
                .child(panel),
        )
    }

    /// Two lists side by side: what the object depends on, and what
    /// depends on it, with the kind of link and the columns it goes
    /// through. Tables, views and routines open on click. The switch above
    /// them follows links of links too.
    fn dependencies_view(
        &self,
        deps: &[nexql_desktop_engine::catalog::Dependency],
        transitive: bool,
        loading: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        use nexql_desktop_engine::catalog::DependencyType;
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let hover = self.hover_bg();
        let trail = (!self.ws.dep_trail.is_empty()).then(|| self.dep_trail_view(cx));
        let toolbar = h_flex()
            .gap_1()
            .items_center()
            .child(
                self.button(
                    "dep-direct",
                    "Direct",
                    if transitive { Btn::Normal } else { Btn::Active },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if transitive {
                        this.toggle_transitive_dependencies(cx);
                    }
                })),
            )
            .child(
                self.button(
                    "dep-transitive",
                    "Transitive",
                    if transitive { Btn::Active } else { Btn::Normal },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !transitive {
                        this.toggle_transitive_dependencies(cx);
                    }
                })),
            )
            .when(loading, |el| el.child(self.muted("Reading…")))
            .when(transitive && !loading, |el| {
                el.child(self.muted(format!(
                    "· up to {} steps",
                    nexql_desktop_engine::catalog::DependencyOptions::transitive().depth()
                )))
            });
        let column = |title: &'static str, tip: &'static str, on: bool, cx: &mut Context<Self>| {
            let mut list = v_flex().flex_1().min_w_0().gap_0p5().child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .text_xs()
                    .text_color(muted)
                    .child(
                        Icon::new(if on {
                            LucideIcon::ArrowUpRight
                        } else {
                            LucideIcon::ArrowDownLeft
                        })
                        .size(zpx(12.)),
                    )
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(self.muted(format!("· {tip}"))),
            );
            let mine: Vec<_> = deps.iter().filter(|d| d.depends_on == on).collect();
            if mine.is_empty() {
                list = list.child(self.muted("Nothing"));
            }
            for (ix, d) in mine.into_iter().enumerate() {
                let target = d.openable();
                let mut name = d.identity.clone();
                if !d.columns.is_empty() {
                    name.push_str(&format!(" ({})", d.columns.join(", ")));
                }
                let spoken = name.clone();
                let path_text = transitive.then(|| dependency_path_text(d)).flatten();
                let mut row = v_flex()
                    .id(SharedString::from(format!("dep-{on}-{ix}")))
                    .debug_selector(move || format!("dep-{on}-{ix}"))
                    .px_1()
                    .py_0p5()
                    .gap_0p5()
                    .rounded(zpx(4.))
                    .when(d.depth > 1, |el| {
                        el.pl(zpx(4. + 12. * (d.depth - 1).min(4) as f32))
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_ui()
                            .child(
                                div()
                                    .w(zpx(110.))
                                    .flex_shrink_0()
                                    .truncate()
                                    .text_color(muted)
                                    .child(d.kind.clone()),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(name))
                            .when_some(d.via.clone(), |el, via| {
                                el.child(
                                    div()
                                        .max_w(zpx(160.))
                                        .flex_shrink_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(format!("via {via}")),
                                )
                            })
                            .when(d.deptype != DependencyType::Normal, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(d.deptype.label()),
                                )
                            })
                            .when(d.automatic, |el| {
                                el.child(self.hint_icon(
                                    SharedString::from(format!("dep-auto-{on}-{ix}")),
                                    LucideIcon::Link,
                                    "Automatic: dropped along with it",
                                    muted,
                                ))
                            }),
                    );
                if let Some(path) = path_text {
                    row = row.child(
                        div()
                            .debug_selector(move || format!("dep-path-{on}-{ix}"))
                            .text_xs()
                            .text_color(muted)
                            .min_w_0()
                            .truncate()
                            .child(path),
                    );
                }
                if target.is_some() {
                    let dep = (*d).clone();
                    row = row
                        .control(Role::Link, spoken.clone())
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_dependency_row(&dep, transitive, window, cx);
                        }));
                }
                list = list.child(row);
            }
            list
        };
        v_flex()
            .gap_2()
            .when_some(trail, |el, trail| el.child(trail))
            .child(toolbar)
            .child(
                h_flex()
                    .gap_4()
                    .items_start()
                    .child(column(
                        "Depends on",
                        "dropping these needs CASCADE",
                        true,
                        cx,
                    ))
                    .child(column("Used by", "these break if it is dropped", false, cx)),
            )
    }

    /// The path taken through dependencies, first crumb to the current one.
    fn dep_trail_view(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let hover = self.hover_bg();
        let mut row = h_flex().gap_1().items_center().flex_wrap();
        for (pos, entry) in self.ws.dep_trail.entries().into_iter().enumerate() {
            if pos > 0 {
                row = row.child(div().text_ui().text_color(muted).child("›"));
            }
            match entry {
                TrailEntry::Crumb { index, crumb } => {
                    let last = index + 1 == self.ws.dep_trail.len();
                    let tip: SharedString = crumb.qualified().into();
                    let mut el = div()
                        .id(SharedString::from(format!("dep-crumb-{index}")))
                        .debug_selector(move || format!("dep-crumb-{index}"))
                        .px_1()
                        .rounded(zpx(4.))
                        .text_ui()
                        .child(crumb.name.clone())
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx));
                    if last {
                        el = el.font_weight(gpui_kit::FontWeight::SEMIBOLD);
                    } else {
                        el = el
                            .control(Role::Link, crumb.name.clone())
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.click_dep_crumb(index, window, cx);
                            }));
                    }
                    row = row.child(el);
                }
                TrailEntry::Hidden(hidden) => {
                    let tip: SharedString = hidden
                        .iter()
                        .map(|crumb| crumb.qualified())
                        .collect::<Vec<_>>()
                        .join(" › ")
                        .into();
                    row = row.child(
                        div()
                            .id("dep-crumb-gap")
                            .debug_selector(|| "dep-crumb-gap".into())
                            .px_1()
                            .text_ui()
                            .text_color(muted)
                            .child("…")
                            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
                    );
                }
            }
        }
        row
    }

    fn crumb_object(&self, crumb: &Crumb) -> Option<nexql_desktop_engine::DbObject> {
        let index = self.ws.schema_index.borrow();
        if let Some(oid) = crumb.oid
            && let Some(object) = index.objects.iter().find(|o| o.oid == oid)
        {
            return Some(object.clone());
        }
        index
            .objects
            .iter()
            .find(|o| {
                o.schema == crumb.schema
                    && (o.name == crumb.name
                        || crumb
                            .name
                            .strip_prefix(&o.name)
                            .is_some_and(|rest| rest.starts_with('(')))
            })
            .cloned()
    }

    fn crumb_from_path_step(
        &self,
        step: &nexql_desktop_engine::catalog::DependencyPathStep,
    ) -> Crumb {
        let (schema, name) = super::dep_trail::split_identity(&step.identity);
        let found = self
            .ws
            .schema_index
            .borrow()
            .objects
            .iter()
            .find(|o| {
                o.schema == schema
                    && (o.name == name
                        || name
                            .strip_prefix(&o.name)
                            .is_some_and(|rest| rest.starts_with('(')))
            })
            .cloned();
        match found {
            Some(object) => object_crumb(&object),
            None => Crumb::new(schema, name, String::new(), None),
        }
    }

    /// Opens a dependency row, adding it (or its full path) to the trail.
    pub(super) fn open_dependency_row(
        &mut self,
        dependency: &nexql_desktop_engine::catalog::Dependency,
        transitive: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(oid) = dependency.openable() else {
            return;
        };
        let Some(object) = self
            .ws
            .schema_index
            .borrow()
            .objects
            .iter()
            .find(|o| o.oid == oid)
            .cloned()
        else {
            return;
        };
        if self.ws.dep_trail.is_empty()
            && let Some(current) = self.ws.selected_object.clone()
        {
            self.ws.dep_trail.reset(object_crumb(&current));
        }
        if transitive && !dependency.path.is_empty() {
            let crumbs: Vec<Crumb> = dependency
                .path
                .iter()
                .map(|step| self.crumb_from_path_step(step))
                .collect();
            self.ws.dep_trail.extend_path(&crumbs);
            // The trail ends at the object now open, even when it was
            // already on the trail (a cycle): `visit` goes back to it.
            self.ws.dep_trail.visit(object_crumb(&object));
        } else {
            self.ws.dep_trail.visit(object_crumb(&object));
        }
        self.select_object_keeping_trail(object, window, cx);
    }

    /// Goes back to the crumb at `index`, dropping all crumbs after it.
    pub(super) fn click_dep_crumb(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index + 1 >= self.ws.dep_trail.len() {
            return;
        }
        let Some(crumb) = self.ws.dep_trail.crumbs().get(index).cloned() else {
            return;
        };
        let Some(object) = self.crumb_object(&crumb) else {
            return;
        };
        self.ws.dep_trail.jump_to(index);
        self.select_object_keeping_trail(object, window, cx);
    }

    /// The column, index, constraint or trigger a link or a click picked,
    /// with its own details, ahead of the whole object's.
    fn focus_card(
        &self,
        focus: &super::reveal::Focus,
        info: Option<&nexql_desktop_engine::TableInfo>,
        mono: SharedString,
    ) -> gpui_kit::Div {
        let p = &self.palette;
        let mut card = v_flex().gap_1().p_3().rounded(zpx(6.)).bg(self.c(p.bg1));
        card = card
            .border_1()
            .border_color(self.c(if focus.by_bot { p.accent } else { p.border }));
        let title = match &focus.part {
            Some(part) => format!("{} {}", part_noun(part.kind), part.name),
            None => "Opened from the chat".into(),
        };
        card = card.child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .text_ui()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(title),
                )
                .when(focus.by_bot, |el| el.child(self.bot_chip())),
        );
        let Some(part) = &focus.part else {
            return card;
        };
        let detail = match info {
            None => "Loading…".to_string(),
            Some(info) => part_detail(info, part)
                .unwrap_or_else(|| "It is no longer on this table.".to_string()),
        };
        card.child(div().text_ui().font_family(mono).child(detail))
    }

    /// A titled card, as on the dashboard.
    pub(super) fn card(&self, title: &'static str, body: gpui_kit::AnyElement) -> impl IntoElement {
        v_flex()
            .gap_1p5()
            .p_3()
            .rounded(zpx(6.))
            .bg(self.c(self.palette.bg1))
            .border_1()
            .border_color(self.c(self.palette.border))
            .child(
                div()
                    .text_ui()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(body)
    }

    fn columns_table(
        &self,
        info: &nexql_desktop_engine::TableInfo,
        mono: SharedString,
    ) -> impl IntoElement {
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let head = |text: &'static str, w: Option<f32>| {
            let el = div().px_1().text_xs().text_color(muted).child(text);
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
                .child(head("", Some(22.)))
                .child(head("Name", Some(220.)))
                .child(head("Type", Some(180.)))
                .child(head("Null", Some(48.)))
                .child(head("Default", None)),
        );
        for (r, column) in info.columns.iter().enumerate() {
            let key = info.primary_key.contains(&column.attnum);
            let key_id = SharedString::from(format!("col-key-{r}"));
            let null_id = SharedString::from(format!("col-null-{r}"));
            table = table.child(
                h_flex()
                    .py_0p5()
                    .items_center()
                    .text_ui()
                    .when(r % 2 == 1, |el| el.bg(self.ca(p.bg2, 0.5)))
                    .child(
                        div()
                            .id(key_id)
                            .w(zpx(22.))
                            .flex_shrink_0()
                            .flex()
                            .justify_center()
                            .when(key, |el| {
                                el.tooltip(|window, cx| {
                                    Tooltip::new("Primary key").build(window, cx)
                                })
                                .child(
                                    Icon::new(LucideIcon::KeyRound)
                                        .size(zpx(12.))
                                        .text_color(self.c(p.warn)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w(zpx(220.))
                            .flex_shrink_0()
                            .px_1()
                            .truncate()
                            .when(key, |el| el.font_weight(gpui_kit::FontWeight::SEMIBOLD))
                            .child(column.name.clone()),
                    )
                    .child(
                        div()
                            .w(zpx(180.))
                            .flex_shrink_0()
                            .px_1()
                            .truncate()
                            .font_family(mono.clone())
                            .text_small()
                            .text_color(self.c(p.accent))
                            .child(column.type_name.clone()),
                    )
                    .child(div().id(null_id).w(zpx(48.)).flex_shrink_0().px_1().when(
                        column.not_null,
                        |el| {
                            el.tooltip(|window, cx| Tooltip::new("NOT NULL").build(window, cx))
                                .child(
                                    Icon::new(LucideIcon::Asterisk)
                                        .size(zpx(12.))
                                        .text_color(self.c(p.err)),
                                )
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_1()
                            .text_color(muted)
                            .when_some(column.default.as_ref(), |el, d| {
                                el.child(self.sql_line(d, mono.clone()))
                            }),
                    ),
            );
        }
        table
    }
}

fn part_noun(kind: ChildKind) -> &'static str {
    match kind {
        ChildKind::Column => "Column",
        ChildKind::Index => "Index",
        ChildKind::Constraint => "Constraint",
        ChildKind::Trigger => "Trigger",
        ChildKind::Policy => "Policy",
        ChildKind::Partition => "Partition",
    }
}

/// A column's type, nullability and default; else the part's definition.
fn part_detail(info: &nexql_desktop_engine::TableInfo, part: &Part) -> Option<String> {
    let definition = |list: &[(String, String)]| {
        list.iter()
            .find(|(name, _)| *name == part.name)
            .map(|(_, definition)| definition.clone())
    };
    match part.kind {
        ChildKind::Column => info.columns.iter().find(|c| c.name == part.name).map(|c| {
            let mut out = c.type_name.clone();
            if c.not_null {
                out.push_str(" NOT NULL");
            }
            if let Some(default) = &c.default {
                out.push_str(&format!(" DEFAULT {default}"));
            }
            if info.primary_key.contains(&c.attnum) {
                out.push_str(" · primary key");
            }
            out
        }),
        ChildKind::Index => definition(&info.indexes),
        ChildKind::Constraint => definition(&info.constraints),
        ChildKind::Trigger => info
            .triggers
            .iter()
            .find(|(name, ..)| *name == part.name)
            .map(|(_, definition, _)| definition.clone()),
        ChildKind::Policy => definition(&info.policies),
        ChildKind::Partition => definition(&info.partitions),
    }
}

#[cfg(test)]
mod tests {
    use super::ObjectAction;
    use nexql_desktop_engine::ObjectKind;

    #[test]
    fn actions_fit_the_object() {
        let table: Vec<_> = ObjectAction::ALL
            .into_iter()
            .filter(|a| a.applies(ObjectKind::Table, false))
            .collect();
        assert_eq!(
            table,
            [
                ObjectAction::Preview,
                ObjectAction::Filter,
                ObjectAction::Export,
                ObjectAction::Import,
                ObjectAction::AlterTable,
                ObjectAction::CreateIndex
            ]
        );
        assert!(ObjectAction::AlterSequence.applies(ObjectKind::Sequence, false));
        assert!(!ObjectAction::Preview.applies(ObjectKind::Sequence, false));
        assert!(ObjectAction::Filter.applies(ObjectKind::View, false));
        assert!(!ObjectAction::Filter.applies(ObjectKind::Sequence, false));
        assert!(ObjectAction::Definition.applies(ObjectKind::View, true));
        assert_eq!(
            ObjectAction::from_key("a", ObjectKind::Sequence),
            Some(ObjectAction::AlterSequence)
        );
    }
}
