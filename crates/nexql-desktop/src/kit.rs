//! Shared building blocks and the sizing scale for the whole window.
//!
//! A soft, rounded scale: 13px body text, 12px secondary text, 11px small
//! labels, 28px controls, 8px corners (pills for chips and badges).
//!
//! This module is public so extension panels (see [`crate::ext`]) draw with
//! the same controls, colours and spacing as the built-in views.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::Icon;
use gpui_kit::{
    Animation, AnimationExt as _, Bounds, Div, ElementId, Hsla, InteractiveElement as _,
    IntoElement as _, ParentElement as _, Pixels, Rgba, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled, Toggled, Window, div, ease_out_quint, fill,
    linear_color_stop, linear_gradient, point, prelude::FluentBuilder as _, px, size,
};
use std::time::Duration;

use crate::access::{Control as _, spoken};
use nexql_theme::{ThemePalette, rgba_to_hsla, with_alpha};

/// Heights of the fixed chrome rows.
pub const TITLE_BAR_H: f32 = 40.;
pub const ACTIVITY_BAR_W: f32 = 48.;
pub const TAB_BAR_H: f32 = 36.;
pub const TOOLBAR_H: f32 = 34.;
pub const PANEL_HEADER_H: f32 = 34.;
pub const STATUS_BAR_H: f32 = 24.;
pub const CONTROL_H: f32 = 28.;
pub const RADIUS: f32 = 8.;
/// Corner radius of cards and floating panels.
pub const CARD_RADIUS: f32 = 14.;

/// The NexQL brand ribbon (`nexql.ribbon.*` in the VS Code extension): blue,
/// indigo, purple, magenta, orange, amber. The same in every theme kind.
pub const RIBBON: [u32; 6] = [
    0x3D6FE0FF, 0x6C4CD6FF, 0xA23BC9FF, 0xE0388FFF, 0xF26B3AFF, 0xF5B23AFF,
];

thread_local! {
    /// The window's zoom and interface text factors. Per thread, which is the
    /// UI thread in the app and keeps tests apart.
    static SCALE: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((1., 1.)) };
}

/// Sets the zoom (`1.0` is 100%) and the interface text factor on top of it.
pub fn set_scale(zoom: f32, text: f32) {
    SCALE.set((zoom, text));
}

/// The app zoom factor.
pub fn zoom() -> f32 {
    SCALE.get().0
}

/// A design length in pixels, scaled by the app zoom. Use `gpui`'s `px` only
/// for lengths that were measured on screen.
pub fn zpx(value: f32) -> Pixels {
    px(value * zoom())
}

/// A design text size in pixels, scaled by the zoom and the interface font size.
pub fn tpx(value: f32) -> Pixels {
    let (zoom, text) = SCALE.get();
    px(value * zoom * text)
}

/// Text sizes on the window's scale.
pub trait TextScale: Styled + Sized {
    /// Body text: labels, tree rows, tabs.
    fn text_ui(self) -> Self {
        self.text_size(tpx(13.))
    }
    /// Secondary text: details, counts, hints.
    fn text_small(self) -> Self {
        self.text_size(tpx(12.))
    }
    /// Uppercase section labels.
    fn text_label(self) -> Self {
        self.text_size(tpx(11.))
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
    /// Shown but not usable yet, e.g. Save before anything changed.
    Disabled,
}

/// How long view and page transitions take.
pub const TRANSITION_MS: u64 = 220;

thread_local! {
    /// Of the thread that draws, like the scale above. Tests draw on many
    /// threads, and one must not turn the transitions of another back on.
    static REDUCE_MOTION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Turns transitions off (or back on) for the whole window.
pub fn set_reduce_motion(reduce: bool) {
    REDUCE_MOTION.set(reduce);
}

/// Whether transitions are off.
pub fn reduce_motion() -> bool {
    REDUCE_MOTION.get()
}

/// Fades an element in and lifts it a few pixels into place. `index`
/// staggers siblings so a page's cards arrive one after another. The
/// animation runs when `id` first appears, so key it by what changed (the
/// page, the tab) to replay it on navigation.
pub fn enter<E: Styled + gpui_kit::IntoElement + 'static>(
    element: E,
    id: impl Into<ElementId>,
    index: usize,
) -> gpui_kit::AnimationElement<E> {
    let delay = (index as f32 * 0.07).min(0.42);
    let reduce = reduce_motion();
    element.relative().with_animation(
        id,
        Animation::new(Duration::from_millis(
            TRANSITION_MS + index.min(6) as u64 * 30,
        ))
        .with_easing(ease_out_quint()),
        move |el, t| {
            if reduce {
                return el;
            }
            let t = ((t - delay) / (1. - delay)).clamp(0., 1.);
            el.opacity(t).top(zpx(10. * (1. - t)))
        },
    )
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

    /// The full-window layer behind a dialog or modal. It swallows clicks
    /// and mouse events so nothing underneath reacts, and washes the window
    /// in a frosted, theme-tinted veil. GPUI cannot blur what is already
    /// drawn (it has no backdrop filter), so the veil is the closest
    /// effect: it mutes the page and pulls the eye to the dialog. The
    /// caller adds `on_click`, layout and the dialog child.
    pub fn modal_backdrop(&self, id: impl Into<ElementId>) -> Stateful<Div> {
        div()
            .id(id)
            .absolute()
            .inset_0()
            .occlude()
            .bg(linear_gradient(
                180.,
                linear_color_stop(self.ca(self.palette.bg0, 0.52), 0.),
                linear_color_stop(self.ca(self.palette.bg0, 0.74), 1.),
            ))
    }

    /// Paints a ring just inside `bounds`. With a `phase` (in turns), two
    /// bright heads chase each other around it; without one it is still.
    pub fn paint_ring(
        &self,
        bounds: Bounds<Pixels>,
        radius: f32,
        phase: Option<f32>,
        window: &mut Window,
    ) {
        const THICK: f32 = 2.;
        let (x, y) = (f32::from(bounds.left()), f32::from(bounds.top()));
        let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let r = radius.min(w / 2.).min(h / 2.).max(THICK);
        let (across, down) = (w - 2. * r, h - 2. * r);
        let arc = std::f32::consts::FRAC_PI_2 * r;
        let around = 2. * (across + down) + 4. * arc;
        if around <= 0. {
            return;
        }
        // Opaque steps: pieces of the corners overlap, which would show if
        // they let the background through.
        let mix = |a: Rgba, b: Rgba, t: f32| Rgba {
            r: a.r + (b.r - a.r) * t,
            g: a.g + (b.g - a.g) * t,
            b: a.b + (b.b - a.b) * t,
            a: 1.,
        };
        let accent = Rgba::from(self.c(self.palette.accent));
        let rest = mix(Rgba::from(self.c(self.palette.bg1)), accent, 0.5);
        let head = mix(accent, Rgba::from(rgba_to_hsla(RIBBON[2])), 0.35);
        let color = |at: f32| -> Hsla {
            let Some(phase) = phase else {
                return rest.into();
            };
            let behind = ((phase - at / around) * 2.).rem_euclid(1.);
            mix(rest, head, (1. - behind / 0.6).max(0.).powf(1.5)).into()
        };
        let mut at = 0.;
        for side in 0..4 {
            let long = if side % 2 == 0 { across } else { down };
            let steps = (long / 32.).ceil().max(1.);
            let step = long / steps;
            for i in 0..steps as usize {
                let (from, to) = (i as f32 * step, (i + 1) as f32 * step);
                // Clockwise: top, right, bottom, left.
                let (px0, py0, pw, ph) = match side {
                    0 => (x + r + from, y, step, THICK),
                    1 => (x + w - THICK, y + r + from, THICK, step),
                    2 => (x + w - r - to, y + h - THICK, step, THICK),
                    _ => (x, y + h - r - to, THICK, step),
                };
                window.paint_quad(fill(
                    Bounds::new(point(px(px0), px(py0)), size(px(pw), px(ph))),
                    linear_gradient(
                        90. + 90. * side as f32,
                        linear_color_stop(color(at + from), 0.),
                        linear_color_stop(color(at + to), 1.),
                    ),
                ));
            }
            at += long;
            let (cx, cy) = match side {
                0 => (x + w - r, y + r),
                1 => (x + w - r, y + h - r),
                2 => (x + r, y + h - r),
                _ => (x + r, y + r),
            };
            let dots = (arc / 0.8).ceil().max(1.);
            for i in 0..=dots as usize {
                let t = i as f32 / dots;
                let angle = std::f32::consts::FRAC_PI_2 * (side as f32 - 1. + t);
                let mid = r - THICK / 2.;
                let (dx, dy) = (cx + mid * angle.cos(), cy + mid * angle.sin());
                window.paint_quad(
                    fill(
                        Bounds::new(
                            point(px(dx - THICK / 2.), px(dy - THICK / 2.)),
                            size(px(THICK), px(THICK)),
                        ),
                        color(at + arc * t),
                    )
                    .corner_radii(px(THICK / 2.)),
                );
            }
            at += arc;
        }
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
        let label = label.into();
        self.button_base(id, &label, kind).child(label)
    }

    /// A text button with a leading icon.
    pub fn icon_label_button(
        &self,
        id: impl Into<ElementId>,
        icon: LucideIcon,
        label: impl Into<SharedString>,
        kind: Btn,
    ) -> Stateful<Div> {
        let label = label.into();
        self.button_base(id, &label, kind)
            .gap_1p5()
            .child(Icon::new(icon).size(zpx(14.)))
            .child(label)
    }

    fn button_base(
        &self,
        id: impl Into<ElementId>,
        name: &SharedString,
        kind: Btn,
    ) -> Stateful<Div> {
        let base = div()
            .id(id)
            .control(Role::Button, name.clone())
            .when(kind == Btn::Active, |el| el.aria_toggled(Toggled::True))
            .when(kind == Btn::Disabled, |el| {
                el.tab_stop(false)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .h(zpx(CONTROL_H))
            .px_2p5()
            .flex()
            .items_center()
            .justify_center()
            .rounded(zpx(RADIUS))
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
            Btn::Disabled => base
                .cursor_default()
                .bg(self.ca(self.palette.fg0, 0.03))
                .border_color(self.c(self.palette.border))
                .text_color(self.ca(self.palette.fg_muted, 0.7)),
        }
    }

    /// A square, borderless icon button with a tooltip, as in editor title
    /// bars and panel headers.
    pub fn icon_button(
        &self,
        id: impl Into<ElementId>,
        icon: LucideIcon,
        tooltip: impl Into<SharedString>,
        active: bool,
    ) -> Stateful<Div> {
        self.icon_button_sized(id, icon, tooltip, active, CONTROL_H, 15.)
    }

    pub fn icon_button_sized(
        &self,
        id: impl Into<ElementId>,
        icon: LucideIcon,
        tooltip: impl Into<SharedString>,
        active: bool,
        box_size: f32,
        icon_size: f32,
    ) -> Stateful<Div> {
        let hover = self.hover_bg();
        let fg = self.c(self.palette.fg0);
        let tooltip: SharedString = tooltip.into();
        let base = div()
            .id(id)
            .control(Role::Button, tooltip.clone())
            .when(active, |el| el.aria_toggled(Toggled::True))
            .size(zpx(box_size))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(zpx(RADIUS))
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
                gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
            })
            .child(Icon::new(icon).size(zpx(icon_size)))
    }

    /// The brand ribbon: a thin bar running through the six ribbon colours.
    /// High-contrast themes get a solid border-coloured bar instead, as in
    /// the extension.
    pub fn ribbon(&self, height: f32) -> Div {
        let bar = div()
            .flex()
            .w_full()
            .h(zpx(height))
            .rounded(zpx(height))
            .overflow_hidden();
        if self.palette.kind.is_high_contrast() {
            return bar.bg(self.c(self.palette.border_strong));
        }
        RIBBON.windows(2).fold(bar, |bar, pair| {
            bar.child(div().flex_1().h_full().bg(linear_gradient(
                90.,
                linear_color_stop(rgba_to_hsla(pair[0]), 0.),
                linear_color_stop(rgba_to_hsla(pair[1]), 1.),
            )))
        })
    }

    /// An on/off switch. With `animate` the knob glides across, for the
    /// switch the user just flipped; otherwise it is drawn at rest. `name` is
    /// what it switches, for screen readers. The caller adds `on_click`.
    pub fn switch(
        &self,
        id: impl Into<ElementId>,
        name: impl Into<SharedString>,
        on: bool,
        animate: bool,
    ) -> Stateful<Div> {
        let id: ElementId = id.into();
        let (track, border) = if on {
            (self.c(self.palette.accent), self.c(self.palette.accent))
        } else {
            (
                self.ca(self.palette.fg0, 0.08),
                self.c(self.palette.border_strong),
            )
        };
        let knob = if on {
            self.c(self.palette.accent_fg)
        } else {
            self.c(self.palette.fg_muted)
        };
        let (from, to) = if on { (3., 17.) } else { (17., 3.) };
        div()
            .id(id.clone())
            .control(Role::Switch, name)
            .aria_toggled(on.into())
            .relative()
            .w(zpx(36.))
            .h(zpx(20.))
            .flex_shrink_0()
            .rounded(zpx(10.))
            .border_1()
            .border_color(border)
            .bg(track)
            .cursor_pointer()
            .child({
                let knob = div()
                    .absolute()
                    .top(zpx(3.))
                    .size(zpx(12.))
                    .rounded(zpx(6.))
                    .bg(knob)
                    .shadow_sm();
                if animate && !reduce_motion() {
                    knob.with_animation(
                        ElementId::NamedChild(
                            std::sync::Arc::new(id),
                            if on { "on" } else { "off" }.into(),
                        ),
                        Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
                        move |knob, t| knob.left(zpx(from + (to - from) * t)),
                    )
                    .into_any_element()
                } else {
                    knob.left(zpx(to)).into_any_element()
                }
            })
    }

    /// A comfortable, purpose-built action: 30px tall with an optional
    /// leading icon. Use for the main action of a card or a form.
    pub fn action(
        &self,
        id: impl Into<ElementId>,
        icon: Option<LucideIcon>,
        label: impl Into<SharedString>,
        kind: Btn,
    ) -> Stateful<Div> {
        let label = label.into();
        let button = self
            .button_base(id, &label, kind)
            .h(zpx(32.))
            .px_4()
            .gap_1p5()
            .rounded(zpx(RADIUS + 2.))
            .font_weight(gpui_kit::FontWeight::MEDIUM);
        match icon {
            Some(icon) => button.child(Icon::new(icon).size(zpx(14.))).child(label),
            None => button.child(label),
        }
    }

    /// The tray of a segmented control; fill it with [`Kit::segment`]s.
    pub fn segmented(&self) -> Div {
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(zpx(2.))
            .p(zpx(3.))
            .rounded(zpx(CONTROL_H))
            .bg(self.ca(self.palette.fg0, 0.06))
    }

    /// One option of a segmented control. The caller adds `on_click`.
    pub fn segment(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        active: bool,
    ) -> Stateful<Div> {
        let hover = self.hover_bg();
        let fg = self.c(self.palette.fg0);
        let label = label.into();
        let base = div()
            .id(id)
            .control(Role::RadioButton, label.clone())
            .aria_toggled(active.into())
            .h(zpx(CONTROL_H - 6.))
            .px_3()
            .flex()
            .items_center()
            .rounded(zpx(CONTROL_H))
            .text_small()
            .whitespace_nowrap()
            .cursor_pointer()
            .border_1()
            .child(label);
        if active {
            base.bg(self.ca(self.palette.accent, 0.2))
                .border_color(gpui_kit::transparent_black())
                .text_color(self.c(self.palette.accent))
                .font_weight(gpui_kit::FontWeight::MEDIUM)
        } else {
            base.border_color(gpui_kit::transparent_black())
                .text_color(self.c(self.palette.fg1))
                .hover(move |s| s.bg(hover).text_color(fg))
        }
    }

    /// A rounded badge, e.g. `Custom` or `Restart needed`, tinted with `color`.
    pub fn pill(&self, text: impl Into<SharedString>, color: u32) -> Div {
        self.chip(text, color).px_2()
    }

    /// A raised settings card: a header band with a title and an optional
    /// description, then a padded body. Children appended by the caller land
    /// in the body.
    pub fn card(&self, title: impl Into<SharedString>, description: Option<SharedString>) -> Div {
        let header = div()
            .flex()
            .flex_col()
            .gap_0p5()
            .mx(zpx(-20.))
            .mb_1()
            .px_5()
            .pt_4()
            .pb_1()
            .child(
                div()
                    .text_ui()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(self.c(self.palette.fg0))
                    .child(spoken(title)),
            )
            .when_some(description, |el, d| {
                el.child(
                    div()
                        .text_small()
                        .text_color(self.c(self.palette.fg_muted))
                        .child(spoken(d)),
                )
            });
        div()
            .flex()
            .flex_col()
            .w_full()
            .px_5()
            .pb_5()
            .gap_3()
            .rounded(zpx(CARD_RADIUS))
            .overflow_hidden()
            .bg(self.c(self.palette.bg1))
            .border_1()
            .border_color(self.ca(self.palette.fg0, 0.07))
            .child(header)
    }

    pub fn muted(&self, text: impl Into<SharedString>) -> Div {
        div()
            .text_small()
            .text_color(self.c(self.palette.fg_muted))
            .child(spoken(text))
    }

    /// A small label for a group of controls. Callers may pass ALL-CAPS
    /// text; it is shown in sentence case.
    pub fn label(&self, text: impl Into<SharedString>) -> Div {
        div()
            .text_small()
            .font_weight(gpui_kit::FontWeight::MEDIUM)
            .text_color(self.c(self.palette.fg_muted))
            .child(spoken(sentence_case(text.into())))
    }

    /// A keyboard shortcut hint, e.g. `Ctrl K`.
    pub fn kbd(&self, keys: impl Into<SharedString>) -> Div {
        div()
            .px_1p5()
            .h(zpx(18.))
            .flex()
            .items_center()
            .rounded(zpx(6.))
            .bg(self.ca(self.palette.fg0, 0.07))
            .text_label()
            .text_color(self.c(self.palette.fg_muted))
            .whitespace_nowrap()
            .child(keys.into())
    }

    /// A small count pill, e.g. the number of messages on a panel tab.
    pub fn count_badge(&self, count: usize, color: u32) -> Div {
        div()
            .min_w(zpx(18.))
            .h(zpx(16.))
            .px_1()
            .flex()
            .items_center()
            .justify_center()
            .rounded(zpx(9.))
            .bg(self.ca(color, 0.18))
            .text_color(self.c(color))
            .text_label()
            .child(count.to_string())
    }

    /// A rounded tag such as `READ` or a provider name, tinted with `color`.
    pub fn chip(&self, text: impl Into<SharedString>, color: u32) -> Div {
        div()
            .h(zpx(18.))
            .px_1p5()
            .flex()
            .flex_shrink_0()
            .items_center()
            .rounded(zpx(9.))
            .bg(self.ca(color, 0.14))
            .text_color(self.c(color))
            .text_label()
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .whitespace_nowrap()
            .child(spoken(text))
    }

    /// A coloured status dot.
    pub fn dot(&self, color: Hsla, size: f32) -> Div {
        div()
            .size(zpx(size))
            .rounded(zpx(size))
            .bg(color)
            .flex_shrink_0()
    }

    /// The header row every side panel starts with: an icon, a title, and the caller's controls on the right.
    pub fn panel_header(&self, icon: LucideIcon, title: impl Into<SharedString>) -> Div {
        div()
            .h(zpx(PANEL_HEADER_H))
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .pl_3p5()
            .pr_1p5()
            .child(
                Icon::new(icon)
                    .size(zpx(15.))
                    .text_color(self.c(self.palette.accent)),
            )
            .child(
                div()
                    .text_ui()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(self.c(self.palette.fg0))
                    .child(spoken(title)),
            )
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
                    .size(zpx(28.))
                    .text_color(self.ca(self.palette.fg_muted, 0.6)),
            )
            .child(
                div()
                    .text_ui()
                    .text_color(self.c(self.palette.fg1))
                    .child(spoken(title)),
            )
            .child(self.muted(hint))
    }
}

/// "SQL PREVIEW" becomes "SQL preview"; text that already has lowercase
/// letters is left alone.
pub fn sentence_case(text: SharedString) -> SharedString {
    if text.chars().any(|c| c.is_lowercase()) || !text.chars().any(|c| c.is_alphabetic()) {
        return text;
    }
    const ACRONYMS: [&str; 8] = ["SQL", "DDL", "MCP", "AI", "ERD", "PHI", "JSON", "CSV"];
    let mut out = String::with_capacity(text.len());
    for (i, word) in text.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if ACRONYMS.contains(&word) {
            out.push_str(word);
        } else if i == 0 {
            let mut chars = word.chars();
            if let Some(first) = chars.next() {
                out.push(first);
                out.push_str(&chars.as_str().to_lowercase());
            }
        } else {
            out.push_str(&word.to_lowercase());
        }
    }
    out.into()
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
    fn labels_use_sentence_case() {
        assert_eq!(sentence_case("SQL PREVIEW".into()), "SQL preview");
        assert_eq!(sentence_case("CONNECTIONS".into()), "Connections");
        assert_eq!(sentence_case("Already Fine".into()), "Already Fine");
    }

    #[test]
    fn plain_text_is_one_block() {
        assert_eq!(
            split_fenced_blocks("just words\nmore"),
            vec![TextBlock::Prose("just words\nmore".into())]
        );
    }
}
