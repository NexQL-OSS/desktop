//! The embedded `psql` terminal pane.

use crate::kit::{tpx, zpx};
use std::time::Duration;

use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _,
    ScrollEvent, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use nexql_policy::AccessMode;
use nexql_state::PrivacyMode;

use super::ui::Btn;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, ResultTab};
use crate::psql::{PsqlOptions, PsqlTerminal, encode_key, psql_program};

const ROWS: u16 = 24;

/// Columns that fit the result pane. The glyph width is an estimate.
fn columns_for(window: &Window) -> u16 {
    let width = f32::from(window.viewport_size().width);
    // The rail and sidebar take about 300px; a cell is about 7.2px wide.
    // Both grow with the zoom, and the cell with the text size too.
    let (chrome, cell) = (f32::from(zpx(320.)), f32::from(tpx(7.2)));
    ((width - chrome) / cell).clamp(60., 240.) as u16
}

impl NexqlDesktopApp {
    pub(super) fn stop_psql(&mut self) {
        // Dropping the terminal kills the process.
        self.ws.psql = None;
        self.ws.psql_error = None;
    }

    pub(super) fn start_psql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.live() else {
            self.ws.psql_error = Some("Connect first.".into());
            cx.notify();
            return;
        };
        let params = live.session.params().clone();
        let name = self.ws.profile.clone().unwrap_or_default();
        let profile = self.config.profiles.get(&name).cloned();
        if profile
            .as_ref()
            .is_none_or(|p| p.password_command.is_none())
        {
            self.launch_psql(&params, window, cx);
            return;
        }
        // The login token this session connected with may have expired.
        let id = self.ws.id;
        let fresh = self.env.runtime.spawn(async move {
            crate::profiles::refresh_login(&name, profile.as_ref(), params).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let fresh = fresh.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update_in(cx, |app, window, cx| {
                // Another connection may be on screen by now.
                if app.ws.id != id {
                    return;
                }
                match fresh {
                    Ok(params) => app.launch_psql(&params, window, cx),
                    Err(why) => {
                        app.ws.psql_error = Some(why);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn launch_psql(
        &mut self,
        params: &nexql_conn::ConnectionParams,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.live() else {
            return;
        };
        let options = PsqlOptions {
            tunneled: live.session.is_tunneled(),
            read_only: self.ws.access_mode == AccessMode::Read,
            no_history: self.env.state_store.privacy() == PrivacyMode::HipaaStrict,
        };
        let user_dir = crate::pg_tools::user_tools_dir(self.env.settings.pg_tools_dir.as_deref());
        let program = match psql_program(user_dir.as_deref(), &self.env.data_dir) {
            Ok(program) => program,
            Err(why) => {
                self.note_missing_pg_tool("psql", None);
                self.ws.psql_error = Some(why);
                cx.notify();
                return;
            }
        };
        match PsqlTerminal::spawn(&program, params, options, ROWS, columns_for(window)) {
            Ok(terminal) => {
                self.ws.psql = Some(terminal);
                self.ws.psql_error = None;
                self.psql_focus.focus(window, cx);
                self.poll_psql(cx);
            }
            Err(why) => self.ws.psql_error = Some(why),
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
        if self.ws.psql.as_ref().is_some_and(PsqlTerminal::is_running) {
            self.psql_focus.focus(window, cx);
            cx.notify();
        } else {
            self.start_psql(window, cx);
        }
    }

    pub(super) fn fit_psql(&mut self, window: &Window) {
        if let Some(terminal) = self.ws.psql.as_mut() {
            terminal.resize(ROWS, columns_for(window));
        }
    }

    /// Redraws while output arrives. Ends when psql exits or is stopped.
    pub(super) fn poll_psql(&mut self, cx: &mut Context<Self>) {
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
                    let Some(terminal) = app.ws.psql.as_mut() else {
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
        if let Some(terminal) = self.ws.psql.as_mut() {
            if let Err(why) = terminal.send(bytes) {
                self.ws.psql_error = Some(why);
            }
            cx.notify();
        }
    }

    pub(super) fn render_psql_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.ws.psql.as_ref().is_some_and(PsqlTerminal::is_running);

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
            .child(self.muted(if self.ws.access_mode == AccessMode::Read {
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
            .line_height(zpx(15.))
            .font_family(cx.theme().mono_font_family.clone())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.psql_focus.focus(window, cx)),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let delta = f32::from(event.delta.pixel_delta(zpx(15.)).y);
                if let Some(terminal) = this.ws.psql.as_mut() {
                    terminal.scroll((delta / 15.).round() as i32);
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let key = &event.keystroke;
                let modifiers = key.modifiers;
                // Cmd+V pastes on a Mac; other platform keys are the window's.
                let cmd_v = this.mac
                    && key.key == "v"
                    && modifiers.platform
                    && !modifiers.control
                    && !modifiers.alt;
                if modifiers.platform && !cmd_v {
                    return;
                }
                if cmd_v || (modifiers.control && modifiers.shift && key.key == "v") {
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

        if let Some(why) = &self.ws.psql_error {
            screen = screen.child(
                div()
                    .text_color(self.c(self.palette.err))
                    .child(why.clone()),
            );
        }
        if self.ws.psql_error.is_some()
            && let Some(notice) = self.render_missing_pg_tool("psql-tools-download", &["psql"], cx)
        {
            screen = screen.child(notice);
        }
        match &self.ws.psql {
            Some(terminal) => {
                let lines = terminal.lines();
                // Keep the prompt in view when the pane is short.
                for line in lines {
                    screen = screen.child(
                        div()
                            .h(zpx(15.))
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
