//! Scrolling the text of a list's rows sideways while their gutters stay in
//! place (a split diff's sides, the merge view's panes): the list keeps the
//! view's width, and each row draws its text in [`shifted`] by what a
//! [`SideScroll`] holds.

use std::cell::OnceCell;
use std::rc::Rc;

use gpui_kit::component::scroll::{ScrollableElement as _, ScrollbarAxis};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, DispatchPhase, Div, EntityId, HitboxBehavior, Pixels, Point, ScrollEvent,
    ScrollHandle, SharedString, Window, canvas, div, point, px,
};

use crate::theme::mono_font;

/// How far the rows of a list are scrolled sideways. By default its handle
/// is one kept in the window, known once the list is drawn; the rows are
/// drawn after it.
#[derive(Clone, Default)]
pub(crate) struct SideScroll(Rc<OnceCell<ScrollHandle>>);

impl SideScroll {
    /// A scroll kept by its owner, not in the window.
    pub(crate) fn owned() -> Self {
        Self(Rc::new(OnceCell::from(ScrollHandle::new())))
    }

    /// How far the text is scrolled (zero or negative).
    pub(crate) fn shift(&self) -> Pixels {
        self.0.get().map_or(px(0.0), |handle| handle.offset().x)
    }
}

/// The longest row, laid out as the list's rows are to know how far they
/// scroll.
pub(crate) struct Ruler {
    /// As wide as a row (or the part of it that scrolls its text).
    pub(crate) room: Div,
    /// What stays in place before the text.
    pub(crate) gutter: Div,
    pub(crate) text: SharedString,
}

/// The rest of a row after its gutter, showing `text` scrolled by `shift`.
pub(crate) fn shifted(shift: Pixels, text: Div) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(text.flex().items_center().ml(shift))
}

/// A layer over a list, to be its later sibling, that hears the wheel before
/// it does: `on` gets how far it turned and says whether it used it, the
/// list then not hearing it.
pub(crate) fn hear_wheel(
    on: impl Fn(Point<Pixels>, &mut App) -> bool + 'static,
) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            window.on_mouse_event(move |e: &ScrollEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && hitbox.should_handle_scroll(window)
                    && on(e.delta.pixel_delta(window.line_height()), cx)
                {
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .size_full()
}

/// `body`, a list whose rows' text `scroll` shifts, with what scrolls it:
/// a sideways wheel, and a scrollbar while the `ruler`'s text is longer than
/// its room. `view` draws the list.
pub(crate) fn side_scroll(
    id: SharedString,
    body: AnyElement,
    ruler: Option<Ruler>,
    scroll: &SideScroll,
    view: EntityId,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let handle = scroll
        .0
        .get_or_init(|| {
            window
                .use_keyed_state(id.clone(), cx, |_, _| ScrollHandle::new())
                .read(cx)
                .clone()
        })
        .clone();
    // With no height: it only tells the handle how wide the text and its
    // room are. First, so that the rows read an offset within bounds.
    let ruler = ruler.map(|ruler| {
        ruler
            .room
            .h_0()
            .flex_none()
            .flex()
            .overflow_hidden()
            .whitespace_nowrap()
            .font_family(mono_font(cx))
            .text_xs()
            .child(ruler.gutter)
            .child(
                div()
                    .id("ruler")
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .overflow_x_scroll()
                    .track_scroll(&handle)
                    // Room for the vertical scrollbar after the text.
                    .child(div().flex_none().pl_2().pr_4().child(ruler.text)),
            )
    });
    let wheel = {
        let handle = handle.clone();
        // The list would scroll up and down for a sideways wheel.
        hear_wheel(move |delta, cx| {
            if delta.x.abs() <= delta.y.abs() {
                return false;
            }
            let at = handle.offset();
            let x = scrolled(at.x, delta.x, handle.max_offset().x);
            if x != at.x {
                handle.set_offset(point(x, at.y));
                cx.notify(view);
            }
            true
        })
    };
    div()
        .id(id)
        .relative()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .children(ruler)
        .child(body)
        .child(wheel)
        .scrollbar(&handle, ScrollbarAxis::Horizontal)
        .into_any_element()
}

/// The offset `x` (zero or negative) moved by `delta`, the text scrolling
/// over `max` at most.
fn scrolled(x: Pixels, delta: Pixels, max: Pixels) -> Pixels {
    (x + delta).max(-max).min(px(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sideways_scroll_stays_over_the_text() {
        let max = px(100.0);
        assert_eq!(scrolled(px(0.0), px(-30.0), max), px(-30.0));
        assert_eq!(scrolled(px(-90.0), px(-30.0), max), px(-100.0));
        assert_eq!(scrolled(px(-10.0), px(30.0), max), px(0.0));
        // Every line fits: nothing to scroll.
        assert_eq!(scrolled(px(0.0), px(-30.0), px(0.0)), px(0.0));
    }
}
