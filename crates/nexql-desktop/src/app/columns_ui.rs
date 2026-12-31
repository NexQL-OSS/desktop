//! Hiding, pinning and moving result columns: the menu entries, what they do,
//! and keeping the choices with the editor tab.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div,
};

use super::NexqlDesktopApp;
use super::result_view::ViewTarget;
use super::ui::TextScale as _;
use crate::access::{Control as _, Role};
use crate::column_layout::ColumnLayout;
use crate::grid::change_columns;
use crate::kit::zpx;

/// What the column part of a cell's right-click menu does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ColumnCommand {
    Hide,
    Pin,
    Unpin,
    /// Brings back one hidden column, by its place in the result.
    Show(usize),
    ShowAll,
    AutoFit,
    AutoFitAll,
    Reset,
}

impl NexqlDesktopApp {
    pub(super) fn run_column_command(
        &mut self,
        col: usize,
        command: ColumnCommand,
        cx: &mut Context<Self>,
    ) {
        match command {
            ColumnCommand::AutoFit => {
                self.ws.pane.table.update(cx, |table, cx| {
                    table.delegate_mut().auto_fit_column(col);
                    table.refresh(cx);
                });
                cx.notify();
                return;
            }
            ColumnCommand::AutoFitAll => {
                self.ws.pane.table.update(cx, |table, cx| {
                    table.delegate_mut().auto_fit_all_columns();
                    table.refresh(cx);
                });
                cx.notify();
                return;
            }
            _ => {}
        }
        let change = |layout: &mut ColumnLayout| match command {
            ColumnCommand::Hide => {
                layout.hide(col);
            }
            ColumnCommand::Pin => layout.set_pinned(col, true),
            ColumnCommand::Unpin => layout.set_pinned(col, false),
            ColumnCommand::Show(source) => layout.show(source),
            ColumnCommand::ShowAll => layout.show_all(),
            ColumnCommand::Reset => layout.reset(),
            ColumnCommand::AutoFit | ColumnCommand::AutoFitAll => {}
        };
        self.ws.pane.table.update(cx, |table, cx| {
            if command == ColumnCommand::Reset {
                table.delegate_mut().reset_column_widths();
            }
            change_columns(table, change, cx);
        });
        self.keep_columns(cx);
    }

    /// Writes the grid's column choices to the tab the result came from.
    pub(super) fn keep_columns(&mut self, cx: &mut Context<Self>) {
        let saved = self
            .ws
            .pane
            .table
            .read(cx)
            .delegate()
            .saved_columns()
            .cloned();
        if let Some(tab) = self
            .ws
            .pane
            .result_tab
            .and_then(|id| self.tabs.iter_mut().find(|t| t.id == id))
            && tab.columns != saved
        {
            tab.columns = saved;
            self.workspace_dirty = true;
        }
        cx.notify();
    }

    /// The source columns a copy or an export of `target` writes: those on
    /// screen in their order, or all of them when asked for.
    pub(super) fn columns_to_write(
        &self,
        target: ViewTarget,
        count: usize,
        cx: &Context<Self>,
    ) -> Vec<usize> {
        if target.is_some() || self.result_view_state(None).all_columns {
            return (0..count).collect();
        }
        let layout = self.ws.pane.table.read(cx).delegate().layout();
        layout
            .shown()
            .iter()
            .copied()
            .filter(|&c| c < count)
            .collect()
    }

    pub(super) fn hidden_columns(&self, cx: &Context<Self>) -> usize {
        self.ws
            .pane
            .table
            .read(cx)
            .delegate()
            .layout()
            .hidden()
            .count()
    }

    /// Says that columns are hidden, and brings them back on a click.
    pub(super) fn hidden_columns_chip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let hidden = self.hidden_columns(cx);
        if hidden == 0 {
            return None;
        }
        let label = match hidden {
            1 => "1 column hidden".to_string(),
            n => format!("{n} columns hidden"),
        };
        Some(
            h_flex()
                .id("hidden-columns-chip")
                .control(Role::Button, format!("{label}, show every column"))
                .gap_1()
                .items_center()
                .px_1p5()
                .rounded(zpx(10.))
                .border_1()
                .border_color(self.c(self.palette.border))
                .bg(self.c(self.palette.bg1))
                .cursor_pointer()
                .tooltip(|window, cx| Tooltip::new("Show every column").build(window, cx))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.run_column_command(0, ColumnCommand::ShowAll, cx);
                }))
                .child(Icon::new(LucideIcon::EyeOff).size(zpx(11.)))
                .child(div().text_small().child(label))
                .into_any_element(),
        )
    }
}
