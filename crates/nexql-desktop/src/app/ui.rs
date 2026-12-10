//! Small shared building blocks.

use gpui_kit::{
    Div, ElementId, Hsla, InteractiveElement as _, ParentElement as _, SharedString, Stateful,
    Styled as _, div,
};
use nexql_theme::rgba_to_hsla;

use super::NexqlDesktopApp;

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

    /// A compact text button. The caller adds `on_click`.
    pub(super) fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        kind: Btn,
    ) -> Stateful<Div> {
        let base = div()
            .id(id)
            .px_2()
            .py_0p5()
            .cursor_pointer()
            .border_1()
            .text_xs()
            .flex_shrink_0()
            .child(label.into());
        match kind {
            Btn::Primary => base
                .bg(self.c(self.palette.accent))
                .border_color(self.c(self.palette.accent))
                .text_color(self.c(self.palette.accent_fg)),
            Btn::Normal => base
                .bg(self.c(self.palette.bg0))
                .border_color(self.c(self.palette.border_strong)),
            Btn::Active => base
                .bg(self.c(self.palette.bg2))
                .border_color(self.c(self.palette.accent))
                .text_color(self.c(self.palette.accent)),
            Btn::Danger => base
                .bg(self.c(self.palette.bg0))
                .border_color(self.c(self.palette.err))
                .text_color(self.c(self.palette.err)),
        }
    }

    pub(super) fn muted(&self, text: impl Into<SharedString>) -> Div {
        div()
            .text_xs()
            .text_color(self.c(self.palette.fg_muted))
            .child(text.into())
    }
}
