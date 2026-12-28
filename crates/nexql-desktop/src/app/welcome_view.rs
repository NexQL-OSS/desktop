//! The welcome page: what the centre shows when no query tab is open, so
//! closing the last tab leaves a calm start screen instead of an empty editor.

use crate::access::{Control as _, FollowsFocus as _, Role};
use crate::kit::{tpx, zpx};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div,
};

use super::NexqlDesktopApp;
use super::ui::{Btn, TextScale as _};

/// Rows shown under each list on the welcome page.
const LIST_ROWS: usize = 5;

impl NexqlDesktopApp {
    pub(super) fn render_welcome(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let fg0 = self.c(self.palette.fg0);
        let fg_muted = self.c(self.palette.fg_muted);
        let accent = self.c(self.palette.accent);
        let hover = self.hover_bg();

        let hero = v_flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .size(zpx(56.))
                    .rounded(zpx(18.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(self.ca(self.palette.accent, 0.14))
                    .child(
                        Icon::new(LucideIcon::Database)
                            .size(zpx(28.))
                            .text_color(accent),
                    ),
            )
            .child(
                div()
                    .text_size(tpx(26.))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(fg0)
                    .child("Welcome to NexQL"),
            )
            .child(self.muted("Open a query, a notebook or a connection to get started."));

        let actions = h_flex()
            .gap_2()
            .flex_wrap()
            .justify_center()
            .child(
                self.icon_label_button(
                    "welcome-new-query",
                    LucideIcon::Plus,
                    "New query",
                    Btn::Primary,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_tab(None, String::new(), window, cx);
                })),
            )
            .child(
                self.icon_label_button(
                    "welcome-open-notebook",
                    LucideIcon::BookOpen,
                    "Open notebook",
                    Btn::Normal,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.active_rail = super::RailSection::Notebooks;
                    this.pick_notebook(window, cx);
                })),
            )
            .child(
                self.icon_label_button(
                    "welcome-add-connection",
                    LucideIcon::Plug,
                    "Add connection",
                    Btn::Normal,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_new_connection_form(window, cx);
                })),
            )
            .child(
                self.icon_label_button(
                    "welcome-assistant",
                    LucideIcon::Sparkles,
                    "Ask NexQL Bot",
                    Btn::Normal,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ai_drawer_open = true;
                    cx.notify();
                })),
            );

        let row = |id: (&'static str, usize), icon: LucideIcon, title: String, detail: String| {
            h_flex()
                .id(id)
                .control(Role::Button, title.clone())
                .h(zpx(34.))
                .px_3()
                .gap_2p5()
                .items_center()
                .rounded(zpx(10.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(Icon::new(icon).size(zpx(14.)).text_color(fg_muted))
                .child(div().text_ui().text_color(fg0).child(title))
                .child(div().flex_1())
                .child(self.muted(detail))
        };

        let mut connections = v_flex().gap_0p5();
        if self.profile_names.is_empty() {
            connections = connections.child(self.muted("No connections yet."));
        }
        for (idx, name) in self.profile_names.iter().take(LIST_ROWS).enumerate() {
            let target = name.clone();
            let detail = if self.ws.profile.as_deref() == Some(name.as_str()) {
                match &self.ws.conn {
                    super::connect::ConnState::Live(_) => "connected".to_string(),
                    super::connect::ConnState::Connecting => "connecting".to_string(),
                    super::connect::ConnState::Disconnected(_) => "disconnected".to_string(),
                    _ => String::new(),
                }
            } else {
                self.profile_groups.get(name).cloned().unwrap_or_default()
            };
            connections = connections.child(
                row(
                    ("welcome-conn", idx),
                    LucideIcon::Database,
                    name.clone(),
                    detail,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.sidebar_open = true;
                    this.connect_profile(&target, window, cx);
                })),
            );
        }

        let mut saved = v_flex().gap_0p5();
        if self.saved_queries.is_empty() {
            saved = saved.child(self.muted("Queries you save show up here."));
        }
        for (idx, query) in self.saved_queries.iter().take(LIST_ROWS).enumerate() {
            let id = query.id.clone();
            saved = saved.child(
                row(
                    ("welcome-saved", idx),
                    LucideIcon::FileCode,
                    query.title.clone(),
                    String::new(),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_saved_query(&id, window, cx);
                })),
            );
        }

        let lists = h_flex()
            .w_full()
            .gap_6()
            .items_start()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .child(self.label("Connections"))
                    .child(connections),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .child(self.label("Saved queries"))
                    .child(saved),
            );

        let hints = h_flex()
            .gap_4()
            .justify_center()
            .flex_wrap()
            .child(self.hint("Command palette", "palette"))
            .child(self.hint("New query", "new_tab"))
            .child(self.hint("Keyboard shortcuts", "shortcuts"));

        div()
            .id("welcome-page")
            .size_full()
            .scrolls("welcome-page")
            .bg(self.c(self.palette.bg0))
            .child(
                v_flex()
                    .w_full()
                    .max_w(zpx(640.))
                    .mx_auto()
                    .px_6()
                    .py_10()
                    .gap_8()
                    .child(hero)
                    .child(actions)
                    .child(lists)
                    .child(self.render_onboarding(cx))
                    .child(hints),
            )
    }

    fn hint(&self, label: &'static str, command: &'static str) -> gpui_kit::Div {
        h_flex()
            .gap_1p5()
            .items_center()
            .child(self.muted(label))
            .children(self.keys_for(command).map(|keys| self.kbd(keys)))
    }

    /// Ctrl+W: closes the page that is open (back to the editor area), or the
    /// active tab. Closing the last tab leaves the welcome page.
    pub(super) fn close_current(&mut self, window: &mut gpui_kit::Window, cx: &mut Context<Self>) {
        if self.changelog_open {
            self.close_changelog(cx);
            return;
        }
        if self.active_rail != super::RailSection::Sql {
            self.active_rail = super::RailSection::Sql;
            cx.notify();
            return;
        }
        self.close_tab(self.active_tab, window, cx);
    }
}
