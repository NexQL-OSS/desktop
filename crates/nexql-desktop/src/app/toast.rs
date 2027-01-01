//! Toasts, and the way out of a statement that READ mode blocked.
//!
//! A toast floats above everything, dialogs included. Its buttons also answer
//! to keys (`toast_primary`, `toast_secondary`), and whatever it offers about a
//! blocked statement stays in the Messages panel after it closes.

use crate::kit::zpx;
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use nexql_policy::AccessMode;

use super::query::Origin;
use super::ui::{Btn, TextScale as _};
use super::{NexqlDesktopApp, ResultTab};
use crate::profiles::{limit_mode, mode_label};

const MAX_TOASTS: usize = 3;
/// Long enough to read it and decide.
const TOAST_FOR: Duration = Duration::from_secs(15);
const SQL_PREVIEW_CHARS: usize = 160;

/// A statement READ mode refused, kept so it can be run after all.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct BlockedRun {
    pub sql: String,
    pub origin: Origin,
    pub sent: Option<crate::sent_sql::SentSql>,
}

impl BlockedRun {
    /// SQL safe to show in previews (placeholders instead of parameter values).
    fn display_sql(&self) -> String {
        self.sent
            .as_ref()
            .map(|s| s.recorded(&self.sql))
            .unwrap_or_else(|| self.sql.clone())
    }
}

/// What a button on a toast or in the Messages panel does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToastAction {
    /// Runs the blocked statement in this mode and stays in the current one.
    RunOnce(AccessMode),
    /// Changes the mode, then runs the blocked statement.
    SwitchAndRun(AccessMode),
    Switch(AccessMode),
    /// The profile itself caps the mode; only its settings can change that.
    EditConnection,
    /// Turns on the setting, and connects now.
    ConnectAtStartup,
    /// Opens the page with the installers of this version.
    OpenDownloads,
    /// Goes back to the `Ctrl` shortcuts on macOS.
    UseCtrlKeys,
    /// Connects to what the link from outside names, then shows it.
    FollowLink,
}

impl ToastAction {
    pub fn label(self) -> String {
        match self {
            Self::RunOnce(mode) => format!("Run once in {}", mode_label(mode)),
            Self::SwitchAndRun(mode) => format!("Switch to {} and run", mode_label(mode)),
            Self::Switch(mode) => format!("Switch to {}", mode_label(mode)),
            Self::EditConnection => "Edit connection".into(),
            Self::ConnectAtStartup => "Connect at every start".into(),
            Self::OpenDownloads => "Open downloads".into(),
            Self::UseCtrlKeys => "Use Ctrl".into(),
            Self::FollowLink => "Connect".into(),
        }
    }
}

pub(super) struct Toast {
    id: u64,
    pub title: String,
    detail: String,
    pub actions: Vec<ToastAction>,
}

impl Toast {
    /// Said once, so it stays until the person closes or answers it.
    fn is_notice(&self) -> bool {
        self.actions.iter().any(|action| {
            matches!(
                action,
                ToastAction::UseCtrlKeys
                    | ToastAction::ConnectAtStartup
                    | ToastAction::OpenDownloads
                    | ToastAction::FollowLink
            )
        })
    }
}

/// `sql` on one line, shortened, so the person sees what would run. Line
/// breaks do not end it: the `WHERE` is usually on a later line.
pub(super) fn sql_preview(sql: &str) -> String {
    let flat = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(SQL_PREVIEW_CHARS).collect();
    if flat.chars().count() > SQL_PREVIEW_CHARS {
        out.push('…');
    }
    out
}

impl NexqlDesktopApp {
    /// The ways to get `needs` on this connection.
    fn mode_actions(&self, needs: AccessMode, has_statement: bool) -> Vec<ToastAction> {
        if limit_mode(needs, self.ws.access_ceiling) != needs {
            vec![ToastAction::EditConnection]
        } else if has_statement {
            vec![
                ToastAction::RunOnce(needs),
                ToastAction::SwitchAndRun(needs),
            ]
        } else {
            vec![ToastAction::Switch(needs)]
        }
    }

    /// Says that the access mode is in the way and offers what fixes it.
    /// With `blocked`, that includes running the statement.
    pub(super) fn offer_mode(
        &mut self,
        needs: AccessMode,
        why: impl Into<String>,
        blocked: Option<BlockedRun>,
        cx: &mut Context<Self>,
    ) {
        let actions = self.mode_actions(needs, blocked.is_some());
        let why = why.into();
        let detail = match &blocked {
            Some(run) => format!("{why}\n{}", sql_preview(&run.display_sql())),
            None => why,
        };
        self.ws.blocked_run = blocked;
        // Offered when its connection comes on screen.
        if self.background || self.pane_hidden {
            return;
        }
        // Only the latest offer means anything.
        self.clear_offers();
        self.push_toast(
            format!("Blocked by {} mode", mode_label(self.ws.access_mode)),
            detail,
            actions,
            cx,
        );
    }

    pub(super) fn push_toast(
        &mut self,
        title: String,
        detail: String,
        actions: Vec<ToastAction>,
        cx: &mut Context<Self>,
    ) {
        self.toast_seq += 1;
        let id = self.toast_seq;
        self.toasts.push(Toast {
            id,
            title,
            detail,
            actions,
        });
        if self.toasts.len() > MAX_TOASTS {
            self.toasts.remove(0);
        }
        if !self.toasts.last().is_some_and(Toast::is_notice) {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(TOAST_FOR).await;
                let _ = this.update(cx, |app, cx| app.close_toast(id, cx));
            })
            .detach();
        }
        cx.notify();
    }

    /// What someone coming from a version before 0.3 has to know, once.
    pub(super) fn tell_what_changed(&mut self, cx: &mut Context<Self>) {
        if !self.env.settings.just_updated_to_0_3() {
            return;
        }
        // Saving marks the file, so this is not shown again.
        self.env.settings.schema_version = crate::settings::SETTINGS_VERSION;
        self.save_settings();
        if !self.env.settings.connect_at_startup && !self.profile_names.is_empty() {
            self.push_toast(
                "NexQL now waits before it connects".into(),
                "Your last connection is selected but not opened until you start it. \
                 Change this in Settings › Connections."
                    .into(),
                vec![ToastAction::ConnectAtStartup],
                cx,
            );
        }
    }

    /// Closes the question about an earlier link: its button would answer for
    /// the newest one.
    pub(super) fn close_link_toasts(&mut self) {
        self.toasts
            .retain(|t| !t.actions.contains(&ToastAction::FollowLink));
    }

    fn close_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        self.toasts.retain(|t| t.id != id);
        cx.notify();
    }

    /// Escape closes the newest toast.
    pub(super) fn close_newest_toast(&mut self, cx: &mut Context<Self>) {
        self.toasts.pop();
        cx.notify();
    }

    /// Forgets a blocked statement and everything offered about it.
    pub(super) fn clear_mode_offer(&mut self) {
        self.ws.blocked_run = None;
        if !self.background {
            self.clear_offers();
        }
    }

    /// Closes every toast but a notice.
    pub(super) fn clear_offers(&mut self) {
        self.toasts.retain(Toast::is_notice);
    }

    /// Tells a Mac user from before, once, that shortcuts now use `Cmd`.
    pub(super) fn offer_ctrl_keys_once(&mut self, cx: &mut Context<Self>) {
        let store = &self.env.state_store;
        let file = std::fs::read_to_string(self.env.config_dir.join("settings.json")).ok();
        let noticed = crate::first_run::mac_keys_noticed(store);
        if !crate::first_run::mac_keys_notice_due(self.mac, file.as_deref(), noticed) {
            return;
        }
        let mut said = Vec::new();
        if let Some(keys) = self.keys_for("run") {
            said.push(format!("{keys} runs"));
        }
        if let Some(keys) = self.keys_for("palette") {
            said.push(format!("{keys} opens the palette"));
        }
        let detail = format!("{}. Use Ctrl instead?", said.join(", "));
        let title = "Shortcuts now use Cmd".to_string();
        self.log(format!(
            "{title}. Settings > Editor & keys can switch back to Ctrl."
        ));
        self.push_toast(title, detail, vec![ToastAction::UseCtrlKeys], cx);
        if let Err(why) = crate::first_run::mark_mac_keys_noticed(&self.env.state_store) {
            self.log(format!(
                "Could not save that the shortcut notice was shown: {why}"
            ));
        }
    }

    /// The key for button `index` of the newest toast. False when there is no
    /// such button, so the key can mean something else.
    pub(super) fn press_toast_key(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let action = self
            .toasts
            .last()
            .and_then(|t| t.actions.get(index).copied());
        if let Some(action) = action {
            self.run_toast_action(action, window, cx);
        }
        action.is_some()
    }

    pub(super) fn run_toast_action(
        &mut self,
        action: ToastAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A notice is about the app, not about the blocked statement.
        match action {
            ToastAction::UseCtrlKeys => self.set_mac_modifier("ctrl", cx),
            ToastAction::ConnectAtStartup => {
                self.env.settings.connect_at_startup = true;
                self.save_settings();
                if self.live().is_none() {
                    self.connect_current(false, cx);
                }
            }
            ToastAction::OpenDownloads => cx.open_url(&format!(
                "https://github.com/{}/releases/tag/v{}",
                crate::updater::REPO,
                crate::updater::CURRENT_VERSION
            )),
            ToastAction::FollowLink => self.follow_asked_link(window, cx),
            _ => return self.run_offer(action, window, cx),
        }
        self.toasts.retain(|t| !t.actions.contains(&action));
        cx.notify();
    }

    fn run_offer(&mut self, action: ToastAction, window: &mut Window, cx: &mut Context<Self>) {
        let blocked = self.ws.blocked_run.take();
        self.clear_offers();
        match action {
            ToastAction::RunOnce(mode) => {
                self.log(format!(
                    "Running one statement in {}; the mode stays {}.",
                    mode_label(mode),
                    mode_label(self.ws.access_mode)
                ));
                self.run_blocked(blocked, mode, cx);
            }
            ToastAction::SwitchAndRun(mode) => {
                self.set_access_mode(mode, cx);
                self.run_blocked(blocked, mode, cx);
            }
            ToastAction::Switch(mode) => self.set_access_mode(mode, cx),
            ToastAction::EditConnection => {
                if let Some(name) = self.ws.profile.clone() {
                    self.open_connection_editor_for(&name, window, cx);
                }
            }
            // Notices, answered by the caller.
            ToastAction::UseCtrlKeys
            | ToastAction::ConnectAtStartup
            | ToastAction::OpenDownloads
            | ToastAction::FollowLink => {}
        }
        cx.notify();
    }

    fn run_blocked(
        &mut self,
        blocked: Option<BlockedRun>,
        mode: AccessMode,
        cx: &mut Context<Self>,
    ) {
        let Some(BlockedRun { sql, origin, sent }) = blocked else {
            return;
        };
        let mode = limit_mode(mode, self.ws.access_ceiling);
        let started = match origin {
            Origin::Notebook(id) => self.run_notebook_sql(id, sql, mode, cx),
            origin => self.run_with_sent(sql, mode, origin, sent, cx),
        };
        if started {
            self.show_result_tab(ResultTab::Results);
        }
    }

    /// The bar above the messages while a blocked statement can still be run.
    pub(super) fn render_blocked_bar(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let blocked = self.ws.blocked_run.as_ref()?;
        let actions = self.mode_actions(AccessMode::Write, true);
        let note = if actions == [ToastAction::EditConnection] {
            "This connection is set to read-only.".to_string()
        } else {
            format!(
                "Blocked by READ mode, nothing was changed: {}",
                sql_preview(&blocked.display_sql())
            )
        };
        let warn = self.palette.warn;
        let mut bar = h_flex()
            .px_3()
            .py_1p5()
            .gap_1p5()
            .items_center()
            .border_b_1()
            .border_color(self.c(self.palette.border))
            .bg(self.ca(warn, 0.08))
            .child(
                Icon::new(LucideIcon::ShieldAlert)
                    .size(zpx(13.))
                    .text_color(self.c(warn)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(self.muted(note)),
            );
        for (idx, action) in actions.into_iter().enumerate() {
            let kind = if idx == 0 { Btn::Primary } else { Btn::Normal };
            bar = bar.child(
                self.button(("msg-mode-action", idx), action.label(), kind)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run_toast_action(action, window, cx)
                    })),
            );
        }
        Some(bar.into_any_element())
    }

    pub(super) fn render_toasts(&self, cx: &mut Context<Self>) -> Vec<gpui_kit::AnyElement> {
        let newest = self.toasts.len().saturating_sub(1);
        let keys = [
            self.keys_for("toast_primary"),
            self.keys_for("toast_secondary"),
        ];
        let warn = self.palette.warn;
        self.toasts
            .iter()
            .enumerate()
            .map(|(n, toast)| {
                let id = toast.id;
                let mut actions = h_flex().gap_2().flex_wrap().justify_end();
                for (idx, action) in toast.actions.iter().copied().enumerate() {
                    let kind = if idx == 0 { Btn::Primary } else { Btn::Normal };
                    // The keys only reach the newest toast.
                    let hint = keys
                        .get(idx)
                        .cloned()
                        .flatten()
                        .filter(|_| n == newest)
                        .map(|k| {
                            let color = if idx == 0 {
                                self.palette.accent_fg
                            } else {
                                self.palette.fg_muted
                            };
                            div().text_small().text_color(self.ca(color, 0.8)).child(k)
                        });
                    actions = actions.child(
                        self.button(
                            gpui_kit::SharedString::from(format!("toast-{id}-{idx}")),
                            action.label(),
                            kind,
                        )
                        .gap_2()
                        .children(hint)
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.run_toast_action(action, window, cx),
                        )),
                    );
                }
                let card = v_flex()
                    .id(("toast", id as usize))
                    // Clicks must not reach a dialog's backdrop underneath.
                    .occlude()
                    .w_full()
                    .gap_2()
                    .p_3()
                    .rounded(zpx(10.))
                    .shadow_lg()
                    .bg(self.c(self.palette.bg2))
                    .border_1()
                    .border_color(self.ca(warn, 0.6))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Icon::new(LucideIcon::ShieldAlert)
                                    .size(zpx(14.))
                                    .text_color(self.c(warn)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_ui()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(toast.title.clone()),
                            )
                            .child(
                                self.icon_button(
                                    ("toast-close", id as usize),
                                    LucideIcon::X,
                                    "Dismiss (Esc)",
                                    false,
                                )
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.close_toast(id, cx)),
                                ),
                            ),
                    )
                    .children(
                        toast
                            .detail
                            .lines()
                            .map(|line| self.muted(line.to_string())),
                    )
                    .when(!toast.actions.is_empty(), |el| el.child(actions));
                crate::kit::enter(card, ("toast-enter", id as usize), 0).into_any_element()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_are_one_short_line() {
        assert_eq!(sql_preview("  DELETE FROM t "), "DELETE FROM t");
        assert_eq!(
            sql_preview("DELETE FROM t\n  WHERE id = 1"),
            "DELETE FROM t WHERE id = 1"
        );
        let long = "é".repeat(200);
        assert_eq!(sql_preview(&long).chars().count(), SQL_PREVIEW_CHARS + 1);
    }
}
