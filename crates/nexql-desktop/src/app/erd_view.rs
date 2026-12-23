//! Interactive schema ERD canvas + foreign-key relationship explorer,
//! SVG export, and guided DDL editing (New table, Edit table, Add relationship).

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::{
    Context, FontWeight, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use nexql_desktop_engine::{CatalogColumn, DbObject, ForeignKeyEdge, ObjectKind};

use super::ddl_dialog::DialogKind;
use super::ui::{Btn, PANEL_HEADER_H, RADIUS, TextScale as _};
use super::{NexqlDesktopApp, RailSection};
use crate::access::{Control as _, FollowsFocus as _, Role, spoken};
use crate::erd_svg::{self, ErdSvgTheme};
use crate::kit::zpx;

fn is_editable_table(kind: ObjectKind) -> bool {
    matches!(kind, ObjectKind::Table | ObjectKind::PartitionedTable)
}

impl NexqlDesktopApp {
    /// Collects the relations, columns and foreign keys shown in the ERD.
    fn erd_catalog_snapshot(&self) -> (Vec<DbObject>, Vec<CatalogColumn>, Vec<ForeignKeyEdge>) {
        let index = self.ws.schema_index.borrow();
        let tables = index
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
        (tables, index.columns.clone(), index.foreign_keys.clone())
    }

    /// Saves the full current ERD (all tables and columns, keeping moved
    /// positions) as an SVG file in either the active theme or light print colours.
    fn export_erd_svg(&mut self, light_print: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (tables, columns, fks) = self.erd_catalog_snapshot();
        let (erd_tables, erd_edges) =
            erd_svg::build_inputs(&tables, &columns, &fks, self.ws.erd_schema.as_deref());
        if erd_tables.is_empty() {
            self.warn("No tables to export.", cx);
            return;
        }
        let layout = erd_svg::compute_layout(&erd_tables, &erd_edges, &self.ws.erd_positions, None);
        let theme = if light_print {
            ErdSvgTheme::light_print()
        } else {
            ErdSvgTheme::from_palette(&self.palette)
        };
        let svg = erd_svg::render_svg(&layout, &theme);

        let dir = self.env.data_dir.join("exports");
        let _ = std::fs::create_dir_all(&dir);
        let schema_part = self.ws.erd_schema.as_deref().unwrap_or("schema");
        let suffix = if light_print { "-print" } else { "" };
        let file_name = format!("erd-{schema_part}{suffix}.svg");
        let picked = cx.prompt_for_new_path(&dir, Some(&file_name));
        let asked_on = self.ws.id;
        cx.spawn_in(window, async move |this, cx| {
            let picked = picked.await;
            let _ = this.update_in(cx, |app, _, cx| match picked {
                _ if app.ws.id != asked_on => {}
                Ok(Ok(Some(path))) => match std::fs::write(&path, svg.as_bytes()) {
                    Ok(()) => app.log(format!("Saved ERD SVG to {}", path.display())),
                    Err(err) => app.warn(format!("Could not write SVG: {err}"), cx),
                },
                Ok(Err(err)) => app.warn(format!("The file picker failed: {err}"), cx),
                _ => {}
            });
        })
        .detach();
    }

    pub(super) fn render_erd_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (tables, columns, fks) = self.erd_catalog_snapshot();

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

        let new_table_schema = self
            .ws
            .erd_schema
            .clone()
            .unwrap_or_else(|| "public".to_string());
        let has_moved = !self.ws.erd_positions.is_empty();
        let link_mode = self.ws.erd_link_mode;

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
                    .gap_1p5()
                    .items_center()
                    .child(
                        self.icon_label_button(
                            "erd-new-table-btn",
                            LucideIcon::Plus,
                            "New table",
                            Btn::Normal,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open_ddl_dialog(
                                    DialogKind::CreateTable,
                                    &new_table_schema,
                                    "",
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(
                        self.icon_label_button(
                            "erd-add-rel-btn",
                            LucideIcon::Link,
                            "Add relationship",
                            if link_mode { Btn::Active } else { Btn::Normal },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ws.erd_link_mode = !this.ws.erd_link_mode;
                            if !this.ws.erd_link_mode {
                                this.ws.erd_link_from = None;
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        self.icon_label_button(
                            "erd-export-svg-btn",
                            LucideIcon::Download,
                            "Export SVG",
                            Btn::Normal,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.export_erd_svg(false, window, cx);
                        })),
                    )
                    .child(
                        self.button("erd-export-print-btn", "Print SVG", Btn::Normal)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.export_erd_svg(true, window, cx);
                            })),
                    )
                    .when(has_moved, |el| {
                        el.child(
                            self.button("erd-reset-layout-btn", "Reset layout", Btn::Normal)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ws.erd_positions.clear();
                                    cx.notify();
                                })),
                        )
                    })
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
                            "Reload the catalog (keeps table positions)",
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

        let obj_by_key: BTreeMap<String, &DbObject> = tables
            .iter()
            .map(|o| (format!("{}.{}", o.schema, o.name), o))
            .collect();

        let (erd_tables, erd_edges) =
            erd_svg::build_inputs(&tables, &columns, &fks, self.ws.erd_schema.as_deref());
        let layout =
            erd_svg::compute_layout(&erd_tables, &erd_edges, &self.ws.erd_positions, Some(12));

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

        let link_banner = if self.ws.erd_link_mode || self.ws.erd_link_from.is_some() {
            let msg = match &self.ws.erd_link_from {
                Some((s, t, c)) => format!(
                    "Linking {s}.{t}.{c} → click or release on a target column in another table to open the Foreign Key dialog."
                ),
                None => "Add relationship: click a source column, then click a target column in another table (or drag directly from column to column).".into(),
            };
            Some(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .bg(self.ca(self.palette.accent, 0.12))
                    .border_b_1()
                    .border_color(self.ca(self.palette.accent, 0.4))
                    .justify_between()
                    .items_center()
                    .child(div().text_small().child(msg))
                    .child(
                        self.button("erd-link-cancel", "Cancel", Btn::Normal)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ws.erd_link_mode = false;
                                this.ws.erd_link_from = None;
                                cx.notify();
                            })),
                    ),
            )
        } else {
            None
        };

        let mut canvas = div()
            .id("erd-canvas")
            .relative()
            .w(zpx(layout.width))
            .h(zpx(layout.height))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if let Some((key, sx, sy, cx0, cy0)) = this.ws.erd_drag.clone() {
                    let dx = f32::from(event.position.x) - sx;
                    let dy = f32::from(event.position.y) - sy;
                    this.ws
                        .erd_positions
                        .insert(key, ((cx0 + dx).max(8.0), (cy0 + dy).max(8.0)));
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    let mut changed = false;
                    if this.ws.erd_drag.take().is_some() {
                        changed = true;
                    }
                    if !this.ws.erd_link_mode && this.ws.erd_link_from.take().is_some() {
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            );

        for (idx, node) in layout.nodes.iter().enumerate() {
            let key = &node.table.key;
            let obj = obj_by_key.get(key.as_str()).copied();
            let editable = obj.is_some_and(|o| is_editable_table(o.kind));
            let is_selected = selected_key == Some(key.as_str());
            let is_neighbor = connected_keys.contains(key.as_str());
            let card_border = if is_selected {
                accent
            } else if is_neighbor {
                warn
            } else {
                border_strong
            };

            let card_key_drag = key.clone();
            let card_x = node.x;
            let card_y = node.y;

            let card_header = h_flex()
                .id(("erd-card-hdr", idx))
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
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.ws.erd_drag = Some((
                            card_key_drag.clone(),
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            card_x,
                            card_y,
                        ));
                        cx.notify();
                    }),
                )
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
                .when_some(node.table.row_estimate, |el, rows| {
                    el.child(self.muted(format!("~{rows}")))
                });

            let mut col_rows = v_flex().p_2().gap_0p5();
            for (cidx, col) in node.table.columns.iter().take(12).enumerate() {
                let is_link_source = self.ws.erd_link_from.as_ref().is_some_and(|(s, t, c)| {
                    s == &node.table.schema && t == &node.table.name && c == &col.name
                });
                let s_down = node.table.schema.clone();
                let t_down = node.table.name.clone();
                let c_down = col.name.clone();
                let s_up = node.table.schema.clone();
                let t_up = node.table.name.clone();
                let c_up = col.name.clone();
                let hover = self.hover_bg();

                col_rows = col_rows.child(
                    h_flex()
                        .id(("erd-col", idx * 1000 + cidx))
                        .px_1()
                        .rounded(zpx(3.))
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .when(editable, |el| {
                            el.cursor_pointer().hover(move |s| s.bg(hover))
                        })
                        .when(is_link_source, |el| {
                            el.bg(self.ca(self.palette.accent, 0.22))
                        })
                        .when(editable, |el| {
                            el.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    if this.ws.erd_link_mode
                                        && let Some((fs, ft, fc)) = this.ws.erd_link_from.clone()
                                        && (fs != s_down || ft != t_down)
                                    {
                                        this.ws.erd_link_mode = false;
                                        this.ws.erd_link_from = None;
                                        this.open_add_fk_dialog(
                                            &fs, &ft, &fc, &s_down, &t_down, &c_down, window, cx,
                                        );
                                        return;
                                    }
                                    this.ws.erd_link_from =
                                        Some((s_down.clone(), t_down.clone(), c_down.clone()));
                                    cx.notify();
                                }),
                            )
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseUpEvent, window, cx| {
                                    if let Some((fs, ft, fc)) = this.ws.erd_link_from.clone()
                                        && (fs != s_up || ft != t_up)
                                    {
                                        cx.stop_propagation();
                                        this.ws.erd_link_mode = false;
                                        this.ws.erd_link_from = None;
                                        this.open_add_fk_dialog(
                                            &fs, &ft, &fc, &s_up, &t_up, &c_up, window, cx,
                                        );
                                    }
                                }),
                            )
                        })
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .when_some(col.fk_target.as_ref(), |el, target| {
                                    el.child(self.hint_icon(
                                        SharedString::from(format!("erd-fk-{key}-{}", col.name)),
                                        LucideIcon::Link,
                                        format!("References {target}"),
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
            if node.table.columns.len() > 12 {
                col_rows = col_rows
                    .child(self.muted(format!("+ {} more columns", node.table.columns.len() - 12)));
            }
            if is_selected && let Some(target_obj) = obj.cloned() {
                let edit_schema = target_obj.schema.clone();
                let edit_name = target_obj.name.clone();
                let preview_obj = target_obj.clone();
                col_rows = col_rows.child(
                    h_flex()
                        .pt_1p5()
                        .gap_1()
                        .flex_wrap()
                        .when(editable, |el| {
                            el.child(
                                self.icon_label_button(
                                    ("erd-edit-table", idx),
                                    LucideIcon::Pencil,
                                    "Edit table",
                                    Btn::Normal,
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.open_ddl_dialog(
                                            DialogKind::AlterTable,
                                            &edit_schema,
                                            &edit_name,
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                        })
                        .child(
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
                                        preview_obj.qualified_name()
                                    );
                                    this.open_tab(Some(preview_obj.name.clone()), sql, window, cx);
                                    this.active_rail = RailSection::Sql;
                                    this.run_whole_tab(cx);
                                },
                            )),
                        ),
                );
            }

            let card = v_flex()
                .id(("erd-card", idx))
                .control(Role::Button, format!("Table {}", node.table.name))
                .aria_description(
                    node.table
                        .columns
                        .iter()
                        .map(|c| format!("{} {}", c.name, c.type_name))
                        .collect::<Vec<_>>()
                        .join(", "),
                )
                .absolute()
                .left(zpx(node.x))
                .top(zpx(node.y))
                .w(zpx(node.w))
                .bg(bg1)
                .border_1()
                .border_color(card_border)
                .rounded(zpx(RADIUS))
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
                .child(card_header)
                .child(col_rows);

            canvas = canvas.child(card);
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
                edges_view =
                    edges_view.child(
                        h_flex()
                            .px_2()
                            .py_1()
                            .bg(bg1)
                            .border_1()
                            .border_color(border)
                            .rounded(zpx(RADIUS))
                            .justify_between()
                            .items_center()
                            .child(div().text_small().font_family(mono.clone()).child(spoken(
                                format!(
                                    "{}.{}.{}  ──▶  {}.{}.{}",
                                    fk.from_schema,
                                    fk.from_table,
                                    fk.from_column,
                                    fk.to_schema,
                                    fk.to_table,
                                    fk.to_column
                                ),
                            )))
                            .child(self.muted(fk.constraint_name.clone())),
                    );
            }
        }

        v_flex()
            .size_full()
            .bg(bg0)
            .child(header)
            .when_some(link_banner, |el, banner| el.child(banner))
            .child(
                div()
                    .id("erd-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_x_scroll()
                    .scrolls("erd-scroll")
                    .child(v_flex().child(canvas).child(edges_view)),
            )
            .into_any_element()
    }
}
