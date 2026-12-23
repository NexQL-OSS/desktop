//! Small pieces the panels share: icon chips, hover hints, facts, and the
//! coloured, laid-out SQL block.

use crate::access::FollowsFocus as _;
use crate::kit::zpx;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::{
    FontStyle, FontWeight, HighlightStyle, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, StyledText,
    div, prelude::FluentBuilder as _,
};

use super::NexqlDesktopApp;
use super::ui::TextScale as _;
use crate::sql_pretty::{self, Kind};

impl NexqlDesktopApp {
    /// An icon with a hover explanation and no action.
    pub(super) fn hint_icon(
        &self,
        id: impl Into<gpui_kit::ElementId>,
        icon: LucideIcon,
        tip: impl Into<SharedString>,
        color: Hsla,
    ) -> impl IntoElement {
        let tip: SharedString = tip.into();
        div()
            .id(id)
            .flex()
            .items_center()
            .text_color(color)
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .child(Icon::new(icon).size(zpx(14.)))
    }

    /// An icon and a short value, explained on hover.
    pub(super) fn icon_chip(
        &self,
        id: impl Into<gpui_kit::ElementId>,
        icon: LucideIcon,
        value: String,
        tip: impl Into<SharedString>,
        color: Hsla,
    ) -> impl IntoElement {
        let tip: SharedString = tip.into();
        h_flex()
            .id(id)
            .gap_1()
            .items_center()
            .px_1p5()
            .py_0p5()
            .rounded(zpx(10.))
            .bg(self.c(self.palette.bg1))
            .border_1()
            .border_color(self.c(self.palette.border))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .child(Icon::new(icon).size(zpx(13.)).text_color(color))
            .child(div().text_small().child(value))
    }

    /// One fact: an icon, a short value, and what it means on
    /// hover.
    pub(super) fn fact(
        &self,
        id: String,
        icon: LucideIcon,
        value: String,
        tip: String,
        color: Option<Hsla>,
    ) -> impl IntoElement {
        let muted = self.c(self.palette.fg_muted);
        let tip = SharedString::from(tip);
        h_flex()
            .id(SharedString::from(id))
            .gap_1()
            .items_center()
            .text_small()
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .child(
                Icon::new(icon)
                    .size(zpx(13.))
                    .text_color(color.unwrap_or(muted)),
            )
            .child(
                div()
                    .text_color(color.unwrap_or(self.c(self.palette.fg0)))
                    .child(value),
            )
    }

    /// The colour of one kind of SQL token.
    pub(super) fn sql_style(&self, kind: Kind) -> HighlightStyle {
        let p = &self.palette;
        let (color, weight, italic) = match kind {
            Kind::Keyword => (p.accent, Some(FontWeight::SEMIBOLD), false),
            Kind::String => (p.ok, None, false),
            Kind::Number | Kind::Param => (p.warn, None, false),
            Kind::Quoted => (p.fg0, None, false),
            Kind::Comment => (p.fg_muted, None, true),
            Kind::Ident | Kind::Punct | Kind::Space => (p.fg0, None, false),
        };
        HighlightStyle {
            color: Some(self.c(color)),
            font_weight: weight,
            font_style: italic.then_some(FontStyle::Italic),
            ..Default::default()
        }
    }

    /// `sql` on one coloured line, as it is.
    pub(super) fn sql_line(&self, sql: &str, mono: SharedString) -> impl IntoElement {
        let text = sql_pretty::one_line(sql);
        let spans: Vec<_> = sql_pretty::highlights(&text)
            .into_iter()
            .map(|(r, k)| (r, self.sql_style(k)))
            .collect();
        div()
            .min_w_0()
            .font_family(mono)
            .text_small()
            .child(StyledText::new(text).with_highlights(spans))
    }

    /// `sql` laid out one clause per line, coloured, with line numbers.
    pub(super) fn sql_block(&self, id: String, sql: &str, mono: SharedString) -> impl IntoElement {
        self.code_block(id, sql_pretty::format(sql), mono)
    }

    /// `text` coloured as SQL with line numbers, keeping its own layout, for
    /// definitions the server already laid out.
    pub(super) fn code_block(
        &self,
        id: String,
        text: String,
        mono: SharedString,
    ) -> impl IntoElement {
        let p = &self.palette;
        if text.trim().is_empty() {
            return div()
                .id(SharedString::from(id))
                .child(self.muted("No query."));
        }
        let body = self.code_lines(text.trim_end(), true);
        div()
            .id(SharedString::from(id.clone()))
            .max_h(zpx(320.))
            .scrolls(SharedString::from(id))
            .rounded(zpx(4.))
            .bg(self.c(p.bg0))
            .border_1()
            .border_color(self.c(p.border))
            .font_family(mono)
            .text_small()
            .line_height(zpx(18.))
            .child(body)
    }

    /// `text` coloured as SQL, line by line, keeping its layout; with line
    /// numbers when `numbers`. No frame, so callers place it.
    pub(super) fn code_lines(&self, text: &str, numbers: bool) -> gpui_kit::Div {
        let p = &self.palette;
        let text = text.replace('\t', "    ");
        let marks = sql_pretty::highlights(&text);
        let style = |kind: Kind| self.sql_style(kind);
        let lines: Vec<&str> = text.split('\n').collect();
        let gutter = if numbers {
            format!("{}", lines.len()).len() as f32 * 8. + 10.
        } else {
            0.
        };
        let mut body = v_flex().py_1p5();
        let mut start = 0;
        for (n, line) in lines.iter().enumerate() {
            let end = start + line.len();
            // The colours of this line, moved to start at 0.
            let spans: Vec<_> = marks
                .iter()
                .filter(|(r, _)| r.start < end && r.end > start)
                .map(|(r, k)| {
                    (
                        r.start.max(start) - start..r.end.min(end) - start,
                        style(*k),
                    )
                })
                .filter(|(r, _)| !r.is_empty())
                .collect();
            body = body.child(
                h_flex()
                    .items_start()
                    .min_h(zpx(18.))
                    .when(numbers, |el| {
                        el.child(
                            div()
                                .w(zpx(gutter))
                                .flex_shrink_0()
                                .pr_2()
                                .text_right()
                                .text_color(self.ca(p.fg_muted, 0.6))
                                .child((n + 1).to_string()),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .child(StyledText::new(line.to_string()).with_highlights(spans)),
                    ),
            );
            start = end + 1;
        }
        body
    }
}
