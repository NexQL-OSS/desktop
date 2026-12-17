//! Interactive schema ERD canvas + foreign-key relationship explorer.

use crate::kit::zpx;
use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use nexql_desktop_engine::{CatalogColumn, DbObject, ForeignKeyEdge, ObjectKind};

use super::ui::{Btn, PANEL_HEADER_H, RADIUS, TextScale as _};
use super::{NexqlDesktopApp, RailSection};

impl NexqlDesktopApp {
    pub(super) fn render_erd_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let index = self.ws.schema_index.borrow();
        let tables: Vec<DbObject> = index
            .objects
            .iter()
            .filter(|o| {
                matches!(
                    o.kind,
                    ObjectKind::Table
                        | ObjectKind::PartitionedTable
                        | ObjectKind::View
                        | ObjectKind::MaterializedView
                )
            })
            .cloned()
            .collect();
        let columns: Vec<CatalogColumn> = index.columns.clone();
        let fks: Vec<ForeignKeyEdge> = index.foreign_keys.clone();
        drop(index);

        let bg0 = self.c(self.palette.bg0);
        let bg1 = self.c(self.palette.bg1);
        let border = self.c(self.palette.border);
        let border_strong = self.c(self.palette.border_strong);
        let accent = self.c(self.palette.accent);
        let warn = self.c(self.palette.warn);
        let mono = cx.theme().mono_font_family.clone();

        let schemas: BTreeSet<String> = tables.iter().map(|t| t.schema.clone()).collect();
        let mut schema_bar = h_flex().gap_1p5().items_center().child(
            self.icon_label_button(
                "erd-schema-all",
                LucideIcon::Layers,
                "All",
                if self.ws.erd_schema.is_none() {
                    Btn::Active
                } else {
                    Btn::Normal
                },
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.ws.erd_schema = None;
                cx.notify();
            })),
        );
        for (idx, s) in schemas.into_iter().enumerate() {
            let active = self.ws.erd_schema.as_deref() == Some(s.as_str());
            let s_val = s.clone();
            schema_bar = schema_bar.child(
                self.button(
                    ("erd-schema", idx),
                    s,
                    if active { Btn::Active } else { Btn::Normal },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.ws.erd_schema = Some(s_val.clone());
                    cx.notify();
                })),
            );
        }

        let header = h_flex()
            .h(zpx(PANEL_HEADER_H))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .bg(bg1)
            .border_b_1()
            .border_color(border)
            .justify_between()
            .items_center()
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(self.label("ENTITY RELATIONSHIP DIAGRAM"))
                    .child(schema_bar),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(self.icon_chip(
                        "erd-rel-chip",
                        LucideIcon::Table2,
                        tables.len().to_string(),
                        "Tables and views",
                        accent,
                    ))
                    .child(self.icon_chip(
                        "erd-fk-chip",
                        LucideIcon::Link,
                        fks.len().to_string(),
                        "Foreign keys",
                        warn,
                    ))
                    .child(
                        self.icon_button(
                            "erd-refresh-btn",
                            LucideIcon::RefreshCw,
                            "Reload the catalog",
                            false,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.load_catalog();
                            cx.notify();
                        })),
                    ),
            );

        if tables.is_empty() {
            return v_flex()
                .size_full()
                .bg(bg0)
                .child(header)
                .child(self.empty_state(
                    LucideIcon::GitFork,
                    "No schema loaded",
                    "Connect a PostgreSQL profile to inspect tables and foreign-key edges.",
                ))
                .into_any_element();
        }

        let mut cols_by_rel: BTreeMap<(String, String), Vec<&CatalogColumn>> = BTreeMap::new();
        for c in &columns {
            cols_by_rel
                .entry((c.schema.clone(), c.table.clone()))
                .or_default()
                .push(c);
        }

        let filtered_tables: Vec<&DbObject> = tables
            .iter()
            .filter(|t| self.ws.erd_schema.as_deref().is_none_or(|s| s == t.schema))
            .take(60)
            .collect();

        let selected_key = self.ws.erd_selected.as_deref();
        let connected_keys: BTreeSet<String> = selected_key
            .map(|sel| {
                let mut set = BTreeSet::new();
                for fk in &fks {
                    let from_k = format!("{}.{}", fk.from_schema, fk.from_table);
                    let to_k = format!("{}.{}", fk.to_schema, fk.to_table);
                    if from_k == sel {
                        set.insert(to_k);
                    } else if to_k == sel {
                        set.insert(from_k);
                    }
                }
                set
            })
            .unwrap_or_default();

        let mut cards = h_flex().flex_wrap().gap_3().p_3().items_start();
        for (idx, obj) in filtered_tables.iter().enumerate() {
            let key = format!("{}.{}", obj.schema, obj.name);
            let is_selected = selected_key == Some(key.as_str());
            let is_neighbor = connected_keys.contains(&key);
            let card_border = if is_selected {
                accent
            } else if is_neighbor {
                warn
            } else {
                border_strong
            };

            let rel_cols = cols_by_rel
                .get(&(obj.schema.clone(), obj.name.clone()))
                .cloned()
                .unwrap_or_default();

            let mut card = v_flex()
                .id(("erd-card", idx))
                .w(zpx(260.))
                .bg(bg1)
                .border_1()
                .border_color(card_border)
                .rounded(zpx(RADIUS))
                .cursor_pointer()
                .on_click(cx.listener({
                    let k = key.clone();
                    move |this, _, _, cx| {
                        this.ws.erd_selected =
                            if this.ws.erd_selected.as_deref() == Some(k.as_str()) {
                                None
                            } else {
                                Some(k.clone())
                            };
                        cx.notify();
                    }
                }))
                .child(
                    h_flex()
                        .px_2p5()
                        .py_1p5()
                        .bg(if is_selected {
                            self.ca(self.palette.accent, 0.16)
                        } else {
                            bg0
                        })
                        .border_b_1()
                        .border_color(border)
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    Icon::new(LucideIcon::Table2)
                                        .size(zpx(13.))
                                        .text_color(accent),
                                )
                                .child(
                                    div()
                                        .text_ui()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(key.clone()),
                                ),
                        )
                        .when_some(obj.row_estimate, |el, rows| {
                            el.child(self.muted(format!("~{rows}")))
                        }),
                );

            let mut col_rows = v_flex().p_2().gap_0p5();
            for col in rel_cols.iter().take(12) {
                let fk_target = fks.iter().find(|fk| {
                    fk.from_schema == obj.schema
                        && fk.from_table == obj.name
                        && fk.from_column == col.name
                });
                col_rows = col_rows.child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .when_some(fk_target, |el, fk| {
                                    el.child(self.hint_icon(
                                        SharedString::from(format!(
                                            "erd-fk-{}-{}",
                                            obj.qualified_name(),
                                            col.name
                                        )),
                                        LucideIcon::Link,
                                        format!(
                                            "References {}.{}({})",
                                            fk.to_schema, fk.to_table, fk.to_column
                                        ),
                                        warn,
                                    ))
                                })
                                .child(
                                    div()
                                        .text_small()
                                        .font_family(mono.clone())
                                        .child(col.name.clone()),
                                ),
                        )
                        .child(self.muted(col.type_name.clone())),
                );
            }
            if rel_cols.len() > 12 {
                col_rows =
                    col_rows.child(self.muted(format!("+ {} more columns", rel_cols.len() - 12)));
            }
            if is_selected {
                let target_obj = (*obj).clone();
                col_rows = col_rows.child(
                    div().pt_1p5().child(
                        self.icon_label_button(
                            ("erd-query", idx),
                            LucideIcon::Play,
                            "Preview 100 rows",
                            Btn::Primary,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                let sql = format!(
                                    "SELECT *\nFROM {}\nLIMIT 100;\n",
                                    target_obj.qualified_name()
                                );
                                this.open_tab(Some(target_obj.name.clone()), sql, window, cx);
                                this.active_rail = RailSection::Sql;
                                this.run_whole_tab(cx);
                            },
                        )),
                    ),
                );
            }
            card = card.child(col_rows);
            cards = cards.child(card);
        }

        let mut edges_view = v_flex().p_3().gap_1().border_t_1().border_color(border);
        edges_view = edges_view.child(self.label("FOREIGN KEY RELATIONSHIPS"));
        let visible_fks: Vec<&ForeignKeyEdge> = fks
            .iter()
            .filter(|fk| {
                selected_key.is_none_or(|sel| {
                    format!("{}.{}", fk.from_schema, fk.from_table) == sel
                        || format!("{}.{}", fk.to_schema, fk.to_table) == sel
                })
            })
            .collect();
        if visible_fks.is_empty() {
            edges_view = edges_view.child(self.muted("No foreign keys matching current filter."));
        } else {
            for fk in visible_fks.iter().take(40) {
                edges_view = edges_view.child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .bg(bg1)
                        .border_1()
                        .border_color(border)
                        .rounded(zpx(RADIUS))
                        .justify_between()
                        .items_center()
                        .child(div().text_small().font_family(mono.clone()).child(format!(
                            "{}.{}.{}  ──▶  {}.{}.{}",
                            fk.from_schema,
                            fk.from_table,
                            fk.from_column,
                            fk.to_schema,
                            fk.to_table,
                            fk.to_column
                        )))
                        .child(self.muted(fk.constraint_name.clone())),
                );
            }
        }

        v_flex()
            .size_full()
            .bg(bg0)
            .child(header)
            .child(
                div()
                    .id("erd-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(v_flex().child(cards).child(edges_view)),
            )
            .into_any_element()
    }
}
