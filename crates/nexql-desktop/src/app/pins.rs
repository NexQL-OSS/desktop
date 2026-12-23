//! Keeps the parents of what is on screen in the explorer pinned to its top,
//! so a long list can always be closed from where you are.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Bounds, Context, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, canvas, point,
};

use super::NexqlDesktopApp;
use super::explorer::row_name;
use super::ui::TextScale as _;
use crate::access::{Control as _, Role};
use crate::kit::zpx;

const ROW: f32 = 24.;

type Close = Rc<dyn Fn(&mut NexqlDesktopApp, &mut Context<NexqlDesktopApp>)>;

/// One open branch of the tree, as it was last laid out.
#[derive(Clone)]
pub(super) struct Pin {
    label: SharedString,
    icon: LucideIcon,
    depth: usize,
    bounds: Bounds<Pixels>,
    close: Close,
}

#[derive(Default, Clone)]
pub(super) struct Pins {
    /// Filled while the tree is laid out.
    seen: Rc<RefCell<Vec<Pin>>>,
    /// What the last frame found, which this frame pins.
    last: Rc<RefCell<Vec<Pin>>>,
    shown: Rc<RefCell<Vec<SharedString>>>,
}

/// The branches whose own row has scrolled away but that still fill the view,
/// outermost first.
fn pinned(pins: &[Pin], view_top: Pixels) -> Vec<Pin> {
    let row = zpx(ROW);
    let mut sorted: Vec<&Pin> = pins.iter().collect();
    sorted.sort_by_key(|p| p.depth);
    let mut out: Vec<Pin> = Vec::new();
    for pin in sorted {
        let at = view_top + row * out.len() as f32;
        if pin.bounds.top() < at && pin.bounds.bottom() > at + row {
            out.push(pin.clone());
        }
    }
    out
}

impl NexqlDesktopApp {
    /// Marks `branch`, everything under a row, so that row can be pinned.
    pub(super) fn pin_branch(
        &self,
        depth: usize,
        label: impl Into<SharedString>,
        icon: LucideIcon,
        branch: impl IntoElement,
        close: impl Fn(&mut NexqlDesktopApp, &mut Context<NexqlDesktopApp>) + 'static,
    ) -> gpui_kit::Div {
        let seen = self.pins.seen.clone();
        let label = label.into();
        // The pinned row lies over the tree, so nothing has switched to the
        // database this was drawn for when it is clicked.
        let workspace = self.ws.id;
        let close: Close = Rc::new(move |app: &mut Self, cx: &mut Context<Self>| {
            app.in_workspace(workspace, |app| close(app, cx));
        });
        v_flex().relative().child(branch).child(
            canvas(
                move |mut bounds, _, _| {
                    // The parent's own row sits just above what was measured.
                    bounds.origin.y -= zpx(ROW);
                    bounds.size.height += zpx(ROW);
                    seen.borrow_mut().push(Pin {
                        label: label.clone(),
                        icon,
                        depth,
                        bounds,
                        close: close.clone(),
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
    }

    /// Goes after the tree: takes this frame's branches and asks for another
    /// frame when the pinned rows no longer match them.
    pub(super) fn settle_pins(&self, scroll: &ScrollHandle) -> impl IntoElement + use<> {
        let pins = self.pins.clone();
        let scroll = scroll.clone();
        canvas(
            move |_, window, _| {
                let seen = std::mem::take(&mut *pins.seen.borrow_mut());
                let now: Vec<SharedString> = pinned(&seen, scroll.bounds().top())
                    .iter()
                    .map(|p| p.label.clone())
                    .collect();
                *pins.last.borrow_mut() = seen;
                if now != *pins.shown.borrow() {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
    }

    /// The pinned rows, laid over the top of the scroll area.
    pub(super) fn render_pins(&self, scroll: &ScrollHandle, cx: &mut Context<Self>) -> AnyElement {
        let chain = pinned(&self.pins.last.borrow(), scroll.bounds().top());
        *self.pins.shown.borrow_mut() = chain.iter().map(|p| p.label.clone()).collect();
        let hover = self.hover_bg();
        let muted = self.c(self.palette.fg_muted);
        let mut out = v_flex()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bg(self.c(self.palette.bg1));
        if !chain.is_empty() {
            out = out
                .border_b_1()
                .border_color(self.ca(self.palette.fg_muted, 0.3));
        }
        for (ix, pin) in chain.into_iter().enumerate() {
            let scroll = scroll.clone();
            let (close, top) = (pin.close.clone(), pin.bounds.top());
            out = out.child(
                h_flex()
                    .id(("pinned-row", ix))
                    .control(Role::Button, format!("Close {}", pin.label))
                    .mouse_only()
                    .h(zpx(ROW))
                    .pl(zpx(8. + 11. * ix as f32))
                    .pr_2()
                    .gap_1()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // Back to where the parent is, then fold it.
                        let offset = scroll.offset();
                        let by = scroll.bounds().top() + zpx(ROW) * ix as f32 - top;
                        scroll.set_offset(point(offset.x, offset.y + by));
                        close(this, cx);
                        cx.notify();
                    }))
                    .child(
                        Icon::new(LucideIcon::ChevronDown)
                            .size(zpx(14.))
                            .text_color(muted),
                    )
                    .child(Icon::new(pin.icon).size(zpx(14.)).text_color(muted))
                    .child(row_name(pin.label).text_ui()),
            );
        }
        out.into_any_element()
    }
}
