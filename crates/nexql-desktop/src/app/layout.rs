//! How the window is divided: explorer, editor, assistant, and the results
//! panel along the bottom, which can sit under any run of them.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    resizable::{h_resizable, resizable_panel, v_resizable},
};
use gpui_kit::{
    Anchor, AnyElement, Context, IntoElement, ParentElement as _, Styled as _, div, px,
};

use super::focus_areas::Area;
use super::{NexqlDesktopApp, RailSection};

/// What the bottom panel spans.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PanelAlign {
    /// Under the editor only.
    #[default]
    Center,
    /// Under the explorer and the editor.
    Left,
    /// Under the editor and the assistant.
    Right,
    /// Under the explorer, the editor and the assistant.
    Justify,
    /// The whole window width, under the activity rail too.
    Full,
}

impl PanelAlign {
    pub const ALL: [Self; 5] = [
        Self::Center,
        Self::Left,
        Self::Right,
        Self::Justify,
        Self::Full,
    ];

    /// Saved by position, so `ALL` may only grow at the end.
    pub fn from_index(index: usize) -> Self {
        Self::ALL.get(index).copied().unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Center => "Center: under the editor",
            Self::Left => "Left: explorer and editor",
            Self::Right => "Right: editor and NexQL Bot",
            Self::Justify => "Justify: between the window edges",
            Self::Full => "Full: the whole window width",
        }
    }
}

impl NexqlDesktopApp {
    pub(super) fn set_panel_align(&mut self, align: PanelAlign, cx: &mut Context<Self>) {
        self.panel_align = align;
        self.panel_open = true;
        self.panel_maximized = false;
        cx.notify();
    }

    /// Whether the panel is laid out outside the editor column. Maximized, it
    /// always takes the editor's place.
    pub(super) fn panel_apart(&self) -> bool {
        self.panel_open && !self.panel_maximized && self.panel_align != PanelAlign::Center
    }

    /// The button in the panel's header that picks what it spans.
    pub(super) fn render_panel_align_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let current = self.panel_align;
        Button::new("panel-align-btn")
            .ghost()
            .small()
            .icon(Icon::new(LucideIcon::PanelBottom).size(px(16.)))
            .tooltip("Panel layout")
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                for align in PanelAlign::ALL {
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(align.label())
                            .checked(align == current)
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |app, cx| app.set_panel_align(align, cx));
                            }),
                    );
                }
                menu
            })
    }

    /// Everything between the title bar and the status bar.
    pub(super) fn render_workspace(
        &self,
        center: AnyElement,
        drawer: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Settings is a full page of its own; the explorer would only crowd it.
        let sidebar = (self.sidebar_open && self.active_rail != RailSection::Settings).then(|| {
            let sidebar = self.area(Area::Explorer, self.render_sidebar(cx));
            self.floating(sidebar).into_any_element()
        });
        let rail = self.render_activity_rail(cx).into_any_element();

        // Settings and the welcome page have no panel.
        let has_panel = match self.active_rail {
            RailSection::Settings => false,
            RailSection::Sql => !self.tabs.is_empty(),
            _ => true,
        };
        let beside = |rail: AnyElement, body: AnyElement| {
            h_flex()
                .size_full()
                .child(rail)
                .child(div().flex_1().min_w_0().h_full().child(body))
                .into_any_element()
        };
        if !(has_panel && self.panel_apart()) {
            return beside(rail, self.columns(0, sidebar, center, drawer, cx));
        }

        let panel = self
            .floating(self.area(Area::Results, self.render_results_panel(cx)))
            .into_any_element();
        match self.panel_align {
            PanelAlign::Left => {
                let top = self.columns(1, sidebar, center, None, cx);
                let stacked = self.stack(top, panel, cx);
                beside(rail, self.columns(2, None, stacked, drawer, cx))
            }
            PanelAlign::Right => {
                let top = self.columns(3, None, center, drawer, cx);
                let stacked = self.stack(top, panel, cx);
                beside(rail, self.columns(4, sidebar, stacked, None, cx))
            }
            PanelAlign::Full => {
                let top = beside(rail, self.columns(5, sidebar, center, drawer, cx));
                self.stack(top, panel, cx)
            }
            PanelAlign::Justify | PanelAlign::Center => {
                let top = self.columns(6, sidebar, center, drawer, cx);
                beside(rail, self.stack(top, panel, cx))
            }
        }
    }

    /// Explorer, middle and assistant side by side. `slot` tells the splits of
    /// each layout apart, since a split remembers its sizes by id.
    fn columns(
        &self,
        slot: usize,
        sidebar: Option<AnyElement>,
        middle: AnyElement,
        drawer: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (has_sidebar, has_drawer) = (sidebar.is_some(), drawer.is_some());
        let weak = cx.weak_entity();
        let mut split = h_resizable((
            "desktop-main-split",
            slot * 4 + usize::from(has_sidebar) * 2 + usize::from(has_drawer),
        ))
        .on_resize(move |state, _, cx| {
            let sizes = state.read(cx).sizes().clone();
            let _ = weak.update(cx, |app, _| {
                if has_sidebar && let Some(w) = sizes.first() {
                    app.sidebar_w = f32::from(*w);
                }
                if has_drawer && let Some(w) = sizes.last() {
                    app.drawer_w = f32::from(*w);
                }
            });
        });
        if let Some(sidebar) = sidebar {
            split = split.child(
                resizable_panel()
                    .size(px(self.sidebar_w))
                    .size_range(px(200.)..px(520.))
                    .child(sidebar),
            );
        }
        split = split.child(resizable_panel().child(middle));
        if let Some(drawer) = drawer {
            split = split.child(
                resizable_panel()
                    .size(px(self.drawer_w))
                    .size_range(px(320.)..px(760.))
                    .child(drawer),
            );
        }
        split.into_any_element()
    }

    /// `top` over the results panel, with a drag handle between them.
    pub(super) fn stack(
        &self,
        top: AnyElement,
        panel: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let weak = cx.weak_entity();
        v_resizable(("workspace-split", self.panel_align as usize))
            .on_resize(move |state, _, cx| {
                let last = state.read(cx).sizes().last().copied();
                let _ = weak.update(cx, |app, _| {
                    if let Some(h) = last {
                        app.results_h = f32::from(h);
                    }
                });
            })
            .child(resizable_panel().child(top))
            .child(
                resizable_panel()
                    .size(px(self.results_h))
                    .size_range(px(120.)..px(2000.))
                    .child(panel),
            )
            .into_any_element()
    }
}
