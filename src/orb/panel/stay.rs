//! The open card stays where it stands in its window, whatever changes
//! around it.
//!
//! A space's brief grows a line, its pull requests get another one, a list
//! gets shorter than it was scrolled: each would push the card, and the
//! answer under the pointer with it. So when a list with an open card is laid
//! out, it is moved by as much as the card would have moved (`Stay`, by where
//! the card is in it, `Spot`), in the same drawing. What the user does
//! themselves (the wheel, a press beside the card) moves it as it always did.
//! And a field they open on a card as high as the window comes into view
//! with its buttons (`comes_into_view`): the card's text gives the room.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Bounds, Context, ElementId, GlobalElementId, InspectorElementId, LayoutId, Pixels, ScrollHandle, Size, Window, canvas, point, px};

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
    /// The fields that are open on it.
    fields: HashMap<String, Field>,
    /// How much lower the card's text is for them, and how much lower it can still get. `None`: it doesn't lie yet.
    given: f32,
    left: Option<f32>,
    /// How far the list went for them besides.
    went: f32,
}

/// A field that is open on the card.
#[derive(Default)]
struct Field {
    high: f32,
    /// The last drawing had it.
    drawn: bool,
    /// How often it may still be brought into view: the card can stand elsewhere in the drawing after.
    tries: u8,
}

/// What stays free under a field that came into view.
const UNDER: f32 = 8.0;

impl Place {
    /// `list` moves by `by`, as far as it goes, and its open card with it: there it stands from now on. How far it went.
    fn goes(&mut self, list: &ScrollHandle, by: f32) -> f32 {
        let was = list.offset();
        let to = (was.y + px(by)).clamp(-list.max_offset().y, px(0.0));
        list.set_offset(point(was.x, to));
        if let Some((_, stood, scrolled)) = &mut self.at {
            (*stood, *scrolled) = (*stood + f32::from(to - was.y), f32::from(to));
        }
        f32::from(to - was.y)
    }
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

    /// How far the list went for the fields of the open card.
    #[cfg(test)]
    pub(super) fn went(&self) -> f32 {
        self.0.borrow().went
    }

    #[cfg(test)]
    pub(super) fn list_bounds(&self) -> Option<Bounds<Pixels>> {
        self.0.borrow().list.as_ref().map(|l| l.bounds())
    }

    /// How much lower than it would be the open card's text is, for the fields that are open; it can give
    /// `most` in all. (`None`: how it lies isn't known yet, and what is open comes into view after that.)
    pub(super) fn given(&self, most: Option<f32>) -> f32 {
        let mut kept = self.0.borrow_mut();
        if most.is_none() {
            kept.fields.clear();
        }
        let most = most.map(|m| m.max(0.0));
        kept.given = kept.given.min(most.unwrap_or(0.0));
        kept.left = most.map(|m| m - kept.given);
        kept.given
    }

    /// Whether some of `place`, on the open card, is out of its list's view.
    pub(super) fn cuts(&self, place: Bounds<Pixels>) -> bool {
        self.0.borrow().list.as_ref().is_some_and(|l| place.top() + px(0.5) < l.bounds().top() || place.bottom() > l.bounds().bottom() + px(0.5))
    }

    /// Field `id` of the open card is drawn at `place`: the first time, and when it grew, the card's text
    /// gets lower, and then the list goes on, until all of it is in view. Whether they did.
    fn shows(&self, id: &str, place: Bounds<Pixels>) -> bool {
        let mut kept = self.0.borrow_mut();
        let (Some(left), Some(list)) = (kept.left, kept.list.clone()) else { return false };
        let high = f32::from(place.size.height);
        let field = kept.fields.entry(id.to_string()).or_default();
        let grew = high > field.high + 0.5;
        (field.high, field.drawn, field.tries) = (high, true, if grew { 3 } else { field.tries.saturating_sub(1) });
        if field.tries == 0 {
            return false;
        }
        let view = list.bounds();
        let out = (f32::from(place.bottom() - view.bottom()) + UNDER).min(f32::from(place.top() - view.top())).max(0.0);
        if out <= 0.5 {
            kept.fields.entry(id.to_string()).and_modify(|f| f.tries = 0);
            return false;
        }
        let gives = out.min(left);
        (kept.given, kept.left) = (kept.given + gives, Some(left - gives));
        kept.went += kept.goes(&list, gives - out);
        true
    }

    /// The list goes on by a page, or back, as far as its open card is out of view there: one that is all in view stays put,
    /// with its answers. Whether it did: the card goes along only when that is told (`Still::turned_by_key`).
    pub(super) fn by_page(&self, on: bool) -> bool {
        let kept = self.0.borrow();
        let (Some(list), Some((_, stood, _))) = (&kept.list, &kept.at) else { return false };
        let (at, view) = (list.offset(), list.bounds());
        let out = if on { stood + kept.high - f32::from(view.bottom()) } else { f32::from(view.top()) - stood };
        if out <= 0.5 {
            return false;
        }
        // (Back with a little of what is above it.)
        let by = (f32::from(view.size.height) - 40.0).min(if on { out } else { out + 40.0 });
        let to = (at.y + px(if on { -by } else { by })).clamp(-list.max_offset().y, px(0.0));
        list.set_offset(point(at.x, to));
        (to - at.y).abs() > px(0.5)
    }

    /// The list goes to the first line of its open card.
    pub(super) fn to_its_top(&self) {
        let mut kept = self.0.borrow_mut();
        let Some(list) = kept.list.clone() else { return };
        if let Some((_, stood, _)) = &kept.at {
            let by = f32::from(list.bounds().origin.y) - stood;
            kept.goes(&list, by);
        }
    }
}

impl Panel {
    /// Laid over field `id`, which the user opened on the open card: it comes into view.
    pub(super) fn comes_into_view(&self, id: String, cx: &mut Context<Self>) -> AnyElement {
        let (kept, panel) = (self.kept.clone(), cx.weak_entity());
        canvas(
            move |place, _, cx| {
                if kept.shows(&id, place) {
                    cx.defer(move |cx| {
                        let _ = panel.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }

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
            // (How far the list went for the fields of another card is none of this one's business.)
            if kept.at.as_ref().map(|(had, ..)| had) != self.card.as_ref() {
                kept.went = 0.0;
            }
            // (Closed since: opened again it comes up again.)
            kept.fields.retain(|_, f| std::mem::take(&mut f.drawn));
            // (The wheel took it elsewhere since: there it stays.)
            if self.turned {
                kept.went = 0.0;
                kept.fields.values_mut().for_each(|f| f.tries = 0);
            }
            if kept.fields.is_empty() && kept.left.is_some() {
                kept.given = 0.0;
                let went = std::mem::take(&mut kept.went);
                if went != 0.0 {
                    kept.goes(&self.scroll, -went);
                }
            }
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
