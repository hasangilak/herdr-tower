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
//! A merge card merges the PRs it showed. One that came since, or that it left
//! out and that got ready, is named in its first line, and is merged once the
//! user has seen it (`Held::shown`, `Held::goes`).
//!
//! What a press means hangs on that alone (`Does`): the PRs with their commits
//! and bases, or the answer's own words. Its place and what a button is called
//! say nothing: two PRs in turn can be "Merge into dev".

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, FontWeight, SharedString, WeakEntity, canvas, div, px};
use gpui_kit::component::{h_flex, v_flex};

use super::card::{Press, pr_facts, shown_order, stake_word};
use super::home::{Once as _, meta_row};
use super::keys::Reach as _;
use super::prchip::{Line, MergeAct, asked_of};
use super::questions::{Key, unread};
use super::still::Still;
use super::still::No;
use super::words::for_good;
use super::{CYAN, Panel, ROSE};
use crate::orb::look::{self, rgb};
use crate::orb::model::{Decision, Kind, Opt};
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
    /// The PRs it shows.
    shown: Vec<String>,
    /// Those of them that its button merges, as it said so.
    goes: Vec<String>,
    /// Those that came since, or got ready since, by number.
    joined: Vec<u64>,
    /// Its question set as the tower calls it now (read again, it has another id) ...
    set_id: Option<String>,
    /// ... and whether that asks something else by now, or offers other answers.
    other_set: bool,
    /// Other answers stood at these numbers a moment ago: the first press shows that, and does nothing else.
    swapped: Option<Swapped>,
    /// That is said on it (not of another card, which is all new), until somebody looked.
    says: bool,
    /// The view it is open in.
    pub scope: String,
    set: Option<QuestionSet>,
    /// Its PRs, as the card came up with them (also one that has left it since: it can come back with another commit).
    about: HashMap<String, About>,
    /// Its own answers as they stand on it, by their place in `d`.
    order: Vec<usize>,
    /// It had a button for its PRs.
    buttons: bool,
    /// What each of its answers did, as it was read.
    read: Vec<Does>,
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

/// The open card as it is by now: what it shows, how much of that is news, what was done on it (`Panel::hold_key`), the question of its dialog and what its answers do.
struct Now {
    d: Decision,
    news: News,
    key: String,
    step: usize,
    does: Vec<Does>,
}

/// What a press on an answer of the card does.
#[derive(Debug, Clone, PartialEq)]
enum Does {
    /// Nothing yet: it asks once more, stops something, or shows it.
    Asks,
    /// Merges these: each PR, its commit and its base.
    Merges(Vec<[String; 3]>),
    /// Gives this answer: what is asked, its label, and what goes out with it.
    Says([String; 3]),
}

impl Does {
    /// It does what was read there (`was`), or less of it.
    fn as_read(&self, was: &Does) -> bool {
        // (A commit or base that wasn't known yet when the card came up is no other one.)
        let same = |now: &[String; 3], was: &[String; 3]| now[0] == was[0] && now[1..].iter().zip(&was[1..]).all(|(n, w)| w.is_empty() || n == w);
        match (self, was) {
            (Does::Asks, _) => true,
            (Does::Merges(now), Does::Merges(was)) => now.iter().all(|n| was.iter().any(|w| same(n, w))),
            _ => self == was,
        }
    }
}

/// Every number that was read does by `now` what it did, or less.
fn all_as_read(now: &[Does], was: &[Does]) -> bool {
    now.iter().zip(was).all(|(n, w)| n.as_read(w))
}

/// Where each of `first`'s answers is among `now`'s: the same label with the same words behind it (of two of those the one
/// with the same reason). `None`: they aren't the same answers.
fn paired(first: &[Opt], now: &[Opt]) -> Option<Vec<usize>> {
    let mut left: Vec<usize> = (0..now.len()).collect();
    let mut at = vec![None; first.len()];
    for reason in [true, false] {
        for (was, at) in first.iter().zip(&mut at).filter(|(_, at)| at.is_none()) {
            let same = |n: &Opt| plainly(&was.label) == plainly(&n.label) && was.text.trim() == n.text.trim() && (!reason || plainly(&was.why) == plainly(&n.why));
            *at = left.iter().position(|n| same(&now[*n])).map(|k| left.remove(k));
        }
    }
    if left.is_empty() { at.into_iter().collect() } else { None }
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

/// `words` name PR `n` ("#57").
fn names(words: &str, n: u64) -> bool {
    let n = format!("#{n}");
    words.match_indices(&n).any(|(i, _)| !words[i + n.len()..].starts_with(|c: char| c.is_ascii_digit()))
}

/// One space between words, and without the countdown that ticks in some prompts.
fn plainly(s: &str) -> String {
    steady(s).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The detail of `d` alone: what its title has no room for leads it (`decisions::Decision::view`).
fn alone(d: &Decision) -> &str {
    let (whole, detail) = (d.title_full.trim(), d.detail.trim());
    let ends = detail.match_indices("\n\n").map(|(i, _)| i).chain([detail.len()]);
    let of_title = |lead: &str| !lead.is_empty() && whole.ends_with(lead);
    let lead = ends.filter(|i| of_title(detail[..*i].trim_start_matches('…').trim())).last();
    lead.map_or(detail, |i| detail[i..].trim())
}

/// What `d` was asked with: the tower may make shorter words of that later.
fn raw(d: &Decision) -> (String, String) {
    (plainly(if d.title_full.trim().is_empty() { &d.title } else { &d.title_full }), plainly(alone(d)))
}

/// An answer's label, and what goes with it.
type Offer = (String, String);

/// The answers on question `t` of `set`, in their order: the tower's, with what each sends, and the dialog's own, with what it says of each.
/// (None on one to be answered in its session: only the way there.)
fn offers(set: &QuestionSet, t: usize) -> (Vec<Offer>, Vec<Offer>) {
    if super::questions::only_in_session(set).is_some() {
        return (vec![], vec![]);
    }
    let recs = set.recommendations.iter().flatten().filter(|r| r.tab == t).flat_map(|r| &r.options);
    let own = set.tabs.get(t).into_iter().flat_map(|t| &t.options);
    (recs.map(|o| (plainly(&o.label), o.choice.to_string())).collect(), own.map(|o| (plainly(&o.label), plainly(&o.description))).collect())
}

/// The dialog's own answers are the same. (What it says of one can come later.)
fn same_own(was: &[Offer], now: &[Offer]) -> bool {
    was.len() == now.len() && was.iter().zip(now).all(|(w, n)| w.0 == n.0 && (w.1.is_empty() || w.1 == n.1))
}

/// What question `t` of `set` asks.
fn asks(set: &QuestionSet, t: usize) -> String {
    plainly(set.tabs.get(t).map_or("", |t| if t.question.trim().is_empty() { &set.title } else { &t.question }))
}

impl Held {
    #[cfg(test)]
    pub(super) fn age(&mut self, by: Duration) {
        if let Some(Swapped::Alone(at)) = self.swapped.as_mut() {
            *at = at.checked_sub(by).unwrap();
        }
    }

    /// `d` as it came up, and what of it is new.
    fn decision(&self, d: &mut Decision) -> News {
        let first = &self.d;
        let (stake, gone) = (stake_word(d), for_good(d));
        let mut news = keep(&first.summary, &mut d.summary, News::Changed);
        if !matches!(d.kind, Kind::Blocked | Kind::Merge) {
            if first.kind != d.kind {
                news = News::Changed;
            } else if plainly(first.headline()) != plainly(d.headline()) {
                // (The same question in fewer words is more to read, and nothing else. What a dialog of several
                // questions asks is in its set: its title counts those answered in the terminal, too.)
                let several = self.set.as_ref().is_some_and(|s| s.tabs.len() > 1) && !self.other_set;
                news = news.max(if several || raw(first) == raw(d) { News::More } else { News::Changed });
            }
            if raw(first).1 == raw(d).1 {
                d.detail = first.detail.clone();
            }
            // (With what goes by those words: what was asked first, and what an answer does for good.)
            (d.kind, d.title, d.title_full) = (first.kind, first.title.clone(), first.title_full.clone());
            (d.asked, d.also, d.does, d.cut) = (first.asked.clone(), first.also.clone(), first.does.clone(), first.cut);
        }
        // Its own answers. (A dialog's are in its set, a merge's are its PRs: what the tower writes to those is on no card.)
        if self.set.is_none() && !matches!(d.kind, Kind::Blocked | Kind::Merge) {
            news = news.max(self.answers(d));
        }
        news = news.max(keep(&first.detail, &mut d.detail, News::Changed));
        news = news.max(keep(&first.full, &mut d.full, News::More));
        // The line over the card: how it came back, what was asked on it and answered since.
        if (&first.back, &first.again) != (&d.back, &d.again) {
            let answers = |d: &Decision| d.asked_back.iter().filter(|a| !a.answer.is_empty()).count();
            news = news.max(if answers(d) > answers(first) { News::Answer } else { News::More });
            (d.back, d.again) = (first.back.clone(), first.again.clone());
        }
        if first.too != d.too {
            d.too = first.too.clone();
            news = news.max(News::More);
        }
        news = news.max(keep(&first.why, &mut d.why, News::More));
        news = news.max(keep(&first.space, &mut d.space, News::More));
        if first.scores != d.scores {
            d.scores = first.scores.clone();
            news = news.max(News::More);
        }
        // What it would destroy is told by those words: never hidden.
        if stake_word(d) != stake || (gone && !for_good(d)) { News::Changed } else { news }
    }

    /// `d`'s own answers where they stood when it came up, and what of them is new.
    fn answers(&self, d: &mut Decision) -> News {
        let first = &self.d.options;
        let Some(at) = paired(first, &d.options) else {
            d.options = first.clone();
            return News::Changed;
        };
        // In another order they stand where they stood, each with its place in the tower's list, which goes out with it.
        d.options = at.into_iter().map(|i| Opt { place: Some(i), ..d.options[i].clone() }).collect();
        // The tower's pick: one that only now came is marked where it stands; another one than it showed isn't what it said.
        let picks = |all: &[Opt]| all.iter().position(|o| o.pick);
        let other = picks(first).is_some_and(|had| picks(&d.options) != Some(had));
        let mut news = if other { News::Changed } else { News::None };
        for (o, was) in d.options.iter_mut().zip(first) {
            news = news.max(keep(&was.why, &mut o.why, News::Changed));
            if other {
                o.pick = was.pick;
            }
        }
        news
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
        for (t, (was, now)) in first.tabs.iter().zip(&mut set.tabs).enumerate() {
            if !unread(first, t) {
                for (was, now) in was.options.iter().zip(&mut now.options) {
                    news = news.max(keep(&was.description, &mut now.description, News::Changed));
                }
            }
        }
        match (&first.recommendations, &mut set.recommendations) {
            (None, Some(_)) if !look::before() => {
                set.recommendations = None;
                news = news.max(News::More);
            }
            (Some(was), Some(now)) => {
                for r in now.iter_mut() {
                    // (By their place: they are the same ones in the same order, and two can have the same label.)
                    let olds = was.iter().filter(|w| w.tab == r.tab).flat_map(|w| &w.options);
                    for (o, was) in r.options.iter_mut().zip(olds) {
                        news = news.max(keep(&was.why, &mut o.why, News::Changed));
                    }
                }
            }
            _ => {}
        }
        news
    }

    /// Other answers stand on it than were read: said on it, and the first press shows them (`Swapped`).
    fn unread(&mut self, by: Swapped) {
        (self.swapped, self.says) = (self.swapped.max(Some(by)), true);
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
            asks(first, t) != asks(set, t) || !same_own(&was.1, &now.1) || (!late && was.0 != now.0 && (shows || !was.0.is_empty()))
        })
    }

    /// It had answers to its question (not only a way to its session).
    fn had_answers(&self) -> bool {
        match (&self.set, self.d.kind) {
            // (At the review all of them wait for "Send".)
            (Some(first), _) if first.tabs.len() > 1 && self.step >= first.tabs.len() => true,
            (Some(first), _) => offers(first, self.step) != (vec![], vec![]),
            (None, Kind::Merge) => self.buttons,
            (None, _) => !self.d.options.is_empty(),
        }
    }

    /// Those of `lines` that got ready since the card said its button leaves them out.
    fn since<'a>(&'a self, lines: &'a [Line]) -> impl Iterator<Item = &'a Line> {
        lines.iter().filter(|l| self.shown.contains(&l.key) && l.pr.ready_for_user() && l.ready() && !self.goes.contains(&l.key))
    }

    /// What nothing can be kept of: `d` has a dialog by now, or none any more; it has its first
    /// answers; as before, the tower's own take the numbers of the dialog's; or none of the PRs it
    /// showed is on it any more, but others are.
    fn starts_anew(&self, d: &Decision, set: Option<&QuestionSet>, lines: &[Line]) -> bool {
        if d.kind == Kind::Merge && self.set.is_none() && set.is_none() {
            let goes = |l: &Line| l.pr.ready_for_user() && l.ready();
            return if self.had_answers() { lines.iter().any(|l| l.pr.ready_for_user()) && !lines.iter().any(|l| self.shown.contains(&l.key)) } else { lines.iter().any(goes) };
        }
        let Some((first, now)) = self.set.as_ref().zip(set) else {
            return self.set.is_some() || set.is_some() || (!self.had_answers() && !d.options.is_empty());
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
        let unread = if there { Swapped::Unsaid } else { Swapped::Alone(Instant::now()) };
        let now = self.now_held(live, cx);
        if let (Some(now), Some(h)) = (now.as_ref().filter(|now| now.news == News::None || there), self.held.as_mut()) {
            // What the user does on it meanwhile (Details, a step) doesn't take back that something changed.
            if h.key == now.key || now.news == News::Changed {
                if h.key != now.key {
                    (h.key, h.rooms, h.over, h.cut) = (now.key.clone(), Rooms::default(), Rc::default(), false);
                } else if !all_as_read(&now.does, &h.read) {
                    h.unread(unread);
                }
                h.news = now.news;
                return now.d.clone();
            }
        }
        // Another card, or nobody is looking, or something was done on it: as it is now.
        let (set, lines) = self.behind(live, cx);
        let step = set.as_ref().map_or(0, |s| self.step_of(s));
        let had = self.held_of(live).filter(|h| h.had_answers()).map(|h| h.step == step);
        // (Nothing was read yet of the question it went on to: by the user's own hand that is no news.)
        let jumped = had == Some(false) && !set.as_ref().is_some_and(|s| self.asks.by_hand(&s.id));
        // Another card in its place, with nobody there to be told what became of it (`over`): whoever read it sees that first, too.
        let left = match &self.held {
            Some(h) => h.d.id != live.id,
            None => self.emptied.is_some_and(|at| at.elapsed() < EMPTIED),
        };
        let was = self.held.take().filter(|h| h.d.id == live.id);
        let (swapped, says) = was.as_ref().map_or((None, false), |h| (h.swapped, h.says));
        let unseen = !there && (now.as_ref().is_some_and(|now| now.news == News::Changed) || was.as_ref().is_some_and(|h| !h.joined.is_empty()));
        let was = was.filter(|_| there && now.is_some());
        let buttons = live.kind == Kind::Merge && !self.card_answers(live, cx).is_empty();
        let ready: Vec<Line> = asked_of(lines.clone());
        // (What the card said of its PRs, it said: those it shows, and of them those in its button.)
        let shown = was.as_ref().map_or_else(|| ready.iter().map(|l| l.key.clone()).collect(), |h| h.shown.clone());
        let goes = was.as_ref().map_or_else(|| ready.iter().filter(|l| l.pr.ready_for_user() && l.ready()).map(|l| l.key.clone()).collect(), |h| h.goes.clone());
        // (Its first line says the same through all its steps: it keeps its height.)
        let top = was.as_ref().and_then(|h| h.rooms.borrow().get("top").copied());
        let rooms = Rooms::new(top.map(|room| ("top", room)).into_iter().collect::<HashMap<_, _>>().into());
        let stood = standing(live, &lines);
        let mut about: HashMap<String, About> = lines.into_iter().map(|l| (l.key, About { head: l.pr.head_sha, base: l.pr.base, body: l.pr.body, does: l.pr.described })).collect();
        let (mut was_set, mut order) = (None, shown_order(live));
        if let Some(h) = was {
            for (key, pr) in h.about {
                about.entry(key).or_insert(pr);
            }
            was_set = h.set;
            if had == Some(true) {
                order = h.order;
            }
        }
        let scope = format!("{:?}", self.tower.read(cx).nav.scope);
        let set_id = set.as_ref().map(|s| s.id.clone());
        self.held = Some(Held { key: String::new(), scope, order, d: live.clone(), step, shown, goes, joined: vec![], buttons, read: vec![], swapped, says, set_id, other_set: false, set, about, stood, news: News::None, rooms, over: Rc::default(), cut: false });
        // What was done on it brings no other answer to a number that was read: those stay, and what came goes on waiting.
        let read = now.as_ref().filter(|_| had == Some(true)).map(|now| now.does.clone());
        let other = |now: &Option<Now>| now.as_ref().zip(read.as_ref()).is_some_and(|(now, read)| !all_as_read(&now.does, read));
        let mut drawn = self.now_held(live, cx);
        if let (true, true, Some(was), Some(h)) = (there, other(&drawn), &now, self.held.as_mut()) {
            (h.d.options, h.set) = (was.d.options.clone(), was_set);
            drawn = self.now_held(live, cx);
        }
        let Some(h) = self.held.as_mut() else { return live.clone() };
        if left && !there {
            h.swapped = h.swapped.max(Some(unread));
        }
        // Other answers stand there, and nothing on the card says so: the first press only shows them.
        if had.is_some() && (now.is_none() || unseen || jumped || other(&drawn)) {
            h.unread(unread);
        }
        let Some(drawn) = drawn else { return live.clone() };
        (h.key, h.news, h.read) = (drawn.key, drawn.news, drawn.does);
        drawn.d
    }

    /// What each of `d`'s answers does as the card shows it, in their order.
    fn meant(&mut self, d: &Decision, set: Option<&QuestionSet>, answers: &[super::card::Answer], cx: &App) -> Vec<Does> {
        let asked = set.map_or(String::new(), |s| asks(s, self.step_at(s)));
        let goes: Vec<Line> = if d.kind == Kind::Merge { self.merge_lines(d, cx) } else { vec![] };
        let merges = |of: &dyn Fn(&Line) -> bool| Does::Merges(goes.iter().filter(|l| of(l)).map(|l| [l.key.clone(), l.pr.head_sha.clone(), l.pr.base.clone()]).collect());
        let says = |label: &str, with: String| Does::Says([asked.clone(), plainly(label), with]);
        let does = |a: &super::card::Answer| match &a.press {
            Press::Merge(MergeAct::Start(_) | MergeAct::GoAll(_)) => merges(&Line::clean),
            Press::Merge(MergeAct::Go(key, _)) => merges(&|l| l.key == *key),
            Press::Merge(_) | Press::Show(_) | Press::Ask(Key::Show | Key::Again | Key::Change) => Does::Asks,
            Press::Resolve(key) => says(&a.label, key.clone()),
            Press::Option(i) => says(&a.label, d.options.get(*i).map_or(String::new(), |o| o.text.trim().to_string())),
            Press::Ask(Key::Rec(i)) => says(&a.label, set.and_then(|s| s.recommendations.iter().flatten().filter(|r| r.tab == self.step_at(s)).flat_map(|r| &r.options).nth(*i)).map_or(String::new(), |o| o.choice.to_string())),
            Press::Ask(Key::Opt(i)) => says(&a.label, i.to_string()),
            // The review: all that was chosen, each to its question.
            Press::Ask(Key::Submit) => says(&a.label, set.map_or(String::new(), |s| (0..s.tabs.len()).map(|t| format!("{}: {}", asks(s, t), self.answer_summary(s, t, cx).unwrap_or_default())).collect::<Vec<_>>().join("\u{1f}"))),
        };
        answers.iter().map(does).collect()
    }

    /// The one gate of the open card: what a press on it does goes out, or is
    /// kept, only while that is what was read there (`Does`). It is asked for
    /// each press (a click, a number, Enter in a field of the card), by what
    /// the tower has at that moment and not by what was drawn last. Refused,
    /// the card shows what is, and the next press counts.
    pub(super) fn other_by_now(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(h) = &self.held else { return false };
        if h.stale(&self.still) {
            return true;
        }
        let id = h.d.id.clone();
        // (One that is gone is told elsewhere.)
        let Some(live) = self.decisions(cx).into_iter().find(|d| d.id == id && d.yours()) else { return false };
        let Some(now) = self.now_held(&live, cx) else { return true };
        now.news == News::Changed || self.held.as_ref().is_some_and(|h| h.step == now.step && !all_as_read(&now.does, &h.read))
    }

    /// `d` as the open card shows it: an answer's place is its place there.
    pub(super) fn as_shown(&mut self, d: &Decision, cx: &mut Context<Self>) -> Decision {
        self.now_held(d, cx).map_or_else(|| d.clone(), |now| now.d)
    }

    /// The queue's open card as it is drawn; with none, nothing is held.
    pub(super) fn holds(&mut self, open: Option<Decision>, cx: &mut Context<Self>) -> Option<Decision> {
        match open {
            Some(d) => Some(self.hold_open(&d, cx)),
            None => {
                self.lets_go();
                None
            }
        }
    }

    /// No card is open any more.
    pub(super) fn lets_go(&mut self) {
        if self.held.take().is_some() {
            self.emptied = Some(Instant::now());
        }
    }

    /// `live` as the held card shows it, and what that leaves unsaid. `None`: it is another card by now.
    pub(super) fn as_held(&mut self, live: &Decision, cx: &mut Context<Self>) -> Option<(Decision, News)> {
        let now = self.now_held(live, cx)?;
        self.held.as_ref().is_some_and(|h| h.key == now.key || now.news == News::Changed).then_some((now.d, now.news))
    }

    /// The same, with what the user did on it by now, and what its answers do.
    fn now_held(&mut self, live: &Decision, cx: &mut Context<Self>) -> Option<Now> {
        let (mut set, lines) = self.behind(live, cx);
        let mut d = live.clone();
        let news = {
            let h = self.held.as_mut().filter(|h| h.d.id == live.id)?;
            let asked = asked_of(lines.clone());
            if h.starts_anew(live, set.as_ref(), &asked) {
                return None;
            }
            (h.set_id, h.other_set) = (set.as_ref().map(|s| s.id.clone()), set.as_ref().is_some_and(|s| h.asks_other(s)));
            // One that fell out of its button (a check failed) is in again only once that was seen.
            h.goes.retain(|k| !asked.iter().any(|l| l.key == *k && !l.ready()));
            let since: Vec<u64> = h.since(&asked).map(|l| l.pr.number).collect();
            // (Its button is still about one it named: that goes on, and the others wait to be seen.)
            let goes_on = asked.iter().any(|l| h.goes.contains(&l.key) && l.ready());
            h.joined = asked.iter().filter(|l| !h.shown.contains(&l.key)).map(|l| l.pr.number).chain(since.iter().copied().filter(|_| goes_on)).collect();
            let h = &*h;
            let mut news = h.decision(&mut d);
            if !h.joined.is_empty() {
                (d.title, d.title_full) = (h.d.title.clone(), h.d.title_full.clone());
                d.prs.retain(|p| h.shown.contains(&p.key()));
                news = news.max(News::More);
            } else if !since.is_empty() {
                news = News::Changed;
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
        let answers = match &set {
            Some(s) => self.set_answers(s, cx),
            None => self.card_answers(&d, cx),
        };
        let key = self.hold_key(&d, set.as_ref(), &answers, cx);
        let step = set.as_ref().map_or(0, |s| self.step_at(s));
        let does = self.meant(&d, set.as_ref(), &answers, cx);
        Some(Now { d, news, key, step, does })
    }

    /// Its question set and its PRs, as they are now.
    fn behind(&self, d: &Decision, cx: &App) -> (Option<QuestionSet>, Vec<Line>) {
        if d.kind == Kind::Merge { (None, self.live_lines(d, cx)) } else { (self.live_set(d, cx), vec![]) }
    }

    /// What the user did on `d`, and how far it is: while that stays the same,
    /// it is the same card. (What it asks and offers is held: `Held::decision`, `Held::set`.)
    fn hold_key(&mut self, d: &Decision, set: Option<&QuestionSet>, answers: &[super::card::Answer], cx: &mut Context<Self>) -> String {
        let step = set.map_or(0, |s| self.step_of(s));
        let asks = set.map_or(String::new(), |s| format!("{}\u{1f}{:?}{}", s.status, self.card_notes(&s.id), self.again(&s.id)));
        // (A merge card's go by how its PRs stand, a blocked session's title by its screen: always as they are now.)
        let offers: Vec<String> = match d.kind {
            Kind::Merge => answers.iter().map(|a| a.label.clone()).collect(),
            Kind::Blocked => vec![d.headline().to_string()],
            _ => vec![],
        };
        let done = {
            let acts = self.acts(cx);
            let steps: Vec<_> = d.prs.iter().map(|p| p.key()).map(|k| format!("{k} {:?} {}", acts.steps.get(&k), acts.bodies.contains(&k))).collect();
            format!("{} {} {} {}", acts.bodies.contains(&format!("text:{}", d.id)), acts.chain.contains(&d.id), steps.join("\u{1f}"), d.notes.len() + d.asked_back.len())
        };
        let run = self.run_of(d, cx).map(|r| format!("{} {}", r.id, r.over));
        let said = self.tower.read(cx).deck.trouble(&d.id).map(String::from).or(self.word_on(d, cx)).unwrap_or_default();
        let t = self.tower.read(cx);
        [d.id.clone(), step.to_string(), asks, offers.join("\u{1f}"), done, format!("{run:?}"), said, format!("{:?}", t.nav.scope), look::before().to_string()].join("\u{1d}")
    }

    /// What the tower said to the last answer to `d`. (Of a PR that isn't on the card any more there is nothing to say.)
    pub(super) fn word_on(&self, d: &Decision, cx: &App) -> Option<String> {
        let word = self.tower.read(cx).deck.word(&d.id)?;
        let on = d.prs.iter().any(|p| names(word, p.number));
        (d.kind != Kind::Merge || on || !word.contains('#')).then(|| word.to_string())
    }

    /// The PRs that `words` typed on merge card `id` are for, as `tower answer` takes them: those it shows. `null`, all it has: none came since, or the words name theirs.
    pub(super) fn words_for(&self, id: &str, words: &str, cx: &App) -> serde_json::Value {
        let Some(h) = self.held.as_ref().filter(|h| h.d.id == id && !h.joined.is_empty()) else { return serde_json::Value::Null };
        let all = self.decisions(cx).into_iter().find(|d| d.id == id).map(|d| d.prs).unwrap_or_default();
        if all.iter().any(|p| names(words, p.number)) { serde_json::Value::Null } else { serde_json::json!(h.shown) }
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
                l.since = !h.goes.contains(&l.key);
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

    /// Where answer `i` of `d` stands on its card, once it is open.
    pub(super) fn held_place(&self, d: &Decision, i: usize) -> Option<usize> {
        self.held_of(d)?.order.iter().position(|at| *at == i)
    }

    /// The dialog's own answer that the tower would pick, when its answers
    /// came only after the card: marked where it stands.
    pub(super) fn late_pick(&self, set: &QuestionSet, t: usize, cx: &App) -> Option<String> {
        self.held.as_ref().filter(|h| h.set_id.as_ref() == Some(&set.id) && h.set.as_ref().is_some_and(|s| s.recommendations.is_none()) && set.recommendations.is_none())?;
        let live = self.open_sets(cx).into_iter().find(|s| s.id == set.id)?;
        Some(live.recommendations?.into_iter().find(|r| r.tab == t)?.options.into_iter().next()?.label)
    }

    /// The gate (`other_by_now`) for words typed on card or question set `id`, and for going to another question of it: which card that is.
    pub(super) fn stale_at(&mut self, id: &str, cx: &mut Context<Self>) -> Option<String> {
        let card = self.held_at(id).map(|d| d.id.clone());
        match &self.held {
            Some(_) => card.filter(|_| self.other_by_now(cx)),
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
        let (word, colour): (SharedString, u32) = match if h.says { News::Changed } else { h.news } {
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

    /// The same, when `id` is its own or its question set's, as the tower calls that now: read again, it has another.
    pub(super) fn held_at(&self, id: &str) -> Option<&Decision> {
        self.held.as_ref().filter(|h| h.d.id == id || h.set_id.as_deref() == Some(id)).map(|h| &h.d)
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
