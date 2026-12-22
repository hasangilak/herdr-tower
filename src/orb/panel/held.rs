//! The open card as it came up, held while it is open.
//!
//! What a card shows comes in pieces: its summary, what speaks for each
//! answer, which one the tower would pick, a PR's description. Drawn as they
//! come they push its answers down while somebody aims at one. So the card
//! keeps the words it came up with, the order of its answers and the height
//! of what stands over them. What came since waits behind a word in its
//! first line ("New details"), or shows at once when nobody is there.
//!
//! What the user goes by is never held back in silence: other answers or
//! another question are another card (`Panel::hold_key`), how its PRs stand
//! is always as it is now, and when that has no room, or a text they may have
//! read says something else by now, the word is "This changed" and a press
//! shows it instead of being sent (`Held::stale`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, FontWeight, SharedString, WeakEntity, canvas, div, px};
use gpui_kit::component::{h_flex, v_flex};

use super::card::{pr_facts, stake_word};
use super::home::{Once as _, meta_row};
use super::keys::Reach as _;
use super::prchip::Line;
use super::still::No;
use super::{CYAN, Panel, ROSE};
use crate::orb::look::{self, rgb};
use crate::orb::model::{Decision, Kind};
use crate::questions::QuestionSet;

/// Nobody touched the window for this long: nobody is reading it.
pub(super) const AWAY: Duration = Duration::from_secs(60);

/// What came since the card came up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum News {
    #[default]
    None,
    /// More to read. What it shows still holds.
    More,
    /// What the user asked back on the card is answered.
    Answer,
    /// What it shows isn't so any more.
    Changed,
}

/// A part of the card that keeps its height: how wide and high it was.
type Rooms = Rc<RefCell<HashMap<&'static str, (f32, f32)>>>;

pub(super) struct Held {
    /// What it asks and what the user did on it: another one is another card.
    key: String,
    pub d: Decision,
    /// The view it is open in.
    pub scope: String,
    set: Option<QuestionSet>,
    /// Its PRs: the commit each stood at, and its descriptions.
    about: HashMap<String, (String, Option<String>, Option<crate::describe::Described>)>,
    /// Its answers' labels, in their order.
    order: Vec<String>,
    /// How it stood (`standing`).
    stood: String,
    news: News,
    rooms: Rooms,
    /// Something in the last drawing had no room; in the one before.
    over: Rc<Cell<bool>>,
    cut: bool,
}

/// `now` as it was `first`, and what that hides.
fn keep(first: &str, now: &mut String, changed: News) -> News {
    if first.trim() == now.trim() {
        return News::None;
    }
    let news = if first.trim().is_empty() { News::More } else { changed };
    *now = first.to_string();
    news
}

/// How the card stands, in words the user goes by: what it would destroy, and what to mind about its PRs.
fn standing(d: &Decision, lines: &[Line]) -> String {
    let minds: Vec<String> = lines.iter().flat_map(|l| pr_facts(l).1.into_iter().map(|(_, words)| words)).collect();
    format!("{}|{}", stake_word(d).unwrap_or(""), minds.join("\u{1f}"))
}

/// What of a PR is new since its card came up. Another commit is another
/// change to merge, whatever is written about it; a description that comes
/// only now is more to read, another one than it showed isn't what it said.
fn about_news((sha, body, does): &(String, Option<String>, Option<crate::describe::Described>), now: &Line) -> News {
    let blank = |b: &Option<String>| b.as_deref().is_none_or(|b| b.trim().is_empty());
    if (!sha.is_empty() && *sha != now.pr.head_sha) || (!blank(body) && *body != now.pr.body) || (does.is_some() && *does != now.pr.described) {
        News::Changed
    } else if *body != now.pr.body || *does != now.pr.described {
        News::More
    } else {
        News::None
    }
}

impl Held {
    /// `d` as it came up, and what of it is new.
    fn decision(&self, d: &mut Decision) -> News {
        let first = &self.d;
        let stake = stake_word(d);
        let mut news = keep(&first.summary, &mut d.summary, News::Changed);
        news = news.max(keep(&first.detail, &mut d.detail, News::Changed));
        news = news.max(keep(&first.full, &mut d.full, News::More));
        // The line over the card: how it came back, what was asked on it and answered since.
        if (&first.back, &first.again) != (&d.back, &d.again) {
            let answers = |d: &Decision| d.asked_back.iter().filter(|a| !a.answer.is_empty()).count();
            news = news.max(if answers(d) > answers(first) { News::Answer } else { News::More });
            (d.back, d.again) = (first.back.clone(), first.again.clone());
        }
        news = news.max(keep(&first.why, &mut d.why, News::More));
        news = news.max(keep(&first.space, &mut d.space, News::More));
        if first.scores != d.scores {
            d.scores = first.scores.clone();
            news = news.max(News::More);
        }
        // The tower's pick: one that only now came is marked where it stands; another one than it showed isn't what it said.
        let picks = |d: &Decision| d.options.iter().find(|o| o.pick).map(|o| o.label.clone());
        let other = picks(first).is_some_and(|had| picks(d).as_ref() != Some(&had));
        if other {
            news = News::Changed;
        }
        for o in &mut d.options {
            if let Some(was) = first.options.iter().find(|w| w.label == o.label) {
                news = news.max(keep(&was.why, &mut o.why, News::Changed));
                if other {
                    o.pick = was.pick;
                }
            }
        }
        // What it would destroy is told by those words: never hidden.
        if stake_word(d) != stake { News::Changed } else { news }
    }

    /// Its question set as it came up. The tower's own answers, when they
    /// come only now, wait too: the dialog's, which it shows, are as good as
    /// before ("as before" keeps an empty place for them, so there they show).
    /// Other answers of the tower's than it had are another card.
    fn set(&self, set: &mut QuestionSet) -> News {
        let Some(first) = self.set.as_ref().filter(|f| f.id == set.id) else { return News::None };
        let mut news = keep(&first.detail, &mut set.detail, News::Changed);
        match (&first.recommendations, &mut set.recommendations) {
            (None, Some(_)) if !look::before() => {
                set.recommendations = None;
                news = news.max(News::More);
            }
            (Some(was), Some(now)) => {
                let olds = was.iter().flat_map(|w| w.options.iter().map(move |o| ((w.tab, &o.label), &o.why))).collect::<HashMap<_, _>>();
                for r in now.iter_mut() {
                    for o in &mut r.options {
                        if let Some(why) = olds.get(&(r.tab, &o.label)) {
                            news = news.max(keep(why, &mut o.why, News::Changed));
                        }
                    }
                }
            }
            _ => {}
        }
        news
    }

    /// A press would go by something the card doesn't show.
    fn stale(&self) -> bool {
        self.news == News::Changed
    }
}

impl Panel {
    /// The open card as it is drawn: `live`, with what came since it came up held back.
    fn hold_open(&mut self, live: &Decision, cx: &mut Context<Self>) -> Decision {
        if let Some(h) = self.held.as_mut() {
            h.cut = h.over.take();
        }
        let same = self.as_held(live, cx).filter(|(_, news)| *news == News::None || self.still.touched(AWAY));
        if let (Some((d, news)), Some(h)) = (same, self.held.as_mut()) {
            h.news = news;
            return d;
        }
        // Another card, or nobody is looking: as it is now.
        self.held = None;
        let (set, lines) = self.behind(live, cx);
        let key = self.hold_key(live, set.as_ref(), cx);
        let order = self.card_answers(live, cx).into_iter().map(|a| a.label).collect();
        let stood = standing(live, &lines);
        let about = lines.into_iter().map(|l| (l.key, (l.pr.head_sha, l.pr.body, l.pr.described))).collect();
        let scope = format!("{:?}", self.tower.read(cx).nav.scope);
        self.held = Some(Held { key, scope, d: live.clone(), set, about, order, stood, news: News::None, rooms: Rooms::default(), over: Rc::default(), cut: false });
        live.clone()
    }

    /// The queue's open card as it is drawn; with none, nothing is held.
    pub(super) fn holds(&mut self, open: Option<Decision>, cx: &mut Context<Self>) -> Option<Decision> {
        match open {
            Some(d) => Some(self.hold_open(&d, cx)),
            None => {
                self.held = None;
                None
            }
        }
    }

    /// `live` as the held card shows it, and what that leaves unsaid. `None`: it is another card by now.
    pub(super) fn as_held(&mut self, live: &Decision, cx: &mut Context<Self>) -> Option<(Decision, News)> {
        let (mut set, lines) = self.behind(live, cx);
        let mut d = live.clone();
        let news = {
            let h = self.held.as_ref().filter(|h| h.d.id == live.id)?;
            let mut news = h.decision(&mut d);
            if let Some(s) = set.as_mut() {
                news = news.max(h.set(s));
            }
            news = lines.iter().filter_map(|l| h.about.get(&l.key).map(|was| about_news(was, l))).fold(news, News::max);
            if h.cut {
                news = news.max(if h.stood == standing(live, &lines) { News::More } else { News::Changed });
            }
            news
        };
        let key = self.hold_key(&d, set.as_ref(), cx);
        self.held.as_ref().is_some_and(|h| h.key == key).then_some((d, news))
    }

    /// Its question set and its PRs, as they are now.
    fn behind(&self, d: &Decision, cx: &App) -> (Option<QuestionSet>, Vec<Line>) {
        if d.kind == Kind::Merge { (None, self.live_lines(d, cx)) } else { (self.live_set(d, cx), vec![]) }
    }

    /// What `d` asks and offers, and what the user did on it: while it stays
    /// the same, it is the same card with the same answers.
    fn hold_key(&mut self, d: &Decision, set: Option<&QuestionSet>, cx: &mut Context<Self>) -> String {
        let step = set.map_or(0, |s| self.step_of(s));
        let asks = set.map_or(String::new(), |s| format!("{}\u{1f}{}\u{1f}{}\u{1f}{:?}", s.id, s.status, s.tabs.get(step).map_or("", |t| t.question.as_str()), self.card_notes(&s.id)));
        let mut offers: Vec<String> = self.card_answers(d, cx).into_iter().map(|a| a.label).collect();
        // (A set's are the tower's first: in another order they are other answers.)
        if set.is_none() {
            offers.sort();
        }
        let done = {
            let acts = self.acts(cx);
            let steps: Vec<_> = d.prs.iter().map(|p| p.key()).map(|k| format!("{k} {:?} {}", acts.steps.get(&k), acts.bodies.contains(&k))).collect();
            format!("{} {} {} {}", acts.bodies.contains(&format!("text:{}", d.id)), acts.chain.contains(&d.id), steps.join("\u{1f}"), d.notes.len() + d.asked_back.len())
        };
        let run = self.run_of(d, cx).map(|r| format!("{} {}", r.id, r.over));
        let t = self.tower.read(cx);
        [d.id.clone(), d.headline().to_string(), step.to_string(), asks, offers.join("\u{1f}"), done, format!("{run:?}"), t.deck.trouble(&d.id).unwrap_or("").to_string(), format!("{:?}", t.nav.scope), look::before().to_string()].join("\u{1d}")
    }

    /// Held for `d`, the card that is open.
    fn held_of(&self, d: &Decision) -> Option<&Held> {
        self.held.as_ref().filter(|h| h.d.id == d.id)
    }

    /// `set` of `d` as its card shows it.
    pub(super) fn held_set(&self, d: &Decision, mut set: QuestionSet) -> QuestionSet {
        if let Some(h) = self.held_of(d) {
            h.set(&mut set);
        }
        set
    }

    /// The PRs of `d` as its card shows them: with the descriptions it came up with.
    pub(super) fn held_lines(&self, d: &Decision, mut lines: Vec<Line>) -> Vec<Line> {
        if let Some(h) = self.held_of(d) {
            for l in &mut lines {
                if let Some((_, body, does)) = h.about.get(&l.key) {
                    (l.pr.body, l.pr.described) = (body.clone(), does.clone());
                }
            }
        }
        lines
    }

    /// Where the answer `label` of `d` stands on its card, once it is open.
    pub(super) fn held_place(&self, d: &Decision, label: &str) -> Option<usize> {
        self.held_of(d)?.order.iter().position(|l| l == label)
    }

    /// The dialog's own answer that the tower would pick, when its answers
    /// came only after the card: marked where it stands.
    pub(super) fn late_pick(&self, set: &QuestionSet, t: usize, cx: &App) -> Option<String> {
        self.held.as_ref().filter(|h| h.set.as_ref().is_some_and(|s| s.id == set.id && s.recommendations.is_none()) && set.recommendations.is_none())?;
        let live = self.open_sets(cx).into_iter().find(|s| s.id == set.id)?;
        Some(live.recommendations?.into_iter().find(|r| r.tab == t)?.options.into_iter().next()?.label)
    }

    /// The card shows something that isn't so any more: a press on it shows
    /// what is, and does nothing else.
    pub(super) fn stale(&self) -> bool {
        self.held.as_ref().is_some_and(Held::stale)
    }

    /// The same, for words typed on card or question set `id`: which card that is.
    pub(super) fn stale_at(&self, id: &str) -> Option<String> {
        match &self.held {
            Some(h) => (h.stale() && (h.d.id == id || h.d.question_id.as_deref() == Some(id))).then(|| h.d.id.clone()),
            // Refused just now, and what it is now isn't drawn yet: one press of Enter comes twice in a question set.
            None => self.shown_open.clone().filter(|_| self.still.just_said(No::Changed)),
        }
    }

    #[cfg(test)]
    pub(super) fn news(&self) -> News {
        self.held.as_ref().map_or(News::None, |h| h.news)
    }

    /// The card as it is now, with everything that came in.
    pub(super) fn show_news(&mut self, cx: &mut Context<Self>) {
        self.held = None;
        cx.notify();
    }

    /// The word that something came in since the card came up: what it is
    /// waits for the user to ask, so nothing moves by itself.
    pub(super) fn news_word(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let news = self.held.as_ref()?.news;
        let (word, colour) = match news {
            News::None => return None,
            News::More => ("New details", CYAN),
            News::Answer => ("Your question is answered", CYAN),
            News::Changed => ("This changed", ROSE),
        };
        Some(
            div()
                .id("card-news")
                .debug_selector(|| "card-news".into())
                .reach()
                .flex_none()
                .cursor_pointer()
                .text_size(px(12.5))
                .line_height(px(17.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(colour))
                .hover(|s| s.opacity(0.75))
                .child(word)
                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("It came in while the card was open. Click to show it").build(window, cx))
                .on_press(cx.listener(|this, _, _, cx| this.show_news(cx)))
                .into_any_element(),
        )
    }

    /// The first line of a card as before; with news, that is said in place of how long it waits.
    pub(super) fn meta(&self, tag: &str, d: &Decision, rest: String, cx: &mut Context<Self>) -> AnyElement {
        let news = self.news_word(cx);
        let rest = if news.is_some() { String::new() } else { rest };
        let line = h_flex().w_full().items_start().gap(px(8.0)).children(news).child(meta_row(Some(tag), &d.space, &d.badge(), rest).flex_1().min_w_0());
        div().flex_1().min_w_0().child(self.space_for("top", false, line, cx)).into_any_element()
    }

    /// `parts`, what the open card has over its answers, in the height it
    /// had when it came up: a line more or less doesn't move them.
    pub(super) fn room(&self, slot: &'static str, gap: f32, parts: Vec<AnyElement>, cx: &mut Context<Self>) -> AnyElement {
        self.space_for(slot, true, v_flex().w_full().gap(px(gap)).children(parts), cx)
    }

    /// How high the part `slot` was when the open card came up.
    pub(super) fn room_high(&self, slot: &'static str) -> Option<f32> {
        self.held.as_ref()?.rooms.borrow().get(slot).map(|(_, high)| *high)
    }

    /// Laid over the part `slot`: keeps that, and tells what has no room there since.
    pub(super) fn room_measure(&self, slot: &'static str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let h = self.held.as_ref()?;
        Some(measures(slot, h.rooms.clone(), Some(h.over.clone()), h.cut, cx.weak_entity()))
    }

    /// The card that is open, as it is drawn.
    pub(super) fn held_open(&self) -> Option<&Decision> {
        self.held.as_ref().map(|h| &h.d)
    }

    /// `tells`: what has no room there is news.
    fn space_for(&self, slot: &'static str, tells: bool, inner: gpui::Div, cx: &mut Context<Self>) -> AnyElement {
        let Some(h) = &self.held else { return inner.into_any_element() };
        let high = h.rooms.borrow().get(slot).map(|(_, high)| *high);
        let measures = measures(slot, h.rooms.clone(), tells.then(|| h.over.clone()), h.cut, cx.weak_entity());
        div()
            .id(SharedString::from(format!("room-{slot}")))
            .w_full()
            .flex_none()
            .when_some(high, |el, high| el.h(px(high)).overflow_hidden())
            .child(inner.flex_none().relative().child(measures))
            .into_any_element()
    }
}

/// Laid over what is in a room: notes how high it is when it first comes up
/// (or gets another width), and whether it has room since.
fn measures(slot: &'static str, rooms: Rooms, over: Option<Rc<Cell<bool>>>, known: bool, panel: WeakEntity<Panel>) -> AnyElement {
    canvas(
        move |bounds, window, _| {
            let (wide, high) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let mut rooms = rooms.borrow_mut();
            let again = match rooms.get(slot) {
                Some((w, h)) if (w - wide).abs() < 1.0 => {
                    let cut = over.as_ref().filter(|_| high > h + 1.0);
                    if let Some(over) = cut {
                        over.set(true);
                    }
                    cut.is_some() && !known
                }
                had => {
                    let had = had.is_some();
                    rooms.insert(slot, (wide, high));
                    had
                }
            };
            if again {
                window.on_next_frame(move |_, cx| {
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
