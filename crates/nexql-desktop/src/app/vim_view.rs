//! Vim modal editing in the SQL and notebook editors when the `vim` keymap
//! preset is active. A keystroke interceptor hands every key that reaches a
//! focused editor to [`crate::vim::Vim`] and applies what it returns; the
//! state machine itself has no GPUI code.

use gpui_kit::component::input::{EditorState, Redo, Undo};
use gpui_kit::{Action, App, Context, Entity, Focusable as _, Keystroke, Window};

use super::{NexqlDesktopApp, RailSection};
use crate::commands::RunCommand;
use crate::vim::{Buffer, Command, Key, Vim};

pub(super) const VIM_PRESET: &str = "vim";

/// Which editor a key went to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VimEditor {
    Query,
    Notebook,
}

/// Vim state for each editor. The register is per editor too.
#[derive(Default)]
pub(super) struct VimStates {
    pub query: Vim,
    pub notebook: Vim,
}

impl VimStates {
    pub fn get(&self, which: VimEditor) -> &Vim {
        match which {
            VimEditor::Query => &self.query,
            VimEditor::Notebook => &self.notebook,
        }
    }

    fn get_mut(&mut self, which: VimEditor) -> &mut Vim {
        match which {
            VimEditor::Query => &mut self.query,
            VimEditor::Notebook => &mut self.notebook,
        }
    }

    pub fn reset(&mut self) {
        self.query.reset();
        self.notebook.reset();
    }
}

impl NexqlDesktopApp {
    pub(super) fn vim_enabled(&self) -> bool {
        self.env.settings.keymap_preset == VIM_PRESET
    }

    fn vim_editor_entity(&self, which: VimEditor) -> &Entity<EditorState> {
        match which {
            VimEditor::Query => &self.editor,
            VimEditor::Notebook => &self.notebook_editor,
        }
    }

    fn focused_vim_editor(&self, window: &Window, cx: &App) -> Option<VimEditor> {
        [VimEditor::Query, VimEditor::Notebook]
            .into_iter()
            .find(|which| {
                self.vim_editor_entity(*which)
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            })
    }

    /// The editor whose Vim mode the status bar shows.
    pub(super) fn visible_vim_editor(&self) -> Option<VimEditor> {
        if !self.vim_enabled() {
            return None;
        }
        match self.active_rail {
            RailSection::Sql => Some(VimEditor::Query),
            RailSection::Notebooks => Some(VimEditor::Notebook),
            _ => None,
        }
    }

    /// Called for every keystroke before key bindings run. Returns whether
    /// Vim consumed it.
    pub(super) fn vim_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.vim_enabled() || self.palette_open {
            return false;
        }
        let Some(which) = self.focused_vim_editor(window, cx) else {
            return false;
        };
        let m = &keystroke.modifiers;
        let key = Key::from_keystroke(
            &keystroke.key,
            keystroke.key_char.as_deref(),
            m.control,
            m.alt,
            m.shift,
            m.platform,
        );
        let editor = self.vim_editor_entity(which).clone();
        let (text, cursor, selection) = {
            let state = editor.read(cx);
            (
                state.value().to_string(),
                state.cursor(),
                state.selected_range(),
            )
        };
        let vim = self.vim.get_mut(which);
        let status_before = vim.status();
        let outcome = vim.handle(
            key,
            &Buffer {
                text: &text,
                cursor,
                selection,
            },
        );
        let status_changed = vim.status() != status_before;

        if outcome.edit.is_some() || outcome.selection.is_some() {
            editor.update(cx, |state, cx| {
                if let Some(edit) = &outcome.edit {
                    state.set_selected_range(edit.range.clone(), cx);
                    state.replace(edit.text.clone(), window, cx);
                }
                if let Some(selection) = &outcome.selection {
                    state.set_selected_range_with_direction(
                        selection.range.clone(),
                        selection.reversed,
                        cx,
                    );
                }
            });
        }
        for command in &outcome.commands {
            self.run_vim_command(which, *command, window, cx);
        }
        if status_changed {
            cx.notify();
        }
        outcome.consumed
    }

    fn run_vim_command(
        &mut self,
        which: VimEditor,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Actions are dispatched (deferred) through the focused editor so the
        // same handlers as the key bindings and toolbar buttons run.
        let mut dispatch = |action: Box<dyn Action>, times: usize| {
            for _ in 0..times {
                window.dispatch_action(action.boxed_clone(), cx);
            }
        };
        match command {
            Command::Save => dispatch(Box::new(RunCommand { id: "save_query" }), 1),
            Command::Run => dispatch(Box::new(RunCommand { id: "run" }), 1),
            Command::Explain => dispatch(Box::new(RunCommand { id: "explain" }), 1),
            Command::Undo(n) => dispatch(Box::new(Undo), n),
            Command::Redo(n) => dispatch(Box::new(Redo), n),
            Command::Close => match which {
                VimEditor::Query => dispatch(Box::new(RunCommand { id: "close_tab" }), 1),
                VimEditor::Notebook => {
                    self.log(":q closes query tabs; notebooks stay open.");
                }
            },
        }
    }
}
