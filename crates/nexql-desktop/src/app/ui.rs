//! Shared building blocks and the sizing scale for the whole window.
//!
//! The scale follows desktop editors (VS Code, Zed): 13px body text, 12px
//! secondary text, 11px uppercase section labels, 26px controls, 6px radius.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::Icon;
use gpui_kit::{
    Div, ElementId, Hsla, InteractiveElement as _, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled, div, px,
};
use nexql_theme::{rgba_to_hsla, with_alpha};

use super::NexqlDesktopApp;

/// Heights of the fixed chrome rows.
pub(super) const TITLE_BAR_H: f32 = 40.;
pub(super) const ACTIVITY_BAR_W: f32 = 48.;
pub(super) const TAB_BAR_H: f32 = 36.;
pub(super) const TOOLBAR_H: f32 = 34.;
pub(super) const PANEL_HEADER_H: f32 = 34.;
pub(super) const STATUS_BAR_H: f32 = 24.;
pub(super) const CONTROL_H: f32 = 26.;
pub(super) const RADIUS: f32 = 5.;

/// Text sizes on the window's scale.
pub(super) trait TextScale: Styled + Sized {
    /// Body text: labels, tree rows, tabs.
    fn text_ui(self) -> Self {
        self.text_size(px(13.))
    }
    /// Secondary text: details, counts, hints.
    fn text_small(self) -> Self {
        self.text_size(px(12.))
    }
    /// Uppercase section labels.
    fn text_label(self) -> Self {
        self.text_size(px(11.))
    }
}

impl<T: Styled> TextScale for T {}

#[derive(Clone, Copy)]
pub(super) enum Btn {
    Primary,
    Normal,
    /// A toggle that is currently on.
    Active,
    Danger,
}

impl NexqlDesktopApp {
    pub(super) fn c(&self, rgba: u32) -> Hsla {
        rgba_to_hsla(rgba)
    }

    /// A palette colour at reduced opacity, for hover and selection fills.
    pub(super) fn ca(&self, rgba: u32, alpha: f32) -> Hsla {
        with_alpha(rgba_to_hsla(rgba), alpha)
    }

    /// Fill for a hovered row or ghost control.
    pub(super) fn hover_bg(&self) -> Hsla {
        self.ca(self.palette.fg0, 0.07)
    }

    /// Fill for the selected row in a list or tree.
    pub(super) fn selected_bg(&self) -> Hsla {
        self.ca(self.palette.accent, 0.16)
    }

    /// A text button. The caller adds `on_click`.
    pub(super) fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        kind: Btn,
    ) -> Stateful<Div> {
        self.button_base(id, kind).child(label.into())
    }

    /// A text button with a leading icon.
    pub(super) fn icon_label_button(
        &self,
        id: impl Into<ElementId>,
        icon: LucideIcon,
        label: impl Into<SharedString>,
        kind: Btn,
    ) -> Stateful<Div> {
        self.button_base(id, kind)
            .gap_1p5()
            .child(Icon::new(icon).size(px(14.)))
            .child(label.into())
    }

    fn button_base(&self, id: impl Into<ElementId>, kind: Btn) -> Stateful<Div> {
        let base = div()
            .id(id)
            .h(px(CONTROL_H))
            .px_2p5()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(RADIUS))
            .cursor_pointer()
            .border_1()
            .text_ui()
            .flex_shrink_0()
            .whitespace_nowrap();
        let accent = self.palette.accent;
        match kind {
            Btn::Primary => {
                let hover = self.ca(accent, 0.85);
                base.bg(self.c(accent))
                    .border_color(self.c(accent))
                    .text_color(self.c(self.palette.accent_fg))
                    .hover(move |s| s.bg(hover))
            }
            Btn::Normal => {
                let hover = self.hover_bg();
                base.bg(self.ca(self.palette.fg0, 0.03))
                    .border_color(self.c(self.palette.border_strong))
                    .text_color(self.c(self.palette.fg0))
                    .hover(move |s| s.bg(hover))
            }
            Btn::Active => base
                .bg(self.ca(accent, 0.16))
                .border_color(self.ca(accent, 0.6))
                .text_color(self.c(accent)),
            Btn::Danger => {
                let hover = self.ca(self.palette.err, 0.14);
                base.bg(self.ca(self.palette.err, 0.06))
                    .border_color(self.ca(self.palette.err, 0.7))
                    .text_color(self.c(self.palette.err))
                    .hover(move |s| s.bg(hover))
            }
        }
    }

    /// A square, borderless icon button with a tooltip, as in editor title
    /// bars and panel headers.
    pub(super) fn icon_button(
        &self,
        id: impl Into<ElementId>,
        icon: LucideIcon,
        tooltip: &'static str,
        active: bool,
    ) -> Stateful<Div> {
        self.icon_button_sized(id, icon, tooltip, active, CONTROL_H, 15.)
    }

    pub(super) fn icon_button_sized(
        &self,
        id: impl Into<ElementId>,
        icon: LucideIcon,
        tooltip: &'static str,
        active: bool,
        box_size: f32,
        icon_size: f32,
    ) -> Stateful<Div> {
        let hover = self.hover_bg();
        let fg = self.c(self.palette.fg0);
        div()
            .id(id)
            .size(px(box_size))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(px(RADIUS))
            .cursor_pointer()
            .text_color(if active {
                self.c(self.palette.accent)
            } else {
                self.c(self.palette.fg_muted)
            })
            .when_active_bg(active, self.selected_bg())
            .hover(move |s| s.bg(hover).text_color(fg))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tooltip).build(window, cx)
            })
            .child(Icon::new(icon).size(px(icon_size)))
    }

    pub(super) fn muted(&self, text: impl Into<SharedString>) -> Div {
        div()
            .text_small()
            .text_color(self.c(self.palette.fg_muted))
            .child(text.into())
    }

    /// An uppercase label for a group of controls.
    pub(super) fn label(&self, text: impl Into<SharedString>) -> Div {
        div()
            .text_label()
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .text_color(self.c(self.palette.fg_muted))
            .child(text.into())
    }

    /// A keyboard shortcut hint, e.g. `Ctrl K`.
    pub(super) fn kbd(&self, keys: impl Into<SharedString>) -> Div {
        div()
            .px_1p5()
            .h(px(18.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .border_1()
            .border_color(self.c(self.palette.border_strong))
            .bg(self.ca(self.palette.fg0, 0.04))
            .text_label()
            .text_color(self.c(self.palette.fg_muted))
            .whitespace_nowrap()
            .child(keys.into())
    }

    /// A small count pill, e.g. the number of messages on a panel tab.
    pub(super) fn count_badge(&self, count: usize, color: u32) -> Div {
        div()
            .min_w(px(18.))
            .h(px(16.))
            .px_1()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .bg(self.ca(color, 0.18))
            .text_color(self.c(color))
            .text_label()
            .child(count.to_string())
    }

    /// A coloured status dot.
    pub(super) fn dot(&self, color: Hsla, size: f32) -> Div {
        div()
            .size(px(size))
            .rounded(px(size))
            .bg(color)
            .flex_shrink_0()
    }

    /// Centred placeholder for an empty area.
    pub(super) fn empty_state(
        &self,
        icon: LucideIcon,
        title: impl Into<SharedString>,
        hint: impl Into<SharedString>,
    ) -> Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .p_6()
            .child(
                Icon::new(icon)
                    .size(px(28.))
                    .text_color(self.ca(self.palette.fg_muted, 0.6)),
            )
            .child(
                div()
                    .text_ui()
                    .text_color(self.c(self.palette.fg1))
                    .child(title.into()),
            )
            .child(self.muted(hint))
    }
}

/// Applies a background only when `on` is set.
trait WhenActiveBg: Styled + Sized {
    fn when_active_bg(self, on: bool, bg: Hsla) -> Self {
        if on { self.bg(bg) } else { self }
    }
}

impl<T: Styled> WhenActiveBg for T {}
