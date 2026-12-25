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
//! without making it new: they moved it. A press that finds no answer where
//! one stood a moment ago says so too.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{AnyElement, Bounds, ClickEvent, Context, FontWeight, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollEvent, SharedString, Stateful, WeakEntity, anchored, canvas, deferred, div, point, px};
use serde_json::{Value, json};

use super::held::AWAY;
use super::home::settled;
use super::{AMBER, Panel, glass};
use crate::orb::look::{self, rgb};
use crate::orb::model::Kind;

/// How long an answer has to stand still before a press on it counts.
pub(super) const STOOD_MS: u64 = 700;
/// How pale it is until then: seen to wait, and read from its first moment
/// (at 0.6 its words had a contrast of 2.7 at night; 4.5 is what small text needs).
const WAITS: f32 = 0.8;
/// How long after the user's own scroll.
const REST_MS: u64 = 200;
/// How far it may be off and still be in its place.
const OFF: f32 = 2.0;
/// How long after an answer went from its place a press there was meant for it.
const AIMED: Duration = Duration::from_millis(600);
/// How long after the user's own act what moves is taken for its doing.
const ACTS: Duration = Duration::from_millis(400);
/// How far the pointer may go between down and up and still have meant the button.
const SLIP: f32 = 12.0;
/// How long whoever touches the window again has to see that other answers
/// stand there by now: until then a press shows them, and does nothing else.
const SEEN: Duration = Duration::from_secs(3);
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
    /// There is no answer any more where one stood a moment ago.
    Gone,
    /// It can't be taken back, and what it answers wasn't on screen to its end (`words`).
    Unread,
}

impl No {
    pub(super) fn line(self) -> &'static str {
        match self {
            No::New => "Not sent: it had only just come up. Press again.",
            No::Moved => "Not sent: it moved just before. Press again.",
            No::Changed => "Not sent: the card had just changed. Look, then press again.",
            No::Hidden => "Not sent: this answer is out of view. Scroll to it first.",
            No::Unread => "Not sent: read it to the end first.",
            No::Gone => "Not sent: this answer had just gone from here. Look, then press again.",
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
    /// The first click of a series only, whatever became of it (a merge):
    /// the second half of a double click never merges.
    First,
    /// As `First`, for a merge's step that merges nothing yet: it asks once more, goes back, or stops.
    Asks,
    /// As `Once`, for a button beside the card: what the card asks is none of its business.
    Beside,
    /// As `Once`, for one that answers nothing: it puts the card away, or shows more of it.
    Away,
    /// It sends what the user typed on this card: they were at it all along,
    /// so it need not have stood for long. It still is the button that the
    /// press began on.
    Typed,
    /// As `Typed`, for why a card is put on hold: that answers nothing.
    Reason,
}

impl Takes {
    fn typed(self) -> bool {
        matches!(self, Takes::Typed | Takes::Reason)
    }
}

/// A button is measured inside its border, and may have moved by `OFF` since: a press on its edge is one on it.
const EDGE: f32 = 1.0 + OFF;

#[derive(Debug, Clone)]
struct Mark {
    bounds: Bounds<Pixels>,
    /// How far the lists it is in were scrolled.
    offset: f32,
    /// At least half of it is in view.
    shown: bool,
    what: String,
    key: Option<usize>,
    /// It gives the card's answer (`Panel::gives_answer`).
    answers: bool,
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
    /// When.
    when: Option<Instant>,
    at: Option<Point<Pixels>>,
    /// Nothing did, but an answer had a moment before.
    missed: bool,
}

#[derive(Debug, Default)]
struct Places {
    marks: HashMap<SharedString, Mark>,
    frame: u64,
    /// The wheel turned since the last drawing, and before it.
    wheel: bool,
    turned: bool,
    /// Where an answer stood until a moment ago.
    left: Vec<(Bounds<Pixels>, Instant)>,
    /// The last time somebody moved the pointer here, turned the wheel or pressed anything.
    touched: Option<Instant>,
    /// When somebody came back to it, after a while with nobody (`AWAY`).
    came: Option<Instant>,
    /// The user's last press beside the open card's buttons: what moves
    /// right after moves by their own hand.
    acted: Option<Instant>,
    /// An answer changed, or moved, in this drawing: it isn't drawn as one that waits yet.
    stirred: bool,
    /// When the next answer has stood long enough: drawn again then.
    wakes: Option<Instant>,
    /// The last press that counted: what goes after it went by the user's own hand.
    went: Option<Instant>,
    /// How long what it landed on had stood there, for the tower (`signed`).
    stood: Option<(Instant, u64)>,
    down: Down,
    /// The last press that didn't count: on which button of which card, why, and when.
    said: Option<Said>,
    /// The button of the press before, when that one didn't count.
    refused: Option<SharedString>,
}

impl Places {
    /// Somebody is at the window.
    fn touch(&mut self, now: Instant) {
        if self.touched.is_none_or(|at| now.saturating_duration_since(at) >= AWAY) {
            self.came = Some(now);
        }
        self.touched = Some(now);
    }

    /// A drawing begins.
    fn begin(&mut self, now: Instant) {
        self.frame += 1;
        self.turned = std::mem::take(&mut self.wheel);
        let last = self.frame.saturating_sub(2);
        self.left.retain(|(_, at)| now.saturating_duration_since(*at) < AIMED);
        let left = &mut self.left;
        self.marks.retain(|_, m| {
            if m.frame <= last {
                left.push((m.bounds, now));
            }
            m.frame > last
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn drawn(&mut self, id: SharedString, key: Option<usize>, answers: bool, what: String, bounds: Bounds<Pixels>, offset: f32, shown: bool, now: Instant) {
        let turned = self.turned;
        let since_when = self.marks.get(&id).map(|m| m.since);
        let mark = |since, was, scrolled| Mark { bounds, offset, shown, what: what.clone(), key, answers, since, was, scrolled, frame: self.frame };
        let next = match self.marks.get(&id) {
            None => mark(now, No::New, None),
            Some(had) if had.what != what => mark(now, No::Changed, None),
            Some(had) => {
                let off = |a: Pixels, b: Pixels| (f32::from(a) - f32::from(b)).abs();
                let (dx, dy) = (off(had.bounds.origin.x, bounds.origin.x), off(had.bounds.origin.y, bounds.origin.y));
                let (dw, dh) = (off(had.bounds.size.width, bounds.size.width), off(had.bounds.size.height, bounds.size.height));
                if dx <= OFF && dy <= OFF && dw <= OFF && dh <= OFF {
                    // (Measured from where it came to stand: it doesn't creep away.)
                    Mark { bounds: had.bounds, offset: had.offset, ..mark(had.since, had.was, had.scrolled) }
                } else if turned && dx <= OFF && dw <= OFF && dh <= OFF && (f32::from(bounds.origin.y - had.bounds.origin.y) - (offset - had.offset)).abs() <= OFF {
                    // (Just as far as its list was scrolled: nothing pushed it on the way.)
                    mark(had.since, had.was, Some(now))
                } else {
                    self.left.push((had.bounds, now));
                    mark(now, No::Moved, None)
                }
            }
        };
        // (One that is new was drawn paler already: `young`.)
        self.stirred |= since_when.is_some_and(|had| had != next.since);
        self.marks.insert(id, next);
    }

    /// The button `id`, when the last drawing has it.
    fn there(&self, id: &SharedString) -> Option<&Mark> {
        self.marks.get(id).filter(|m| m.frame == self.frame)
    }

    fn goes_down(&mut self, at: Point<Pixels>, now: Instant) {
        let marks: HashMap<_, _> = self.marks.iter().filter(|(_, m)| m.frame == self.frame && m.bounds.dilate(px(EDGE)).contains(&at)).map(|(id, m)| (id.clone(), (m.clone(), m.stood(now)))).collect();
        // (Another press right behind one that counted: "not sent" would be taken for that one's.)
        let own = self.went.is_some_and(|at| now.saturating_duration_since(at) < 2 * AIMED);
        let missed = marks.is_empty() && !own && self.left.iter().any(|(b, gone)| b.contains(&at) && now.saturating_duration_since(*gone) < AIMED);
        self.down = Down { marks, when: Some(now), at: Some(at), missed };
    }

    /// The button came up at `at`, and whatever is there has had its click:
    /// whether the press was meant for an answer that is gone.
    fn missed(&mut self, at: Point<Pixels>) -> bool {
        let down = std::mem::take(&mut self.down);
        let slip = |a: Pixels, b: Pixels| (f32::from(a) - f32::from(b)).abs();
        down.at.is_some_and(|d| slip(d.x, at.x) <= SLIP && slip(d.y, at.y) <= SLIP)
            && (down.missed || down.marks.iter().any(|(id, (had, _))| self.there(id).is_none_or(|is| is.since != had.since && !is.bounds.contains(&at))))
    }

    /// The press on `id` ended, the `count`th of a quick series. `Err(None)`:
    /// it doesn't count, and there is nothing to say (the second half of a
    /// double click whose first did what was meant).
    fn comes_up(&mut self, id: &SharedString, count: usize, takes: Takes) -> Result<(), Option<No>> {
        let again = self.refused.take().is_some_and(|had| had == *id);
        self.stood = None;
        let down = self.down.marks.remove(id);
        if count > 1 && takes != Takes::Each && (!again || matches!(takes, Takes::First | Takes::Asks)) {
            return Err(None);
        }
        let no = match (down, self.there(id)) {
            (Some((had, stood)), Some(is)) if had.what == is.what && had.since == is.since => (!stood && !takes.typed()).then_some(had.was),
            (_, Some(is)) => Some(is.was),
            _ => Some(No::Changed),
        };
        self.refused = no.map(|_| id.clone());
        if no.is_none() {
            let now = Instant::now();
            self.went = Some(now);
            // (Typed words are never too soon: the tower is told nothing of how long their button was there.)
            let since = self.there(id).map(|m| m.since).filter(|_| !takes.typed() && takes != Takes::Beside);
            self.stood = since.zip(self.down.when).map(|(since, down)| (now, down.saturating_duration_since(since).as_millis() as u64));
        }
        no.map_or(Ok(()), |no| Err(Some(no)))
    }

    /// The press on `id` came by Space or Enter, where Tab had gone: by the
    /// rule of the number keys, for no pointer was on it.
    fn typed_on(&mut self, id: &SharedString, takes: Takes, now: Instant) -> Result<(), Option<No>> {
        (self.stood, self.refused) = (None, None);
        let no = match self.there(id) {
            None => Some(No::Changed),
            Some(m) if !takes.typed() && !m.stood(now) => Some(m.was),
            Some(m) => (!takes.typed() && !m.shown).then_some(No::Hidden),
        };
        if no.is_none() {
            self.went = Some(now);
            if !takes.typed() && takes != Takes::Beside {
                self.key_goes(id, now);
            }
        }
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

    /// It counts: how long that button had stood there.
    fn key_goes(&mut self, id: &SharedString, now: Instant) {
        self.stood = self.there(id).map(|m| (now, now.saturating_duration_since(m.since).as_millis() as u64));
    }
}

#[derive(Debug, Clone)]
struct Said {
    /// At which button, and of which card; or where nothing is any more.
    place: Place,
    no: No,
    at: Instant,
}

#[derive(Debug, Clone)]
enum Place {
    Button(SharedString, Option<String>),
    Spot(Point<Pixels>),
}

/// The marks of a window's open card.
#[derive(Clone, Default)]
pub(super) struct Still(Rc<RefCell<Places>>);

impl Still {
    /// As if `by` more had gone by: a test's clock.
    #[cfg(test)]
    pub(super) fn age(&self, by: Duration) {
        let mut p = self.0.borrow_mut();
        let old = |at: &mut Instant| *at = at.checked_sub(by).unwrap();
        for m in p.marks.values_mut() {
            old(&mut m.since);
            m.scrolled.as_mut().map(old);
        }
        p.left.iter_mut().for_each(|(_, at)| old(at));
        let p = &mut *p;
        [&mut p.touched, &mut p.came, &mut p.acted, &mut p.wakes, &mut p.went, &mut p.down.when].into_iter().flatten().for_each(old);
        p.said.iter_mut().for_each(|s| old(&mut s.at));
        p.stood.iter_mut().for_each(|(at, _)| old(at));
    }

    /// Somebody is at the window.
    pub(super) fn touch(&self) {
        self.0.borrow_mut().touch(Instant::now());
    }

    /// Whether somebody was, in the last `within`.
    pub(super) fn touched(&self, within: Duration) -> bool {
        self.0.borrow().touched.is_some_and(|at| at.elapsed() < within)
    }

    /// Other answers came at `at`, with nobody at the window: whether whoever
    /// sat there silently, and touches it now, has yet to see that. (Somebody
    /// who comes much later never read the ones before.)
    pub(super) fn unseen(&self, at: Instant) -> bool {
        match self.0.borrow().came.filter(|came| *came >= at) {
            None => at.elapsed() < AWAY,
            Some(came) => came.duration_since(at) < AWAY && came.elapsed() < SEEN,
        }
    }

    /// A key of the user's took them somewhere: what moves now moves by their hand.
    pub(super) fn act(&self) {
        let now = Instant::now();
        let mut p = self.0.borrow_mut();
        p.acted = Some(now);
        p.touch(now);
    }

    /// The list goes to what Tab went to, in this very drawing: as if by the wheel.
    pub(super) fn turns(&self) {
        let mut p = self.0.borrow_mut();
        p.turned = true;
        p.touch(Instant::now());
    }

    /// The list went on by a key, between two drawings: the next one takes it as the wheel's.
    pub(super) fn turned_by_key(&self) {
        let mut p = self.0.borrow_mut();
        p.wheel = true;
        p.touch(Instant::now());
    }

    /// The user moves the view themselves just now.
    pub(super) fn acts(&self) -> bool {
        self.0.borrow().acted.is_some_and(|at| at.elapsed() < ACTS)
    }

    /// The wheel turned since the drawing before.
    pub(super) fn turned(&self) -> bool {
        self.0.borrow().turned
    }

    pub(super) fn begin(&self) {
        self.0.borrow_mut().begin(Instant::now());
    }

    /// Which drawing the one that shows is.
    pub(super) fn frame(&self) -> u64 {
        self.0.borrow().frame
    }

    /// Another view shows: nobody aims at the answers of the one before.
    pub(super) fn elsewhere(&self) {
        let mut p = self.0.borrow_mut();
        p.marks.clear();
        p.left.clear();
    }

    /// Laid over the button `id`, which says `what` and answers to number `key`. `answers`: it gives the card's answer.
    fn mark(&self, id: SharedString, key: Option<usize>, answers: bool, what: String) -> AnyElement {
        let places = self.0.clone();
        canvas(
            |_, window, _| f32::from(window.element_offset().y),
            move |bounds, offset, window, _| {
                let seen = bounds.intersect(&window.content_mask().bounds);
                let shown = seen.size.width > px(0.0) && seen.size.height * 2.0 >= bounds.size.height;
                places.borrow_mut().drawn(id, key, answers, what, bounds, offset, shown, Instant::now());
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }

    /// Sees every press and every turn of the wheel in the window first, and
    /// the end of a press last, once whatever is there has had its click.
    pub(super) fn watch(&self, panel: WeakEntity<Panel>) -> AnyElement {
        let places = self.0.clone();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let (down, wheel, up, moved) = (places.clone(), places.clone(), places.clone(), places);
                window.on_mouse_event(move |_: &MouseMoveEvent, phase, _, _| {
                    if phase.capture() {
                        moved.borrow_mut().touch(Instant::now());
                    }
                });
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, _, _| {
                    if phase.capture() {
                        let mut down = down.borrow_mut();
                        down.touch(Instant::now());
                        down.goes_down(ev.position, Instant::now());
                        if down.down.marks.is_empty() {
                            down.acted = Some(Instant::now());
                        }
                    }
                });
                window.on_mouse_event(move |_: &ScrollEvent, phase, _, _| {
                    if phase.capture() {
                        let mut wheel = wheel.borrow_mut();
                        wheel.wheel = true;
                        wheel.touch(Instant::now());
                    }
                });
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                    if phase.bubble() && up.borrow_mut().missed(ev.position) {
                        let _ = panel.update(cx, |this, cx| this.says_no(Place::Spot(ev.position), No::Gone, cx));
                    }
                });
            },
        )
        .absolute()
        .size_0()
        .into_any_element()
    }

    /// Button `id` takes no press yet: it is drawn paler until it does.
    fn young(&self, id: &SharedString) -> bool {
        self.0.borrow().marks.get(id).is_none_or(|m| (m.since.elapsed().as_millis() as u64) < STOOD_MS)
    }

    /// Painted after the buttons: the window is drawn again once they take a
    /// press, and at once when one of them has just moved.
    pub(super) fn wakes(&self, panel: WeakEntity<Panel>) -> AnyElement {
        let places = self.0.clone();
        canvas(
            |_, _, _| {},
            move |_, _, window, cx| {
                let mut p = places.borrow_mut();
                if std::mem::take(&mut p.stirred) {
                    let panel = panel.clone();
                    window.on_next_frame(move |_, cx| {
                        let _ = panel.update(cx, |_, cx| cx.notify());
                    });
                }
                let (now, stood) = (Instant::now(), Duration::from_millis(STOOD_MS + 5));
                let next = p.marks.values().filter(|m| m.frame == p.frame).map(|m| m.since + stood).filter(|at| *at > now).min();
                let Some(at) = next.filter(|at| p.wakes.is_none_or(|w| w <= now || w > *at)) else { return };
                p.wakes = Some(at);
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(at - now).await;
                    let _ = panel.update(cx, |_, cx| cx.notify());
                })
                .detach();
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
        let Said { place, no, .. } = places.said.as_ref().filter(|s| s.at.elapsed() < SAID)?;
        let last = places.marks.values().map(|m| m.frame).max();
        let answers = || places.marks.iter().filter(|(id, m)| Some(m.frame) == last && ["answer-", "act-", "merge-", "pick-"].iter().any(|p| id.starts_with(p))).map(|(_, m)| m.bounds);
        let (b, there) = match place {
            Place::Button(_, card) if card.as_deref() != open => return None,
            Place::Button(id, _) => match places.marks.get(id).filter(|m| *no != No::Changed || Some(m.frame) == last) {
                Some(m) => (m.bounds, true),
                // What was pressed isn't on the card any more: said all the same.
                None => (answers().reduce(|a, b| if b.top() > a.top() { b } else { a })?, false),
            },
            Place::Spot(at) => (Bounds::new(*at - point(px(24.0), px(14.0)), gpui::size(px(48.0), px(28.0))), true),
        };
        let g = glass();
        let ring = anchored().position(b.origin).child(div().w(b.size.width).h(b.size.height).rounded(px(12.0)).border_2().border_color(rgb(AMBER)));
        // Over the button; of a card that changed under its last answer, for what is there now is to be read.
        let under = Some(no).filter(|no| **no == No::Changed).and_then(|_| answers().map(|b| b.bottom()).reduce(|a, b| a.max(b)));
        let (corner, at) = match under {
            Some(y) => (gpui::Anchor::TopLeft, y + px(4.0)),
            None => (gpui::Anchor::BottomLeft, b.origin.y - px(4.0)),
        };
        let word = anchored().anchor(corner).position(point(b.origin.x, at)).snap_to_window_with_margin(px(8.0)).child(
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
        Some(div().absolute().size_0().when(there && !matches!(no, No::Hidden | No::Gone), |el| el.child(deferred(ring).with_priority(2))).child(deferred(word).with_priority(3)).into_any_element())
    }

    /// The last press was refused with `no`.
    pub(super) fn just_said(&self, no: No) -> bool {
        self.0.borrow().said.as_ref().is_some_and(|s| s.no == no && s.at.elapsed() < SAID)
    }

    /// The one of these buttons that is drawn.
    pub(super) fn one_of(&self, ids: impl IntoIterator<Item = String>) -> Option<SharedString> {
        let p = self.0.borrow();
        ids.into_iter().map(SharedString::from).find(|id| p.there(id).is_some())
    }

    /// Whether the button `id` was drawn in view.
    #[cfg(test)]
    pub(super) fn shown(&self, id: &str) -> bool {
        self.0.borrow().there(&id.to_string().into()).is_some_and(|m| m.shown)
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
        let face = self.shown_face.as_ref().filter(|_| takes != Takes::Beside).map_or("", |(face, _)| face.as_str());
        let what = format!("{}\u{1d}{face}", what.into());
        let waits = !takes.typed() && takes != Takes::Beside && self.still.young(&id) || !takes.typed() && self.gives_answer(takes) && self.unread().is_some();
        el.relative().when(waits, |el| el.opacity(WAITS)).child(self.still.mark(id.clone(), key, self.gives_answer(takes), what)).on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
            if this.counts(&id, ev, takes, cx) {
                then(this, cx)
            }
        }))
    }

    /// A press of that kind gives the open card's answer: where it can't be taken back, its question is read first.
    fn gives_answer(&self, takes: Takes) -> bool {
        match takes {
            Takes::Once | Takes::First => true,
            // (What is typed on a merge card is a change for its session.)
            Takes::Typed => self.held_open().is_some_and(|d| d.kind != Kind::Merge),
            Takes::Each | Takes::Asks | Takes::Beside | Takes::Away | Takes::Reason => false,
        }
    }

    /// Whether click `ev` on the open card's button `id` counts; says so when it doesn't.
    fn counts(&mut self, id: &SharedString, ev: &ClickEvent, takes: Takes, cx: &mut Context<Self>) -> bool {
        let counts = match ev {
            ClickEvent::Keyboard(_) => self.still.0.borrow_mut().typed_on(id, takes, Instant::now()),
            _ => self.still.0.borrow_mut().comes_up(id, ev.click_count(), takes),
        };
        let counts = counts.and_then(|()| if self.fresh() && !takes.typed() && takes != Takes::Beside { Err(Some(No::Changed)) } else { Ok(()) });
        let counts = counts.and_then(|()| if takes != Takes::Beside && self.other_by_now(cx) { Err(Some(No::Changed)) } else { Ok(()) });
        let counts = counts.and_then(|()| self.unread().filter(|_| self.gives_answer(takes)).map_or(Ok(()), |no| Err(Some(no))));
        // (Beside the card nothing of the card changed: the button itself came up there.)
        let counts = counts.map_err(|no| {
            no.map(|no| match (takes, no) {
                (Takes::Beside, No::Changed) => No::New,
                (Takes::Beside, no) => no,
                _ => self.says_all(no, cx),
            })
        });
        match counts {
            Err(Some(no)) => self.not_sent(id, no, cx),
            Ok(()) => {
                self.still.0.borrow_mut().said = None;
                if takes != Takes::Beside {
                    self.tower.update(cx, |t, _| t.deck.stays());
                }
            }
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
        let counts = counts.and_then(|()| if self.fresh() || self.other_by_now(cx) { Err(No::Changed) } else { Ok(()) });
        let answers = self.still.0.borrow().there(&id).is_some_and(|m| m.answers);
        let counts = counts.and_then(|()| self.unread().filter(|_| answers).map_or(Ok(()), Err));
        let counts = counts.map_err(|no| self.says_all(no, cx));
        match counts {
            Err(no) => self.not_sent(&id, no, cx),
            Ok(()) => {
                let mut p = self.still.0.borrow_mut();
                p.said = None;
                p.key_goes(&id, Instant::now());
            }
        }
        Some(counts.is_ok())
    }

    /// `body`, an answer given on a card here, with who gives it and how long
    /// what was pressed had stood still: the tower checks that too
    /// (`crate::pressed`). Nothing of the time where no press sent it (Enter
    /// after typed words, a test's own start).
    pub(super) fn signed(&self, mut body: Value) -> Value {
        if let Some(o) = body.as_object_mut() {
            o.insert("by".into(), json!("mac"));
            // (The very press under way: an older one says nothing about this answer.)
            if let Some((_, ms)) = self.still.0.borrow_mut().stood.take().filter(|(at, _)| at.elapsed() < Duration::from_secs(1)) {
                o.insert("shown_ms".into(), json!(ms));
            }
        }
        body
    }

    /// Why a press didn't count: one too soon on a card that changed as well
    /// is told that, and shown it. Else the calm press after it is refused too.
    fn says_all(&mut self, no: No, cx: &mut Context<Self>) -> No {
        if matches!(no, No::New | No::Moved) && self.other_by_now(cx) { No::Changed } else { no }
    }

    /// A press on `id` sent nothing: said there, for a moment.
    pub(super) fn not_sent(&mut self, id: &SharedString, no: No, cx: &mut Context<Self>) {
        self.still.0.borrow_mut().refused = Some(id.clone());
        match no {
            // "Look": at what it is now.
            No::Changed => self.show_news(cx),
            No::Unread => self.read_on(cx),
            _ => {}
        }
        self.says_no(Place::Button(id.clone(), self.shown_open.clone()), no, cx);
    }

    fn says_no(&mut self, place: Place, no: No, cx: &mut Context<Self>) {
        self.still.0.borrow_mut().said = Some(Said { place, no, at: Instant::now() });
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
            self.scrolled(ms, 0.0, buttons);
        }

        /// The list was scrolled by `offset` when it was drawn.
        fn scrolled(&mut self, ms: u64, offset: f32, buttons: &[(&str, &str, f32)]) {
            self.p.begin(self.start + Duration::from_millis(ms));
            for (i, (id, what, y)) in buttons.iter().enumerate() {
                let b = Bounds::new(point(px(10.0), px(*y)), size(px(300.0), px(38.0)));
                self.p.drawn(id.to_string().into(), Some(i), true, what.to_string(), b, offset, *y < 600.0, self.start + Duration::from_millis(ms));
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
        d.p.wheel = true;
        d.scrolled(3_000, -60.0, &[("yes", "Yes", 40.0)]);
        d.down(3_000 + REST_MS - 1, 50.0);
        assert!(d.up("yes", 1).is_err(), "it was still moving");
        d.down(3_000 + REST_MS, 50.0);
        assert_eq!(d.up("yes", 1), Ok(()));
        // The wheel turned, and something pushed it in the same drawing: the list went another way than the answer.
        for (offset, y) in [(-60.0, 80.0), (-100.0, 40.0), (0.0, 40.0)] {
            let mut d = Drawn::new();
            d.draw(0, &[YES]);
            d.p.wheel = true;
            d.scrolled(4_000, offset, &[("yes", "Yes", y)]);
            d.down(4_300, y + 10.0);
            assert_eq!(d.up("yes", 1), Err(Some(No::Moved)), "scrolled by {offset}, now at {y}");
        }
        // The wheel turned at the last drawing, not at this one (the window scrolled by itself).
        d.p.wheel = true;
        d.scrolled(6_000, -60.0, &[("yes", "Yes", 40.0)]);
        d.scrolled(6_100, 0.0, &[("yes", "Yes", 100.0)]);
        d.down(6_400, 110.0);
        assert_eq!(d.up("yes", 1), Err(Some(No::Moved)));
    }

    /// The second half of a double click never merges, also when the first came too early.
    #[test]
    fn a_merge_takes_only_the_first_click_of_a_series() {
        let mut d = Drawn::new();
        d.draw(0, &[YES]);
        let up = |d: &mut Drawn, n| d.p.comes_up(&"yes".into(), n, Takes::First);
        d.down(450, 120.0);
        assert_eq!(up(&mut d, 1), Err(Some(No::New)));
        for (ms, n) in [(770, 2), (1_000, 3)] {
            d.down(ms, 120.0);
            assert_eq!(up(&mut d, n), Err(None));
        }
        d.down(1_600, 120.0);
        assert_eq!(up(&mut d, 1), Ok(()), "the calm one after it");
    }

    /// Pressed where an answer stood until a moment ago: it says so.
    #[test]
    fn a_press_on_an_answer_that_has_just_gone_isnt_silent() {
        let at = |y: f32| point(px(50.0), px(y));
        // It moved away, or its card went, before the button went down.
        for then in [vec![("yes", "Yes", 300.0)], vec![]] {
            let mut d = Drawn::new();
            d.draw(0, &[YES]);
            d.draw(5_000, &then);
            d.draw(5_010, &then);
            d.down(5_200, 120.0);
            assert!(d.p.missed(at(120.0)), "{then:?}");
            assert!(!d.p.missed(at(120.0)), "said once");
            // Dragged away, or long after: nothing was meant.
            d.down(5_250, 120.0);
            assert!(!d.p.missed(at(160.0)));
            d.draw(6_000, &then);
            d.down(6_000, 120.0);
            assert!(!d.p.missed(at(120.0)));
        }
        // It went while the button was held.
        let mut d = Drawn::new();
        d.draw(0, &[YES]);
        d.down(2_000, 120.0);
        d.draw(2_050, &[]);
        assert!(d.p.missed(at(120.0)));
        // One that is there answers for itself.
        d.draw(4_000, &[YES]);
        d.down(5_000, 120.0);
        assert_eq!(d.up("yes", 1), Ok(()));
        assert!(!d.p.missed(at(120.0)));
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
