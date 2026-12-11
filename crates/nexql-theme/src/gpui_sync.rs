use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, Rgba, px};

use crate::ThemePalette;

/// Converts a packed `0xRRGGBBAA` color into GPUI `Hsla`.
pub fn rgba_to_hsla(rgba: u32) -> Hsla {
    let r = ((rgba >> 24) & 0xFF) as f32 / 255.0;
    let g = ((rgba >> 16) & 0xFF) as f32 / 255.0;
    let b = ((rgba >> 8) & 0xFF) as f32 / 255.0;
    let a = (rgba & 0xFF) as f32 / 255.0;
    Rgba { r, g, b, a }.into()
}

pub fn with_alpha(mut color: Hsla, alpha: f32) -> Hsla {
    color.a = alpha;
    color
}

/// Synchronizes `gpui-component`'s global `Theme` with any [`ThemePalette`].
pub fn apply_palette_to_gpui(palette: &ThemePalette, cx: &mut App) {
    let mode = if palette.kind.is_dark() {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, None, cx);

    let bg0 = rgba_to_hsla(palette.bg0);
    let bg1 = rgba_to_hsla(palette.bg1);
    let bg2 = rgba_to_hsla(palette.bg2);
    let border = rgba_to_hsla(palette.border);
    let border_strong = rgba_to_hsla(palette.border_strong);
    let fg0 = rgba_to_hsla(palette.fg0);
    let fg1 = rgba_to_hsla(palette.fg1);
    let fg_muted = rgba_to_hsla(palette.fg_muted);
    let accent = rgba_to_hsla(palette.accent);
    let accent_fg = rgba_to_hsla(palette.accent_fg);
    let status_bg = rgba_to_hsla(palette.status_bg);

    Theme::update(cx, |theme| {
        // Editor-grade proportions: small rounding on controls, larger on
        // popovers, soft shadows on overlays, 14px body text, 13.5px code.
        // High-contrast themes stay square and flat.
        let hc = palette.kind.is_high_contrast();
        theme.radius = px(if hc { 0. } else { 5. });
        theme.radius_lg = px(if hc { 0. } else { 8. });
        theme.window_radius = px(if hc { 0. } else { 8. });
        theme.shadow = !hc;
        theme.font_size = px(14.);
        theme.mono_font_size = px(13.5);

        let c = &mut theme.colors;
        c.background = bg0;
        c.foreground = fg0;
        c.border = border;
        c.input = border_strong;
        c.ring = accent;
        c.muted = bg2;
        c.muted_foreground = fg_muted;
        c.accent = bg2;
        c.accent_foreground = fg0;
        c.primary = accent;
        c.primary_foreground = accent_fg;
        c.secondary = bg2;
        c.secondary_foreground = fg1;
        c.sidebar = bg1;
        c.sidebar_foreground = fg1;
        c.sidebar_border = border;
        c.sidebar_accent = bg2;
        c.sidebar_accent_foreground = fg0;
        c.tab_bar = bg1;
        c.tab = bg1;
        c.tab_foreground = fg_muted;
        c.tab_active = bg0;
        c.tab_active_foreground = fg0;
        c.table = bg0;
        c.table_even = with_alpha(fg0, 0.018);
        c.table_head = bg1;
        c.table_head_foreground = fg_muted;
        c.table_hover = with_alpha(fg0, 0.05);
        c.table_active = with_alpha(accent, 0.14);
        c.table_active_border = accent;
        c.table_row_border = with_alpha(border, 0.6);
        c.list = bg1;
        c.list_even = bg1;
        c.list_hover = with_alpha(fg0, 0.07);
        c.list_active = with_alpha(accent, 0.16);
        c.list_active_border = accent;
        c.title_bar = bg1;
        c.title_bar_border = border;
        c.status_bar = status_bg;
        c.status_bar_border = border;
        c.popover = bg1;
        c.popover_foreground = fg0;
        c.selection = with_alpha(accent, 0.22);
        c.caret = accent;
    });
}
