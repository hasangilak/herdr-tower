//! The open card stays where it stands in its window, whatever changes
//! around it.
//!
//! A space's brief grows a line, its pull requests get another one, a list
//! gets shorter than it was scrolled: each would push the card, and the
//! answer under the pointer with it. So when a list with an open card is laid
//! out, it is moved by as much as the card would have moved (`Stay`, by where
//! the card is in it, `Spot`), in the same drawing. What the user does
//! themselves (the wheel, a press beside the card) moves it as it always did.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Bounds, Context, ElementId, GlobalElementId, InspectorElementId, LayoutId, Pixels, ScrollHandle, Size, Window, point, px};

use super::Panel;
use super::held::AWAY;

/// Where the open card of a window stands, and which card it is.
#[derive(Clone, Default)]
pub(super) struct Kept(Rc<RefCell<Place>>);

#[derive(Default)]
struct Place {
    /// The card, where it stands, and how far its list was scrolled.
    at: Option<(String, f32, f32)>,
    /// How high it is.
    high: f32,
    /// The card in the layout of this drawing.
    spot: Option<LayoutId>,
    /// The most its list had of the window at this size. (A reply under it lies over the list for a while.)
    view: f32,
    window: Size<Pixels>,
    list: Option<ScrollHandle>,
}

/// The open card.
pub(super) struct Spot {
    child: AnyElement,
    kept: Kept,
}

/// The list it is in.
pub(super) struct Stay {
    child: AnyElement,
    kept: Kept,
    /// Which card is open. `None`: none.
    card: Option<String>,
    /// The user just pressed something beside it, or nobody is there.
    free: bool,
    /// "Resolve …?" is open above it: that box stays instead, unless the pointer is on the card.
    asks: bool,
    /// The wheel turned.
    turned: bool,
    scroll: ScrollHandle,
}

impl Kept {
    /// How high the open card was in the last drawing.
    pub(super) fn high(&self) -> f32 {
        self.0.borrow().high
    }

    /// How much of the window its list has, 0 before the first drawing.
    pub(super) fn view(&self) -> f32 {
        self.0.borrow().view
    }

    /// The list goes on by a page, or back.
    pub(super) fn by_page(&self, on: bool) {
        if let Some(list) = &self.0.borrow().list {
            let (at, page) = (list.offset(), list.bounds().size.height - px(40.0));
            let to = if on { (at.y - page).max(-list.max_offset().y) } else { (at.y + page).min(px(0.0)) };
            list.set_offset(point(at.x, to));
        }
    }

    /// The list goes to the first line of its open card.
    pub(super) fn to_its_top(&self) {
        let kept = self.0.borrow();
        if let (Some((_, stood, _)), Some(list)) = (&kept.at, &kept.list) {
            let at = list.offset();
            list.set_offset(point(at.x, (at.y + list.bounds().origin.y - px(*stood)).min(px(0.0))));
        }
    }
}

impl Panel {
    pub(super) fn spot(&self, card: AnyElement) -> AnyElement {
        Spot { child: card, kept: self.kept.clone() }.into_any_element()
    }

    /// `list`, scrolled by `scroll`, around the open card.
    pub(super) fn stays(&self, list: impl IntoElement, scroll: &ScrollHandle, cx: &mut Context<Self>) -> Stay {
        let scope = &self.tower.read(cx).nav.scope;
        Stay {
            child: list.into_any_element(),
            kept: self.kept.clone(),
            card: self.in_place().map(|id| format!("{scope:?}|{id}")),
            // (At "Resolve …?" the user is at that box: it stays, and the card under it gives way. The other
            // way round, the tower's "no" would push "Close anyway" up to where they have just pressed.)
            free: self.still.acts() || !self.still.touched(AWAY),
            asks: scope.space().is_some_and(|s| self.resolving(s)),
            turned: self.still.turned(),
            scroll: scroll.clone(),
        }
    }
}

impl IntoElement for Spot {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Spot {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let id = self.child.request_layout(window, cx);
        self.kept.0.borrow_mut().spot = Some(id);
        (id, ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        self.child.prepaint(window, cx);
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        self.child.paint(window, cx);
    }
}

impl IntoElement for Stay {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Stay {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        self.kept.0.borrow_mut().spot = None;
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        {
            let mut kept = self.kept.0.borrow_mut();
            let now = window.viewport_size();
            if kept.window != now {
                (kept.window, kept.view) = (now, 0.0);
            }
            kept.view = kept.view.max(f32::from(self.scroll.bounds().size.height));
            kept.list = Some(self.scroll.clone());
        }
        let by = self.off(window);
        window.with_element_offset(point(px(0.0), px(by)), |window| self.child.prepaint(window, cx));
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        self.child.paint(window, cx);
    }
}

impl Stay {
    /// How far the list has to go for its open card to stand where it stood.
    fn off(&self, window: &mut Window) -> f32 {
        let mut kept = self.kept.0.borrow_mut();
        let (Some(spot), Some(card)) = (kept.spot, &self.card) else {
            kept.at = None;
            return 0.0;
        };
        let place = window.layout_bounds(spot);
        let (y, top) = (f32::from(place.origin.y), f32::from(self.scroll.bounds().origin.y));
        kept.high = f32::from(place.size.height);
        let now = self.scroll.offset();
        let pointer = f32::from(window.mouse_position().y);
        let at_card = kept.at.as_ref().is_some_and(|(_, stood, _)| (*stood..=stood + kept.high).contains(&pointer));
        let free = self.free || self.asks && !at_card;
        let stood = match &kept.at {
            // (The wheel takes it along by as much as it turned.)
            Some((had, stood, scrolled)) if had == card && !free => stood + if self.turned { f32::from(now.y) - scrolled } else { 0.0 },
            // The next card, after one that was longer than the window: from its first line.
            Some((had, ..)) if had != card => y.max(top),
            _ => y,
        };
        let by = stood - y;
        let by = if by.abs() < 0.3 { 0.0 } else { by };
        // As far as it goes the list is scrolled by it, so the wheel goes on from there.
        let to = (now.y + px(by)).clamp(-self.scroll.max_offset().y, px(0.0));
        // Never up past what the list can be scrolled: what is above the card would be out of reach.
        let by = by.max(f32::from(to - now.y).min(0.0));
        let stood = y + by;
        if by != 0.0 {
            self.scroll.set_offset(point(now.x, to));
        }
        kept.at = Some((card.clone(), stood, f32::from(to)));
        by
    }
}
