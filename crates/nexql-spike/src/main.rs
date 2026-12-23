use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use gpui_kit::assets::{AllAssets, IconName as LucideIcon};
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState},
    resizable::{h_resizable, resizable_panel, v_resizable},
    table::{Column, DataTable, TableDelegate, TableState},
    theme::{Theme, ThemeMode},
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, Div, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Rgba, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Subscription, TaskExt as _, Window, WindowBounds, WindowOptions, div,
    prelude::FluentBuilder as _, px, relative, size,
};
use nexql_conn::ProfileConfig;
use serde_json::Value;

const EMBEDDED_SENTINEL_PROD: &str =
    include_str!("../../../../vsc-themes/themes/nexql-sentinel-prod-color-theme.json");
const SAMPLE_ROW_COUNT: usize = 100_000;

/// Subset of NexQL Sentinel Prod theme colors compiled from VS Code theme JSON.
#[derive(Debug, Clone)]
struct SentinelTheme {
    name: String,
    bg0: Hsla,
    bg1: Hsla,
    bg2: Hsla,
    border: Hsla,
    border_strong: Hsla,
    fg0: Hsla,
    fg1: Hsla,
    fg_muted: Hsla,
    accent: Hsla,
    accent_fg: Hsla,
    prod_bg: Hsla,
    prod_fg: Hsla,
    ok: Hsla,
    warn: Hsla,
    err: Hsla,
}

impl SentinelTheme {
    fn from_json_str(raw: &str) -> Result<Self, String> {
        let root: Value = serde_json::from_str(raw).map_err(|e| format!("invalid json: {e}"))?;
        let name = root
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("NexQL Sentinel Prod")
            .to_string();
        let colors = root
            .get("colors")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing colors object".to_string())?;

        let pick = |key: &str, fallback: &str| -> Result<Hsla, String> {
            let hex = colors.get(key).and_then(Value::as_str).unwrap_or(fallback);
            parse_hex_hsla(hex)
        };

        Ok(Self {
            name,
            bg0: pick("editor.background", "#0B0E14")?,
            bg1: pick("banner.background", "#161B22")?,
            bg2: pick("commandCenter.activeBackground", "#1C2128")?,
            border: pick("activityBar.border", "#21262D")?,
            border_strong: pick("panel.border", "#30363D")?,
            fg0: pick("editor.foreground", "#E6EDF3")?,
            fg1: pick("sideBar.foreground", "#C9D1D9")?,
            fg_muted: pick("activityBar.inactiveForeground", "#8B949E")?,
            accent: pick("button.background", "#E0A4CC")?,
            accent_fg: pick("button.foreground", "#0B0E14")?,
            prod_bg: parse_hex_hsla("#5C1F1F")?,
            prod_fg: pick("activityBar.foreground", "#FFD0D0")?,
            ok: pick("charts.green", "#7EE8A8")?,
            warn: pick("charts.orange", "#FFA588")?,
            err: pick("charts.red", "#FF4D6D")?,
        })
    }

    fn load_default() -> Self {
        let disk_path = Path::new("../vsc-themes/themes/nexql-sentinel-prod-color-theme.json");
        if let Ok(raw) = fs::read_to_string(disk_path)
            && let Ok(theme) = Self::from_json_str(&raw)
        {
            return theme;
        }
        Self::from_json_str(EMBEDDED_SENTINEL_PROD)
            .expect("embedded Sentinel Prod theme JSON must be valid")
    }

    /// Synchronize `gpui-component`'s global dark theme + zero-radius geometry.
    fn apply_to_gpui(&self, cx: &mut App) {
        Theme::change(ThemeMode::Dark, None, cx);
        Theme::update(cx, |theme| {
            theme.radius = px(0.);
            theme.radius_lg = px(0.);
            theme.window_radius = px(0.);
            theme.shadow = false;
            theme.font_size = px(13.);
            theme.mono_font_size = px(12.5);

            let c = &mut theme.colors;
            c.background = self.bg0;
            c.foreground = self.fg0;
            c.border = self.border;
            c.input = self.border_strong;
            c.ring = self.accent;
            c.muted = self.bg2;
            c.muted_foreground = self.fg_muted;
            c.accent = self.bg2;
            c.accent_foreground = self.fg0;
            c.primary = self.accent;
            c.primary_foreground = self.accent_fg;
            c.secondary = self.bg2;
            c.secondary_foreground = self.fg1;
            c.sidebar = self.bg1;
            c.sidebar_foreground = self.fg1;
            c.sidebar_border = self.border;
            c.sidebar_accent = self.bg2;
            c.sidebar_accent_foreground = self.fg0;
            c.tab_bar = self.bg1;
            c.tab = self.bg1;
            c.tab_foreground = self.fg_muted;
            c.tab_active = self.bg0;
            c.tab_active_foreground = self.fg0;
            c.table = self.bg0;
            c.table_even = self.bg1;
            c.table_head = self.bg2;
            c.table_head_foreground = self.fg_muted;
            c.table_hover = self.bg2;
            c.table_active = self.bg2;
            c.table_active_border = self.accent;
            c.table_row_border = self.border;
            c.list = self.bg1;
            c.list_even = self.bg1;
            c.list_hover = self.bg2;
            c.list_active = self.bg2;
            c.list_active_border = self.accent;
            c.title_bar = self.bg1;
            c.title_bar_border = self.border;
            c.status_bar = self.bg2;
            c.status_bar_border = self.border;
            c.popover = self.bg1;
            c.popover_foreground = self.fg0;
            c.selection = hsla_with_alpha(self.accent, 0.22);
            c.caret = self.accent;
        });
    }
}

fn hsla_with_alpha(mut color: Hsla, a: f32) -> Hsla {
    color.a = a;
    color
}

fn parse_hex_hsla(hex: &str) -> Result<Hsla, String> {
    let clean = hex.trim().trim_start_matches('#');
    let rgba_u32 = match clean.len() {
        6 => {
            let rgb = u32::from_str_radix(clean, 16)
                .map_err(|e| format!("bad hex color '{hex}': {e}"))?;
            (rgb << 8) | 0xFF
        }
        8 => u32::from_str_radix(clean, 16).map_err(|e| format!("bad hex color '{hex}': {e}"))?,
        _ => return Err(format!("unsupported hex length in '{hex}'")),
    };
    let r = ((rgba_u32 >> 24) & 0xFF) as f32 / 255.0;
    let g = ((rgba_u32 >> 16) & 0xFF) as f32 / 255.0;
    let b = ((rgba_u32 >> 8) & 0xFF) as f32 / 255.0;
    let a = (rgba_u32 & 0xFF) as f32 / 255.0;
    Ok(Rgba { r, g, b, a }.into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SqlParseSummary {
    valid: bool,
    statement_count: usize,
    message: String,
}

fn analyze_sql(sql: &str) -> SqlParseSummary {
    if sql.trim().is_empty() {
        return SqlParseSummary {
            valid: true,
            statement_count: 0,
            message: "Empty buffer".to_string(),
        };
    }
    match pg_query::parse(sql, 0) {
        Ok(parsed) => {
            let count = parsed.protobuf.stmts.len();
            SqlParseSummary {
                valid: true,
                statement_count: count,
                message: format!("pg_query OK · {count} statement(s)"),
            }
        }
        Err(err) => SqlParseSummary {
            valid: false,
            statement_count: 0,
            message: format!("pg_query syntax error: {err}"),
        },
    }
}

/// Virtualized 100k-row delegate backed by deterministic on-the-fly row formatting.
struct SpikeTableDelegate {
    row_count: usize,
    ok_color: Hsla,
    warn_color: Hsla,
    accent_color: Hsla,
    muted_color: Hsla,
}

impl SpikeTableDelegate {
    fn new(row_count: usize, theme: &SentinelTheme) -> Self {
        Self {
            row_count,
            ok_color: theme.ok,
            warn_color: theme.warn,
            accent_color: theme.accent,
            muted_color: theme.fg_muted,
        }
    }

    fn cell_text(&self, row: usize, col: usize) -> SharedString {
        match col {
            0 => format!("{}", row + 1).into(),
            1 => format!("ORD-{:07}", 1_000_000 + row).into(),
            2 => match row % 4 {
                0 => "PAID",
                1 => "PENDING",
                2 => "ADJUDICATED",
                _ => "QUEUED",
            }
            .into(),
            3 => format!("${:.2}", ((row * 37) % 99_999) as f64 / 100.0).into(),
            _ => format!("2026-12-{:02}T10:{:02}:00Z", (row % 28) + 1, row % 60).into(),
        }
    }
}

impl TableDelegate for SpikeTableDelegate {
    fn columns_count(&self, _: &App) -> usize {
        5
    }

    fn rows_count(&self, _: &App) -> usize {
        self.row_count
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        match col_ix {
            0 => Column::new("id", "id  int8").width(px(100.)),
            1 => Column::new("ref", "order_ref  text").width(px(160.)),
            2 => Column::new("status", "status  text").width(px(140.)),
            3 => Column::new("amount", "amount  numeric")
                .width(px(130.))
                .text_right(),
            _ => Column::new("updated_at", "updated_at  timestamptz").width(px(220.)),
        }
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        div().id(("spike-row", row_ix))
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        Some(self.cell_text(row_ix, col_ix))
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let text = self.cell_text(row_ix, col_ix);
        if col_ix == 2 {
            let color = match row_ix % 4 {
                0 => self.ok_color,
                1 => self.warn_color,
                2 => self.accent_color,
                _ => self.muted_color,
            };
            div().text_color(color).child(text).into_any_element()
        } else {
            div().child(text).into_any_element()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RailSection {
    Sql,
    Search,
    History,
    Dashboard,
    Erd,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResultTab {
    Results,
    Explain,
    Chart,
    Messages,
}

struct QueryTab {
    title: &'static str,
    sql: &'static str,
}

const QUERY_TABS: [QueryTab; 3] = [
    QueryTab {
        title: "orders_audit.sql",
        sql: "SELECT id, order_ref, status, amount, updated_at\nFROM public.orders\nWHERE status IN ('PAID', 'ADJUDICATED')\nORDER BY id DESC\nLIMIT 100;\n",
    },
    QueryTab {
        title: "slow_claims.pgsql",
        sql: "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)\nSELECT c.claim_id, c.member_id, p.npi\nFROM claims.adjudications c\nJOIN providers.pharmacy p ON p.id = c.pharmacy_id\nWHERE c.created_at >= now() - interval '7 days';\n",
    },
    QueryTab {
        title: "index_health.sql",
        sql: "SELECT schemaname, relname, indexrelname, idx_scan,\n       pg_size_pretty(pg_relation_size(indexrelid)) AS idx_size\nFROM pg_stat_user_indexes\nWHERE idx_scan = 0\nORDER BY pg_relation_size(indexrelid) DESC;\n",
    },
];

const SCHEMA_TABLES: [(&str, &str); 7] = [
    ("orders", "604k"),
    ("order_items", "1.9M"),
    ("customers", "48.2k"),
    ("payments", "592k"),
    ("claims", "1.2M"),
    ("providers", "8.4k"),
    ("audit_events", "4.1M"),
];

struct SpikeApp {
    theme: SentinelTheme,
    editor: Entity<EditorState>,
    filter_input: Entity<InputState>,
    table: Entity<TableState<SpikeTableDelegate>>,
    sql_summary: SqlParseSummary,
    profile_summary: String,
    active_rail: RailSection,
    active_tab: usize,
    active_result_tab: ResultTab,
    selected_table: String,
    table_filter: String,
    sidebar_open: bool,
    ai_drawer_open: bool,
    smoke_mode: bool,
    smoke_scheduled: bool,
    startup_at: Instant,
    _subs: [Subscription; 2],
}

impl SpikeApp {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        theme: SentinelTheme,
        smoke_mode: bool,
        startup_at: Instant,
    ) -> Self {
        let initial_sql = QUERY_TABS[0].sql;
        let sql_summary = analyze_sql(initial_sql);

        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .default_value(initial_sql)
        });
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter tables..."));
        let table = cx.new(|cx| {
            TableState::new(
                SpikeTableDelegate::new(SAMPLE_ROW_COUNT, &theme),
                window,
                cx,
            )
            .cell_selectable(true)
        });

        let editor_sub = cx.subscribe(&editor, |this, ed, event, cx| {
            if matches!(event, InputEvent::Change) {
                let sql = ed.read(cx).value();
                this.sql_summary = analyze_sql(&sql);
                cx.notify();
            }
        });
        let filter_sub = cx.subscribe(&filter_input, |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.table_filter = input.read(cx).value().trim().to_ascii_lowercase();
                cx.notify();
            }
        });

        let sample_profile = ProfileConfig {
            host: Some("db.prod.internal".to_string()),
            port: Some(5432),
            dbname: Some("nexql_prod".to_string()),
            user: Some("readonly_analyst".to_string()),
            access_mode: Some("read".to_string()),
            ..Default::default()
        };
        let profile_summary = format!(
            "{}:{} · {}",
            sample_profile.host.as_deref().unwrap_or("-"),
            sample_profile.port.unwrap_or(5432),
            sample_profile.dbname.as_deref().unwrap_or("-"),
        );

        Self {
            theme,
            editor,
            filter_input,
            table,
            sql_summary,
            profile_summary,
            active_rail: RailSection::Sql,
            active_tab: 0,
            active_result_tab: ResultTab::Results,
            selected_table: "orders".to_string(),
            table_filter: String::new(),
            sidebar_open: true,
            ai_drawer_open: true,
            smoke_mode,
            smoke_scheduled: false,
            startup_at,
            _subs: [editor_sub, filter_sub],
        }
    }

    fn load_sql_into_editor(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        let owned = sql.to_string();
        self.editor.update(cx, |ed, cx| {
            ed.set_value(&owned, window, cx);
        });
        self.sql_summary = analyze_sql(sql);
        cx.notify();
    }

    fn render_top_chrome(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .h(px(34.))
            .px_3()
            .bg(self.theme.bg1)
            .border_b_1()
            .border_color(self.theme.border)
            .justify_between()
            .items_center()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .id("toggle-sidebar")
                            .px_1p5()
                            .py_1()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if self.sidebar_open {
                                self.theme.border_strong
                            } else {
                                self.theme.border
                            })
                            .bg(if self.sidebar_open {
                                self.theme.bg2
                            } else {
                                self.theme.bg1
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sidebar_open = !this.sidebar_open;
                                cx.notify();
                            }))
                            .child(Icon::new(LucideIcon::PanelLeft).size(px(14.))),
                    )
                    .child(
                        div()
                            .size(px(18.))
                            .bg(self.theme.accent)
                            .text_color(self.theme.accent_fg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .child("N"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.theme.fg_muted)
                            .child("NEXQL DESKTOP"),
                    )
                    .child(
                        h_flex()
                            .ml_2()
                            .px_2()
                            .py_0p5()
                            .bg(self.theme.bg0)
                            .border_1()
                            .border_color(self.theme.border)
                            .gap_1p5()
                            .items_center()
                            .child(div().size(px(6.)).bg(self.theme.ok))
                            .child(div().text_xs().child(self.profile_summary.clone())),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .bg(self.theme.prod_bg)
                            .text_color(self.theme.prod_fg)
                            .border_1()
                            .border_color(self.theme.err)
                            .text_xs()
                            .child("PROD"),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .bg(self.theme.bg0)
                            .text_color(self.theme.ok)
                            .border_1()
                            .border_color(self.theme.border_strong)
                            .text_xs()
                            .child("READ"),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        h_flex()
                            .px_2()
                            .py_0p5()
                            .bg(self.theme.bg0)
                            .border_1()
                            .border_color(self.theme.border)
                            .gap_1p5()
                            .items_center()
                            .text_xs()
                            .text_color(self.theme.fg_muted)
                            .child(Icon::new(LucideIcon::Command).size(px(12.)))
                            .child("K Palette"),
                    )
                    .child(
                        h_flex()
                            .id("toggle-ai-drawer")
                            .px_2()
                            .py_0p5()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if self.ai_drawer_open {
                                self.theme.accent
                            } else {
                                self.theme.border_strong
                            })
                            .bg(if self.ai_drawer_open {
                                self.theme.bg2
                            } else {
                                self.theme.bg0
                            })
                            .gap_1p5()
                            .items_center()
                            .text_xs()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ai_drawer_open = !this.ai_drawer_open;
                                cx.notify();
                            }))
                            .child(
                                Icon::new(LucideIcon::Bot)
                                    .size(px(13.))
                                    .text_color(self.theme.accent),
                            )
                            .child("Ask NexQL"),
                    ),
            )
    }

    fn render_activity_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let items = [
            (RailSection::Sql, LucideIcon::Terminal, "rail-sql"),
            (RailSection::Search, LucideIcon::Search, "rail-search"),
            (RailSection::History, LucideIcon::Clock, "rail-history"),
            (RailSection::Dashboard, LucideIcon::ChartBar, "rail-dash"),
            (RailSection::Erd, LucideIcon::GitFork, "rail-erd"),
        ];

        let mut rail = v_flex()
            .w(px(40.))
            .h_full()
            .bg(self.theme.bg1)
            .border_r_1()
            .border_color(self.theme.border)
            .py_2()
            .gap_1p5()
            .items_center();

        for (section, icon, id) in items {
            let active = self.active_rail == section;
            rail = rail.child(
                div()
                    .id(id)
                    .size(px(28.))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_1()
                    .border_color(if active {
                        self.theme.border_strong
                    } else {
                        self.theme.bg1
                    })
                    .bg(if active {
                        self.theme.bg0
                    } else {
                        self.theme.bg1
                    })
                    .text_color(if active {
                        self.theme.accent
                    } else {
                        self.theme.fg_muted
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_rail = section;
                        cx.notify();
                    }))
                    .child(Icon::new(icon).size(px(15.))),
            );
        }

        rail.child(div().flex_1()).child(
            div()
                .size(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .text_color(self.theme.fg_muted)
                .child(Icon::new(LucideIcon::Settings).size(px(15.))),
        )
    }

    fn render_schema_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut table_rows = v_flex().gap_0p5();
        for (idx, (table_name, rows)) in SCHEMA_TABLES.iter().enumerate() {
            if !self.table_filter.is_empty() && !table_name.contains(&self.table_filter) {
                continue;
            }
            let selected = self.selected_table == *table_name;
            let owned_name = (*table_name).to_string();
            table_rows = table_rows.child(
                h_flex()
                    .id(("schema-tbl", idx))
                    .px_2()
                    .py_1()
                    .cursor_pointer()
                    .justify_between()
                    .items_center()
                    .bg(if selected {
                        self.theme.bg2
                    } else {
                        self.theme.bg1
                    })
                    .border_l_2()
                    .border_color(if selected {
                        self.theme.accent
                    } else {
                        self.theme.bg1
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.selected_table = owned_name.clone();
                        let preview_sql = format!(
                            "SELECT *\nFROM public.{}\nORDER BY 1 DESC\nLIMIT 100;\n",
                            owned_name
                        );
                        this.load_sql_into_editor(&preview_sql, window, cx);
                    }))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(Icon::new(LucideIcon::Table).size(px(12.)).text_color(
                                if selected {
                                    self.theme.accent
                                } else {
                                    self.theme.fg_muted
                                },
                            ))
                            .child(div().text_xs().child(*table_name)),
                    )
                    .child(div().text_xs().text_color(self.theme.fg_muted).child(*rows)),
            );
        }

        v_flex()
            .size_full()
            .bg(self.theme.bg1)
            .border_r_1()
            .border_color(self.theme.border)
            .child(
                h_flex()
                    .h(px(30.))
                    .px_2p5()
                    .border_b_1()
                    .border_color(self.theme.border)
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.theme.fg_muted)
                            .child("CONNECTIONS"),
                    )
                    .child(div().text_xs().text_color(self.theme.fg_muted).child("3")),
            )
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(self.theme.border)
                    .child(Input::new(&self.filter_input).xsmall().cleanable(true)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .p_2()
                    .gap_2()
                    .child(
                        v_flex()
                            .bg(self.theme.bg0)
                            .border_1()
                            .border_color(self.theme.border_strong)
                            .p_2()
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                Icon::new(LucideIcon::Database)
                                                    .size(px(13.))
                                                    .text_color(self.theme.accent),
                                            )
                                            .child(div().text_xs().child("acme_prod")),
                                    )
                                    .child(
                                        div()
                                            .px_1()
                                            .border_1()
                                            .border_color(self.theme.ok)
                                            .text_color(self.theme.ok)
                                            .text_xs()
                                            .child("LIVE"),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .text_xs()
                                    .text_color(self.theme.fg_muted)
                                    .child(Icon::new(LucideIcon::ChevronDown).size(px(12.)))
                                    .child("public (7 tables)"),
                            )
                            .child(table_rows),
                    )
                    .child(
                        h_flex()
                            .px_2()
                            .py_1()
                            .border_1()
                            .border_color(self.theme.border)
                            .justify_between()
                            .items_center()
                            .text_xs()
                            .text_color(self.theme.fg_muted)
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(Icon::new(LucideIcon::ChevronRight).size(px(12.)))
                                    .child("staging_db"),
                            )
                            .child("STAGING"),
                    )
                    .child(
                        h_flex()
                            .px_2()
                            .py_1()
                            .border_1()
                            .border_color(self.theme.border)
                            .justify_between()
                            .items_center()
                            .text_xs()
                            .text_color(self.theme.fg_muted)
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(Icon::new(LucideIcon::ChevronRight).size(px(12.)))
                                    .child("local_dev"),
                            )
                            .child("DEV"),
                    ),
            )
    }

    fn render_center_workspace(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut tabs = h_flex()
            .h(px(30.))
            .bg(self.theme.bg1)
            .border_b_1()
            .border_color(self.theme.border);

        for (idx, tab) in QUERY_TABS.iter().enumerate() {
            let active = self.active_tab == idx;
            tabs = tabs.child(
                h_flex()
                    .id(("query-tab", idx))
                    .h_full()
                    .px_3()
                    .gap_2()
                    .items_center()
                    .cursor_pointer()
                    .border_r_1()
                    .border_color(self.theme.border)
                    .when(active, |el| {
                        el.bg(self.theme.bg0)
                            .border_t_2()
                            .border_color(self.theme.accent)
                            .text_color(self.theme.fg0)
                    })
                    .when(!active, |el| {
                        el.bg(self.theme.bg1).text_color(self.theme.fg_muted)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.active_tab = idx;
                        this.load_sql_into_editor(QUERY_TABS[idx].sql, window, cx);
                    }))
                    .child(Icon::new(LucideIcon::Code).size(px(12.)))
                    .child(div().text_xs().child(tab.title)),
            );
        }

        let toolbar = h_flex()
            .h(px(34.))
            .px_3()
            .bg(self.theme.bg0)
            .border_b_1()
            .border_color(self.theme.border)
            .justify_between()
            .items_center()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        h_flex()
                            .id("run-btn")
                            .px_2p5()
                            .py_1()
                            .cursor_pointer()
                            .bg(self.theme.accent)
                            .text_color(self.theme.accent_fg)
                            .gap_1p5()
                            .items_center()
                            .text_xs()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.active_result_tab = ResultTab::Results;
                                cx.notify();
                            }))
                            .child(Icon::new(LucideIcon::Play).size(px(11.)))
                            .child("Run"),
                    )
                    .child(
                        div()
                            .id("explain-btn")
                            .px_2()
                            .py_1()
                            .cursor_pointer()
                            .border_1()
                            .border_color(self.theme.border_strong)
                            .bg(self.theme.bg1)
                            .text_xs()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.active_result_tab = ResultTab::Explain;
                                cx.notify();
                            }))
                            .child("Explain"),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .border_1()
                            .border_color(self.theme.border)
                            .bg(self.theme.bg1)
                            .text_xs()
                            .text_color(self.theme.fg_muted)
                            .child("Format"),
                    ),
            )
            .child(
                h_flex()
                    .px_2()
                    .py_0p5()
                    .border_1()
                    .border_color(self.theme.border)
                    .bg(self.theme.bg1)
                    .gap_1p5()
                    .items_center()
                    .text_xs()
                    .text_color(self.theme.fg1)
                    .child(
                        Icon::new(LucideIcon::Database)
                            .size(px(11.))
                            .text_color(self.theme.accent),
                    )
                    .child("nexql_prod · public"),
            );

        let result_tabs_strip = h_flex()
            .h(px(30.))
            .px_3()
            .bg(self.theme.bg1)
            .border_b_1()
            .border_color(self.theme.border)
            .justify_between()
            .items_center()
            .child(
                h_flex()
                    .h_full()
                    .gap_4()
                    .items_center()
                    .child(self.result_tab_button("RESULTS", ResultTab::Results, cx))
                    .child(self.result_tab_button("EXPLAIN", ResultTab::Explain, cx))
                    .child(self.result_tab_button("CHART", ResultTab::Chart, cx))
                    .child(self.result_tab_button("MESSAGES", ResultTab::Messages, cx)),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_xs()
                    .text_color(self.theme.fg_muted)
                    .child(div().size(px(6.)).bg(self.theme.ok))
                    .child(format!("{SAMPLE_ROW_COUNT} virtual rows · 14 ms")),
            );

        let result_body = match self.active_result_tab {
            ResultTab::Results => div()
                .size_full()
                .bg(self.theme.bg0)
                .child(DataTable::new(&self.table).stripe(true))
                .into_any_element(),
            ResultTab::Explain => v_flex()
                .size_full()
                .bg(self.theme.bg0)
                .p_3()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(self.theme.accent)
                        .child("EXPLAIN (ANALYZE, BUFFERS) · Plan-First Preview"),
                )
                .child(
                    v_flex()
                        .p_2p5()
                        .bg(self.theme.bg1)
                        .border_1()
                        .border_color(self.theme.border_strong)
                        .gap_1p5()
                        .text_xs()
                        .child("Limit  (cost=0.43..14.80 rows=100) [actual=0.31ms]")
                        .child(
                            "  └─ Index Scan Backward using idx_orders_id_status on public.orders",
                        )
                        .child("       Filter: (status = ANY ('{PAID,ADJUDICATED}'::text[]))")
                        .child("       Buffers: shared hit=112"),
                )
                .into_any_element(),
            ResultTab::Chart => v_flex()
                .size_full()
                .bg(self.theme.bg0)
                .p_3()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(self.theme.accent)
                        .child("Status Distribution (100,000 rows)"),
                )
                .child(self.chart_bar_row("PAID", 0.85, self.theme.ok))
                .child(self.chart_bar_row("ADJUDICATED", 0.72, self.theme.accent))
                .child(self.chart_bar_row("PENDING", 0.45, self.theme.warn))
                .child(self.chart_bar_row("QUEUED", 0.30, self.theme.fg_muted))
                .into_any_element(),
            ResultTab::Messages => v_flex()
                .size_full()
                .bg(self.theme.bg0)
                .p_3()
                .gap_1p5()
                .text_xs()
                .child(
                    div()
                        .text_color(self.theme.ok)
                        .child("NOTICE: SET default_transaction_read_only = ON enforced"),
                )
                .child(
                    div()
                        .text_color(self.theme.fg1)
                        .child(self.sql_summary.message.clone()),
                )
                .into_any_element(),
        };

        let result_footer = h_flex()
            .h(px(28.))
            .px_3()
            .bg(self.theme.bg0)
            .border_t_1()
            .border_color(self.theme.border)
            .justify_between()
            .items_center()
            .child(
                div()
                    .text_xs()
                    .text_color(self.theme.fg_muted)
                    .child("Read-only session · HipaaStrict"),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .child(self.mini_tag("CSV"))
                    .child(self.mini_tag("JSON"))
                    .child(self.mini_tag("Parquet")),
            );

        v_flex()
            .size_full()
            .bg(self.theme.bg0)
            .child(tabs)
            .child(toolbar)
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("workspace-vertical-split")
                        .child(
                            resizable_panel().size(px(240.)).child(
                                div().size_full().bg(self.theme.bg0).child(
                                    Editor::new(&self.editor).h(relative(1.0)).bordered(false),
                                ),
                            ),
                        )
                        .child(
                            resizable_panel().child(
                                v_flex()
                                    .size_full()
                                    .bg(self.theme.bg1)
                                    .border_t_1()
                                    .border_color(self.theme.border_strong)
                                    .child(result_tabs_strip)
                                    .child(div().flex_1().min_h_0().child(result_body))
                                    .child(result_footer),
                            ),
                        ),
                ),
            )
    }

    fn result_tab_button(
        &self,
        label: &'static str,
        tab: ResultTab,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.active_result_tab == tab;
        div()
            .id(("res-tab", tab as usize))
            .h_full()
            .flex()
            .items_center()
            .cursor_pointer()
            .text_xs()
            .text_color(if active {
                self.theme.fg0
            } else {
                self.theme.fg_muted
            })
            .when(active, |el| el.border_b_2().border_color(self.theme.accent))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.active_result_tab = tab;
                cx.notify();
            }))
            .child(label)
    }

    fn chart_bar_row(&self, label: &'static str, pct: f32, color: Hsla) -> impl IntoElement {
        h_flex()
            .gap_3()
            .items_center()
            .text_xs()
            .child(div().w(px(100.)).text_color(self.theme.fg1).child(label))
            .child(
                div()
                    .flex_1()
                    .h(px(14.))
                    .bg(self.theme.bg1)
                    .border_1()
                    .border_color(self.theme.border)
                    .child(div().h_full().w(relative(pct)).bg(color)),
            )
    }

    fn mini_tag(&self, label: &'static str) -> impl IntoElement {
        h_flex()
            .px_1p5()
            .py_0p5()
            .bg(self.theme.bg1)
            .border_1()
            .border_color(self.theme.border_strong)
            .text_xs()
            .text_color(self.theme.fg1)
            .gap_1()
            .items_center()
            .child(Icon::new(LucideIcon::Download).size(px(10.)))
            .child(label)
    }

    fn render_ai_drawer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let prompts = [
            (
                "Why is public.orders slow?",
                "EXPLAIN (ANALYZE, BUFFERS)\nSELECT id, order_ref, status\nFROM public.orders\nWHERE status = 'PENDING'\nORDER BY updated_at DESC\nLIMIT 50;\n",
            ),
            (
                "Find unused indexes",
                "SELECT indexrelname, idx_scan\nFROM pg_stat_user_indexes\nWHERE schemaname = 'public' AND idx_scan = 0;\n",
            ),
        ];

        let mut prompt_list = v_flex().gap_1p5();
        for (idx, (title, sql)) in prompts.iter().enumerate() {
            let sql_str = *sql;
            prompt_list = prompt_list.child(
                div()
                    .id(("ai-prompt", idx))
                    .px_2p5()
                    .py_1p5()
                    .cursor_pointer()
                    .bg(self.theme.bg0)
                    .border_1()
                    .border_color(self.theme.border_strong)
                    .text_xs()
                    .text_color(self.theme.fg1)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.load_sql_into_editor(sql_str, window, cx);
                    }))
                    .child(*title),
            );
        }

        v_flex()
            .size_full()
            .bg(self.theme.bg1)
            .border_l_1()
            .border_color(self.theme.border)
            .child(
                h_flex()
                    .h(px(30.))
                    .px_2p5()
                    .border_b_1()
                    .border_color(self.theme.border)
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Icon::new(LucideIcon::Sparkles)
                                    .size(px(13.))
                                    .text_color(self.theme.accent),
                            )
                            .child(div().text_xs().child("NEXQL PLANNER")),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .border_1()
                            .border_color(self.theme.ok)
                            .text_color(self.theme.ok)
                            .text_xs()
                            .child("HIPAA · READ"),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .p_2p5()
                    .gap_3()
                    .child(
                        v_flex()
                            .pl_2p5()
                            .border_l_2()
                            .border_color(self.theme.border_strong)
                            .gap_1p5()
                            .text_xs()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .text_color(self.theme.ok)
                                    .child(Icon::new(LucideIcon::Check).size(px(11.)))
                                    .child("pg_query AST verified"),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .text_color(self.theme.fg_muted)
                                    .child(Icon::new(LucideIcon::Activity).size(px(11.)))
                                    .child("nexql-index: orders (604k rows)"),
                            ),
                    )
                    .child(
                        v_flex()
                            .p_2p5()
                            .bg(self.theme.bg0)
                            .border_1()
                            .border_color(self.theme.border)
                            .gap_1p5()
                            .text_xs()
                            .child(
                                div()
                                    .text_color(self.theme.accent)
                                    .child("Plan-First Recommendation"),
                            )
                            .child(
                                div()
                                    .text_color(self.theme.fg1)
                                    .child("Schema-only context active. Click a prompt below to load a plan check into the editor:"),
                            ),
                    )
                    .child(prompt_list),
            )
            .child(
                v_flex()
                    .m_2()
                    .bg(self.theme.bg0)
                    .border_1()
                    .border_color(self.theme.border_strong)
                    .child(
                        div()
                            .px_2p5()
                            .py_2()
                            .text_xs()
                            .text_color(self.theme.fg_muted)
                            .child("Ask about public.orders…"),
                    )
                    .child(
                        h_flex()
                            .px_2p5()
                            .py_1()
                            .border_t_1()
                            .border_color(self.theme.border)
                            .justify_between()
                            .text_xs()
                            .text_color(self.theme.fg_muted)
                            .child("claude-sonnet · HipaaStrict")
                            .child("⌘↵"),
                    ),
            )
    }

    fn render_status_bar(&self) -> impl IntoElement {
        let status_dot = if self.sql_summary.valid {
            self.theme.ok
        } else {
            self.theme.err
        };

        h_flex()
            .h(px(24.))
            .px_3()
            .bg(self.theme.bg2)
            .border_t_1()
            .border_color(self.theme.border)
            .justify_between()
            .items_center()
            .text_xs()
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(div().size(px(6.)).bg(status_dot))
                            .child("CONNECTED"),
                    )
                    .child(div().text_color(self.theme.fg_muted).child("POSTGRESQL 17"))
                    .child(
                        div()
                            .text_color(if self.sql_summary.valid {
                                self.theme.fg1
                            } else {
                                self.theme.err
                            })
                            .child(self.sql_summary.message.clone()),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .text_color(self.theme.fg_muted)
                    .child("MCP ON (UDS)")
                    .child("UTF-8")
                    .child(self.theme.name.clone())
                    .child("gpui-kit 0.13"),
            )
    }
}

impl Render for SpikeApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.smoke_mode && !self.smoke_scheduled {
            self.smoke_scheduled = true;
            let startup_at = self.startup_at;
            window.on_next_frame(move |_window, cx| {
                let elapsed_ms = startup_at.elapsed().as_millis();
                let rss_mb = read_vm_rss_mb().unwrap_or(0.0);
                println!("first_frame_ms={elapsed_ms} vm_rss_mb={rss_mb:.2}");
                cx.quit();
            });
        }

        let mut split = h_resizable("main-layout");
        if self.sidebar_open {
            split = split.child(
                resizable_panel()
                    .size(px(230.))
                    .size_range(px(170.)..px(380.))
                    .fixed()
                    .child(self.render_schema_sidebar(cx)),
            );
        }
        split = split.child(resizable_panel().child(self.render_center_workspace(cx)));
        if self.ai_drawer_open {
            split = split.child(
                resizable_panel()
                    .size(px(270.))
                    .size_range(px(210.)..px(420.))
                    .fixed()
                    .child(self.render_ai_drawer(cx)),
            );
        }

        v_flex()
            .size_full()
            .bg(self.theme.bg0)
            .text_color(self.theme.fg0)
            .child(self.render_top_chrome(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_activity_rail(cx))
                    .child(div().flex_1().min_w_0().h_full().child(split)),
            )
            .child(self.render_status_bar())
    }
}

fn read_vm_rss_mb() -> Option<f64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: f64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb / 1024.0);
        }
    }
    None
}

fn print_gpu_info() {
    println!("=== NexQL Desktop Phase 0 GPU & Session Diagnostics ===");
    for var in [
        "XDG_SESSION_TYPE",
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "DRI_PRIME",
        "VK_ICD_FILENAMES",
    ] {
        let val = std::env::var(var).unwrap_or_else(|_| "<unset>".to_string());
        println!("{var}={val}");
    }

    println!("\n-- /dev/dri --");
    match fs::read_dir("/dev/dri") {
        Ok(entries) => {
            let mut names: Vec<String> = entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            for name in names {
                println!("  /dev/dri/{name}");
            }
        }
        Err(err) => println!("  unavailable: {err}"),
    }

    println!("\n-- Vulkan ICD manifests --");
    for dir in ["/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d"] {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.filter_map(|e| e.ok()) {
                println!("  {}", entry.path().display());
            }
        }
    }

    println!("\n-- vulkaninfo --summary --");
    match Command::new("vulkaninfo").arg("--summary").output() {
        Ok(out) if out.status.success() => {
            print!("{}", String::from_utf8_lossy(&out.stdout));
        }
        Ok(out) => {
            println!(
                "vulkaninfo exited {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Err(err) => println!("vulkaninfo not available: {err}"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--gpu-info") {
        print_gpu_info();
        return;
    }

    let smoke_mode = args.iter().any(|a| a == "--smoke-exit-after-first-frame");
    let startup_at = Instant::now();

    gpui_kit::application()
        .with_assets(AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let theme = SentinelTheme::load_default();
            theme.apply_to_gpui(cx);

            let bounds = gpui_kit::Bounds::centered(None, size(px(1440.), px(900.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| SpikeApp::new(window, cx, theme, smoke_mode, startup_at))
                },
            )
            .detach_and_log_err(cx);
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexql_conn::ConfigFile;

    #[test]
    fn pg_query_parses_multi_statement_and_catches_error() {
        let ok = analyze_sql("SELECT 1; SELECT count(*) FROM pg_class;");
        assert!(ok.valid);
        assert_eq!(ok.statement_count, 2);

        let bad = analyze_sql("SELECT FROM WHERE;");
        assert!(!bad.valid);
        assert!(bad.message.contains("syntax error"));
    }

    #[test]
    fn nexql_conn_profile_round_trips_toml() {
        let mut cfg = ConfigFile {
            default_profile: Some("prod".to_string()),
            ..Default::default()
        };
        cfg.profiles.insert(
            "prod".to_string(),
            ProfileConfig {
                host: Some("127.0.0.1".to_string()),
                port: Some(5432),
                dbname: Some("app".to_string()),
                user: Some("postgres".to_string()),
                access_mode: Some("read".to_string()),
                ..Default::default()
            },
        );
        let serialized = toml::to_string(&cfg).expect("serialize ConfigFile");
        let decoded: ConfigFile = toml::from_str(&serialized).expect("deserialize ConfigFile");
        assert_eq!(decoded.default_profile.as_deref(), Some("prod"));
        let prod = decoded.profiles.get("prod").expect("prod profile present");
        assert_eq!(prod.dbname.as_deref(), Some("app"));
        assert_eq!(prod.access_mode.as_deref(), Some("read"));
    }

    #[test]
    fn sentinel_prod_theme_parses_expected_colors() {
        let theme = SentinelTheme::from_json_str(EMBEDDED_SENTINEL_PROD)
            .expect("Sentinel Prod theme should parse");
        assert_eq!(theme.name, "NexQL Sentinel Prod");
        assert_eq!(theme.bg0, parse_hex_hsla("#0B0E14").expect("valid hex"));
        assert_eq!(theme.bg1, parse_hex_hsla("#161B22").expect("valid hex"));
        assert_eq!(theme.accent, parse_hex_hsla("#E0A4CC").expect("valid hex"));
    }
}
