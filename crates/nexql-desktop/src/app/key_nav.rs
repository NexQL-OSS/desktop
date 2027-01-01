//! Following foreign keys from a result cell, in either direction.

use std::sync::Arc;

use gpui_kit::{App, Context, Window};
use nexql_desktop_engine::{ColumnSchema, KeyLink, LinkDirection, PinnedSession, key_links};
use nexql_policy::AccessMode;
use tokio::sync::mpsc;

use super::conn_workspace::{Workspace, WorkspaceId};
use super::query::Origin;
use super::result_pane::PaneKey;
use super::{NexqlDesktopApp, ResultTab, UiEvent};

/// The foreign keys around the visible result, and where its columns come from.
#[derive(Debug, Default)]
pub(super) struct ResultLinks {
    pub schema: Vec<ColumnSchema>,
    pub links: Vec<KeyLink>,
}

/// Which result the foreign keys are read for, so a late answer about an
/// earlier one is dropped.
#[derive(Debug, Clone, Copy)]
pub(super) struct LinkRequest {
    pub workspace: WorkspaceId,
    pub result_index: usize,
    /// The pane the links were asked for.
    pub pane: PaneKey,
    /// That pane's `results_gen` when they were asked for.
    pub run: u64,
}

/// Reads the foreign keys of the tables behind `schema`. They are an extra, so
/// a failure only leaves the menu entries out.
pub(super) async fn read_links(
    meta: Arc<PinnedSession>,
    events: mpsc::UnboundedSender<UiEvent>,
    request: LinkRequest,
    schema: Vec<ColumnSchema>,
) {
    if let Ok(links) = key_links(&meta, &schema).await
        && !links.is_empty()
    {
        let _ = events.send(UiEvent::KeyLinks {
            workspace: request.workspace,
            request,
            found: ResultLinks { schema, links },
        });
    }
}

/// One foreign key that can be followed from a cell.
pub(super) struct CellLink {
    /// Its place in the result's links.
    pub index: usize,
    pub direction: LinkDirection,
    /// `schema.table (column)` at the other end.
    pub label: String,
}

impl Workspace {
    /// The SELECT that link `index` opens from a cell of a row that was read.
    fn link_sql(&self, row: usize, col: usize, index: usize, cx: &App) -> Option<String> {
        let found = &self.pane.key_links;
        let link = found.links.get(index)?;
        let delegate = self.pane.table.read(cx).delegate();
        let source = delegate.source_row(row)?;
        let values: Option<Vec<Option<String>>> = link
            .result_columns(&found.schema, col)?
            .into_iter()
            .map(|col| delegate.value(source, col))
            .collect();
        link.select_sql(&values?)
    }

    /// The foreign keys that can be followed from a cell.
    pub(super) fn cell_links(&self, row: usize, col: usize, cx: &App) -> Vec<CellLink> {
        self.pane
            .key_links
            .links
            .iter()
            .enumerate()
            .filter(|(index, _)| self.link_sql(row, col, *index, cx).is_some())
            .map(|(index, link)| CellLink {
                index,
                direction: link.direction,
                label: link.label(),
            })
            .collect()
    }
}

impl NexqlDesktopApp {
    pub(super) fn on_key_links(
        &mut self,
        request: LinkRequest,
        found: ResultLinks,
        cx: &Context<Self>,
    ) {
        self.in_pane(request.pane, |this| {
            let showing = this.ws.pane.table.read(cx).delegate().active_index();
            if request.run == this.ws.pane.results_gen && request.result_index == showing {
                this.ws.pane.key_links = found;
            }
        });
    }

    /// Opens the rows at the other end of a foreign key in a new tab and reads
    /// them, in a read-only transaction whatever the access mode is.
    pub(super) fn follow_key_link(
        &mut self,
        row: usize,
        col: usize,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sql) = self.ws.link_sql(row, col, index, cx) else {
            return;
        };
        // Checked first, so a refusal does not leave a tab behind.
        if self.ws.running.is_some() || self.ws.committing() {
            self.warn("A query is already running. Cancel it or wait for it.", cx);
            return;
        }
        let title = format!(
            "{}_by_key.sql",
            self.ws.pane.key_links.links[index].other_table
        );
        self.open_script_tab(title, sql.clone(), window, cx);
        if self.run(sql, AccessMode::Read, Origin::Editor, cx) {
            self.show_result_tab(ResultTab::Results);
        }
    }
}
