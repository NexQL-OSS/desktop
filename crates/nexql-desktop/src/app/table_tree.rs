//! A table opened in the explorer, the way pgAdmin shows it: its columns,
//! indexes, constraints and triggers, each with a right-click menu of
//! scripts.

use crate::access::{Control as _, Role};
use crate::kit::zpx;
use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use nexql_desktop_engine::{DbObject, ObjectKind, TableInfo, catalog};

use super::explorer::{gives_way, row_name, row_text};
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, UiEvent, object_menu};
use crate::scripts::ChildKind;

/// What the explorer knows about opened tables.
#[derive(Default)]
pub(super) struct TableTree {
    /// Tables opened in the tree, by OID.
    pub open: std::collections::BTreeSet<u32>,
    /// Their parts, once read. `Err` holds why they could not be.
    pub parts: HashMap<u32, Result<TableInfo, String>>,
    /// Groups the user closed; Columns starts open, the rest closed.
    pub toggled: std::collections::BTreeSet<(u32, ChildKind)>,
    /// Object groups (schema, group name) the user opened; all start closed.
    pub open_groups: std::collections::BTreeSet<(String, &'static str)>,
}

impl TableTree {
    pub fn clear(&mut self) {
        self.open.clear();
        self.parts.clear();
        self.toggled.clear();
        self.open_groups.clear();
    }

    pub fn group_open(&self, oid: u32, kind: ChildKind) -> bool {
        let toggled = self.toggled.contains(&(oid, kind));
        if kind == ChildKind::Column {
            !toggled
        } else {
            toggled
        }
    }
}

/// Whether `kind` opens into columns, indexes and the rest.
pub(super) fn expandable(kind: ObjectKind) -> bool {
    matches!(
        kind,
        ObjectKind::Table
            | ObjectKind::PartitionedTable
            | ObjectKind::ForeignTable
            | ObjectKind::MaterializedView
            | ObjectKind::View
    )
}

impl NexqlDesktopApp {
    /// A click on the row of `object`. One that opens into parts only does
    /// that; any other shows its details. A double-click also runs a preview.
    pub(super) fn click_object(
        &mut self,
        object: &DbObject,
        clicks: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opens = expandable(object.kind);
        if clicks < 2 {
            if opens {
                self.toggle_table(object, cx);
            } else {
                self.select_object(object.clone(), window, cx);
            }
        } else if clicks == 2 && opens {
            // The first click of the two may have closed it.
            if !self.ws.table_tree.open.contains(&object.oid) {
                self.toggle_table(object, cx);
            }
            self.preview_rows(object, window, cx);
        }
    }

    /// Opens or closes `object` in the tree, reading its parts the first
    /// time.
    pub(super) fn toggle_table(&mut self, object: &DbObject, cx: &mut Context<Self>) {
        let oid = object.oid;
        if self.ws.table_tree.open.remove(&oid) {
            cx.notify();
            return;
        }
        self.ws.table_tree.open.insert(oid);
        if !matches!(self.ws.table_tree.parts.get(&oid), Some(Ok(_))) {
            self.load_table_parts(oid);
        }
        cx.notify();
    }

    pub(super) fn load_table_parts(&mut self, oid: u32) {
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        if matches!(self.ws.table_tree.parts.get(&oid), Some(Err(_))) {
            self.ws.table_tree.parts.remove(&oid);
        }
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let result = catalog::table_info(&meta, oid)
                .await
                .map_err(|e| e.to_string());
            let _ = events.send(UiEvent::TableParts {
                workspace,
                oid,
                result: Box::new(result),
            });
        });
    }

    /// The groups under an opened table.
    pub(super) fn render_table_parts(
        &self,
        object: &DbObject,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let hover = self.hover_bg();
        let oid = object.oid;
        let info = match self.ws.table_tree.parts.get(&oid) {
            None => {
                return div()
                    .pl(zpx(22.))
                    .h(zpx(22.))
                    .child(self.muted("Reading…"))
                    .into_any_element();
            }
            Some(Err(err)) => {
                return div()
                    .pl(zpx(22.))
                    .text_ui()
                    .text_color(self.c(p.err))
                    .child(err.clone())
                    .into_any_element();
            }
            Some(Ok(info)) => info,
        };
        let weak = cx.entity().downgrade();
        let pk: Vec<&str> = info
            .primary_key
            .iter()
            .filter_map(|n| info.columns.iter().find(|c| c.attnum == *n))
            .map(|c| c.name.as_str())
            .collect();
        let columns: Vec<(String, String, LucideIcon, bool)> = info
            .columns
            .iter()
            .map(|c| {
                let icon = if pk.contains(&c.name.as_str()) {
                    LucideIcon::KeyRound
                } else {
                    LucideIcon::Columns3
                };
                (c.name.clone(), c.type_name.clone(), icon, true)
            })
            .collect();
        let indexes: Vec<(String, String, LucideIcon, bool)> = info
            .indexes
            .iter()
            .map(|(n, d)| (n.clone(), d.clone(), LucideIcon::ListTree, true))
            .collect();
        let constraints: Vec<(String, String, LucideIcon, bool)> = info
            .constraints
            .iter()
            .filter(|(_, d)| !d.starts_with("NOT NULL"))
            .map(|(n, d)| {
                let icon = if d.starts_with("FOREIGN KEY") {
                    LucideIcon::Link
                } else if d.starts_with("PRIMARY KEY") {
                    LucideIcon::KeyRound
                } else {
                    LucideIcon::ShieldCheck
                };
                (n.clone(), d.clone(), icon, true)
            })
            .collect();
        let triggers: Vec<(String, String, LucideIcon, bool)> = info
            .triggers
            .iter()
            .map(|(n, d, on)| (n.clone(), d.clone(), LucideIcon::Zap, *on))
            .collect();

        let policies: Vec<(String, String, LucideIcon, bool)> = info
            .policies
            .iter()
            .map(|(n, d)| {
                (
                    n.clone(),
                    d.clone(),
                    LucideIcon::ShieldCheck,
                    info.rls_enabled,
                )
            })
            .collect();
        let partitions: Vec<(String, String, LucideIcon, bool)> = info
            .partitions
            .iter()
            .map(|(n, d)| (n.clone(), d.clone(), LucideIcon::Table2, true))
            .collect();

        let mut out = self.nest();
        for (kind, items) in [
            (ChildKind::Column, columns),
            (ChildKind::Index, indexes),
            (ChildKind::Constraint, constraints),
            (ChildKind::Trigger, triggers),
            (ChildKind::Policy, policies),
            (ChildKind::Partition, partitions),
        ] {
            // Policies show while row security is on, even with none: then
            // only the owner sees rows.
            let keep = kind == ChildKind::Column || (kind == ChildKind::Policy && info.rls_enabled);
            if items.is_empty() && !keep {
                continue;
            }
            let label = if kind == ChildKind::Policy {
                format!(
                    "{} · RLS {}",
                    kind.label(),
                    if info.rls_enabled { "on" } else { "off" }
                )
            } else {
                kind.label().to_string()
            };
            let open = self.ws.table_tree.group_open(oid, kind);
            out = out.child(
                h_flex()
                    .id(("tbl-group", oid as usize * 8 + kind as usize))
                    .control(Role::TreeItem, format!("{label}, {}", items.len()))
                    .aria_expanded(open)
                    .h(zpx(24.))
                    .pl(zpx(4.))
                    .gap_1()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.ws.table_tree.toggled.remove(&(oid, kind)) {
                            this.ws.table_tree.toggled.insert((oid, kind));
                        }
                        cx.notify();
                    }))
                    .child(
                        Icon::new(if open {
                            LucideIcon::ChevronDown
                        } else {
                            LucideIcon::ChevronRight
                        })
                        .size(zpx(14.))
                        .text_color(muted),
                    )
                    .child(row_name(label).text_ui().text_color(muted))
                    .child(self.muted(items.len().to_string()).pr_2().flex_shrink_0()),
            );
            if !open {
                continue;
            }
            let mut list = self.nest();
            for (i, (name, detail, icon, enabled)) in items.into_iter().enumerate() {
                // Columns show their type beside the name. On hover a row
                // gives the whole name, then the type or definition.
                let shown = (kind == ChildKind::Column).then(|| detail.clone());
                let tip: gpui_kit::SharedString = format!("{name}\n{detail}").into();
                let part = super::chat_links::Part {
                    kind,
                    name: name.clone(),
                };
                let focus = self
                    .ws
                    .focus
                    .as_ref()
                    .filter(|f| f.oid == oid && f.part.as_ref() == Some(&part));
                let (picked, by_bot) = (focus.is_some(), focus.is_some_and(|f| f.by_bot));
                let clicked = (object.clone(), part.clone());
                let drag_palette = self.palette.clone();
                let drag_item = crate::drag_drop::ExplorerDrag::Part {
                    object: object.clone(),
                    kind,
                    name: name.clone(),
                    detail: detail.clone(),
                };
                let row = h_flex()
                    .id((
                        gpui_kit::SharedString::from(format!("tbl-part-{oid}-{}", kind as usize)),
                        i,
                    ))
                    .control(Role::TreeItem, format!("{name}, {detail}"))
                    .h(zpx(24.))
                    .pl(zpx(22.))
                    .pr_2()
                    .gap_1()
                    .items_center()
                    .hover(move |s| s.bg(hover))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let (object, part) = clicked.clone();
                        let oid = object.oid;
                        this.select_object(object, window, cx);
                        this.ws.focus = Some(super::reveal::Focus {
                            oid,
                            part: Some(part),
                            by_bot: false,
                        });
                    }))
                    .on_drag(drag_item, move |drag, _, _, cx| {
                        super::drag_drop::drag_preview(drag, icon, &drag_palette, cx)
                    })
                    .when(picked, |el| el.bg(self.selected_bg()))
                    .when(!enabled, |el| el.opacity(0.5))
                    .child(Icon::new(icon).size(zpx(14.)).text_color(muted))
                    .child(row_text(name.clone()).text_ui())
                    .when_some(shown, |el, ty| {
                        el.child(
                            gives_way(ty)
                                .max_w(zpx(120.))
                                .text_small()
                                .text_color(muted),
                        )
                    })
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                    })
                    .when_some(self.scroll_to_part(&part), |el, scroll| {
                        el.relative().child(scroll)
                    })
                    .when(by_bot, |el| self.bot_highlight(el))
                    .context_menu(object_menu::child_menu(
                        weak.clone(),
                        object.clone(),
                        kind,
                        name,
                        detail,
                    ));
                list = list.child(row);
            }
            out = out.child(list);
        }
        out.into_any_element()
    }
}
