//! A table opened in the explorer, the way pgAdmin shows it: its columns,
//! indexes, constraints and triggers, each with a right-click menu of
//! scripts.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use nexql_desktop_engine::{DbObject, ObjectKind, TableInfo, catalog};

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
    /// Object groups (schema, group name) the user folded; all start open.
    pub closed_groups: std::collections::BTreeSet<(String, &'static str)>,
}

impl TableTree {
    pub fn clear(&mut self) {
        self.open.clear();
        self.parts.clear();
        self.toggled.clear();
        self.closed_groups.clear();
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
    /// Opens or closes `object` in the tree, reading its parts the first
    /// time.
    pub(super) fn toggle_table(&mut self, object: &DbObject, cx: &mut Context<Self>) {
        let oid = object.oid;
        if self.table_tree.open.remove(&oid) {
            cx.notify();
            return;
        }
        self.table_tree.open.insert(oid);
        if !matches!(self.table_tree.parts.get(&oid), Some(Ok(_))) {
            self.load_table_parts(oid);
        }
        cx.notify();
    }

    pub(super) fn load_table_parts(&mut self, oid: u32) {
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        if matches!(self.table_tree.parts.get(&oid), Some(Err(_))) {
            self.table_tree.parts.remove(&oid);
        }
        let (events, generation) = (self.events.clone(), self.generation);
        self.env.runtime.spawn(async move {
            let result = catalog::table_info(&meta, oid)
                .await
                .map_err(|e| e.to_string());
            let _ = events.send(UiEvent::TableParts {
                generation,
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
        let guide = self.ca(p.fg_muted, 0.25);
        let hover = self.hover_bg();
        let oid = object.oid;
        let info = match self.table_tree.parts.get(&oid) {
            None => {
                return div()
                    .pl(px(28.))
                    .h(px(22.))
                    .child(self.muted("Reading…"))
                    .into_any_element();
            }
            Some(Err(err)) => {
                return div()
                    .pl(px(28.))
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

        let mut out = v_flex().ml(px(26.)).border_l_1().border_color(guide);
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
            let open = self.table_tree.group_open(oid, kind);
            out = out.child(
                h_flex()
                    .id(("tbl-group", oid as usize * 8 + kind as usize))
                    .h(px(22.))
                    .pl_1()
                    .gap_1()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.table_tree.toggled.remove(&(oid, kind)) {
                            this.table_tree.toggled.insert((oid, kind));
                        }
                        cx.notify();
                    }))
                    .child(
                        Icon::new(if open {
                            LucideIcon::ChevronDown
                        } else {
                            LucideIcon::ChevronRight
                        })
                        .size(px(12.))
                        .text_color(muted),
                    )
                    .child(div().flex_1().text_ui().text_color(muted).child(label))
                    .child(self.muted(items.len().to_string()).pr_2()),
            );
            if !open {
                continue;
            }
            let mut list = v_flex().ml(px(10.));
            for (i, (name, detail, icon, enabled)) in items.into_iter().enumerate() {
                // Columns show their type; the rest show their definition on
                // hover.
                let shown = if kind == ChildKind::Column {
                    Some(detail.clone())
                } else {
                    None
                };
                let tip = (kind != ChildKind::Column).then(|| detail.clone());
                let row = h_flex()
                    .id((
                        gpui_kit::SharedString::from(format!("tbl-part-{oid}-{}", kind as usize)),
                        i,
                    ))
                    .h(px(22.))
                    .pl_1()
                    .pr_2()
                    .gap_1p5()
                    .items_center()
                    .hover(move |s| s.bg(hover))
                    .when(!enabled, |el| el.opacity(0.5))
                    .child(Icon::new(icon).size(px(12.)).text_color(muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ui()
                            .child(name.clone()),
                    )
                    .when_some(shown, |el, ty| {
                        el.child(
                            div()
                                .max_w(px(120.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(self.muted(ty)),
                        )
                    })
                    .when_some(tip, |el, tip| {
                        el.tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(tip.clone())
                                .build(window, cx)
                        })
                    })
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
