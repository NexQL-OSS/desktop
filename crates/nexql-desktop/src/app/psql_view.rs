//! The embedded `psql` terminal pane.

use std::time::Duration;

use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _,
    ScrollEvent, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use nexql_policy::AccessMode;
use nexql_state::PrivacyMode;

use super::ui::Btn;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, ResultTab};
use crate::psql::{PsqlOptions, PsqlTerminal, encode_key};

const ROWS: u16 = 24;

/// Columns that fit the result pane. The glyph width is an estimate.
fn columns_for(window: &Window) -> u16 {
    let width = f32::from(window.viewport_size().width);
    // The rail and sidebar take about 300px; a cell is about 7.2px wide.
    ((width - 320.) / 7.2).clamp(60., 240.) as u16
}

impl NexqlDesktopApp {
    pub(super) fn stop_psql(&mut self) {
        // Dropping the terminal kills the process.
        self.psql = None;
        self.psql_error = None;
    }

    pub(super) fn start_psql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.live() else {
            self.psql_error = Some("Connect first.".into());
            cx.notify();
            return;
        };
        let options = PsqlOptions {
            tunneled: live.session.is_tunneled(),
            read_only: self.access_mode == AccessMode::Read,
            no_history: self.env.state_store.privacy() == PrivacyMode::HipaaStrict,
        };
        match PsqlTerminal::spawn(live.session.params(), options, ROWS, columns_for(window)) {
            Ok(terminal) => {
                self.psql = Some(terminal);
                self.psql_error = None;
                self.psql_focus.focus(window, cx);
                self.poll_psql(cx);
            }
            Err(why) => self.psql_error = Some(why),
        }
        cx.notify();
    }

    /// Shows the psql pane with a running terminal that has the keyboard.
    pub(super) fn open_psql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The pane sits below the editor, which needs a tab to be shown.
        self.active_rail = RailSection::Sql;
        if self.tabs.is_empty() {
            self.open_tab(None, String::new(), window, cx);
        }
        self.show_result_tab(ResultTab::Psql);
        if self.psql.as_ref().is_some_and(PsqlTerminal::is_running) {
            self.psql_focus.focus(window, cx);
            cx.notify();
        } else {
            self.start_psql(window, cx);
        }
    }

    pub(super) fn fit_psql(&mut self, window: &Window) {
        if let Some(terminal) = self.psql.as_mut() {
            terminal.resize(ROWS, columns_for(window));
        }
    }

    /// Redraws while output arrives. Ends when psql exits or is stopped.
    fn poll_psql(&mut self, cx: &mut Context<Self>) {
        self.psql_epoch += 1;
        let epoch = self.psql_epoch;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(30))
                    .await;
                let running = this.update(cx, |app, cx| {
                    if app.psql_epoch != epoch {
                        return false;
                    }
                    let Some(terminal) = app.psql.as_mut() else {
                        return false;
                    };
                    if terminal.poll() {
                        cx.notify();
                    }
                    terminal.is_running()
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn psql_send(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if let Some(terminal) = self.psql.as_mut() {
            if let Err(why) = terminal.send(bytes) {
                self.psql_error = Some(why);
            }
            cx.notify();
        }
    }

    pub(super) fn render_psql_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.psql.as_ref().is_some_and(PsqlTerminal::is_running);

        let header = h_flex()
            .px_3()
            .py_1()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(self.c(self.palette.border))
            .child(if running {
                self.button("psql-toggle-btn", "Stop psql", Btn::Danger)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.stop_psql();
                        cx.notify();
                    }))
            } else {
                self.button("psql-toggle-btn", "Start psql", Btn::Primary)
                    .on_click(cx.listener(|this, _, window, cx| this.start_psql(window, cx)))
            })
            .child(self.muted(if self.access_mode == AccessMode::Read {
                "Starts with read-only transactions. This guards against mistakes only."
            } else {
                "psql runs what you type, with this user's full rights."
            }));

        let mut screen = v_flex()
            .id("psql-screen")
            .track_focus(&self.psql_focus)
            .key_context("PsqlTerminal")
            .flex_1()
            .min_h_0()
            .p_2()
            .overflow_hidden()
            .text_ui()
            .line_height(px(15.))
            .font_family(cx.theme().mono_font_family.clone())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.psql_focus.focus(window, cx)),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let delta = f32::from(event.delta.pixel_delta(px(15.)).y);
                if let Some(terminal) = this.psql.as_mut() {
                    terminal.scroll((delta / 15.).round() as i32);
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let key = &event.keystroke;
                let modifiers = key.modifiers;
                if modifiers.platform {
                    return;
                }
                if modifiers.control && modifiers.shift && key.key == "v" {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        this.psql_send(text.as_bytes(), cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                if let Some(bytes) = encode_key(
                    &key.key,
                    key.key_char.as_deref(),
                    modifiers.control,
                    modifiers.alt,
                ) {
                    this.psql_send(&bytes, cx);
                    cx.stop_propagation();
                }
            }));

        if let Some(why) = &self.psql_error {
            screen = screen.child(
                div()
                    .text_color(self.c(self.palette.err))
                    .child(why.clone()),
            );
        }
        match &self.psql {
            Some(terminal) => {
                let lines = terminal.lines();
                // Keep the prompt in view when the pane is short.
                for line in lines {
                    screen = screen.child(
                        div()
                            .h(px(15.))
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .child(line.replace(' ', "\u{a0}")),
                    );
                }
                if !terminal.is_running() {
                    screen = screen.child(self.muted("psql has exited."));
                }
            }
            None => {
                screen =
                    screen.child(self.muted("A full psql terminal on the current connection."));
            }
        }

        v_flex().size_full().child(header).child(screen)
    }
}
