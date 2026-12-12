//! Shared building blocks and the sizing scale for the whole window.
//!
//! The scale follows desktop editors (VS Code, Zed): 13px body text, 12px
//! secondary text, 11px uppercase section labels, 26px controls, 5px radius.
//!
//! This module is public so extension panels (see [`crate::ext`]) draw with
//! the same controls, colours and spacing as the built-in views.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::Icon;
use gpui_kit::{
    Div, ElementId, Hsla, InteractiveElement as _, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled, div, px,
};
use nexql_theme::{ThemePalette, rgba_to_hsla, with_alpha};

/// Heights of the fixed chrome rows.
pub const TITLE_BAR_H: f32 = 40.;
pub const ACTIVITY_BAR_W: f32 = 48.;
pub const TAB_BAR_H: f32 = 36.;
pub const TOOLBAR_H: f32 = 34.;
pub const PANEL_HEADER_H: f32 = 34.;
pub const STATUS_BAR_H: f32 = 24.;
pub const CONTROL_H: f32 = 26.;
pub const RADIUS: f32 = 5.;

/// Text sizes on the window's scale.
pub trait TextScale: Styled + Sized {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Btn {
    Primary,
    Normal,
    /// A toggle that is currently on.
    Active,
    Danger,
    /// No border or fill until hovered, for low-emphasis actions.
    Ghost,
}

/// Draws controls in the active theme's colours.
#[derive(Clone, Copy)]
pub struct Kit<'a> {
    pub palette: &'a ThemePalette,
}

impl<'a> Kit<'a> {
    pub fn new(palette: &'a ThemePalette) -> Self {
        Self { palette }
    }

    pub fn c(&self, rgba: u32) -> Hsla {
        rgba_to_hsla(rgba)
    }

    /// A palette colour at reduced opacity, for hover and selection fills.
    pub fn ca(&self, rgba: u32, alpha: f32) -> Hsla {
        with_alpha(rgba_to_hsla(rgba), alpha)
    }

    /// Fill for a hovered row or ghost control.
    pub fn hover_bg(&self) -> Hsla {
        self.ca(self.palette.fg0, 0.07)
    }

    /// Fill for the selected row in a list or tree.
    pub fn selected_bg(&self) -> Hsla {
        self.ca(self.palette.accent, 0.16)
    }

    /// A text button. The caller adds `on_click`.
    pub fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        kind: Btn,
    ) -> Stateful<Div> {
        self.button_base(id, kind).child(label.into())
    }

    /// A text button with a leading icon.
    pub fn icon_label_button(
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
            Btn::Ghost => {
                let hover = self.hover_bg();
                let fg = self.c(self.palette.fg0);
                base.border_color(gpui_kit::transparent_black())
                    .text_color(self.c(self.palette.fg1))
                    .hover(move |s| s.bg(hover).text_color(fg))
            }
        }
    }

    /// A square, borderless icon button with a tooltip, as in editor title
    /// bars and panel headers.
    pub fn icon_button(
        &self,
        id: impl Into<ElementId>,
        icon: LucideIcon,
        tooltip: &'static str,
        active: bool,
    ) -> Stateful<Div> {
        self.icon_button_sized(id, icon, tooltip, active, CONTROL_H, 15.)
    }

    pub fn icon_button_sized(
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
        let base = div()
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
            });
        let base = if active {
            base.bg(self.selected_bg())
        } else {
            base
        };
        base.hover(move |s| s.bg(hover).text_color(fg))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tooltip).build(window, cx)
            })
            .child(Icon::new(icon).size(px(icon_size)))
    }

    pub fn muted(&self, text: impl Into<SharedString>) -> Div {
        div()
            .text_small()
            .text_color(self.c(self.palette.fg_muted))
            .child(text.into())
    }

    /// An uppercase label for a group of controls.
    pub fn label(&self, text: impl Into<SharedString>) -> Div {
        div()
            .text_label()
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .text_color(self.c(self.palette.fg_muted))
            .child(text.into())
    }

    /// A keyboard shortcut hint, e.g. `Ctrl K`.
    pub fn kbd(&self, keys: impl Into<SharedString>) -> Div {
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
    pub fn count_badge(&self, count: usize, color: u32) -> Div {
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

    /// A rounded tag such as `READ` or a provider name, tinted with `color`.
    pub fn chip(&self, text: impl Into<SharedString>, color: u32) -> Div {
        div()
            .h(px(18.))
            .px_1p5()
            .flex()
            .flex_shrink_0()
            .items_center()
            .rounded(px(4.))
            .border_1()
            .border_color(self.ca(color, 0.45))
            .bg(self.ca(color, 0.10))
            .text_color(self.c(color))
            .text_label()
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .whitespace_nowrap()
            .child(text.into())
    }

    /// A coloured status dot.
    pub fn dot(&self, color: Hsla, size: f32) -> Div {
        div()
            .size(px(size))
            .rounded(px(size))
            .bg(color)
            .flex_shrink_0()
    }

    /// The header row every side panel starts with: an icon, an uppercase
    /// title, and the caller's controls on the right.
    pub fn panel_header(&self, icon: LucideIcon, title: impl Into<SharedString>) -> Div {
        div()
            .h(px(PANEL_HEADER_H))
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .pl_3()
            .pr_1()
            .border_b_1()
            .border_color(self.c(self.palette.border))
            .child(
                Icon::new(icon)
                    .size(px(14.))
                    .text_color(self.c(self.palette.accent)),
            )
            .child(self.label(title))
    }

    /// Centred placeholder for an empty area.
    pub fn empty_state(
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

/// Splits assistant text into prose and fenced code blocks, so panels can
/// draw SQL in a monospace block with its own actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextBlock {
    Prose(String),
    Code { lang: String, body: String },
}

pub fn split_fenced_blocks(text: &str) -> Vec<TextBlock> {
    let mut blocks = Vec::new();
    let mut prose = String::new();
    let mut code: Option<(String, String)> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        match &mut code {
            Some((lang, body)) => {
                if trimmed.starts_with("```") {
                    blocks.push(TextBlock::Code {
                        lang: std::mem::take(lang),
                        body: body.trim_end_matches('\n').to_string(),
                    });
                    code = None;
                } else {
                    body.push_str(line);
                    body.push('\n');
                }
            }
            None => {
                if let Some(rest) = trimmed.strip_prefix("```") {
                    let text = prose.trim().to_string();
                    if !text.is_empty() {
                        blocks.push(TextBlock::Prose(text));
                    }
                    prose.clear();
                    code = Some((rest.trim().to_ascii_lowercase(), String::new()));
                } else {
                    prose.push_str(line);
                    prose.push('\n');
                }
            }
        }
    }
    // An unterminated fence still shows as code.
    if let Some((lang, body)) = code {
        blocks.push(TextBlock::Code {
            lang,
            body: body.trim_end_matches('\n').to_string(),
        });
    }
    let text = prose.trim().to_string();
    if !text.is_empty() {
        blocks.push(TextBlock::Prose(text));
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_prose_and_fenced_sql() {
        let blocks = split_fenced_blocks(
            "Try an index:\n\n```sql\nCREATE INDEX ON t (a);\n```\nThen re-run EXPLAIN.",
        );
        assert_eq!(
            blocks,
            vec![
                TextBlock::Prose("Try an index:".into()),
                TextBlock::Code {
                    lang: "sql".into(),
                    body: "CREATE INDEX ON t (a);".into()
                },
                TextBlock::Prose("Then re-run EXPLAIN.".into()),
            ]
        );
    }

    #[test]
    fn unterminated_fence_is_still_code() {
        let blocks = split_fenced_blocks("```\nSELECT 1");
        assert_eq!(
            blocks,
            vec![TextBlock::Code {
                lang: String::new(),
                body: "SELECT 1".into()
            }]
        );
    }

    #[test]
    fn plain_text_is_one_block() {
        assert_eq!(
            split_fenced_blocks("just words\nmore"),
            vec![TextBlock::Prose("just words\nmore".into())]
        );
    }
}
