//! Asks before closing a window or quitting would lose work on a connection.

use crate::kit::zpx;
use crate::psql::PsqlTerminal;
use gpui_kit::{
    App, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, hsla,
};

use super::ui::{Btn, CARD_RADIUS};
use super::{NexqlDesktopApp, windows};

/// What would end the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QuitKind {
    CloseWindow,
    RestartForUpdate,
}

impl NexqlDesktopApp {
    /// Each connection holding work that closing this window would lose, and
    /// what it is.
    fn unfinished_work(&self) -> Vec<(String, String)> {
        let mut held: Vec<_> = self
            .workspaces()
            .filter_map(|ws| {
                // Ending psql rolls back a transaction open in it, and there
                // is no asking it whether one is.
                let psql = ws.psql.as_ref().is_some_and(PsqlTerminal::is_running);
                let what = match ws.unsaved() {
                    Some(work) => self.held_text(&work),
                    None if psql => {
                        "a psql session running (a transaction open in it would be rolled back)"
                            .to_string()
                    }
                    None => return None,
                };
                Some((self.target_name(&ws.key()), what))
            })
            .collect();
        held.sort();
        held
    }

    /// What `kind` would lose: a restart ends every window, not just this one.
    fn work_at_risk(&self, kind: QuitKind, cx: &App) -> Vec<(String, String)> {
        let mut held = self.unfinished_work();
        if kind == QuitKind::RestartForUpdate {
            for (_, app) in windows::others(self.seq, cx) {
                held.extend(app.read(cx).unfinished_work());
            }
        }
        held
    }

    /// True when `kind` may go ahead now; otherwise the question is put up.
    pub(super) fn may_quit(&mut self, kind: QuitKind, cx: &mut Context<Self>) -> bool {
        if self.work_at_risk(kind, cx).is_empty() {
            return true;
        }
        self.quit_prompt = Some(kind);
        cx.notify();
        false
    }

    pub(super) fn keep_working(&mut self, cx: &mut Context<Self>) {
        self.quit_prompt = None;
        cx.notify();
    }

    fn quit_anyway(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.quit_prompt.take() {
            Some(QuitKind::CloseWindow) => {
                self.close_down(window, cx);
                window.remove_window();
            }
            Some(QuitKind::RestartForUpdate) => self.relaunch_into_update(window, cx),
            None => {}
        }
    }

    /// Everything a window does before it goes away for good.
    pub(super) fn close_down(&mut self, window: &Window, cx: &mut Context<Self>) {
        // A turn still running is stopped, and what it said so far is kept.
        if self.ai.busy {
            self.stop_chat(cx);
            self.save_chat();
        }
        self.save_before_quit(window, cx);
        windows::forget(self.seq, cx);
    }

    /// Writes the window and tabs (or keeps the unsaved text of a window that
    /// is not restored), and cancels what is running.
    fn save_before_quit(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.primary {
            self.window_now = Some(crate::window_state::SavedWindow::from_bounds(
                window.window_bounds(),
            ));
            self.note_ui_changes();
            self.save_workspace_now();
        } else {
            self.keep_unsaved_text(true, cx);
        }
        self.cancel_all_running();
    }

    pub(super) fn save_every_window(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.save_before_quit(window, cx);
        for (handle, app) in windows::others(self.seq, cx) {
            let _ = handle.update(cx, |_, window, cx| {
                app.update(cx, |app, cx| app.save_before_quit(window, cx));
            });
        }
    }

    fn quit_question(&self, kind: QuitKind, cx: &App) -> (&'static str, &'static str) {
        match kind {
            QuitKind::RestartForUpdate => ("Restart and lose unfinished work?", "Restart anyway"),
            QuitKind::CloseWindow if windows::others(self.seq, cx).is_empty() => {
                ("Quit and lose unfinished work?", "Quit anyway")
            }
            QuitKind::CloseWindow => (
                "Close this window and lose unfinished work?",
                "Close anyway",
            ),
        }
    }

    /// The dialog in words, for screen readers.
    pub(super) fn quit_text(&self, cx: &App) -> (String, String) {
        let kind = self.quit_prompt.unwrap_or(QuitKind::CloseWindow);
        let lost: Vec<String> = self
            .work_at_risk(kind, cx)
            .into_iter()
            .map(|(label, what)| format!("{label} has {what}."))
            .collect();
        (self.quit_question(kind, cx).0.to_string(), lost.join(" "))
    }

    pub(super) fn render_quit_prompt(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let kind = self.quit_prompt.unwrap_or(QuitKind::CloseWindow);
        let (question, action) = self.quit_question(kind, cx);
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.5))
            .child(
                div()
                    .w(zpx(440.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded(zpx(CARD_RADIUS))
                    .bg(self.c(self.palette.bg0))
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .shadow_lg()
                    .child(question)
                    .children(
                        self.work_at_risk(kind, cx)
                            .into_iter()
                            .map(|(label, what)| self.muted(format!("{label} has {what}."))),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .pt_2()
                            .child(
                                self.button("quit-cancel", "Keep working", Btn::Primary)
                                    .on_click(cx.listener(|this, _, _, cx| this.keep_working(cx))),
                            )
                            .child(self.button("quit-confirm", action, Btn::Normal).on_click(
                                cx.listener(|this, _, window, cx| this.quit_anyway(window, cx)),
                            )),
                    ),
            )
    }
}
