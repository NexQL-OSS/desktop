//! Pure ERD layout and SVG export. Both the interactive ERD panel and the
//! SVG exporter use [`compute_layout`] so the saved diagram matches the
//! current layout (including any tables the user repositioned) while always
//! including every table and column in the filtered schema.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use nexql_desktop_engine::{CatalogColumn, DbObject, ForeignKeyEdge};
use nexql_theme::ThemePalette;

pub const CARD_W: f32 = 260.0;
pub const HEADER_H: f32 = 32.0;
pub const ROW_H: f32 = 20.0;
pub const BODY_PAD: f32 = 8.0;
pub const CANVAS_PAD: f32 = 24.0;
pub const GAP_X: f32 = 44.0;
pub const GAP_Y: f32 = 32.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErdColumn {
    pub name: String,
    pub type_name: String,
    pub fk_target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErdTable {
    /// `schema.name`
    pub key: String,
    pub schema: String,
    pub name: String,
    pub row_estimate: Option<i64>,
    pub columns: Vec<ErdColumn>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErdEdge {
    pub from_key: String,
    pub from_column: String,
    pub to_key: String,
    pub to_column: String,
    pub constraint_name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ErdNode {
    pub table: ErdTable,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ErdLayout {
    pub nodes: Vec<ErdNode>,
    pub edges: Vec<ErdEdge>,
    pub width: f32,
    pub height: f32,
}

/// Colour palette for SVG output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErdSvgTheme {
    pub bg: String,
    pub card_bg: String,
    pub header_bg: String,
    pub border: String,
    pub fg: String,
    pub muted: String,
    pub accent: String,
    pub edge: String,
}

impl ErdSvgTheme {
    /// Clean light palette suited for printing or embedding in docs.
    pub fn light_print() -> Self {
        Self {
            bg: "#ffffff".into(),
            card_bg: "#ffffff".into(),
            header_bg: "#f3f5f8".into(),
            border: "#cbd5e1".into(),
            fg: "#0f172a".into(),
            muted: "#64748b".into(),
            accent: "#1d4ed8".into(),
            edge: "#d97706".into(),
        }
    }

    /// Converts the active desktop theme palette (`0xRRGGBBAA`) to hex colours.
    pub fn from_palette(p: &ThemePalette) -> Self {
        Self {
            bg: hex_rgb(p.bg0),
            card_bg: hex_rgb(p.bg1),
            header_bg: hex_rgb(p.bg2),
            border: hex_rgb(p.border_strong),
            fg: hex_rgb(p.fg0),
            muted: hex_rgb(p.fg_muted),
            accent: hex_rgb(p.accent),
            edge: hex_rgb(p.warn),
        }
    }
}

fn hex_rgb(rgba: u32) -> String {
    let r = (rgba >> 24) & 0xFF;
    let g = (rgba >> 16) & 0xFF;
    let b = (rgba >> 8) & 0xFF;
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Builds the pure table/edge inputs from catalog objects, columns and foreign keys.
pub fn build_inputs(
    tables: &[DbObject],
    columns: &[CatalogColumn],
    fks: &[ForeignKeyEdge],
    schema_filter: Option<&str>,
) -> (Vec<ErdTable>, Vec<ErdEdge>) {
    let mut cols_by_rel: BTreeMap<(&str, &str), Vec<&CatalogColumn>> = BTreeMap::new();
    for c in columns {
        cols_by_rel
            .entry((c.schema.as_str(), c.table.as_str()))
            .or_default()
            .push(c);
    }

    let mut out_tables = Vec::new();
    let mut included = std::collections::BTreeSet::new();
    for obj in tables {
        if schema_filter.is_some_and(|s| s != obj.schema) {
            continue;
        }
        let key = format!("{}.{}", obj.schema, obj.name);
        included.insert(key.clone());
        let rel_cols = cols_by_rel
            .get(&(obj.schema.as_str(), obj.name.as_str()))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let erd_cols = rel_cols
            .iter()
            .map(|c| {
                let fk_target = fks
                    .iter()
                    .find(|fk| {
                        fk.from_schema == obj.schema
                            && fk.from_table == obj.name
                            && fk.from_column == c.name
                    })
                    .map(|fk| format!("{}.{}({})", fk.to_schema, fk.to_table, fk.to_column));
                ErdColumn {
                    name: c.name.clone(),
                    type_name: c.type_name.clone(),
                    fk_target,
                }
            })
            .collect();
        out_tables.push(ErdTable {
            key,
            schema: obj.schema.clone(),
            name: obj.name.clone(),
            row_estimate: obj.row_estimate,
            columns: erd_cols,
        });
    }

    let out_edges = fks
        .iter()
        .filter_map(|fk| {
            let from_key = format!("{}.{}", fk.from_schema, fk.from_table);
            let to_key = format!("{}.{}", fk.to_schema, fk.to_table);
            if included.contains(&from_key) && included.contains(&to_key) {
                Some(ErdEdge {
                    from_key,
                    from_column: fk.from_column.clone(),
                    to_key,
                    to_column: fk.to_column.clone(),
                    constraint_name: fk.constraint_name.clone(),
                })
            } else {
                None
            }
        })
        .collect();

    (out_tables, out_edges)
}

/// Height of one table card given its column count and optional display cap.
pub fn card_height(col_count: usize, max_cols: Option<usize>) -> f32 {
    let (shown, overflow) = match max_cols {
        Some(limit) if col_count > limit => (limit, 1),
        _ => (col_count.max(1), 0),
    };
    HEADER_H + BODY_PAD * 2.0 + (shown + overflow) as f32 * ROW_H
}

/// Computes card positions for every table in `tables`, honouring any
/// user-moved coordinates in `saved_positions`. `max_cols` is `None` for
/// full SVG export and `Some(12)` for the compact interactive canvas.
pub fn compute_layout(
    tables: &[ErdTable],
    edges: &[ErdEdge],
    saved_positions: &BTreeMap<String, (f32, f32)>,
    max_cols: Option<usize>,
) -> ErdLayout {
    if tables.is_empty() {
        return ErdLayout {
            nodes: Vec::new(),
            edges: Vec::new(),
            width: CANVAS_PAD * 2.0,
            height: CANVAS_PAD * 2.0,
        };
    }

    let per_row = (tables.len() as f32).sqrt().ceil().clamp(1.0, 5.0) as usize;
    let heights: Vec<f32> = tables
        .iter()
        .map(|t| card_height(t.columns.len(), max_cols))
        .collect();

    // Compute default grid positions row-by-row so tall cards do not collide
    // with the row below them.
    let mut row_y = CANVAS_PAD;
    let mut nodes = Vec::with_capacity(tables.len());
    for (row_idx, chunk) in tables.chunks(per_row).enumerate() {
        let mut row_max_h: f32 = 0.0;
        for (col_idx, table) in chunk.iter().enumerate() {
            let idx = row_idx * per_row + col_idx;
            let h = heights[idx];
            row_max_h = row_max_h.max(h);
            let default_x = CANVAS_PAD + col_idx as f32 * (CARD_W + GAP_X);
            let default_y = row_y;
            let (x, y) = saved_positions
                .get(&table.key)
                .map(|&(sx, sy)| (sx.max(8.0), sy.max(8.0)))
                .unwrap_or((default_x, default_y));
            nodes.push(ErdNode {
                table: table.clone(),
                x,
                y,
                w: CARD_W,
                h,
            });
        }
        row_y += row_max_h + GAP_Y;
    }

    let mut max_x: f32 = CANVAS_PAD * 2.0;
    let mut max_y: f32 = CANVAS_PAD * 2.0;
    for n in &nodes {
        max_x = max_x.max(n.x + n.w + CANVAS_PAD);
        max_y = max_y.max(n.y + n.h + CANVAS_PAD);
    }

    ErdLayout {
        nodes,
        edges: edges.to_vec(),
        width: max_x,
        height: max_y,
    }
}

/// Escapes text for safe inclusion inside XML/SVG text nodes and attributes.
pub fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Y coordinate of the vertical centre of `column` inside `node`.
fn column_anchor_y(node: &ErdNode, column: &str) -> f32 {
    let idx = node
        .table
        .columns
        .iter()
        .position(|c| c.name == column)
        .unwrap_or(0);
    let y = node.y + HEADER_H + BODY_PAD + (idx as f32 + 0.5) * ROW_H;
    y.min(node.y + node.h - 6.0)
}

/// Renders the entire `layout` (all tables and all columns) as a standalone SVG.
pub fn render_svg(layout: &ErdLayout, theme: &ErdSvgTheme) -> String {
    let w = layout.width.ceil() as u32;
    let h = layout.height.ceil() as u32;
    let mut svg = String::with_capacity(4096);

    let _ = writeln!(svg, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
    let _ = writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">"
    );
    let _ = writeln!(svg, "  <defs>");
    let _ = writeln!(
        svg,
        "    <marker id=\"fk-arrow\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" markerWidth=\"7\" markerHeight=\"7\" orient=\"auto-start-reverse\">"
    );
    let _ = writeln!(
        svg,
        "      <path d=\"M 0 1 L 10 5 L 0 9 z\" fill=\"{}\"/>",
        escape_xml(&theme.edge)
    );
    let _ = writeln!(svg, "    </marker>");
    let _ = writeln!(svg, "    <style>");
    let _ = writeln!(
        svg,
        "      .title {{ font: 600 12px -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif; fill: {}; }}",
        escape_xml(&theme.fg)
    );
    let _ = writeln!(
        svg,
        "      .col {{ font: 11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {}; }}",
        escape_xml(&theme.fg)
    );
    let _ = writeln!(
        svg,
        "      .muted {{ font: 10.5px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; fill: {}; }}",
        escape_xml(&theme.muted)
    );
    let _ = writeln!(
        svg,
        "      .fk {{ font: 600 9.5px -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif; fill: {}; }}",
        escape_xml(&theme.edge)
    );
    let _ = writeln!(svg, "    </style>");
    let _ = writeln!(svg, "  </defs>");

    // Canvas background.
    let _ = writeln!(
        svg,
        "  <rect x=\"0\" y=\"0\" width=\"{w}\" height=\"{h}\" fill=\"{}\"/>",
        escape_xml(&theme.bg)
    );

    // Build lookup for edge routing.
    let node_by_key: BTreeMap<&str, &ErdNode> = layout
        .nodes
        .iter()
        .map(|n| (n.table.key.as_str(), n))
        .collect();

    // Draw foreign-key connectors beneath the cards.
    let _ = writeln!(svg, "  <g id=\"edges\" fill=\"none\">");
    for edge in &layout.edges {
        let (Some(from), Some(to)) = (
            node_by_key.get(edge.from_key.as_str()),
            node_by_key.get(edge.to_key.as_str()),
        ) else {
            continue;
        };
        let y1 = column_anchor_y(from, &edge.from_column);
        let y2 = column_anchor_y(to, &edge.to_column);
        let path = if edge.from_key == edge.to_key {
            // Self-referential loop on the right edge.
            let x = from.x + from.w;
            let bulge = 36.0;
            format!(
                "M {x:.1} {y1:.1} C {:.1} {:.1}, {:.1} {:.1}, {x:.1} {y2:.1}",
                x + bulge,
                y1 - 16.0,
                x + bulge,
                y2 + 16.0
            )
        } else {
            let from_cx = from.x + from.w * 0.5;
            let to_cx = to.x + to.w * 0.5;
            let (x1, x2, dir) = if from_cx <= to_cx {
                (from.x + from.w, to.x, 1.0)
            } else {
                (from.x, to.x + to.w, -1.0)
            };
            let dx = ((x2 - x1).abs() * 0.45).clamp(28.0, 120.0);
            format!(
                "M {x1:.1} {y1:.1} C {:.1} {y1:.1}, {:.1} {y2:.1}, {x2:.1} {y2:.1}",
                x1 + dir * dx,
                x2 - dir * dx
            )
        };
        let tip = escape_xml(&format!(
            "{}: {}.{} -> {}.{}",
            edge.constraint_name, edge.from_key, edge.from_column, edge.to_key, edge.to_column
        ));
        let _ = writeln!(
            svg,
            "    <path d=\"{path}\" stroke=\"{}\" stroke-width=\"1.5\" marker-end=\"url(#fk-arrow)\"><title>{tip}</title></path>",
            escape_xml(&theme.edge)
        );
    }
    let _ = writeln!(svg, "  </g>");

    // Draw every table card with all its columns.
    let _ = writeln!(svg, "  <g id=\"tables\">");
    for node in &layout.nodes {
        let x = node.x;
        let y = node.y;
        let cw = node.w;
        let ch = node.h;
        let _ = writeln!(svg, "    <g>");
        let _ = writeln!(
            svg,
            "      <rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{cw:.1}\" height=\"{ch:.1}\" rx=\"6\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"/>",
            escape_xml(&theme.card_bg),
            escape_xml(&theme.border)
        );
        // Header strip.
        let _ = writeln!(
            svg,
            "      <rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{cw:.1}\" height=\"{HEADER_H:.1}\" rx=\"6\" fill=\"{}\"/>",
            escape_xml(&theme.header_bg)
        );
        let _ = writeln!(
            svg,
            "      <line x1=\"{x:.1}\" y1=\"{:.1}\" x2=\"{:.1}\" y2=\"{:.1}\" stroke=\"{}\" stroke-width=\"1\"/>",
            y + HEADER_H,
            x + cw,
            y + HEADER_H,
            escape_xml(&theme.border)
        );
        // Accent dot + table name.
        let _ = writeln!(
            svg,
            "      <circle cx=\"{:.1}\" cy=\"{:.1}\" r=\"3.5\" fill=\"{}\"/>",
            x + 12.0,
            y + HEADER_H * 0.5,
            escape_xml(&theme.accent)
        );
        let _ = writeln!(
            svg,
            "      <text x=\"{:.1}\" y=\"{:.1}\" class=\"title\">{}</text>",
            x + 22.0,
            y + HEADER_H * 0.5 + 4.0,
            escape_xml(&node.table.key)
        );
        if let Some(rows) = node.table.row_estimate {
            let _ = writeln!(
                svg,
                "      <text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" class=\"muted\">~{rows}</text>",
                x + cw - 10.0,
                y + HEADER_H * 0.5 + 4.0
            );
        }
        // Columns.
        for (i, col) in node.table.columns.iter().enumerate() {
            let cy = y + HEADER_H + BODY_PAD + (i as f32 + 0.5) * ROW_H + 3.5;
            let name_x = if col.fk_target.is_some() {
                let _ = writeln!(
                    svg,
                    "      <text x=\"{:.1}\" y=\"{cy:.1}\" class=\"fk\">FK</text>",
                    x + 10.0
                );
                x + 28.0
            } else {
                x + 10.0
            };
            let _ = writeln!(
                svg,
                "      <text x=\"{name_x:.1}\" y=\"{cy:.1}\" class=\"col\">{}</text>",
                escape_xml(&col.name)
            );
            let _ = writeln!(
                svg,
                "      <text x=\"{:.1}\" y=\"{cy:.1}\" text-anchor=\"end\" class=\"muted\">{}</text>",
                x + cw - 10.0,
                escape_xml(&col.type_name)
            );
        }
        let _ = writeln!(svg, "    </g>");
    }
    let _ = writeln!(svg, "  </g>");
    let _ = writeln!(svg, "</svg>");
    svg
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexql_desktop_engine::ObjectKind;

    fn sample_table(schema: &str, name: &str, cols: &[(&str, &str, Option<&str>)]) -> ErdTable {
        ErdTable {
            key: format!("{schema}.{name}"),
            schema: schema.into(),
            name: name.into(),
            row_estimate: Some(42),
            columns: cols
                .iter()
                .map(|(n, t, fk)| ErdColumn {
                    name: (*n).into(),
                    type_name: (*t).into(),
                    fk_target: fk.map(str::to_string),
                })
                .collect(),
        }
    }

    #[test]
    fn escapes_xml_special_characters() {
        assert_eq!(
            escape_xml("a & <b> \"c\" 'd'"),
            "a &amp; &lt;b&gt; &quot;c&quot; &apos;d&apos;"
        );
    }

    #[test]
    fn layout_preserves_saved_positions_and_includes_all_tables() {
        let tables: Vec<ErdTable> = (0..65)
            .map(|i| sample_table("public", &format!("t_{i}"), &[("id", "bigint", None)]))
            .collect();
        let mut saved = BTreeMap::new();
        saved.insert("public.t_0".to_string(), (500.0, 320.0));

        let layout = compute_layout(&tables, &[], &saved, None);
        assert_eq!(layout.nodes.len(), 65);
        assert_eq!(layout.nodes[0].x, 500.0);
        assert_eq!(layout.nodes[0].y, 320.0);
        assert!(layout.width >= 500.0 + CARD_W + CANVAS_PAD);
        assert!(layout.height >= 320.0 + layout.nodes[0].h + CANVAS_PAD);
    }

    #[test]
    fn svg_renders_all_tables_edges_and_escapes_text() {
        let tables = vec![
            sample_table(
                "public",
                "a<1>&\"b\"",
                &[
                    ("id", "bigint", None),
                    ("org_id", "bigint", Some("public.orgs(id)")),
                ],
            ),
            sample_table("public", "orgs", &[("id", "bigint", None)]),
        ];
        let edges = vec![ErdEdge {
            from_key: "public.a<1>&\"b\"".into(),
            from_column: "org_id".into(),
            to_key: "public.orgs".into(),
            to_column: "id".into(),
            constraint_name: "fk_<org>&'1'".into(),
        }];
        let layout = compute_layout(&tables, &edges, &BTreeMap::new(), None);
        let light = render_svg(&layout, &ErdSvgTheme::light_print());
        assert!(light.starts_with("<?xml version=\"1.0\""));
        assert!(light.contains("<svg "));
        assert!(light.contains("</svg>"));
        assert!(light.contains("public.a&lt;1&gt;&amp;&quot;b&quot;"));
        assert!(light.contains("fk_&lt;org&gt;&amp;&apos;1&apos;"));
        assert!(!light.contains("a<1>&\"b\""));
        assert!(light.contains("fill=\"#ffffff\""));
        assert!(light.contains("marker-end=\"url(#fk-arrow)\""));

        let dark_theme = ErdSvgTheme {
            bg: "#111216".into(),
            ..ErdSvgTheme::light_print()
        };
        let dark = render_svg(&layout, &dark_theme);
        assert!(dark.contains("fill=\"#111216\""));
    }

    fn fk(from: (&str, &str, &str), to: (&str, &str, &str), name: &str) -> ForeignKeyEdge {
        ForeignKeyEdge {
            constraint_name: name.into(),
            from_schema: from.0.into(),
            from_table: from.1.into(),
            from_column: from.2.into(),
            to_schema: to.0.into(),
            to_table: to.1.into(),
            to_column: to.2.into(),
        }
    }

    fn object(schema: &str, name: &str, rows: Option<i64>) -> DbObject {
        DbObject {
            oid: 1,
            schema: schema.into(),
            name: name.into(),
            kind: ObjectKind::Table,
            row_estimate: rows,
            arguments: None,
            from_extension: false,
        }
    }

    fn column(schema: &str, table: &str, name: &str, type_name: &str) -> CatalogColumn {
        CatalogColumn {
            schema: schema.into(),
            table: table.into(),
            name: name.into(),
            type_name: type_name.into(),
        }
    }

    #[test]
    fn palette_conversion_drops_alpha_and_keeps_rgb() {
        let palette = ThemePalette::from(&nexql_theme::builtin_themes()[0]);
        let theme = ErdSvgTheme::from_palette(&palette);
        assert_eq!(theme.bg, format!("#{:06x}", palette.bg0 >> 8));
        assert_eq!(theme.accent, format!("#{:06x}", palette.accent >> 8));
        assert_eq!(theme.edge, format!("#{:06x}", palette.warn >> 8));
        assert_eq!(hex_rgb(0x1122_3344), "#112233");
        assert_eq!(theme.bg.len(), 7);
    }

    #[test]
    fn card_height_caps_columns_and_adds_overflow_row() {
        assert_eq!(card_height(0, None), HEADER_H + BODY_PAD * 2.0 + ROW_H);
        assert_eq!(
            card_height(3, Some(12)),
            HEADER_H + BODY_PAD * 2.0 + 3.0 * ROW_H
        );
        // Past the cap: the shown rows plus one "more columns" line.
        assert_eq!(
            card_height(15, Some(12)),
            HEADER_H + BODY_PAD * 2.0 + 13.0 * ROW_H
        );
    }

    #[test]
    fn build_inputs_filters_by_schema_and_resolves_foreign_keys() {
        let objects = vec![
            object("public", "orders", Some(10)),
            object("public", "customers", None),
            object("audit", "log", Some(1)),
        ];
        let columns = vec![
            column("public", "orders", "id", "bigint"),
            column("public", "orders", "customer_id", "bigint"),
            column("public", "customers", "id", "bigint"),
            column("audit", "log", "id", "bigint"),
            // Column of a table that is not listed: ignored.
            column("public", "ghost", "id", "bigint"),
        ];
        let fks = vec![
            fk(
                ("public", "orders", "customer_id"),
                ("public", "customers", "id"),
                "orders_customer_fk",
            ),
            // Points at a table outside the filter: no edge.
            fk(
                ("public", "orders", "id"),
                ("audit", "log", "id"),
                "orders_log_fk",
            ),
        ];

        let (tables, edges) = build_inputs(&objects, &columns, &fks, Some("public"));
        assert_eq!(tables.len(), 2);
        assert_eq!(tables[0].key, "public.orders");
        assert_eq!(tables[0].row_estimate, Some(10));
        assert_eq!(tables[1].row_estimate, None);
        // The FK still shows on the column even though its target is filtered out.
        assert_eq!(
            tables[0].columns[0].fk_target.as_deref(),
            Some("audit.log(id)")
        );
        assert_eq!(
            tables[0].columns[1].fk_target.as_deref(),
            Some("public.customers(id)")
        );
        assert!(tables[1].columns.iter().all(|c| c.fk_target.is_none()));
        assert_eq!(edges.len(), 1, "{edges:?}");
        assert_eq!(edges[0].constraint_name, "orders_customer_fk");
        assert_eq!(edges[0].from_key, "public.orders");
        assert_eq!(edges[0].to_key, "public.customers");

        let (all_tables, all_edges) = build_inputs(&objects, &columns, &fks, None);
        assert_eq!(all_tables.len(), 3);
        assert_eq!(all_tables[2].columns.len(), 1);
        assert_eq!(all_edges.len(), 2);
    }

    #[test]
    fn layout_is_empty_for_no_tables_and_clamps_saved_positions() {
        let empty = compute_layout(&[], &[], &BTreeMap::new(), None);
        assert!(empty.nodes.is_empty() && empty.edges.is_empty());
        assert_eq!(empty.width, CANVAS_PAD * 2.0);
        assert_eq!(empty.height, CANVAS_PAD * 2.0);

        let tables = vec![
            sample_table("public", "a", &[("id", "bigint", None)]),
            sample_table("public", "b", &[("id", "bigint", None)]),
        ];
        let mut saved = BTreeMap::new();
        saved.insert("public.b".to_string(), (-50.0, -3.0));
        let layout = compute_layout(&tables, &[], &saved, Some(12));
        // Two tables sit side by side in one row by default.
        assert_eq!(layout.nodes[0].x, CANVAS_PAD);
        assert_eq!(layout.nodes[0].y, CANVAS_PAD);
        assert_eq!(layout.nodes[1].x, 8.0);
        assert_eq!(layout.nodes[1].y, 8.0);
        assert_eq!(layout.nodes[0].w, CARD_W);
    }

    #[test]
    fn svg_draws_row_estimates_fk_markers_and_every_edge_shape() {
        let mut orders = sample_table(
            "public",
            "orders",
            &[
                ("id", "bigint", None),
                ("customer_id", "bigint", Some("public.customers(id)")),
            ],
        );
        orders.row_estimate = Some(12_345);
        let mut customers = sample_table("public", "customers", &[("id", "bigint", None)]);
        customers.row_estimate = None;
        // Wide table: more columns than the canvas cap, so an overflow line appears.
        let wide_cols: Vec<(String, &str, Option<&str>)> =
            (0..14).map(|i| (format!("c{i}"), "text", None)).collect();
        let wide_refs: Vec<(&str, &str, Option<&str>)> = wide_cols
            .iter()
            .map(|(n, t, f)| (n.as_str(), *t, *f))
            .collect();
        let wide = sample_table("public", "wide", &wide_refs);
        let employees = sample_table(
            "public",
            "employees",
            &[
                ("id", "bigint", None),
                ("manager_id", "bigint", Some("public.employees(id)")),
            ],
        );
        let tables = vec![orders, customers, wide, employees];
        let edges = vec![
            // Left-to-right foreign key.
            ErdEdge {
                from_key: "public.orders".into(),
                from_column: "customer_id".into(),
                to_key: "public.customers".into(),
                to_column: "id".into(),
                constraint_name: "f1".into(),
            },
            // Self-referencing foreign key (loop on the right edge).
            ErdEdge {
                from_key: "public.employees".into(),
                from_column: "manager_id".into(),
                to_key: "public.employees".into(),
                to_column: "id".into(),
                constraint_name: "f2".into(),
            },
            // Target laid out to the left of the source.
            ErdEdge {
                from_key: "public.customers".into(),
                from_column: "id".into(),
                to_key: "public.orders".into(),
                to_column: "id".into(),
                constraint_name: "f3".into(),
            },
            // Endpoint that is not on the canvas: skipped.
            ErdEdge {
                from_key: "public.ghost".into(),
                from_column: "id".into(),
                to_key: "public.orders".into(),
                to_column: "id".into(),
                constraint_name: "f4".into(),
            },
        ];
        let layout = compute_layout(&tables, &edges, &BTreeMap::new(), Some(12));
        let svg = render_svg(&layout, &ErdSvgTheme::light_print());
        assert!(svg.contains("~12345"), "row estimate shown");
        assert!(!svg.contains("~None"));
        assert!(svg.contains(">FK</text>"), "fk marker shown");
        // The wide card reserves a row for the capped-column overflow.
        let wide_node = layout
            .nodes
            .iter()
            .find(|n| n.table.name == "wide")
            .unwrap();
        assert_eq!(wide_node.h, card_height(14, Some(12)));
        assert!(svg.contains("id=\"edges\""));
        assert_eq!(
            svg.matches("marker-end").count(),
            3,
            "ghost edge is skipped"
        );
        assert!(svg.contains(" C "), "bezier connectors");
    }
}
