//! The window's building blocks, drawn by [`crate::kit::Kit`] in the active
//! palette. These wrappers keep the call sites short (`self.button(..)`).

use crate::kit::zpx;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::{Div, ElementId, Hsla, SharedString, Stateful};

use crate::kit::Kit;
pub(super) use crate::kit::{
    ACTIVITY_BAR_W, Btn, CARD_RADIUS, PANEL_HEADER_H, RADIUS, STATUS_BAR_H, TAB_BAR_H, TITLE_BAR_H,
    TOOLBAR_H, TextScale,
};

use super::NexqlDesktopApp;

impl NexqlDesktopApp {
    /// A rounded panel floating on the window background, with a gap around
    /// it. The sidebar, editor and assistant each sit in one.
    pub(super) fn floating(&self, content: impl gpui_kit::IntoElement) -> Div {
        use gpui_kit::{ParentElement as _, Styled as _, div};
        div().size_full().p(zpx(4.)).child(
            div()
                .size_full()
                .rounded(zpx(crate::kit::CARD_RADIUS))
                .overflow_hidden()
                .bg(self.c(self.palette.bg0))
                .border_1()
                .border_color(self.ca(self.palette.fg0, 0.07))
                .child(content),
        )
    }

    pub(super) fn kit(&self) -> Kit<'_> {
        Kit::new(&self.palette)
    }

    pub(super) fn c(&self, rgba: u32) -> Hsla {
        self.kit().c(rgba)
    }

    /// A palette colour at reduced opacity, for hover and selection fills.
    pub(super) fn ca(&self, rgba: u32, alpha: f32) -> Hsla {
        self.kit().ca(rgba, alpha)
    }

    /// Fill for a hovered row or ghost control.
    pub(super) fn hover_bg(&self) -> Hsla {
        self.kit().hover_bg()
    }

    /// Fill for the selected row in a list or tree.
    pub(super) fn selected_bg(&self) -> Hsla {
        self.kit().selected_bg()
    }

    /// A text button. The caller adds `on_click`.
    pub(super) fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        kind: Btn,
    ) -> Stateful<Div> {
        self.kit().button(id, label, kind)
    }

    /// A text button with a leading icon.
    pub(super) fn icon_label_button(
        &self,
        id: impl Into<ElementId>,
        icon: LucideIcon,
        label: impl Into<SharedString>,
        kind: Btn,
    ) -> Stateful<Div> {
        self.kit().icon_label_button(id, icon, label, kind)
    }

    /// A square, borderless icon button with a tooltip.
    pub(super) fn icon_button(
        &self,
        id: impl Into<ElementId>,
        icon: LucideIcon,
        tooltip: impl Into<SharedString>,
        active: bool,
    ) -> Stateful<Div> {
        self.kit().icon_button(id, icon, tooltip, active)
    }

    pub(super) fn icon_button_sized(
        &self,
        id: impl Into<ElementId>,
        icon: LucideIcon,
        tooltip: impl Into<SharedString>,
        active: bool,
        box_size: f32,
        icon_size: f32,
    ) -> Stateful<Div> {
        self.kit()
            .icon_button_sized(id, icon, tooltip, active, box_size, icon_size)
    }

    pub(super) fn muted(&self, text: impl Into<SharedString>) -> Div {
        self.kit().muted(text)
    }

    /// An uppercase label for a group of controls.
    pub(super) fn label(&self, text: impl Into<SharedString>) -> Div {
        self.kit().label(text)
    }

    /// A keyboard shortcut hint, e.g. `Ctrl K`.
    pub(super) fn kbd(&self, keys: impl Into<SharedString>) -> Div {
        self.kit().kbd(keys)
    }

    /// A small count pill, e.g. the number of messages on a panel tab.
    pub(super) fn count_badge(&self, count: usize, color: u32) -> Div {
        self.kit().count_badge(count, color)
    }

    /// A coloured status dot.
    pub(super) fn dot(&self, color: Hsla, size: f32) -> Div {
        self.kit().dot(color, size)
    }

    /// Centred placeholder for an empty area.
    pub(super) fn empty_state(
        &self,
        icon: LucideIcon,
        title: impl Into<SharedString>,
        hint: impl Into<SharedString>,
    ) -> Div {
        self.kit().empty_state(icon, title, hint)
    }
}
