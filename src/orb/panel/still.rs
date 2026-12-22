//! What stood under the pointer when a button of the open card was pressed.
//!
//! The queue changes while somebody reads it: a card comes in above, a text
//! comes late, an answer given on the phone takes the card away. The press
//! aimed at one answer then lands on another. So a press counts only when
//! what it lands on stood there, still and unchanged, for `STOOD_MS` before
//! the button went down, and is still that when it comes up. The number keys
//! go by the same rule. A press that doesn't count sends nothing and says so
//! at the answer it landed on.
//!
//! Every such button carries a mark (`Still::mark`), which notes at each
//! drawing where it is and what it says. The user's own wheel moves a button
//! without making it new: they moved it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{AnyElement, Bounds, ClickEvent, Context, FontWeight, MouseDownEvent, Pixels, Point, ScrollEvent, SharedString, Stateful, anchored, canvas, deferred, div, point, px, rgb};

use super::home::settled;
use super::{AMBER, Panel, glass};
use crate::orb::look;

/// How long an answer has to stand still before a press on it counts.
pub(super) const STOOD_MS: u64 = 700;
/// How long after the user's own scroll.
const REST_MS: u64 = 200;
/// How far it may be off and still be in its place.
const OFF: f32 = 2.0;
/// How long the word about a press that didn't count stays.
const SAID: Duration = Duration::from_millis(2_600);

/// Why a press didn't count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum No {
    /// It came up only just now.
    New,
    /// It stood somewhere else a moment ago.
    Moved,
    /// It said, or meant, something else a moment ago.
    Changed,
    /// It isn't in view (a number key).
    Hidden,
}

impl No {
    pub(super) fn line(self) -> &'static str {
        match self {
            No::New => "Not sent: it had only just come up. Press again.",
            No::Moved => "Not sent: it moved just before. Press again.",
            No::Changed => "Not sent: the card had just changed. Look, then press again.",
            No::Hidden => "Not sent: this answer is out of view. Scroll to it first.",
        }
    }
}

/// What a button takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Takes {
    /// One press, once it stood still for long enough.
    Once,
    /// The same, and quick ones after it one by one (ticks).
    Each,
    /// It sends what the user typed on this card: they were at it all along,
    /// so it need not have stood for long. It still is the button that the
    /// press began on.
    Typed,
}

#[derive(Debug, Clone)]
struct Mark {
    bounds: Bounds<Pixels>,
    /// At least half of it is in view.
    shown: bool,
    what: String,
    key: Option<usize>,
    /// Since when it stands there and says this, and what was before that.
    since: Instant,
    was: No,
    /// The user's last scroll of it.
    scrolled: Option<Instant>,
    frame: u64,
}

impl Mark {
    fn stood(&self, now: Instant) -> bool {
        let for_ms = |at: Instant| now.saturating_duration_since(at).as_millis() as u64;
        for_ms(self.since) >= STOOD_MS && self.scrolled.is_none_or(|at| for_ms(at) >= REST_MS)
    }
}

/// The button went down: what stood under it, and whether for long enough.
#[derive(Debug, Default)]
struct Down {
    marks: HashMap<SharedString, (Mark, bool)>,
}

#[derive(Debug, Default)]
struct Places {
    marks: HashMap<SharedString, Mark>,
    frame: u64,
    /// How far the wheel turned since the last drawing, and before it.
    wheel: f32,
    turned: f32,
    down: Down,
    /// The last press that didn't count: on which button of which card, why, and when.
    said: Option<Said>,
    /// The button of the press before, when that one didn't count.
    refused: Option<SharedString>,
}

impl Places {
    /// A drawing begins.
    fn begin(&mut self) {
        self.frame += 1;
        self.turned = std::mem::take(&mut self.wheel);
        let last = self.frame.saturating_sub(2);
        self.marks.retain(|_, m| m.frame > last);
    }

    fn drawn(&mut self, id: SharedString, key: Option<usize>, what: String, bounds: Bounds<Pixels>, shown: bool, now: Instant) {
        let turned = self.turned;
        let mark = |since, was, scrolled| Mark { bounds, shown, what: what.clone(), key, since, was, scrolled, frame: self.frame };
        let next = match self.marks.get(&id) {
            None => mark(now, No::New, None),
            Some(had) if had.what != what => mark(now, No::Changed, None),
            Some(had) => {
                let off = |a: Pixels, b: Pixels| (f32::from(a) - f32::from(b)).abs();
                let (dx, dy) = (off(had.bounds.origin.x, bounds.origin.x), off(had.bounds.origin.y, bounds.origin.y));
                let (dw, dh) = (off(had.bounds.size.width, bounds.size.width), off(had.bounds.size.height, bounds.size.height));
                if dx <= OFF && dy <= OFF && dw <= OFF && dh <= OFF {
                    // (Measured from where it came to stand: it doesn't creep away.)
                    Mark { bounds: had.bounds, ..mark(had.since, had.was, had.scrolled) }
                } else if turned > 0.0 && dx <= OFF && dw <= OFF && dh <= OFF && dy <= turned + OFF {
                    mark(had.since, had.was, Some(now))
                } else {
                    mark(now, No::Moved, None)
                }
            }
        };
        self.marks.insert(id, next);
    }

    /// The button `id`, when the last drawing has it.
    fn there(&self, id: &SharedString) -> Option<&Mark> {
        self.marks.get(id).filter(|m| m.frame == self.frame)
    }

    fn goes_down(&mut self, at: Point<Pixels>, now: Instant) {
        self.down.marks = self.marks.iter().filter(|(_, m)| m.frame == self.frame && m.bounds.contains(&at)).map(|(id, m)| (id.clone(), (m.clone(), m.stood(now)))).collect();
    }

    /// The press on `id` ended, the `count`th of a quick series. `Err(None)`:
    /// it doesn't count, and there is nothing to say (the second half of a
    /// double click whose first did what was meant).
    fn comes_up(&mut self, id: &SharedString, count: usize, takes: Takes) -> Result<(), Option<No>> {
        let again = self.refused.take().is_some_and(|had| had == *id);
        if count > 1 && takes != Takes::Each && !again {
            return Err(None);
        }
        let no = match (self.down.marks.remove(id), self.there(id)) {
            (Some((had, stood)), Some(is)) if had.what == is.what && had.since == is.since => (!stood && takes != Takes::Typed).then_some(had.was),
            (_, Some(is)) => Some(is.was),
            _ => Some(No::Changed),
        };
        self.refused = no.map(|_| id.clone());
        no.map_or(Ok(()), |no| Err(Some(no)))
    }

    /// Number key `key` (0 for key 1): the button it presses, and whether it counts.
    fn keyed(&self, key: usize, now: Instant) -> Option<(SharedString, Result<(), No>)> {
        let (id, m) = self.marks.iter().find(|(_, m)| m.frame == self.frame && m.key == Some(key))?;
        // (First whether it stood: out of view or not, what came up only just now is nobody's answer.)
        let counts = if !m.stood(now) {
            Err(m.was)
        } else if !m.shown {
            Err(No::Hidden)
        } else {
            Ok(())
        };
        Some((id.clone(), counts))
    }
}

#[derive(Debug, Clone)]
struct Said {
    id: SharedString,
    card: Option<String>,
    no: No,
    at: Instant,
}

/// The marks of a window's open card.
#[derive(Clone, Default)]
pub(super) struct Still(Rc<RefCell<Places>>);

impl Still {
    pub(super) fn begin(&self) {
        self.0.borrow_mut().begin();
    }

    /// Laid over the button `id`, which says `what` and answers to number `key`.
    fn mark(&self, id: SharedString, key: Option<usize>, what: String) -> AnyElement {
        let places = self.0.clone();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let seen = bounds.intersect(&window.content_mask().bounds);
                let shown = seen.size.width > px(0.0) && seen.size.height * 2.0 >= bounds.size.height;
                places.borrow_mut().drawn(id, key, what, bounds, shown, Instant::now());
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }

    /// Sees every press and every turn of the wheel in the window first.
    pub(super) fn watch(&self) -> AnyElement {
        let places = self.0.clone();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let (down, wheel) = (places.clone(), places);
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, _, _| {
                    if phase.capture() {
                        down.borrow_mut().goes_down(ev.position, Instant::now());
                    }
                });
                window.on_mouse_event(move |ev: &ScrollEvent, phase, window, _| {
                    if phase.capture() {
                        wheel.borrow_mut().wheel += f32::from(ev.delta.pixel_delta(window.line_height()).y).abs();
                    }
                });
            },
        )
        .absolute()
        .size_0()
        .into_any_element()
    }

    /// The word about a press that didn't count, at the button it landed on.
    /// It takes no press itself, and goes with its card (`open`: the one that shows).
    pub(super) fn said(&self, open: Option<&str>) -> Option<AnyElement> {
        let places = self.0.borrow();
        let Said { id, no, .. } = places.said.as_ref().filter(|s| s.at.elapsed() < SAID && s.card.as_deref() == open)?;
        let b = places.marks.get(id)?.bounds;
        let g = glass();
        let ring = anchored().position(b.origin).child(div().w(b.size.width).h(b.size.height).rounded(px(12.0)).border_2().border_color(rgb(AMBER)));
        let word = anchored().anchor(gpui::Anchor::BottomLeft).position(point(b.origin.x, b.origin.y - px(4.0))).snap_to_window_with_margin(px(8.0)).child(
            div()
                .debug_selector(|| "not-sent".into())
                .max_w(px(340.0))
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(10.0))
                .bg(g.pill)
                .map(look::edged)
                .shadow_md()
                .text_color(g.pill_text)
                .text_size(px(13.0))
                .line_height(px(17.0))
                .font_weight(FontWeight::SEMIBOLD)
                .child(no.line()),
        );
        Some(div().absolute().size_0().when(*no != No::Hidden, |el| el.child(deferred(ring).with_priority(2))).child(deferred(word).with_priority(3)).into_any_element())
    }

    /// The last thing said of a press that didn't count.
    #[cfg(test)]
    pub(super) fn told(&self) -> Option<No> {
        self.0.borrow().said.as_ref().filter(|s| s.at.elapsed() < SAID).map(|s| s.no)
    }
}

impl Panel {
    /// `el`, a button of the open card that answers it, sends something or
    /// puts it away: a press does `then` only when it counts (`still`).
    pub(super) fn stands(&self, el: Stateful<gpui::Div>, id: impl Into<SharedString>, key: Option<usize>, what: impl Into<String>, cx: &mut Context<Self>, then: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> Stateful<gpui::Div> {
        self.stands_for(Takes::Once, el, id, key, what, cx, then)
    }

    /// As `stands`, for a button that sends what was typed on the card.
    pub(super) fn sends_words(&self, el: Stateful<gpui::Div>, id: impl Into<SharedString>, cx: &mut Context<Self>, then: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> Stateful<gpui::Div> {
        self.stands_for(Takes::Typed, el, id, None, "", cx, then)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn stands_for(&self, takes: Takes, el: Stateful<gpui::Div>, id: impl Into<SharedString>, key: Option<usize>, what: impl Into<String>, cx: &mut Context<Self>, then: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> Stateful<gpui::Div> {
        let id = id.into();
        // It says its words under what the card asks: under another question the same "Yes" is another answer.
        let what = format!("{}\u{1d}{}", what.into(), self.shown_face.as_ref().map_or("", |(face, _)| face.as_str()));
        el.relative().child(self.still.mark(id.clone(), key, what)).on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
            if this.counts(&id, ev, takes, cx) {
                then(this, cx)
            }
        }))
    }

    /// Whether click `ev` on the open card's button `id` counts; says so when it doesn't.
    fn counts(&mut self, id: &SharedString, ev: &ClickEvent, takes: Takes, cx: &mut Context<Self>) -> bool {
        let counts = self.still.0.borrow_mut().comes_up(id, ev.click_count(), takes);
        let counts = counts.and_then(|()| if self.fresh() && takes != Takes::Typed { Err(Some(No::Changed)) } else { Ok(()) });
        match counts {
            Err(Some(no)) => self.not_sent(id, no, cx),
            Ok(()) => self.still.0.borrow_mut().said = None,
            Err(None) => {}
        }
        counts.is_ok()
    }

    /// Whether a button of the open card answers to number key `key`.
    pub(super) fn has_key(&self, key: usize) -> bool {
        let p = self.still.0.borrow();
        p.marks.values().any(|m| m.frame == p.frame && m.key == Some(key))
    }

    /// Whether number key `key` counts for the open card: `None` when no
    /// button of it answers to that number.
    pub(super) fn key_counts(&mut self, key: usize, cx: &mut Context<Self>) -> Option<bool> {
        let (id, counts) = self.still.0.borrow().keyed(key, Instant::now())?;
        let counts = match counts {
            // (As before, a key answers a card longer than the window too.)
            Err(No::Hidden) if look::before() => Ok(()),
            other => other,
        };
        let counts = counts.and_then(|()| if self.fresh() { Err(No::Changed) } else { Ok(()) });
        match counts {
            Err(no) => self.not_sent(&id, no, cx),
            Ok(()) => self.still.0.borrow_mut().said = None,
        }
        Some(counts.is_ok())
    }

    /// A press on `id` sent nothing: said there, for a moment.
    pub(super) fn not_sent(&mut self, id: &SharedString, no: No, cx: &mut Context<Self>) {
        {
            let mut p = self.still.0.borrow_mut();
            p.said = Some(Said { id: id.clone(), card: self.shown_open.clone(), no, at: Instant::now() });
            p.refused = Some(id.clone());
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAID + Duration::from_millis(20)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    /// The open card has offered what it shows for too short a time.
    pub(super) fn fresh(&self) -> bool {
        self.shown_face.as_ref().is_some_and(|(_, since)| !settled(since.elapsed().as_millis() as u64))
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    /// A window with buttons at given heights, drawn at given times.
    struct Drawn {
        p: Places,
        start: Instant,
    }

    impl Drawn {
        fn new() -> Self {
            Drawn { p: Places::default(), start: Instant::now() }
        }

        fn at(&self, ms: u64) -> Instant {
            self.start + Duration::from_millis(ms)
        }

        fn draw(&mut self, ms: u64, buttons: &[(&str, &str, f32)]) {
            self.p.begin();
            for (i, (id, what, y)) in buttons.iter().enumerate() {
                let b = Bounds::new(point(px(10.0), px(*y)), size(px(300.0), px(38.0)));
                self.p.drawn(id.to_string().into(), Some(i), what.to_string(), b, *y < 600.0, self.start + Duration::from_millis(ms));
            }
        }

        fn down(&mut self, ms: u64, y: f32) {
            self.p.goes_down(point(px(50.0), px(y)), self.at(ms));
        }

        fn up(&mut self, id: &str, count: usize) -> Result<(), Option<No>> {
            self.p.comes_up(&id.to_string().into(), count, Takes::Once)
        }
    }

    const YES: (&str, &str, f32) = ("yes", "Yes", 100.0);
    const NO: (&str, &str, f32) = ("no", "No", 145.0);

    #[test]
    fn a_press_counts_once_its_answer_stood_still_for_long_enough() {
        let mut d = Drawn::new();
        d.draw(0, &[YES, NO]);
        d.down(STOOD_MS - 1, 120.0);
        assert_eq!(d.up("yes", 1), Err(Some(No::New)));
        // A calm second one goes in, and so does a quick one, once it is time: the first did nothing.
        d.down(STOOD_MS, 120.0);
        assert_eq!(d.up("yes", 2), Ok(()));
        // The second half of a double click whose first went in: nothing, and nothing to say.
        d.down(STOOD_MS + 120, 120.0);
        assert_eq!(d.up("yes", 2), Err(None));
    }

    #[test]
    fn what_moved_or_changed_begins_anew() {
        for (now, no) in [(("yes", "Yes", 160.0), No::Moved), (("yes", "Yes, delete them", 100.0), No::Changed)] {
            let mut d = Drawn::new();
            d.draw(0, &[YES]);
            d.draw(5_000, &[now]);
            d.down(5_300, now.2 + 10.0);
            assert_eq!(d.up("yes", 1), Err(Some(no)));
            d.down(5_700, now.2 + 10.0);
            assert_eq!(d.up("yes", 1), Ok(()));
        }
        // A hair's breadth isn't a move, but many of them are.
        let mut d = Drawn::new();
        for (i, y) in [100.0, 101.0, 102.0].into_iter().enumerate() {
            d.draw(i as u64, &[("yes", "Yes", y)]);
        }
        d.down(1_000, 110.0);
        assert_eq!(d.up("yes", 1), Ok(()));
        d.draw(1_001, &[("yes", "Yes", 103.0)]);
        d.down(1_100, 110.0);
        assert_eq!(d.up("yes", 1), Err(Some(No::Moved)));
    }

    /// The button went down on one thing and comes up on another.
    #[test]
    fn a_press_under_which_something_changed_does_nothing() {
        for (then, no) in [(("yes", "Yes", 160.0), No::Moved), (("yes", "Merge anyway", 100.0), No::Changed)] {
            let mut d = Drawn::new();
            d.draw(0, &[YES]);
            d.down(2_000, 120.0);
            d.draw(2_050, &[then]);
            assert_eq!(d.up("yes", 1), Err(Some(no)));
        }
        // It went away and came back in between.
        let mut d = Drawn::new();
        d.draw(0, &[YES]);
        d.down(2_000, 120.0);
        d.draw(2_020, &[]);
        d.draw(2_040, &[YES]);
        assert_eq!(d.up("yes", 1), Err(Some(No::New)));
        // Down on one, up on the other: never the other.
        d.draw(2_060, &[YES, NO]);
        d.down(4_000, 120.0);
        assert!(d.up("no", 1).is_err());
    }

    #[test]
    fn the_users_own_scroll_doesnt_make_an_answer_new() {
        let mut d = Drawn::new();
        d.draw(0, &[YES]);
        d.p.wheel += 60.0;
        d.draw(3_000, &[("yes", "Yes", 40.0)]);
        d.down(3_000 + REST_MS - 1, 50.0);
        assert!(d.up("yes", 1).is_err(), "it was still moving");
        d.down(3_000 + REST_MS, 50.0);
        assert_eq!(d.up("yes", 1), Ok(()));
        // Further than the wheel turned: something else moved it.
        d.p.wheel += 10.0;
        d.draw(4_000, &[("yes", "Yes", 140.0)]);
        d.down(4_300, 150.0);
        assert_eq!(d.up("yes", 1), Err(Some(No::Moved)));
        // The wheel turned at the last drawing, not at this one.
        d.p.wheel += 60.0;
        d.draw(6_000, &[("yes", "Yes", 100.0)]);
        d.draw(6_100, &[("yes", "Yes", 60.0)]);
        d.down(6_400, 70.0);
        assert_eq!(d.up("yes", 1), Err(Some(No::Moved)));
    }

    #[test]
    fn a_number_key_goes_by_the_same_rule() {
        let mut d = Drawn::new();
        d.draw(0, &[YES, ("far", "Far", 900.0)]);
        let key = |d: &Drawn, n, ms| d.p.keyed(n, d.at(ms)).map(|(id, r)| (id.to_string(), r));
        assert_eq!(key(&d, 0, 300), Some(("yes".into(), Err(No::New))));
        assert_eq!(key(&d, 0, STOOD_MS), Some(("yes".into(), Ok(()))));
        assert_eq!(key(&d, 1, 5_000), Some(("far".into(), Err(No::Hidden))));
        assert_eq!(key(&d, 2, 5_000), None, "no answer has that number: it is typed");
        // Another card's answer in its place.
        d.draw(5_000, &[("other", "Delete it", 100.0)]);
        assert_eq!(key(&d, 0, 5_400), Some(("other".into(), Err(No::New))));
    }
}
