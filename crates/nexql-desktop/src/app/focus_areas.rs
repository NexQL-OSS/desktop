//! Getting around without a mouse: `F6` goes from one part of the window to
//! the next, and a dialog takes the focus, keeps it and gives it back.

use gpui_kit::component::FocusTrapElement as _;
use gpui_kit::{
    AnyElement, App, Context, FocusHandle, Focusable as _, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Role, Stateful, StatefulInteractiveElement as _, Styled as _,
    WeakFocusHandle, Window, div, prelude::FluentBuilder as _,
};

use super::{NexqlDesktopApp, RailSection, ResultTab};
use crate::access::Control as _;

/// The parts of the window, in the order `F6` visits them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Area {
    Explorer,
    Main,
    Results,
    Assistant,
}

const AREAS: [Area; 4] = [Area::Explorer, Area::Main, Area::Results, Area::Assistant];

/// What asks something over the window, from the bottom up: a later one is
/// drawn over an earlier one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dialog {
    Ddl,
    Connection,
    Palette,
    Shortcuts,
    Params,
    Word,
    DryRun,
    WholeTable,
    Locks,
    Quit,
}

const DIALOGS: [Dialog; 10] = [
    Dialog::Ddl,
    Dialog::Connection,
    Dialog::Palette,
    Dialog::Shortcuts,
    Dialog::Params,
    Dialog::Word,
    Dialog::DryRun,
    Dialog::WholeTable,
    Dialog::Locks,
    Dialog::Quit,
];

pub(super) struct FocusAreas {
    areas: [FocusHandle; AREAS.len()],
    dialogs: [FocusHandle; DIALOGS.len()],
    /// The dialog that has the focus, and what had it before the first one.
    shown: Option<Dialog>,
    before: Option<WeakFocusHandle>,
}

impl FocusAreas {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            areas: std::array::from_fn(|_| cx.focus_handle()),
            dialogs: std::array::from_fn(|_| cx.focus_handle()),
            shown: None,
            before: None,
        }
    }

    fn dialog(&self, dialog: Dialog) -> &FocusHandle {
        &self.dialogs[dialog as usize]
    }
}

impl NexqlDesktopApp {
    fn is_open(&self, dialog: Dialog) -> bool {
        match dialog {
            Dialog::Ddl => self.ddl_dialog.is_some(),
            Dialog::Connection => self.conn_form.open,
            Dialog::Palette => self.palette_open,
            Dialog::Shortcuts => self.shortcuts.open,
            Dialog::Params => self.params_prompt.is_some(),
            Dialog::Word => self.word_prompt.is_some(),
            Dialog::DryRun => self.ws.dry_run.is_some(),
            Dialog::WholeTable => self.ws.whole_table.is_some(),
            Dialog::Locks => self.ws.lock_forecast.as_ref().is_some_and(|p| p.is_shown()),
            Dialog::Quit => self.quit_prompt.is_some(),
        }
    }

    /// The open dialogs, the one on top last.
    pub(super) fn render_dialogs(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        DIALOGS
            .into_iter()
            .filter(|dialog| self.is_open(*dialog))
            .map(|dialog| {
                let content = match dialog {
                    Dialog::Ddl => self.render_ddl_dialog(cx).into_any_element(),
                    Dialog::Connection => self.render_connection_editor(cx).into_any_element(),
                    Dialog::Palette => self.render_palette_overlay(cx).into_any_element(),
                    Dialog::Shortcuts => self.render_shortcuts(cx).into_any_element(),
                    Dialog::Params => self.render_params_prompt(cx).into_any_element(),
                    Dialog::Word => self.render_word_prompt(cx).into_any_element(),
                    Dialog::DryRun => self.render_dry_run(cx).into_any_element(),
                    Dialog::WholeTable => self.render_whole_table_prompt(cx).into_any_element(),
                    Dialog::Locks => self.render_lock_prompt(cx).into_any_element(),
                    Dialog::Quit => self.render_quit_prompt(cx).into_any_element(),
                };
                let (name, about) = self.dialog_text(dialog, cx);
                div()
                    .absolute()
                    .inset_0()
                    .child(content)
                    .focus_trap(("dialog", dialog as usize), self.focus_areas.dialog(dialog))
                    .described(Role::Dialog, name)
                    .aria_description(about)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                    .into_any_element()
            })
            .collect()
    }

    /// The title of a dialog and what it asks or says, as read out when it
    /// opens.
    fn dialog_text(&self, dialog: Dialog, cx: &App) -> (String, String) {
        let title = |title: &str| (title.to_string(), String::new());
        match dialog {
            Dialog::Ddl => title(self.ddl_dialog.as_ref().map_or("", |d| d.kind.title())),
            Dialog::Connection => match &self.conn_form.editing_profile {
                Some(name) => title(&format!("Edit {name}")),
                None => title("New connection"),
            },
            Dialog::Palette => title("Command palette"),
            Dialog::Shortcuts => title("Keyboard shortcuts"),
            Dialog::Params => title(self.params_prompt_title()),
            Dialog::Word => title("Snippet word"),
            Dialog::DryRun => self.dry_run_text(),
            Dialog::WholeTable => self.whole_table_text(),
            Dialog::Locks => self.lock_text(),
            Dialog::Quit => self.quit_text(cx),
        }
    }

    /// Moves the focus into a dialog that was opened, and back out of one that
    /// was closed. Called before each draw.
    pub(super) fn follow_dialogs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let top = DIALOGS.into_iter().rev().find(|d| self.is_open(*d));
        let was = self.focus_areas.shown;
        if top == was {
            return;
        }
        self.focus_areas.shown = top;
        let Some(top) = top else {
            // Unless what closed it chose a place already.
            let left = was.is_some_and(|d| self.focus_areas.dialog(d).contains_focused(window, cx))
                || window.focused(cx).is_none();
            let before = self.focus_areas.before.take().and_then(|b| b.upgrade());
            if let Some(before) = before.filter(|_| left) {
                before.focus(window, cx);
            }
            return;
        };
        if was.is_none() {
            self.focus_areas.before = window.focused(cx).map(|f| f.downgrade());
        }
        // These put the cursor in their field themselves.
        let has_field = matches!(
            top,
            Dialog::Palette | Dialog::Shortcuts | Dialog::Params | Dialog::Word
        );
        let handle = self.focus_areas.dialog(top).clone();
        if !has_field && !handle.contains_focused(window, cx) {
            handle.focus(window, cx);
        }
    }

    /// Gives the focus back before the dialogs are drawn away, when only one is
    /// open. False when nothing had it.
    pub(super) fn leave_dialogs(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if DIALOGS.into_iter().any(|d| self.is_open(d)) {
            return false;
        }
        self.focus_areas.shown = None;
        let Some(before) = self.focus_areas.before.take().and_then(|b| b.upgrade()) else {
            return false;
        };
        before.focus(window, cx);
        true
    }

    /// What `Left` and `Right` do on a tree row.
    pub(super) fn on_fold(
        &self,
        cx: &Context<Self>,
        toggle: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl Fn(&mut Window, &mut App) + 'static {
        let this = cx.weak_entity();
        move |window, cx| {
            let _ = this.update(cx, |app, cx| toggle(app, window, cx));
        }
    }

    /// Wraps a part of the window so that `F6` finds it and a screen reader
    /// names it.
    pub(super) fn area(&self, area: Area, content: impl IntoElement) -> Stateful<gpui_kit::Div> {
        div()
            .id(("area", area as usize))
            .size_full()
            .described(Role::Region, self.area_name(area))
            .track_focus(&self.focus_areas.areas[area as usize])
            // A click beside the controls leaves the cursor in the editor.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .when(area == Area::Explorer, |el| {
                // The rows of the tree are a list to go through.
                el.on_key_down(|event, window, cx| {
                    if event.keystroke.modifiers.modified() {
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "down" => window.focus_next(cx),
                        "up" => window.focus_prev(cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                })
            })
            .child(content)
    }

    fn area_name(&self, area: Area) -> &'static str {
        match area {
            Area::Explorer => "Explorer",
            Area::Main => match self.active_rail {
                RailSection::Sql => "Editor",
                RailSection::Notebooks => "Notebook",
                RailSection::Dashboard => "Server",
                RailSection::Erd => "Diagram",
                RailSection::Settings => "Settings",
            },
            Area::Results => "Results",
            Area::Assistant => "Assistant",
        }
    }

    pub(super) fn area_with_focus(&self, window: &Window, cx: &App) -> Option<Area> {
        // The results are inside the main part, unless they are laid out apart.
        AREAS
            .into_iter()
            .rev()
            .find(|a| self.focus_areas.areas[*a as usize].contains_focused(window, cx))
    }

    #[cfg(test)]
    pub(super) fn dialog_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_areas
            .shown
            .is_some_and(|d| self.focus_areas.dialog(d).contains_focused(window, cx))
    }

    /// `F6` and `Shift+F6`. Parts that are not on screen are passed over.
    pub(super) fn go_to_next_area(
        &mut self,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.focus_areas.shown.is_some() {
            return;
        }
        let at = self.area_with_focus(window, cx).map(|a| a as usize);
        let count = AREAS.len();
        for step in 1..=count {
            let next = match (at, back) {
                (Some(at), false) => (at + step) % count,
                (Some(at), true) => (at + count - step) % count,
                (None, false) => step - 1,
                (None, true) => count - step,
            };
            if self.focus_area(AREAS[next], window, cx) {
                cx.notify();
                return;
            }
        }
    }

    fn results_shown(&self) -> bool {
        self.panel_open
            && match self.active_rail {
                RailSection::Settings => false,
                RailSection::Sql => !self.tabs.is_empty(),
                _ => true,
            }
    }

    fn grid_shown(&self, cx: &App) -> bool {
        self.active_result_tab == ResultTab::Results
            && self.ws.pane.table.read(cx).delegate().active().is_some()
    }

    fn focus_area(&self, area: Area, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let shown = match area {
            Area::Explorer => self.sidebar_open && self.active_rail != RailSection::Settings,
            Area::Main => !self.panel_maximized || self.panel_apart(),
            Area::Results => self.results_shown(),
            Area::Assistant => self.chat_visible(),
        };
        if !shown {
            return false;
        }
        // Where typing or arrow keys do something at once, and the part itself
        // elsewhere: Tab goes on from there.
        match area {
            Area::Main if self.active_rail == RailSection::Sql && !self.tabs.is_empty() => {
                self.editor.focus_handle(cx).focus(window, cx);
            }
            Area::Results if self.grid_shown(cx) => {
                self.ws.pane.table.focus_handle(cx).focus(window, cx);
            }
            _ => self.focus_areas.areas[area as usize]
                .clone()
                .focus(window, cx),
        }
        true
    }
}
