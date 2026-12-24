//! The decisions in the daemon (see `crate::decisions`): held in memory,
//! written to `decisions.json` after every change, and published in the
//! state (`decisions`, in queue order, and `decisions_count` for the orb).
//!
//! Its sources feed it: the question sets that are the user's (`asks`), the
//! PRs that wait for a merge (the PR store's changes), `tower raise`, and
//! the agenda ledger's tasks that failed twice. The radar says when a
//! session works again, or is gone.
//!
//! Who is told: a decision is said once, when it first appears (`tells`).
//! The same key again says nothing at a quiet level (`tell`); while the
//! tower tells everything, the alerts it always made stay. A muted space's
//! decisions (`tower space mute`) are out of the main queue and the count,
//! and are not said.
//!
//! On hold (`decisions::Hold`: `tower hold`, the card's Hold, the phone):
//! out of the queue and the count (the state has them apart, in
//! `decisions_held`), and never said. One that comes back (updated, what
//! it waited for done, let go) is in the queue again and said once
//! (`came_back`). A PR that merges in a held decision's space is read
//! against the user's words once (`weigh`): the tower's model says
//! whether it is what they waited for.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};

use super::asks::Asks;

use super::state::{Shared, lock};
use crate::decisions::{self, Book, Changes, Decision, Failure, Raise, Raised, State};
use crate::hc;
use crate::prs::Pr;
use crate::questions::QuestionSet;
use crate::tell::Level;

/// A card as it showed: its title, what it said, its answers.
pub fn card_text(d: &Decision) -> String {
    let mut s = d.title.trim().to_string();
    if !d.detail.trim().is_empty() {
        s.push_str(&format!("\n{}", d.detail.trim()));
    }
    if !d.options.is_empty() {
        s.push_str(&format!("\nAnswers: {}", d.options.iter().map(|o| o.label.trim()).collect::<Vec<_>>().join(" / ")));
    }
    s
}

/// How a decision back from hold is said (`Decisions::on_back`).
type Say = Box<dyn Fn(&Decision, &str) + Send + Sync>;
/// Hears of a decision put on hold.
type OnHold = Box<dyn Fn(&Decision) + Send + Sync>;
/// The PRs of a merge card as they stand now, each with whether its merge is out (`Prs::is_out`). Err: that isn't known.
type Stand = Box<dyn Fn(&Decision) -> Result<Vec<(bool, Pr)>> + Send + Sync>;

pub(super) mod unheard;

#[derive(Clone)]
pub struct Decisions {
    book: Arc<Mutex<Book>>,
    /// `decisions.json`, when they are kept (the daemon's; tests keep none unless they say where).
    path: Option<Arc<PathBuf>>,
    /// That file couldn't be written the last time.
    unkept: Arc<std::sync::atomic::AtomicBool>,
    shared: Shared,
    /// The muted spaces now (`spaces.json`).
    muted: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    /// How much the tower tells the user now.
    level: fn() -> Level,
    /// Says a decision that came back from hold (the daemon's: as a raise
    /// is said, by its first session). Unset: written down only.
    back: Arc<std::sync::OnceLock<Say>>,
    /// Hears of each decision put on hold (`daemon::merges`: a merge card's PRs wait with it), and knows its PRs.
    on_hold: Arc<std::sync::OnceLock<(OnHold, Stand)>>,
    /// Whether a PR that merged is what a hold's words wait for (the
    /// daemon's: one model call, see `judge_merged`); none in tests.
    judge: Option<fn(&str, &Pr) -> Option<bool>>,
    /// Sessions seen gone, and since when (`session_gone_later`): their
    /// decisions wait `gone_grace_ms` for the conversation to go on in
    /// another terminal (`carry_over`) before they leave them.
    gone: Arc<Mutex<std::collections::HashMap<String, u64>>>,
    gone_grace_ms: u64,
    /// PRs a session ended its turn on before their merge card was made
    /// (under review): the user is told once, when that card comes.
    tell_on_card: Arc<Mutex<std::collections::BTreeSet<String>>>,
    /// What was pressed too soon lately (`crate::pressed`): an answer that can't have been meant isn't carried out.
    presses: Arc<Mutex<crate::pressed::Presses>>,
    /// Since when each open decision asks just this, with these answers (`asked_since`); none: since before this run.
    /// A hold's end doesn't move it.
    asked: Arc<Mutex<std::collections::HashMap<String, u64>>>,
    /// What the user said on a card and nobody got (`unheard`).
    unheard: unheard::Unheard,
}

/// What a decision asks: its question, and its answers in their order.
fn offer(d: &Decision) -> (&str, Vec<&str>) {
    (d.title.as_str(), d.options.iter().map(|o| o.label.as_str()).collect())
}

fn in_muted(d: &Decision, muted: &[String]) -> bool {
    muted.iter().any(|m| d.in_space(m))
}

impl Decisions {
    /// Decisions kept nowhere, with no space muted.
    pub fn new(shared: Shared) -> Decisions {
        Decisions {
            book: Arc::default(),
            path: None,
            unkept: Arc::default(),
            shared,
            muted: Arc::new(Vec::new),
            level: crate::tell::level,
            back: Arc::default(),
            on_hold: Arc::default(),
            judge: None,
            gone: Arc::default(),
            gone_grace_ms: crate::reopen::GRACE_MS,
            tell_on_card: Arc::default(),
            presses: Arc::default(),
            asked: Arc::default(),
            unheard: Default::default(),
        }
    }

    /// The daemon's: `decisions.json` in the state folder, as the last run left it.
    pub fn open(shared: Shared) -> Decisions {
        let mut d = Decisions::or_aside(shared, Self::path());
        d.muted = Arc::new(|| crate::spaces::load().mute.into_iter().collect());
        d.judge = Some(judge_merged);
        d.refresh();
        d
    }

    /// `at`, with a file that can't be read put aside whole. The new one says so at once: what was on hold isn't known.
    fn or_aside(shared: Shared, path: PathBuf) -> Decisions {
        let lost = crate::kept::or_aside::<Book>(&path, "the cards that were open");
        let d = Decisions::at(shared, path);
        if lost {
            d.change(|b, _| b.holds_lost = true);
        }
        d
    }

    pub fn at(shared: Shared, path: PathBuf) -> Decisions {
        let book = Book::load(&path);
        if !book.open.is_empty() {
            eprintln!("[decisions] {} open from before", book.open.len());
        }
        let d = Decisions { book: Arc::new(Mutex::new(book)), path: Some(Arc::new(path)), ..Decisions::new(shared) };
        d.refresh();
        d
    }

    /// Publishes the queue as it stands now: its order moves with time, and
    /// a space may be muted or unmuted meanwhile.
    pub fn refresh(&self) {
        self.change(|_, _| ());
    }

    pub fn path() -> PathBuf {
        crate::config::state_dir().join("decisions.json")
    }

    /// The open ones whose words are too long to read at a glance, with
    /// nothing short made of them yet (`crate::gist`), in queue order.
    pub fn without_gist(&self) -> Vec<Decision> {
        let b = lock(&self.book);
        b.ordered(crate::history::now_ms()).into_iter().filter(|d| crate::gist::needed(d)).cloned().collect()
    }

    /// What was made of a decision's words. False: it is over, or says
    /// something else by now. It is no update to it: one on hold stays
    /// held, and nobody is told again.
    pub fn set_gist(&self, id: &str, gist: crate::gist::Gist) -> bool {
        self.change(|b, _| match b.open.iter_mut().find(|d| d.id == id && crate::gist::hash(d) == gist.of) {
            Some(d) => {
                d.gist = Some(gist);
                true
            }
            None => false,
        })
    }

    fn save(&self, book: &Book) {
        if let Some(path) = &self.path {
            let kept = book.save(path);
            let failed_before = self.unkept.swap(kept.is_err(), std::sync::atomic::Ordering::SeqCst);
            // (Said once a stretch: it is tried every few seconds.)
            if let Err(e) = kept
                && !failed_before
            {
                eprintln!("[decisions] can't keep them in {} ({e:#}): tried again", path.display());
            }
        }
    }

    /// Written again, when the last write failed (a full disk, say): what is on hold would be lost at the next start.
    pub fn save_again(&self) {
        if self.unkept.load(std::sync::atomic::Ordering::SeqCst) {
            self.save(&lock(&self.book));
        }
    }

    /// `says`, the answer to a hold or a dismissal of a merge; and that no file has that yet, where this one couldn't be
    /// written nor the PRs' (`owe_marks`): a tower that stops before it can be wouldn't know it at its next start.
    fn and_kept(&self, says: String) -> String {
        let nowhere = self.unkept.load(std::sync::atomic::Ordering::SeqCst) && {
            let b = lock(&self.book);
            !b.marks_owed.is_empty() || !b.holds_ahead.is_empty()
        };
        [says.as_str(), if nowhere { NOWHERE } else { "" }].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
    }

    /// The open decisions in queue order as the state carries them (each
    /// says whether its space is muted), how many are in the main queue,
    /// and those on hold apart (newest hold first).
    fn views(&self, book: &Book, now: u64) -> (Vec<Value>, usize, Vec<Value>) {
        let muted = (self.muted)();
        let list: Vec<Value> = book.ordered(now).iter().filter(|d| !d.held()).map(|d| d.view(in_muted(d, &muted))).collect();
        let count = list.iter().filter(|v| v["muted"] != true).count();
        (list, count, held_views(book, &muted))
    }

    /// Changes the book, keeps it, and publishes the queue as it stands
    /// now. The book is held until the state has it, so two changes at once
    /// never leave the older queue in the state.
    pub(super) fn change<R>(&self, f: impl FnOnce(&mut Book, u64) -> R) -> R {
        let now = crate::history::now_ms();
        let (r, back, review_held, owed) = {
            let mut b = lock(&self.book);
            let before = b.clone();
            let r = f(&mut b, now);
            // On hold and updated since: back in the queue.
            b.wake(now);
            let back = std::mem::take(&mut b.came_back);
            let review_held = std::mem::take(&mut b.review_held);
            let owed = self.to_say(&mut b);
            if *b != before {
                self.save(&b);
                let mut asked = lock(&self.asked);
                asked.retain(|id, _| b.open.iter().any(|d| d.id == *id));
                for d in &b.open {
                    if before.open.iter().find(|o| o.id == d.id).is_none_or(|o| offer(o) != offer(d)) {
                        asked.insert(d.id.clone(), now);
                    }
                }
            }
            let (list, count, held) = self.views(&b, now);
            self.shared.update(|s| {
                s.decisions = list;
                s.decisions_count = count;
                s.decisions_held = held;
                s.decisions_over = over_views(&b, now);
            });
            // One opened, closed, held or back: each mission counts what its
            // space needs (`needs`), so the missions are looked at now, not
            // at their next round.
            let open = |b: &Book| b.open.iter().filter(|d| !d.held()).map(|d| (d.id.clone(), d.space.clone())).collect::<Vec<_>>();
            if open(&b) != open(&before) {
                super::missions::kick();
            }
            (r, back, review_held, owed)
        };
        for (d, o) in owed {
            self.say_owed(d, o);
        }
        for (id, why) in back {
            self.came_back(&id, &why);
        }
        // Held as it came, never said: written down, so the record shows where it went.
        for (id, pr) in review_held {
            if let Some(d) = self.get(&id) {
                eprintln!("[decisions] {id} held: it asks the merge of {pr}, whose review is at work: {}", d.title);
                record_hold(&d, "");
            }
        }
        r
    }

    /// A decision on hold came back (`why`): written down, and said once,
    /// as a new one is (`tells`: not in a muted space).
    fn came_back(&self, id: &str, why: &str) {
        let Some(d) = self.get(id) else { return };
        eprintln!("[decisions] {id} is back from hold ({why}): {}", d.title);
        record_hold(&d, why);
        if self.tells(std::slice::from_ref(&d.id), true) {
            let line = format!("Back from hold: {}. {}.", d.title.trim_end_matches('.'), capital(why.trim_end_matches('.')));
            if let Some(say) = self.back.get() {
                say(&d, &line);
            }
        }
    }

    /// A session (`address`, `name`, in `space`) ended its turn with
    /// `message`: a merge on hold there whose PR it names comes back (the
    /// session posted something new about it).
    pub fn posted(&self, space: Option<&str>, address: &str, name: &str, message: &str) {
        let mut named = decisions::pr_numbers(message);
        named.extend(crate::prs::links(message).into_iter().map(|(_, n)| n));
        if named.is_empty() {
            return;
        }
        let ids: Vec<String> = lock(&self.book)
            .open
            .iter()
            .filter(|d| d.held() && d.kind == decisions::Kind::Merge)
            .filter(|d| d.sessions.iter().any(|w| w.address == address) || space.is_some_and(|s| d.in_space(s)))
            .filter(|d| d.prs.iter().any(|p| named.contains(&p.number)))
            .map(|d| d.id.clone())
            .collect();
        let line: String = message.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().take(100).collect();
        for id in ids {
            let _ = self.change(|b, now| b.comes_back(&id, &format!("{name} posted about it: {line}"), now));
        }
    }

    /// Says `line` about `d`, what the user themselves asked for: at every
    /// level, though they were told of `d` before. Not in a muted space, nor on hold.
    pub(super) fn say(&self, d: &Decision, line: &str) {
        if !d.held()
            && !in_muted(d, &(self.muted)())
            && let Some(say) = self.back.get()
        {
            say(d, line);
        }
    }

    /// How a decision that comes back from hold is said (the daemon's).
    pub fn on_back(&self, say: impl Fn(&Decision, &str) + Send + Sync + 'static) {
        let _ = self.back.set(Box::new(say));
        // (What is owed since the last run, or since this one's start.)
        self.change(|_, _| ());
    }

    /// Since when the open decision `id` asks what it asks now, with these
    /// answers, and since when it is on hold (else the same). None: it isn't open.
    pub fn asked_since(&self, id: &str) -> Option<(u64, u64)> {
        let d = self.get(id).filter(|d| d.closed_ms.is_none())?;
        // (One from before this run: as the card has it.)
        let since = lock(&self.asked).get(id).copied().unwrap_or(d.asked_ms());
        Some((since, d.hold.as_ref().map_or(since, |h| h.since_ms)))
    }

    /// Puts `id` on hold (`reason`: the user's words, may be empty; `by`:
    /// who): out of the queue and the count, never said, until it comes back.
    pub fn hold(&self, id: &str, reason: &str, by: &str) -> Result<Decision> {
        let prs = self.get(id).and_then(|d| self.stand(&d)?.ok()).unwrap_or_default();
        self.held_by(&prs, by, |b, now| b.hold(id, reason, by, now))
    }

    /// What `hold` puts on hold, for `by`: who has to know hears it, and it is written down. On it is noted which of
    /// its PRs, as they stood (`prs`), were on their way in already.
    fn held_by(&self, prs: &[(bool, Pr)], by: &str, hold: impl FnOnce(&mut Book, u64) -> Result<Decision>) -> Result<Decision> {
        let d = self.change(|b, now| {
            let id = hold(b, now)?.id;
            let d = b.open.iter_mut().find(|d| d.id == id).expect("on hold");
            if let Some(h) = &mut d.hold {
                h.out = prs.iter().filter(|(out, _)| *out).map(|(_, p)| p.key()).collect();
            }
            anyhow::Ok(d.clone())
        })?;
        let id = &d.id;
        eprintln!("[decisions] {id} is on hold ({by}){}: {}", if d.hold.as_ref().is_some_and(|h| !h.reason.is_empty()) { format!(", \"{}\"", d.hold.as_ref().unwrap().reason) } else { String::new() }, d.title);
        if let Some((hears, _)) = self.on_hold.get() {
            hears(&d);
        }
        record_hold(&d, "");
        // (With the PRs that wait with it, looked up since.)
        Ok(self.get(id).filter(Decision::held).unwrap_or(d))
    }

    /// Who hears of each decision put on hold, and how the PRs of a merge card stand.
    pub(super) fn on_hold(&self, hears: impl Fn(&Decision) + Send + Sync + 'static, stand: impl Fn(&Decision) -> Result<Vec<(bool, Pr)>> + Send + Sync + 'static) {
        let _ = self.on_hold.set((Box::new(hears), Box::new(stand)));
    }

    /// The PRs of the merge card `d` as they stand, or those that what is asked there means (`Decision::merges_meant`).
    /// None: nobody here knows them.
    fn stand(&self, d: &Decision) -> Option<Result<Vec<(bool, Pr)>>> {
        self.on_hold.get().map(|(_, stand)| stand(d))
    }

    /// The merge card `id` had gone before it was put on hold: the tower takes its PR over, say. That word counts all
    /// the same: what of it isn't merged is on hold from now on, and has its card again. The card as it went is with
    /// it. None: it is no merge card. Err: there is nothing left of it to hold, and what became of it.
    fn hold_over(&self, id: &str, words: &str, by: &str) -> Result<Option<(Decision, Decision)>, Refused> {
        let about_a_merge = |d: &Decision| d.kind == decisions::Kind::Merge || d.speaks_of_a_merge();
        let Some(was) = self.get(id).filter(about_a_merge) else { return Ok(None) };
        let Some(prs) = self.stand(&was) else { return Ok(None) };
        let prs = prs.map_err(|e| Refused::Failed(format!("Not put on hold: {e:#}.")))?;
        let open: Vec<Pr> = prs.iter().map(|(_, p)| p).filter(|p| p.open()).cloned().collect();
        if open.is_empty() {
            let how: Vec<String> = prs.iter().map(|(_, p)| decisions::ended_before(p)).collect();
            return if how.is_empty() { Ok(None) } else { Err(Refused::TooLate(format!("Not put on hold: {}.", how.join("; ")))) };
        }
        if was.kind != decisions::Kind::Merge {
            return Err(self.merge_held(&was, &open, words, by));
        }
        let d = self.held_by(&prs, by, |b, now| b.hold_over(id, &open, words, by, now)).map_err(|e| Refused::Failed(format!("{e:#}")))?;
        // (Another card on hold has one of them by now, and that is the one held: the others wait all the same.)
        let rest: Vec<decisions::PrRef> = open.iter().filter(|p| !d.prs.iter().any(|r| r.key == p.key())).map(decisions::PrRef::of).collect();
        if let Some((hears, _)) = self.on_hold.get().filter(|_| !rest.is_empty()) {
            hears(&Decision { prs: rest, hold: d.hold.clone(), ..was.clone() });
        }
        Ok(Some((d, was)))
    }

    /// What asked for the merge of `prs` had gone before it was put on hold: its session went on, or it is on its merge
    /// card by now. The word counts for the merge all the same: the PRs are the user's to merge, on the card they have
    /// or get, and that is what the answer says.
    fn merge_held(&self, was: &Decision, open: &[Pr], words: &str, by: &str) -> Refused {
        let now = crate::history::now_ms();
        let reason = words.split_whitespace().collect::<Vec<_>>().join(" ");
        let hold = decisions::Hold { reason, by: by.trim().into(), since_ms: now, ..Default::default() };
        eprintln!("[decisions] {} is over, its merge is on hold ({by}), \"{}\": {}", was.id, hold.reason, was.title);
        let theirs = Decision { kind: decisions::Kind::Merge, prs: open.iter().map(decisions::PrRef::of).collect(), hold: Some(hold), ..was.clone() };
        if let Some((hears, _)) = self.on_hold.get() {
            hears(&theirs);
        }
        record_hold(&theirs, "");
        // (Asked again with the hold there: one that set out before it is found out now.)
        let prs = self.stand(&theirs).and_then(Result::ok).unwrap_or_default();
        let held: Vec<String> = prs.iter().filter(|(out, p)| !out && p.open()).map(|(_, p)| p.key()).collect();
        let mut says = vec!["It is over already.".to_string()];
        if !held.is_empty() {
            says.push(format!("Its merge waits all the same: only your press merges {}.", decisions::in_numbers(&held)));
        }
        says.extend(Some(says_of_hold(&prs, false)).filter(|s| !s.is_empty()));
        Refused::MergeWaits(says.join(" "))
    }

    /// Since when the merge card `id`, or what asked for a merge there, asked what it asked, when it is over: a hold on
    /// it counts all the same.
    pub fn gone_since(&self, id: &str) -> Option<u64> {
        self.get(id).filter(|d| d.closed_ms.is_some() && (d.kind == decisions::Kind::Merge || d.speaks_of_a_merge())).map(|d| d.asked_ms())
    }

    /// The merges on hold, on their card or on what a session asks: the PRs of each, and since when.
    pub fn held_merges(&self) -> Vec<(Vec<String>, u64)> {
        lock(&self.book).open.iter().map(|d| (d.held_keys(), d.hold.as_ref().map_or(0, |h| h.since_ms))).filter(|(keys, _)| !keys.is_empty()).collect()
    }

    /// The merge of `pr` is on hold, on its card or on what a session asks. (Asked right before a merge
    /// goes out: it is here a moment before it is on the PR itself.)
    pub fn holds_merge(&self, pr: &Pr) -> bool {
        let b = lock(&self.book);
        b.open.iter().any(|d| d.holds(pr)) || b.ahead(&pr.key()).is_some()
    }

    /// The hold on `k` from before the tower knew that PR (`Book::holds_ahead`).
    pub fn ahead(&self, k: &str) -> Option<decisions::Ahead> {
        lock(&self.book).ahead(k).cloned()
    }

    /// `tower pr hold` of a PR that the tower doesn't know yet: their `words` are kept, and count from the moment it is
    /// there, for whoever is about to merge it (`holds_merge`), before a card has them (`turned_up`).
    pub fn hold_ahead(&self, k: &str, words: &str, by: &str) -> Value {
        let reason = words.split_whitespace().collect::<Vec<_>>().join(" ");
        self.change(|b, now| b.holds_ahead.insert(k.to_lowercase(), decisions::Ahead { pr: k.into(), reason: reason.clone(), by: by.into(), since_ms: now }));
        eprintln!("[decisions] {k} is on hold as soon as it is known ({by}): \"{reason}\"");
        json!({ "pr": k, "ahead": true, "reason": reason, "says": self.and_kept(String::new()) })
    }

    /// Those of `prs` that they held before the tower knew them are on hold on a card from now on, as if said now. One
    /// that is over by then needs none.
    pub(super) fn turned_up(&self, prs: &[Pr]) {
        if lock(&self.book).holds_ahead.is_empty() {
            return;
        }
        for pr in prs {
            let Some(a) = self.ahead(&pr.key()) else { continue };
            if !pr.open() {
                eprintln!("[decisions] {} is {} already: nothing is left of it to hold", pr.key(), pr.state);
                self.change(|b, _| b.holds_ahead.remove(&pr.key().to_lowercase()));
            } else if let Err(e) = self.hold_pr(pr, &a.reason, &a.by) {
                eprintln!("[decisions] {} is held by what they said before it was known, and has no card yet: {e}", pr.key());
            }
        }
    }

    /// `held_merges`, with what is asked there looked up among `prs` first.
    pub fn held_among(&self, prs: &[Pr]) -> Vec<(Vec<String>, u64)> {
        let any = lock(&self.book).open.iter().any(Decision::asks_on_hold);
        if any {
            self.change(|b, _| b.look_up_held(prs));
        }
        self.held_merges()
    }

    /// The PRs of `prs` whose merge waits with `id`, on hold and no merge card (`Book::look_up_held`).
    pub(super) fn look_up_held(&self, id: &str, prs: &[Pr]) -> Vec<String> {
        self.change(|b, _| b.look_up_held(prs));
        self.get(id).map(|d| d.held_keys()).unwrap_or_default()
    }

    /// Which merges are on hold isn't known: `decisions.json` couldn't be read (`Book::holds_lost`).
    pub fn holds_lost(&self) -> bool {
        lock(&self.book).holds_lost
    }

    /// Every PR that may be on hold is marked so by now.
    pub fn holds_marked(&self) -> bool {
        lock(&self.book).holds_marked
    }

    /// They are marked, and that is `kept` in their file or not yet. Until it is, only this file knows that the holds
    /// are lost, and a new start would take each PR for one that nobody held.
    pub fn mark_holds(&self, kept: bool) {
        if kept || !self.holds_marked() {
            self.change(|b, _| (b.holds_lost, b.holds_marked) = (!kept, true));
        }
    }

    /// The holds that the PRs' own file may not have yet (`Book::marks_owed`).
    pub fn marks_owed(&self) -> std::collections::BTreeMap<String, crate::decisions::Mark> {
        lock(&self.book).marks_owed.clone()
    }

    /// The merges of `keys` are on hold since `since_ms`, or their card was dismissed then (`wiped`), and the PRs' file
    /// couldn't be written with it: kept here meanwhile.
    pub fn owe_marks(&self, keys: &[String], since_ms: u64, wiped: bool) {
        let new = |b: &crate::decisions::Book| keys.iter().filter(|k| b.marks_owed.get(*k).is_none_or(|m| m.since_ms < since_ms)).cloned().collect::<Vec<_>>();
        if !new(&lock(&self.book)).is_empty() {
            self.change(|b, _| {
                for k in new(b) {
                    b.marks_owed.insert(k, crate::decisions::Mark { since_ms, wiped });
                }
            });
        }
    }

    /// The PRs' file has these by now.
    pub fn marks_kept(&self, kept: &std::collections::BTreeMap<String, crate::decisions::Mark>) {
        if !kept.is_empty() {
            self.change(|b, _| b.marks_owed.retain(|k, m| kept.get(k) != Some(m)));
        }
    }

    /// The user pressed at `at_ms` to merge these PRs: their card is on hold no longer.
    pub(super) fn pressed(&self, keys: &[String], at_ms: u64) {
        let any = |b: &crate::decisions::Book| !b.marks_owed.is_empty() || b.open.iter().any(Decision::held);
        if any(&lock(&self.book)) {
            for d in self.change(|b, _| b.pressed(keys, at_ms)) {
                eprintln!("[decisions] {} is on hold no longer: they pressed to merge it: {}", d.id, d.title);
                record_hold(&d, "you pressed to merge it");
            }
        }
    }

    /// Lets `id` go from hold (`why`: what brought it back): in the queue
    /// again, counted, and said once.
    pub fn unhold(&self, id: &str, why: &str) -> Result<Decision> {
        self.change(|b, now| b.unhold(id, why, now))
    }

    /// The card's Hold, the phone's, `tower hold`: on hold with `words`
    /// (the user's), or (`unhold`) let go, `words` saying what brought it
    /// back (none: the user did). The decision as the state carries it, with
    /// what there is to say of it (`says`), if there is anything.
    pub fn hold_with(&self, id: &str, words: &str, unhold: bool, by: &str) -> Result<Value, Refused> {
        if self.get(id).is_none() {
            return Err(Refused::Unknown(id.to_string()));
        }
        let r = if unhold {
            let (tower, words) = (by.starts_with("tower"), words.trim());
            let why = match words {
                "" if tower => "the tower let it go from hold",
                "" => "you let it go from hold",
                w => w,
            };
            // A tower that says why does it by itself, as what the card waited for is done (`word::may_unhold`).
            // Without that it is on the user's word. Its merge is the user's either way, until they press for it.
            if tower && !words.is_empty() {
                self.change(|b, now| b.comes_back(id, why, now))
            } else {
                self.unhold(id, why)
            }
        } else {
            self.hold(id, words, by)
        };
        let (r, says) = match r {
            Err(e) if !unhold => match self.hold_over(id, words, by)? {
                Some((d, was)) => (Ok(d), self.stand(&was).map(|prs| says_of_hold(&prs.unwrap_or_default(), true))),
                None => (Err(e), None),
            },
            Ok(d) if !unhold => {
                let says = self.stand(&d).map(|prs| says_of_hold(&prs.unwrap_or_default(), false));
                (Ok(d), says)
            }
            r => (r, None),
        };
        match r {
            Ok(d) => Ok(self.with_says(&d, says)),
            Err(e) => Err(match self.get(id) {
                Some(d) if d.closed_ms.is_some() => Refused::Closed { id: id.to_string(), state: d.state },
                _ => Refused::Bad(format!("{e:#}")),
            }),
        }
    }

    fn with_says(&self, d: &Decision, says: Option<String>) -> Value {
        let mut v = d.view(in_muted(d, &(self.muted)()));
        if let Some(says) = says.map(|s| self.and_kept(s)).filter(|s| !s.is_empty()) {
            v["says"] = says.into();
        }
        v
    }

    /// `tower pr hold`: `pr`, open, is on hold on a card of its own (`Book::hold_pr`), with `words`, the user's. As `hold_with`.
    pub fn hold_pr(&self, pr: &Pr, words: &str, by: &str) -> Result<Value, Refused> {
        let card = Decision { kind: decisions::Kind::Merge, prs: vec![decisions::PrRef::of(pr)], ..Default::default() };
        let stand = || self.stand(&card).and_then(Result::ok).unwrap_or_default();
        let d = self.held_by(&stand(), by, |b, now| b.hold_pr(pr, words, by, now)).map_err(|e| Refused::Failed(format!("{e:#}")))?;
        Ok(self.with_says(&d, Some(says_of_hold(&stand(), false))))
    }

    /// `tower pr unhold`: no card holds the merge of `k` any more. (The mark on the PR itself goes after this: `Prs::let_go`.)
    pub fn unhold_pr(&self, k: &str) {
        for d in self.change(|b, now| b.unhold_pr(k, now)) {
            eprintln!("[decisions] {} is on hold no longer: they said it may go in: {}", d.id, d.title);
            record_hold(&d, "you said it may go in");
        }
    }

    /// A round of one source: what opened and closed is logged, and what
    /// closed is written down.
    fn round(&self, source: &str, f: impl FnOnce(&mut Book, u64) -> Changes) -> Changes {
        let ch = self.change(f);
        for id in &ch.fresh {
            if let Some(d) = self.get(id) {
                eprintln!("[decisions] {id} ({}, {source}) for the user: {}", d.kind.word(), d.title);
            }
        }
        for d in &ch.closed {
            eprintln!("[decisions] {} is {}: {}", d.id, d.state.word(), d.title);
            record(d);
        }
        ch
    }

    /// The question sets as they are now: those that are the user's are
    /// decisions, one per key (`ended`: how a set that is over ended;
    /// `newest`: none newer than these were given yet, asked with the book
    /// locked).
    pub fn sync_questions(&self, sets: &[QuestionSet], ended: &dyn Fn(&str) -> State, newest: &dyn Fn() -> bool) {
        let asked: Vec<decisions::Asked> = sets.iter().filter_map(decisions::asked).collect();
        // Nothing asked and nothing open that asks: the usual case, left alone.
        {
            let b = lock(&self.book);
            if asked.is_empty() && !b.open.iter().any(|d| d.kind.asks()) {
                newest();
                return;
            }
        }
        self.round("a question", |b, now| if newest() { b.sync_questions(&asked, ended, now) } else { Default::default() });
    }

    /// The PRs as they are now: those waiting for a merge are one decision per repo and space.
    pub fn sync_prs(&self, prs: &[Pr]) {
        let in_chain = super::merges::get().map(|m| m.holding()).unwrap_or_default();
        let ch = self.round("a merge", |b, now| {
            b.in_chain = in_chain;
            b.sync_merges(prs, now)
        });
        self.tell_new_merges(&ch.fresh);
        ch.closed.iter().filter(|d| d.kind == decisions::Kind::Merge && d.held()).for_each(|d| self.tell_held_over(d));
        // A PR that merged or closed meanwhile is told of no more.
        lock(&self.tell_on_card).retain(|k| prs.iter().any(|p| p.key() == *k && p.open()));
        self.weigh(prs);
    }

    /// The merge card `d` was on hold, and its PRs were merged or closed all the same: said, once.
    /// (Not what the user did themselves, nor in a muted space: the record has it.)
    fn tell_held_over(&self, d: &Decision) {
        eprintln!("[decisions] {} was on hold, and is over: {}", d.id, d.answer);
        if !d.answer.starts_with("you merged")
            && !in_muted(d, &(self.muted)())
            && let Some(say) = self.back.get()
        {
            say(d, &format!("No longer on hold: {}. {}.", d.title.trim_end_matches('.'), capital(&d.answer)));
        }
    }

    /// Merge cards just made for PRs a session ended its turn on before
    /// their card could be (`tell_on_card`): each is said once, now, as a
    /// raise is, with its first PR's session.
    fn tell_new_merges(&self, fresh: &[String]) {
        for id in fresh {
            let Some(d) = self.get(id).filter(|d| d.kind == decisions::Kind::Merge) else { continue };
            let waited = {
                let mut later = lock(&self.tell_on_card);
                let had = d.prs.iter().any(|p| later.contains(&p.key));
                for p in &d.prs {
                    later.remove(&p.key);
                }
                had
            };
            if waited && self.tells(std::slice::from_ref(&d.id), true) {
                let name = d.sessions.first().map(|w| w.name.clone()).unwrap_or_default();
                let line = decisions::said(&name, &d.title, None);
                if let Some(say) = self.back.get() {
                    say(&d, &line);
                }
            }
        }
    }

    /// The PRs that merged in a held decision's space since it was held
    /// (not its own, not one its words name: those bring it back anyway),
    /// each read once against the user's words (`judge`), in the background:
    /// the one that is what they waited for brings it back.
    fn weigh(&self, prs: &[Pr]) {
        let Some(judge) = self.judge else { return };
        let todo: Vec<(String, String, Pr)> = {
            let b = lock(&self.book);
            let mut todo = vec![];
            for d in &b.open {
                // The user's words, not the tower's own holds: those come back by their own rules (a merge card, a review over, a merge).
                let Some(h) = d.hold.as_ref().filter(|h| !h.reason.is_empty() && !d.held_by_itself()) else { continue };
                for p in prs {
                    let key = p.key();
                    if p.state == "merged"
                        && p.closed_ms.unwrap_or(0) >= h.since_ms
                        && p.space.as_deref().is_some_and(|s| d.in_space(s))
                        && !d.prs.iter().any(|r| r.key == key)
                        && !h.weighed.contains(&key)
                        && !h.until_prs.contains(&key)
                    {
                        todo.push((d.id.clone(), h.reason.clone(), p.clone()));
                    }
                }
            }
            todo
        };
        if todo.is_empty() {
            return;
        }
        // Weighed once, whatever comes of it.
        self.change(|b, _| {
            for (id, _, p) in &todo {
                if let Some(h) = b.open.iter_mut().find(|d| d.id == *id).and_then(|d| d.hold.as_mut()) {
                    h.weighed.push(p.key());
                }
            }
        });
        for (id, reason, p) in todo {
            let me = self.clone();
            thread::spawn(move || {
                let done = judge(&reason, &p);
                eprintln!("[decisions] {id} on hold (\"{reason}\"): {} merged, read as {}", p.key(), match done {
                    Some(true) => "what it waited for",
                    Some(false) => "something else",
                    None => "nothing (the model couldn't say)",
                });
                if done == Some(true) {
                    let title: String = p.title.chars().take(80).collect();
                    let _ = me.change(|b, now| b.comes_back(&id, &format!("PR #{} \"{title}\" merged, which looks like what it waited for", p.number), now));
                }
            });
        }
    }

    /// The open merge cards: each one's id, space and PRs (repo, number).
    /// The PRs (`owner/name#n`) whose merge card the user put on hold
    /// (not the tower's own wait of a merge raise for its card).
    /// `Book::cards_of`, for `daemon::fixes`.
    pub fn cards_of(&self, address: &str) -> Vec<String> {
        lock(&self.book).cards_of(address)
    }

    /// `Book::set_aside`.
    pub fn set_aside(&self, id: &str) -> bool {
        lock(&self.book).set_aside(id)
    }

    pub fn held_merge_prs(&self) -> Vec<String> {
        lock(&self.book).held_merge_prs()
    }

    /// The open merge cards: the card, its space, and its PRs (repo, number, base).
    #[allow(clippy::type_complexity)]
    pub fn open_merges(&self) -> Vec<(String, Option<String>, Vec<(String, u64, String)>)> {
        lock(&self.book).open.iter().filter(|d| d.kind == decisions::Kind::Merge).map(|d| (d.id.clone(), d.space.clone(), d.prs.iter().map(|p| (p.repo.clone(), p.number, p.base.clone())).collect())).collect()
    }

    /// `tower raise`: the decision it is, as it stands, and whether the user
    /// is told now (the first time; every time while the tower tells everything).
    pub fn raise(&self, r: Raise) -> (Raised, Decision, bool) {
        self.raise_for(r, vec![])
    }

    /// `raise`, one card for the sessions `also` too (`decisions::Book::raise_for`).
    pub fn raise_for(&self, r: Raise, also: Vec<decisions::Who>) -> (Raised, Decision, bool) {
        let raised = self.change(|b, now| b.raise_for(r, also, now));
        let d = self.get(&raised.id).unwrap_or_default();
        let told = self.tells(std::slice::from_ref(&raised.id), true);
        (raised, d, told)
    }

    /// A task failed again after its retry. Told the first time, at a quiet
    /// level (while the tower tells everything, the brain says it as it always did).
    pub fn failed(&self, f: Failure) -> (Raised, Decision, bool) {
        let raised = self.change(|b, now| b.failed(f, now));
        let d = self.get(&raised.id).unwrap_or_default();
        let told = self.tells(std::slice::from_ref(&raised.id), false);
        (raised, d, told)
    }

    /// The tasks that still stand failed after a retry (the others' decisions are over).
    pub fn sync_failed(&self, still: &[String]) {
        if !lock(&self.book).open.iter().any(|d| d.kind == decisions::Kind::Failed) {
            return;
        }
        self.round("a failed task", |b, now| b.sync_failed(still, now));
    }

    /// A session is gone: it leaves its decisions, and one left with no
    /// session is over. (A question's decision follows its question sets; a
    /// merge stays while its PRs wait, with that session no longer waiting.)
    pub fn session_gone(&self, address: &str) {
        let about = lock(&self.book)
            .open
            .iter()
            .any(|d| !d.kind.asks() && d.sessions.iter().any(|w| w.address == address && (d.kind != decisions::Kind::Merge || w.waiting)));
        if about {
            self.round("a session gone", |b, now| b.session_gone(address, now));
        }
    }

    /// A session was seen gone: its decisions leave it once it has been gone
    /// `gone_grace_ms` (asked again by each look), unless its conversation
    /// went on in another terminal meanwhile (`carry_over`): a move to
    /// another space's tab, a reopen after a restart.
    pub fn session_gone_later(&self, address: &str) {
        let now = crate::history::now_ms();
        let since = *lock(&self.gone).entry(address.to_string()).or_insert(now);
        if now.saturating_sub(since) >= self.gone_grace_ms {
            lock(&self.gone).remove(address);
            self.session_gone(address);
        }
    }

    /// The conversation of the session at `from` goes on at `to`: its
    /// decisions are `to`'s (`decisions::Book::carry_over`), and `from`
    /// leaves none when it is gone.
    pub fn carry_over(&self, from: &str, to: &str, space: Option<&str>) {
        lock(&self.gone).remove(from);
        if lock(&self.book).open.iter().any(|d| !d.kind.asks() && d.sessions.iter().any(|w| w.address == from)) {
            self.change(|b, _| {
                if b.carry_over(from, to, space) {
                    eprintln!("[decisions] {from}'s decisions are {to}'s: its conversation went on there");
                }
                Changes::default()
            });
        }
    }

    /// A space has no session left (`merges` false), or was closed or
    /// archived (`merges` true): what was open there is over, its merges
    /// only when it is closed or archived.
    pub fn space_over(&self, space: &str, merges: bool) -> usize {
        let any = lock(&self.book).open.iter().any(|d| d.over_with(space, merges));
        if !any {
            return 0;
        }
        self.round(if merges { "its space is closed" } else { "its space is quiet" }, |b, now| b.space_over(space, merges, now)).closed.len()
    }

    /// A session is blocked on something the tower can't read: a decision
    /// (it counts on the orb and stands in the queue), and whether the user
    /// is told now (`tells`: the first time at a quiet level, every time
    /// while the tower tells everything, as before there were decisions).
    pub fn blocked(&self, space: Option<String>, who: decisions::Who, title: &str) -> bool {
        let raised = self.change(|b, now| b.blocked(space, who, title, now));
        if raised.fresh {
            eprintln!("[decisions] {} (blocked) for the user: {title}", raised.id);
        }
        self.tells(std::slice::from_ref(&raised.id), true)
    }

    /// A session's turn ended waiting on the user: the open decision the
    /// brain raised about it, if there is one, which that wait joins
    /// (`Book::waits_on_raised`). Its id.
    pub fn waits_on_raised(&self, address: &str) -> Option<String> {
        let id = self.change(|b, now| b.waits_on_raised(address, now))?;
        eprintln!("[decisions] {address} waits on {id}, the decision raised about it: no second card");
        Some(id)
    }

    /// A session as the radar sees it, blocked or not: what it was blocked
    /// on is over once it is not.
    pub fn session_blocked(&self, address: &str, blocked: bool) {
        if !blocked && self.says_blocked(address) {
            self.round("a session no longer blocked", |b, now| b.sync_blocked(address, false, now));
        }
    }

    /// What it is blocked on can be read after all: that has a card of its own now.
    pub fn blocked_is_read(&self, address: &str) {
        if self.says_blocked(address) {
            self.round("a prompt that can be read after all", |b, now| b.blocked_is_read(address, now));
        }
    }

    fn says_blocked(&self, address: &str) -> bool {
        lock(&self.book).open.iter().any(|d| d.kind == decisions::Kind::Blocked && d.sessions.iter().any(|w| w.address == address))
    }

    /// The question set `set` was answered in its session's own terminal: the
    /// decision it stood in closes now, as answered (or, while other sessions
    /// still ask the same, its session leaves it), and the state carries it
    /// at once (the Mac's windows, the phone's `decisions` event). Not written
    /// down here: the caller writes the line once it knows what was chosen.
    /// The decisions it was in: (id, over now).
    pub fn answered_in_terminal(&self, set: &str) -> Vec<(String, bool)> {
        if !lock(&self.book).open.iter().any(|d| d.sessions.iter().any(|w| w.question_id.as_deref() == Some(set))) {
            return vec![];
        }
        let out = self.change(|b, now| b.answered_in_terminal(set, now));
        for (id, over) in &out {
            eprintln!("[decisions] {id}: {set} was answered in its terminal{}", if *over { "; the decision is over" } else { "" });
        }
        out
    }

    /// The user's answer to the question set `set` was passed on to its
    /// session by the tower (`with`: how): that session leaves the decision
    /// it stood in, which closes as answered with it when nobody else asks
    /// the same (and is written down). The decisions it was in: (id, over now).
    pub fn passed_on(&self, set: &str, with: &str) -> Vec<(String, bool)> {
        if !lock(&self.book).open.iter().any(|d| d.sessions.iter().any(|w| w.question_id.as_deref() == Some(set))) {
            return vec![];
        }
        let out = self.change(|b, now| b.answered_with(set, with, now));
        for (id, over) in &out {
            eprintln!("[decisions] {id}: {set} was answered through the tower{}", if *over { "; the decision is over" } else { "; others still wait on it" });
            if *over {
                self.record_closed(id);
            }
        }
        out
    }

    /// A question set was settled elsewhere (a PR it asked about merged): the
    /// decision it stood in is answered with `what`.
    pub fn settled(&self, set: &str, what: &str) {
        let ids: Vec<String> = lock(&self.book).open.iter().filter(|d| d.sessions.iter().any(|w| w.question_id.as_deref() == Some(set))).map(|d| d.id.clone()).collect();
        for id in ids {
            let w = what.to_string();
            self.change(|b, now| b.answered(&id, &w, now));
            eprintln!("[decisions] {id}: {what}");
        }
    }

    /// What a decision was answered with, kept on it (open or closed lately).
    pub fn note_answer(&self, id: &str, with: &str) {
        self.change(|b, _| b.note_answer(id, with));
    }

    /// A decision that closed without its line in the record: written now, as any other.
    pub fn record_closed(&self, id: &str) {
        if let Some(d) = self.get(id).filter(|d| d.closed_ms.is_some()) {
            record(&d);
        }
    }

    /// The user typed `words` in the terminal of `address`: each card a
    /// brain raised that it waits on is weighed (`settles`: do the words
    /// settle it?), and one they settle closes, answered there, and is
    /// written down. Off the caller's thread: the weighing is a model call.
    /// `asked`: the question it had open there, which the words answer first (none: empty).
    pub fn typed_in(&self, address: &str, name: &str, asked: &str, words: &str) {
        self.settles_raised(address, name, asked, words, "in its terminal");
    }

    /// The user answered the question `address`'s session asked at the end
    /// of its turn (on its card) with `words`: each card a brain raised that
    /// it waits on is weighed as `typed_in` weighs words typed there, and
    /// one they settle closes, answered there. 26 Nov: the raise left beside
    /// the answered question sent its first option's words again.
    pub fn answered_its_question(&self, address: &str, name: &str, asked: &str, words: &str) {
        self.settles_raised(address, name, asked, words, "in its own question");
    }

    fn settles_raised(&self, address: &str, name: &str, asked: &str, words: &str, place: &'static str) {
        if lock(&self.book).raised_for(address).is_empty() {
            return;
        }
        let (me, address, name, asked, words) = (self.clone(), address.to_string(), name.to_string(), asked.to_string(), words.to_string());
        std::thread::spawn(move || {
            me.settled_with(&address, &words, place, &|d: &Decision, w: &str| crate::covered::settles_card(&name, &card_text(d), &asked, w));
        });
    }

    /// `typed_in`, weighed by `settles`. The cards it closed.
    pub fn typed_in_with(&self, address: &str, words: &str, settles: &dyn Fn(&Decision, &str) -> anyhow::Result<bool>) -> Vec<String> {
        self.settled_with(address, words, "in its terminal", settles)
    }

    /// The user's `words` to the session at `address` (`place`: where they
    /// gave them), weighed by `settles` against each card raised about it. The cards it closed.
    pub fn settled_with(&self, address: &str, words: &str, place: &str, settles: &dyn Fn(&Decision, &str) -> anyhow::Result<bool>) -> Vec<String> {
        let mut closed = vec![];
        // (Taken first: the book is locked again to close one.)
        let cards = lock(&self.book).raised_for(address);
        for d in cards {
            match settles(&d, words) {
                Ok(true) => {
                    let over = self.change(|b, now| b.settled_there(&d.id, address, place, words, now));
                    eprintln!("[decisions] {}: {address} answered it {place} (\"{}\"){}", d.id, crate::agenda::clip(words, 80), if over == Some(true) { "; the card is over" } else { "" });
                    if over == Some(true) {
                        self.record_closed(&d.id);
                        closed.push(d.id.clone());
                    }
                }
                Ok(false) => eprintln!("[decisions] {}: what the user typed in {address} doesn't settle it", d.id),
                Err(e) => eprintln!("[decisions] {}: couldn't tell whether what the user typed in {address} settles it ({e:#}): it stays", d.id),
            }
        }
        closed
    }

    /// A session as the radar sees it: working on something else (`waiting`
    /// false), or waiting again.
    pub fn session_seen(&self, address: &str, waiting: bool) {
        let moved =
            lock(&self.book).open.iter().any(|d| !d.kind.asks() && d.sessions.iter().any(|w| w.address == address && w.waiting != waiting));
        if moved {
            self.change(|b, _| b.session_waits(address, waiting));
        }
    }

    /// The user was told already of an open decision that names the session
    /// at `address` (one it is blocked on, a question it asks, a raise about
    /// it): what is said of its wait beside it ("is waiting for you") is
    /// only written down.
    pub fn told_for(&self, address: &str) -> bool {
        lock(&self.book).open.iter().any(|d| d.told && !d.held() && d.sessions.iter().any(|w| w.address == address))
    }

    /// An open decision asks the user about the prompt the session at
    /// `address` stands at: its dialog's (`dialogs`: the sets of those it
    /// shows), the one for what the tower can't read, or one a brain raised
    /// about the session since `since_ms` (again, too). The merge of its PR, or what it asked at the
    /// end of a turn, is about something else. One the user put on hold
    /// counts; one the tower itself holds back (it waits for a merge card)
    /// doesn't: nobody has seen it.
    pub fn asks_about_prompt(&self, address: &str, dialogs: &[String], since_ms: u64) -> bool {
        use crate::decisions::Kind;
        lock(&self.book).open.iter().filter(|d| !d.held_by_itself()).any(|d| {
            d.sessions.iter().any(|w| {
                w.address == address
                    && match d.kind {
                        Kind::Permission | Kind::Question => w.question_id.as_ref().is_some_and(|q| dialogs.contains(q)),
                        Kind::Blocked => true,
                        Kind::Choice | Kind::Raised => d.raised_by_a_brain() && d.last_ms >= since_ms,
                        Kind::Merge | Kind::Failed => false,
                    }
            })
        })
    }

    /// The user is asked something about the session at `address`: an open
    /// decision names it. (Not a merge: that waits for nothing in its terminal.)
    pub fn asks_about(&self, address: &str) -> bool {
        lock(&self.book).open.iter().any(|d| d.kind != decisions::Kind::Merge && d.sessions.iter().any(|w| w.address == address))
    }

    /// The open decisions that stand for a question set.
    pub fn for_question(&self, set: &str) -> Vec<String> {
        lock(&self.book)
            .open
            .iter()
            .filter(|d| d.sessions.iter().any(|w| w.question_id.as_deref() == Some(set)))
            .map(|d| d.id.clone())
            .collect()
    }

    /// The answers the user saw on the card of what `set` asks, when it went
    /// away with nobody's answer (`Book::left_open`). None when each answered
    /// several questions: what is asked now may be one.
    pub fn had_answers(&self, set: &QuestionSet) -> Option<Vec<crate::questions::Rec>> {
        let state = super::card::SetState { phase: super::card::Phase::Open, decision: super::card::Decision::Escalated };
        let a = crate::decisions::asked(&QuestionSet { state, coming: None, ..set.clone() })?;
        let b = lock(&self.book);
        let one = |o: &crate::decisions::Opt| match o.answers.as_array()?.as_slice() {
            [a] => Some(crate::questions::Rec { label: o.label.clone(), why: o.why.clone(), choice: a["choice"].clone() }),
            _ => None,
        };
        let had: Option<Vec<_>> = b.left_open(&a, crate::history::now_ms())?.options.iter().map(one).collect();
        had.filter(|h| !h.is_empty())
    }

    /// The open merge decisions that list any of these PRs.
    pub fn for_prs(&self, prs: &[Pr]) -> Vec<String> {
        let keys: Vec<String> = prs.iter().map(Pr::key).collect();
        lock(&self.book).open.iter().filter(|d| d.prs.iter().any(|p| keys.contains(&p.key))).map(|d| d.id.clone()).collect()
    }

    /// Whether the user is told now of what the decisions `ids` stand for,
    /// and marks them told. At a quiet level: only when one of them hasn't
    /// been told yet (the same key again says nothing). While the tower
    /// tells everything: `loud`, what it did before there were decisions.
    /// Never when their spaces are muted, nor when they are on hold. No
    /// decision stands for it: `loud`.
    pub fn tells(&self, ids: &[String], loud: bool) -> bool {
        let spaces = (self.muted)();
        let (known, first, muted) = {
            let mut b = lock(&self.book);
            let (mut known, mut first, mut muted) = (false, false, true);
            for id in ids {
                // On hold: not said, and not marked told (it is told once it comes back).
                if b.find(id).is_some_and(|d| d.held() && d.closed_ms.is_none()) {
                    known = true;
                    continue;
                }
                if let Some(f) = b.claim_told(id) {
                    known = true;
                    first |= f;
                    muted &= b.find(id).is_some_and(|d| in_muted(d, &spaces));
                }
            }
            if first {
                self.save(&b);
            }
            (known, first, muted)
        };
        if !known {
            return loud;
        }
        if muted {
            return false;
        }
        if (self.level)().quiet() { first } else { loud }
    }

    /// Whether the user is told now that these PRs wait for their merge
    /// (`tells`, for their merge decisions). PRs no decision stands for (the
    /// user dismissed theirs) are said only while the tower tells everything.
    pub fn tells_merge(&self, prs: &[Pr], loud: bool) -> bool {
        let ids = self.for_prs(prs);
        if ids.is_empty() {
            // Telling everything: said now, as it always was.
            if !(self.level)().quiet() {
                return loud;
            }
            // No merge card yet (its review runs, it isn't ready): the user is told once, when the card comes.
            let mut later = lock(&self.tell_on_card);
            later.extend(prs.iter().filter(|p| p.open()).map(|p| p.key()));
            return false;
        }
        self.tells(&ids, loud)
    }

    /// At start: what is open was told by the run before (or comes from
    /// before there were decisions). Nothing is said again for it.
    pub fn told_all(&self) {
        self.change(|b, _| b.open.iter_mut().for_each(|d| d.told = true));
    }

    /// A decision by its id: an open one, else one that closed lately.
    pub fn get(&self, id: &str) -> Option<Decision> {
        lock(&self.book).find(id).cloned()
    }

    /// The open decision kept under `key`.
    #[cfg(test)]
    pub fn open_by_key(&self, key: &str) -> Option<Decision> {
        lock(&self.book).open.iter().find(|d| d.key == key).cloned()
    }

    /// The user answered it (`with`: the option's label, or their words).
    pub fn answered(&self, id: &str, with: &str) -> Option<Decision> {
        let d = self.change(|b, now| b.answered(id, with, now))?;
        eprintln!("[decisions] {id} answered: {with}");
        record(&d);
        Some(d)
    }

    /// The request that makes an answered decision's answer a standing rule
    /// (`decisions::rule_for`), and the space to ask it in. `answer`: what it
    /// was answered with, when the caller knows better than the decision
    /// does (a question answered through its dialog's own steps).
    pub fn rule_of(&self, id: &str, answer: Option<&str>) -> Result<(String, Option<String>), Refused> {
        let Some(d) = self.get(id) else { return Err(Refused::Unknown(id.to_string())) };
        if d.closed_ms.is_none() && d.state == State::Open {
            return Err(Refused::Bad(format!("{id} isn't answered yet: answer it first")));
        }
        let answer = answer.map(str::trim).filter(|a| !a.is_empty()).unwrap_or(d.answer.trim());
        match decisions::rule_for(d.kind, &d.why, &d.title, d.space.as_deref(), answer) {
            Some(text) => Ok((text, d.space.clone())),
            None if answer.is_empty() && matches!(d.kind, decisions::Kind::Question | decisions::Kind::Choice) => {
                Err(Refused::Failed("the tower doesn't know what it was answered with: send {\"answer\": \"<the answer>\"}".into()))
            }
            None => Err(Refused::Failed("no rule is made of this one: only of a question or a choice, and never of a deploy, a delete, production data, secrets or money".into())),
        }
    }

    /// The user dismissed it.
    pub fn dismiss(&self, id: &str) -> Result<Decision> {
        let d = self.change(|b, now| b.dismiss(id, now))?;
        eprintln!("[decisions] {id} dismissed: {}", d.title);
        record(&d);
        Ok(d)
    }

    /// `who` raised it, new or `joined` to an open one (`Book::take_back` goes by it).
    pub fn note_raiser(&self, id: &str, who: &str, joined: bool) {
        self.change(|b, _| b.note_raiser(id, who, joined));
    }

    /// The tower `who` takes back its own raise, because `why`: written down
    /// with both, and no session hears of it.
    pub fn take_back_raise(&self, id: &str, who: &str, why: &str) -> Result<Decision, String> {
        let d = self.change(|b, now| b.take_back(id, who, why, now))?;
        eprintln!("[decisions] {id} taken back by {who}: {} ({})", d.title, d.answer);
        record(&d);
        Ok(d)
    }

    /// `tower decisions`: the queue in order. No space: the main queue (muted
    /// spaces left out). `space` (its name, or a part): that space's, muted
    /// or not. `all`: the last ones that closed too, newest first.
    pub fn list(&self, space: Option<&str>, all: bool) -> Value {
        let space = space.map(str::trim).filter(|s| !s.is_empty()).map(|want| {
            let b = lock(&self.book);
            let known: Vec<String> = b.open.iter().chain(b.closed.iter()).filter_map(|d| d.space.clone()).collect();
            crate::spaces::resolve(want, &known).unwrap_or_else(|| want.to_string())
        });
        self.listed(space.as_deref(), all)
    }

    /// `list`, for the space of exactly that name (any case): the phone
    /// names a space whole, and never gets another one's that starts alike.
    pub fn listed(&self, space: Option<&str>, all: bool) -> Value {
        let now = crate::history::now_ms();
        let b = lock(&self.book);
        let muted = (self.muted)();
        // Its name as the decisions there spell it, when any is known.
        let space = space.map(str::trim).filter(|s| !s.is_empty()).map(|s| {
            let known = b.open.iter().chain(b.closed.iter()).find(|d| d.in_space(s)).and_then(|d| d.space.clone());
            known.unwrap_or_else(|| s.to_string())
        });
        let wanted = |d: &Decision| match &space {
            Some(s) => d.in_space(s),
            None => !in_muted(d, &muted),
        };
        let list: Vec<Value> = b.ordered(now).into_iter().filter(|d| wanted(d) && !d.held()).map(|d| d.view(in_muted(d, &muted))).collect();
        // On hold: listed apart, not counted.
        let held: Vec<Value> = held_views(&b, &muted).into_iter().filter(|v| b.find(v["id"].as_str().unwrap_or("")).is_some_and(wanted)).collect();
        // Answers that wait for their session's turn to end: each can be taken back.
        let waiting: Vec<Value> = self.shared.with(|s| s.answers_waiting.clone()).into_iter().filter(|v| space.is_none() || v["space"].as_str().is_some_and(|s| space.as_deref().is_some_and(|w| w.eq_ignore_ascii_case(s)))).collect();
        let mut v = json!({ "space": space, "count": list.len(), "decisions": list, "on_hold": held, "answers_waiting": waiting });
        // (Of no space yet, so listed in each.)
        if !b.holds_ahead.is_empty() {
            v["holds_ahead"] = json!(b.holds_ahead.values().collect::<Vec<_>>());
        }
        let unkept = self.unkept.load(std::sync::atomic::Ordering::SeqCst);
        if unkept && !(b.marks_owed.is_empty() && b.holds_ahead.is_empty()) {
            v["unkept"] = NOWHERE.into();
        }
        if all {
            // Those that are over go without all there was to read (each may be pages long): one of them by its id has it.
            let over = |d: &Decision| {
                let mut v = d.view(in_muted(d, &muted));
                v["full"] = json!("");
                v
            };
            v["closed"] = Value::Array(b.closed.iter().rev().filter(|d| wanted(d)).map(over).collect());
        }
        v
    }

    /// A decision as the state carries it: an open one, else one that closed lately.
    pub fn view(&self, id: &str) -> Option<Value> {
        let muted = (self.muted)();
        lock(&self.book).find(id).map(|d| d.view(in_muted(d, &muted)))
    }

    /// From now on: the queue's order moves with time (and a space may be
    /// muted meanwhile), and a session that ended without the radar seeing
    /// it (while the tower was down) leaves its decisions.
    pub fn start(&self) {
        let me = self.clone();
        thread::Builder::new()
            .name("decisions".into())
            .spawn(move || {
                let mut round: u64 = 0;
                loop {
                    thread::sleep(Duration::from_secs(30));
                    if round.is_multiple_of(4) {
                        me.look();
                    }
                    round += 1;
                    me.refresh();
                }
            })
            .ok();
    }

    /// Asks Herdr about every session a decision names.
    fn look(&self) {
        let mut sessions: Vec<String> =
            lock(&self.book).open.iter().filter(|d| !d.kind.asks()).flat_map(|d| d.sessions.iter().map(|w| w.address.clone())).collect();
        sessions.sort();
        sessions.dedup();
        for a in sessions {
            match hc::lookup(&a) {
                hc::Lookup::Found(t) if t["state"] == "live" => {
                    lock(&self.gone).remove(&a);
                    self.session_seen(&a, hc::status(&t) != hc::SessionStatus::Working)
                }
                hc::Lookup::Found(_) | hc::Lookup::Gone => self.session_gone_later(&a),
                hc::Lookup::Unreachable(_) => {}
            }
        }
    }
}

#[cfg(test)]
impl Decisions {
    /// Decisions kept nowhere, for a tower that tells this much.
    pub fn telling(shared: Shared, level: fn() -> Level) -> Decisions {
        Decisions { level, ..Decisions::new(shared) }
    }

    /// The one merge card there is.
    pub fn merge_card(&self) -> String {
        self.open_merges()[0].0.clone()
    }

    /// With these spaces muted (as `spaces.json` would say).
    pub fn muted_by(mut self, muted: impl Fn() -> Vec<String> + Send + Sync + 'static) -> Decisions {
        self.muted = Arc::new(muted);
        self
    }
}

/// What an answer to a decision is carried out with, beyond the decisions
/// themselves: the daemon's question sets, its send queue and its agenda
/// ledger (tests give their own, so nothing is typed anywhere).
pub struct Carry<'a> {
    pub asks: &'a Asks,
    /// Queues an instruction for a session, as work handed out:
    /// `{"session", "name", "queue_id", "sent"}`.
    pub send: &'a dyn Fn(&str, &str) -> Result<Value>,
    /// A `tower agenda` command, by the daemon's ledger.
    pub agenda: &'a dyn Fn(&crate::agenda::Cmd) -> crate::protocol::Response,
    /// Puts back (or lets go) what a restart closed: what was done.
    pub reopen: &'a dyn Fn(&crate::reopen::Pick) -> Result<Value>,
    /// The sessions waiting for an account: on at the reset (true), or let go.
    pub accounts: &'a dyn Fn(bool) -> Result<Value>,
    /// A plan's question answered by the user (plan, question, answer): written into the plan.
    pub plan: &'a dyn Fn(&str, &str, &str) -> Result<Value>,
}

/// Whether the answer just given can be made a rule, and the request that
/// would make it one: `{"can": bool, "text": "<the request>" or null}`.
fn rule_view(d: &Decision, answer: &str) -> Value {
    let text = decisions::rule_for(d.kind, &d.why, &d.title, d.space.as_deref(), answer);
    json!({ "can": text.is_some(), "text": text })
}

/// What whoever looks into an update reads: its card, and what the user wrote on it, which may say more than yes.
fn to_look_into(d: &Decision, body: &Value, label: &str) -> String {
    if body["choice"].is_u64() { d.read().to_string() } else { format!("{}\n\nThe user, on its card: {label}", d.read()) }
}

/// Where an answer went that the queue took (`Carry::send`'s word).
fn queued_to(sent: &Value) -> Option<decisions::Via> {
    let s = |k: &str| sent[k].as_str().unwrap_or("").to_string();
    Some(decisions::Via { session: s("session"), name: s("name"), question: None, queue: Some(sent["queue_id"].as_u64().filter(|n| *n > 0)?) })
}

/// Why an answer to a decision (or its dismissal) was refused. As a
/// sentence it is what `tower answer` prints; the phone API gives each its
/// own status and code.
#[derive(Debug, Clone, PartialEq)]
pub enum Refused {
    // (`rule_of` says `Bad` for one that isn't answered yet, `Failed` for one no rule is made of.)
    /// No decision has that id.
    Unknown(String),
    /// It is over already (`state`: answered, dismissed or stopped).
    Closed { id: String, state: State },
    /// A merge is its PR's own flow: nothing merges by an answer.
    Merge(String),
    /// The answer doesn't fit the decision (no such option, no words, answers that don't read).
    Bad(String),
    /// The answer isn't there any more, or is another one now.
    Changed(String),
    /// Its card had only just come up when it was pressed (`crate::pressed`).
    Soon(crate::pressed::Soon),
    /// None of its question sets took the answer: (session, why) each.
    Questions(Vec<(String, String)>),
    /// It fits, and couldn't be carried out (the queue, the agenda ledger).
    Failed(String),
    /// It was put on hold, and all of what it merges was merged or closed before that: which, in words.
    TooLate(String),
    /// It is over, so it isn't on hold itself, but the merge it asked for waits as the user said: what to tell them.
    MergeWaits(String),
    /// Its answer isn't taken back (`take_back`), and why.
    NotBack { id: String, why: super::asks::NotBack },
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Unknown(id) => write!(f, "no decision {id} (`tower decisions` lists them)"),
            Refused::NotBack { id, why } => f.write_str(&why.say(id)),
            Refused::Closed { id, state } => write!(f, "already answered: {id} is {} already", state.word()),
            Refused::Merge(why) | Refused::Bad(why) | Refused::Changed(why) | Refused::Failed(why) | Refused::TooLate(why) | Refused::MergeWaits(why) => f.write_str(why),
            Refused::Soon(_) => f.write_str(crate::pressed::TOO_SOON),
            Refused::Questions(errors) => f.write_str(&errors.iter().map(|(session, why)| format!("{session}: {why}")).collect::<Vec<_>>().join("; ")),
        }
    }
}

/// Whether an answer's body is something tapped, not words typed or said.
fn tapped(body: &Value) -> bool {
    let answers = if body.is_array() { body.as_array() } else { body.get("answers").and_then(Value::as_array) };
    match answers {
        Some(a) => a.iter().any(|x| x["choice"].is_u64() || x["choice"]["options"].as_array().is_some_and(|o| !o.is_empty())),
        None => body.get("choice").is_some_and(Value::is_u64),
    }
}

impl Decisions {
    /// Whether an answer was meant for this card (`crate::pressed`): `target`
    /// is a decision, a question set or a PR; `body` as it was sent, with who
    /// sends it (`by`) and how long the card stood still for them (`shown_ms`).
    pub fn meant(&self, target: &str, body: &Value) -> Result<(), Refused> {
        // A merge is always a tap. Its button came up for this very PR when its token was given out (`token_ms`),
        // for an app that doesn't say how long. (The app's own sheet takes no tap for 600 ms after its look, and
        // has no Merge button on a refusal: what it lets through goes in here too.)
        let merge = target.contains('#');
        if !merge && !tapped(body) {
            return Ok(());
        }
        let by = body["by"].as_str().unwrap_or("").trim();
        let d = self.card_of(target);
        let card = d.as_ref().map_or(target, |d| d.id.as_str());
        // The question and the answer's words, as the card has them now.
        let asked = d.as_ref().map(|d| d.title.as_str());
        let words = d.as_ref().and_then(|d| d.options.get(body["choice"].as_u64()? as usize)).map(|o| o.label.as_str());
        let press = crate::pressed::Press {
            by,
            card,
            what: if merge { target.to_string() } else { json!([body.get("choice"), body.get("answers"), body.as_array(), asked, words]).to_string() },
            shown_ms: body.get("shown_ms").and_then(Value::as_u64).or(body["token_ms"].as_u64().filter(|ms| *ms < 600)),
        };
        lock(&self.presses).take(&press, crate::pressed::now()).map_err(|soon| {
            eprintln!("[decisions] {card}: an answer from {by} not carried out: its card was up {} ms, {} at least", soon.shown_ms, soon.need_ms);
            Refused::Soon(soon)
        })
    }

    /// The open decision that is `target`, asks it or merges it.
    fn card_of(&self, target: &str) -> Option<Decision> {
        let b = lock(&self.book);
        b.open.iter().find(|d| d.id == target || d.sessions.iter().any(|w| w.question_id.as_deref() == Some(target)) || d.prs.iter().any(|p| p.key == target)).cloned()
    }

    /// `tower answer <decision>` (the Mac's cards, the phone): a question's
    /// decision answers its question sets (every session that asks it); a
    /// raised one sends the chosen words to its waiting sessions through
    /// the queue, as an instruction; a failed task is sent again or
    /// dropped. A merge isn't answered here.
    pub fn answer_with(&self, id: &str, body: &Value, submit: bool, with: &Carry) -> Result<Value, Refused> {
        use decisions::Act;
        let Some(d) = self.get(id) else { return Err(Refused::Unknown(id.to_string())) };
        if d.closed_ms.is_some() {
            return Err(Refused::Closed { id: id.to_string(), state: d.state });
        }
        let act = match decisions::act(&d, body, submit) {
            Ok(a) => a,
            Err(e) if d.kind == decisions::Kind::Merge => return Err(Refused::Merge(format!("{e:#}"))),
            Err(e) => return Err(Refused::Bad(format!("{e:#}"))),
        };
        self.meant(id, body)?;
        // Who answers it, as its sender says (the Mac, a phone, a terminal), kept on the card and in the record.
        if let Some(by) = body.get("by").and_then(Value::as_str).filter(|b| !b.trim().is_empty()) {
            self.change(|b, _| b.note_by(id, by));
        }
        // An option by its number, from a sender that says what it showed there: still that one.
        if let (Some(n), Some(label)) = (body.get("choice").and_then(Value::as_u64), body.get("label").and_then(Value::as_str))
            && d.options.get(n as usize).is_some_and(|o| o.label.trim() != label.trim())
        {
            return Err(Refused::Changed(format!("Not sent: this card changed since it was shown. Its answer {} is “{}” now. Please look again.", n + 1, d.options[n as usize].label.trim())));
        }
        // And what goes in with it, from one that says what the card showed there (`Decision::sends_now`).
        if let (Some(n), Some(shown)) = (body.get("choice").and_then(Value::as_u64), body.get("sends").filter(|s| !s.is_null()))
            && !d.sends_still(n as usize, shown)
        {
            return Err(Refused::Changed(format!("Not sent: this card changed since it was shown. What its answer {} sends is another text now. Please look again.", n + 1)));
        }
        match act {
            Act::Questions { sets, answers, submit } => {
                let answers: Vec<crate::questions::Answer> = match serde_json::from_value(answers) {
                    Ok(a) => a,
                    Err(e) => return Err(Refused::Bad(format!("answers: {e}"))),
                };
                // Only where it means what the card showed: another session may ask the same in a dialog that offers other answers.
                let open: Vec<crate::questions::QuestionSet> = sets.iter().filter_map(|(_, set)| with.asks.get(set)).collect();
                let (take, skipped) = match decisions::takers(&d, body, &open) {
                    Ok(t) => t,
                    Err(why) => return Err(Refused::Changed(why)),
                };
                let (mut answered, mut errors, mut via, mut first) = (vec![], skipped, vec![], None);
                for (session, set) in sets.iter().filter(|(_, set)| take.iter().any(|t| &t.id == set) || !open.iter().any(|o| &o.id == set)) {
                    match with.asks.answer(set, &answers, submit) {
                        Ok(s) => {
                            // (Its card is open again already, for another answer the user gave meanwhile: not this one's any more.)
                            if with.asks.waits_for_another(set) {
                                answered.push(json!({ "session": session, "question": s.id, "status": s.status }));
                                continue;
                            }
                            via.push(decisions::Via { session: s.session.clone(), name: s.name.clone(), question: Some(s.id.clone()), queue: None });
                            answered.push(json!({ "session": session, "question": s.id, "status": s.status }));
                        }
                        Err(e) => {
                            first = first.or(e.downcast_ref::<super::asks::FirstThere>().map(|f| f.0.clone()));
                            errors.push((session.clone(), format!("{e:#}")));
                        }
                    }
                }
                if answered.is_empty() {
                    return Err(first.map_or(Refused::Questions(errors), Refused::Changed));
                }
                let noted = !via.is_empty();
                if noted {
                    self.change(|b, _| b.note_via(id, via));
                }
                with.asks.refresh_waiting();
                // Its sets close as their dialogs go, and the decision with them.
                let state = self.get(id).map(|d| d.state).filter(|s| *s != State::Open).unwrap_or(State::Answering);
                let errors: Vec<String> = errors.iter().map(|(session, why)| format!("{session}: {why}")).collect();
                // What it was answered with, in words, when the answer says so: kept, to be made a rule.
                let said = match (body["choice"].as_u64(), body["other"].as_str()) {
                    (Some(n), _) => d.options.get(n as usize).map(|o| o.label.clone()),
                    (None, Some(words)) => Some(words.trim().to_string()),
                    _ => None,
                }
                .filter(|l| !l.is_empty());
                if let Some(label) = said.as_ref().filter(|_| noted) {
                    self.change(|b, _| b.note_answer(id, label));
                }
                let rule = rule_view(&d, said.as_deref().unwrap_or(""));
                Ok(json!({ "ok": true, "id": id, "state": state.word(), "answered": answered, "errors": errors, "rule": rule }))
            }
            Act::Send { to, text, label } => {
                let (mut sent, mut errors, mut got, mut missed) = (vec![], vec![], vec![], vec![]);
                for w in &to {
                    match (with.send)(&w.address, &text) {
                        Ok(v) => {
                            sent.push(v);
                            got.push(w.address.clone());
                        }
                        Err(e) => {
                            errors.push(format!("{}: {e:#}", w.address));
                            missed.push((w.address.clone(), format!("{e:#}")));
                        }
                    }
                }
                if sent.is_empty() && !to.is_empty() {
                    return Err(Refused::Failed(format!("its answer couldn't be sent: {}", errors.join("; "))));
                }
                self.change(|b, _| b.note_via(id, sent.iter().filter_map(queued_to).collect()));
                // (Before the card closes: at no moment has nobody the answer.)
                if to.is_empty() {
                    self.change(|b, now| b.reached_nobody(id, &label, now));
                }
                self.answered(id, &label);
                if !missed.is_empty() {
                    self.missed(&d, &label, &got, &missed);
                }
                let rule = rule_view(&d, &label);
                Ok(json!({ "ok": true, "id": id, "state": "answered", "answer": label, "sent": sent, "errors": errors, "rule": rule }))
            }
            Act::Requeue { task, text } => {
                let r = (with.agenda)(&crate::agenda::Cmd { action: "requeue".into(), target: task.clone(), text: decisions::again(&text), card: id.into(), asked_ms: d.asked_ms(), ..Default::default() });
                if !r.ok {
                    return Err(Refused::Failed(r.error.unwrap_or_default()));
                }
                self.answered(id, if text.is_empty() { "try again" } else { &text });
                Ok(json!({ "ok": true, "id": id, "state": "answered", "task": task, "requeued": r.state }))
            }
            Act::Abandon { task } => {
                let r = (with.agenda)(&crate::agenda::Cmd {
                    action: "abandon".into(),
                    target: task.clone(),
                    text: "the user dropped it after it failed again".into(),
                    ..Default::default()
                });
                if !r.ok {
                    return Err(Refused::Failed(r.error.unwrap_or_default()));
                }
                self.answered(id, "dropped");
                Ok(json!({ "ok": true, "id": id, "state": "answered", "task": task, "abandoned": r.state }))
            }
            Act::Reopen { pick, label } => {
                let done = match (with.reopen)(&pick) {
                    Ok(v) => v,
                    Err(e) => return Err(Refused::Failed(format!("{e:#}"))),
                };
                self.answered(id, &label);
                Ok(json!({ "ok": true, "id": id, "state": "answered", "answer": label, "reopen": done }))
            }
            Act::Plan { plan, question, answer, label } => {
                let done = match (with.plan)(&plan, &question, &answer) {
                    Ok(v) => v,
                    Err(e) => return Err(Refused::Failed(format!("{e:#}"))),
                };
                self.answered(id, &label);
                Ok(json!({ "ok": true, "id": id, "state": "answered", "answer": label, "plan": done }))
            }
            Act::PrNote { to, prs, text } => {
                let (mut sent, mut errors, mut reached, mut missed) = (vec![], vec![], vec![], vec![]);
                for (address, words) in &to {
                    match (with.send)(address, words) {
                        Ok(v) => {
                            sent.push(v);
                            reached.push(address.clone());
                        }
                        Err(e) => {
                            errors.push(format!("{address}: {e:#}"));
                            missed.push((address.clone(), format!("{e:#}")));
                        }
                    }
                }
                if !reached.is_empty() && !missed.is_empty() {
                    self.missed(&d, &text, &reached, &missed);
                }
                if reached.is_empty() {
                    return Err(Refused::Failed(format!("it couldn't be sent: {}", errors.join("; "))));
                }
                let by = body.get("by").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let note = decisions::PrNote { text: text.clone(), prs: prs.clone(), to: reached.clone(), by, at_ms: crate::history::now_ms() };
                self.change(|b, _| b.note_pr(id, note));
                // The card stays open: the merge is still the user's.
                let state = self.get(id).map(|d| d.state).unwrap_or(State::Open);
                Ok(json!({ "ok": true, "id": id, "state": state.word(), "note": text, "prs": prs, "to": reached, "sent": sent, "errors": errors }))
            }
            Act::Always { kind, yes, label } => {
                // (Written before the card closes: one that couldn't be stays to be tried again.)
                let rule = match with.asks.always(&kind, yes) {
                    Ok(v) => v,
                    Err(e) => return Err(Refused::Failed(format!("{e:#}"))),
                };
                self.answered(id, &label);
                Ok(json!({ "ok": true, "id": id, "state": "answered", "answer": label, "behavior": rule }))
            }
            // (Not put aside: the card stays, with why.)
            Act::Unread { file, without: true, label } => {
                let done = match super::unread::go_on_without(&file) {
                    Ok(v) => v,
                    Err(e) => return Err(Refused::Failed(format!("{e:#}"))),
                };
                self.answered(id, &label);
                Ok(json!({ "ok": true, "id": id, "state": "answered", "answer": label, "file": done }))
            }
            Act::Unread { label, .. } | Act::Noted { label } => {
                // (Nothing is done for its own answer. What they write is for a tower to act on.)
                if !body["choice"].is_u64() {
                    self.change(|b, now| b.reached_nobody(id, &label, now));
                }
                self.answered(id, &label);
                Ok(json!({ "ok": true, "id": id, "state": "answered", "answer": label }))
            }
            Act::ClaudeCode { look: false, .. } => match self.dismiss(id) {
                Ok(d) => Ok(json!({ "ok": true, "id": id, "state": d.state.word() })),
                Err(e) => Err(Refused::Failed(format!("{e:#}"))),
            },
            Act::ClaudeCode { version, look: true, label } => {
                // A finding in the tower's own repo, which the main tower publishes and opens a space for.
                let note = |text: &str| super::brains::note(None, text, true);
                let book = crate::findings::path();
                let s = crate::spaces::load();
                let read = to_look_into(&d, body, &label);
                let filed = match crate::claude_code::look_into_at(&book, &version, &read, crate::claude_code::own_repo(), |space| crate::findings::space_open(&s, space), &note, crate::history::now_ms()) {
                    Ok(v) => v,
                    Err(e) => return Err(Refused::Failed(format!("{e:#}"))),
                };
                self.answered(id, &label);
                Ok(json!({ "ok": true, "id": id, "state": "answered", "answer": label, "finding": filed }))
            }
            Act::Accounts { wait, label } => {
                self.answered(id, &label);
                let done = match (with.accounts)(wait) {
                    Ok(v) => v,
                    Err(e) => return Err(Refused::Failed(format!("{e:#}"))),
                };
                Ok(json!({ "ok": true, "id": id, "state": "answered", "answer": label, "accounts": done }))
            }
        }
    }

    /// A plan's question in the user's queue (`decisions::PlanAsk`): its
    /// card's id, and whether the user is told now (the first time).
    pub fn plan_question(&self, a: decisions::PlanAsk) -> (String, bool) {
        let raised = self.change(|b, now| b.plan_question(a, now));
        if raised.fresh {
            eprintln!("[decisions] {} (plan question) for the user", raised.id);
        }
        let told = raised.fresh && self.tells(std::slice::from_ref(&raised.id), true);
        (raised.id, told)
    }

    /// The open card of a plan's question (no plan named: of any).
    pub fn plan_card(&self, plan: &str, question: &str) -> Option<String> {
        let (plan, question) = (plan.trim(), question.trim());
        let names = |d: &&Decision| decisions::plan_of_key(&d.key).is_some_and(|(p, q)| (plan.is_empty() || p == plan) && q.eq_ignore_ascii_case(question));
        lock(&self.book).open.iter().find(names).map(|d| d.id.clone())
    }

    /// A plan question's card is over: answered elsewhere (the brain, the
    /// CLI), with `with`. Nothing when it isn't open.
    pub fn plan_answered(&self, plan: &str, question: &str, with: &str) -> Option<Decision> {
        let key = decisions::plan_key(plan, question);
        let id = lock(&self.book).open.iter().find(|d| d.key == key).map(|d| d.id.clone())?;
        self.answered(&id, with)
    }

    /// A plan's question cards follow its questions as they are now
    /// (`decisions::Book::plan_follow`): moved with a renumbered one, over
    /// with one the plan no longer asks (or answered meanwhile).
    pub fn plan_follow(&self, plan: &str, questions: &[(String, Option<String>)]) -> (Vec<(String, String, String)>, usize) {
        let (moved, over) = self.change(|b, now| b.plan_follow(plan, questions, "the plan no longer asks it", now));
        for (id, from, to) in &moved {
            eprintln!("[decisions] {id}: plan {plan}'s {from} is {to} now: the card follows it");
        }
        for d in &over {
            eprintln!("[decisions] {}: plan {plan} no longer asks it: out of the queue", d.id);
            record(d);
        }
        (moved, over.len())
    }

    /// A plan is closed: its cards still open (its questions, a revision) are over.
    pub fn plan_over(&self, plan: &str) -> usize {
        let prefix = format!("{}{}:", decisions::PLAN_KEY, plan.trim());
        let ids: Vec<String> = lock(&self.book).open.iter().filter(|d| d.key.starts_with(&prefix)).map(|d| d.id.clone()).collect();
        for id in &ids {
            if let Some(d) = self.change(|b, now| b.close(id, State::Stopped, now)) {
                record(&d);
            }
        }
        ids.len()
    }

    /// The card offering back what a restart closed, as it should stand
    /// now (None: nothing left, an open one stops). Its id, and whether
    /// the user is told now (the first time, as a raise is).
    pub fn offer_reopen(&self, offer: Option<crate::reopen::Offer>) -> Option<(String, bool)> {
        let had = lock(&self.book).open.iter().find(|d| d.key == decisions::REOPEN_KEY).map(|d| (d.title.clone(), d.detail.clone(), d.options.clone()));
        let same = match (&had, &offer) {
            (None, None) => return None,
            (Some((title, detail, options)), Some(o)) => {
                *title == o.title && *detail == decisions::detail_cut(&o.detail, false) && options.iter().map(|x| &x.label).eq(o.options.iter().map(|x| &x.0))
            }
            _ => false,
        };
        let raised = if same {
            lock(&self.book).open.iter().find(|d| d.key == decisions::REOPEN_KEY).map(|d| Raised { id: d.id.clone(), fresh: false, folded: false, count: d.count, waiting: 0 })
        } else {
            self.change(|b, now| b.reopen(offer, now))
        };
        let raised = raised?;
        if raised.fresh {
            eprintln!("[decisions] {} (reopen) for the user: what the restart closed", raised.id);
        }
        let told = raised.fresh && self.tells(std::slice::from_ref(&raised.id), true);
        Some((raised.id, told))
    }

    /// The card saying every Claude account is out (`crate::failover`), as
    /// it should stand now (None: nothing waits, an open one stops). Its id,
    /// and whether the user is told now (the first time, as a raise is).
    pub fn offer_accounts(&self, card: Option<crate::failover::Card>) -> Option<(String, bool)> {
        self.offer_own(decisions::ACCOUNTS_KEY, card, "accounts", "every Claude account is out of usage", |b, c, now| b.accounts_out(c, now))
    }

    /// The card saying Herdr's window isn't answering though Herdr runs
    /// (`super::herdr`), as it should stand now (None: an open one stops).
    /// Its id, and whether the user is told now (the first time).
    pub fn offer_herdr(&self, card: Option<crate::failover::Card>) -> Option<(String, bool)> {
        self.offer_own(decisions::HERDR_KEY, card, "herdr", "Herdr's window isn't answering", |b, c, now| b.herdr_hung(c, now))
    }

    /// The card saying the Mac's disk is almost full (`super::disk`), as it
    /// should stand now (None: an open one stops). Its id, and whether the
    /// user is told now (the first time).
    pub fn offer_disk(&self, card: Option<crate::failover::Card>) -> Option<(String, bool)> {
        self.offer_own(decisions::DISK_KEY, card, "disk", "the Mac's disk is almost full", |b, c, now| b.disk_full(c, now))
    }

    /// Whether that card is open (on hold too).
    pub fn disk_card_open(&self) -> bool {
        lock(&self.book).open.iter().any(|d| d.key == decisions::DISK_KEY)
    }

    /// The card saying the tower's file `file` can't be read (`super::unread`),
    /// as it should stand now (None: an open one stops). Its id, and whether
    /// the user is told now (the first time).
    pub fn offer_unread(&self, file: &str, card: Option<crate::failover::Card>) -> Option<(String, bool)> {
        self.offer_own(&format!("{}{file}", decisions::UNREAD_KEY), card, "unread", "a file of the tower's can't be read", |b, c, now| b.unread(file, c, now))
    }

    /// Whether that card is open (on hold too).
    pub fn unread_card_open(&self, file: &str) -> bool {
        lock(&self.book).open.iter().any(|d| d.key.strip_prefix(decisions::UNREAD_KEY) == Some(file))
    }

    /// The card for a session that isn't as it was after its restart on a
    /// Claude Code update (`super::restart`), by its conversation (None: an
    /// open one stops). Its id, and whether the user is told now.
    pub fn offer_restart(&self, conversation: &str, card: Option<crate::failover::Card>) -> Option<(String, bool)> {
        let key = format!("{}{conversation}", decisions::RESTART_KEY);
        self.offer_own(&key, card, "restart", "a session's Claude Code update didn't go as it should", |b, c, now| b.restarted_wrong(conversation, c, now))
    }

    /// "Always do this?" (`crate::standing`) for a kind of question: its
    /// card's id. Shown in the queue; nothing is said about it.
    pub fn offer_always(&self, kind: &str, card: crate::failover::Card) -> Option<String> {
        self.offer_own(&format!("{}{kind}", decisions::ALWAYS_KEY), Some(card), "always", "always do this?", |b, c, now| b.always(kind, c?, now)).map(|(id, _)| id)
    }

    /// What of Claude Code `version` may touch the tower (`super::claude_code`):
    /// its card, raised, or changed in place while it is open. Its id, and
    /// whether the user is told now (the first time).
    pub fn offer_claude_code(&self, version: &str, card: crate::failover::Card) -> Option<(String, bool)> {
        let key = format!("{}{}", decisions::CLAUDE_CODE_KEY, version.trim());
        self.offer_own(&key, Some(card), "claude-code", "Claude Code changed what the tower reads", |b, c, now| b.claude_code(version, c?, now))
    }

    /// A card of the tower's own (`key`), changed only when its words or options did.
    fn offer_own(
        &self,
        key: &str,
        card: Option<crate::failover::Card>,
        kind: &str,
        what: &str,
        put: impl FnOnce(&mut decisions::Book, Option<crate::failover::Card>, u64) -> Option<Raised>,
    ) -> Option<(String, bool)> {
        let had = lock(&self.book).open.iter().find(|d| d.key == key).map(|d| (d.title.clone(), d.detail.clone(), d.options.clone()));
        let same = match (&had, &card) {
            (None, None) => return None,
            (Some((title, detail, options)), Some(c)) => {
                *title == c.title && *detail == decisions::detail_cut(&c.detail, false) && options.iter().map(|x| &x.label).eq(c.options.iter().map(|x| &x.0))
            }
            _ => false,
        };
        let raised = if same {
            lock(&self.book).open.iter().find(|d| d.key == key).map(|d| Raised { id: d.id.clone(), fresh: false, folded: false, count: d.count, waiting: 0 })
        } else {
            self.change(|b, now| put(b, card, now))
        };
        let raised = raised?;
        if raised.fresh {
            eprintln!("[decisions] {} ({kind}) for the user: {what}", raised.id);
        }
        let told = raised.fresh && self.tells(std::slice::from_ref(&raised.id), true);
        Some((raised.id, told))
    }

    /// The user's answer to the question set `set` isn't in after all, and no
    /// card comes back for it (`Book::other_not_in`).
    pub fn other_not_in(&self, set: &str, how: &str) {
        self.change(|b, _| {
            if let Some(id) = b.of_question(set).map(|d| d.id.clone()) {
                b.other_not_in(&id, how);
            }
        });
    }

    /// The user's answer to the question set `set` stopped on its way into the
    /// dialog of `who` (`why`): its card, which is open still, says so.
    pub fn stopped(&self, set: &str, who: &str, why: &str) {
        self.change(|b, now| {
            if let Some(id) = b.of_question(set).map(|d| d.id.clone()) {
                b.answer_stopped(&id, who, why, now);
            }
        });
    }

    /// The next one went in (filled in, or sent): its card no longer says that one didn't.
    pub fn went_in(&self, set: &str) {
        self.change(|b, _| {
            if let Some(id) = b.of_question(set).map(|d| d.id.clone()) {
                b.answer_went_in(&id);
            }
        });
    }

    /// The answer to the question set `set` was taken back: the decision it
    /// answered waits for the user again, and says so (`why`), asked anew
    /// since `anew` (`asks::Word::anew`). `open`: the question as it is open
    /// again, with its answers: they are on the card in the same moment.
    /// `how`: what became of the answer. False: none did.
    pub fn answer_back(&self, set: &str, open: Option<&QuestionSet>, why: &str, anew: Option<u64>, how: decisions::Reopened) -> bool {
        let id = self.change(|b, now| {
            let d = b.of_question(set)?;
            let (id, was) = (d.id.clone(), d.via.iter().find(|v| v.question.as_deref() == Some(set)).cloned());
            // (Who asks it, the question sets say next: `sync_questions`.)
            let on_it = was.map(|v| decisions::Who { question_id: Some(set.into()), ..decisions::Who::new(&v.session, &v.name) });
            // (One that wasn't answered on its card.)
            let asker = || open.map(|s| decisions::Who { question_id: Some(set.into()), ..decisions::Who::new(&s.session, &s.name) });
            let who: Vec<decisions::Who> = on_it.or_else(asker).into_iter().collect();
            let back = b.answer_back(&id, &who, why, now, how);
            if let Some(s) = open.filter(|_| back) {
                b.offers(&id, s);
            }
            back.then_some(id)
        });
        if let Some(id) = &id {
            self.asks_anew(id, anew);
        }
        id.is_some()
    }

    /// The user took back what they answered `id` with: it asks since `since`.
    fn asks_anew(&self, id: &str, since: Option<u64>) {
        if let Some(since) = since {
            lock(&self.asked).insert(id.to_string(), since);
        }
    }

    /// The decision that was answered with the reply to `set`.
    pub fn answered_by(&self, set: &str) -> Option<String> {
        lock(&self.book).of_question(set).map(|d| d.id.clone())
    }

    /// `tower take-back <decision>`, Undo on its card: what of its answer is
    /// still on its way (a reply that waits for its session's turn to end, an
    /// instruction in the queue: `cancel` takes that out of it) never goes in,
    /// and the decision waits for the user again. `word`: on whose. Refused
    /// when all of it went in already, saying when.
    pub fn take_back_with(&self, id: &str, word: &super::asks::Word, asks: &Asks, cancel: &dyn Fn(u64) -> Result<(), super::asks::NotBack>) -> Result<Value, Refused> {
        use super::asks::NotBack;
        let Some(d) = self.get(id) else { return Err(Refused::Unknown(id.to_string())) };
        let refused = |why: NotBack| Refused::NotBack { id: id.to_string(), why };
        // Its words are still being read: nothing of them went anywhere. They are the user's all
        // the same. (Whose word it is and the end of the reading are one step.)
        let unread = self.change(|b, now| {
            let (typed, words) = b.open.iter().find(|d| d.id == id)?.being_read()?;
            if let Err(why) = word.allows(false, typed) {
                return Some(Err(why));
            }
            b.stop_reading(id);
            if *word != super::asks::Word::Tap {
                b.say_taken(id, &word.why(&words), now);
            }
            Some(Ok(words))
        });
        if let Some(words) = unread {
            let words = words.map_err(refused)?;
            let who: Vec<&str> = d.sessions.iter().map(|w| if w.name.is_empty() { w.address.as_str() } else { w.name.as_str() }).collect();
            let to = if who.is_empty() { format!("\"{}\"", crate::gist::cut_at_word(d.title.trim(), 100)) } else { who.join(" and ") };
            asks.told_back(word, d.sessions.first().map_or("", |w| w.address.as_str()), &to, &words);
            return Ok(json!({ "ok": true, "id": id, "state": "open", "taken_back": [], "went_in": [] }));
        }
        let (mut back, mut waits, mut went) = (vec![], vec![], None);
        let mut words = d.answer.clone();
        for v in &d.via {
            let r = match (&v.question, v.queue) {
                (Some(q), _) => asks.pull(q, word).map(|p| {
                    if words.trim().is_empty() {
                        words = p.text;
                    }
                }),
                // (What is in the queue for a card is the user's word.)
                (None, Some(n)) => word.allows(false, d.closed_ms.unwrap_or(0)).and_then(|_| cancel(n)).map(|_| waits.push(decisions::Who::new(&v.session, &v.name))),
                (None, None) => continue,
            };
            match r {
                Ok(()) => back.push(v.session.clone()),
                Err(NotBack::WentIn(at)) => went = went.max(at),
                Err(why) => return Err(refused(why)),
            }
        }
        if back.is_empty() {
            // (An answer that needed no session went in when it was given.)
            let given = d.closed_ms.filter(|_| d.state.word() == "answered");
            return Err(refused(NotBack::WentIn(went.or(given))));
        }
        if !waits.is_empty() {
            let why = word.why(&d.answer);
            self.change(|b, now| b.answer_back(id, &waits, &why, now, decisions::Reopened::AsItWas));
            self.asks_anew(id, word.anew(d.closed_ms.unwrap_or(0)));
        }
        let who: Vec<&str> = d.via.iter().filter(|v| back.contains(&v.session)).map(|v| if v.name.is_empty() { v.session.as_str() } else { v.name.as_str() }).collect();
        asks.told_back(word, &back[0], &who.join(" and "), &words);
        let went: Vec<&str> = d.via.iter().map(|v| v.session.as_str()).filter(|s| !back.iter().any(|b| b == s)).collect();
        Ok(json!({ "ok": true, "id": id, "state": self.get(id).map(|d| d.state.word()), "taken_back": back, "went_in": went }))
    }

    /// `tower dismiss <decision>`: out of the queue, with nothing sent. A
    /// question's sets are dismissed with it. One that is over already
    /// says how it ended.
    pub fn dismiss_with(&self, id: &str, asks: &Asks) -> Result<Value, Refused> {
        self.dismiss_shown(id, &[], asks)
    }

    /// `dismiss_with`, pressed on a card that showed the question sets
    /// `shown` (empty: it doesn't say). It keeps its id while its session's
    /// dialog changes under it: one the user hasn't seen stays open.
    pub fn dismiss_shown(&self, id: &str, shown: &[String], asks: &Asks) -> Result<Value, Refused> {
        let Some(d) = self.get(id) else { return Err(Refused::Unknown(id.to_string())) };
        let merges = d.kind == decisions::Kind::Merge;
        if d.closed_ms.is_some() {
            // (A merge card that went by itself just before: the tower takes its PR over, say. Their word counts all the same.)
            let says = if merges && d.state == State::Stopped { self.not_behind_their_back(&d) } else { String::new() };
            return Ok(dismissed(id, d.state, &if merges { self.and_kept(says) } else { says }));
        }
        if d.kind.asks() {
            let unseen = d.sessions.iter().filter_map(|w| w.question_id.as_deref()).any(|q| asks.another_than(shown, q));
            if unseen {
                eprintln!("[decisions] {id} asks something else than its card showed: not dismissed");
                return Ok(json!({ "id": id, "state": d.state.word() }));
            }
            let errors: Vec<String> = d
                .sessions
                .iter()
                .filter_map(|w| w.question_id.as_deref().map(|q| (w, q)))
                .filter_map(|(w, q)| asks.dismiss(q).err().map(|e| format!("{}: {e:#}", w.address)))
                .collect();
            // Its sets are gone, and the decision with them; one that couldn't go keeps it.
            return match self.get(id).filter(|d| d.closed_ms.is_none()) {
                None => Ok(json!({ "id": id, "state": "dismissed" })),
                Some(_) if errors.is_empty() => match self.dismiss(id) {
                    Ok(d) => Ok(json!({ "id": id, "state": d.state.word() })),
                    Err(e) => Err(Refused::Failed(format!("{e:#}"))),
                },
                Some(_) => Err(Refused::Failed(errors.join("; "))),
            };
        }
        let says = if merges { self.not_behind_their_back(&d) } else { String::new() };
        match self.dismiss(id) {
            Ok(d) => Ok(dismissed(id, d.state, &if merges { self.and_kept(says) } else { says })),
            Err(e) => Err(Refused::Failed(format!("{e:#}"))),
        }
    }

    /// The user dismisses the merge card `d`: nothing of it is merged until they press for it, by the tower itself or
    /// by a "Merge all" under way. (Before the card goes: in between the tower could take a PR of it over.) What is to
    /// be said of it: what GitHub was merging already.
    fn not_behind_their_back(&self, d: &Decision) -> String {
        let hold = decisions::Hold { since_ms: crate::history::now_ms(), wiped: true, ..Default::default() };
        let theirs = Decision { hold: Some(hold), ..d.clone() };
        if let Some((hears, _)) = self.on_hold.get() {
            hears(&theirs);
        }
        let out: Vec<String> = self.stand(&theirs).and_then(Result::ok).unwrap_or_default().iter().filter(|(out, p)| *out && p.open()).map(|(_, p)| p.key()).collect();
        if out.is_empty() { String::new() } else { format!("GitHub is merging {} at this moment: that came too late for it.", decisions::in_numbers(&out)) }
    }
}

/// What the user hears of a hold or a dismissal that no file could take yet.
pub(super) const NOWHERE: &str = "It couldn't be written down yet (is the disk full?): it counts while this tower runs, and is written once there is room. If the tower stops before that, it is lost: say it again then.";

/// What dismissing the decision `id` answers.
fn dismissed(id: &str, state: State, says: &str) -> Value {
    let mut v = json!({ "id": id, "state": state.word() });
    if !says.is_empty() {
        v["says"] = says.into();
    }
    v
}

/// A decision that is over, written down (kind `decision`, for the record).
/// How long a decision that closed is still named in the state.
const OVER_MS: u64 = 60_000;

/// What closed in the last minute, newest first, and by whom.
fn over_views(book: &Book, now: u64) -> Vec<Value> {
    let mut over: Vec<&Decision> = book.closed.iter().filter(|d| d.closed_ms.is_some_and(|at| now.saturating_sub(at) < OVER_MS)).collect();
    over.sort_by_key(|d| std::cmp::Reverse(d.closed_ms));
    over.into_iter().take(20).map(|d| json!({ "id": d.id, "state": d.state.word(), "by": d.by, "answer": d.answer, "closed_ms": d.closed_ms })).collect()
}

/// The open decisions on hold as the state carries them, newest hold first.
fn held_views(book: &Book, muted: &[String]) -> Vec<Value> {
    // The tower's own holds (a merge raise waiting for its merge card) are no one's to see: the card is what shows.
    let mut held: Vec<&Decision> = book.open.iter().filter(|d| d.held() && !d.held_by_itself()).collect();
    held.sort_by_key(|d| std::cmp::Reverse(d.hold.as_ref().map(|h| h.since_ms).unwrap_or(0)));
    held.into_iter().map(|d| d.view(in_muted(d, muted))).collect()
}

/// What the answer to a hold says beyond "on hold": that its card had gone (`back`), and which of its PRs
/// (each with whether its merge is out) go in, or went, all the same.
fn says_of_hold(prs: &[(bool, Pr)], back: bool) -> String {
    let named = |out: bool| {
        let l: Vec<String> = prs.iter().filter(|(o, p)| p.open() && *o == out).map(|(_, p)| format!("#{}", p.number)).collect();
        match l.as_slice() {
            [] => None,
            [one] => Some(format!("PR {one}")),
            [some @ .., last] => Some(format!("PRs {} and {last}", some.join(", "))),
        }
    };
    let mut says = vec![];
    if let Some(l) = named(false).filter(|_| back) {
        says.push(format!("Its card was gone already. It is back, on hold: only your press merges {l}."));
    }
    if let Some(l) = named(true) {
        says.push(format!("GitHub is merging {l} at this moment: the hold came too late for that. If it doesn't go in, it is on hold."));
    }
    says.extend(prs.iter().filter(|(_, p)| !p.open()).map(|(_, p)| format!("{}.", capital(&decisions::ended_before(p)))));
    says.join(" ")
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// The record's line for a hold (`why` empty), or a decision back from one.
fn record_hold(d: &Decision, why: &str) {
    if cfg!(test) {
        return;
    }
    let who = d.sessions.first().cloned();
    let (status, text) = match &d.hold {
        Some(h) if why.is_empty() => ("on hold", if h.reason.is_empty() { format!("On hold: {}", d.title) } else { format!("On hold: {} (\"{}\")", d.title, h.reason) }),
        _ => ("back", format!("Back from hold: {} ({why})", d.title)),
    };
    let entry = crate::history::Entry {
        kind: "decision".into(),
        id: Some(d.id.clone()),
        session: who.as_ref().map(|w| w.address.clone()),
        name: who.map(|w| w.name).filter(|n| !n.is_empty()),
        space: d.space.clone(),
        status: Some(status.into()),
        why: Some(d.why.clone()).filter(|w| !w.is_empty()),
        text,
        record: true,
        ..Default::default()
    };
    crate::history::later(move || crate::history::append(entry));
}

/// Whether the PR `pr`, which merged, is what a hold's words (`reason`)
/// wait for: one call to the model (the default account, `[brains] model`,
/// as `covered` reads). None: it couldn't say.
fn judge_merged(reason: &str, pr: &Pr) -> Option<bool> {
    let prompt = format!(
        "The user put a decision on hold with these words: <hold>{}</hold>\nThis pull request just merged: <pr>#{} \"{}\" ({} into {}, branch {})</pr>\n\
         Is this pull request what the user said to wait for, so the wait is over? Only when it plainly is. \
         Answer with JSON only: {{\"done\": true|false, \"why\": \"a few words\"}}",
        reason, pr.number, pr.title, pr.repo, pr.base, pr.head
    );
    let out = crate::covered::ask(&prompt).ok()?;
    crate::ticket::parse_reply(&out).ok()?["done"].as_bool()
}

fn record(d: &Decision) {
    // Tests never write the history.
    if cfg!(test) {
        return;
    }
    let entry = entry_of(d);
    crate::history::later(move || crate::history::append(entry));
}

/// The record's line for a decision that is over.
fn entry_of(d: &Decision) -> crate::history::Entry {
    let who = d.sessions.first().cloned();
    // Blocked on what the tower couldn't read, and no longer: the user answered it in its terminal.
    let there = d.kind == decisions::Kind::Blocked && d.state == State::Answered;
    crate::history::Entry {
        source: who.as_ref().filter(|_| there).map(|w| format!("terminal:{}", w.address)).or_else(|| Some(d.by.clone()).filter(|b| !b.is_empty())),
        kind: "decision".into(),
        id: Some(d.id.clone()),
        session: who.as_ref().map(|w| w.address.clone()),
        name: who.map(|w| w.name).filter(|n| !n.is_empty()),
        space: d.space.clone(),
        status: Some(d.state.word().to_string()),
        why: Some(d.why.clone()).filter(|w| !w.is_empty()),
        text: if d.answer.is_empty() { d.title.clone() } else { format!("{} -> {}", d.title, d.answer) },
        record: true,
        ..Default::default()
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::decisions::{Kind, Who};

    /// Answers `id`, what goes to a session through `send`, and nothing else asked for.
    pub fn answered_with(d: &Decisions, asks: &Asks, id: &str, body: &Value, send: &dyn Fn(&str, &str) -> Result<Value>) -> Value {
        let agenda = |_: &crate::agenda::Cmd| -> crate::protocol::Response { panic!("no agenda") };
        let reopen = |_: &crate::reopen::Pick| -> Result<Value> { panic!("no reopen") };
        let accounts = |_: bool| -> Result<Value> { panic!("no accounts") };
        let plan = |_: &str, _: &str, _: &str| -> Result<Value> { panic!("no plan") };
        d.answer_with(id, body, true, &Carry { asks, send, agenda: &agenda, reopen: &reopen, accounts: &accounts, plan: &plan }).unwrap()
    }

    /// "Look into it, but …": whoever looks into the update reads the rest as well.
    #[test]
    fn what_is_written_beside_a_yes_is_read_by_whoever_looks() {
        let d = Decision { detail: "Two new switches.".into(), ..Default::default() };
        assert_eq!(to_look_into(&d, &json!({ "choice": 0 }), "Look into it"), "Two new switches.");
        let all = to_look_into(&d, &json!({ "other": "look into it, the second one first" }), "look into it, the second one first");
        assert!(all.starts_with("Two new switches.") && all.ends_with("look into it, the second one first"), "{all}");
    }

    fn shared() -> Shared {
        Shared::new(super::super::state::State::new("ptt", "test", "test"))
    }

    /// Every button of the tower's cards, pressed: what goes out, to a session,
    /// a task or a plan, is what the card said it sends, or its label. A press
    /// that says what was shown goes in while that is still so, also once another
    /// session has added to a card for the whole account; one that doesn't say it
    /// (an older app) always does.
    #[test]
    fn what_a_press_sends_is_what_its_card_said() {
        let asks = |s: &Shared| crate::daemon::asks::Asks::new(s.clone(), Arc::new(crate::daemon::lan::hub::Hub::default()), "normal");
        let raised = |b: &Decisions, why: &str, text: &str| {
            let options = decisions::options_from(&json!([{ "label": "Yes", "text": "Yes, and tell the kitchen." }, { "label": "Not yet", "text": "" }])).unwrap();
            b.raise(Raise { why: why.into(), options, ..raise("Shop", "t1", text) }).0.id
        };
        let failed = |b: &Decisions| b.change(|b, now| b.failed(decisions::Failure { task: "a3.2".into(), title: "Print the menu".into(), space: None, who: Some(Who::new("t1", "shop")), why: "no paper".into() }, now)).id;
        let plan = |b: &Decisions, question: &str| {
            let options = vec![("Blue".into(), "as in the shop".into(), true), ("Green".into(), String::new(), false)];
            b.plan_question(decisions::PlanAsk { plan: "p1".into(), question: question.into(), space: None, title: "Which colour?".into(), detail: String::new(), options }).0
        };
        type Make<'a> = &'a dyn Fn(&Decisions) -> String;
        let kinds: [(&str, Make, [Option<&str>; 2]); 5] = [
            ("raised", &|b| raised(b, "design", "Put the summer menu online?"), [Some("Yes, and tell the kitchen."), None]),
            ("account", &|b| raised(b, "money", "GitHub Actions billing: the payment failed and no job starts. Go on?"), [Some(""), Some("")]),
            ("failed", &|b| failed(b), [Some("The user says: try it once more."), None]),
            ("plan", &|b| plan(b, "q1"), [Some("Blue (as in the shop)"), None]),
            ("revision", &|b| plan(b, "rev:2"), [None, None]),
        ];
        for (kind, make, want) in kinds {
            for (n, says) in [(0, true), (0, false), (1, true), (1, false)] {
                let want = want[n];
                let s = shared();
                let file = std::env::temp_dir().join(format!("tower-press-{}-{kind}-{n}-{says}.json", std::process::id()));
                let _ = std::fs::remove_file(&file);
                let d = Decisions::at(s.clone(), file.clone());
                let id = make(&d);
                let card = d.get(&id).unwrap();
                let label = card.options[n].label.clone();
                let said = card.view(false)["sends"].as_array().unwrap().iter().find(|e| e["choice"] == n).map(|e| (e["label"].as_str().unwrap().to_string(), e["text"].as_str().unwrap().to_string()));
                assert!(said.as_ref().is_none_or(|(l, _)| *l == label));
                let said = said.map(|(_, text)| text);
                assert_eq!(said.is_some(), want.is_some(), "{kind}, {label}: {said:?}");
                let hear = if kind == "account" {
                    let more = d.raise(Raise { why: "money".into(), detail: "The menu's checks never ran.".into(), ..raise("Bakery", "t2", "GitHub Actions won't start: the payment failed. Go on?") });
                    assert_eq!(more.0.id, id);
                    2
                } else {
                    1
                };
                let out: Mutex<Vec<String>> = Mutex::default();
                let put = |text: &str| out.lock().unwrap().push(text.to_string());
                let send = |session: &str, text: &str| -> Result<Value> {
                    put(text);
                    Ok(json!({ "session": session, "queue_id": "q1", "sent": false }))
                };
                let agenda = |c: &crate::agenda::Cmd| {
                    if c.action == "requeue" {
                        // (The queue knows by them whose answer it is, and that it was given since its card asked.)
                        assert_eq!((c.card.as_str(), c.asked_ms), (id.as_str(), card.asked_ms()));
                        assert!(c.asked_ms > 0);
                        put(&c.text);
                    }
                    crate::protocol::Response { ok: true, error: None, state: None }
                };
                let reopen = |_: &crate::reopen::Pick| -> Result<Value> { panic!("no reopen") };
                let accounts = |_: bool| -> Result<Value> { panic!("no accounts") };
                let plan = |_: &str, _: &str, answer: &str| -> Result<Value> {
                    put(answer);
                    Ok(json!({}))
                };
                let asks = asks(&s);
                let carry = Carry { asks: &asks, send: &send, agenda: &agenda, reopen: &reopen, accounts: &accounts, plan: &plan };
                // From one that says what was shown: another text by now, or one that came since, and nothing goes out.
                let shown = said.clone().unwrap_or_default();
                for other in [json!("Another text."), json!(["Another text."]), json!([shown, "and more"])].into_iter().chain((!shown.is_empty()).then(|| json!(""))) {
                    let no = d.answer_with(&id, &json!({ "choice": n, "label": label, "sends": other }), true, &carry);
                    assert!(matches!(no, Err(Refused::Changed(_))) && out.lock().unwrap().is_empty() && d.get(&id).unwrap().closed_ms.is_none(), "{kind}, {label}: {no:?}");
                }
                let mut press = json!({ "choice": n, "label": label });
                if says {
                    press["sends"] = json!(said);
                }
                d.answer_with(&id, &press, true, &carry).unwrap();
                let _ = std::fs::remove_file(&file);
                let out = out.into_inner().unwrap();
                match said {
                    Some(said) => {
                        assert_eq!(out, vec![said.clone(); hear], "{kind}, {label}");
                        assert!(want.is_some_and(|w| w.is_empty() || w == said), "{kind}, {label}: {said}");
                    }
                    // (A dropped task gets no words; a revision's answer is only read for which one it is.)
                    None => assert!(kind == "revision" || out.iter().all(|t| t.trim_end_matches('.').ends_with(&label)), "{kind}, {label}: {out:?}"),
                }
            }
        }
    }

    fn raise(space: &str, session: &str, text: &str) -> Raise {
        Raise {
            by_tower: true,
            detail: "What it is about, in the tower's words.".into(),
            space: Some(space.into()),
            who: Some(Who::new(session, &format!("s-{session}"))),
            why: "design".into(),
            text: text.into(),
            options: vec![],
        }
    }

    /// The record says who took a raise back, and why; the user's queue has it no more.
    #[test]
    fn a_raise_taken_back_is_written_down_with_who_and_why() {
        let s = shared();
        let d = Decisions::telling(s.clone(), || Level::Decisions);
        let id = d.raise(raise("Shop", "t1", "Tabs or a sidebar?")).0.id;
        d.note_raiser(&id, "tower-shop", false);
        assert!(d.take_back_raise(&id, "tower", "it is moot").is_err());
        assert_eq!(s.get().decisions_count, 1);
        let over = d.take_back_raise(&id, "tower-shop", "the page was dropped").unwrap();
        assert_eq!((s.get().decisions_count, s.get().decisions.len()), (0, 0));
        let e = entry_of(&over);
        assert_eq!((e.source.as_deref(), e.status.as_deref(), e.text.as_str()), (Some("tower-shop"), Some("stopped"), "Tabs or a sidebar? -> taken back: the page was dropped"));
    }

    /// 26 Nov: the user answered a session's own question on its card; the
    /// card a brain raised about the same session closes with that answer,
    /// and says where it was given.
    #[test]
    fn a_raised_card_an_answer_to_its_sessions_own_question_settles_says_so() {
        let d = Decisions::new(shared());
        let (card, ..) = d.raise(raise("boat", "t9", "Publish the film, or keep it local?"));
        assert_eq!(d.settled_with("t9", "Keep it local for now; no PR.", "in its own question", &|_, _| Ok(true)), std::slice::from_ref(&card.id));
        let c = d.get(&card.id).unwrap();
        assert_eq!((c.state, c.answer.as_str()), (State::Answered, "in its own question: Keep it local for now; no PR."));
    }

    /// 15 Nov: the search-llm brain raised "Check 4 fresh search labels
    /// (group F)…" for t12r; the user labelled them and typed "i labeled all"
    /// in t12r itself; the card stayed in the queue.
    #[test]
    fn a_raised_card_the_user_settles_in_the_sessions_terminal_closes() {
        let s = shared();
        let d = Decisions::new(s.clone());
        let mut r = raise("search-llm", "t12r", "Check 4 fresh search labels (group F) on the labelling page");
        r.why = "waiting".into();
        r.options = vec![crate::decisions::Opt { label: "I will label them".into(), pick: true, ..Default::default() }, crate::decisions::Opt { label: "Later".into(), ..Default::default() }];
        let (card, ..) = d.raise(r);
        let (other, ..) = d.raise(raise("search-llm", "t12t", "Ship the ranker to 10% first?"));
        assert_eq!(card_text(&d.get(&card.id).unwrap()), "Check 4 fresh search labels (group F) on the labelling page\nWhat it is about, in the tower's words.\nAnswers: I will label them / Later");
        // Words about something else: it stays.
        let asked = std::sync::Mutex::new(vec![]);
        let judge = |c: &Decision, w: &str| -> anyhow::Result<bool> {
            asked.lock().unwrap().push((c.id.clone(), w.to_string()));
            Ok(w.contains("labeled"))
        };
        assert!(d.typed_in_with("t12r", "also rerun the eval tonight", &judge).is_empty());
        assert_eq!(d.get(&card.id).map(|c| c.state), Some(State::Open));
        // "i labeled all": settled there, answered with their words; only t12r's card was weighed.
        assert_eq!(d.typed_in_with("t12r", "i labeled all", &judge), [card.id.clone()]);
        let closed = d.get(&card.id).unwrap();
        assert_eq!((closed.state, closed.answer.as_str()), (State::Answered, "in its terminal: i labeled all"));
        assert!(asked.lock().unwrap().iter().all(|(id, _)| *id == card.id));
        assert_eq!(d.get(&other.id).map(|c| c.state), Some(State::Open), "another session's card is untouched");
        assert!(!s.get().decisions.iter().any(|v| v["id"] == card.id.as_str()), "out of the queue the windows show");
        // Nothing to weigh, or a judge that fails: nothing closes.
        assert!(d.typed_in_with("t12r", "i labeled all", &judge).is_empty());
        assert!(d.typed_in_with("t12t", "yes", &|_, _| anyhow::bail!("no model")).is_empty());
        assert_eq!(d.get(&other.id).map(|c| c.state), Some(State::Open));
        // A merge card (or a dialog of the session's own) is never weighed here.
        let prs = vec![pr(7, "dev", "t9")];
        d.sync_prs(&prs);
        let merge = d.for_prs(&prs)[0].clone();
        assert!(d.typed_in_with("t9", "merged it", &|_, _| Ok(true)).is_empty());
        assert_eq!(d.get(&merge).map(|c| c.state), Some(State::Open));
    }

    /// 26 Nov: a launched session held by its folder-trust question gave
    /// "needs you" and, 2 s later, "is waiting for you": the watch's line for
    /// a wait the user was just told of as a decision. Once the user was told
    /// of an open decision about a session, that line is only written down.
    #[test]
    fn a_session_with_a_told_decision_is_known_as_told() {
        let s = shared();
        let d = Decisions::telling(s.clone(), || Level::Decisions);
        assert!(!d.told_for("t9"));
        let who = crate::decisions::Who::new("t9", "film");
        assert!(d.blocked(Some("boat".into()), who, "Asks whether to trust its folder site"), "told, the first time");
        assert!(d.told_for("t9"));
        assert!(!d.told_for("t8"), "another session's");
    }

    /// Which open card asks about the prompt a session stands at: its
    /// dialog's, not another question of the session; one raised about it
    /// since, for the first time or again, not one from before.
    #[test]
    fn a_card_about_the_prompt_is_told_from_the_sessions_others() {
        let (a, d, _) = crate::daemon::asks::tests::deciding(|| Level::Decisions);
        let ask = "Which of the two menus should I print?";
        let set = a.waiting("tw-c1", "menu", None, ask, ask, "", false).unwrap();
        let of = |ids: &[&str], since: u64| d.asks_about_prompt("tw-c1", &ids.iter().map(|i| i.to_string()).collect::<Vec<_>>(), since);
        assert!(of(&[&set.id], 0), "its dialog's card");
        assert!(!of(&[], 0) && !of(&["another"], 0), "a card for something else it asked");
        let pause = || std::thread::sleep(std::time::Duration::from_millis(3));
        let raised = || drop(d.raise(raise("shop", "tw-c1", "May it print both?")));
        raised();
        pause();
        let since = crate::history::now_ms();
        assert!(of(&[], 0) && !of(&[], since), "raised before it stopped there");
        pause();
        raised();
        assert!(of(&[], since), "raised again since");
        // On hold: the user put it there, or the tower itself, and then nobody has seen it.
        for (by, reason, asks) in [("mac", "", true), ("tower", "not before Monday", true), ("tower", crate::decisions::REVIEW_WAITS, false)] {
            lock(&d.book).open.iter_mut().for_each(|d| d.hold = Some(crate::decisions::Hold { by: by.into(), reason: reason.into(), ..Default::default() }));
            assert_eq!(of(&[], since), asks, "held by {by}: {reason}");
        }
        assert!(!d.asks_about_prompt("tw-c2", &[set.id.clone()], 0), "another session");
    }

    /// "In the PR cards in the queue let me write something if I want
    /// something more into the PR": words typed on a merge card go to its
    /// PR's session through the queue, as a change to make on that PR, and
    /// the card stays open for the merge. Words naming one of its PRs (#n)
    /// go to that PR's session alone; a card's notes keep what went.
    #[test]
    fn words_on_a_merge_card_reach_the_prs_session_as_a_change_and_leave_the_card_open() {
        let s = shared();
        let d = Decisions::telling(s.clone(), || Level::Decisions);
        let prs = vec![pr(987, "dev", "t1qx"), pr(988, "dev", "t1qy")];
        d.sync_prs(&prs);
        let card = d.for_prs(&prs)[0].clone();
        let asks = crate::daemon::asks::Asks::new(s.clone(), Arc::new(crate::daemon::lan::hub::Hub::default()), "normal");
        let sent: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let w = sent.clone();
        let send = move |session: &str, text: &str| -> Result<Value> {
            w.lock().unwrap().push((session.to_string(), text.to_string()));
            Ok(json!({ "session": session, "queue_id": "q1", "sent": false }))
        };
        let agenda = |_: &crate::agenda::Cmd| crate::protocol::Response { ok: true, error: None, state: None };
        let reopen = |_: &crate::reopen::Pick| -> Result<Value> { panic!("no reopen") };
        let accounts = |_: bool| -> Result<Value> { panic!("no accounts") };
        let plan = |_: &str, _: &str, _: &str| -> Result<Value> { panic!("no plan") };
        let carry = Carry { asks: &asks, send: &send, agenda: &agenda, reopen: &reopen, accounts: &accounts, plan: &plan };

        // Words naming #987: to its session only, about that PR.
        let v = d.answer_with(&card, &json!({ "other": "On #987, also rename the Year filter to Release year.", "by": "mac" }), true, &carry).unwrap();
        assert_eq!((v["state"].as_str(), &v["prs"], &v["to"]), (Some("open"), &json!(["o/app#987"]), &json!(["t1qx"])), "{v}");
        let got = sent.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "t1qx");
        let (words, rest) = got[0].1.split_once("\n\n").unwrap();
        assert!(words.starts_with("[tower] Before merging PR #987 (o/app, branch ") && words.ends_with(", into dev), the user wants more on it: On #987, also rename the Year filter to Release year."), "{words}");
        assert!(
            rest.starts_with(
                "On the PR's branch, make this change: commit it and push, so it carries it. Then say in a line or two what you changed. Don't merge it: the user still does, from the merge card.\n\nLook first which branch you are on"
            ),
            "{rest}"
        );
        // The card stays open for the merge, and keeps what went.
        let c = d.get(&card).unwrap();
        assert_eq!((c.state, c.closed_ms), (State::Open, None));
        assert_eq!((c.notes.len(), c.notes[0].text.as_str(), c.notes[0].to.as_slice(), c.notes[0].by.as_str()), (1, "On #987, also rename the Year filter to Release year.", &["t1qx".to_string()][..], "mac"));
        assert_eq!(s.get().decisions.iter().find(|v| v["id"] == card.as_str()).unwrap()["notes"][0]["prs"], json!(["o/app#987"]), "the panel and the phone see it");
        assert_eq!(d.list(None, false)["count"], 1, "still in the queue");

        // Words naming none: every PR's own session, each about its own PR.
        sent.lock().unwrap().clear();
        d.answer_with(&card, &json!({ "other": "Add a test for an empty catalogue." }), true, &carry).unwrap();
        let got = sent.lock().unwrap().clone();
        assert_eq!(got.iter().map(|(a, t)| (a.as_str(), t.contains(&format!("PR #{}", if a == "t1qx" { 987 } else { 988 })))).collect::<Vec<_>>(), [("t1qx", true), ("t1qy", true)]);
        // One by its key ("pr").
        sent.lock().unwrap().clear();
        d.answer_with(&card, &json!({ "other": "Squash the fixups.", "pr": "o/app#988" }), true, &carry).unwrap();
        assert_eq!(sent.lock().unwrap()[0].0, "t1qy");
        assert!(d.answer_with(&card, &json!({ "other": "x", "pr": "o/app#1" }), true, &carry).is_err(), "a PR the card hasn't");
        // A choice still isn't a merge: the merge stays the PR's own flow.
        assert!(matches!(d.answer_with(&card, &json!({ "choice": 0 }), true, &carry), Err(Refused::Merge(_))));
        assert_eq!(d.get(&card).unwrap().notes.len(), 3);
    }

    pub fn pr(n: u64, base: &str, session: &str) -> Pr {
        Pr {
            repo: "o/app".into(),
            number: n,
            base: base.into(),
            state: "open".into(),
            mergeable: "mergeable".into(),
            checks: crate::prs::Checks { state: "passing".into(), ..Default::default() },
            session: session.into(),
            name: format!("s-{session}"),
            space: Some("Shop".into()),
            waiting: true,
            found_ms: 1_000,
            ..Default::default()
        }
    }

    /// Since when a card asks what it asks now: what the user said before
    /// that is no answer to it. It moves with its question or its answers and
    /// when it is asked again, not with a hold.
    #[test]
    fn a_card_says_since_when_it_asks_what_it_asks() {
        let d = Decisions::telling(shared(), || Level::Decisions);
        let wait = || std::thread::sleep(std::time::Duration::from_millis(4));
        let since = |id: &str| d.asked_since(id).map(|s| s.0);
        let t0 = crate::history::now_ms();
        let (r, ..) = d.raise(raise("Shop", "t1", "Ship the release?"));
        let up = since(&r.id).unwrap();
        assert!(up >= t0);
        wait();
        d.refresh();
        d.hold(&r.id, "not now", "tower-shop").unwrap();
        let (still, held) = d.asked_since(&r.id).unwrap();
        assert!(still == up && held > up);
        d.unhold(&r.id, "").unwrap();
        assert_eq!(d.asked_since(&r.id), Some((up, up)));
        wait();
        // Other answers under the same card.
        d.change(|b, _| b.open.iter_mut().find(|x| x.id == r.id).unwrap().options.push(crate::decisions::Opt { label: "Only to staging".into(), ..Default::default() }));
        let moved = since(&r.id).unwrap();
        assert!(moved > up);
        // Over, and asked again soon after as the same card.
        d.dismiss(&r.id).unwrap();
        assert_eq!(d.asked_since(&r.id), None);
        assert_eq!(d.asked_since("d000000000000"), None);
        wait();
        d.change(|b, now| {
            let mut again = b.closed.iter().find(|x| x.id == r.id).unwrap().clone();
            (again.closed_ms, again.again) = (None, Some(crate::decisions::Back { why: "Asked again".into(), at_ms: now }));
            b.open.push(again);
        });
        assert!(since(&r.id).unwrap() > moved);
        // A card of an earlier run: since it came up, or was asked again.
        lock(&d.asked).clear();
        let c = d.get(&r.id).unwrap();
        assert_eq!(since(&r.id), Some(c.again.unwrap().at_ms));
    }

    /// A window that still shows a card says what became of it: who answered it, and with what.
    #[test]
    fn what_closed_just_now_is_named_with_who_closed_it() {
        let s = shared();
        let d = Decisions::telling(s.clone(), || Level::Decisions);
        let [a, b, c] = ["Ship the release?", "Tabs or a sidebar?", "Rename the guide?"].map(|t| d.raise(raise("Shop", "t1", t)).0.id);
        assert!(s.get().decisions_over.is_empty());
        d.change(|book, _| book.note_by(&a, "phone:p1"));
        d.change(|book, now| book.answered(&a, "Yes", now));
        d.dismiss(&b).unwrap();
        let over = |s: &Shared| s.get().decisions_over.iter().map(|v| (v["id"].as_str().unwrap().to_string(), v["state"].as_str().unwrap().to_string(), v["by"].as_str().unwrap().to_string(), v["answer"].as_str().unwrap().to_string())).collect::<Vec<_>>();
        let mut now = over(&s);
        now.sort();
        let mut is = vec![(a.clone(), "answered".to_string(), "phone:p1".to_string(), "Yes".to_string()), (b, "dismissed".into(), String::new(), String::new())];
        is.sort();
        assert_eq!(now, is);
        assert!(!over(&s).iter().any(|o| o.0 == c), "it is open");
        // A minute later it is no news any more.
        let book = lock(&d.book).clone();
        let at = book.closed.iter().filter_map(|x| x.closed_ms).max().unwrap();
        assert_eq!((over_views(&book, at + OVER_MS - 5_000).len(), over_views(&book, at + OVER_MS).len()), (2, 0));
    }

    /// On hold: listed apart (the state's `decisions_held`, `tower
    /// decisions`' `on_hold`), out of the count, never told; back (updated,
    /// or let go), it is counted again and told once.
    #[test]
    fn a_decision_on_hold_is_listed_apart_and_not_counted_or_told() {
        let s = shared();
        let d = Decisions::telling(s.clone(), || Level::Decisions);
        let said: Arc<Mutex<Vec<String>>> = Arc::default();
        let heard = said.clone();
        d.on_back(move |_, line| heard.lock().unwrap().push(line.to_string()));
        let (r, _, told) = d.raise(raise("Shop", "t1", "Ship the release?"));
        assert!(told, "a new one is told");
        d.sync_prs(&[pr(830, "main", "t2")]);
        assert_eq!(s.get().decisions_count, 2);
        let held = d.hold(&r.id, "wait for the ingest filters", "tower-shop").unwrap();
        assert!(held.held());
        let st = s.get();
        assert_eq!((st.decisions.len(), st.decisions_count, st.decisions_held.len()), (1, 1, 1), "out of the queue and the count");
        assert_eq!((st.decisions_held[0]["id"].as_str(), st.decisions_held[0]["hold"]["reason"].as_str()), (Some(r.id.as_str()), Some("wait for the ingest filters")));
        let listed = d.list(Some("Shop"), false);
        assert_eq!((listed["count"].as_u64(), listed["decisions"].as_array().map(Vec::len), listed["on_hold"][0]["id"].as_str()), (Some(1), Some(1), Some(r.id.as_str())));
        assert_eq!(d.list(None, false)["count"], 1, "the main queue's count too");
        // Never told while held, whatever asks.
        assert!(!d.tells(std::slice::from_ref(&r.id), true));
        // Raised again (its session posted something new): back in the queue, counted, and told once.
        d.raise(raise("Shop", "t1", "Ship the release?"));
        let st = s.get();
        assert_eq!((st.decisions_count, st.decisions_held.len()), (2, 0));
        assert_eq!(st.decisions.iter().find(|v| v["id"] == r.id.as_str()).unwrap()["back"]["why"], "it came up again");
        assert_eq!(said.lock().unwrap().as_slice(), ["Back from hold: Ship the release?. It came up again."]);
        assert!(!d.tells(std::slice::from_ref(&r.id), true), "told once, not again");
        // A merge held, its session posting about its PR: back.
        let merge = s.get().decisions.iter().find(|v| v["kind"] == "merge").unwrap()["id"].as_str().unwrap().to_string();
        d.hold(&merge, "", "mac").unwrap();
        assert_eq!(s.get().decisions_count, 1);
        d.posted(Some("Shop"), "t9", "s-t9", "Nothing about the release here.");
        assert_eq!(s.get().decisions_held.len(), 1, "it doesn't name the PR");
        d.posted(Some("Shop"), "t2", "s-t2", "Rebased PR #830 on main; it is ready again.\nMore below.");
        assert_eq!(s.get().decisions_count, 2);
        assert_eq!(d.get(&merge).unwrap().back.unwrap().why, "s-t2 posted about it: Rebased PR #830 on main; it is ready again.");
        // The phone and the CLI hold and let go the same way; one that is over can't be.
        let v = d.hold_with(&merge, "after lunch", false, "phone:p1").unwrap();
        assert_eq!((v["hold"]["by"].as_str(), v["hold"]["reason"].as_str()), (Some("phone:p1"), Some("after lunch")));
        let v = d.hold_with(&merge, "", true, "phone:p1").unwrap();
        assert_eq!((v["hold"].is_null(), v["back"]["why"].as_str()), (true, Some("you let it go from hold")));
        assert!(matches!(d.hold_with(&merge, "", true, "mac"), Err(Refused::Bad(_))), "not on hold");
        assert!(matches!(d.hold_with("d000000000000", "", false, "mac"), Err(Refused::Unknown(_))));
        d.dismiss(&r.id).unwrap();
        assert!(matches!(d.hold_with(&r.id, "", false, "mac"), Err(Refused::Closed { .. })));
    }

    /// A merge on hold whose PR is merged or closed all the same doesn't go without a word: said once. Not when the
    /// user merged it themselves, nor in a space they muted.
    #[test]
    fn a_held_merge_that_is_over_says_so_once() {
        for (state, by, muted, says) in [
            ("merged", "github", false, "No longer on hold: Merge PR #7 into dev (o/app). PR #7 was merged on GitHub."),
            ("closed", "", false, "No longer on hold: Merge PR #7 into dev (o/app). PR #7 was closed on GitHub, not merged."),
            ("merged", "mac", false, ""),
            ("merged", "github", true, ""),
        ] {
            let d = Decisions::telling(shared(), || Level::Decisions).muted_by(move || if muted { vec!["shop".into()] } else { vec![] });
            let said: Arc<Mutex<Vec<String>>> = Arc::default();
            let heard = said.clone();
            d.on_back(move |_, line| heard.lock().unwrap().push(line.to_string()));
            d.sync_prs(&[pr(7, "dev", "t1")]);
            let id = d.merge_card();
            d.hold(&id, "not now", "mac").unwrap();
            let over = Pr { state: state.into(), waiting: false, merged_by: Some(by.to_string()).filter(|b| !b.is_empty()), ..pr(7, "dev", "t1") };
            for _ in 0..2 {
                d.sync_prs(std::slice::from_ref(&over));
            }
            assert_eq!(said.lock().unwrap().join("|"), says, "{state} {by} {muted}");
            assert!(d.get(&id).unwrap().closed_ms.is_some());
        }
    }

    /// Its session writes of it, a tower lets it go as what it waited for is done, or a PR merges that reads as that:
    /// while its PR is a draft the card stays on hold, and is back with that once it is ready. On hold by the main
    /// tower, on the user's words, it is listed and read as any other.
    #[test]
    fn a_held_merge_comes_back_once_its_pr_is_ready() {
        for how in ["posted", "let go", "judged"] {
            let s = shared();
            let mut d = Decisions::telling(s.clone(), || Level::Decisions);
            d.judge = Some(|_, pr| Some(pr.title.contains("boats")));
            let own = |draft: bool| Pr { draft, ..pr(7, "dev", "t1") };
            d.sync_prs(&[own(false)]);
            let id = d.merge_card();
            d.hold(&id, "after the boats are in", "tower").unwrap();
            assert_eq!(s.get().decisions_held.len(), 1, "{how}: listed");
            let boats = Pr { state: "merged".into(), waiting: false, title: "The boats are in".into(), closed_ms: Some(crate::history::now_ms() + 1), ..pr(9, "dev", "t2") };
            let mut all = vec![own(true)];
            d.sync_prs(&all);
            match how {
                "posted" => d.posted(Some("Shop"), "t1", "s-t1", "PR #7: the boats are in."),
                "let go" => assert!(!d.hold_with(&id, "the boats are in", true, "tower").unwrap()["hold"].is_null()),
                _ => {
                    all.push(boats);
                    d.sync_prs(&all);
                }
            }
            for _ in 0..500 {
                if d.get(&id).unwrap().hold.is_none_or(|h| !h.due.is_empty()) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            d.sync_prs(&all);
            assert!(d.get(&id).unwrap().held(), "{how}");
            all[0] = own(false);
            d.sync_prs(&all);
            let now = d.get(&id).unwrap();
            assert!(!now.held() && now.back.as_ref().is_some_and(|b| b.why.contains("oats are in")), "{how}: {:?}", now.back);
        }
    }

    /// Who hears of holds hears of each hold, and of no letting go: whoever does that, the card is back, and its merge
    /// waits for the user.
    #[test]
    fn letting_go_is_no_word_for_the_merge() {
        for (by, why) in [("mac", ""), ("phone:p1", "the boats are in"), ("cli", ""), ("tower-shop", ""), ("tower-shop", "the boats are in"), ("tower", "it is Monday")] {
            let d = Decisions::telling(shared(), || Level::Decisions);
            let heard: Arc<Mutex<Vec<bool>>> = Arc::default();
            let hears = heard.clone();
            d.on_hold(move |d| hears.lock().unwrap().push(d.held()), |_| Ok(vec![]));
            d.sync_prs(&[pr(7, "dev", "t1")]);
            let id = d.merge_card();
            d.hold_with(&id, "not now", false, "mac").unwrap();
            assert!(d.holds_merge(&pr(7, "dev", "t1")) && !d.holds_merge(&pr(8, "dev", "t1")));
            assert!(d.hold_with(&id, why, true, by).unwrap()["hold"].is_null());
            assert!(!d.holds_merge(&pr(7, "dev", "t1")));
            assert_eq!(*heard.lock().unwrap(), [true], "{by} {why:?}");
            assert!(matches!(d.hold_with(&id, why, true, by), Err(Refused::Bad(_))), "{by}: not on hold any more");
        }
    }

    /// Put on hold after it went, a merge card says what became of each of its PRs. One that nobody knows any more, and
    /// any other card, is over as ever.
    #[test]
    fn a_hold_after_the_card_went_says_what_became_of_each() {
        let ended = |n: u64, state: &str, by: Option<&str>| Pr { state: state.into(), waiting: false, merged_by: by.map(Into::into), ..pr(n, "dev", "t1") };
        type Case = (Vec<(bool, Pr)>, Result<&'static str, &'static str>);
        let cases: Vec<Case> = vec![
            (vec![(false, pr(7, "dev", "t1")), (false, pr(8, "dev", "t1")), (false, pr(9, "dev", "t1"))], Ok("Its card was gone already. It is back, on hold: only your press merges PRs #7, #8 and #9.")),
            (vec![(false, pr(7, "dev", "t1")), (true, pr(8, "dev", "t1"))], Ok("Its card was gone already. It is back, on hold: only your press merges PR #7. GitHub is merging PR #8 at this moment: the hold came too late for that. If it doesn't go in, it is on hold.")),
            (vec![(false, ended(7, "merged", Some("tower"))), (false, pr(8, "dev", "t1"))], Ok("Its card was gone already. It is back, on hold: only your press merges PR #8. The tower merged PR #7 already.")),
            (vec![(false, ended(7, "merged", Some("tower"))), (false, ended(8, "merged", Some("mac")))], Err("Not put on hold: the tower merged PR #7 already; you merged PR #8 already.")),
            (vec![(false, ended(7, "merged", None)), (false, ended(8, "closed", None))], Err("Not put on hold: PR #7 was merged on GitHub already; PR #8 was closed on GitHub, not merged.")),
            (vec![], Err("already answered:")),
        ];
        for (now, says) in cases {
            let d = Decisions::telling(shared(), || Level::Decisions);
            let stand = now.clone();
            d.on_hold(|_| (), move |_| Ok(stand.clone()));
            d.sync_prs(&[7, 8, 9].map(|n| pr(n, "dev", "t1")));
            let id = d.merge_card();
            d.sync_prs(&[]);
            match (d.hold_with(&id, "not now", false, "mac"), says) {
                (Ok(v), Ok(says)) => {
                    assert_eq!((v["says"].as_str(), v["hold"]["reason"].as_str()), (Some(says), Some("not now")));
                    let open: Vec<u64> = now.iter().filter(|(_, p)| p.open()).map(|(_, p)| p.number).collect();
                    assert!(d.get(&id).unwrap().prs.iter().map(|p| p.number).eq(open), "{says}");
                }
                (Err(e), Err(says)) => {
                    assert!(e.to_string().starts_with(says), "{e}");
                    assert_eq!(matches!(e, Refused::TooLate(_)), !now.is_empty());
                    assert!(d.open_merges().is_empty());
                }
                (got, says) => panic!("{got:?} for {says:?}"),
            }
            // What asked for these merges, gone as well: that word counts for the merge, and it says the same of each.
            let (r, ..) = d.raise(raise("Shop", "t1", "Shall I merge them now?"));
            d.dismiss(&r.id).unwrap();
            assert!(d.gone_since(&r.id).is_some());
            let e = d.hold_with(&r.id, "", false, "mac").unwrap_err();
            let open: Vec<String> = now.iter().filter(|(out, p)| !out && p.open()).map(|(_, p)| p.key()).collect();
            match open.as_slice() {
                [] => assert!(e.to_string().starts_with(says.unwrap_or_else(|e| e)), "{e}"),
                l => assert!(e.to_string().starts_with(&format!("It is over already. Its merge waits all the same: only your press merges {}.", decisions::in_numbers(l))), "{e}"),
            }
            let any = now.iter().any(|(_, p)| p.open());
            assert_eq!((matches!(e, Refused::TooLate(_)), matches!(e, Refused::MergeWaits(_))), (!now.is_empty() && !any, any));
            let (r, ..) = d.raise(raise("Shop", "t1", "Ship the release?"));
            d.dismiss(&r.id).unwrap();
            assert!(matches!(d.hold_with(&r.id, "", false, "mac"), Err(Refused::Closed { .. })));
            assert_eq!((d.gone_since(&r.id), d.gone_since("d000000000000")), (None, None), "over, as ever");
        }
    }

    /// What a session asks is on hold, there or gone: the answer says what became of its merge, and that it isn't known
    /// what waits when the PRs can't be read. (One that asks for no merge is over, as ever.)
    #[test]
    fn a_hold_on_a_question_says_what_becomes_of_its_merge() {
        let ended = Pr { state: "merged".into(), waiting: false, merged_by: Some("tower".into()), ..pr(7, "dev", "t1") };
        const OUT: &str = "GitHub is merging PR #7 at this moment: the hold came too late for that. If it doesn't go in, it is on hold.";
        for (stand, there, gone) in [
            (Some((false, pr(7, "dev", "t1"))), None, "It is over already. Its merge waits all the same: only your press merges #7."),
            (Some((true, pr(7, "dev", "t1"))), Some(OUT), &format!("It is over already. {OUT}")),
            (Some((false, ended)), Some("The tower merged PR #7 already."), "Not put on hold: the tower merged PR #7 already."),
            (None, None, "Not put on hold: the PRs can't be read."),
        ] {
            let d = Decisions::telling(shared(), || Level::Decisions);
            let heard = Arc::new(Mutex::new(vec![]));
            let hears = heard.clone();
            d.on_hold(
                move |d| {
                    assert_eq!(d.hold.as_ref().unwrap().reason, "not before Jo has seen it", "their words go with it");
                    hears.lock().unwrap().push(d.prs.iter().map(|p| p.number).collect::<Vec<_>>())
                },
                move |_| stand.clone().map(|s| vec![s]).ok_or_else(|| anyhow::anyhow!("the PRs can't be read")),
            );
            let (r, ..) = d.raise(raise("Shop", "t1", "Merge #7, please"));
            assert_eq!(d.hold_with(&r.id, "not before Jo has seen it", false, "mac").unwrap()["says"].as_str(), there);
            d.dismiss(&r.id).unwrap();
            assert_eq!(d.hold_with(&r.id, " not before  Jo has seen it", false, "mac").unwrap_err().to_string(), gone);
            assert_eq!(*heard.lock().unwrap(), if gone.starts_with("Not") { vec![vec![]] } else { vec![vec![], vec![7]] }, "{gone}");
            let (r, ..) = d.raise(raise("Shop", "t1", "Which colour for the door in #7?"));
            d.dismiss(&r.id).unwrap();
            assert!(matches!(d.hold_with(&r.id, "", false, "mac"), Err(Refused::Closed { .. })) && d.gone_since(&r.id).is_none());
        }
    }

    /// A card with two PRs went, and one of them is on another card by now, on hold or not. The one that went is put on
    /// hold: both wait, as the answer says.
    #[test]
    fn a_hold_on_a_card_that_went_holds_each_of_its_prs() {
        for other in ["on hold", "open", "none"] {
            let d = Decisions::telling(shared(), || Level::Decisions);
            let heard = Arc::new(Mutex::new(vec![]));
            let hears = heard.clone();
            let at = |n: u64, space: &str| Pr { space: Some(space.into()), ..pr(n, "dev", "t1") };
            let now = vec![(false, at(7, "boats")), (false, at(8, "shop"))];
            d.on_hold(move |d| hears.lock().unwrap().extend(d.prs.iter().map(|p| p.number)), move |_| Ok(now.clone()));
            d.sync_prs(&[at(7, "shop"), at(8, "shop")]);
            let id = d.merge_card();
            d.sync_prs(&[]);
            if other != "none" {
                d.sync_prs(&[at(7, "boats")]);
                assert_ne!(d.merge_card(), id);
            }
            if other == "on hold" {
                d.hold_with(&d.merge_card(), "", false, "mac").unwrap();
                heard.lock().unwrap().clear();
            }
            let v = d.hold_with(&id, "", false, "mac").unwrap();
            assert_eq!(v["says"], "Its card was gone already. It is back, on hold: only your press merges PRs #7 and #8.");
            assert_eq!(*heard.lock().unwrap(), [7, 8], "another card with #7: {other}");
        }
    }

    /// The merge sets out between the first look at it and the hold: the answer says so, for a card and a question that went.
    #[test]
    fn a_hold_finds_a_merge_out_that_set_out_just_before_it() {
        for text in ["", "Merge #7, please"] {
            let d = Decisions::telling(shared(), || Level::Decisions);
            let out = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (sets, is) = (out.clone(), out.clone());
            d.on_hold(move |_| sets.store(true, std::sync::atomic::Ordering::SeqCst), move |_| Ok(vec![(is.load(std::sync::atomic::Ordering::SeqCst), pr(7, "dev", "t1"))]));
            let (id, begins) = if text.is_empty() {
                d.sync_prs(&[pr(7, "dev", "t1")]);
                let id = d.merge_card();
                d.sync_prs(&[]);
                (id, "")
            } else {
                let id = d.raise(raise("Shop", "t1", text)).0.id;
                d.dismiss(&id).unwrap();
                (id, "It is over already. ")
            };
            let says = d.hold_with(&id, "", false, "mac").map_or_else(|e| e.to_string(), |v| v["says"].as_str().unwrap().to_string());
            assert_eq!(says, format!("{begins}GitHub is merging PR #7 at this moment: the hold came too late for that. If it doesn't go in, it is on hold."));
        }
    }

    #[test]
    fn a_book_that_cant_be_read_is_never_written_over() {
        let dir = std::env::temp_dir().join(format!("tower-book-stays-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        crate::kept::tests::stays_until_put_aside::<Book>(&dir.join("decisions.json"), |p| Book::default().save(p));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A book that can't be read says nothing of what is on hold: not known, until the PRs say so, over a restart as
    /// well. None at all is none on hold.
    #[test]
    fn an_unreadable_book_doesnt_say_that_nothing_is_on_hold() {
        let dir = std::env::temp_dir().join(format!("tower-holds-lost-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (what, text) in [("none", None), ("cut off", Some("{\"open\": [{\"id\": \"d1")), ("not text", Some(""))] {
            let path = dir.join(format!("{what}.json"));
            match text {
                Some("") => std::fs::create_dir(&path).unwrap(),
                Some(t) => std::fs::write(&path, t).unwrap(),
                None => {}
            }
            let d = Decisions::at(shared(), path.clone());
            assert_eq!(d.holds_lost(), text.is_some(), "{what}");
            // As the daemon opens it: put aside, and the one after it knows as well.
            let other = dir.join(format!("{what}, aside.json"));
            match text {
                Some("") => std::fs::create_dir(&other).unwrap(),
                Some(t) => std::fs::write(&other, t).unwrap(),
                None => {}
            }
            // (With no room to write another in its place, too.)
            let beside = other.with_extension(format!("json.{}.tmp", std::process::id()));
            for full in [true, true, false, false] {
                if full {
                    std::fs::create_dir(&beside).unwrap();
                }
                assert_eq!(Decisions::or_aside(shared(), other.clone()).holds_lost(), text.is_some(), "{what}, full {full}");
                // What was in it is whole, in one file beside it.
                let kept: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|f| f.path()).filter(|f| f.to_string_lossy().contains(&format!("{what}, aside.bad-"))).collect();
                assert_eq!(kept.len(), usize::from(text.is_some()), "{what}, full {full}");
                if let (Some(at), Some(t)) = (kept.first(), text.filter(|t| !t.is_empty())) {
                    assert_eq!(std::fs::read_to_string(at).unwrap(), t, "{what}, full {full}");
                }
                if full {
                    std::fs::remove_dir(&beside).unwrap();
                }
            }
            if what == "cut off" {
                // Something else is written before the PRs are marked, and it stops there.
                d.raise(raise("Shop", "t1", "Ship the release?"));
                let d = Decisions::at(shared(), path.clone());
                assert!(d.holds_lost() && lock(&d.book).open.len() == 1);
                // On the PRs, and not in their file yet: only this one knows it over a restart.
                d.mark_holds(false);
                assert!(d.holds_lost() && d.holds_marked());
                let d = Decisions::at(shared(), path.clone());
                assert!(d.holds_lost() && !d.holds_marked());
                d.mark_holds(true);
                assert!(!d.holds_lost() && !Decisions::at(shared(), path).holds_lost());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A PR merged in a held merge's space is read against the user's
    /// words once (the judge here a stand-in for the model): the one that
    /// is what they waited for brings it back.
    #[test]
    fn a_merged_pr_that_is_what_a_hold_waited_for_brings_it_back() {
        let s = shared();
        let mut d = Decisions::telling(s.clone(), || Level::Decisions);
        d.judge = Some(|reason, pr| Some(reason.contains("ingest filters") && pr.title.contains("filters")));
        d.sync_prs(&[pr(830, "main", "t1")]);
        let id = s.get().decisions[0]["id"].as_str().unwrap().to_string();
        d.hold(&id, "wait for the ingest filters then we go for prod", "tower-shop").unwrap();
        let since = d.get(&id).unwrap().hold.unwrap().since_ms;
        let merged = |n: u64, title: &str, at: u64| Pr { state: "merged".into(), waiting: false, title: title.into(), closed_ms: Some(at), ..pr(n, "dev", "t2") };
        // The judge reads on a thread of its own: back as soon as it is, else after `ms`.
        let wait = |ms: u64| {
            for _ in 0..ms / 10 {
                if !d.get(&id).unwrap().held() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        // Merged before it was held, and one that is something else: it stays on hold.
        d.sync_prs(&[pr(830, "main", "t1"), merged(828, "Ingest filters, the first try", since - 1), merged(829, "Fix a typo", since + 1)]);
        wait(500);
        assert!(d.get(&id).unwrap().held());
        assert_eq!(d.get(&id).unwrap().hold.unwrap().weighed, ["o/app#829"], "each read once; one merged before the hold isn't");
        // The filters merge: back, why said.
        d.sync_prs(&[pr(830, "main", "t1"), merged(829, "Fix a typo", since + 1), merged(831, "Ingest page list filters", since + 2)]);
        wait(5_000);
        let back = d.get(&id).unwrap();
        assert!(!back.held());
        assert_eq!(back.back.unwrap().why, "PR #831 \"Ingest page list filters\" merged, which looks like what it waited for");
    }

    /// The tower's own hold of a merge wait under review is no user's words
    /// to weigh: PRs that merge in its space (another one, or its own on
    /// GitHub) never bring it back through the judge, whatever it says.
    #[test]
    fn a_merge_in_the_space_never_wakes_the_towers_hold_of_a_merge_wait() {
        let s = shared();
        let mut d = Decisions::telling(s.clone(), || Level::Decisions);
        d.judge = Some(|_, _| Some(true));
        let under = Pr { review: Some(crate::reviews::Brief { status: "reviewing".into(), ..Default::default() }), ..pr(41, "dev", "t1") };
        d.sync_prs(std::slice::from_ref(&under));
        let mut set = crate::questions::wait_set("t1", "s-t1", "Over to you for the merge of #41 now.", "Over to you for the merge of #41 now.", "");
        set.space = Some("Shop".into());
        crate::daemon::card::sync(&mut set);
        d.sync_questions(std::slice::from_ref(&set), &|_| State::Stopped, &|| true);
        let id = d.for_question(&set.id).first().cloned().expect("its decision");
        let hold = d.get(&id).unwrap().hold.expect("held as it came");
        assert_eq!((hold.by.as_str(), hold.reason.as_str()), ("tower", crate::decisions::REVIEW_WAITS));
        let merged = |n: u64, title: &str| Pr { state: "merged".into(), waiting: false, title: title.into(), closed_ms: Some(hold.since_ms + 1), ..pr(n, "dev", "t2") };
        // Another PR merges in the space, then its own on GitHub: the judge says yes to each, and is never asked.
        d.sync_prs(&[under.clone(), merged(40, "Cart totals")]);
        d.sync_prs(&[Pr { review: Some(crate::reviews::Brief { status: "ended".into(), ..Default::default() }), ..merged(41, "Release") }, merged(40, "Cart totals")]);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let now = d.get(&id).unwrap();
        assert!(now.held(), "{:?}", now.back);
        assert!(now.hold.unwrap().weighed.is_empty(), "never weighed");
    }

    #[test]
    fn the_state_carries_the_queue_and_the_orbs_count() {
        let s = shared();
        let d = Decisions::new(s.clone());
        assert_eq!((s.get().decisions.len(), s.get().decisions_count), (0, 0));
        let both = || d.raise_for(raise("Shop", "t1", "Tabs or a sidebar?"), vec![Who::new("t2", "s-t2")]);
        let (r, made, _) = both();
        assert!(r.fresh && made.kind == Kind::Raised && !both().0.fresh);
        d.sync_prs(&[pr(89, "main", "t3"), pr(88, "dev", "t4")]);
        let st = s.get();
        assert_eq!((st.decisions.len(), st.decisions_count), (2, 2));
        // The merge is older (its PRs were found long ago) and two sessions wait on each: it is first.
        assert_eq!(st.decisions[0]["kind"], "merge");
        let v = &st.decisions[1];
        assert_eq!(
            (v["id"].as_str(), v["kind"].as_str(), v["space"].as_str(), v["state"].as_str()),
            (Some(r.id.as_str()), Some("raised"), Some("Shop"), Some("open"))
        );
        assert_eq!(
            (v["waiting"].as_u64(), v["count"].as_u64(), v["muted"].as_bool(), v["pick"].is_null()),
            (Some(2), Some(2), Some(false), true)
        );
        assert_eq!(
            v["sessions"],
            json!([{ "address": "t1", "name": "s-t1", "waiting": true }, { "address": "t2", "name": "s-t2", "waiting": true }])
        );
        let m = &st.decisions[0];
        assert_eq!(
            m["prs"].as_array().map(|a| a
                .iter()
                .map(|p| (
                    p["repo"].as_str().unwrap(),
                    p["number"].as_u64().unwrap(),
                    p["base"].as_str().unwrap(),
                    p["checks"].as_str().unwrap()
                ))
                .collect::<Vec<_>>()),
            Some(vec![("o/app", 88, "dev", "pass"), ("o/app", 89, "main", "pass")])
        );
        assert_eq!(m["options"][0], json!({ "label": "Merge PR #88 into dev", "why": "checks passing", "pick": true }));
        // The state's JSON has them under these names.
        let json = s.json();
        assert!(json["decisions"].is_array() && json["decisions_count"] == 2);
        // A session works on something else: it no longer waits on the raise.
        d.session_seen("t1", false);
        assert_eq!(s.get().decisions[1]["waiting"], 1);
        // Answered, and the PRs merged: the queue is empty.
        assert_eq!(d.answered(&r.id, "Tabs").map(|d| (d.state, d.answer)), Some((State::Answered, "Tabs".to_string())));
        d.sync_prs(&[Pr { state: "merged".into(), ..pr(89, "main", "t3") }, Pr { state: "merged".into(), ..pr(88, "dev", "t4") }]);
        assert_eq!((s.get().decisions.len(), s.get().decisions_count), (0, 0));
        assert_eq!(d.get(&r.id).map(|d| d.state), Some(State::Answered));
        assert_eq!(d.list(None, true)["closed"].as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn a_muted_spaces_decisions_stay_out_of_the_main_queue_and_the_count() {
        let s = shared();
        let mut d = Decisions::new(s.clone());
        d.muted = Arc::new(|| vec!["docs".to_string()]);
        let (shop, ..) = d.raise(raise("Shop", "t1", "Tabs or a sidebar?"));
        let (docs, _, told) = d.raise(raise("Docs", "t2", "Rename the guide?"));
        assert!(!told, "a muted space's decision is not said");
        let st = s.get();
        assert_eq!(st.decisions_count, 1, "the orb counts what is outside muted spaces");
        // The state holds them all, each saying whether its space is muted: the space's own view shows its.
        assert_eq!(
            st.decisions.iter().map(|v| (v["id"].as_str().unwrap().to_string(), v["muted"].as_bool().unwrap())).collect::<Vec<_>>().len(),
            2
        );
        assert!(st.decisions.iter().any(|v| v["id"] == docs.id.as_str() && v["muted"] == true));
        assert!(st.decisions.iter().any(|v| v["id"] == shop.id.as_str() && v["muted"] == false));
        // The main list leaves it out; asked for by its space, it is there.
        let main = d.list(None, false);
        assert_eq!((main["count"].as_u64(), main["decisions"][0]["id"].as_str()), (Some(1), Some(shop.id.as_str())));
        let own = d.list(Some("doc"), false);
        assert_eq!(
            (own["space"].as_str(), own["count"].as_u64(), own["decisions"][0]["id"].as_str()),
            (Some("Docs"), Some(1), Some(docs.id.as_str()))
        );
        assert_eq!(d.list(Some("Shop"), false)["count"], 1);
        assert_eq!(d.list(Some("nowhere"), false)["count"], 0);
        // Unmuted: back in the queue and the count.
        d.muted = Arc::new(Vec::new);
        d.change(|_, _| ());
        assert_eq!(s.get().decisions_count, 2);
    }

    #[test]
    fn a_decision_is_told_once_and_a_repeat_only_when_the_tower_tells_everything() {
        let quiet = Decisions::new(shared());
        let (first, _, told) = quiet.raise(raise("Shop", "t1", "Deploy the tickets change?"));
        assert!(first.fresh && told, "the first time: one alert, one sentence");
        // It raises the very same twice more: one decision, nothing said again.
        let (again, _, told_again) = quiet.raise(raise("Shop", "t1", "Deploy the tickets change?"));
        let (third, d, told_third) = quiet.raise(raise("Shop", "t1", "Deploy the tickets change?"));
        assert_eq!((again.id.as_str(), third.id.as_str(), d.waiting(), d.count), (first.id.as_str(), first.id.as_str(), 1, 3));
        // Another session's is its own, and told.
        assert!(quiet.raise(raise("Shop", "t2", "Deploy the tickets change?")).2);
        assert!(!told_again && !told_third, "a repeat says nothing at `decisions`");
        assert!(!quiet.tells(std::slice::from_ref(&first.id), true), "nor does a question or a merge that joins it");
        // Something no decision stands for is told as it was before.
        assert!(quiet.tells(&[], true) && !quiet.tells(&[], false) && quiet.tells(&["d000000000000".into()], true));
        // The tower tells everything: the old alert each time, as before there were decisions.
        let loud = Decisions::telling(shared(), || Level::Everything);
        assert!(loud.raise(raise("Shop", "t1", "Deploy the tickets change?")).2);
        let (same, _, told) = loud.raise(raise("Shop", "t1", "Deploy the tickets change?"));
        assert!(!same.fresh && told, "still one decision, and the alert it always made");
        assert_eq!(loud.shared.get().decisions.len(), 1);
        // A failure is the brain's to say then; at a quiet level the tower says it, once.
        let f = || Failure {
            task: "a3.2".into(),
            title: "fix the login".into(),
            space: None,
            who: Some(Who::new("t5", "api")),
            why: "the tests fail".into(),
        };
        assert!(!loud.failed(f()).2);
        assert!(quiet.failed(f()).2 && !quiet.failed(f()).2);
    }

    #[test]
    fn three_sessions_prs_of_one_repo_are_one_merge_said_once() {
        let s = shared();
        let d = Decisions::new(s.clone());
        // Each session's turn ends on its PR, one after the other.
        let mut prs = vec![pr(89, "main", "t1")];
        d.sync_prs(&prs);
        assert!(d.tells_merge(&prs, true), "the first: one alert, one sentence");
        for (n, session) in [(88, "t2"), (90, "t3")] {
            prs.push(pr(n, "dev", session));
            d.sync_prs(&prs);
            assert!(!d.tells_merge(&prs[prs.len() - 1..], true), "another PR of the repo joins it and says nothing");
        }
        let st = s.get();
        assert_eq!((st.decisions.len(), st.decisions_count), (1, 1));
        let v = &st.decisions[0];
        assert_eq!((v["kind"].as_str(), v["waiting"].as_u64(), v["count"].as_u64()), (Some("merge"), Some(3), Some(3)));
        assert_eq!(v["prs"].as_array().map(|a| a.iter().map(|p| p["number"].as_u64().unwrap()).collect::<Vec<_>>()), Some(vec![88, 90, 89]), "into dev before into main");
        assert_eq!(v["title"], "Merge PR #88 into dev, then PR #90 into dev, then PR #89 into main (o/app)");
        // While the tower tells everything, each turn that ends on a PR is said, as before; still one decision.
        let loud = Decisions::telling(shared(), || Level::Everything);
        loud.sync_prs(&prs);
        assert!(loud.tells_merge(&prs[..1], true) && loud.tells_merge(&prs[1..], true) && !loud.tells_merge(&prs, false));
        assert_eq!(loud.shared.get().decisions.len(), 1);
    }

    /// A session moved by resuming its conversation in another terminal
    /// (another space's tab, a reopen): its decisions wait for it a while,
    /// and are the new terminal's once it goes on there.
    #[test]
    fn a_resumed_session_keeps_its_decisions() {
        let s = shared();
        let d = Decisions::new(s.clone());
        let (raised, ..) = d.raise(raise("Shop", "t1", "Deploy dev now or wait for tonight?"));
        let prs = [pr(88, "dev", "t1")];
        d.sync_prs(&prs);
        let merge = d.for_prs(&prs)[0].clone();
        // Its terminal is gone: nothing closes at once.
        d.session_gone_later("t1");
        assert_eq!(d.get(&raised.id).map(|d| d.state), Some(State::Open));
        // Its conversation goes on in t9: the raise and the merge are t9's, waiting as before.
        d.carry_over("t1", "t9", Some("Support"));
        let r = d.get(&raised.id).unwrap();
        assert_eq!((r.state, r.sessions.iter().map(|w| w.address.as_str()).collect::<Vec<_>>()), (State::Open, vec!["t9"]));
        assert_eq!(r.space.as_deref(), Some("Support"), "with its session, to the space it went on in");
        // Its old space going quiet now leaves it alone; a merge stays in the space it was raised in.
        assert_eq!(d.space_over("Shop", false), 0);
        assert_eq!(d.get(&merge).unwrap().space.as_deref(), Some("Shop"));
        assert!(d.get(&merge).unwrap().sessions.iter().all(|w| w.address == "t9"));
        // t1 isn't asked about again; and once the grace is over a gone t1 closes nothing of t9's.
        let d = Decisions { gone_grace_ms: 0, ..d };
        d.session_gone_later("t1");
        assert_eq!(d.get(&raised.id).map(|d| d.state), Some(State::Open));
        // A session that really ended: its raise closes once the grace is over.
        let (other, ..) = d.raise(raise("Docs", "t5", "Rename the guide?"));
        d.session_gone_later("t5");
        assert_eq!(d.get(&other.id).map(|d| d.state), Some(State::Stopped));
        // Twice in one decision (both terminals were in it): one entry.
        let (both, ..) = d.raise(raise("Shop", "t2", "Tabs or a sidebar?"));
        d.raise(raise("Shop", "t3", "Tabs or a sidebar?"));
        d.carry_over("t2", "t3", None);
        assert_eq!(d.get(&both.id).unwrap().sessions.iter().map(|w| w.address.as_str()).collect::<Vec<_>>(), ["t3"]);
    }

    /// A space goes quiet: what was raised there is over, the PR that waits
    /// stays the user's; closed or archived, the merge goes too.
    #[test]
    fn a_quiet_space_keeps_only_its_merges_and_a_closed_one_nothing() {
        let s = shared();
        let d = Decisions::new(s.clone());
        let (raised, ..) = d.raise(raise("Shop", "t1", "Tabs or a sidebar?"));
        let (other, ..) = d.raise(raise("Docs", "t5", "Rename the guide?"));
        let prs = [pr(88, "dev", "t2")];
        d.sync_prs(&prs);
        let merge = d.for_prs(&prs)[0].clone();
        assert_eq!(s.get().decisions_count, 3);
        // Its sessions end, one by one: the raise goes with its session, the merge stays with nobody waiting.
        d.session_gone("t1");
        d.session_gone("t2");
        assert_eq!(d.get(&raised.id).map(|d| d.state), Some(State::Stopped));
        assert_eq!(d.get(&merge).map(|d| (d.state, d.waiting(), d.closed_ms)), Some((State::Open, 0, None)));
        d.session_gone("t2");
        assert_eq!(s.get().decisions.len(), 2, "told again that it is gone: nothing more");
        // The space is quiet: nothing else was open there, and the merge still is.
        let (late, ..) = d.raise(Raise { detail: String::new(), who: None, ..raise("shop", "t1", "Delete the old staging database?") });
        assert_eq!(d.space_over("Shop", false), 1);
        assert_eq!(d.get(&late.id).map(|d| d.state), Some(State::Stopped));
        assert!(s.get().decisions.iter().any(|v| v["id"] == merge.as_str()) && s.get().decisions_count == 2);
        assert_eq!(d.space_over("Shop", false), 0);
        // Archived or closed: the merge goes too, and doesn't come back while its PR waits.
        assert_eq!(d.space_over("Shop", true), 1);
        assert_eq!(d.get(&merge).map(|d| d.state), Some(State::Stopped));
        d.sync_prs(&prs);
        assert_eq!(s.get().decisions.iter().map(|v| v["id"].as_str().unwrap().to_string()).collect::<Vec<_>>(), std::slice::from_ref(&other.id), "the other space's is untouched");
    }

    #[test]
    fn decisions_come_back_after_a_restart_without_being_said_again() {
        let dir = std::env::temp_dir().join(format!("tower-decisions-daemon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("decisions.json");
        let before = Decisions::at(shared(), path.clone());
        let (r, _, told) = before.raise(raise("Shop", "t1", "Tabs or a sidebar?"));
        before.sync_prs(&[pr(88, "dev", "t2")]);
        assert!(told && path.exists());
        // Another run: the same decisions, in the state at once, and nothing told twice.
        let s = shared();
        let after = Decisions::at(s.clone(), path.clone());
        assert_eq!((s.get().decisions.len(), s.get().decisions_count), (2, 2));
        assert_eq!(after.get(&r.id).map(|d| (d.title, d.told)), Some(("Tabs or a sidebar?".to_string(), true)));
        let (same, _, told) = after.raise(raise("Shop", "t1", "Tabs or a sidebar?"));
        assert_eq!((same.id.as_str(), same.fresh, same.waiting, told), (r.id.as_str(), false, 1, false));
        // What was open at the start was told by the run before: the merge too.
        after.told_all();
        assert!(!after.tells_merge(&[pr(88, "dev", "t2")], true));
        // Its session is gone: the raise is over; the dismissal is kept.
        after.session_gone("t1");
        assert_eq!(after.get(&r.id).map(|d| d.state), Some(State::Stopped));
        let merge = after.for_prs(&[pr(88, "dev", "t2")])[0].clone();
        assert_eq!(after.dismiss(&merge).map(|d| d.state).ok(), Some(State::Dismissed));
        let last = Decisions::at(shared(), path);
        assert!(last.shared.get().decisions.is_empty());
        assert_eq!(last.get(&merge).map(|d| d.state), Some(State::Dismissed));
        last.sync_prs(&[pr(88, "dev", "t2")]);
        assert!(last.shared.get().decisions.is_empty(), "a dismissed merge stays away while its PR waits");
        assert!(!last.tells_merge(&[pr(88, "dev", "t2")], true), "and its session's next turn on it says nothing");
        assert!(
            Decisions::telling(shared(), || Level::Everything).tells_merge(&[pr(88, "dev", "t2")], true),
            "telling everything, as before"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_blocked_session_the_tower_cant_read_is_told_once_and_counted() {
        let s = shared();
        let quiet = Decisions::telling(s.clone(), || Level::Decisions);
        assert!(quiet.blocked(Some("Shop".into()), Who::new("t4", "api"), "Asks to use Frobnicate"), "the first time: told");
        assert!(!quiet.blocked(Some("Shop".into()), Who::new("t4", "api"), "Asks to use Frobnicate: step 2"), "a new status line says nothing again");
        let st = s.get();
        assert_eq!((st.decisions.len(), st.decisions_count), (1, 1), "on the orb's count, as the red dot was");
        assert_eq!(st.decisions[0]["kind"], "blocked");
        quiet.session_blocked("t4", true);
        assert_eq!(s.get().decisions_count, 1);
        quiet.session_blocked("t4", false);
        assert_eq!((s.get().decisions.len(), s.get().decisions_count), (0, 0), "answered in its terminal: gone");
        // Answered there, as its line in the record says (the Mac's Record: "You answered").
        let over = quiet.list(None, true)["closed"][0]["id"].as_str().map(String::from).and_then(|id| quiet.get(&id)).unwrap();
        let e = entry_of(&over);
        assert_eq!((e.status.as_deref(), e.source.as_deref(), e.session.as_deref()), (Some("answered"), Some("terminal:t4"), Some("t4")));
        assert_eq!(e.text, "Asks to use Frobnicate: step 2 -> in its own terminal");
        // The tower tells everything: the plain notice each time, as before.
        let loud = Decisions::telling(shared(), || Level::Everything);
        assert!(loud.blocked(None, Who::new("t4", "api"), "Asks to use Frobnicate"));
        assert!(loud.blocked(None, Who::new("t4", "api"), "Asks to use Frobnicate"));
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// One real call each (`cargo test live_hold_judge -- --ignored`): a
    /// merged PR read against the words a merge was held with.
    #[test]
    #[ignore]
    fn live_hold_judge() {
        let pr = |n: u64, title: &str, head: &str| Pr { repo: "eyzhub/eyzflow".into(), number: n, title: title.into(), base: "dev".into(), head: head.into(), state: "merged".into(), ..Default::default() };
        let words = "wait for the ingest filters then we go for prod";
        let started = std::time::Instant::now();
        let yes = judge_merged(words, &pr(831, "Ingest page: list filters (Published, Ready to publish, Empty)", "feat/ingest-list-filters"));
        let no = judge_merged(words, &pr(832, "Fix a typo in the README", "chore/readme-typo"));
        eprintln!("took {} ms: the filters PR {yes:?}, the typo PR {no:?}", started.elapsed().as_millis());
        assert_eq!((yes, no), (Some(true), Some(false)));
    }

    /// The user is told of a PR's merge once, when its merge card comes:
    /// a turn that ends on the PR while its review runs (no card yet) says
    /// nothing; the card, made later, is said once.
    #[test]
    fn a_merge_is_told_once_when_its_card_comes() {
        let shared = Shared::new(crate::daemon::state::State::new("off", "test", "test"));
        let d = Decisions::new(shared);
        let heard: Arc<Mutex<Vec<String>>> = Arc::default();
        let said = heard.clone();
        d.on_back(move |_, line| said.lock().unwrap().push(line.to_string()));
        let pr = |status: &str| Pr {
            repo: "eyzhub/eyzflow".into(),
            number: 989,
            base: "main".into(),
            state: "open".into(),
            session: "t1rc".into(),
            name: "eyzflow".into(),
            space: Some("dashboard-date-format".into()),
            waiting: true,
            found_ms: 1_000,
            review: Some(crate::reviews::Brief { status: status.into(), ..Default::default() }),
            ..Default::default()
        };
        d.sync_prs(&[pr("reviewing")]);
        assert!(!d.tells_merge(&[pr("reviewing")], true), "no card yet: not told at the turn's end");
        assert!(heard.lock().unwrap().is_empty());
        d.sync_prs(&[pr("agreed")]);
        assert_eq!(heard.lock().unwrap().len(), 1, "told once, as its card comes");
        assert!(heard.lock().unwrap()[0].contains("Merge PR #989 into main"), "{:?}", heard.lock().unwrap());
        d.sync_prs(&[pr("agreed")]);
        assert!(!d.tells_merge(&[pr("agreed")], true), "the card was said already");
        assert_eq!(heard.lock().unwrap().len(), 1);
    }

    /// The card saying a file can't be read: raised once, closed by itself
    /// when it reads. "Go on without it" that can't be done leaves it open,
    /// with why; "wait" only takes it off the queue.
    #[test]
    fn a_file_that_cant_be_read_is_one_card_with_the_users_word() {
        use crate::daemon::unread::{Kept, card};
        let shared = Shared::new(crate::daemon::state::State::new("off", "test", "test"));
        let d = Decisions::new(shared.clone());
        let c = |why: &str| Some(card(Kept::Prs, std::path::Path::new("/s/ui/prs.json"), "08:10", why));
        let (id, _) = d.offer_unread("prs", c("permission denied")).unwrap();
        assert_eq!(d.offer_unread("prs", c("permission denied")).unwrap(), (id.clone(), false));
        assert!(d.unread_card_open("prs") && !d.unread_card_open("reviews"));
        let of = d.get(&id).unwrap();
        assert!(of.title == "The tower can't read its file of its pull requests" && of.detail.contains("/s/ui/prs.json can't be read since 08:10: permission denied"), "{} {}", of.title, of.detail);
        assert!(of.options.iter().all(|o| !o.pick), "neither is suggested");
        // Its buttons say all they do, and neither is ever made a rule of.
        assert_eq!(of.view(false)["sends"], json!([]));
        assert!(of.options.iter().all(|o| decisions::rule_for(of.kind, &of.why, &of.title, None, &o.label).is_none()));
        // (No watch runs in a test, so nothing can be put aside.)
        let agenda = |_: &crate::agenda::Cmd| -> crate::protocol::Response { panic!("no agenda") };
        let (send, reopen) = (|_: &str, _: &str| -> Result<Value> { panic!("nobody is sent this") }, |_: &crate::reopen::Pick| -> Result<Value> { panic!("no reopen") });
        let (accounts, plan) = (|_: bool| -> Result<Value> { panic!("no accounts") }, |_: &str, _: &str, _: &str| -> Result<Value> { panic!("no plan") });
        let asks = Asks::new(shared, Arc::new(crate::daemon::lan::hub::Hub::default()), "normal");
        let carry = Carry { asks: &asks, send: &send, agenda: &agenda, reopen: &reopen, accounts: &accounts, plan: &plan };
        assert!(matches!(d.answer_with(&id, &json!({ "choice": 1 }), true, &carry), Err(Refused::Failed(_))));
        assert!(matches!(d.answer_with(&id, &json!({ "other": "what is in it?" }), true, &carry), Err(Refused::Bad(_))));
        assert!(d.unread_card_open("prs"));
        assert_eq!(d.answer_with(&id, &json!({ "choice": 0 }), true, &carry).unwrap()["answer"], "Wait for it");
        assert!(!d.unread_card_open("prs") && d.offer_unread("prs", None).is_none());
        // It reads: an open one stops.
        let (id, _) = d.offer_unread("reviews", c("it is empty")).unwrap();
        d.offer_unread("reviews", None);
        assert!(!d.unread_card_open("reviews") && d.get(&id).is_none_or(|d| d.closed_ms.is_some()));
    }
}
