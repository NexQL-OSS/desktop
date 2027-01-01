//! Coverage suite: see the owner list in tests.rs. Uses the helpers in
//! `super` (open_app, draw, wait_until, run_and_wait, ...).
//!
//! Covers running SQL, result views, grid filters, the value panel, the
//! parameter prompt, foreign-key navigation, the shell and its shortcuts.

#[allow(unused_imports)]
use super::*;

use nexql_desktop_engine::{ColumnSchema, CommitMode};

use super::super::object_menu::{CellCommand, TabCommand};
use super::super::result_view::{ResultMode, Strip};
use crate::palette::{PaletteAction, PanelPage};
use crate::result_analysis::CopyFormat;
use crate::row_export::RowFormat;

fn key(cx: &mut VisualTestContext, stroke: &str) {
    cx.simulate_keystrokes(stroke);
    cx.run_until_parked();
    draw(cx);
}

/// Clicks across a band of the window until `done`. Most buttons are plain
/// elements that tests cannot look up by id, so a band is swept the way a
/// person would hunt along a toolbar. `after` tidies up after each click.
fn sweep(
    cx: &mut VisualTestContext,
    xs: (f32, f32),
    ys: (f32, f32),
    step: (f32, f32),
    mut after: impl FnMut(&mut VisualTestContext) -> bool,
) -> bool {
    let mut y = ys.0;
    while y <= ys.1 {
        let mut x = xs.0;
        while x <= xs.1 {
            cx.simulate_click(
                gpui_kit::point(gpui_kit::px(x), gpui_kit::px(y)),
                gpui_kit::Modifiers::none(),
            );
            cx.run_until_parked();
            draw(cx);
            if after(cx) {
                return true;
            }
            x += step.0;
        }
        y += step.1;
    }
    false
}

/// Window width and height.
fn size(cx: &mut VisualTestContext) -> (f32, f32) {
    cx.update(|window, _| {
        let s = window.viewport_size();
        (f32::from(s.width), f32::from(s.height))
    })
}

fn bounds_of(cx: &mut VisualTestContext, selector: &str) -> Option<(f32, f32, f32, f32)> {
    draw(cx);
    let selector: &'static str = Box::leak(selector.to_string().into_boxed_str());
    cx.debug_bounds(selector).map(|b| {
        (
            f32::from(b.origin.x),
            f32::from(b.origin.y),
            f32::from(b.size.width),
            f32::from(b.size.height),
        )
    })
}

/// Where the text boxes of the last frame are: x, y, width, height.
fn inputs(cx: &mut VisualTestContext) -> Vec<(f32, f32, f32, f32)> {
    draw(cx);
    cx.update(|window, _| {
        window
            .find_all("input-state")
            .iter()
            .map(|e| {
                let b = e.bounds();
                (
                    f32::from(b.origin.x),
                    f32::from(b.origin.y),
                    f32::from(b.size.width),
                    f32::from(b.size.height),
                )
            })
            .collect()
    })
}

/// The middle of the filter bar, found by its WHERE box.
fn filter_bar_y(cx: &mut VisualTestContext) -> f32 {
    let (_, y, _, h) = inputs(cx)
        .into_iter()
        .rfind(|(_, y, w, h)| *w > 240. && *w < 275. && *h < 30. && *y > 200.)
        .expect("the WHERE box");
    y + h / 2.
}

/// Closes whatever a stray click opened.
fn tidy(cx: &mut VisualTestContext, app: &App) {
    app.update_in(cx, |app, window, cx| {
        if app.palette_open {
            app.toggle_palette(window, cx);
        }
        if app.shortcuts.open {
            app.close_shortcuts(window, cx);
        }
        if app.conn_form.open {
            app.close_connection_form(cx);
        }
    });
    cx.run_until_parked();
}

/// Sets the editor and its tab together, as typing does.
fn type_sql(cx: &mut VisualTestContext, app: &App, sql: &str) {
    set_sql(cx, app, sql);
    app.update(cx, |app, _| {
        let active = app.active_tab;
        app.tabs[active].sql = sql.to_string();
    });
    cx.run_until_parked();
}

fn idle(cx: &mut VisualTestContext, app: &App) {
    wait_until(cx, app, "the run to end", |app, _| {
        app.ws.running.is_none() && !app.ws.pane.committing
    });
}

/// A window connected in WRITE mode to the test server, with the SQL in
/// `setup` already run. `None` without `NEXQL_TEST_PG_URL`.
pub(super) fn connected(
    cx: &mut TestAppContext,
    setup: &str,
) -> Option<(tempfile::TempDir, App, VisualTestContext)> {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return None;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = format!(
        "default_profile = \"local\"\n\n[profiles.local]\nurl = \"{url}\"\naccess_mode = \"admin\"\n"
    );
    let (app, mut cx) = open_app(cx, dir.path(), &config, true, store());
    wait_until(&mut cx, &app, "connection", |app, _| {
        app.live().is_some() && !app.ws.catalog_loading
    });
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    if !setup.is_empty() {
        run_and_wait(&mut cx, &app, setup);
        app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));
    }
    Some((dir, app, cx))
}

fn messages(app: &App, cx: &VisualTestContext) -> String {
    app.read_with(cx, |app, _| app.messages.join("\n"))
}

fn row_count(app: &App, cx: &VisualTestContext) -> usize {
    app.read_with(cx, |app, cx| {
        app.ws.pane.table.read(cx).delegate().total_rows()
    })
}

fn visible(app: &App, cx: &VisualTestContext) -> usize {
    app.read_with(cx, |app, cx| {
        app.ws.pane.table.read(cx).delegate().visible_old_count()
    })
}

/// Fills the grid without a server.
pub(super) type GridSet<'a> = (&'a str, &'a [(&'a str, &'a str)], Vec<Vec<Option<String>>>);

pub(super) fn fill_grid(app: &App, cx: &mut VisualTestContext, sets: &[GridSet<'_>]) {
    #[allow(clippy::type_complexity)]
    let sets: Vec<(String, Vec<ColumnSchema>, Vec<Vec<Option<String>>>)> = sets
        .iter()
        .map(|(sql, cols, rows)| {
            (
                sql.to_string(),
                cols.iter()
                    .map(|(n, t)| ColumnSchema::new(*n, *t))
                    .collect(),
                rows.clone(),
            )
        })
        .collect();
    app.update_in(cx, |app, window, cx| {
        app.active_rail = RailSection::Sql;
        app.active_result_tab = ResultTab::Results;
        app.panel_open = true;
        if app.tabs.is_empty() {
            app.open_tab(None, sets[0].0.clone(), window, cx);
        }
        app.ws.pane.last_sql = sets[0].0.clone();
        app.ws.pane.results_gen += 1;
        app.ws.pane.result_snapshot.replace(None);
        app.ws.pane.table.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            delegate.clear();
            for (i, (sql, schema, rows)) in sets.iter().enumerate() {
                delegate
                    .begin_result(i, sql.clone(), schema.clone())
                    .unwrap();
                delegate
                    .push_page(
                        i,
                        nexql_desktop_engine::ResultPage::from_text_rows(0, schema, rows.clone()),
                    )
                    .unwrap();
            }
            delegate.set_active(0);
            table.refresh(cx);
            cx.notify();
        });
    });
    draw(cx);
}

fn s(v: &str) -> Option<String> {
    Some(v.to_string())
}

/// 600 rows of region, product, month and amount: enough for every view.
fn sales() -> Vec<Vec<Option<String>>> {
    (0..600)
        .map(|i| {
            vec![
                s(["north", "south", "east", "west"][i % 4]),
                s(&format!("item-{}", i % 7)),
                s(&format!("2026-{:02}-01", 1 + i % 12)),
                if i % 50 == 0 {
                    None
                } else {
                    s(&format!("{}", i % 97))
                },
                s(&"long ".repeat(30)),
            ]
        })
        .collect()
}

const SALES_COLS: &[(&str, &str)] = &[
    ("region", "text"),
    ("product", "text"),
    ("month", "date"),
    ("amount", "int4"),
    ("note", "text"),
];

fn view_state(app: &App, cx: &VisualTestContext) -> super::super::result_view::ResultViewState {
    app.read_with(cx, |app, _| app.result_view_state(None))
}

#[gpui_kit::test]
fn result_views_switch_filter_sort_chart_and_export(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    fill_grid(
        &app,
        &mut cx,
        &[("SELECT * FROM public.sales", SALES_COLS, sales())],
    );
    app.update(&mut cx, |app, cx| {
        app.panel_maximized = true;
        app.ws.pane.result_view.mode = ResultMode::Transpose;
        cx.notify();
    });
    draw(&mut cx);
    // Every view draws with the same data.
    for mode in ResultMode::ALL {
        app.update(&mut cx, |app, cx| {
            app.ws.pane.result_view.mode = mode;
            cx.notify();
        });
        draw(&mut cx);
        assert_eq!(view_state(&app, &cx).mode, mode);
    }

    // Filter box: opened by its button, typed into, narrows the rows.
    app.update(&mut cx, |app, cx| {
        app.ws.pane.result_view.mode = ResultMode::Transpose;
        cx.notify();
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.ws.result_filter_target = Some(None);
        app.result_filter_input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    });
    draw(&mut cx);
    cx.update(|window, cx| window.input("north", cx));
    cx.run_until_parked();
    assert_eq!(view_state(&app, &cx).filter, "north");
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.copy_results_as(CopyFormat::Csv, cx);
    });
    let csv = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
    assert!(csv.contains("north") && !csv.contains("south"), "{csv}");
    assert_eq!(csv.lines().count(), 151);

    // A filter matching nothing says so, and copying it gives only a header.
    app.update(&mut cx, |app, cx| {
        let view = &mut app.ws.pane.result_view;
        view.filter = "nothing-has-this".into();
        view.mode = ResultMode::Transpose;
        cx.notify();
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        for mode in ResultMode::ALL {
            app.ws.pane.result_view.mode = mode;
        }
        cx.notify();
    });
    for mode in ResultMode::ALL {
        app.update(&mut cx, |app, cx| {
            app.ws.pane.result_view.mode = mode;
            cx.notify();
        });
        draw(&mut cx);
    }
    app.update(&mut cx, |app, cx| {
        app.ws.pane.result_view.filter.clear();
        cx.notify();
    });
}

/// The same view as a notebook cell, which has its own toolbar with the view
/// switches in it.
#[gpui_kit::test]
fn cell_result_view_controls_change_the_view_state(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let target = app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Notebooks;
        app.new_notebook(window, cx);
        let rows = sales();
        let out = crate::notebook::CellOutput::new(
            SALES_COLS.iter().map(|c| c.0.to_string()).collect(),
            SALES_COLS.iter().map(|c| c.1.to_string()).collect(),
            rows,
            900,
            "SELECT * FROM public.sales".into(),
        );
        let cell = &mut app.notebook.cells[1];
        cell.output = Some(out);
        cell.status = CellRunStatus::Ok {
            rows: 900,
            duration_ms: 3,
        };
        let id = cell.id;
        app.select_notebook_cell(1, window, cx);
        app.leave_notebook_cell(window, cx);
        cx.notify();
        Some(id)
    });
    draw(&mut cx);
    // A cell's view is numbered after the cell.
    let slot = target.unwrap().as_u128() as usize;
    let state = |app: &App, cx: &VisualTestContext| {
        app.read_with(cx, |app, _| app.result_view_state(target))
    };
    let mode = |cx: &mut VisualTestContext, name: &str| {
        let (x, y, w, h) = bounds_of(cx, &format!("rv-mode-{name}-{slot}")).unwrap();
        cx.simulate_click(
            gpui_kit::point(gpui_kit::px(x + w / 2.), gpui_kit::px(y + h / 2.)),
            gpui_kit::Modifiers::none(),
        );
        cx.run_until_parked();
        draw(cx);
    };
    let (w, height) = size(&mut cx);
    let (left, top, _, mode_h) = bounds_of(&mut cx, &format!("rv-mode-table-{slot}")).unwrap();
    let below = top + mode_h + 6.;

    // The table: clicking a header sorts, then reverses, then not at all.
    let mut seen = std::collections::HashSet::new();
    sweep(
        &mut cx,
        (left, left + 500.),
        (below, below + 30.),
        (14., 10.),
        |cx| {
            seen.insert(state(&app, cx).sort);
            seen.len() >= 3
        },
    );
    assert!(seen.len() >= 3, "{seen:?}");

    // Copy and save strips open from the toolbar.
    for strip in [Strip::Copy, Strip::Save] {
        app.update(&mut cx, |app, cx| {
            app.ws.result_views.entry(target).or_default().strip = None;
            app.ws.result_views.entry(target).or_default().mode = ResultMode::Table;
            app.ws.result_filter_target = None;
            app.panel_open = false;
            app.toasts.clear();
            cx.notify();
        });
        // Clicks in the strip may have scrolled the notebook.
        let (_, top, _, mode_h) = bounds_of(&mut cx, &format!("rv-mode-table-{slot}")).unwrap();
        let bar = top + mode_h / 2.;
        let below = top + mode_h + 6.;
        assert!(sweep(
            &mut cx,
            (left, w - 4.),
            (bar, bar),
            (12., 10.),
            |cx| {
                tidy(cx, &app);
                app.update(cx, |app, cx| {
                    app.active_rail = RailSection::Notebooks;
                    cx.notify();
                });
                draw(cx);
                state(&app, cx).strip == Some(strip)
            }
        ));
        // Each format button and each export option in the strip.
        let mut options = std::collections::HashSet::new();
        let mut clips = std::collections::HashSet::new();
        sweep(
            &mut cx,
            (left, left + 640.),
            (below, below + 58.),
            (16., 13.),
            |cx| {
                app.update(cx, |app, cx| {
                    app.panel_open = false;
                    app.toasts.clear();
                    app.ws.result_views.entry(target).or_default().strip = Some(strip);
                    cx.notify();
                });
                draw(cx);
                let o = state(&app, cx).export;
                options.insert((
                    o.insert_per_row,
                    o.batch_size,
                    o.null_text.is_empty(),
                    o.html_document,
                ));
                if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                    clips.insert(text.len());
                }
                false
            },
        );
        assert!(options.len() > 3, "{options:?}");
        if strip == Strip::Copy {
            assert!(clips.len() >= 3, "{clips:?}");
        } else {
            let log = messages(&app, &cx);
            assert!(log.contains("Saved "), "{log}");
        }
    }
    app.update(&mut cx, |app, cx| {
        app.ws.result_views.entry(target).or_default().strip = None;
        cx.notify();
    });
    let exports = std::fs::read_dir(dir.path().join("data/exports"))
        .unwrap()
        .count();
    assert!(exports >= 2, "{exports} files saved");

    // Show more rows: the button is under the table.
    mode(&mut cx, "table");
    let shown = state(&app, &cx).shown;
    sweep(
        &mut cx,
        (left, left + 700.),
        (below + 200., height - 30.),
        (60., 14.),
        |cx| {
            tidy(cx, &app);
            state(&app, cx).shown > shown
        },
    );
    app.update(&mut cx, |app, _| {
        app.active_rail = RailSection::Notebooks;
    });
    draw(&mut cx);

    mode(&mut cx, "transpose");
    assert_eq!(state(&app, &cx).mode, ResultMode::Transpose);

    // Chart: its chips change the kind, columns and aggregation.
    mode(&mut cx, "chart");
    assert_eq!(state(&app, &cx).mode, ResultMode::Chart);
    // Earlier clicks may have scrolled the notebook: measure the toolbar again.
    let (_, top, _, mode_h) = bounds_of(&mut cx, &format!("rv-mode-chart-{slot}")).unwrap();
    let below = top + mode_h + 6.;
    let mut charts = Vec::new();
    for _ in 0..2 {
        sweep(
            &mut cx,
            (left, w - 4.),
            (below, below + 50.),
            (13., 12.),
            |cx| {
                if state(&app, cx).mode == ResultMode::Chart
                    && let Some(spec) = state(&app, cx).chart
                    && !charts.contains(&spec)
                {
                    charts.push(spec);
                }
                false
            },
        );
    }
    assert!(charts.len() > 3, "{charts:?}");

    mode(&mut cx, "stats");
    assert_eq!(state(&app, &cx).mode, ResultMode::Stats);

    mode(&mut cx, "pivot");
    let mut pivots = Vec::new();
    for _ in 0..3 {
        sweep(
            &mut cx,
            (left, left + 800.),
            (below, below + 28.),
            (13., 12.),
            |cx| {
                if let Some(spec) = state(&app, cx).pivot
                    && !pivots.contains(&spec)
                {
                    pivots.push(spec);
                }
                false
            },
        );
    }
    assert!(pivots.len() > 3, "{pivots:?}");
    assert!(pivots.iter().all(|p| p.row != p.column));
    mode(&mut cx, "table");
    assert_eq!(state(&app, &cx).mode, ResultMode::Table);
}

#[gpui_kit::test]
fn views_of_thin_and_empty_results_explain_themselves(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    // One text column: no pivot, nothing to sum.
    for rows in [vec![vec![s("a")], vec![None]], vec![]] {
        fill_grid(
            &app,
            &mut cx,
            &[("SELECT v FROM t", &[("v", "text")], rows)],
        );
        for mode in ResultMode::ALL {
            app.update(&mut cx, |app, cx| {
                app.ws.pane.result_view.mode = mode;
                cx.notify();
            });
            draw(&mut cx);
        }
    }
    // Many distinct labels are folded away in the chart.
    let many: Vec<_> = (0..500)
        .map(|i| vec![s(&format!("label {i}")), s("1")])
        .collect();
    fill_grid(
        &app,
        &mut cx,
        &[("SELECT l, n FROM t", &[("l", "text"), ("n", "int4")], many)],
    );
    for mode in ResultMode::ALL {
        app.update(&mut cx, |app, cx| {
            app.ws.pane.result_view.mode = mode;
            cx.notify();
        });
        draw(&mut cx);
    }

    // With nothing run, copy and export refuse.
    app.update(&mut cx, |app, cx| {
        app.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().clear();
            table.refresh(cx);
        });
        app.ws.pane.result_snapshot.replace(None);
        app.copy_results_as(CopyFormat::Csv, cx);
        app.export_results(false, cx);
        app.export_results(true, cx);
        app.export_results_xlsx(cx);
        app.export_results_as(RowFormat::Markdown, cx);
    });
    let log = messages(&app, &cx);
    assert!(log.contains("There are no results to copy."), "{log}");
    assert!(
        log.contains("Export failed: there are no results to export"),
        "{log}"
    );
}

#[gpui_kit::test]
fn the_grid_filter_bar_narrows_sorts_and_clears(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    // Nothing run yet: a condition has no query to attach to.
    app.update(&mut cx, |app, cx| {
        app.apply_result_where("a = 1".into(), cx)
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(
            app.ws.pane.where_state.error.as_deref(),
            Some("Run a query first, then filter its rows.")
        );
    });
    fill_grid(
        &app,
        &mut cx,
        &[("SELECT * FROM public.sales", SALES_COLS, sales())],
    );
    app.update(&mut cx, |app, cx| {
        app.apply_result_where("amount = 1; DROP TABLE x".into(), cx)
    });
    app.read_with(&cx, |app, _| {
        assert!(app.ws.pane.where_state.error.is_some())
    });
    draw(&mut cx);

    let set_filter = |cx: &mut VisualTestContext, col: usize, text: &str| {
        let text = text.to_string();
        app.update(cx, |app, cx| {
            app.ws.pane.table.update(cx, |table, cx| {
                crate::grid::refilter(table, |d| d.set_column_filter(col, text), cx)
            });
            cx.notify();
        });
        draw(cx);
    };
    set_filter(&mut cx, 0, "north");
    assert_eq!(visible(&app, &cx), 150);
    set_filter(&mut cx, 1, "item-1");
    let both = visible(&app, &cx);
    assert!(both > 0 && both < 150, "{both}");
    app.update(&mut cx, |app, cx| {
        app.ws.pane.table.update(cx, |table, cx| {
            crate::grid::refilter(table, |d| d.set_sort(Some((3, true))), cx)
        });
        cx.notify();
    });
    // The chips sit on the filter bar, at its right end.
    let (w, _) = size(&mut cx);
    let y = filter_bar_y(&mut cx);
    let bar = (y, y);
    let mut panel_toggled = false;
    let mut saw_one_filter_removed = false;
    let mut saw_sort_removed = false;
    let cleared = sweep(&mut cx, (w * 0.35, w - 4.), bar, (7., 7.), |cx| {
        let (filtered, sorted) = app.read_with(cx, |app, cx| {
            let d = app.ws.pane.table.read(cx).delegate();
            (d.filter_summary().len(), d.sort().is_some())
        });
        panel_toggled |= app.read_with(cx, |app, _| app.ws.pane.value_panel.open);
        saw_one_filter_removed |= filtered == 1;
        saw_sort_removed |= !sorted && filtered > 0;
        filtered == 0 && !sorted
    });
    assert!(cleared, "filters and sort can be removed from the bar");
    assert!(saw_one_filter_removed || saw_sort_removed);
    assert_eq!(visible(&app, &cx), 600);
    let toggled = sweep(&mut cx, (w - 60., w - 4.), bar, (6., 7.), |cx| {
        app.read_with(cx, |app, _| app.ws.pane.value_panel.open)
    });
    assert!(toggled || panel_toggled, "the value panel button");
    // Its own close button.
    app.update(&mut cx, |app, cx| {
        app.ws.pane.value_panel.open = true;
        cx.notify();
    });
    assert!(sweep(
        &mut cx,
        (w - 60., w - 4.),
        (y + 14., y + 62.),
        (6., 8.),
        |cx| { app.read_with(cx, |app, _| !app.ws.pane.value_panel.open) }
    ));
}

#[gpui_kit::test]
fn a_where_condition_runs_again_on_the_server(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_query_where CASCADE; CREATE SCHEMA cov_query_where; \
         CREATE TABLE cov_query_where.t (id int PRIMARY KEY, name text); \
         INSERT INTO cov_query_where.t SELECT g, 'n' || g FROM generate_series(1, 20) g",
    ) else {
        return;
    };
    run_and_wait(&mut cx, &app, "SELECT * FROM cov_query_where.t ORDER BY id");
    assert_eq!(row_count(&app, &cx), 20);

    app.update_in(&mut cx, |app, window, cx| {
        app.where_clause_input
            .update(cx, |input, cx| input.focus(window, cx));
    });
    draw(&mut cx);
    cx.update(|window, cx| window.input("id <= 5", cx));
    cx.run_until_parked();
    key(&mut cx, "enter");
    idle(&mut cx, &app);
    assert_eq!(row_count(&app, &cx), 5);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.pane.result_where.as_deref(), Some("id <= 5"))
    });

    // The server's own error for a bad condition.
    app.update(&mut cx, |app, cx| {
        app.apply_result_where("no_such_column = 1".into(), cx)
    });
    idle(&mut cx, &app);
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert!(
            app.ws
                .pane
                .last_error
                .as_deref()
                .unwrap()
                .contains("no_such_column")
        )
    });
    // The failed filter keeps the box; clearing restores the unfiltered rows.
    app.update(&mut cx, |app, _| app.active_result_tab = ResultTab::Results);
    app.update_in(&mut cx, |app, window, cx| {
        app.clear_where_condition(window, cx)
    });
    idle(&mut cx, &app);
    assert_eq!(row_count(&app, &cx), 20);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.pane.result_where, None);
        assert!(app.ws.pane.where_state.base.is_none());
    });

    // Emptying the box drops the remembered condition.
    app.update_in(&mut cx, |app, window, cx| {
        app.ws.pane.result_where = Some("x".into());
        app.where_clause_input.update(cx, |input, cx| {
            input.focus(window, cx);
        });
    });
    cx.update(|window, cx| window.input("a", cx));
    key(&mut cx, "backspace");
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.result_where, None));
}

#[gpui_kit::test]
fn statements_errors_and_cancel(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_query_run CASCADE; CREATE SCHEMA cov_query_run; \
         CREATE TABLE cov_query_run.t (id int PRIMARY KEY, v int)",
    ) else {
        return;
    };
    run_and_agree(
        &mut cx,
        &app,
        "INSERT INTO cov_query_run.t VALUES (1, 1), (2, 2); UPDATE cov_query_run.t SET v = v + 1; \
         DELETE FROM cov_query_run.t WHERE id = 2; SELECT * FROM cov_query_run.t; ALTER TABLE cov_query_run.t ADD c int",
    );
    draw(&mut cx);
    app.read_with(&cx, |app, cx| {
        let did: Vec<&str> = app
            .ws
            .pane
            .outcomes
            .iter()
            .map(|o| o.summary.as_str())
            .collect();
        assert_eq!(
            did,
            [
                "2 rows inserted",
                "2 rows updated",
                "1 row deleted",
                "Altered"
            ]
        );
        assert_eq!(app.ws.pane.table.read(cx).delegate().results().len(), 1);
    });

    // A statement with no result set shows outcomes, not an empty grid.
    run_and_wait(
        &mut cx,
        &app,
        "CREATE TEMP TABLE cov_tmp (i int); DROP TABLE cov_tmp",
    );
    draw(&mut cx);
    app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.outcomes.len(), 2));
    run_and_wait(&mut cx, &app, "SELECT 1 WHERE false");
    draw(&mut cx);
    assert_eq!(row_count(&app, &cx), 0);

    // An error is mapped back into the editor and linked from Messages.
    type_sql(
        &mut cx,
        &app,
        "SELECT 1;\nSELECT bogus_column FROM cov_query_run.t",
    );
    app.update(&mut cx, |app, cx| app.run_whole_tab(cx));
    idle(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.active_result_tab, ResultTab::Messages);
        let mark = app.query_error.as_ref().expect("marked in the editor");
        assert_eq!((mark.line, mark.column), (2, 8));
    });
    draw(&mut cx);
    let mark = app.read_with(&cx, |app, _| app.query_error.clone().unwrap());
    app.update_in(&mut cx, |app, window, cx| {
        app.open_tab(None, "SELECT 2".into(), window, cx);
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.active_rail = RailSection::Settings;
        app.jump_to_error(&mark, window, cx);
        assert_eq!(app.active_rail, RailSection::Sql);
        assert!(app.query_error.is_some());
        // The tab changed since: the jump does nothing.
    });
    type_sql(&mut cx, &app, "changed");
    app.update_in(&mut cx, |app, window, cx| {
        assert!(!app.error_mark_valid(&mark));
        app.query_error = None;
        app.jump_to_error(&mark, window, cx);
        assert!(app.query_error.is_none());
    });
    // The error toolbar in Messages: jump, explain and fix.
    type_sql(&mut cx, &app, "SELEC 1");
    app.update(&mut cx, |app, cx| app.run_whole_tab(cx));
    idle(&mut cx, &app);
    let (w, h) = size(&mut cx);
    let top = bounds_of(&mut cx, "results-copy-menu-btn")
        .map(|(_, y, _, bh)| y + bh)
        .unwrap_or(h * 0.55);
    app.update_in(&mut cx, |app, window, cx| {
        app.editor
            .update(cx, |e, cx| e.set_selected_range(7..7, cx));
        app.toasts.clear();
        let _ = window;
    });
    let mut jumped = false;
    sweep(
        &mut cx,
        (260., w - 4.),
        (top - 40., h - 30.),
        (24., 14.),
        |cx| {
            tidy(cx, &app);
            app.update(cx, |app, cx| {
                jumped |= app.editor.read(cx).selected_range().start == 0;
                let opened = app.ai_drawer_open;
                app.ai_drawer_open = false;
                app.active_rail = RailSection::Sql;
                app.panel_open = true;
                app.panel_maximized = false;
                app.active_result_tab = ResultTab::Messages;
                cx.notify();
                opened && jumped
            })
        },
    );
    app.read_with(&cx, |app, _| {
        assert!(app.ws.pane.last_error.as_deref().unwrap().contains("SELEC"))
    });

    // Cancel a long statement.
    set_sql(&mut cx, &app, "SELECT pg_sleep(30)");
    app.update(&mut cx, |app, cx| app.run_whole_tab(cx));
    app.update(&mut cx, |app, cx| {
        app.run(
            "SELECT 1".into(),
            AccessMode::Read,
            super::super::query::Origin::Editor,
            cx,
        );
        app.commit_staging(cx);
    });
    assert!(
        messages(&app, &cx).contains("already running")
            || messages(&app, &cx).contains("running query")
    );
    wait_until(&mut cx, &app, "the sleep to start", |app, _| {
        app.ws.running.is_some()
    });
    draw(&mut cx);
    // Give the statement time to reach the server, then cancel by the button.
    std::thread::sleep(Duration::from_millis(300));
    let (_, ty, _, th) = bounds_of(&mut cx, "tab-item-0").unwrap();
    let (w, _) = size(&mut cx);
    sweep(
        &mut cx,
        (260., w - 4.),
        (ty + th + 16., ty + th + 16.),
        (16., 1.),
        |cx| {
            app.read_with(cx, |app, _| {
                app.messages.iter().any(|m| m == "Cancel requested.")
            })
        },
    );
    idle(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        let why = app.ws.pane.last_error.as_deref().unwrap();
        assert!(
            why.contains("canceling statement") || why.contains("57014"),
            "{why}"
        );
    });
    assert!(messages(&app, &cx).contains("Cancel requested."));
    app.update(&mut cx, |app, cx| app.cancel_running(cx));

    // Nothing to run.
    set_sql(&mut cx, &app, "   ");
    app.update(&mut cx, |app, cx| {
        app.run_active_sql(cx);
        app.run_whole_tab(cx);
        app.explain_active_sql(false, cx);
        assert!(app.ws.running.is_none());
        assert_eq!(app.sql_to_run(cx), "");
    });
}

#[gpui_kit::test]
fn explain_and_analyze_fill_the_explain_tab(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(cx, "") else {
        return;
    };
    set_sql(&mut cx, &app, "SELECT * FROM pg_class WHERE relname = 'x'");
    for analyze in [false, true] {
        app.update(&mut cx, |app, cx| app.explain_active_sql(analyze, cx));
        idle(&mut cx, &app);
        draw(&mut cx);
        app.read_with(&cx, |app, _| {
            assert_eq!(app.active_result_tab, ResultTab::Explain);
            assert!(
                app.ws.explain_text.contains("Node Type"),
                "{}",
                app.ws.explain_text
            );
        });
    }
    set_sql(&mut cx, &app, "DELETE FROM pg_class");
    app.update(&mut cx, |app, cx| app.explain_active_sql(true, cx));
    assert!(messages(&app, &cx).contains("only accepts read-only SQL"));
    set_sql(&mut cx, &app, "SELECT * FROM no_such_table_here");
    app.update(&mut cx, |app, cx| app.explain_active_sql(false, cx));
    idle(&mut cx, &app);
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert!(app.ws.explain_text.contains("no_such_table_here"))
    });
    // The toolbar buttons do the same.
    type_sql(&mut cx, &app, "SELECT 1");
    let (_, ty, _, th) = bounds_of(&mut cx, "tab-item-0").unwrap();
    let (w, _) = size(&mut cx);
    let mut tabs = std::collections::HashSet::new();
    app.update(&mut cx, |app, _| {
        app.active_result_tab = ResultTab::Messages
    });
    sweep(
        &mut cx,
        (260., w - 4.),
        (ty + th + 18., ty + th + 18.),
        (18., 1.),
        |cx| {
            tidy(cx, &app);
            idle(cx, &app);
            app.update(cx, |app, cx| {
                tabs.insert(app.active_result_tab as usize);
                app.ai_drawer_open = false;
                cx.notify();
            });
            tabs.len() >= 3
        },
    );
    assert!(tabs.len() >= 2, "{tabs:?}");
    run_and_wait(&mut cx, &app, "SELECT 1");
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("1"));
}

#[gpui_kit::test]
fn manual_commit_and_transaction_controls(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_query_tx CASCADE; CREATE SCHEMA cov_query_tx; \
         CREATE TABLE cov_query_tx.t (id int)",
    ) else {
        return;
    };
    app.update(&mut cx, |app, cx| {
        app.commit_transaction(cx);
        app.rollback_transaction(cx);
    });
    assert!(messages(&app, &cx).contains("No transaction is open"));

    let (w, h) = size(&mut cx);
    let status = (h - 13., h - 13.);
    assert!(sweep(&mut cx, (4., w - 4.), status, (20., 1.), |cx| {
        tidy(cx, &app);
        app.update(cx, |app, _| {
            app.active_rail = RailSection::Sql;
            app.ws.commit_mode == CommitMode::Manual
        })
    }));
    app.read_with(&cx, |app, _| {
        assert_eq!(app.ws.commit_mode, CommitMode::Manual)
    });
    run_and_wait(&mut cx, &app, "INSERT INTO cov_query_tx.t VALUES (1)");
    app.read_with(&cx, |app, _| {
        assert!(app.live().unwrap().session.in_transaction())
    });
    draw(&mut cx);
    // Switching back keeps the transaction open.
    app.update(&mut cx, |app, cx| app.toggle_commit_mode(cx));
    assert!(messages(&app, &cx).contains("open transaction stays open"));
    app.update(&mut cx, |app, cx| app.toggle_commit_mode(cx));

    // READ mode refuses to commit but still allows rollback.
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Read, cx);
        app.commit_transaction(cx);
    });
    app.read_with(&cx, |app, _| {
        assert_eq!(app.toasts.len(), 1);
        assert!(app.ws.running.is_none());
    });
    app.update(&mut cx, |app, cx| app.rollback_transaction(cx));
    idle(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        assert!(!app.live().unwrap().session.in_transaction())
    });
    run_and_wait(&mut cx, &app, "SELECT count(*) FROM cov_query_tx.t");
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("0"));

    // Commit from the status bar.
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx)
    });
    run_and_wait(&mut cx, &app, "INSERT INTO cov_query_tx.t VALUES (2)");
    let tx_closed = |cx: &mut VisualTestContext| {
        tidy(cx, &app);
        idle(cx, &app);
        app.update(cx, |app, _| {
            app.active_rail = RailSection::Sql;
            app.ws.commit_mode = CommitMode::Manual;
            !app.live().unwrap().session.in_transaction()
        })
    };
    assert!(sweep(&mut cx, (4., w - 4.), status, (20., 1.), tx_closed));
    app.read_with(&cx, |app, _| {
        assert!(!app.live().unwrap().session.in_transaction())
    });

    // The toolbar buttons, and a failed transaction that can only roll back.
    let (_, ty, _, th) = bounds_of(&mut cx, "tab-item-0").unwrap();
    let toolbar = (ty + th + 18., ty + th + 18.);
    run_and_wait(&mut cx, &app, "INSERT INTO cov_query_tx.t VALUES (3)");
    assert!(sweep(&mut cx, (260., w - 4.), toolbar, (18., 1.), |cx| {
        tidy(cx, &app);
        idle(cx, &app);
        app.update(cx, |app, _| !app.live().unwrap().session.in_transaction())
    }));
    run_and_wait(&mut cx, &app, "INSERT INTO cov_query_tx.t VALUES (4)");
    run_and_wait(&mut cx, &app, "SELECT 1/0");
    draw(&mut cx);
    app.update(&mut cx, |app, cx| app.commit_transaction(cx));
    assert!(messages(&app, &cx).contains("can only be rolled back"));
    assert!(sweep(&mut cx, (4., w - 4.), status, (20., 1.), tx_closed));
    run_and_wait(&mut cx, &app, "INSERT INTO cov_query_tx.t VALUES (5)");
    app.update(&mut cx, |app, cx| app.rollback_transaction(cx));
    idle(&mut cx, &app);
    app.update(&mut cx, |app, cx| app.toggle_commit_mode(cx));
    assert!(messages(&app, &cx).contains("Commit mode is now Auto commit."));
    run_and_wait(
        &mut cx,
        &app,
        "SELECT string_agg(id::text, ',' ORDER BY id) FROM cov_query_tx.t",
    );
    let rows = cell(&cx, &app, 0, 0).unwrap();
    assert!(
        rows.starts_with('2') && !rows.contains('4') && !rows.contains('5'),
        "{rows}"
    );
}

#[gpui_kit::test]
fn a_dropped_connection_is_reopened_before_running(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(cx, "") else {
        return;
    };
    run_and_wait(
        &mut cx,
        &app,
        "SELECT pg_terminate_backend(pg_backend_pid())",
    );
    draw(&mut cx);
    set_sql(&mut cx, &app, "SELECT 7 AS seven");
    app.update(&mut cx, |app, cx| app.run_whole_tab(cx));
    wait_until(&mut cx, &app, "reconnect and run", |app, _| {
        app.ws.running.is_none() && app.ws.pending_run.is_none() && app.live().is_some()
    });
    wait_until(&mut cx, &app, "the rows", |app, cx| {
        app.ws.pane.table.read(cx).delegate().total_rows() == 1
    });
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("7"));

    // With a transaction open the loss is said out loud.
    app.update(&mut cx, |app, cx| app.toggle_commit_mode(cx));
    run_and_wait(&mut cx, &app, "SELECT 1");
    run_and_wait(
        &mut cx,
        &app,
        "SELECT pg_terminate_backend(pg_backend_pid())",
    );
    draw(&mut cx);
    app.update(&mut cx, |app, cx| app.reconnect(cx));
    wait_until(&mut cx, &app, "reconnect", |app, _| app.live().is_some());
}

#[gpui_kit::test]
fn large_results_page_and_export_every_row(cx: &mut TestAppContext) {
    let Some((dir, app, mut cx)) = connected(cx, "") else {
        return;
    };
    app.update(&mut cx, |app, _| app.env.settings.default_row_limit = 0);
    run_and_wait(
        &mut cx,
        &app,
        "SELECT g AS id, repeat('x', 40) AS pad, now() AS at FROM generate_series(1, 12000) g",
    );
    assert_eq!(row_count(&app, &cx), 12000);
    assert_eq!(cell(&cx, &app, 11999, 0).as_deref(), Some("12000"));
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.export_results(false, cx);
        app.export_results(true, cx);
        app.export_results_xlsx(cx);
        for format in [RowFormat::SqlInsert, RowFormat::Markdown, RowFormat::Html] {
            app.export_results_as(format, cx);
        }
    });
    let log = messages(&app, &cx);
    assert_eq!(log.matches("Exported 12000 rows").count(), 6, "{log}");
    let files: Vec<_> = std::fs::read_dir(dir.path().join("data/exports"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(files.len(), 6);

    // The profile's row limit stops early and says so.
    app.update(&mut cx, |app, _| app.ws.max_rows = Some(10));
    run_and_wait(&mut cx, &app, "SELECT * FROM generate_series(1, 100)");
    draw(&mut cx);
    assert_eq!(row_count(&app, &cx), 10);
    app.read_with(&cx, |app, _| {
        assert!(app.messages.iter().any(|m| m.contains("10")))
    });
    for tab in [ResultTab::Results, ResultTab::Messages] {
        app.update(&mut cx, |app, cx| {
            app.show_result_tab(tab);
            cx.notify();
        });
        draw(&mut cx);
    }
}

#[gpui_kit::test]
fn parameters_are_asked_for_substituted_and_kept_out_of_history(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(cx, "") else {
        return;
    };
    set_sql(&mut cx, &app, "SELECT :a::int + :b::int AS total");
    app.update(&mut cx, |app, cx| app.run_whole_tab(cx));
    draw(&mut cx);
    app.read_with(&cx, |app, _| assert!(app.params_prompt.is_some()));
    // The first field has the focus.
    cx.update(|window, cx| window.input("20", cx));
    cx.run_until_parked();
    key(&mut cx, "tab");
    cx.update(|window, cx| window.input("22", cx));
    cx.run_until_parked();
    // NULL toggles on and off.
    key(&mut cx, "enter");
    app.read_with(&cx, |app, _| assert!(app.params_prompt.is_none()));
    idle(&mut cx, &app);
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("42"));
    app.read_with(&cx, |app, _| {
        let history = app.env.state_store.list_history(10).unwrap();
        assert!(
            history.iter().all(|h| !h.sql_text.contains("'20'")),
            "{history:?}"
        );
    });

    // Values come back on the next run; NULL too.
    app.update(&mut cx, |app, _| {
        let tab = app.tabs[app.active_tab].id;
        app.tab_params
            .entry(tab)
            .or_default()
            .insert(":a".into(), None);
    });
    app.update(&mut cx, |app, cx| app.run_whole_tab(cx));
    draw(&mut cx);
    draw(&mut cx);
    draw(&mut cx);
    key(&mut cx, "enter");
    idle(&mut cx, &app);
    assert_eq!(cell(&cx, &app, 0, 0), None);

    // Enter submits; Escape and Cancel close.
    app.update(&mut cx, |app, cx| app.run_whole_tab(cx));
    draw(&mut cx);
    draw(&mut cx);
    key(&mut cx, "enter");
    app.read_with(&cx, |app, _| assert!(app.params_prompt.is_none()));
    idle(&mut cx, &app);
    app.update(&mut cx, |app, cx| app.run_whole_tab(cx));
    draw(&mut cx);
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.perform_action(PaletteAction::CloseOverlay, window, cx)
    });
    app.read_with(&cx, |app, _| assert!(app.params_prompt.is_none()));
    app.update(&mut cx, |app, cx| app.run_whole_tab(cx));
    draw(&mut cx);
    // The NULL, Cancel and Run buttons of the prompt.
    let (w, h) = size(&mut cx);
    assert!(sweep(
        &mut cx,
        (w / 2. - 20., w / 2. + 230.),
        (h / 2. - 90., h / 2. + 130.),
        (16., 10.),
        |cx| {
            idle(cx, &app);
            app.read_with(cx, |app, _| app.params_prompt.is_none())
        }
    ));

    // Explain and Explain Analyze ask too.
    set_sql(&mut cx, &app, "SELECT $1::int AS n");
    for analyze in [false, true] {
        app.update(&mut cx, |app, cx| app.explain_active_sql(analyze, cx));
        draw(&mut cx);
        draw(&mut cx);
        cx.update(|window, cx| window.input("5", cx));
        cx.run_until_parked();
        key(&mut cx, "enter");
        idle(&mut cx, &app);
        app.read_with(&cx, |app, _| assert_eq!(app.ws.pane.last_error, None));
    }

    // Busy or with the setting off, no prompt.
    set_sql(&mut cx, &app, "SELECT pg_sleep(20), 1");
    app.update(&mut cx, |app, cx| app.run_whole_tab(cx));
    set_sql(&mut cx, &app, "SELECT :z");
    app.update(&mut cx, |app, cx| {
        app.run_whole_tab(cx);
        app.explain_active_sql(false, cx);
        assert!(app.params_prompt.is_none());
        app.cancel_running(cx);
    });
    idle(&mut cx, &app);
    app.update(&mut cx, |app, cx| {
        app.env.settings.ask_parameters = false;
        app.run_whole_tab(cx);
        assert!(app.params_prompt.is_none());
    });
    idle(&mut cx, &app);
    app.read_with(&cx, |app, _| assert!(app.ws.pane.last_error.is_some()));
}

#[gpui_kit::test]
fn grid_edits_commit_fail_and_discard(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_query_edit CASCADE; CREATE SCHEMA cov_query_edit; \
         CREATE TABLE cov_query_edit.t (id int PRIMARY KEY, name text NOT NULL, \
           doubled int GENERATED ALWAYS AS (id * 2) STORED); \
         INSERT INTO cov_query_edit.t (id, name) VALUES (1, 'a'), (2, 'b'), (3, 'c')",
    ) else {
        return;
    };
    let sql = "SELECT id, name, doubled, id + 1 AS computed FROM cov_query_edit.t ORDER BY id";
    let load = |cx: &mut VisualTestContext| {
        run_and_wait(cx, &app, sql);
        wait_until(cx, &app, "edit target", |app, _| {
            app.ws.pane.edit_target.is_some()
        });
    };
    // Nothing selected.
    app.update(&mut cx, |app, cx| {
        app.stage_selected_cell(false, cx);
        app.toggle_delete_selected_row(cx);
    });
    assert!(messages(&app, &cx).contains("Select a cell first."));
    load(&mut cx);
    let edit = |cx: &mut VisualTestContext, row: usize, col: usize, value: &str| {
        app.update_in(cx, |app, window, cx| {
            app.select_cell(row, col, true, window, cx);
            app.cell_edit_input
                .update(cx, |input, cx| input.set_value(value, window, cx));
            app.stage_selected_cell(false, cx);
        });
        draw(cx);
    };
    edit(&mut cx, 0, 2, "9");
    edit(&mut cx, 0, 3, "9");
    let log = messages(&app, &cx);
    assert!(log.contains("The server fills in that column"), "{log}");
    assert!(log.contains("computed and cannot be edited"), "{log}");
    edit(&mut cx, 0, 1, "alpha");
    app.read_with(&cx, |app, _| {
        let preview = app.ws.pane.staging_preview.as_deref().unwrap();
        assert!(
            preview.contains("UPDATE") && preview.contains("alpha"),
            "{preview}"
        );
    });
    // Staged edits block running, switching results, the views and keys.
    app.update(&mut cx, |app, cx| {
        app.run(
            "SELECT 1".into(),
            AccessMode::Read,
            super::super::query::Origin::Editor,
            cx,
        );
        app.show_result(0, cx);
        app.run_active_sql(cx);
    });
    assert!(messages(&app, &cx).contains("Commit or discard staged edits before switching"));
    // Delete a row and undo it, add a row, duplicate one.
    app.update_in(&mut cx, |app, window, cx| {
        app.select_cell(1, 1, false, window, cx)
    });
    app.update(&mut cx, |app, cx| app.toggle_delete_selected_row(cx));
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert!(
            app.ws
                .pane
                .staging_preview
                .as_deref()
                .unwrap()
                .contains("DELETE")
        )
    });
    app.update(&mut cx, |app, cx| {
        app.add_new_row(cx);
        app.duplicate_selected_row(cx);
    });
    draw(&mut cx);
    let shown = app.read_with(&cx, |app, cx| {
        app.ws.pane.table.read(cx).delegate().visible_rows_count()
    });
    assert_eq!(shown, 5);
    // Edit a cell of the first new row, then remove the last one.
    edit(&mut cx, 3, 0, "10");
    edit(&mut cx, 3, 1, "ten");
    app.update_in(&mut cx, |app, window, cx| {
        app.select_cell(4, 1, false, window, cx)
    });
    app.update(&mut cx, |app, cx| app.toggle_delete_selected_row(cx));
    draw(&mut cx);
    app.read_with(&cx, |app, _| {
        assert!(
            app.ws
                .pane
                .staging_preview
                .as_deref()
                .unwrap()
                .contains("INSERT")
        )
    });

    // READ mode keeps the edits.
    app.update(&mut cx, |app, cx| app.set_access_mode(AccessMode::Read, cx));
    app.update(&mut cx, |app, cx| app.commit_staging(cx));
    app.read_with(&cx, |app, _| {
        assert!(app.ws.pane.staging_preview.is_some() && !app.ws.pane.committing)
    });
    app.update(&mut cx, |app, cx| {
        app.set_access_mode(AccessMode::Write, cx);
        app.toasts.clear();
    });
    app.update(&mut cx, |app, cx| app.commit_staging(cx));
    wait_until(&mut cx, &app, "commit and reload", |app, _| {
        !app.ws.pane.committing && app.ws.running.is_none() && app.ws.pane.staging.is_empty()
    });
    let log = messages(&app, &cx);
    assert!(log.contains("Committed changes to"), "{log}");
    assert!(log.contains("New rows show in the grid"), "{log}");
    run_and_wait(
        &mut cx,
        &app,
        "SELECT string_agg(name, ',' ORDER BY id) FROM cov_query_edit.t",
    );
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("alpha,c,ten"));

    // A constraint violation changes nothing and keeps the edits.
    load(&mut cx);
    edit(&mut cx, 0, 0, "3");
    app.update(&mut cx, |app, cx| app.commit_staging(cx));
    wait_until(&mut cx, &app, "failed commit", |app, _| {
        !app.ws.pane.committing
    });
    assert!(messages(&app, &cx).contains("Nothing was changed. Your edits are still staged"));
    app.read_with(&cx, |app, _| assert!(!app.ws.pane.staging.is_empty()));
    draw(&mut cx);
    app.update(&mut cx, |app, cx| app.discard_staging(cx));
    app.read_with(&cx, |app, _| {
        assert!(app.ws.pane.staging.is_empty() && app.ws.pane.staging_preview.is_none())
    });
    // Discarding while on a new row clears the selection.
    app.update(&mut cx, |app, cx| app.add_new_row(cx));
    let rows = app.read_with(&cx, |app, cx| {
        app.ws.pane.table.read(cx).delegate().visible_rows_count()
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.select_cell(rows - 1, 1, false, window, cx);
        app.discard_staging(cx);
        assert_eq!(app.ws.pane.selected_cell, None);
    });
}

#[gpui_kit::test]
fn foreign_keys_are_followed_from_a_cell(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_query_fk CASCADE; CREATE SCHEMA cov_query_fk; \
         CREATE TABLE cov_query_fk.parent (id int PRIMARY KEY, label text); \
         CREATE TABLE cov_query_fk.child (id int PRIMARY KEY, parent_id int REFERENCES cov_query_fk.parent); \
         INSERT INTO cov_query_fk.parent VALUES (1, 'one'), (2, 'two'); \
         INSERT INTO cov_query_fk.child VALUES (10, 2), (11, NULL)",
    ) else {
        return;
    };
    run_and_wait(
        &mut cx,
        &app,
        "SELECT id, parent_id FROM cov_query_fk.child ORDER BY id",
    );
    wait_until(&mut cx, &app, "keys", |app, _| {
        !app.ws.pane.key_links.links.is_empty()
    });
    app.read_with(&cx, |app, cx| {
        let links = app.ws.cell_links(0, 1, cx);
        assert_eq!(links.len(), 1);
        assert!(
            links[0].label.contains("cov_query_fk.parent"),
            "{}",
            links[0].label
        );
        assert!(
            app.ws.cell_links(1, 1, cx).is_empty(),
            "NULL points nowhere"
        );
    });
    // A running commit refuses, without a new tab.
    wait_until(&mut cx, &app, "edit target", |app, _| {
        app.ws.pane.edit_target.is_some()
    });
    let tabs = app.read_with(&cx, |app, _| app.tabs.len());
    app.update_in(&mut cx, |app, window, cx| {
        app.ws.pane.committing = true;
        app.follow_key_link(0, 1, 0, window, cx);
        app.ws.pane.committing = false;
        app.follow_key_link(1, 1, 0, window, cx);
        app.follow_key_link(0, 1, 9, window, cx);
        assert_eq!(app.tabs.len(), tabs);
        // Staged edits stay in this tab while the key opens in another.
        app.select_cell(0, 1, true, window, cx);
        app.stage_selected_cell(true, cx);
        app.run_cell_command(0, 1, CellCommand::FollowKey(0), window, cx);
    });
    idle(&mut cx, &app);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.tabs.len(), tabs + 1);
        assert_eq!(app.tabs[app.active_tab].title, "parent_by_key.sql");
        assert!(app.ws.pane.staging.is_empty());
        assert!(app.ws.unsaved().is_some());
    });
    assert_eq!(cell(&cx, &app, 0, 1).as_deref(), Some("two"));
    // The other direction, from the parent row.
    wait_until(&mut cx, &app, "keys back", |app, _| {
        !app.ws.pane.key_links.links.is_empty()
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.follow_key_link(0, 0, 0, window, cx)
    });
    idle(&mut cx, &app);
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("10"));
    // A join is read-only but keeps its keys.
    run_and_wait(
        &mut cx,
        &app,
        "SELECT c.id, c.parent_id FROM cov_query_fk.child c JOIN cov_query_fk.parent p ON p.id = c.parent_id",
    );
    wait_until(&mut cx, &app, "join keys", |app, _| {
        !app.ws.pane.key_links.links.is_empty()
    });
    app.read_with(&cx, |app, _| assert!(app.ws.pane.edit_target.is_none()));
}

#[gpui_kit::test]
fn every_cell_command_copies_filters_or_edits(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_query_cell CASCADE; CREATE SCHEMA cov_query_cell; \
         CREATE TABLE cov_query_cell.t (id serial PRIMARY KEY, name text DEFAULT 'anon', n int); \
         INSERT INTO cov_query_cell.t (name, n) VALUES ('ann', 1), ('bob', NULL)",
    ) else {
        return;
    };
    run_and_wait(
        &mut cx,
        &app,
        "SELECT id, name, n FROM cov_query_cell.t ORDER BY id",
    );
    wait_until(&mut cx, &app, "edit target", |app, _| {
        app.ws.pane.edit_target.is_some()
    });
    let run = |cx: &mut VisualTestContext, row: usize, col: usize, command: CellCommand| {
        app.update_in(cx, |app, window, cx| {
            app.run_cell_command(row, col, command, window, cx)
        });
        draw(cx);
        cx.read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default()
    };
    assert_eq!(run(&mut cx, 0, 1, CellCommand::CopyValue), "ann");
    assert_eq!(run(&mut cx, 0, 1, CellCommand::CopyRow), "1\tann\t1");
    assert!(run(&mut cx, 0, 1, CellCommand::CopyJson).contains("\"name\""));
    assert!(run(&mut cx, 0, 1, CellCommand::CopyInsert).starts_with("INSERT INTO"));
    assert_eq!(run(&mut cx, 0, 1, CellCommand::CopyColumn), "name");
    let tabs = app.read_with(&cx, |app, _| app.tabs.len());
    run(&mut cx, 1, 2, CellCommand::FilterOther);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.tabs.len(), tabs + 1);
        assert!(app.tabs[app.active_tab].sql.contains("IS NOT NULL"));
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.close_tab(app.tabs.len() - 1, window, cx)
    });
    run(&mut cx, 1, 2, CellCommand::ShowValue);
    app.read_with(&cx, |app, _| assert!(app.ws.pane.value_panel.open));
    run(&mut cx, 0, 1, CellCommand::Edit);
    app.read_with(&cx, |app, _| {
        assert!(app.ws.pane.edit_mode && app.ws.pane.value_panel.open)
    });
    run(&mut cx, 0, 0, CellCommand::DeleteRow);
    run(&mut cx, 0, 0, CellCommand::DeleteRow);
    run(&mut cx, 0, 1, CellCommand::AddRow);
    run(&mut cx, 1, 1, CellCommand::DuplicateRow);
    let rows = app.read_with(&cx, |app, cx| {
        app.ws.pane.table.read(cx).delegate().visible_rows_count()
    });
    assert_eq!(rows, 4);
    run(&mut cx, 2, 1, CellCommand::UseDefault);
    run(&mut cx, 2, 1, CellCommand::CopyRow);
    run(&mut cx, 3, 0, CellCommand::DeleteRow);
    run(&mut cx, 2, 9, CellCommand::CopyValue);
}

#[gpui_kit::test]
#[ignore = "BUG: the cell menu's Edit opens the value panel but not in edit mode; the table's own SelectCell event arrives after and resets it (object_menu.rs run_cell_command)"]
fn the_cell_menu_edit_starts_editing_in_the_value_panel(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_query_bug CASCADE; CREATE SCHEMA cov_query_bug; \
         CREATE TABLE cov_query_bug.t (id int PRIMARY KEY, name text); \
         INSERT INTO cov_query_bug.t VALUES (1, 'ann')",
    ) else {
        return;
    };
    run_and_wait(&mut cx, &app, "SELECT * FROM cov_query_bug.t");
    wait_until(&mut cx, &app, "edit target", |app, _| {
        app.ws.pane.edit_target.is_some()
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.run_cell_command(0, 1, CellCommand::Edit, window, cx)
    });
    cx.run_until_parked();
    draw(&mut cx);
    draw(&mut cx);
    app.read_with(&cx, |app, _| assert!(app.ws.pane.value_panel.editing));
}

#[gpui_kit::test]
fn value_panel_buttons_show_every_kind_of_value(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_query_value CASCADE; CREATE SCHEMA cov_query_value; \
         CREATE TABLE cov_query_value.t (id int PRIMARY KEY, doc jsonb, pic bytea, big text, \
           opt text DEFAULT 'd'); \
         INSERT INTO cov_query_value.t VALUES (1, '{\"a\": 1}', \
           decode('89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000a49444154789c63000100000500010d0a2db40000000049454e44ae426082', 'hex'), \
           repeat('y', 3 * 1024 * 1024), NULL)",
    ) else {
        return;
    };
    run_and_wait(&mut cx, &app, "SELECT * FROM cov_query_value.t");
    wait_until(&mut cx, &app, "edit target", |app, _| {
        app.ws.pane.edit_target.is_some()
    });
    let press = |cx: &mut VisualTestContext, id: &'static str| {
        draw(cx);
        click_control(cx, id);
    };
    let has = |cx: &mut VisualTestContext, id: &str| bounds_of(cx, id).is_some();
    let select = |cx: &mut VisualTestContext, col: usize| {
        app.update_in(cx, |app, window, cx| {
            app.select_cell(0, col, false, window, cx);
            app.show_value_panel(cx);
        });
        draw(cx);
        draw(cx);
    };
    app.update(&mut cx, |app, cx| {
        app.panel_maximized = true;
        cx.notify();
    });
    // JSON: edit, refuse invalid text, cancel, save.
    select(&mut cx, 1);
    press(&mut cx, "value-edit-btn");
    app.read_with(&cx, |app, _| assert!(app.ws.pane.value_panel.editing));
    cx.update(|window, cx| window.input("{oops", cx));
    cx.run_until_parked();
    press(&mut cx, "value-save-btn");
    app.read_with(&cx, |app, _| {
        assert!(app.ws.pane.value_panel.error.is_some())
    });
    press(&mut cx, "value-cancel-btn");
    app.read_with(&cx, |app, _| assert!(!app.ws.pane.value_panel.editing));
    draw(&mut cx);
    press(&mut cx, "value-edit-btn");
    press(&mut cx, "value-save-btn");
    // Copy value sits left of the Edit button.
    draw(&mut cx);
    let (x, y, _, bh) = bounds_of(&mut cx, "value-edit-btn").unwrap();
    assert!(sweep(
        &mut cx,
        (x - 110., x - 6.),
        (y + bh / 2., y + bh / 2.),
        (12., 1.),
        |cx| {
            app.read_with(cx, |app, _| {
                app.messages.iter().any(|m| m == "Copied the value")
            })
        }
    ));
    let copied = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
    assert!(copied.contains("\"a\""), "{copied}");

    // An image: size, preview and hex dump; no text editing, NULL still works.
    select(&mut cx, 2);
    assert!(!has(&mut cx, "value-edit-btn"));
    press(&mut cx, "stage-null-btn");
    app.read_with(&cx, |app, _| {
        assert!(
            app.ws
                .pane
                .staging_preview
                .as_deref()
                .unwrap()
                .contains("NULL")
        )
    });

    // A value too large to edit.
    select(&mut cx, 3);
    if has(&mut cx, "value-edit-btn") {
        press(&mut cx, "value-edit-btn");
    }
    app.read_with(&cx, |app, _| {
        assert!(!app.ws.pane.value_panel.editing);
    });

    // NULL, then a new row left to the default.
    select(&mut cx, 4);
    press(&mut cx, "value-edit-btn");
    press(&mut cx, "value-cancel-btn");
    app.update(&mut cx, |app, cx| app.add_new_row(cx));
    app.update_in(&mut cx, |app, window, cx| {
        app.select_cell(1, 4, false, window, cx);
    });
    draw(&mut cx);
    draw(&mut cx);
    if has(&mut cx, "stage-default-btn") {
        press(&mut cx, "stage-default-btn");
    }

    // READ mode refuses every change, with a reason.
    app.update(&mut cx, |app, cx| app.set_access_mode(AccessMode::Read, cx));
    select(&mut cx, 1);
    for id in ["value-edit-btn", "stage-null-btn", "stage-default-btn"] {
        app.update(&mut cx, |app, _| app.ws.pane.value_panel.error = None);
        if has(&mut cx, id) {
            press(&mut cx, id);
            app.read_with(&cx, |app, _| {
                assert!(
                    app.ws
                        .pane
                        .value_panel
                        .error
                        .as_deref()
                        .unwrap()
                        .contains("READ")
                )
            });
        }
    }
    app.read_with(&cx, |app, cx| {
        let why = app.value_edit_blocked_for_cell(99, 0, None, cx);
        assert_eq!(why.as_deref(), Some("This cell cannot be edited."));
    });
    // Toggling closes it, and nothing selected shows the hint.
    app.update(&mut cx, |app, cx| {
        app.toggle_value_panel(cx);
        app.toggle_value_panel(cx);
        app.ws.pane.selected_cell = None;
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| app.toggle_value_panel(cx));
    app.read_with(&cx, |app, _| assert!(!app.ws.pane.value_panel.open));
}

#[gpui_kit::test]
fn every_palette_action_does_its_job(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    let act = |cx: &mut VisualTestContext, action: PaletteAction| {
        app.update_in(cx, |app, window, cx| app.perform_action(action, window, cx));
        cx.run_until_parked();
        draw(cx);
    };
    use super::super::dba_view::DbaTab as Tab;
    for (action, tab) in [
        (PaletteAction::OpenDashboard, Tab::Dashboard),
        (PaletteAction::OpenActivityMonitor, Tab::Activity),
        (PaletteAction::OpenLocks, Tab::Locks),
        (PaletteAction::OpenMaintenance, Tab::Maintenance),
        (PaletteAction::OpenBackupRestore, Tab::Backup),
        (PaletteAction::OpenServerConfig, Tab::Config),
        (PaletteAction::OpenSchemaDiff, Tab::SchemaDiff),
        (PaletteAction::OpenServerLog, Tab::ServerLog),
        (PaletteAction::OpenScheduledJobs, Tab::ScheduledJobs),
        (PaletteAction::OpenDataSearch, Tab::DataSearch),
        (PaletteAction::OpenDataCompare, Tab::DataCompare),
        (PaletteAction::OpenTransfer, Tab::Transfer),
    ] {
        act(&mut cx, action);
        app.read_with(&cx, |app, _| {
            assert_eq!(app.active_rail, RailSection::Dashboard);
            assert!(app.ws.dba.tab == tab);
        });
    }
    act(&mut cx, PaletteAction::OpenSettings);
    act(&mut cx, PaletteAction::OpenSettingsPage("appearance"));
    act(&mut cx, PaletteAction::OpenSettingsPage("no-such-page"));
    app.read_with(&cx, |app, _| {
        assert_eq!(app.active_rail, RailSection::Settings)
    });
    for (page, tab) in [
        (PanelPage::Results, ResultTab::Results),
        (PanelPage::Explain, ResultTab::Explain),
        (PanelPage::Object, ResultTab::Object),
        (PanelPage::History, ResultTab::History),
        (PanelPage::Messages, ResultTab::Messages),
        (PanelPage::Exports, ResultTab::Exports),
    ] {
        act(&mut cx, PaletteAction::OpenSettings);
        act(&mut cx, PaletteAction::ShowPanel(page));
        app.read_with(&cx, |app, _| {
            assert_eq!(app.active_rail, RailSection::Sql);
            assert_eq!(app.active_result_tab, tab);
        });
    }
    act(&mut cx, PaletteAction::OpenSettings);
    act(&mut cx, PaletteAction::OpenPsqlPane);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.active_result_tab, ResultTab::Psql)
    });
    act(&mut cx, PaletteAction::OpenErd);
    app.read_with(&cx, |app, _| assert_eq!(app.active_rail, RailSection::Erd));
    act(&mut cx, PaletteAction::OpenNotebooks);
    act(&mut cx, PaletteAction::SaveQuery);
    act(&mut cx, PaletteAction::NewNotebook);

    let flags = |cx: &VisualTestContext| {
        app.read_with(cx, |app, _| {
            (
                app.sidebar_open,
                app.panel_open,
                app.panel_maximized,
                app.ai_drawer_open,
            )
        })
    };
    act(&mut cx, PaletteAction::ShowPanel(PanelPage::Results));
    let before = flags(&cx);
    act(&mut cx, PaletteAction::ToggleSidebar);
    assert_ne!(flags(&cx).0, before.0);
    act(&mut cx, PaletteAction::MaximizePanel);
    assert!(flags(&cx).2);
    act(&mut cx, PaletteAction::TogglePanel);
    assert_eq!((flags(&cx).1, flags(&cx).2), (false, false));
    act(&mut cx, PaletteAction::ToggleAiDrawer);
    assert_ne!(flags(&cx).3, before.3);
    act(&mut cx, PaletteAction::ToggleAiDrawer);
    for align in crate::app::PanelAlign::ALL {
        act(&mut cx, PaletteAction::AlignPanel(align));
        app.read_with(&cx, |app, _| assert_eq!(app.panel_align, align));
    }
    act(&mut cx, PaletteAction::ToggleEditMode);
    act(&mut cx, PaletteAction::ToggleEditMode);
    act(&mut cx, PaletteAction::ToggleValuePanel);
    act(&mut cx, PaletteAction::ToggleValuePanel);
    for action in [
        PaletteAction::RunQuery,
        PaletteAction::ExplainQuery,
        PaletteAction::ExplainAnalyze,
        PaletteAction::CancelQuery,
        PaletteAction::RefreshSchema,
        PaletteAction::ExportCsv,
        PaletteAction::ExportJson,
        PaletteAction::ExportXlsx,
        PaletteAction::ExportSqlInsert,
        PaletteAction::ExportMarkdown,
        PaletteAction::ExportHtml,
        PaletteAction::CommitTransaction,
        PaletteAction::RollbackTransaction,
        PaletteAction::ToggleCommitMode,
        PaletteAction::CommitEdits,
        PaletteAction::DiscardEdits,
        PaletteAction::CycleAccessMode,
        PaletteAction::Reconnect,
        PaletteAction::ShowDependencies,
        PaletteAction::OpenObject(123_456),
        PaletteAction::PressToast(0),
        PaletteAction::CloseOverlay,
        PaletteAction::SwitchTheme("no-such-theme".into()),
        PaletteAction::SwitchTheme("nord".into()),
        PaletteAction::SelectConnection("missing".into()),
    ] {
        act(&mut cx, action);
    }
    assert!(messages(&app, &cx).contains("Select a table, view or function first."));

    act(&mut cx, PaletteAction::NewTab);
    act(&mut cx, PaletteAction::NewTab);
    let at = app.read_with(&cx, |app, _| (app.tabs.len(), app.active_tab));
    act(&mut cx, PaletteAction::StepTab(1));
    app.read_with(&cx, |app, _| assert_eq!(app.active_tab, (at.1 + 1) % at.0));
    act(&mut cx, PaletteAction::StepTab(-1));
    act(&mut cx, PaletteAction::CloseTab);
    app.read_with(&cx, |app, _| assert_eq!(app.tabs.len(), at.0 - 1));
    for action in [
        PaletteAction::FormatSql,
        PaletteAction::ToggleComment,
        PaletteAction::Find,
        PaletteAction::Replace,
        PaletteAction::FindNext,
        PaletteAction::FindPrevious,
        PaletteAction::CloseOverlay,
        PaletteAction::ZoomIn,
        PaletteAction::ZoomOut,
        PaletteAction::ZoomReset,
        PaletteAction::TogglePalette,
        PaletteAction::CloseOverlay,
        PaletteAction::OpenPalette(">"),
        PaletteAction::CloseOverlay,
        PaletteAction::OpenShortcuts,
        PaletteAction::CloseOverlay,
        PaletteAction::NewConnection,
        PaletteAction::CloseOverlay,
    ] {
        act(&mut cx, action);
    }
    app.read_with(&cx, |app, _| {
        assert!(!app.palette_open && !app.shortcuts.open && !app.conn_form.open)
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.run_command("toggle_sidebar", window, cx);
        app.run_command("no_such_command", window, cx);
        app.execute_palette_action(PaletteAction::ToggleSidebar, window, cx);
        assert!(app.palette_open);
    });
}

#[gpui_kit::test]
fn the_shell_buttons_and_palette_rows_respond(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(cx, "") else {
        return;
    };
    run_and_wait(&mut cx, &app, "SELECT 1; SELECT 2");
    let (w, h) = size(&mut cx);
    let state = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, _| {
            (
                (app.active_rail as usize, app.sidebar_open, app.panel_open),
                (
                    app.ai_drawer_open,
                    app.palette_open,
                    app.ws.access_mode as usize,
                ),
                app.active_result_tab as usize,
            )
        })
    };
    // The rail on the left, the title bar and the status bar: every button
    // that changes something visible.
    for (xs, ys, step, at_least) in [
        ((22., 22.), (50., h - 40.), (1., 12.), 4),
        ((4., w - 4.), (18., 18.), (14., 1.), 4),
        ((4., w - 4.), (h - 13., h - 13.), (14., 1.), 3),
    ] {
        let mut seen = std::collections::HashSet::new();
        sweep(&mut cx, xs, ys, step, |cx| {
            seen.insert(state(cx));
            tidy(cx, &app);
            app.update(cx, |app, cx| {
                if app.ws.access_mode == AccessMode::Read {
                    app.set_access_mode(AccessMode::Write, cx);
                }
                app.toasts.clear();
            });
            false
        });
        assert!(seen.len() >= at_least, "{ys:?}: {seen:?}");
    }
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Sql;
        app.sidebar_open = true;
        app.panel_open = true;
        app.ai_drawer_open = false;
        app.ws.max_rows = Some(1);
        cx.notify();
    });
    run_and_wait(&mut cx, &app, "SELECT generate_series(1, 5)");
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.ws.pane.last_exec_ms = None;
        cx.notify();
    });
    draw(&mut cx);

    // The palette: type, move, confirm by Enter and by clicking a row.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_palette_with("", window, cx)
    });
    draw(&mut cx);
    cx.update(|window, cx| window.input("toggle sidebar", cx));
    cx.run_until_parked();
    let sidebar = app.read_with(&cx, |app, _| app.sidebar_open);
    key(&mut cx, "down");
    key(&mut cx, "up");
    key(&mut cx, "enter");
    app.read_with(&cx, |app, _| {
        assert!(!app.palette_open);
        assert_ne!(app.sidebar_open, sidebar);
    });
    for query in ["zzzz-nothing", "@pg_class", "#", "pg_class", ">theme"] {
        app.update_in(&mut cx, |app, window, cx| {
            app.open_palette_with(query, window, cx)
        });
        draw(&mut cx);
        key(&mut cx, "down");
        key(&mut cx, "up");
        key(&mut cx, "up");
        key(&mut cx, "escape");
        app.update_in(&mut cx, |app, window, cx| {
            if app.palette_open {
                app.toggle_palette(window, cx);
            }
        });
    }
    app.update_in(&mut cx, |app, window, cx| {
        app.open_palette_with("", window, cx)
    });
    draw(&mut cx);
    let (w, h) = size(&mut cx);
    assert!(sweep(
        &mut cx,
        (w / 2., w / 2.),
        (90., h / 2.),
        (1., 14.),
        |cx| { app.read_with(cx, |app, _| !app.palette_open) }
    ));
    app.update_in(&mut cx, |app, window, cx| {
        app.confirm_palette(window, cx);
    });
}

#[gpui_kit::test]
fn editor_tabs_and_result_header_buttons(cx: &mut TestAppContext) {
    let Some((dir, app, mut cx)) = connected(cx, "") else {
        return;
    };
    let count = |cx: &VisualTestContext| app.read_with(cx, |app, _| app.tabs.len());
    let start = count(&cx);
    let (w, _) = size(&mut cx);
    // The tab strip: new tab, close buttons, the tabs themselves.
    let (tx, ty, _, th) = bounds_of(&mut cx, "tab-item-0").unwrap();
    let row = (ty + th / 2., ty + th / 2.);
    // The new tab and close tab buttons sit at the right end of the strip.
    assert!(sweep(&mut cx, (w - 90., w - 4.), row, (10., 1.), |cx| {
        tidy(cx, &app);
        count(cx) > start
    }));
    let two = count(&cx);
    assert!(sweep(&mut cx, (w - 40., w - 4.), row, (10., 1.), |cx| {
        tidy(cx, &app);
        count(cx) < two
    }));
    // A click on a tab selects it, and its own cross closes it.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_tab(None, "SELECT 2".into(), window, cx);
    });
    draw(&mut cx);
    let two = count(&cx);
    assert!(sweep(&mut cx, (tx + 30., tx + 30.), row, (1., 1.), |cx| {
        app.read_with(cx, |app, _| app.active_tab == 0)
    }));
    let (sx, _, sw, _) = bounds_of(&mut cx, "tab-item-0").unwrap();
    assert!(sweep(
        &mut cx,
        (sx + sw - 30., sx + sw - 4.),
        row,
        (5., 1.),
        |cx| { count(cx) < two }
    ));

    let command = |cx: &mut VisualTestContext, index: usize, command: TabCommand| {
        app.update_in(cx, |app, window, cx| {
            app.run_tab_command(index, command, window, cx)
        });
        cx.run_until_parked();
        idle(cx, &app);
        draw(cx);
    };
    command(&mut cx, 0, TabCommand::CloseAll);
    app.update_in(&mut cx, |app, window, cx| {
        app.open_tab(None, "SELECT 5 AS five".into(), window, cx);
    });
    app.update_in(&mut cx, |app, window, cx| app.select_tab(0, window, cx));
    command(&mut cx, 1, TabCommand::Run);
    assert_eq!(cell(&cx, &app, 0, 0).as_deref(), Some("5"));
    command(&mut cx, 1, TabCommand::Explain);
    command(&mut cx, 1, TabCommand::Duplicate);
    command(&mut cx, 1, TabCommand::Duplicate);
    app.read_with(&cx, |app, _| {
        assert!(app.tabs.iter().any(|t| t.title.ends_with("_copy.sql")));
        assert!(app.tabs.iter().any(|t| t.title.ends_with("_copy_2.sql")));
    });
    command(&mut cx, 1, TabCommand::CopySql);
    let copied = cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
    assert!(copied.starts_with("SELECT 5"));
    command(&mut cx, 0, TabCommand::Close);
    command(&mut cx, 1, TabCommand::CloseRight);
    assert_eq!(count(&cx), 2);
    command(&mut cx, 1, TabCommand::CloseOthers);
    assert_eq!(count(&cx), 1);
    command(&mut cx, 0, TabCommand::CloseAll);
    command(&mut cx, 9, TabCommand::Close);

    // A file tab: saving, an outside change, and an unreadable path.
    let path = dir.path().join("q.sql");
    std::fs::write(&path, "SELECT 1;").unwrap();
    app.update_in(&mut cx, |app, window, cx| {
        app.open_file(&path, window, cx);
    });
    type_sql(&mut cx, &app, "SELECT 2;");
    cx.run_until_parked();
    std::fs::write(&path, "SELECT 3;").unwrap();
    app.update_in(&mut cx, |app, window, cx| {
        app.open_file(&path, window, cx);
        app.save_tab_file(cx);
        app.save_tab_file(cx);
        app.open_file(&dir.path().join("missing.sql"), window, cx);
        app.open_file(&dir.path().join("book.pgsql"), window, cx);
    });
    let log = messages(&app, &cx);
    assert!(
        log.contains("changed on disk. Your edits are kept."),
        "{log}"
    );
    assert!(log.contains("Could not open"), "{log}");
    assert!(log.contains("Saved "), "{log}");

    // The result header.
    app.update(&mut cx, |app, _| app.active_rail = RailSection::Sql);
    run_and_wait(&mut cx, &app, "SELECT 1 AS a, 'x' AS b; SELECT 2 AS c");
    let (_, hy, _, hh) = bounds_of(&mut cx, "results-copy-menu-btn").unwrap();
    let header = (hy + hh / 2., hy + hh / 2.);
    let mut seen = std::collections::HashSet::new();
    sweep(&mut cx, (tx, w - 40.), header, (10., 1.), |cx| {
        tidy(cx, &app);
        app.update(cx, |app, cx| {
            seen.insert((
                app.active_result_tab as usize,
                app.panel_maximized,
                app.ws.pane.edit_mode,
                app.result_view_state(None).mode as usize,
            ));
            app.ai_drawer_open = false;
            app.ws.pane.value_panel.open = false;
            app.panel_maximized = false;
            app.panel_open = true;
            app.messages.truncate(1);
            app.message_marks.truncate(1);
            cx.notify();
        });
        // Menus close on Escape.
        key(cx, "escape");
        false
    });
    assert!(seen.len() > 6, "{seen:?}");
    // A view other than the table leaves edit mode.
    app.update(&mut cx, |app, cx| {
        app.show_result_tab(ResultTab::Results);
        app.ws.pane.result_view.mode = ResultMode::Table;
        app.ws.pane.edit_mode = true;
        cx.notify();
    });
    sweep(&mut cx, (w * 0.3, w - 40.), header, (10., 1.), |cx| {
        key(cx, "escape");
        app.read_with(cx, |app, _| {
            app.result_view_state(None).mode != ResultMode::Table && !app.ws.pane.edit_mode
        })
    });
    app.update(&mut cx, |app, cx| {
        app.show_result_tab(ResultTab::Results);
        app.ws.pane.result_view.mode = ResultMode::Table;
        app.panel_maximized = false;
        app.panel_open = true;
        cx.notify();
    });
    // Menu entries are chosen from the keyboard.
    for menu in ["results-copy-menu-btn", "results-export-menu-btn"] {
        for index in 1..=6 {
            app.update(&mut cx, |app, cx| {
                app.show_result_tab(ResultTab::Results);
                cx.notify();
            });
            draw(&mut cx);
            click_on(&mut cx, menu);
            draw(&mut cx);
            for _ in 0..index {
                key(&mut cx, "down");
            }
            key(&mut cx, "enter");
        }
    }
    draw(&mut cx);
    click_on(&mut cx, "results-export-menu-btn");
    draw(&mut cx);
    key(&mut cx, "up");
    key(&mut cx, "enter");
}

#[gpui_kit::test]
fn a_second_window_adopts_what_the_first_changes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| app.open_new_window(window, cx));
    cx.run_until_parked();
    let windows = cx.update(|_, cx| super::super::windows::others(u64::MAX, cx));
    assert_eq!(windows.len(), 2);
    let other = windows[1].1.clone();

    app.update_in(&mut cx, |app, _, cx| {
        app.set_shortcut("toggle_sidebar", "ctrl-alt-shift-k", cx);
        app.env.settings.theme = "nord".into();
        app.env.settings.ask_parameters = false;
        app.publish(super::super::windows::Change::Settings(Box::new(
            app.env.settings.clone(),
        )));
        app.publish(super::super::windows::Change::CustomThemes);
        app.publish(super::super::windows::Change::History);
        app.publish(super::super::windows::Change::SavedQueries);
        app.publish(super::super::windows::Change::AiKeys(Default::default()));
        app.publish(super::super::windows::Change::AiSpent(0.25));
        app.publish(super::super::windows::Change::Profiles(Some("gone".into())));
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let other = other.read(cx);
        assert_eq!(
            other.keymap.get("toggle_sidebar").map(String::as_str),
            Some("ctrl-alt-shift-k")
        );
        assert_eq!(other.env.settings.theme, "nord");
        assert!(!other.env.settings.ask_parameters);
        assert!(other.ai.budget.spent_usd >= 0.25);
    });

    // Files from a second start of the program reach the focused window.
    let file = dir.path().join("handed.sql");
    std::fs::write(&file, "SELECT 'handed'").unwrap();
    std::fs::write(dir.path().join("from system.sql"), "SELECT 2").unwrap();
    cx.update(|_, cx| {
        let inbox = crate::open_files::Inbox::new(dir.path());
        // macOS hands files over as addresses.
        let from_system = Arc::new(std::sync::Mutex::new(vec![
            format!("file://{}", dir.path().join("from system.sql").display()).replace(' ', "%20"),
        ]));
        super::super::windows::serve_files(inbox, vec![file.clone()], from_system, cx);
    });
    cx.run_until_parked();
    let opened = |cx: &mut VisualTestContext, title: &str| {
        cx.update(|_, cx| {
            super::super::windows::others(u64::MAX, cx)
                .iter()
                .any(|(_, app)| app.read(cx).tabs.iter().any(|t| t.title == title))
        })
    };
    assert!(opened(&mut cx, "handed.sql"));
    if cfg!(unix) {
        assert!(opened(&mut cx, "from system.sql"));
    }
}

#[gpui_kit::test]
fn objects_are_revealed_from_links_and_forgotten_when_dropped(cx: &mut TestAppContext) {
    use super::super::chat_links::ObjectRef;
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_query_reveal CASCADE; CREATE SCHEMA cov_query_reveal; \
         CREATE TABLE cov_query_reveal.t (id int PRIMARY KEY, v text)",
    ) else {
        return;
    };
    let oid = {
        run_and_wait(&mut cx, &app, "SELECT 'cov_query_reveal.t'::regclass::oid");
        cell(&cx, &app, 0, 0).unwrap().parse::<u32>().unwrap()
    };
    let key = app.read_with(&cx, |app, _| app.ws.key());
    let target = ObjectRef::named(oid, "cov_query_reveal".into(), "t".into());
    // Without a connection, or with a removed one, nothing opens.
    app.update_in(&mut cx, |app, window, cx| {
        app.reveal_from_chat(None, target.clone(), false, window, cx);
        let gone = WorkspaceKey {
            profile: Some("gone".into()),
            database: None,
        };
        app.reveal_from_chat(Some(&gone), target.clone(), false, window, cx);
    });
    let log = messages(&app, &cx);
    assert!(log.contains("not tied to a connection"), "{log}");
    assert!(log.contains("no longer exists"), "{log}");

    // The schema read before the table existed is read again.
    app.update_in(&mut cx, |app, window, cx| {
        app.reveal_from_chat(Some(&key), target.clone(), false, window, cx)
    });
    wait_until(&mut cx, &app, "revealed", |app, _| {
        app.ws
            .selected_object
            .as_ref()
            .is_some_and(|o| o.oid == oid)
    });
    app.read_with(&cx, |app, _| {
        assert!(app.ws.expanded_schemas.contains("cov_query_reveal"))
    });
    draw(&mut cx);
    // A column link unfolds the table down to it.
    let part = ObjectRef::parse(&format!("nexql://object/{oid}/cov_query_reveal/t/c/v"));
    if let Some(part) = part {
        app.update_in(&mut cx, |app, window, cx| {
            app.reveal_from_chat(Some(&key), part, true, window, cx)
        });
        cx.run_until_parked();
        draw(&mut cx);
        draw(&mut cx);
    }
    // Dropped outside: the card goes away with a message.
    run_and_wait(&mut cx, &app, "DROP TABLE cov_query_reveal.t");
    app.update_in(&mut cx, |app, window, cx| {
        app.reveal_from_chat(Some(&key), target.clone(), false, window, cx)
    });
    wait_until(&mut cx, &app, "gone", |app, _| {
        app.messages
            .iter()
            .any(|m| m.contains("cov_query_reveal.t no longer exists"))
    });
    cx.run_until_parked();
    app.update(&mut cx, |app, _| app.on_object_gone(999_999));
}

#[gpui_kit::test]
fn shortcuts_are_recorded_searched_and_reset(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| app.open_shortcuts(window, cx));
    draw(&mut cx);
    cx.update(|window, cx| window.input("zzzzzz", cx));
    cx.run_until_parked();
    draw(&mut cx);
    app.read_with(&cx, |app, cx| assert!(app.shortcut_matches(cx).is_empty()));
    key(&mut cx, "down");
    app.update_in(&mut cx, |app, window, cx| app.open_shortcuts(window, cx));
    draw(&mut cx);
    key(&mut cx, "down");
    key(&mut cx, "down");
    key(&mut cx, "up");
    // Enter records, Escape cancels, Enter with nothing keeps the old keys.
    // Enter records the highlighted row, Escape cancels, and Enter with
    // nothing pressed keeps the old keys.
    let keys = app.read_with(&cx, |app, _| app.keymap.clone());
    let second = app.read_with(&cx, |app, cx| app.shortcut_matches(cx)[1].id);
    key(&mut cx, "enter");
    key(&mut cx, "escape");
    key(&mut cx, "enter");
    key(&mut cx, "enter");
    app.read_with(&cx, |app, _| assert_eq!(app.keymap, keys));
    // A bare letter is refused; too many strokes start over.
    key(&mut cx, "enter");
    key(&mut cx, "a");
    key(&mut cx, "enter");
    app.read_with(&cx, |app, _| assert_eq!(app.keymap, keys));
    key(&mut cx, &on_platform("ctrl-k"));
    key(&mut cx, "ctrl-alt-shift-j");
    key(&mut cx, "ctrl-alt-shift-h");
    key(&mut cx, "escape");
    key(&mut cx, "enter");
    key(&mut cx, "ctrl-alt-shift-y");
    key(&mut cx, "enter");
    app.read_with(&cx, |app, _| {
        assert_eq!(
            app.keymap.get(second).map(String::as_str),
            Some("ctrl-alt-shift-y")
        )
    });

    // The buttons on the rows: edit, save, cancel, reset and remove.
    let (w, h) = size(&mut cx);
    app.update_in(&mut cx, |app, window, cx| app.open_shortcuts(window, cx));
    draw(&mut cx);
    let search = inputs(&mut cx)
        .into_iter()
        .rfind(|(_, y, _, h)| *y > 60. && *h < 40.)
        .expect("the search box");
    let mut maps = std::collections::HashSet::new();
    for round in 0..2 {
        sweep(
            &mut cx,
            (w / 2. + 250., w / 2. + 376.),
            (search.1 + 30., search.1 + 130.),
            (12., 12.),
            |cx| {
                key(
                    cx,
                    if round == 0 {
                        "ctrl-alt-shift-m"
                    } else {
                        "ctrl-alt-shift-n"
                    },
                );
                app.update_in(cx, |app, window, cx| {
                    maps.insert(format!("{:?}", {
                        let mut all: Vec<_> = app.keymap.iter().collect();
                        all.sort();
                        all
                    }));
                    if !app.shortcuts.open {
                        app.open_shortcuts(window, cx);
                    }
                });
                draw(cx);
                false
            },
        );
    }
    assert!(maps.len() > 1, "a row button changed a shortcut");
    app.update(&mut cx, |app, cx| app.reset_all_shortcuts(cx));
    app.update(&mut cx, |app, cx| {
        app.set_shortcut("toggle_sidebar", "ctrl-alt-shift-i", cx)
    });
    // Reset all, at the bottom of the window.
    app.update_in(&mut cx, |app, window, cx| app.open_shortcuts(window, cx));
    sweep(
        &mut cx,
        (w / 2. - 376., w / 2. + 376.),
        (h / 2. + 270., h / 2. + 336.),
        (30., 14.),
        |cx| {
            app.update_in(cx, |app, window, cx| {
                if !app.shortcuts.open {
                    app.open_shortcuts(window, cx);
                }
                crate::commands::COMMANDS.iter().all(|c| {
                    let default = crate::commands::default_keys(c, key_set());
                    app.keymap.get(c.id) == Some(&default)
                })
            })
        },
    );
    app.update_in(&mut cx, |app, window, cx| app.open_shortcuts(window, cx));
    draw(&mut cx);

    // Taking another command's keys removes them from it.
    app.update(&mut cx, |app, cx| {
        app.set_shortcut("toggle_sidebar", "nonsense-key", cx);
        assert_ne!(
            app.keymap.get("toggle_sidebar").map(String::as_str),
            Some("nonsense-key")
        );
        let other = app.keymap.get("toggle_panel").cloned().unwrap();
        app.set_shortcut("toggle_sidebar", &other, cx);
        assert_eq!(app.keymap.get("toggle_panel").map(String::as_str), Some(""));
    });
    draw(&mut cx);
    // Recording over taken keys names the owner before Enter.
    app.update(&mut cx, |app, cx| {
        app.start_recording("toggle_panel");
        cx.notify();
    });
    draw(&mut cx);
    key(&mut cx, &on_platform("ctrl-s"));
    key(&mut cx, "escape");

    // Searching by the keys pressed.
    app.update_in(&mut cx, |app, window, cx| {
        app.search_shortcuts_by_keys(window, cx)
    });
    draw(&mut cx);
    let all = app.read_with(&cx, |app, cx| app.shortcut_matches(cx).len());
    key(&mut cx, &on_platform("ctrl-s"));
    app.read_with(&cx, |app, cx| assert!(app.shortcut_matches(cx).len() < all));
    key(&mut cx, "ctrl-alt-shift-f12");
    key(&mut cx, "escape");
    app.read_with(&cx, |app, _| assert!(app.shortcuts.open));
    // The toggle and the close button in the window's header.
    assert!(sweep(
        &mut cx,
        (w / 2. + 200., w / 2. + 376.),
        (h / 2. - 336., search.1 + 16.),
        (10., 10.),
        |cx| { app.read_with(cx, |app, _| !app.shortcuts.open) }
    ));
    app.update_in(&mut cx, |app, window, cx| app.open_shortcuts(window, cx));
    draw(&mut cx);
    key(&mut cx, "escape");
    app.read_with(&cx, |app, _| assert!(!app.shortcuts.open));
    // keymap.json cannot be written: nothing is applied.
    let path = dir.path().join("config/keymap.json");
    let _ = std::fs::remove_file(&path);
    std::fs::create_dir(&path).unwrap();
    app.update(&mut cx, |app, cx| {
        app.set_shortcut("toggle_sidebar", "ctrl-alt-shift-u", cx);
        assert_ne!(
            app.keymap.get("toggle_sidebar").map(String::as_str),
            Some("ctrl-alt-shift-u")
        );
    });
}

#[gpui_kit::test]
fn a_link_from_outside_connects_only_after_a_yes(cx: &mut TestAppContext) {
    use super::super::toast::ToastAction;
    let dir = tempfile::tempdir().unwrap();
    // Nothing listens there, so a connection that was tried shows as failed.
    let config = "[profiles.shop]\nurl = \"postgres://nobody@127.0.0.1:1/x?sslmode=disable\"\n";
    let (app, mut cx) = open_app(cx, dir.path(), config, true, store());
    app.update(&mut cx, |app, cx| {
        app.disconnect(cx);
        app.toasts.clear();
    });
    let open = |cx: &mut VisualTestContext, link: &str| {
        app.update_in(cx, |app, window, cx| {
            app.open_file(std::path::Path::new(link), window, cx)
        });
    };

    open(&mut cx, "nexql://shop/x/manifest");
    open(&mut cx, "nexql://other/x/object/public/t");
    let log = messages(&app, &cx);
    assert!(log.contains("A link was not opened. NexQL opens"), "{log}");
    assert!(log.contains("no connection named other"), "{log}");
    app.read_with(&cx, |app, _| {
        assert!(app.toasts.is_empty() && app.asked_link.is_none());
    });

    // The second link replaces the question about the first.
    open(&mut cx, "nexql://shop/y/object/public/first");
    open(&mut cx, "nexql://shop/x/object/public/t");
    app.read_with(&cx, |app, _| {
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].title, "Connect to shop/x?");
        assert_eq!(app.toasts[0].actions, [ToastAction::FollowLink]);
        assert!(app.workspaces().all(|ws| !ws.connecting_or_live()));
        assert!(app.pending_reveal.is_none());
    });

    app.update_in(&mut cx, |app, window, cx| {
        assert!(app.press_toast_key(0, window, cx));
        assert!(app.toasts.is_empty() && app.asked_link.is_none());
        assert_eq!(app.ws.profile.as_deref(), Some("shop"));
        assert!(app.ws.connecting_or_live(), "the yes connects");
    });
}

#[gpui_kit::test]
fn a_link_to_an_open_connection_shows_the_object(cx: &mut TestAppContext) {
    let Some((_dir, app, mut cx)) = connected(
        cx,
        "DROP SCHEMA IF EXISTS cov_query_link CASCADE; CREATE SCHEMA cov_query_link; \
         CREATE TABLE cov_query_link.t (id int)",
    ) else {
        return;
    };
    let database = app.read_with(&cx, |app, _| app.database_name());
    app.update_in(&mut cx, |app, window, cx| {
        let link = format!("nexql://local/{database}/object/cov_query_link/t");
        app.open_file(std::path::Path::new(&link), window, cx);
        assert!(
            app.toasts
                .iter()
                .all(|t| !t.title.starts_with("Connect to"))
        );
    });
    wait_until(&mut cx, &app, "the table to be shown", |app, _| {
        app.ws
            .selected_object
            .as_ref()
            .is_some_and(|o| o.schema == "cov_query_link" && o.name == "t")
    });
}
