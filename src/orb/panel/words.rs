//! What the open card asks, whole however long it is.
//!
//! The question and what it is about are never cut. When they and the answers
//! have no room in the window together, the text scrolls in a box of its own
//! over the answers, which stay where they are; how high the box is comes out
//! of what the rest of the card needs, once, when the card comes up. Where the
//! answers alone fill the window, the text has about half of it: the first
//! answers are in view, and the list goes on to the others.
//!
//! On a card whose answer can't be taken back (`for_good`) a press counts only
//! when all of the text has been on screen: until then it shows the next part
//! of it instead, so the number keys alone get there too. Putting a card away,
//! holding it, ticking, a merge's first step and the way back send nothing:
//! they don't ask for it.
//!
//! What has to be read is what is drawn: each part of the box is put there
//! with its words (`Text`). What belongs to a press (a merge's second
//! question, why an answer stopped) stands under the box, over the answers:
//! never where one would have to scroll for it.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{AnyElement, Bounds, Context, FontWeight, Pixels, ScrollHandle, ScrollEvent, WeakEntity, Window, canvas, div, point, px};
use gpui_kit::component::{h_flex, v_flex};

use super::card::stake_word;
use super::home::Once as _;
use super::still::{No, STOOD_MS};
use super::{Panel, glass};
use crate::orb::look;
use crate::orb::model::{Decision, Kind};
use crate::questions::steady;

/// The part of the window a scrolling text has at least,
const LEAST: f32 = 0.45;
/// and the part it may have before it scrolls at all: not for a line or two.
const MOST: f32 = 0.55;
/// How high it stays at least when a field is open on its card.
const STAYS: f32 = 96.0;
/// What a page leaves of the one before.
const AGAIN: f32 = 24.0;
/// A turn of the wheel that began in the text ends in it: this long after the last step it moved.
const GESTURE: Duration = Duration::from_millis(250);

/// How the text lies on its card.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Fit {
    /// Not drawn yet: it takes what the rest leaves it.
    #[default]
    New,
    /// All of it, as high as it is.
    Whole,
    /// It scrolls: once more what the rest leaves it, with the line under it.
    Tight,
    /// It scrolls, this high.
    Box(f32),
}

/// What stands in the box of the open card, each part with its words: it is another text when, and only when,
/// something else is drawn there.
#[derive(Default)]
pub(super) struct Text {
    parts: Vec<AnyElement>,
    says: Vec<String>,
    minds: Vec<String>,
}

impl Text {
    /// `words`, drawn by `draw`.
    pub(super) fn says<E: IntoElement>(&mut self, words: &str, draw: impl FnOnce(&str) -> E) {
        // (A countdown that ticks on in it makes it no other text.)
        self.says.push(steady(words));
        self.parts.push(draw(words).into_any_element());
    }

    /// What its parts say of how things stand by now, which changes while one reads: a new line of that is read too.
    pub(super) fn minds(&mut self, words: impl IntoIterator<Item = String>) {
        self.minds.extend(words);
    }

    /// `el`, which nobody has to have read: what Details adds, the user's own words.
    pub(super) fn besides(&mut self, el: AnyElement) {
        self.parts.push(el);
    }
}

/// The words of the open card.
#[derive(Default)]
pub(super) struct Words {
    /// What they say: other words are read anew.
    text: String,
    /// The lines on how things stand (`Text::minds`).
    minds: Vec<String>,
    /// With what Details adds to them.
    more: bool,
    scroll: ScrollHandle,
    seen: Rc<RefCell<Seen>>,
}

#[derive(Default)]
struct Seen {
    fit: Fit,
    /// How wide the text was, and how high the window, when it was fitted.
    wide: f32,
    window: f32,
    /// How high the text is.
    high: f32,
    /// What of it was on screen, from where to where.
    was: Vec<(f32, f32)>,
    /// All of it: since when.
    all: Option<Instant>,
    /// Another drawing was asked for, to know how high the list is.
    asked: bool,
    /// The wheel last moved the text.
    wheel: Option<Instant>,
    /// It was fitted while a field was open on the card, which took some of the room.
    around: bool,
}

impl Seen {
    /// `from..to` of the text is on screen. Whether that was the last of it.
    fn sees(&mut self, from: f32, to: f32, now: Instant) -> bool {
        if self.all.is_some() || to <= from {
            return false;
        }
        self.was.push((from, to));
        self.was.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut whole: Vec<(f32, f32)> = vec![];
        for (from, to) in self.was.drain(..) {
            match whole.last_mut() {
                Some(last) if from <= last.1 + 1.0 => last.1 = last.1.max(to),
                _ => whole.push((from, to)),
            }
        }
        self.was = whole;
        let all = matches!(self.was.as_slice(), [(from, to)] if *from <= 1.0 && *to >= self.high - 1.0);
        self.all = all.then_some(now);
        all
    }
}

/// Where a text of which `max` is out of view goes from `at`, a page on or
/// back, `high` of it showing. What little is left behind that comes along.
fn paged(at: f32, max: f32, high: f32, on: bool) -> f32 {
    let page = high - AGAIN;
    match if on { at - page } else { at + page } {
        to if to < AGAIN - max => -max,
        to if to > -AGAIN => 0.0,
        to => to,
    }
}

/// Where a text of which `max` is out of view goes for the first part of it
/// that wasn't on screen, when `was` were.
fn unseen(was: &[(f32, f32)], max: f32) -> f32 {
    match was.first() {
        Some((from, to)) if *from <= 1.0 => match AGAIN - to {
            to if to < AGAIN - max => -max,
            to => to.min(0.0),
        },
        _ => 0.0,
    }
}

/// How a text `high` high lies in a window of `view`, when it was drawn as
/// `fit` and the rest of the card left it `room`.
fn fitted(fit: Fit, room: f32, high: f32, view: f32) -> Fit {
    let least = view * LEAST;
    match fit {
        Fit::New if room >= high - 1.0 || high <= view * MOST => Fit::Whole,
        // (The line under it takes some of the room: once more with it.)
        Fit::New if room >= least => Fit::Tight,
        Fit::New => Fit::Box(least),
        Fit::Tight => Fit::Box(room.max(least)),
        had => had,
    }
}

/// An answer to it can't be taken back: it deletes, migrates, ships to
/// production and the like. Its whole question is read first. (Not one that
/// takes no answer here at all.)
pub(super) fn for_good(d: &Decision) -> bool {
    match d.kind {
        Kind::Question if d.cut => false,
        Kind::Merge => d.prs.iter().any(|p| crate::prs::is_prod(&p.base)),
        // (By its rule, and by its words: a session's own question has no rule.)
        _ => stake_word(d).is_some() || d.does.iter().any(|w| matches!(w.as_str(), "deploy" | "delete" | "spend" | "secrets")),
    }
}

impl Panel {
    /// How high the open card may be with all its answers in view. `None`: not known yet, or it needs no limit.
    pub(super) fn words_limit(&self) -> Option<f32> {
        let view = self.kept.view();
        (view > 0.0 && matches!(self.words.seen.borrow().fit, Fit::New | Fit::Tight)).then_some(view)
    }

    /// `text` of card `which`, over its answers, in its box.
    /// `more`: its Details are open, and a merge card's text has more of the same then.
    pub(super) fn words_box(&mut self, which: String, text: Text, more: bool, for_good: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Text { parts, says, minds } = text;
        let text = format!("{which}\u{1e}{}", says.join("\u{1e}"));
        if self.words.text != text {
            self.words = Words { text, minds, more, ..Default::default() };
        } else {
            let seen = self.words.seen.clone();
            let mut seen = seen.borrow_mut();
            // A new line to mind among them: all of it is to be read again, and stays where it is under the eyes of whoever reads.
            let news = minds.iter().any(|m| !self.words.minds.contains(m));
            self.words.minds = minds;
            if news {
                seen.all = None;
                seen.was.clear();
            }
            // Its Details open or close, or the card takes its height anew (`Held`: something was done on it, or what came
            // since shows now): the rest of it may need other room. What was read to its end stays read.
            let other = std::mem::replace(&mut self.words.more, more) != more;
            if other || self.held_open().is_some() && self.room_high("words").is_none() {
                seen.fit = Fit::New;
            }
            if other && seen.all.is_none() {
                // (Its parts are elsewhere by now.)
                seen.was.clear();
            }
        }
        let (view, window) = (self.kept.view(), self.window_high);
        let open = self.asks.field_open() || self.hold.field_open();
        {
            let mut seen = self.words.seen.borrow_mut();
            if seen.window != window || seen.around && !open {
                (seen.window, seen.fit, seen.around) = (window, Fit::New, false);
            }
            seen.around |= open && matches!(seen.fit, Fit::New | Fit::Tight);
        }
        let fit = match self.words.seen.borrow().fit {
            Fit::Box(high) => Fit::Box(high - self.kept.given(Some(high - STAYS))),
            fit => {
                self.kept.given((fit == Fit::Whole).then_some(0.0));
                fit
            }
        };
        let inner = v_flex().w_full().gap(px(10.0)).children(parts);
        let measures = self.words_seen(view, cx.weak_entity());
        // (What came late and has no room there is news, as everywhere on the card.)
        let inner = inner.flex_none().relative().children(self.room_measure("words", cx)).child(measures);
        let scroll = self.words.scroll.clone();
        let body = div()
            .id("words")
            .debug_selector(|| "words".into())
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .map(|el| match fit {
                Fit::New | Fit::Tight => el.min_h_0(),
                Fit::Whole => el.flex_none().when_some(self.room_high("words"), |el, h| el.h(px(h))),
                Fit::Box(h) => el.flex_none().h(px(h)),
            })
            .child(inner);
        // (Round the text, so it has moved by the time this hears of the wheel.)
        let seen = self.words.seen.clone();
        let s = scroll.clone();
        let held = v_flex().w_full().when(matches!(fit, Fit::New | Fit::Tight), |el| el.min_h_0()).when(matches!(fit, Fit::Whole | Fit::Box(_)), |el| el.flex_none()).child(body).on_scroll(move |ev: &ScrollEvent, window, cx| {
            let by = f32::from(ev.delta.pixel_delta(window.line_height()).y);
            let (max, before) = (f32::from(s.max_offset().y), f32::from(s.offset().y) - by);
            let mut seen = seen.borrow_mut();
            let moves = max > 0.5 && if by < 0.0 { before > 0.5 - max } else { before < -0.5 };
            if moves {
                seen.wheel = Some(Instant::now());
            }
            // The list behind it, and the answers with it, stay: also at the text's end, until the hand rests.
            if moves || (max > 0.5 && seen.wheel.is_some_and(|at| at.elapsed() < GESTURE)) {
                if !moves {
                    seen.wheel = Some(Instant::now());
                }
                cx.stop_propagation();
            }
        });
        let mut out = vec![held.into_any_element()];
        if matches!(fit, Fit::Tight | Fit::Box(_)) {
            let g = glass();
            let more = f32::from(scroll.offset().y) > 1.0 - f32::from(scroll.max_offset().y);
            let unread = for_good && self.words.seen.borrow().all.is_none();
            let line = match (more, unread) {
                (true, true) => "Read to the end, then answer ↓",
                (true, false) => "More ↓",
                _ => "To the top ↑",
            };
            out.push(
                h_flex()
                    .flex_none()
                    .child(
                        div()
                            .id("words-more")
                            .debug_selector(|| "words-more".into())
                            .text_size(px(12.5))
                            .line_height(px(18.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if unread { look::rgb(super::AMBER).into() } else { g.muted })
                            .cursor_pointer()
                            .hover(|s| s.text_color(glass().text))
                            .child(line)
                            .on_press(cx.listener(|this, _, _, cx| this.words_on(cx))),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    /// Laid over the text: how much room it got, and what of it is on screen.
    fn words_seen(&self, view: f32, panel: WeakEntity<Panel>) -> AnyElement {
        let (seen, scroll, known) = (self.words.seen.clone(), self.words.scroll.clone(), view > 0.0);
        canvas(
            move |bounds: Bounds<Pixels>, window, cx| {
                let mut seen = seen.borrow_mut();
                let (wide, high, top) = (f32::from(bounds.size.width), f32::from(bounds.size.height), f32::from(bounds.origin.y));
                let mask = window.content_mask().bounds;
                let mut again = false;
                if (seen.wide - wide).abs() > 1.0 {
                    // Wrapped anew: what was where in it isn't any more.
                    again = seen.wide > 0.0;
                    (seen.wide, seen.fit) = (wide, Fit::New);
                    seen.was.clear();
                }
                seen.high = high;
                if known && !again {
                    let room = f32::from(scroll.bounds().size.height);
                    let next = fitted(seen.fit, room, high, view);
                    // (As it is drawn now, it lies already when it had all the room it needs, or just what it keeps.)
                    again = next != seen.fit && next != Fit::Box(room) && !(next == Fit::Whole && room >= high - 1.0);
                    seen.fit = next;
                }
                // (Only once it lies as it stays.)
                let lies = known && !again && matches!(seen.fit, Fit::Whole | Fit::Box(_));
                let on = |y: Pixels| (f32::from(y) - top).clamp(0.0, high);
                if lies && seen.sees(on(mask.top()), on(mask.bottom()), Instant::now()) {
                    // Its answers take a press a moment after.
                    let panel = panel.clone();
                    cx.spawn(async move |cx| {
                        cx.background_executor().timer(Duration::from_millis(STOOD_MS + 5)).await;
                        let _ = panel.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                }
                // (How high the list is, is known from the drawing before: a first one asks for another.)
                if again || !known && !std::mem::replace(&mut seen.asked, true) {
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

    /// The line under the text: its next part; from its end back to the top.
    fn words_on(&mut self, cx: &mut Context<Self>) {
        if !self.words_by(true, cx) {
            self.words.scroll.set_offset(point(px(0.0), px(0.0)));
            cx.notify();
        }
    }

    /// The text goes on by a page, or back. `false`: there it is at its end, or it is whole.
    fn words_by(&mut self, on: bool, cx: &mut Context<Self>) -> bool {
        let s = &self.words.scroll;
        let (at, max, high) = (f32::from(s.offset().y), f32::from(s.max_offset().y), f32::from(s.bounds().size.height));
        let to = paged(at, max, high, on);
        let moves = (to - at).abs() > 0.5;
        if moves {
            s.set_offset(point(px(0.0), px(to)));
            cx.notify();
        }
        moves
    }

    /// Page Down and Page Up: through the open card's text, then to its answers
    /// that are out of view. Not while a message or an answer is being written.
    pub(super) fn page_key(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.on_screen().is_none() || !self.text.read(cx).value().is_empty() || self.asks.other_focused(window, cx).is_some() || self.editing_goal(window, cx) {
            return;
        }
        cx.stop_propagation();
        self.still.touch();
        // (Back from the list's end the card comes first: a text out of view would go by unseen.)
        let list_first = !on && self.kept.cuts(self.words.scroll.bounds());
        let moved = list_first && self.list_by(on, cx) || self.words_by(on, cx);
        if !moved && !list_first {
            self.list_by(on, cx);
        }
    }

    /// The list goes on by a page, or back, as if by the wheel. `false`: the open card is all in view there.
    fn list_by(&mut self, on: bool, cx: &mut Context<Self>) -> bool {
        let moves = self.kept.by_page(on);
        if moves {
            self.still.turned_by_key();
            cx.notify();
        }
        moves
    }

    /// Why an answer to the open card doesn't count yet: its text hasn't been on screen to its end.
    pub(super) fn unread(&self) -> Option<No> {
        if look::before() || !self.held_open().is_some_and(for_good) {
            return None;
        }
        match self.words.seen.borrow().all {
            None => Some(No::Unread),
            Some(at) if (at.elapsed().as_millis() as u64) < STOOD_MS => Some(No::New),
            Some(_) => None,
        }
    }

    /// The same for words typed on card or question set `id`: which card that is.
    pub(super) fn unread_at(&self, id: &str) -> Option<(String, No)> {
        // (What is typed on a merge card is a change for its session: it merges nothing.)
        let d = self.held_at(id).filter(|d| d.kind != Kind::Merge)?;
        self.unread().map(|no| (d.id.clone(), no))
    }

    /// An answer was refused because there is more to read: that is shown.
    pub(super) fn read_on(&mut self, cx: &mut Context<Self>) {
        let max = f32::from(self.words.scroll.max_offset().y);
        if max > 0.5 && self.kept.cuts(self.words.scroll.bounds()) {
            // (Its card is longer than the window, and they are further down: a page they don't see isn't read.)
            self.kept.to_its_top();
        }
        if max > 0.5 {
            // (Told twice before it is drawn, it is there all the same: no part is passed over.)
            let to = unseen(&self.words.seen.borrow().was, max);
            self.words.scroll.set_offset(point(px(0.0), px(to)));
            cx.notify();
        } else {
            // The card is longer than the window: from its first line.
            self.kept.to_its_top();
            cx.notify();
        }
    }
}

#[cfg(test)]
#[path = "words_tests.rs"]
mod tests;
