//! What NexQL Bot opened. Dialogs, pages and tabs the bot puts on screen get
//! a ring and a tag, so a person can tell them from what they opened
//! themselves. A dialog from the bot also leaves the chat uncovered.

use crate::kit::zpx;
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, Context, Div, Focusable as _,
    InteractiveElement as _, IntoElement as _, ParentElement as _, Pixels, Stateful, Styled as _,
    Window, canvas, div,
};
use uuid::Uuid;

use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, ResultTab};

/// How long a ring runs before it rests. It stays visible after that, but the
/// window stops redrawing for it.
const RING_FOR: Duration = Duration::from_secs(12);
const RING_TURNS: f32 = 5.;

/// Something on screen that the bot can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BotSurface {
    ConnectionForm,
    DdlDialog,
    Palette,
    /// A page of the activity rail, or Settings.
    Page(RailSection),
    /// A SQL tab, by id.
    Tab(Uuid),
    ResultTab(ResultTab),
}

impl BotSurface {
    fn is_dialog(self) -> bool {
        matches!(self, Self::ConnectionForm | Self::DdlDialog | Self::Palette)
    }
}

#[derive(Debug, Clone, Copy)]
struct BotMark {
    surface: BotSurface,
    /// Tells one opening from the next, so the ring starts over.
    seq: usize,
    /// The person has clicked or typed in it.
    used: bool,
}

#[derive(Default)]
pub(super) struct BotMarks {
    list: Vec<BotMark>,
    seq: usize,
    /// SQL tabs created by the bot itself (never tabs that existed before).
    created_tabs: Vec<Uuid>,
    /// Scratch tabs created automatically to run/verify SQL (`run_sql`, `run_readonly_sql`).
    scratch_tabs: Vec<Uuid>,
    /// True while the current results panel holds scratch output opened by the bot.
    created_results: bool,
}

impl BotMarks {
    pub fn add(&mut self, surface: BotSurface) {
        self.list.retain(|m| m.surface != surface);
        self.seq += 1;
        self.list.push(BotMark {
            surface,
            seq: self.seq,
            used: false,
        });
    }

    fn get(&self, surface: BotSurface) -> Option<BotMark> {
        self.list.iter().find(|m| m.surface == surface).copied()
    }

    pub fn has(&self, surface: BotSurface) -> bool {
        self.get(surface).is_some()
    }

    /// True when `id` was created by the bot and the user has not edited/claimed it.
    pub fn is_bot_created_tab(&self, id: Uuid) -> bool {
        self.created_tabs.contains(&id) && self.get(BotSurface::Tab(id)).is_some_and(|m| !m.used)
    }

    /// All open tabs created by the bot that the user has not touched.
    pub fn untouched_created_tabs(&self) -> Vec<Uuid> {
        self.created_tabs
            .iter()
            .copied()
            .filter(|id| self.get(BotSurface::Tab(*id)).is_some_and(|m| !m.used))
            .collect()
    }

    /// All open scratch tabs (`run_sql` / `run_readonly_sql`) that the user has not touched.
    pub fn untouched_scratch_tabs(&self) -> Vec<Uuid> {
        self.scratch_tabs
            .iter()
            .copied()
            .filter(|id| self.get(BotSurface::Tab(*id)).is_some_and(|m| !m.used))
            .collect()
    }

    /// Returns whether the bot opened the current results and clears the flag.
    pub fn clear_created_results(&mut self) -> bool {
        std::mem::take(&mut self.created_results)
    }
}

/// What was on screen before a bot command, to see what it opened.
pub(super) struct Before {
    conn_form: bool,
    ddl: bool,
    palette: bool,
    rail: RailSection,
    settings_page: super::settings_view::SettingsPage,
    dba_tab: super::dba_view::DbaTab,
    result_tab: ResultTab,
    panel_open: bool,
    tabs: Vec<Uuid>,
    active_tab: Option<Uuid>,
}

impl NexqlDesktopApp {
    pub(super) fn active_tab_id(&self) -> Option<Uuid> {
        self.tabs.get(self.active_tab).map(|t| t.id)
    }

    pub(super) fn before_bot_command(&self) -> Before {
        Before {
            conn_form: self.conn_form.open,
            ddl: self.ddl_dialog.is_some(),
            palette: self.palette_open,
            rail: self.active_rail,
            settings_page: self.settings_page,
            dba_tab: self.ws.dba.tab,
            result_tab: self.active_result_tab,
            panel_open: self.panel_open,
            tabs: self.tabs.iter().map(|t| t.id).collect(),
            active_tab: self.active_tab_id(),
        }
    }

    /// Marks what the command `name` put on screen.
    pub(super) fn mark_bot_changes(&mut self, name: &str, before: &Before) {
        // These can replace a dialog that was already open.
        let reopened = |wanted: &[&str]| wanted.contains(&name);
        if self.conn_form.open
            && (!before.conn_form || reopened(&["open_connection_form", "edit_connection_form"]))
        {
            self.bot_marks.add(BotSurface::ConnectionForm);
        }
        if self.ddl_dialog.is_some() && (!before.ddl || reopened(&["open_ddl_dialog"])) {
            self.bot_marks.add(BotSurface::DdlDialog);
        }
        if self.palette_open && (!before.palette || reopened(&["open_command_palette"])) {
            self.bot_marks.add(BotSurface::Palette);
        }
        if self.active_rail != RailSection::Sql
            && (self.active_rail != before.rail
                || self.settings_page != before.settings_page
                || self.ws.dba.tab != before.dba_tab)
        {
            self.bot_marks.add(BotSurface::Page(self.active_rail));
        }
        if let Some(tab) = self.active_tab_id()
            && (!before.tabs.contains(&tab)
                || name == "editor_set_sql"
                || (name == "switch_tab" && before.active_tab != Some(tab)))
        {
            self.bot_marks.add(BotSurface::Tab(tab));
            if !before.tabs.contains(&tab) && !self.bot_marks.created_tabs.contains(&tab) {
                self.bot_marks.created_tabs.push(tab);
                if matches!(name, "run_sql" | "run_readonly_sql")
                    && !self.bot_marks.scratch_tabs.contains(&tab)
                {
                    self.bot_marks.scratch_tabs.push(tab);
                }
            }
        }
        // Running a query always shows Results; the new tab says enough.
        let ran = reopened(&["run_sql", "run_readonly_sql", "app_action"]);
        if self.panel_open && ran {
            self.bot_marks.created_results = true;
        }
        if self.panel_open
            && !ran
            && (self.active_result_tab != before.result_tab || !before.panel_open)
        {
            self.bot_marks
                .add(BotSurface::ResultTab(self.active_result_tab));
            self.bot_marks.created_results = true;
        }
    }

    /// Forgets marks of things that are gone. Called before each draw, so a
    /// dialog the person opens next is never taken for the bot's.
    pub(super) fn sync_bot_marks(&mut self) {
        if self.bot_marks.list.is_empty() {
            return;
        }
        let (conn, ddl, palette) = (
            self.conn_form.open,
            self.ddl_dialog.is_some(),
            self.palette_open,
        );
        let (rail, result_tab) = (self.active_rail, self.active_result_tab);
        let panel_open = self.panel_open;
        let tabs: Vec<Uuid> = self.tabs.iter().map(|t| t.id).collect();
        self.bot_marks.created_tabs.retain(|id| tabs.contains(id));
        self.bot_marks.scratch_tabs.retain(|id| tabs.contains(id));
        if !panel_open {
            self.bot_marks.created_results = false;
        }
        self.bot_marks.list.retain(|m| match m.surface {
            BotSurface::ConnectionForm => conn,
            BotSurface::DdlDialog => ddl,
            BotSurface::Palette => palette,
            BotSurface::Page(page) => page == rail,
            BotSurface::Tab(id) => tabs.contains(&id),
            BotSurface::ResultTab(tab) => panel_open && tab == result_tab,
        });
    }

    /// The person clicked or typed in `surface`. A dialog keeps a still ring
    /// and its tag until it closes; a page or tab is theirs from here on.
    pub(super) fn use_bot_surface(&mut self, surface: BotSurface, cx: &mut Context<Self>) {
        let Some(mark) = self
            .bot_marks
            .list
            .iter_mut()
            .find(|m| m.surface == surface && !m.used)
        else {
            return;
        };
        mark.used = true;
        // A page's mark stays, unseen: it keeps the chat beside Settings.
        if !surface.is_dialog() && !matches!(surface, BotSurface::Page(_)) {
            self.bot_marks.list.retain(|m| m.surface != surface);
        }
        if let BotSurface::Tab(id) = surface {
            self.bot_marks.created_tabs.retain(|t| *t != id);
            self.bot_marks.scratch_tabs.retain(|t| *t != id);
        }
        cx.notify();
    }

    /// The person works in the editor: its tab is theirs now.
    pub(super) fn use_active_tab(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.active_tab_id() {
            self.use_bot_surface(BotSurface::Tab(id), cx);
        }
    }

    /// The ring for `surface`, when the bot opened it. Add it as the last
    /// child: it covers its parent and takes no clicks.
    pub(super) fn bot_ring(&self, surface: BotSurface, radius: f32) -> Option<AnyElement> {
        let mark = self.bot_marks.get(surface)?;
        if mark.used && !surface.is_dialog() {
            return None;
        }
        let layer = div().absolute().inset_0();
        let palette = self.palette.clone();
        let ring = move |phase: Option<f32>| {
            let palette = palette.clone();
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    crate::kit::Kit::new(&palette).paint_ring(bounds, radius, phase, window)
                },
            )
            .size_full()
        };
        if mark.used || crate::kit::reduce_motion() || self.palette.kind.is_high_contrast() {
            return Some(layer.child(ring(None)).into_any_element());
        }
        Some(
            layer
                .with_animation(
                    ("bot-ring", mark.seq),
                    Animation::new(RING_FOR).with_max_fps(40.),
                    move |el, t| el.child(ring((t < 1.).then_some(t * RING_TURNS))),
                )
                .into_any_element(),
        )
    }

    /// "Opened by NexQL Bot", for the header of a marked dialog.
    pub(super) fn bot_tag(&self, surface: BotSurface) -> Option<Div> {
        let mark = self.bot_marks.get(surface)?;
        if mark.used && !surface.is_dialog() {
            return None;
        }
        Some(
            h_flex()
                .flex_shrink_0()
                .h(zpx(20.))
                .px_2()
                .gap_1()
                .items_center()
                .rounded(zpx(10.))
                .bg(self.ca(self.palette.accent, 0.14))
                .text_small()
                .text_color(self.c(self.palette.accent))
                .child(Icon::new(LucideIcon::Bot).size(zpx(12.)))
                .child("Opened by NexQL Bot"),
        )
    }

    /// Whether a dialog the bot opened is up.
    pub(super) fn bot_dialog_open(&self) -> bool {
        self.bot_marks.list.iter().any(|m| m.surface.is_dialog())
    }

    /// Settings hides the chat, unless the bot is what brought it up.
    pub(super) fn chat_visible(&self) -> bool {
        self.ai_drawer_open
            && (self.active_rail != RailSection::Settings
                || self.bot_dialog_open()
                || self.bot_marks.has(BotSurface::Page(RailSection::Settings)))
    }

    /// The layer behind a dialog. One the bot opened stops at the chat, so
    /// the conversation can go on beside it.
    pub(super) fn dialog_backdrop(
        &self,
        id: &'static str,
        surface: BotSurface,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let backdrop = self.kit().modal_backdrop(id);
        if !(self.bot_marks.has(surface) && self.chat_visible()) {
            return backdrop;
        }
        backdrop
            .right(self.chat_inset.get())
            .capture_key_down(cx.listener(move |this, _, _, cx| {
                this.use_bot_surface(surface, cx);
            }))
            .capture_any_mouse_down(cx.listener(move |this, _, _, cx| {
                this.use_bot_surface(surface, cx);
            }))
    }

    /// Measures how much of the window's right side the chat takes. Goes
    /// inside the drawer.
    pub(super) fn measure_chat(
        &self,
        cx: &mut Context<Self>,
    ) -> impl gpui_kit::IntoElement + use<> {
        let inset = self.chat_inset.clone();
        let weak = cx.weak_entity();
        canvas(
            move |bounds, window, cx| {
                let now: Pixels = window.viewport_size().width - bounds.left();
                if (inset.get() - now).abs() > zpx(0.5) {
                    inset.set(now);
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| (),
        )
        .absolute()
        .inset_0()
    }

    /// Escape in the chat must not throw away the dialog beside it.
    pub(super) fn escape_belongs_to_chat(&self, window: &Window, cx: &gpui_kit::App) -> bool {
        self.bot_dialog_open()
            && self.chat_visible()
            && self
                .ai
                .prompt_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
    }
}

impl NexqlDesktopApp {
    /// Marks an explorer row the bot's chat picked, so it does not read as
    /// the person's own selection.
    pub(super) fn bot_highlight<E>(&self, row: E) -> E
    where
        E: gpui_kit::Styled + gpui_kit::ParentElement,
    {
        row.rounded(crate::kit::zpx(5.))
            .border_1()
            .border_color(self.c(self.palette.accent))
            .bg(self.ca(self.palette.accent, 0.18))
            .child(self.bot_icon())
    }

    /// The mark of a tree row: the icon alone, so the row's name keeps its
    /// room.
    fn bot_icon(&self) -> gpui_kit::component::Icon {
        gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Bot)
            .size(crate::kit::zpx(11.))
            .text_color(self.c(self.palette.accent))
    }

    /// The small "NexQL Bot" label.
    pub(super) fn bot_chip(&self) -> gpui_kit::Div {
        use gpui_kit::{ParentElement as _, Styled as _};
        let accent = self.c(self.palette.accent);
        gpui_kit::div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_1()
            .rounded(crate::kit::zpx(4.))
            .text_size(crate::kit::tpx(10.))
            .text_color(accent)
            .child(self.bot_icon())
            .child("Bot")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_opening_starts_the_ring_over() {
        let mut marks = BotMarks::default();
        marks.add(BotSurface::ConnectionForm);
        let first = marks.get(BotSurface::ConnectionForm).unwrap();
        marks.add(BotSurface::ConnectionForm);
        let second = marks.get(BotSurface::ConnectionForm).unwrap();
        assert_eq!(marks.list.len(), 1);
        assert_ne!(first.seq, second.seq);
        assert!(!marks.has(BotSurface::DdlDialog));
    }
}
