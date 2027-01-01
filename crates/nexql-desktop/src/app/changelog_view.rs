//! The What's New (Changelog) page: opens automatically after upgrading to a
//! new version (like VS Code) and is always available from `Ctrl+K`.
//!
//! Two-pane layout: release timeline sidebar on the left (including
//! `Unreleased` and every past release) and a searchable, filterable reading
//! pane on the right with inline code pills and clickable links to features
//! and settings.

use std::sync::Arc;

use crate::access::{Control as _, FollowsFocus as _, Role};
use crate::changelog::{self, CategoryFilter, InlineSpan, Release, ReleaseItem};
use crate::kit::{tpx, zpx};
use crate::palette::PaletteAction;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, Sizable as _, h_flex, input::Input, v_flex};
use gpui_kit::{
    AnyElement, Context, FontWeight, HighlightStyle, Image, ImageFormat, InteractiveElement as _,
    IntoElement, ObjectFit, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, StyledText, Window, div, img, prelude::FluentBuilder as _,
};

use super::ui::{Btn, CARD_RADIUS, RADIUS, TextScale as _};
use super::{NexqlDesktopApp, RailSection};

impl NexqlDesktopApp {
    /// Opens the What's New / Changelog page and records the current version
    /// as seen.
    pub(super) fn open_changelog(&mut self, cx: &mut Context<Self>) {
        self.changelog_open = true;
        self.changelog_version = Some(crate::updater::CURRENT_VERSION.to_string());
        self.changelog_category = CategoryFilter::All;
        self.palette_open = false;
        self.active_rail = RailSection::Sql;
        let _ = crate::first_run::mark_changelog_seen(
            &self.env.state_store,
            crate::updater::CURRENT_VERSION,
        );
        cx.notify();
    }

    pub(super) fn close_changelog(&mut self, cx: &mut Context<Self>) {
        self.changelog_open = false;
        cx.notify();
    }

    /// Closes What's New and jumps straight to the linked feature or setting.
    pub(super) fn jump_to_changelog_link(
        &mut self,
        action: PaletteAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.changelog_open = false;
        self.execute_palette_action(action, window, cx);
    }

    fn render_inline_text(&self, text: &str, fg: u32) -> AnyElement {
        let spans = changelog::inline_spans(text);
        let has_formatting = spans
            .iter()
            .any(|s| matches!(s, InlineSpan::Code(_) | InlineSpan::Bold(_)));
        if !has_formatting {
            return div()
                .w_full()
                .min_w_0()
                .text_color(self.c(fg))
                .child(text.to_string())
                .into_any_element();
        }
        let code_bg = self.ca(self.palette.fg0, 0.09);
        let fg0 = self.c(self.palette.fg0);
        let mut plain = String::with_capacity(text.len());
        let mut highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
        for span in spans {
            match span {
                InlineSpan::Text(t) => plain.push_str(&t),
                InlineSpan::Bold(b) => {
                    let start = plain.len();
                    plain.push_str(&b);
                    let end = plain.len();
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            color: Some(fg0),
                            font_weight: Some(FontWeight::SEMIBOLD),
                            ..Default::default()
                        },
                    ));
                }
                InlineSpan::Code(c) => {
                    let start = plain.len();
                    plain.push_str(&c);
                    let end = plain.len();
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            color: Some(fg0),
                            background_color: Some(code_bg),
                            font_weight: Some(FontWeight::MEDIUM),
                            ..Default::default()
                        },
                    ));
                }
            }
        }
        div()
            .w_full()
            .min_w_0()
            .text_color(self.c(fg))
            .child(StyledText::new(plain).with_highlights(highlights))
            .into_any_element()
    }

    fn render_release_block(
        &self,
        release: &Release,
        raw_empty: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fg0 = self.c(self.palette.fg0);
        let fg1 = self.c(self.palette.fg1);
        let fg_muted = self.c(self.palette.fg_muted);
        let bg1 = self.c(self.palette.bg1);
        let border = self.c(self.palette.border);
        let accent = self.c(self.palette.accent);
        let hover = self.hover_bg();

        let title = if release.is_unreleased() {
            "Unreleased changes".to_string()
        } else {
            format!("What's New in NexQL v{}", release.version)
        };
        let hero = v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .size(zpx(42.))
                            .rounded(zpx(12.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(self.ca(self.palette.accent, 0.14))
                            .child(
                                Icon::new(if release.is_unreleased() {
                                    LucideIcon::GitBranch
                                } else {
                                    LucideIcon::Sparkles
                                })
                                .size(zpx(20.))
                                .text_color(accent),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(tpx(21.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(fg0)
                                            .child(title),
                                    )
                                    .when(
                                        release.version == crate::updater::CURRENT_VERSION,
                                        |el| {
                                            el.child(
                                                self.kit().chip("Current", self.palette.accent),
                                            )
                                        },
                                    )
                                    .when(release.is_unreleased(), |el| {
                                        el.child(self.kit().chip("Unreleased", self.palette.warn))
                                    }),
                            )
                            .when_some(release.date.clone(), |el, date| {
                                el.child(self.muted(format!("Released {date}")))
                            }),
                    ),
            )
            .when_some(release.summary.clone(), |el, summary| {
                el.child(div().pt_1().text_ui().text_color(fg1).child(summary))
            });

        let mut body = v_flex().gap_3();
        for picture in &release.images {
            let Some(bytes) = changelog::image_bytes(&picture.path) else {
                continue;
            };
            let image = Arc::new(Image::from_bytes(ImageFormat::Webp, bytes.to_vec()));
            body = body.child(
                v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .gap_1()
                    // The pictures are 16:10, and this size fits the column.
                    .child(
                        img(image)
                            .w(zpx(640.))
                            .max_w_full()
                            .h(zpx(400.))
                            .flex_shrink_0()
                            .object_fit(ObjectFit::Contain),
                    )
                    .child(self.muted(picture.caption.clone())),
            );
        }
        if release.sections.is_empty() {
            let msg = if raw_empty && release.is_unreleased() {
                "No unreleased entries yet — check the past releases on the left."
            } else {
                "No items in this release match the current search or filter."
            };
            body = body.child(
                div()
                    .p_5()
                    .rounded(zpx(CARD_RADIUS))
                    .border_1()
                    .border_color(border)
                    .bg(bg1)
                    .child(self.muted(msg)),
            );
        }

        for (sec_idx, section) in release.sections.iter().enumerate() {
            let lower = section.heading.to_ascii_lowercase();
            let (icon, tint) = if lower.contains("security") {
                (LucideIcon::ShieldAlert, self.palette.warn)
            } else if lower.contains("fix") {
                (LucideIcon::CircleCheck, self.palette.ok)
            } else if lower.contains("new") {
                (LucideIcon::Sparkles, self.palette.accent)
            } else if lower.contains("change") {
                (LucideIcon::RefreshCw, self.palette.accent)
            } else {
                (LucideIcon::FileText, self.palette.fg_muted)
            };

            let mut items = v_flex();
            for (item_idx, item) in section.items.iter().enumerate() {
                let link = changelog::feature_link(item, &section.heading);
                let content = self.render_item_content(item);
                let link_btn = link.map(|fl| {
                    let action = fl.action.clone();
                    let label = fl.label;
                    let id = SharedString::from(format!(
                        "cl-link-{}-{sec_idx}-{item_idx}",
                        release.version
                    ));
                    h_flex()
                        .id(id)
                        .control(Role::Button, format!("Open {label}"))
                        .flex_shrink_0()
                        .h(zpx(24.))
                        .px_2()
                        .gap_1()
                        .items_center()
                        .rounded(zpx(RADIUS))
                        .border_1()
                        .border_color(self.ca(self.palette.accent, 0.35))
                        .bg(self.ca(self.palette.accent, 0.08))
                        .text_small()
                        .text_color(accent)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.jump_to_changelog_link(action.clone(), window, cx);
                        }))
                        .child(label)
                        .child(Icon::new(LucideIcon::ChevronRight).size(zpx(12.)))
                });
                items = items.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .when(item_idx > 0, |el| {
                            el.border_t_1()
                                .border_color(self.ca(self.palette.border, 0.6))
                        })
                        .py_2p5()
                        .gap_3()
                        .items_start()
                        .child(
                            div()
                                .mt(zpx(7.))
                                .size(zpx(6.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(self.c(tint)),
                        )
                        .child(content)
                        .children(link_btn),
                );
            }

            body = body.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .px_4()
                    .py_3()
                    .gap_1()
                    .rounded(zpx(CARD_RADIUS))
                    .border_1()
                    .border_color(border)
                    .bg(bg1)
                    .child(
                        h_flex()
                            .pb_1p5()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(icon).size(zpx(15.)).text_color(self.c(tint)))
                            .child(
                                div()
                                    .flex_1()
                                    .text_ui()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(fg0)
                                    .child(section.heading.clone()),
                            )
                            .child(
                                div()
                                    .text_small()
                                    .text_color(fg_muted)
                                    .child(section.items.len().to_string()),
                            ),
                    )
                    .child(items),
            );
        }

        v_flex().gap_4().child(hero).child(body).into_any_element()
    }

    fn render_item_content(&self, item: &ReleaseItem) -> AnyElement {
        let fg0 = self.c(self.palette.fg0);
        match &item.lead {
            Some(lead) => v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .text_ui()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg0)
                        .child(lead.clone()),
                )
                .when(!item.body.is_empty(), |el| {
                    el.child(self.render_inline_text(&item.body, self.palette.fg_muted))
                })
                .into_any_element(),
            None => div()
                .flex_1()
                .min_w_0()
                .text_ui()
                .child(self.render_inline_text(&item.body, self.palette.fg1))
                .into_any_element(),
        }
    }

    pub(super) fn render_changelog_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let fg0 = self.c(self.palette.fg0);
        let fg_muted = self.c(self.palette.fg_muted);
        let bg0 = self.c(self.palette.bg0);
        let bg1 = self.c(self.palette.bg1);
        let border = self.c(self.palette.border);
        let accent = self.c(self.palette.accent);
        let hover = self.hover_bg();
        let selected_bg = self.selected_bg();

        let query = self.changelog_search_input.read(cx).value().to_string();
        let category = self.changelog_category;
        let all = changelog::releases();
        let filtered: Vec<(Release, Release)> = all
            .into_iter()
            .map(|raw| {
                let f = changelog::filter_release(&raw, &query, category);
                (raw, f)
            })
            .collect();
        let total_matches: usize = filtered.iter().map(|(_, f)| f.item_count()).sum();

        // Top toolbar: title + search + category chips + Close.
        let mut chips = h_flex().gap_1().items_center();
        for cat in CategoryFilter::ALL {
            let active = category == cat;
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("cl-cat-{}", cat.label())))
                    .control(Role::Button, format!("Filter {}", cat.label()))
                    .h(zpx(24.))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded(zpx(RADIUS))
                    .border_1()
                    .border_color(if active { accent } else { border })
                    .bg(if active {
                        self.ca(self.palette.accent, 0.14)
                    } else {
                        bg0
                    })
                    .text_small()
                    .text_color(if active { fg0 } else { fg_muted })
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.changelog_category = cat;
                        cx.notify();
                    }))
                    .child(cat.label()),
            );
        }

        let top_bar = h_flex()
            .flex_shrink_0()
            .px_4()
            .py_2()
            .gap_3()
            .items_center()
            .flex_wrap()
            .border_b_1()
            .border_color(border)
            .bg(bg1)
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        Icon::new(LucideIcon::Sparkles)
                            .size(zpx(15.))
                            .text_color(accent),
                    )
                    .child(
                        div()
                            .text_ui()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg0)
                            .child("What's New"),
                    )
                    .child(self.kbd(format!("v{}", crate::updater::CURRENT_VERSION))),
            )
            .child(
                div().w(zpx(260.)).child(
                    Input::new(&self.changelog_search_input)
                        .aria_label("Search changelog")
                        .small(),
                ),
            )
            .child(chips)
            .child(div().flex_1())
            .child(
                self.icon_label_button("changelog-close", LucideIcon::X, "Close", Btn::Ghost)
                    .on_click(cx.listener(|this, _, _, cx| this.close_changelog(cx))),
            );

        // Left release sidebar.
        let all_selected = self.changelog_version.is_none();
        let mut sidebar = v_flex()
            .id("changelog-sidebar")
            .w(zpx(208.))
            .flex_shrink_0()
            .h_full()
            .p_2()
            .gap_1()
            .overflow_y_scroll()
            .bg(bg1)
            .border_r_1()
            .border_color(border)
            .child(
                h_flex()
                    .id("cl-ver-all")
                    .control(Role::Button, "All releases")
                    .px_2p5()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .rounded(zpx(RADIUS))
                    .cursor_pointer()
                    .when(all_selected, |el| el.bg(selected_bg))
                    .when(!all_selected, |el| el.hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.changelog_version = None;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .text_ui()
                            .font_weight(if all_selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(fg0)
                            .child("All releases"),
                    )
                    .child(self.muted(total_matches.to_string())),
            );

        for (raw, filt) in &filtered {
            let ver = raw.version.clone();
            let is_active = self.changelog_version.as_deref() == Some(raw.version.as_str());
            let count = filt.item_count();
            let label = if raw.is_unreleased() {
                "Unreleased".to_string()
            } else {
                format!("v{}", raw.version)
            };
            let is_current = raw.version == crate::updater::CURRENT_VERSION;
            sidebar = sidebar.child(
                v_flex()
                    .id(SharedString::from(format!("cl-ver-{}", raw.version)))
                    .control(Role::Button, format!("Release {label}"))
                    .px_2p5()
                    .py_1p5()
                    .gap_0p5()
                    .rounded(zpx(RADIUS))
                    .cursor_pointer()
                    .when(is_active, |el| el.bg(selected_bg))
                    .when(!is_active, |el| el.hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.changelog_version = Some(ver.clone());
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .text_ui()
                                    .font_weight(if is_active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if count == 0 && !query.trim().is_empty() {
                                        fg_muted
                                    } else {
                                        fg0
                                    })
                                    .child(label),
                            )
                            .when(is_current, |el| el.child(self.kbd("now")))
                            .when(raw.is_unreleased(), |el| el.child(self.kbd("dev")))
                            .child(self.muted(count.to_string())),
                    )
                    .when_some(raw.date.clone(), |el, date| {
                        el.child(div().text_small().text_color(fg_muted).child(date))
                    }),
            );
        }

        // Right reading pane.
        let filtering = !query.trim().is_empty() || category != CategoryFilter::All;
        let to_show: Vec<&(Release, Release)> = match self.changelog_version.as_deref() {
            None => filtered
                .iter()
                .filter(|(_, f)| !filtering || f.item_count() > 0)
                .collect(),
            Some(ver) => {
                let single = filtered.iter().find(|(r, _)| r.version == ver);
                match single {
                    Some(pair) if filtering && pair.1.item_count() == 0 => filtered
                        .iter()
                        .filter(|(_, f)| f.item_count() > 0)
                        .collect(),
                    Some(pair) => vec![pair],
                    None => filtered.iter().take(1).collect(),
                }
            }
        };

        let mut pane_inner = v_flex()
            .w_full()
            .max_w(zpx(820.))
            .mx_auto()
            .px_6()
            .py_6()
            .gap_6();

        if to_show.is_empty() {
            pane_inner = pane_inner.child(
                v_flex()
                    .p_6()
                    .gap_2()
                    .items_center()
                    .rounded(zpx(CARD_RADIUS))
                    .border_1()
                    .border_color(border)
                    .bg(bg1)
                    .child(self.muted("No matching changelog entries."))
                    .child(
                        self.button("cl-reset-filter", "Show all releases", Btn::Normal)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.changelog_version = None;
                                this.changelog_category = CategoryFilter::All;
                                this.changelog_search_input.update(cx, |input, cx| {
                                    input.set_value("", window, cx);
                                });
                                cx.notify();
                            })),
                    ),
            );
        } else {
            for (raw, filt) in to_show {
                pane_inner =
                    pane_inner.child(self.render_release_block(filt, raw.item_count() == 0, cx));
            }
        }

        pane_inner = pane_inner.child(
            h_flex().pt_2().justify_end().child(
                self.button("changelog-continue", "Continue to editor", Btn::Primary)
                    .on_click(cx.listener(|this, _, _, cx| this.close_changelog(cx))),
            ),
        );

        v_flex().size_full().bg(bg0).child(top_bar).child(
            h_flex().flex_1().min_h_0().child(sidebar).child(
                div()
                    .id("changelog-scroll")
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.changelog_scroll)
                    .follows_focus(&self.changelog_scroll)
                    .child(pane_inner),
            ),
        )
    }
}
