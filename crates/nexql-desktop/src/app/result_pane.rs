//! One result pane: a result grid and everything that belongs to it. Each
//! editor tab, and the shared notebook, has its own so that running one never
//! replaces what another shows.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::component::table::{TableEvent, TableState};
use gpui_kit::{AppContext as _, Context, Entity, Focusable as _, Subscription, Window};
use nexql_desktop_engine::EditTarget;
use nexql_theme::ThemePalette;
use uuid::Uuid;

use super::key_nav::ResultLinks;
use super::query::Outcome;
use super::result_view::ResultViewState;
use super::value_panel::ValuePanel;
use super::{NexqlDesktopApp, SnapshotKey, object_menu};
use crate::grid::{CellBlock, ResultGridDelegate, SpillConfig};
use crate::notebook::CellOutput;
use crate::result_where::WhereState;
use crate::staging::StagingBuffer;

/// Which result pane a run or a tab belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum PaneKey {
    /// The pane of the editor tab with this id.
    Tab(Uuid),
    /// Notebooks, and the window when no tab is open.
    Shared,
}

/// Everything a workspace holds for one result.
pub(super) struct ResultPane {
    pub table: Entity<TableState<ResultGridDelegate>>,
    _table_subs: [Subscription; 3],
    pub result_tab: Option<Uuid>,
    pub outcomes: Vec<Outcome>,
    pub last_error: Option<String>,
    pub last_exec_ms: Option<u128>,
    pub last_sql: String,
    pub results_cell: Option<Uuid>,
    pub edit_mode: bool,
    pub edit_target: Option<EditTarget>,
    pub edit_blocked: String,
    pub key_links: ResultLinks,
    pub staging: StagingBuffer,
    pub staging_preview: Option<String>,
    pub selected_cell: Option<(usize, usize)>,
    pub committing: bool,
    pub result_where: Option<String>,
    pub where_state: WhereState,
    pub value_panel: ValuePanel,
    pub results_gen: u64,
    pub result_snapshot: RefCell<Option<(SnapshotKey, Rc<CellOutput>)>>,
    pub result_view: ResultViewState,
    pub grid_stats: Option<String>,
    pub grid_version: u64,
    pub last_block: Option<CellBlock>,
    /// When this pane was last on screen, for freeing hidden panes first.
    pub last_shown: Instant,
    /// A run ended here while another pane was on screen.
    pub unseen: bool,
}

impl ResultPane {
    /// A new empty result pane that reports cell clicks to the window.
    pub(super) fn new(
        palette: &ThemePalette,
        spill: SpillConfig,
        window: &mut Window,
        cx: &mut Context<NexqlDesktopApp>,
    ) -> Self {
        let entity = cx.new(|cx| {
            TableState::new(ResultGridDelegate::empty(palette, spill), window, cx)
                .cell_selectable(true)
        });
        let weak = cx.weak_entity();
        entity.update(cx, |table, _| {
            table
                .delegate_mut()
                .set_cell_menu(Rc::new(move |row, col, menu, window, cx| {
                    object_menu::cell_menu(&weak, row, col, menu, window, cx)
                }));
        });
        let entity_id = entity.entity_id();
        let sub = cx.subscribe_in(&entity, window, |this, event_entity, event, window, cx| {
            if this.pane_hidden || this.ws.pane.table.entity_id() != event_entity.entity_id() {
                return;
            }
            match event {
                TableEvent::SelectCell(row, place) | TableEvent::DoubleClickedCell(row, place) => {
                    let col = this
                        .ws
                        .pane
                        .table
                        .read(cx)
                        .delegate()
                        .layout()
                        .source(*place);
                    let keep_block = this.ws.pane.table.update(cx, |table, _| {
                        let grid = table.delegate_mut();
                        grid.take_keep_block() || grid.is_dragging()
                    });
                    if !keep_block {
                        let table = this.ws.pane.table.clone();
                        cx.defer(move |cx| {
                            table.update(cx, |table, cx| {
                                table.delegate_mut().clear_block();
                                cx.notify();
                            });
                        });
                    }
                    if let Some(col) = col {
                        let edit = matches!(event, TableEvent::DoubleClickedCell(..));
                        this.select_cell(*row, col, edit, window, cx);
                    }
                }
                TableEvent::RightClickedCell(row, place) => {
                    let row = *row;
                    let place = *place;
                    let table = this.ws.pane.table.clone();
                    cx.defer(move |cx| {
                        table.update(cx, |table, cx| {
                            if !table.delegate().block_contains(row, place) {
                                table.delegate_mut().clear_block();
                                table.set_selected_cell(row, place, cx);
                            }
                        });
                    });
                    cx.notify();
                }
                TableEvent::ClearSelection => {
                    this.ws.pane.selected_cell = None;
                    let table = this.ws.pane.table.clone();
                    cx.defer(move |cx| {
                        table.update(cx, |table, cx| {
                            table.delegate_mut().set_selected_display(None);
                            cx.notify();
                        });
                    });
                    super::conn_workspace::set_value(
                        &this.cell_edit_input,
                        String::new(),
                        window,
                        cx,
                    );
                    this.refresh_grid_stats(cx);
                    cx.notify();
                }
                TableEvent::MoveColumn(..) => this.keep_columns(cx),
                _ => {}
            }
        });
        // The arrow keys go from cell to cell only once one is selected, and a
        // screen reader reads the selected one.
        let handle = entity.focus_handle(cx);
        let first_cell = cx.on_focus(&handle, window, move |this, window, cx| {
            if this.pane_hidden || this.ws.pane.table.entity_id() != entity_id {
                return;
            }
            let table = this.ws.pane.table.clone();
            table.update(cx, |table, cx| {
                if window.last_input_was_keyboard()
                    && table.selected_cell().is_none()
                    && table.delegate().active().is_some()
                {
                    table.set_selected_cell(0, 0, cx);
                }
            });
        });
        let observed = cx.observe(&entity, |this, table, cx| {
            if !this.pane_hidden
                && this.ws.pane.table.entity_id() == table.entity_id()
                && !this.background
            {
                this.on_grid_table_changed(cx);
            }
        });
        Self {
            table: entity,
            _table_subs: [sub, first_cell, observed],
            result_tab: None,
            outcomes: Vec::new(),
            last_error: None,
            last_exec_ms: None,
            last_sql: String::new(),
            results_cell: None,
            edit_mode: false,
            edit_target: None,
            edit_blocked: "Run a query on one table to edit its rows.".into(),
            key_links: Default::default(),
            staging: StagingBuffer::default(),
            staging_preview: None,
            selected_cell: None,
            committing: false,
            result_where: None,
            where_state: Default::default(),
            value_panel: Default::default(),
            results_gen: 0,
            result_snapshot: RefCell::new(None),
            result_view: Default::default(),
            grid_stats: None,
            grid_version: 0,
            last_block: None,
            last_shown: Instant::now(),
            unseen: false,
        }
    }

    /// Something a person would miss if this pane were dropped with its tab.
    pub(super) fn held_by_tab(&self) -> bool {
        !self.staging.is_empty() || self.committing
    }
}
