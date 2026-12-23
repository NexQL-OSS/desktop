//! What a screen reader and a keyboard need from an element: a role, a name,
//! a place in the Tab order and a visible focus.
//!
//! GPUI tells assistive technology only about elements that have an id and a
//! role. So whatever reacts to a click is a [`Control::control`] or a
//! [`Control::row`]; the test `every_control_has_a_role_and_a_name` fails for
//! one that is not.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::accesskit::Live;
use gpui_kit::{
    Action, App, Bounds, BoxShadow, ElementId, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Text, Window, canvas, div, point, px,
};
pub use gpui_kit::{Role, Toggled};

thread_local! {
    /// Of the active theme. Per thread for the same reason as the zoom.
    static FOCUS_COLOR: Cell<Hsla> = const {
        Cell::new(Hsla { h: 0.6, s: 0.8, l: 0.6, a: 1. })
    };
}

/// Sets the colour of the ring around the focused control.
pub fn set_focus_color(color: Hsla) {
    FOCUS_COLOR.set(color);
}

thread_local! {
    /// How often each text was drawn since the window was last built anew.
    static SPOKEN: std::cell::RefCell<std::collections::HashMap<u64, u32>> =
        std::cell::RefCell::default();
}

thread_local! {
    /// The scrolled areas on screen, and whether this frame drew them.
    static AREAS: std::cell::RefCell<std::collections::HashMap<SharedString, (ScrollHandle, bool)>> =
        std::cell::RefCell::default();
}

/// Called before a window is drawn from its root.
pub fn start_frame() {
    SPOKEN.with_borrow_mut(std::collections::HashMap::clear);
    // One that was closed starts at the top when it opens again.
    AREAS.with_borrow_mut(|areas| {
        areas.retain(|_, (_, drawn)| std::mem::replace(drawn, false));
    });
}

/// Text on screen that a screen reader can go to. GPUI leaves out a plain
/// string: an element needs an id, and one text may be drawn more than once.
pub fn spoken(text: impl Into<SharedString>) -> Text {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let text = text.into();
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    let hash = hasher.finish();
    let nth = SPOKEN.with_borrow_mut(|seen| {
        let nth = seen.entry(hash).or_default();
        *nth += 1;
        *nth
    });
    hasher.write_u32(nth);
    Text::new(
        ElementId::NamedInteger("spoken".into(), hasher.finish()),
        text,
    )
}

/// Asks the scrolled areas around the focused control to show it. The control
/// fills in where it is.
#[derive(Action, Clone, Default, PartialEq)]
#[action(namespace = nexql_access, no_json)]
struct Reveal(Cell<Option<Bounds<Pixels>>>);

/// Controls and rows. Both are for elements with an id.
pub trait Control: StatefulInteractiveElement + ParentElement + Styled + Sized {
    /// Something to press: `Tab` reaches it, `Enter` and `Space` press it, and
    /// a screen reader says `name` and what it is. Clicking it leaves the
    /// focus where it was, so that typing goes on in the editor.
    fn control(self, role: Role, name: impl Into<SharedString>) -> Self {
        self.row(role, name)
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
    }

    /// A control that takes the focus when clicked, for lists whose arrow keys
    /// go on from there.
    fn row(self, role: Role, name: impl Into<SharedString>) -> Self {
        let color = FOCUS_COLOR.get();
        let at = Rc::new(Cell::new(None));
        let drawn = at.clone();
        self.role(role)
            .aria_label(name)
            .tab_index(0)
            .focus_visible(move |s| {
                s.shadow(vec![BoxShadow {
                    color,
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(2.),
                    inset: true,
                }])
            })
            .on_action(move |Reveal(target): &Reveal, _, cx| {
                if target.get().is_none() {
                    target.set(at.get());
                }
                cx.propagate();
            })
            .child(where_it_is(drawn))
    }

    /// For what is there for the mouse only, because the keyboard has another
    /// way: the arrow beside a row that folds it (`Left` and `Right`), or the
    /// buttons that show up on a row under the pointer (its menu).
    fn mouse_only(self) -> Self {
        self.tab_stop(false)
    }

    /// A row that opens and closes what is under it, also with `Right` and
    /// `Left`.
    fn folds(self, open: bool, toggle: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.aria_expanded(open)
            .on_key_down(move |event, window, cx| {
                let key = event.keystroke.key.as_str();
                if !event.keystroke.modifiers.modified()
                    && ((key == "right" && !open) || (key == "left" && open))
                {
                    cx.stop_propagation();
                    toggle(window, cx);
                }
            })
    }

    /// Text for a screen reader that is on screen as something else, such as
    /// a picture or several pieces.
    fn described(self, role: Role, name: impl Into<SharedString>) -> Self {
        self.role(role).aria_label(name)
    }

    /// Text that is read out when it changes, without moving the focus there.
    /// `urgent` interrupts what is being read.
    fn announced(self, text: impl Into<SharedString>, urgent: bool) -> Self {
        let live = if urgent {
            Live::Assertive
        } else {
            Live::Polite
        };
        self.role(if urgent { Role::Alert } else { Role::Status })
            .aria_label(text)
            .a11y_synthetic_children(move |tree| tree.parent_node().set_live(live))
    }
}

impl<T: StatefulInteractiveElement + ParentElement + Styled> Control for T {}

/// Takes no room. Notes where the element it is in was drawn.
fn where_it_is(at: Rc<Cell<Option<Bounds<Pixels>>>>) -> impl IntoElement {
    canvas(move |bounds, _, _| at.set(Some(bounds)), |_, (), _, _| ())
        .absolute()
        .size_full()
}

/// A scrolled area that follows the keyboard focus.
pub trait FollowsFocus: InteractiveElement + Sized {
    fn follows_focus(self, handle: &ScrollHandle) -> Self {
        let handle = handle.clone();
        self.on_action(move |Reveal(target): &Reveal, window, cx| {
            if let Some(bounds) = target.get() {
                let by = shift_into_view(bounds, handle.bounds());
                if by != point(px(0.), px(0.)) {
                    handle.set_offset(handle.offset() + by);
                    // An area around this one sees where it is now.
                    target.set(Some(Bounds {
                        origin: bounds.origin + by,
                        size: bounds.size,
                    }));
                    window.refresh();
                }
            }
            cx.propagate();
        })
    }

    /// Scrolls up and down, and follows the focus. `name` is its own among
    /// the scrolled areas on screen.
    fn scrolls(self, name: impl Into<SharedString>) -> Self
    where
        Self: StatefulInteractiveElement + Styled,
    {
        let handle = AREAS.with_borrow_mut(|areas| {
            let (handle, drawn) = areas.entry(name.into()).or_default();
            *drawn = true;
            handle.clone()
        });
        self.overflow_y_scroll()
            .track_scroll(&handle)
            .follows_focus(&handle)
    }
}

impl<T: InteractiveElement> FollowsFocus for T {}

/// How far the content has to move for `target` to be inside `view`. The start
/// of something larger than the view is what counts.
fn shift_into_view(target: Bounds<Pixels>, view: Bounds<Pixels>) -> gpui_kit::Point<Pixels> {
    let along = |start: Pixels, end: Pixels, from: Pixels, to: Pixels| {
        if start < from || end - start > to - from {
            from - start
        } else if end > to {
            to - end
        } else {
            px(0.)
        }
    };
    if view.size.width <= px(0.) || view.size.height <= px(0.) {
        return point(px(0.), px(0.));
    }
    point(
        // Rows are often wider than a narrow panel, which is no reason to
        // move it sideways.
        px(0.),
        along(target.top(), target.bottom(), view.top(), view.bottom()),
    )
}

/// Scrolls the focused control into view after a key moved the focus to it.
pub fn reveal_focus_on_keys(window: &Window, cx: &mut App) -> Subscription {
    let this = window.window_handle();
    cx.intercept_keystrokes(move |event, window, cx| {
        let moves = matches!(event.keystroke.key.as_str(), "tab" | "up" | "down");
        if !moves || window.window_handle() != this {
            return;
        }
        let before = window.focused(cx);
        window.defer(cx, move |window, cx| {
            if let Some(now) = window
                .focused(cx)
                .filter(|now| Some(now) != before.as_ref())
            {
                now.dispatch_action(&Reveal::default(), window, cx);
            }
        });
    })
}

/// How far down the scrolled area `name` is.
#[cfg(test)]
pub fn scrolled_by(name: &str) -> Pixels {
    AREAS.with_borrow(|areas| -areas[name].0.offset().y)
}

/// A line that is not on screen, for [`Control::announced`].
pub fn unseen(id: &'static str) -> gpui_kit::Stateful<gpui_kit::Div> {
    div().id(id).absolute().size_0()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::size;

    #[test]
    fn a_control_is_moved_just_into_view() {
        let at = |top: f32, height: f32| Bounds {
            origin: point(px(0.), px(top)),
            size: size(px(500.), px(height)),
        };
        let view = Bounds {
            origin: point(px(0.), px(100.)),
            size: size(px(200.), px(300.)),
        };
        let moved = |top, height| f32::from(shift_into_view(at(top, height), view).y);
        assert_eq!(moved(100., 24.), 0.);
        assert_eq!(moved(376., 24.), 0.);
        assert_eq!(moved(390., 24.), -14.);
        assert_eq!(moved(80., 24.), 20.);
        // Its start, when it does not fit.
        assert_eq!(moved(150., 900.), -50.);
        assert_eq!(f32::from(shift_into_view(at(0., 24.), view).x), 0.);
        // Not laid out yet.
        let nothing = Bounds::default();
        assert_eq!(
            shift_into_view(at(390., 24.), nothing),
            point(px(0.), px(0.))
        );
    }
}
