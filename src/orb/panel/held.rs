//! The open card as it came up, held while it is open.
//!
//! What a card shows comes in pieces: its summary, what speaks for each
//! answer, which one the tower would pick, a PR's description. Drawn as they
//! come they push its answers down while somebody aims at one. So the card
//! keeps the words it came up with, the order of its answers and the height
//! of what stands over them. What came since waits behind a word in its
//! first line ("New details"), or shows at once when nobody is there.
//!
//! Its question and its answers stay what they were, too: a number or a
//! place on the card never means another answer than the one that was read
//! there. What the user goes by is never held back in silence: how its PRs
//! stand is always as it is now, and when that has no room, or the question,
//! an answer (its label, or the words behind it) or a text they may have read
//! is another one by now, the word is "This changed" and a press shows it
//! instead of being sent (`Held::stale`).
//!
//! A merge card merges the PRs it showed. One that came since is named in its
//! first line, and is merged once the user has seen it (`Held::shown`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, FontWeight, SharedString, WeakEntity, canvas, div, px};
use gpui_kit::component::{h_flex, v_flex};

use super::card::{pr_facts, stake_word};
use super::home::{Once as _, meta_row};
use super::keys::Reach as _;
use super::prchip::{Line, asked_of};
use super::questions::unread;
use super::still::Still;
use super::still::No;
use super::{CYAN, Panel, ROSE};
use crate::orb::look::{self, rgb};
use crate::orb::model::{Decision, Kind};
use crate::questions::{QuestionSet, steady};

/// Nobody touched the window for this long: nobody is reading it.
pub(super) const AWAY: Duration = Duration::from_secs(60);

/// Other answers stand at the numbers of the open card, and nothing on it says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Swapped {
    /// They came then, with nobody at the window: whoever sat there reading sees them first (`Still::unseen`).
    Alone(Instant),
    /// They came with somebody at it: however late the next press comes, it shows them first.
    Unsaid,
}

/// For so long after it went a card's place is still looked at.
const EMPTIED: Duration = Duration::from_secs(3);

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
    /// What the user did on it, and how far it is: another one is another card.
    key: String,
    pub d: Decision,
    /// The question of its set that shows.
    step: usize,
    /// The PRs its button is about.
    shown: Vec<String>,
    /// Those that came since, by number.
    joined: Vec<u64>,
    /// Its question set as the tower calls it now (read again, it has another id) ...
    set_id: Option<String>,
    /// ... and whether that asks something else by now, or offers other answers.
    other_set: bool,
    /// Other answers stood at these numbers a moment ago: the first press shows that, and does nothing else.
    swapped: Option<Swapped>,
    /// The view it is open in.
    pub scope: String,
    set: Option<QuestionSet>,
    /// Its PRs, as the card came up with them.
    about: HashMap<String, About>,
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
    // (A countdown in it ticks on, and is no news.)
    if first.trim() == now.trim() || steady(first).trim() == steady(now).trim() {
        return News::None;
    }
    let news = if first.trim().is_empty() { News::More } else { changed };
    *now = first.to_string();
    news
}

/// What a PR would merge, and what is written about it.
struct About {
    head: String,
    base: String,
    body: Option<String>,
    does: Option<crate::describe::Described>,
}

/// How the card stands, in words the user goes by: what it would destroy, and what to mind about its PRs.
fn standing(d: &Decision, lines: &[Line]) -> String {
    let minds: Vec<String> = lines.iter().flat_map(|l| pr_facts(l).1.into_iter().map(|(_, words)| words)).collect();
    format!("{}|{}", stake_word(d).unwrap_or(""), minds.join("\u{1f}"))
}

/// What of a PR is new since its card came up. Another commit is another
/// change to merge, whatever is written about it; a description that comes
/// only now is more to read, another one than it showed isn't what it said.
/// Another branch to merge into is another merge, too.
fn about_news(About { head, base, body, does }: &About, now: &Line) -> News {
    let blank = |b: &Option<String>| b.as_deref().is_none_or(|b| b.trim().is_empty());
    let other = |was: &str, now: &str| !was.is_empty() && was != now;
    if other(head, &now.pr.head_sha) || other(base, &now.pr.base) || (!blank(body) && *body != now.pr.body) || (does.is_some() && *does != now.pr.described) {
        News::Changed
    } else if *body != now.pr.body || *does != now.pr.described {
        News::More
    } else {
        News::None
    }
}

/// One space between words, and without the countdown that ticks in some prompts.
fn plainly(s: &str) -> String {
    steady(s).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What `d` was asked with: the tower may make shorter words of that later.
fn raw(d: &Decision) -> (String, String) {
    (plainly(if d.title_full.trim().is_empty() { &d.title } else { &d.title_full }), plainly(&d.detail))
}

/// The answers on question `t` of `set`, in their order: the tower's, with what each sends, and the dialog's own.
fn offers(set: &QuestionSet, t: usize) -> (Vec<(String, String)>, Vec<String>) {
    let recs = set.recommendations.iter().flatten().filter(|r| r.tab == t).flat_map(|r| &r.options);
    let own = set.tabs.get(t).into_iter().flat_map(|t| &t.options);
    (recs.map(|o| (o.label.trim().to_string(), o.choice.to_string())).collect(), own.map(|o| o.label.trim().to_string()).collect())
}

/// What question `t` of `set` asks.
fn asks(set: &QuestionSet, t: usize) -> String {
    plainly(set.tabs.get(t).map_or("", |t| if t.question.trim().is_empty() { &set.title } else { &t.question }))
}

impl Held {
    /// `d` as it came up, and what of it is new.
    fn decision(&self, d: &mut Decision) -> News {
        let first = &self.d;
        let stake = stake_word(d);
        let mut news = keep(&first.summary, &mut d.summary, News::Changed);
        if !matches!(d.kind, Kind::Blocked | Kind::Merge) {
            if first.kind != d.kind {
                news = News::Changed;
            } else if plainly(first.headline()) != plainly(d.headline()) {
                // (The same question in fewer words is more to read, and nothing else.)
                news = news.max(if raw(first) == raw(d) { News::More } else { News::Changed });
            }
            (d.kind, d.title, d.title_full) = (first.kind, first.title.clone(), first.title_full.clone());
            // Its own answers (a dialog's are in its set). In another order they stand where they stood.
            let labels = |d: &Decision| {
                let mut all: Vec<String> = d.options.iter().map(|o| o.label.trim().to_string()).collect();
                all.sort();
                all
            };
            if self.set.is_none() && labels(first) != labels(d) {
                d.options = first.options.clone();
                news = News::Changed;
            }
        }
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
        let Some(first) = self.set.as_ref() else { return News::None };
        if self.asks_other(set) {
            // Another question, or other answers: all of it as it was. (Under its id by now: what was typed is there.)
            *set = QuestionSet { id: set.id.clone(), status: set.status.clone(), ..first.clone() };
            return News::Changed;
        }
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

    /// A press would go by something the card doesn't show, or the user hasn't seen.
    fn stale(&self, still: &Still) -> bool {
        self.news == News::Changed
            || match self.swapped {
                None => false,
                Some(Swapped::Unsaid) => true,
                Some(Swapped::Alone(at)) => still.unseen(at),
            }
    }

    /// `set` asks something else than the card, or offers other answers: on
    /// any of its questions, for they go in together. (One behind the card's
    /// that wasn't read yet, and the tower's own answers that come late, are
    /// more to read.)
    fn asks_other(&self, set: &QuestionSet) -> bool {
        let Some(first) = &self.set else { return false };
        let late = first.recommendations.is_none() && set.recommendations.is_some();
        (0..first.tabs.len().max(set.tabs.len())).any(|t| {
            let shows = t == self.step;
            if !shows && (t >= first.tabs.len() || unread(first, t)) {
                return false;
            }
            let (was, now) = (offers(first, t), offers(set, t));
            asks(first, t) != asks(set, t) || was.1 != now.1 || (!late && was.0 != now.0 && (shows || !was.0.is_empty()))
        })
    }

    /// It had answers to its question (not only a way to its session).
    fn had_answers(&self) -> bool {
        match (&self.set, self.d.kind) {
            (Some(first), _) => offers(first, self.step) != (vec![], vec![]),
            (None, Kind::Merge) => !self.order.is_empty(),
            (None, _) => !self.d.options.is_empty(),
        }
    }

    /// Its own answers come in another order by now.
    fn other_order(&self, d: &Decision) -> bool {
        !self.d.options.iter().map(|o| o.label.trim()).eq(d.options.iter().map(|o| o.label.trim()))
    }

    /// What nothing can be kept of: `d` has a dialog by now, or none any more; it has its first
    /// answers; or, as before, the tower's own take the numbers of the dialog's.
    fn starts_anew(&self, d: &Decision, set: Option<&QuestionSet>) -> bool {
        let Some((first, now)) = self.set.as_ref().zip(set) else {
            return self.set.is_some() || set.is_some() || (d.kind != Kind::Merge && !self.had_answers() && !d.options.is_empty());
        };
        let late = first.recommendations.is_none() && now.recommendations.is_some();
        if self.had_answers() { late && look::before() } else { offers(now, self.step) != (vec![], vec![]) }
    }
}

impl Panel {
    /// The open card as it is drawn: `live`, with what came since it came up held back.
    fn hold_open(&mut self, live: &Decision, cx: &mut Context<Self>) -> Decision {
        if let Some(h) = self.held.as_mut() {
            h.cut = h.over.take();
        }
        let there = self.still.touched(AWAY);
        let now = self.now_held(live, cx);
        // Whether other answers come to stand there with nothing that says so: the first press only shows them.
        let alone = Swapped::Alone(Instant::now());
        let swaps = self.held_of(live).filter(|h| h.had_answers()).and_then(|h| match &now {
            None => Some(if there { Swapped::Unsaid } else { alone }),
            Some((_, news, _)) => (!there && (*news == News::Changed || !h.joined.is_empty() || *news != News::None && h.other_order(live))).then_some(alone),
        });
        // Another card in its place, with nobody there to be told what became of it (`over`): whoever read it sees that first, too.
        let left = match &self.held {
            Some(h) => h.d.id != live.id,
            None => self.emptied.is_some_and(|at| at.elapsed() < EMPTIED),
        };
        let swaps = swaps.or((left && !there).then_some(alone));
        if let (Some((d, news, key)), Some(h)) = (now.filter(|(_, news, _)| *news == News::None || there), self.held.as_mut()) {
            // What the user does on it meanwhile (Details, a step) doesn't take back that something changed.
            if h.key == key || news == News::Changed {
                if h.key != key {
                    (h.key, h.rooms, h.over, h.cut) = (key, Rooms::default(), Rc::default(), false);
                }
                h.news = news;
                return d;
            }
        }
        // Another card, or nobody is looking: as it is now.
        let was = self.held.take().filter(|h| h.d.id == live.id);
        let swapped = swaps.max(was.as_ref().and_then(|h| h.swapped));
        let was = was.filter(|_| there);
        let (set, lines) = self.behind(live, cx);
        let step = set.as_ref().map_or(0, |s| self.step_of(s));
        let order = self.card_answers(live, cx).into_iter().map(|a| a.label).collect();
        let stood = standing(live, &lines);
        let ready: Vec<String> = asked_of(lines.clone()).into_iter().map(|l| l.key).collect();
        let shown = was.as_ref().map(|h| h.shown.clone()).filter(|had| had.iter().any(|k| ready.contains(k))).unwrap_or(ready);
        // (Its first line says the same through all its steps: it keeps its height.)
        let top = was.and_then(|h| h.rooms.borrow().get("top").copied());
        let rooms = Rooms::new(top.map(|room| ("top", room)).into_iter().collect::<HashMap<_, _>>().into());
        let about = lines.into_iter().map(|l| (l.key, About { head: l.pr.head_sha, base: l.pr.base, body: l.pr.body, does: l.pr.described })).collect();
        let scope = format!("{:?}", self.tower.read(cx).nav.scope);
        self.held = Some(Held { key: String::new(), scope, d: live.clone(), step, shown, joined: vec![], swapped, set_id: set.as_ref().map(|s| s.id.clone()), other_set: false, set, about, order, stood, news: News::None, rooms, over: Rc::default(), cut: false });
        // (By what it shows: that goes by `shown`.)
        if let Some((_, news, key)) = self.now_held(live, cx)
            && let Some(h) = self.held.as_mut()
        {
            (h.key, h.news) = (key, news);
        }
        live.clone()
    }

    /// The queue's open card as it is drawn; with none, nothing is held.
    pub(super) fn holds(&mut self, open: Option<Decision>, cx: &mut Context<Self>) -> Option<Decision> {
        match open {
            Some(d) => Some(self.hold_open(&d, cx)),
            None => {
                if self.held.take().is_some() {
                    self.emptied = Some(Instant::now());
                }
                None
            }
        }
    }

    /// `live` as the held card shows it, and what that leaves unsaid. `None`: it is another card by now.
    pub(super) fn as_held(&mut self, live: &Decision, cx: &mut Context<Self>) -> Option<(Decision, News)> {
        let (d, news, key) = self.now_held(live, cx)?;
        self.held.as_ref().is_some_and(|h| h.key == key || news == News::Changed).then_some((d, news))
    }

    /// The same, with what the user did on it by now (`hold_key`).
    fn now_held(&mut self, live: &Decision, cx: &mut Context<Self>) -> Option<(Decision, News, String)> {
        let (mut set, lines) = self.behind(live, cx);
        let mut d = live.clone();
        let news = {
            let h = self.held.as_mut().filter(|h| h.d.id == live.id)?;
            if h.starts_anew(live, set.as_ref()) {
                return None;
            }
            (h.set_id, h.other_set) = (set.as_ref().map(|s| s.id.clone()), set.as_ref().is_some_and(|s| h.asks_other(s)));
            h.joined = asked_of(lines.clone()).into_iter().filter(|l| !h.shown.contains(&l.key)).map(|l| l.pr.number).collect();
            let h = &*h;
            let mut news = h.decision(&mut d);
            if !h.joined.is_empty() {
                (d.title, d.title_full) = (h.d.title.clone(), h.d.title_full.clone());
                d.prs.retain(|p| h.shown.contains(&p.key()));
                news = news.max(News::More);
            }
            if let Some(s) = set.as_mut() {
                news = news.max(h.set(s));
            }
            news = lines.iter().filter(|l| h.shown.contains(&l.key)).filter_map(|l| h.about.get(&l.key).map(|was| about_news(was, l))).fold(news, News::max);
            if h.cut {
                news = news.max(if h.stood == standing(live, &lines) { News::More } else { News::Changed });
            }
            news
        };
        let key = self.hold_key(&d, set.as_ref(), cx);
        Some((d, news, key))
    }

    /// Its question set and its PRs, as they are now.
    fn behind(&self, d: &Decision, cx: &App) -> (Option<QuestionSet>, Vec<Line>) {
        if d.kind == Kind::Merge { (None, self.live_lines(d, cx)) } else { (self.live_set(d, cx), vec![]) }
    }

    /// What the user did on `d`, and how far it is: while that stays the same,
    /// it is the same card. (What it asks and offers is held: `Held::decision`, `Held::set`.)
    fn hold_key(&mut self, d: &Decision, set: Option<&QuestionSet>, cx: &mut Context<Self>) -> String {
        let step = set.map_or(0, |s| self.step_of(s));
        let asks = set.map_or(String::new(), |s| format!("{}\u{1f}{:?}", s.status, self.card_notes(&s.id)));
        // (A merge card's go by how its PRs stand, a blocked session's title by its screen: always as they are now.)
        let offers: Vec<String> = match d.kind {
            Kind::Merge => self.card_answers(d, cx).into_iter().map(|a| a.label).collect(),
            Kind::Blocked => vec![d.headline().to_string()],
            _ => vec![],
        };
        let done = {
            let acts = self.acts(cx);
            let steps: Vec<_> = d.prs.iter().map(|p| p.key()).map(|k| format!("{k} {:?} {}", acts.steps.get(&k), acts.bodies.contains(&k))).collect();
            format!("{} {} {} {}", acts.bodies.contains(&format!("text:{}", d.id)), acts.chain.contains(&d.id), steps.join("\u{1f}"), d.notes.len() + d.asked_back.len())
        };
        let run = self.run_of(d, cx).map(|r| format!("{} {}", r.id, r.over));
        let t = self.tower.read(cx);
        [d.id.clone(), step.to_string(), asks, offers.join("\u{1f}"), done, format!("{run:?}"), t.deck.trouble(&d.id).or(t.deck.word(&d.id)).unwrap_or("").to_string(), format!("{:?}", t.nav.scope), look::before().to_string()].join("\u{1d}")
    }

    /// Held for `d`, the card that is open.
    fn held_of(&self, d: &Decision) -> Option<&Held> {
        self.held.as_ref().filter(|h| h.d.id == d.id)
    }

    /// The question of set `id` that its card keeps showing: the set asks something else by now.
    pub(super) fn step_kept(&self, id: &str) -> Option<usize> {
        self.held.as_ref().filter(|h| h.other_set && h.set_id.as_deref() == Some(id)).map(|h| h.step)
    }

    /// `set` of `d` as its card shows it.
    pub(super) fn held_set(&self, d: &Decision, mut set: QuestionSet) -> QuestionSet {
        if let Some(h) = self.held_of(d) {
            h.set(&mut set);
        }
        set
    }

    /// The PRs of `d` as its card shows them: those it came up with, at the
    /// commit, into the base and with the description it showed.
    pub(super) fn held_lines(&self, d: &Decision, mut lines: Vec<Line>) -> Vec<Line> {
        if let Some(h) = self.held_of(d) {
            // (One that came since isn't on it yet.)
            lines.retain(|l| h.shown.is_empty() || h.shown.contains(&l.key));
            for l in &mut lines {
                let Some(was) = h.about.get(&l.key) else { continue };
                (l.pr.body, l.pr.described) = (was.body.clone(), was.does.clone());
                // A merge goes by these two (`prchip::shown`): a yes is for what the card showed.
                for (now, was) in [(&mut l.pr.head_sha, &was.head), (&mut l.pr.base, &was.base)] {
                    if !was.is_empty() {
                        now.clone_from(was);
                    }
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
        self.held.as_ref().filter(|h| h.set_id.as_ref() == Some(&set.id) && h.set.as_ref().is_some_and(|s| s.recommendations.is_none()) && set.recommendations.is_none())?;
        let live = self.open_sets(cx).into_iter().find(|s| s.id == set.id)?;
        Some(live.recommendations?.into_iter().find(|r| r.tab == t)?.options.into_iter().next()?.label)
    }

    /// The card shows something that isn't so any more: a press on it shows
    /// what is, and does nothing else.
    pub(super) fn stale(&self) -> bool {
        self.held.as_ref().is_some_and(|h| h.stale(&self.still))
    }

    /// The same, for words typed on card or question set `id`: which card that is.
    pub(super) fn stale_at(&self, id: &str) -> Option<String> {
        match &self.held {
            Some(h) => (h.stale(&self.still) && (h.d.id == id || h.set_id.as_deref() == Some(id))).then(|| h.d.id.clone()),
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
        let h = self.held.as_ref()?;
        let numbers = || h.joined.iter().map(|n| format!("#{n}")).collect::<Vec<_>>().join(", ");
        let (word, colour): (SharedString, u32) = match h.news {
            News::None => return None,
            // (As before, that line has room for little more than "New details".)
            News::More if h.joined.len() == 1 && look::before() => (format!("New: {}", numbers()).into(), CYAN),
            News::More if !h.joined.is_empty() && look::before() => (format!("{} new PRs", h.joined.len()).into(), CYAN),
            News::More if (1..=2).contains(&h.joined.len()) => (format!("{} came since", numbers()).into(), CYAN),
            News::More if !h.joined.is_empty() => (format!("{} PRs came since", h.joined.len()).into(), CYAN),
            News::More => ("New details".into(), CYAN),
            News::Answer => ("Your question is answered".into(), CYAN),
            News::Changed => ("This changed".into(), ROSE),
        };
        let says = match h.joined.is_empty() {
            true => "It came in while the card was open. Click to show it".to_string(),
            false => format!("{} came in while the card was open. The button merges what the card shows; click to show all", numbers()),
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
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(says.clone()).build(window, cx))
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
