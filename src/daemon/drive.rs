//! Driving, the daemon's side (`crate::drive` has the rules): each look of
//! the missions gathers what moves in every space with a goal, and sends
//! the space's own tower its note, or raises it when it is stuck. What the
//! tower hands out on a note is kept as its step (`handed`), a third time
//! the same is refused (`refuses`), and `tower drive …` lands in `request`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::agenda::{Ledger, TaskState};
use crate::drive::{self, Card, Drive, Ended, Facts, Here, Hold, Settings, Space, Verdict};
use crate::orders::Orders;
use crate::hc::SessionStatus;
use crate::missions::{self, Seen, State};
use crate::prs::Pr;
use crate::prscore::Path as Merge;
use crate::spaces::{self, Spaces};
use super::sendq::Fresh;

/// What driving does outside this file.
pub trait Hands: Send + Sync {
    fn settings(&self) -> Settings;
    /// Hands `text` to the space's own tower, never to another brain.
    fn note(&self, space: &str, text: &str) -> Result<()>;
    /// Raises it to the user: the decision's id.
    fn raise(&self, space: &str, text: &str, detail: &str) -> String;
    /// What was raised needs no answer any more: closed, with why.
    fn withdraw(&self, id: &str, why: &str);
    /// What a session said last, whole.
    fn said(&self, address: &str) -> String;
    /// The user stopped its latest turn (Esc), after `since_ms`.
    fn stopped(&self, address: &str, since_ms: u64) -> bool;
    fn record(&self, space: &str, status: &str, text: &str);
    /// How the card `id`, no longer open, ended.
    fn ended(&self, _id: &str) -> Ended {
        Ended::Dismissed
    }
    /// Tells the space's own tower that it is stopped (`note` asks it for a step).
    fn tell(&self, _space: &str, _text: &str) {}
    /// Takes these out of the send queue; what they were: "to web: …".
    fn unqueue(&self, _ids: &[u64]) -> Vec<String> {
        vec![]
    }
    /// Those of them that still wait there.
    fn queued(&self, ids: &[u64]) -> Vec<u64> {
        ids.to_vec()
    }
    /// The user put this decision on hold.
    fn on_hold(&self, _id: &str) -> bool {
        false
    }
    /// The user talks with this session themselves (`drive::TALK_MS`).
    fn talking(&self, _address: &str, _now: u64) -> bool {
        false
    }
    /// The model's answer to a question about a step (`crate::orders`).
    fn ask(&self, _question: &str) -> Result<String> {
        bail!("there is no reader")
    }
}

/// How long the reader of a step has (`tower queue` waits for it).
const READ: std::time::Duration = std::time::Duration::from_secs(30);
/// The steps whose reading is kept: the same words are read once.
const READ_KEPT: usize = 64;

/// A step a brain hands out.
#[derive(Debug, Clone, Copy, Default)]
pub struct Out<'a> {
    /// The space it goes to; empty: none is known.
    pub space: &'a str,
    /// The space whose own tower hands it out (None: the main tower).
    pub own: Option<&'a str>,
    /// The session it goes to; empty: a new one.
    pub session: &'a str,
    pub text: &'a str,
    /// Whether its tower's turn began with a drive's note (None: that isn't known).
    pub on: Option<bool>,
}

impl Out<'_> {
    /// The spaces with a mission it concerns: where it goes, then its tower's own.
    fn spaces<'s>(&self, s: &'s Spaces) -> Vec<(&'s str, &'s missions::Mission)> {
        let mut all: Vec<(&str, &missions::Mission)> = vec![];
        for (name, m) in [Some(self.space), self.own].into_iter().flatten().filter(|n| !n.trim().is_empty()).filter_map(|n| missions::of(s, n)) {
            if !all.iter().any(|(n, _)| *n == name.as_str()) {
                all.push((name, m));
            }
        }
        all
    }

    fn place(&self) -> &str {
        if self.space.is_empty() { self.own.unwrap_or("no space") } else { self.space }
    }
}

/// A hold as its tower reads it.
fn why_held(h: &Hold) -> String {
    match h {
        Hold::Off => "driving is switched off".into(),
        Hold::Muted => "the user muted this space".into(),
        Hold::Standing => "it is a standing space now".into(),
        Hold::Over => "the space is closed".into(),
        Hold::Stopped(w) if w.trim().is_empty() => "the user stopped this space".into(),
        Hold::Stopped(w) => format!("the user stopped this space (\"{}\")", crate::briefs::clip(w, 160)),
        Hold::Dismissed => "the user dismissed the card about it, so it isn't driven until they say go or ask for something new there".into(),
        Hold::Esc(who) => format!("the user stopped {who} themselves (Esc)"),
        Hold::Talk(who) => format!("the user talks with {who} themselves"),
        h => h.line(),
    }
}

/// Whether what a tower hands out in the space of `m` now is the drive's own
/// (`on`: `Out::on`). Not known, as after a restart: when one of its notes
/// went out there today. And on whatever note, a moment after one of them.
fn of_the_drive(m: &missions::Mission, on: Option<bool>, now: u64) -> bool {
    on.unwrap_or_else(|| m.drive.today(now)) || m.drive.on_note(now)
}

/// One look, as the missions have it.
pub struct Look<'a> {
    pub sessions: &'a [Seen],
    pub towers: &'a BTreeMap<String, Value>,
    /// Instructions waiting in the send queue, by session.
    pub queued: &'a BTreeMap<String, usize>,
    pub ledger: &'a Ledger,
    /// The live plans, as the state carries them.
    pub plans: &'a [Value],
    pub prs: &'a [Pr],
    /// How far `[prs] auto_merge` goes now.
    pub auto_merge: crate::prscore::Reach,
    /// The decisions open in a space, or of its sessions, those on hold too.
    pub waits: &'a dyn Fn(&str, &[&str]) -> Vec<(String, String)>,
    /// The bug spaces about to be closed.
    pub closing: &'a BTreeSet<String>,
    pub near: Option<String>,
    pub bugs_paused: bool,
    /// Notes may go out (not at the first look after a while away).
    pub act: bool,
    pub now: u64,
}

#[derive(Default)]
struct Inner {
    /// Since when nothing there has moved.
    still: BTreeMap<String, u64>,
    /// The session whose turn the user stopped, asked once each time a space comes to rest.
    esc: BTreeMap<String, Option<String>>,
    /// Since when a PR has waited for the same thing.
    waiting: BTreeMap<String, u64>,
    facts: BTreeMap<String, Facts>,
    verdicts: BTreeMap<String, Verdict>,
    said: BTreeMap<String, String>,
    /// What each step read lately orders, the latest last.
    read: Vec<(String, Orders)>,
    /// The spaces were looked at since the daemon started.
    looked: bool,
}

#[derive(Clone)]
pub struct Driver {
    ui: PathBuf,
    hands: Arc<dyn Hands>,
    inner: Arc<Mutex<Inner>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The account near its usage limit, in words: any the Mac has, whoever
/// runs on it (work moves on to the others when one runs out). One whose
/// usage nobody can read may be: it counts as near, and so does no account.
pub fn near(accounts: &Value, stop: f64, now: u64) -> Option<String> {
    let Some(board) = crate::usage::of_state(&json!({ "accounts": accounts })).filter(|b| !b.list.is_empty()) else {
        return Some("no account's usage can be read".into());
    };
    board.list.iter().find_map(|l| {
        if l.out_until_ms.is_some_and(|t| t > now) {
            return Some(format!("the {} account is out of usage", l.name));
        }
        if l.five_hour.is_none() && l.seven_day.is_none() {
            return Some(format!("the {} account's usage can't be read", l.name));
        }
        [("5-hour", &l.five_hour), ("weekly", &l.seven_day)].into_iter().find_map(|(what, w)| {
            let w = w.as_ref().filter(|w| w.used >= stop && w.resets_ms.is_none_or(|r| r > now))?;
            Some(format!("the {} account is at {:.0} % of its {what} limit", l.name, w.used))
        })
    })
}

/// A PR of the space: on its way without the tower (`true`), or open with
/// nobody on it. None: closed, or its card waits for the user. `since`:
/// since when it has waited for the same thing.
fn stands(p: &Pr, auto: crate::prscore::Reach, since: &mut dyn FnMut(&str) -> u64, now: u64) -> Option<(bool, String)> {
    let n = format!("PR #{}", p.number);
    if !p.open() {
        if !crate::into_dev::owing(p) {
            return None;
        }
        return Some(match p.follow.as_ref().map(|f| (f.state.as_str(), f.why.as_str())) {
            Some(("handed", why)) => (false, format!("{n} is merged, its checks on dev aren't shown: {why}")),
            _ => (true, format!("{n}'s checks run on dev")),
        });
    }
    let on = |what: String| Some((true, what));
    let left = |what: String| Some((false, what));
    if p.draft {
        return left(format!("{n} is still a draft"));
    }
    if p.mergeable == "conflicting" {
        return left(format!("{n} has conflicts with {}", p.base));
    }
    if p.checks.state == "failing" {
        return left(format!("{n}'s CI fails: {}", p.checks.failing.join(", ")));
    }
    // What it waits for may never come: after a while it is nobody's.
    let mut wait = |what: String| {
        let long = now.saturating_sub(since(&what)) >= drive::PR_WAIT_MS;
        if long { left(format!("{n} has waited for hours: {what}")) } else { on(format!("{n}: {what}")) }
    };
    match p.review.as_ref().map(|r| r.status.as_str()) {
        Some("reviewing") => return wait("its reviewer is on it".into()),
        Some("changes") => return left(format!("{n}: its reviewer asked for changes")),
        _ => {}
    }
    if p.checks.state == "pending" {
        return wait("its CI runs".into());
    }
    match crate::prscore::auto_path(p, auto) {
        Merge::Ready => wait("the tower merges it".into()),
        Merge::Waits(what) => wait(what),
        Merge::Yours(_) | Merge::Off => None,
    }
}

fn facts(l: &Look, space: &str, m: &missions::Mission, hands: &dyn Hands, waiting: &mut BTreeMap<String, u64>) -> Facts {
    let sessions: Vec<&Seen> = l.sessions.iter().filter(|x| x.space.eq_ignore_ascii_case(space)).collect();
    let addresses: Vec<&str> = sessions.iter().map(|x| x.address.as_str()).collect();
    let mut f = Facts {
        tower: l.towers.iter().find(|(k, _)| k.eq_ignore_ascii_case(space)).map(|(_, t)| t["status"].as_str().unwrap_or("").to_string()),
        waits: (l.waits)(space, &addresses),
        closing: l.closing.iter().any(|c| c.eq_ignore_ascii_case(space)),
        near: l.near.clone(),
        bugs_paused: l.bugs_paused,
        ..Default::default()
    };
    for x in &sessions {
        let mut job = x.job.as_ref();
        if let Some(j) = job.filter(|j| j.stuck) {
            f.left.push(format!("{}: {}", x.name, j.line));
            job = None;
        }
        f.here.push(Here { address: x.address.clone(), name: x.name.clone(), status: SessionStatus::parse(&x.status), job: job.map(|j| j.line.clone()), said: hands.said(&x.address), talk: hands.talking(&x.address, l.now) });
        if let Some(n) = l.queued.get(&x.address).filter(|n| **n > 0) {
            f.moving.push(format!("{n} instruction{} on the way to {}", if *n == 1 { "" } else { "s" }, x.name));
        }
    }
    for t in l.ledger.in_flight_tasks(space, &addresses) {
        let title = crate::briefs::clip(if t.title.is_empty() { &t.instruction } else { &t.title }, 100);
        match t.state {
            TaskState::Queued | TaskState::Running => f.moving.push(format!("task {} is {}: {title}", t.id, t.state.word())),
            TaskState::DoneClaimed => f.left.push(format!("task {} is said to be done, and not checked: {title}", t.id)),
            _ => f.left.push(format!("task {} is {}: {title}{}", t.id, t.state.word(), if t.why.is_empty() { String::new() } else { format!(" ({})", t.why) })),
        }
    }
    let mine = |t: &crate::agenda::Task| t.space.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(space)) || addresses.contains(&t.session.as_str());
    f.done = l.ledger.agendas.iter().flat_map(|a| a.tasks.iter()).filter(|t| t.state == TaskState::Verified && mine(t)).map(|t| (t.since_ms, t.instruction.clone())).collect();
    let mut mark: Vec<String> = m.drive.met.iter().map(|x| x.item.clone()).collect();
    for p in l.plans.iter().filter(|p| p["launched"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(space)) && p["status"].as_str().is_none_or(|s| s == "live")) {
        for st in p["stages"].as_array().into_iter().flatten() {
            let (id, state) = (st["id"].as_str().unwrap_or("?"), st["state"].as_str().unwrap_or("waiting"));
            mark.push(format!("{id}={state}"));
            if state != "done" {
                f.left.push(format!("plan stage {id} is {state}: {}", st["title"].as_str().unwrap_or("")));
            }
        }
    }
    for p in l.prs.iter().filter(|p| p.space.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(space)) || addresses.contains(&p.session.as_str())) {
        let passed = p.validation.as_ref().map(|v| v.checks.iter().filter(|c| c.passed()).count()).unwrap_or(0);
        mark.push(format!("{}:{}:{}:{passed}", p.key(), p.state, p.head_sha));
        let mut since = |what: &str| *waiting.entry(format!("{} {what}", p.key())).or_insert(l.now);
        match stands(p, l.auto_merge, &mut since, l.now) {
            Some((true, what)) => f.moving.push(what),
            Some((false, what)) => f.left.push(what),
            None => {}
        }
    }
    mark.sort();
    f.mark = mark.join("|");
    f
}

/// The space as its mission has it.
fn space_of(s: &Spaces, name: &str, m: &missions::Mission) -> Space {
    Space {
        name: name.to_string(),
        goal: missions::goal_of(s, name).to_string(),
        done_when: m.done_when.clone(),
        standing: m.standing,
        muted: spaces::muted_in(s, name),
        state: m.state,
        over: m.archived_ms.is_some() || m.closing_ms.is_some(),
    }
}

impl Driver {
    pub fn new(ui: PathBuf, hands: Arc<dyn Hands>) -> Driver {
        Driver { ui, hands, inner: Arc::default() }
    }

    pub fn settings(&self) -> Settings {
        self.hands.settings()
    }

    fn update<R>(&self, space: &str, f: impl FnOnce(&mut Drive) -> R) -> Option<R> {
        spaces::update_in(&self.ui, |s| s.missions.get_mut(space).map(|m| f(&mut m.drive)))
    }

    /// One look at every space with sessions, each acted on. (In the missions' own look: one at a time.)
    pub fn look(&self, l: &Look) {
        let set = self.hands.settings();
        let s = spaces::load_from(&self.ui);
        let live: BTreeSet<&str> = l.sessions.iter().map(|x| x.space.as_str()).collect();
        let mut seen = BTreeSet::new();
        for (name, m) in s.missions.iter().filter(|(n, _)| live.contains(n.as_str())) {
            seen.insert(name.clone());
            let space = space_of(&s, name, m);
            let mut f = facts(l, name, m, &*self.hands, &mut lock(&self.inner).waiting);
            // It was stuck, and moved since: how to go on is no question any more.
            let mut withdrawn = false;
            if let Some(r) = m.drive.raised.as_ref().filter(|r| r.mark != f.mark && f.waits.iter().any(|(id, _)| *id == r.id)) {
                withdrawn = true;
                self.hands.withdraw(&r.id, "the work there went on");
                f.waits.retain(|(id, _)| *id != r.id);
            }
            let still = {
                let mut inner = lock(&self.inner);
                if drive::still(&f) && l.act {
                    Some(*inner.still.entry(name.clone()).or_insert(l.now))
                } else {
                    (inner.still.remove(name), inner.esc.remove(name));
                    None
                }
            };
            let mut d = m.drive.clone();
            d.follow(&f, missions::day_start(l.now));
            d.read_on(&f, l.now);
            Self::agree(&mut d, &space, m);
            // Its card is closed: what the user said on it.
            let mut stopped = false;
            if let Some(r) = d.raised.clone().filter(|r| !f.waits.iter().any(|(id, _)| *id == r.id)) {
                stopped = d.answered(if withdrawn { Ended::Over } else { self.hands.ended(&r.id) }, l.now);
            }
            let esc = || {
                if let Some(known) = lock(&self.inner).esc.get(name) {
                    return known.clone();
                }
                let who = f.here.iter().find(|h| self.hands.stopped(&h.address, m.drive.go_ms)).map(|h| h.name.clone());
                lock(&self.inner).esc.insert(name.clone(), who.clone());
                who
            };
            let mut v = drive::verdict(&space, &mut d, &f, &set, still, &esc, l.now);
            // (What they put on hold doesn't wait for them now.)
            if matches!(v, Verdict::Hold(Hold::You(_) | Hold::Stuck)) && !f.waits.is_empty() && f.waits.iter().all(|(id, _)| self.hands.on_hold(id)) {
                v = Verdict::Hold(Hold::OnHold(f.waits.iter().map(|(_, t)| t.clone()).collect()));
            }
            // (Driving is off, and was never on there: nothing is noted down.)
            if d != m.drive && (set.enabled || !m.drive.is_empty()) {
                // (Unless a command changed it meanwhile: the next look sees it whole.)
                self.update(name, |now| {
                    if *now == m.drive {
                        *now = d.clone();
                    }
                });
            }
            // Stopped, by whatever: what is still on its way there is taken back, and its tower told.
            // (Not while config.toml can't be read just now: then they wait.)
            if stopped || d.note.is_some() || !d.waiting.is_empty() {
                if let Some(h) = self.barred(&space, &d, &set, &f.here).filter(|h| *h != Hold::Off || !set.unread) {
                    self.halt(name, &h, stopped);
                }
            }
            // What went in, or was taken out, waits no more.
            let there: Vec<u64> = d.waiting.iter().chain(&d.others).copied().collect();
            if !there.is_empty() {
                let still = self.hands.queued(&there);
                if still != there {
                    let gone = |id: &u64| there.contains(id) && !still.contains(id);
                    self.update(name, |now| {
                        now.waiting.retain(|id| !gone(id));
                        now.others.retain(|id| !gone(id));
                    });
                }
            }
            if l.act {
                self.act(&space, &d, &f, &v, l.now);
            }
            let mut inner = lock(&self.inner);
            let line = match &v {
                Verdict::Note => "its tower is asked for the next step".to_string(),
                Verdict::Raise(w) => w.clone(),
                Verdict::Hold(h) => h.line(),
            };
            if inner.said.get(name) != Some(&line) {
                if !matches!(&v, Verdict::Hold(Hold::Off | Hold::NoGoal)) {
                    eprintln!("[drive] {name}: {line}");
                }
                inner.said.insert(name.clone(), line);
            }
            inner.facts.insert(name.clone(), f);
            inner.verdicts.insert(name.clone(), v);
        }
        let mut inner = lock(&self.inner);
        inner.looked = true;
        let Inner { still, esc, facts, verdicts, said, waiting, .. } = &mut *inner;
        still.retain(|k, _| seen.contains(k));
        esc.retain(|k, _| seen.contains(k));
        facts.retain(|k, _| seen.contains(k));
        verdicts.retain(|k, _| seen.contains(k));
        said.retain(|k, _| seen.contains(k));
        waiting.retain(|k, _| l.prs.iter().any(|p| k.starts_with(&format!("{} ", p.key()))));
    }

    fn act(&self, space: &Space, d: &Drive, f: &Facts, v: &Verdict, now: u64) {
        let name = &space.name;
        match v {
            Verdict::Note => {
                let text = drive::note(space, d, f, now);
                match self.hands.note(name, &text) {
                    Ok(()) => {
                        self.update(name, |d| d.noted(now));
                        // Still from here on: its tower's turn comes first.
                        lock(&self.inner).still.remove(name);
                        self.hands.record(name, "drive", &text);
                    }
                    Err(e) => eprintln!("[drive] {name}: its tower didn't take the note: {e:#}"),
                }
            }
            Verdict::Raise(_) => {
                if let Some((card, words)) = d.card(f) {
                    self.raise(space, d, card, &words);
                }
            }
            Verdict::Hold(_) => {}
        }
    }

    /// Why nothing of the drive's goes out there now: off, stopped, muted,
    /// over, or a turn there the user stopped (Esc).
    fn barred(&self, space: &Space, d: &Drive, set: &Settings, here: &[Here]) -> Option<Hold> {
        drive::barred(space, d, set).or_else(|| here.iter().find(|h| self.hands.stopped(&h.address, d.go_ms)).map(|h| Hold::Esc(h.name.clone())))
    }

    /// The drive of `space` is stopped (`why`): its steps that still wait
    /// are taken out of the queue, and its tower is told; when there was
    /// nothing of it on its way, only if `always`. The user's own stop takes
    /// back its tower's steps on other notes too. Sessions at work go on.
    fn halt(&self, space: &str, why: &Hold, always: bool) {
        let all = matches!(why, Hold::Stopped(_) | Hold::Dismissed);
        let taken = self.update(space, |d| {
            let mut ids = std::mem::take(&mut d.waiting);
            if all {
                ids.append(&mut d.others);
            }
            (d.note.take().is_some(), ids)
        });
        let Some((asked, ids)) = taken else { return };
        if !always && !asked && ids.is_empty() {
            return;
        }
        let taken = self.hands.unqueue(&ids);
        let mut text = format!("{} \"{space}\" is not driven now: {}. Hand out nothing more there on an earlier note; what is at work goes on.", drive::TAG, why_held(why));
        if !taken.is_empty() {
            text.push_str(&format!("\nTaken out of the queue, not sent:\n{}", taken.iter().map(|t| format!("- {}", crate::briefs::clip(t, 200))).collect::<Vec<_>>().join("\n")));
        }
        text.push_str("\nNothing to do or to answer.");
        eprintln!("[drive] {space}: stopped, {} waiting step(s) taken back", taken.len());
        self.hands.tell(space, &text);
    }

    /// The goal as the user last set or saw it (not as its own tower changed it on a note).
    fn agree(d: &mut Drive, space: &Space, m: &missions::Mission) {
        let own = m.goals.last().is_some_and(|g| g.by == missions::BY_NOTE);
        let now = drive::Agreed { goal: space.goal.trim().into(), done_when: space.done_when.trim().into() };
        if !space.goal.trim().is_empty() && d.agreed.as_ref() != Some(&now) {
            d.agree(&space.goal, &space.done_when, own);
        }
    }

    /// A brain handed `o` out to `name`, and it waits in `q` as `id` (`handed`, `key`).
    pub fn gone_out(&self, q: &super::sendq::SendQueue, o: &Out, name: &str, asked: bool, id: u64, now: u64) {
        if !asked && let Some(k) = self.key(o, now) {
            q.set_key(id, &k);
        }
        self.handed(o, name, asked, id, now);
    }

    /// What the send queue knows the step `o` by, so that it is looked at
    /// again as it goes in (`fresh`): each space it concerns, with whether it
    /// is a step of that one's drive. None while driving is off: then it is
    /// an instruction like any other.
    pub fn key(&self, o: &Out, now: u64) -> Option<String> {
        if !self.hands.settings().enabled {
            return None;
        }
        let s = spaces::load_from(&self.ui);
        let of: Vec<String> = o.spaces(&s).into_iter().map(|(name, m)| format!("{} {name}", if of_the_drive(m, o.on, now) { "drive" } else { "other" })).collect();
        Some(format!("{}{}", drive::KEY, of.join("\n")))
    }

    /// A step that waited in the queue as `key` goes in to `session` now
    /// (empty: a new one). It is held back for no more than what `may_go` and
    /// `judge` would refuse it for at this moment: a step on a note of another
    /// kind only for the user's own stop, and nothing with driving off. What
    /// is over by itself (the user talks with that session; config.toml can't
    /// be read just now) it waits for.
    pub fn fresh(&self, key: &str, session: &str) -> Fresh {
        let set = self.hands.settings();
        let of: Vec<(bool, &str)> = key.strip_prefix(drive::KEY).unwrap_or("").lines().filter_map(|l| l.split_once(' ')).map(|(k, name)| (k == "drive", name)).collect();
        let own = of.iter().any(|(own, _)| *own);
        if !set.enabled {
            return if own { Fresh::Drop(why_held(&Hold::Off)) } else { Fresh::Keep };
        }
        let s = spaces::load_from(&self.ui);
        for (own, space) in of {
            let Some((name, m)) = missions::of(&s, space) else { continue };
            let mut here = lock(&self.inner).facts.get(name).map(|f| f.here.clone()).unwrap_or_default();
            if !session.is_empty() && !here.iter().any(|h| h.address == session) {
                here.push(Here { address: session.into(), name: session.into(), ..Default::default() });
            }
            let bar = m.drive.stop_hold().or_else(|| self.barred(&space_of(&s, name, m), &m.drive, &set, &here).filter(|_| own));
            match bar {
                Some(Hold::Off) => return Fresh::Wait("config.toml can't be read just now".into()),
                Some(h) => return Fresh::Drop(why_held(&h)),
                None => {}
            }
        }
        // (Who is there isn't known yet, so neither is whose turn the user stopped.)
        if own && !lock(&self.inner).looked {
            return Fresh::Wait("the tower has only just started".into());
        }
        if !session.is_empty() && self.hands.talking(session, crate::history::now_ms()) {
            return Fresh::Wait(why_held(&Hold::Talk(session.into())));
        }
        Fresh::Keep
    }

    /// `tower drive off`: at once in every space.
    fn all_off(&self) {
        let s = spaces::load_from(&self.ui);
        for (name, _) in s.missions.iter().filter(|(_, m)| m.drive.note.is_some() || !m.drive.waiting.is_empty()) {
            self.halt(name, &Hold::Off, false);
        }
    }

    /// It is stuck: the user's word is asked for, once.
    fn raise(&self, space: &Space, d: &Drive, card: Card, words: &str) {
        let steps: Vec<String> = d.steps.iter().rev().take(4).map(|s| format!("- to {}: {}", s.name, s.text)).collect();
        let detail = format!("Goal: {}\nDone when: {}\n\nThe latest steps:\n{}", space.goal, space.done_when, if steps.is_empty() { "- none".into() } else { steps.join("\n") });
        let id = self.hands.raise(&space.name, words, &detail);
        self.update(&space.name, |d| d.raise(card, id));
        self.hands.record(&space.name, "drive-stuck", words);
    }

    /// The question how `d` goes on is answered by what happens now.
    fn unraise(&self, d: &Drive, why: &str) {
        if let Some(r) = &d.raised {
            self.hands.withdraw(&r.id, why);
        }
    }

    /// The space's row in the missions (`drive`).
    pub fn view(&self, s: &Spaces, name: &str) -> Option<Value> {
        let m = s.missions.get(name)?;
        let v = lock(&self.inner).verdicts.get(name).cloned()?;
        drive::view(&space_of(s, name, m), &m.drive, &v, &self.hands.settings())
    }

    /// A brain's instruction on anything but the user's words: `Err`, with
    /// why, when it isn't sent. What it orders is read every time, whatever
    /// note it is on, however long ago the drive's went out, and wherever it
    /// goes (`orders`: a model is asked, which takes seconds, so it comes
    /// last). The spaces decide the rest (`may_go`), both the one it goes to
    /// and its tower's own. And none goes into a session the user talks with
    /// themselves. With driving off nothing is read, as before there was any.
    pub fn judge(&self, o: &Out, now: u64) -> Result<(), String> {
        self.may_go(o, now)?;
        if !self.hands.settings().enabled {
            return Ok(());
        }
        if !o.session.is_empty() && self.hands.talking(o.session, now) {
            return Err(format!("not sent: the user talks with {} themselves, and nothing goes in there until half an hour after its last answer to them. Give it to another session, or leave it for later", o.session));
        }
        let orders = self.orders(o.text).map_err(|e| {
            eprintln!("[drive] {}: a step wasn't read: {e:#}", o.place());
            format!("not sent: the tower couldn't read what this step orders ({e:#}), and unread it doesn't go out by itself. Try it again in a minute; if it stays so, raise it to the user")
        })?;
        if !orders.none() {
            eprintln!("[drive] {}: a step is the user's: {}", o.place(), orders.line());
            if orders.unclear() {
                return Err(format!("not sent: it can't be told from its words whether this is the user's to decide ({}). Say in the step itself what is to be done, all of it, and send it again; if it is theirs to decide, raise it to them with your pick (tower raise)", orders.line()));
            }
            return Err(format!("not sent: only the user decides this ({}). Raise it to them with your pick (tower raise), then tower drive wait when nothing else is left; hand out another step meanwhile, if there is one", orders.line()));
        }
        // The user may have stopped the space while it was read.
        self.may_go(o, now)
    }

    /// What `text` orders that only the user decides, read once.
    fn orders(&self, text: &str) -> Result<Orders> {
        if let Some((_, o)) = lock(&self.inner).read.iter().find(|(t, _)| t == text) {
            return Ok(o.clone());
        }
        let o = crate::orders::read(text, &|q| self.hands.ask(q))?;
        let mut i = lock(&self.inner);
        i.read.push((text.into(), o.clone()));
        if i.read.len() > READ_KEPT {
            i.read.remove(0);
        }
        Ok(o)
    }

    /// `judge`, but for what the step orders: what the spaces it concerns say.
    fn may_go(&self, o: &Out, now: u64) -> Result<(), String> {
        let s = spaces::load_from(&self.ui);
        o.spaces(&s).into_iter().try_for_each(|(name, m)| self.lets(&s, name, m, o, now))
    }

    /// In a space the user stopped nothing is sent. On a drive's note
    /// (`Out::on`; not known, as after a restart, one that went out there
    /// today counts; one that went out a moment ago does either way): not
    /// while the drive itself may not go on. Not past the day's cap, once a
    /// note went out that day. And never the same step a third time with
    /// nothing moved: that is raised to the user instead, once.
    fn lets(&self, s: &Spaces, name: &str, m: &missions::Mission, o: &Out, now: u64) -> Result<(), String> {
        let (sp, set) = (space_of(s, name, m), self.hands.settings());
        let on = of_the_drive(m, o.on, now);
        let (looked, facts) = {
            let i = lock(&self.inner);
            (i.looked, i.facts.get(name).cloned())
        };
        let bar = match m.drive.stop_hold().filter(|_| set.enabled) {
            Some(h) => Some(h),
            None if !on => None,
            // (Who is there isn't known yet, so neither is whose turn the user stopped.)
            None if !looked && drive::barred(&sp, &m.drive, &set).is_none() => return Err("not sent: the tower has only just started and hasn't looked at this space yet. Try again in a minute".into()),
            _ => self.barred(&sp, &m.drive, &set, facts.as_ref().map(|f| f.here.as_slice()).unwrap_or_default()),
        };
        if let Some(h) = bar {
            return Err(format!("not sent: {}. Nothing goes out there on an earlier note; what is at work goes on", why_held(&h)));
        }
        if sp.goal.is_empty() || sp.standing || !set.enabled {
            return Ok(());
        }
        if (on || m.drive.today(now)) && let Some(why) = m.drive.bars(&set, now) {
            return Err(format!("not sent: {why}"));
        }
        // (No session there yet: nothing has moved.)
        let f = facts.unwrap_or_default();
        let card = Card { why: "step".into(), step: o.text.to_string(), mark: f.mark.clone(), ..Default::default() };
        if m.drive.told_off(o.text) {
            return Err("not sent: the user was asked about this step and said to try something else. Take another approach".into());
        }
        if !m.drive.refuses(o.text, &f) {
            return Ok(());
        }
        if m.drive.asked(&card) {
            return Err("not sent: this step went out twice again and nothing moved, and the user was asked about it already. Take another approach".into());
        }
        if m.drive.raised.is_none() {
            self.raise(&sp, &m.drive, card, &format!("The same step went out twice and nothing moved: “{}”. How should it go on?", crate::briefs::clip(o.text, 200)));
        }
        Err("not sent: this step went out twice already and nothing moved since. It is raised to the user; go on with another step, or another approach, if there is one".into())
    }

    /// A brain handed `o` out to `name`, on anything but the user's words, or
    /// (`asked`) on them. It waits in the send queue as `id` (0: gone out
    /// already). It counts in its tower's own space too, wherever it goes.
    /// With driving off nothing of it is kept.
    pub fn handed(&self, o: &Out, name: &str, asked: bool, id: u64, now: u64) {
        if !self.hands.settings().enabled {
            return;
        }
        let s = spaces::load_from(&self.ui);
        for (key, m) in o.spaces(&s).into_iter().take(if asked { 1 } else { 2 }) {
            if missions::goal_of(&s, key).is_empty() || m.standing {
                continue;
            }
            let mark = lock(&self.inner).facts.get(key).map(|f| f.mark.clone()).unwrap_or_default();
            let own = of_the_drive(m, o.on, now);
            self.update(key, |d| {
                d.handed(o.text, o.session, name, &mark, asked, now);
                if !asked && id > 0 {
                    d.queued(id, own);
                }
            });
            // (What the user asked for is in the record as their request.)
            if !asked {
                self.hands.record(key, "drive-step", &format!("{name}: {}", o.text));
            }
        }
    }

    /// The user's words to a space's tower: a plain stop or go is kept at
    /// once, whatever its tower makes of it. With driving off it is kept for
    /// when it is on again, and nobody is told: nothing is held there now.
    pub fn heard(&self, space: &str, words: &str, now: u64) {
        let on = self.hands.settings().enabled;
        let s = spaces::load_from(&self.ui);
        let Some((key, m)) = missions::of(&s, space) else { return };
        match drive::word_of(words) {
            _ if missions::goal_of(&s, key).is_empty() || m.standing => {}
            Some(drive::Word::Stop) => {
                self.unraise(&m.drive, "you said to stop there");
                self.update(key, |d| d.stop(words, now));
                eprintln!("[drive] {key}: stopped by the user: {words}");
                if on {
                    self.halt(key, &Hold::Stopped(words.into()), true);
                }
            }
            Some(drive::Word::Go) if m.drive.stopped.is_some() || m.drive.raised.is_some() || !m.drive.cards.is_empty() => {
                self.unraise(&m.drive, "you said to go on");
                self.go(&s, key, m, now);
                eprintln!("[drive] {key}: the user says go");
            }
            Some(drive::Word::Go) => {}
            // It may be a stop in other words: nothing goes out until its tower has read it.
            None if !on => {}
            None => {
                self.update(key, |d| d.reading = Some(drive::Reading { at_ms: now, taken: false }));
            }
        }
    }

    /// The user's go: with the goal as it stands, which they have before them.
    fn go(&self, s: &Spaces, key: &str, m: &missions::Mission, now: u64) {
        let (goal, done_when) = (missions::goal_of(s, key).to_string(), m.done_when.clone());
        self.update(key, |d| {
            d.go(now);
            d.agree(&goal, &done_when, false);
        });
        lock(&self.inner).esc.remove(key);
    }

    /// `tower drive status|met|done|wait|stop|go`. `session`: the plain
    /// agent session it came from (None: the user, or a brain).
    pub fn request(&self, action: &str, space: &str, item: Option<usize>, text: &str, session: Option<&str>, now: u64) -> Result<Value> {
        let s = spaces::load_from(&self.ui);
        let set = self.hands.settings();
        if action == "status" {
            let inner = lock(&self.inner);
            let known: Vec<String> = inner.verdicts.keys().cloned().collect();
            let only = match space.trim() {
                "" => None,
                w => Some(spaces::resolve(w, &known).with_context(|| format!("no open space \"{w}\""))?),
            };
            let rows: Vec<Value> = inner
                .verdicts
                .iter()
                .filter(|(n, _)| only.as_ref().is_none_or(|o| o == *n))
                .filter_map(|(n, v)| {
                    let m = s.missions.get(n)?;
                    let sp = space_of(&s, n, m);
                    let line = match v {
                        Verdict::Note => Hold::Soon.line(),
                        Verdict::Raise(_) => Hold::Stuck.line(),
                        Verdict::Hold(h) => h.line(),
                    };
                    let mut row = drive::view(&sp, &m.drive, v, &set).unwrap_or_else(|| json!({ "state": "not driven", "line": line }));
                    row["space"] = json!(n);
                    Some(row)
                })
                .collect();
            return Ok(json!({ "enabled": set.drives(), "spaces": rows }));
        }
        // (The switch itself is config.toml's.)
        if matches!(action, "on" | "off") {
            if action == "off" {
                self.all_off();
            }
            return Ok(json!({ "next": "Kept." }));
        }
        let names: Vec<String> = s.missions.iter().filter(|(_, m)| m.state != State::Closed && m.archived_ms.is_none()).map(|(n, _)| n.clone()).collect();
        // (Its whole name, or a part only one has: a stop never lands on another space.)
        let name = match spaces::resolve_only(space, &names) {
            Ok(n) => n,
            Err(several) if several.is_empty() => bail!("no open space \"{}\"", space.trim()),
            Err(several) => bail!("which space: {}?", several.join(", ")),
        };
        let m = &s.missions[&name];
        if let Some(who) = session {
            bail!("only the space's tower or the user says this, not a session ({who}): tell your space's tower what you found (tower queue)");
        }
        let goal = missions::goal_of(&s, &name).to_string();
        if goal.is_empty() {
            bail!("\"{name}\" has no goal: tower space goal \"{name}\" \"<the goal>\" --done-when \"<what counts as done>\"");
        }
        let looked = lock(&self.inner).facts.get(&name).cloned();
        let f = looked.clone().unwrap_or_default();
        let done_when = m.done_when.clone();
        self.update(&name, |d| Self::agree(d, &space_of(&s, &name, m), m));
        let say = |r: Option<Result<String, String>>| -> Result<String> { r.context("the space is gone")?.map_err(|e| anyhow::anyhow!(e.replace("<space>", &name))) };
        let next = match action {
            "met" => {
                let n = item.context("tower drive met <space> <number> \"<evidence>\"")?;
                let it = say(self.update(&name, |d| d.show(&goal, &done_when, n, text, now)))?;
                self.hands.record(&name, "drive-met", &format!("{it}: {}", text.trim()));
                let left = self.update(&name, |d| d.owed(&goal, &done_when).iter().filter(|i| d.evidence(i).is_none()).count()).unwrap_or(0);
                match left {
                    0 => format!("Kept. Every done-when is shown: tower drive done \"{name}\" \"<one line>\" once nothing else is open there."),
                    n => format!("Kept. {n} still to show."),
                }
            }
            "done" => {
                if looked.is_none() {
                    bail!("the tower has only just started and hasn't looked at \"{name}\" yet, so it can't tell what is open there: try again in a minute");
                }
                let open = drive::open_there(&f, m.drive.raised.as_ref().map(|r| r.id.as_str()));
                say(self.update(&name, |d| d.finish(&goal, &done_when, text, &open, now).map(|_| String::new())))?;
                self.unraise(&m.drive, "its goal is met");
                self.hands.record(&name, "drive-done", text.trim());
                "Its goal is met: no more notes. The space is ready to close once nothing there is open.".into()
            }
            "wait" => {
                say(self.update(&name, |d| d.wait(&f).map(|_| String::new())))?;
                "Kept: no more notes until one of those is answered.".into()
            }
            "stop" => {
                self.unraise(&m.drive, "you said to stop there");
                self.update(&name, |d| d.stop(text, now));
                self.hands.record(&name, "drive-stopped", text.trim());
                self.halt(&name, &Hold::Stopped(text.into()), true);
                format!("Not driven until the user says go: tower drive go \"{name}\"")
            }
            "go" => {
                self.unraise(&m.drive, "you said to go on");
                // Ready to close, and they want more of it: open again, or the look would leave it alone.
                if m.state == State::Ready && !done_when.trim().is_empty() {
                    spaces::update_in(&self.ui, |s| s.missions.get_mut(&name).map(|m| m.reopen_ready()));
                }
                self.go(&s, &name, m, now);
                self.hands.record(&name, "drive-go", text.trim());
                "Driven again.".to_string()
            }
            _ => bail!("tower drive on|off|status [<space>] | met <space> <number> \"<evidence>\" | done <space> \"<one line>\" | wait <space> | stop <space> \"<the user's words>\" | go <space>"),
        };
        let now_has = spaces::load_from(&self.ui);
        let mut v = json!({ "space": name, "next": next });
        if let Some(m) = now_has.missions.get(&name) {
            v["items"] = json!(m.drive.owed(&goal, &done_when).iter().map(|i| json!({ "text": i, "met": m.drive.evidence(i).is_some() })).collect::<Vec<_>>());
        }
        Ok(v)
    }
}

/// `Hands`, as the daemon has them.
pub struct Live {
    pub decisions: super::decisions::Decisions,
    /// Since when it is known whose words a session's prompts are: the daemon's start.
    pub since_ms: u64,
}

impl Hands for Live {
    fn settings(&self) -> Settings {
        // (Tests never read the user's config, nor drive on it.)
        if cfg!(test) { Settings { enabled: false, ..Default::default() } } else { crate::config::Config::live().drive }
    }

    fn note(&self, space: &str, text: &str) -> Result<()> {
        super::brains::note_own(space, text)
    }

    fn raise(&self, space: &str, text: &str, detail: &str) -> String {
        let opt = |label: &str, why: &str, pick| crate::decisions::Opt { label: label.into(), why: why.into(), pick, ..Default::default() };
        let options = vec![opt(drive::TRY, "its tower takes another approach", true), opt(drive::STOP, "nothing more goes out there until you say go", false)];
        let (raised, ..) = self.decisions.raise(crate::decisions::Raise { space: Some(space.into()), who: None, why: drive::STUCK.into(), text: text.into(), detail: detail.into(), options, by_tower: true });
        eprintln!("[drive] {space}: raised ({}): {text}", raised.id);
        raised.id
    }

    fn withdraw(&self, id: &str, why: &str) {
        self.decisions.over(id, why);
    }

    fn ended(&self, id: &str) -> Ended {
        use crate::decisions::State as S;
        match self.decisions.get(id) {
            Some(d) if d.state == S::Answered => Ended::Answered(d.answer),
            Some(d) if d.state == S::Dismissed => Ended::Dismissed,
            _ => Ended::Over,
        }
    }

    fn tell(&self, space: &str, text: &str) {
        if let Err(e) = super::brains::note_own(space, text) {
            eprintln!("[drive] {space}: its tower wasn't told: {e:#}");
        }
    }

    fn unqueue(&self, ids: &[u64]) -> Vec<String> {
        super::sendq::take_back(ids)
    }

    fn queued(&self, ids: &[u64]) -> Vec<u64> {
        super::sendq::still_queued(ids)
    }

    fn on_hold(&self, id: &str) -> bool {
        self.decisions.get(id).is_some_and(|d| d.hold.is_some())
    }

    fn talking(&self, address: &str, now: u64) -> bool {
        super::typed::talking(address, now, drive::TALK_MS, self.since_ms)
    }

    fn ask(&self, question: &str) -> Result<String> {
        // (Tests never ask the model.)
        if cfg!(test) { bail!("no model in tests") } else { crate::covered::ask_in(question, READ) }
    }

    fn said(&self, address: &str) -> String {
        super::sessions::registry().get(address).map(|s| s.said).unwrap_or_default()
    }

    fn stopped(&self, address: &str, since_ms: u64) -> bool {
        let Some(s) = super::sessions::registry().get(address).filter(|s| !s.transcript.is_empty()) else { return false };
        let p = Path::new(&s.transcript);
        let at = p.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64);
        at.is_some_and(|at| at > since_ms) && std::fs::read_to_string(p).is_ok_and(|t| crate::questions::stopped_by_user(&t))
    }

    fn record(&self, space: &str, status: &str, text: &str) {
        let entry = crate::history::Entry { kind: "space".into(), space: Some(space.into()), status: Some(status.into()), text: text.into(), record: true, ..Default::default() };
        crate::history::later(move || crate::history::append(entry));
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::agenda::{Reg, Tag};
    use crate::missions::Change;

    pub const T: u64 = 1_800_000_000_000;
    const STILL: u64 = drive::SETTLE_MS;

    /// A tower that takes notes, and what was done with it.
    #[derive(Default)]
    pub struct Fake {
        pub notes: Mutex<Vec<(String, String)>>,
        pub raised: Mutex<Vec<String>>,
        pub withdrawn: Mutex<Vec<String>>,
        /// It can't take a note now.
        pub deaf: Mutex<bool>,
        pub esc: Mutex<Vec<String>>,
        pub off: Mutex<bool>,
        /// What the user answered on its card (None: they dismissed it).
        pub answer: Mutex<Option<String>>,
        /// What its tower was told of a stop.
        pub told: Mutex<Vec<String>>,
        /// The send queue.
        pub queue: Mutex<Vec<u64>>,
        pub held: Mutex<bool>,
        /// What the reader finds in a step that says this: a kind of `orders`. Nothing else is an order.
        pub finds: Mutex<Vec<(String, &'static str)>>,
        /// The reader doesn't answer.
        pub blind: Mutex<bool>,
        /// The steps it was asked about.
        pub asked: Mutex<Vec<String>>,
        /// The sessions the user talks with themselves.
        pub talks: Mutex<Vec<String>>,
        /// config.toml can't be read just now.
        pub unread: Mutex<bool>,
    }

    impl Hands for Fake {
        fn settings(&self) -> Settings {
            Settings { enabled: !*lock(&self.off), unread: *lock(&self.unread), ..Default::default() }
        }
        fn talking(&self, address: &str, _: u64) -> bool {
            lock(&self.talks).iter().any(|a| a == address)
        }
        fn note(&self, space: &str, text: &str) -> Result<()> {
            if *lock(&self.deaf) {
                bail!("it is stuck on its own screen");
            }
            lock(&self.notes).push((space.into(), text.into()));
            Ok(())
        }
        fn raise(&self, _: &str, text: &str, _: &str) -> String {
            let mut r = lock(&self.raised);
            r.push(text.into());
            format!("d{}", r.len())
        }
        fn withdraw(&self, id: &str, why: &str) {
            lock(&self.withdrawn).push(format!("{id}: {why}"));
        }
        fn said(&self, address: &str) -> String {
            format!("{address} did its part.\n\n**Left:** the tests.")
        }
        fn stopped(&self, address: &str, _: u64) -> bool {
            lock(&self.esc).iter().any(|a| a == address)
        }
        fn record(&self, _: &str, _: &str, _: &str) {}
        fn ended(&self, _: &str) -> Ended {
            lock(&self.answer).clone().map_or(Ended::Dismissed, Ended::Answered)
        }
        fn tell(&self, _: &str, text: &str) {
            lock(&self.told).push(text.into());
        }
        fn unqueue(&self, ids: &[u64]) -> Vec<String> {
            let mut q = lock(&self.queue);
            let out = ids.iter().filter(|id| q.contains(id)).map(|id| format!("to web: step {id}")).collect();
            q.retain(|id| !ids.contains(id));
            out
        }
        fn queued(&self, ids: &[u64]) -> Vec<u64> {
            ids.iter().copied().filter(|id| lock(&self.queue).contains(id)).collect()
        }
        fn on_hold(&self, _: &str) -> bool {
            *lock(&self.held)
        }
        fn ask(&self, question: &str) -> Result<String> {
            let step = question.rsplit_once("<step>\n").and_then(|(_, s)| s.strip_suffix("\n</step>\n")).unwrap().to_string();
            lock(&self.asked).push(step.clone());
            if *lock(&self.blind) {
                bail!("it took longer than 30 s");
            }
            let found: Vec<(&str, &str)> = lock(&self.finds).iter().filter(|(w, _)| step.contains(w.as_str())).map(|(_, k)| (*k, "its words")).collect();
            Ok(crate::orders::tests::answer(&found))
        }
    }

    impl Driver {
        /// `judge`, of a step of the space's own tower into it, for a new session.
        pub fn judged(&self, space: &str, text: &str, on: Option<bool>, now: u64) -> Result<(), String> {
            self.judge(&Out { space, own: Some(space), text, on, ..Default::default() }, now)
        }
        /// `judged`, on a note of another kind.
        pub fn refuses(&self, space: &str, text: &str) -> Result<(), String> {
            self.judged(space, text, Some(false), crate::history::now_ms())
        }
        pub fn did(&self, space: &str, text: &str, session: &str, name: &str, asked: bool, now: u64) {
            self.did_as(space, text, session, name, asked, 0, now)
        }
        #[allow(clippy::too_many_arguments)]
        pub fn did_as(&self, space: &str, text: &str, session: &str, name: &str, asked: bool, id: u64, now: u64) {
            self.handed(&Out { space, own: Some(space), session, text, on: None }, name, asked, id, now)
        }
    }

    impl Driver {
        /// Why a step of shop's own tower for t5, of the drive (`own`) or on
        /// another note, doesn't go in now: "waits: …", or why it is dropped.
        fn held(&self, own: bool) -> Option<String> {
            match self.fresh(&format!("{}{} shop", drive::KEY, if own { "drive" } else { "other" }), "t5") {
                Fresh::Keep => None,
                Fresh::Drop(why) => Some(why),
                Fresh::Wait(why) => Some(format!("waits: {why}")),
                Fresh::Text(_) => unreachable!(),
            }
        }
    }

    /// A space "shop" with two done-whens, one session (t5) and its own tower.
    struct Shop {
        hands: Arc<Fake>,
        d: Driver,
        ledger: Ledger,
        prs: Vec<Pr>,
        waits: Vec<(String, String)>,
        status: &'static str,
        tower: &'static str,
        near: Option<String>,
    }

    impl Drop for Shop {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.d.ui.parent().unwrap());
        }
    }

    impl Shop {
        fn new(tag: &str) -> Shop {
            let dir = std::env::temp_dir().join(format!("tower-drive-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let ui = dir.join("ui");
            std::fs::create_dir_all(&ui).unwrap();
            spaces::update_in(&ui, |s| missions::goal_by(s, "shop", Some("Gift cards pay orders"), Some("A gift card pays an order; its tests pass"), &Change::by("you"), T - 1));
            let hands = Arc::new(Fake::default());
            Shop { d: Driver::new(ui, hands.clone()), hands, ledger: Ledger::default(), prs: vec![], waits: vec![], status: "done", tower: "ready", near: None }
        }

        fn look(&self, now: u64) {
            let sessions = [Seen { space: "shop".into(), address: "t5".into(), name: "web".into(), status: self.status.into(), ..Default::default() }];
            let towers = BTreeMap::from([("shop".to_string(), json!({ "status": self.tower }))]);
            let waits = |_: &str, _: &[&str]| self.waits.clone();
            self.d.look(&Look {
                sessions: &sessions,
                towers: &towers,
                queued: &BTreeMap::new(),
                ledger: &self.ledger,
                plans: &[],
                prs: &self.prs,
                auto_merge: crate::prscore::Reach::On,
                waits: &waits,
                closing: &BTreeSet::new(),
                near: self.near.clone(),
                bugs_paused: true,
                act: true,
                now,
            });
        }

        /// Looked at until it has been still long enough.
        fn settle(&self, now: u64) -> u64 {
            self.look(now);
            self.look(now + STILL);
            now + STILL
        }

        fn notes(&self) -> usize {
            lock(&self.hands.notes).len()
        }

        fn view(&self) -> Value {
            self.d.view(&spaces::load_from(&self.d.ui), "shop").unwrap_or_default()
        }

        fn ask(&self, action: &str, item: Option<usize>, text: &str, now: u64) -> Result<Value> {
            self.d.request(action, "shop", item, text, None, now)
        }
    }

    #[test]
    fn a_space_is_driven_step_by_step_until_every_done_when_is_shown() {
        let mut s = Shop::new("loop");
        s.look(T);
        assert_eq!(s.notes(), 0, "only just still");
        s.look(T + STILL);
        assert_eq!(s.notes(), 1);
        let (to, text) = lock(&s.hands.notes)[0].clone();
        assert!(to == "shop" && text.contains("- web (t5): the tests.") && text.contains("leave it paused"), "{text}");
        // Once: its tower is on it, then hands out the step, and the session works.
        s.look(T + STILL + 20_000);
        s.tower = "working";
        s.look(T + STILL + 40_000);
        s.d.did("shop", "Write the gift card tests and run them", "t5", "web", false, T + STILL + 50_000);
        (s.tower, s.status) = ("ready", "working");
        s.look(T + 300_000);
        assert_eq!((s.notes(), s.view()["state"].as_str(), s.view()["next"].as_str()), (1, Some("driving"), Some("Write the gift card tests and run them")));
        // It stops: the next note. Its tower shows the done-whens and says it is met.
        s.status = "done";
        let now = s.settle(T + 600_000);
        assert_eq!(s.notes(), 2);
        assert!(s.ask("done", None, "all of it", now).unwrap_err().to_string().contains("not shown yet: 1. A gift card pays an order"));
        s.ask("met", Some(1), "order 12 paid with a gift card", now).unwrap();
        assert!(s.ask("met", Some(2), "npm test: 40 passed", now).unwrap()["next"].as_str().unwrap().contains("tower drive done \"shop\""));
        s.ask("done", None, "Gift cards pay orders", now).unwrap();
        for h in 1..5 {
            s.settle(now + h * 3_600_000);
        }
        assert_eq!((s.notes(), s.view()["state"].as_str()), (2, Some("finished")), "met: no more notes");
        // "Drive it again" (its view's button): it is, though it was ready to close.
        spaces::update_in(&s.d.ui, |x| x.missions.get_mut("shop").unwrap().state = State::Ready);
        s.look(now + 5 * 3_600_000);
        assert_eq!(s.view()["state"].as_str(), Some("finished"));
        s.ask("go", None, "", now + 5 * 3_600_000).unwrap();
        s.settle(now + 6 * 3_600_000);
        assert_eq!((s.notes(), s.view()["state"].as_str()), (3, Some("driving")));
        // Not a session's to say, whatever it found.
        assert!(s.d.request("done", "shop", None, "x", Some("t5"), now).unwrap_err().to_string().contains("only the space's tower or the user"));
    }

    #[test]
    fn the_same_step_a_third_time_is_not_sent_but_raised_once() {
        let mut s = Shop::new("third");
        s.look(T);
        let step = "Fix the failing gift card test in cart.test.ts";
        for i in 0..2 {
            assert!(s.d.refuses("shop", step).is_ok());
            s.d.did("shop", step, "t5", "web", false, T + i);
        }
        let why = s.d.refuses("shop", step).unwrap_err();
        assert!(why.contains("not sent") && why.contains("raised"), "{why}");
        assert!(s.d.refuses("shop", step).is_err());
        assert_eq!(lock(&s.hands.raised).len(), 1, "one card, however often it is tried");
        // Stuck, and then it moves (a done-when shown), or its goal is met: nobody has to answer the card.
        let mut moved = Shop::new("moved");
        moved.look(T);
        for i in 0..2 {
            moved.d.did("shop", step, "t5", "web", false, T + i);
        }
        assert!(moved.d.refuses("shop", step).is_err());
        moved.waits = vec![("d1".into(), "How should it go on?".into())];
        moved.look(T + 1_000);
        assert_eq!((moved.view()["state"].as_str(), lock(&moved.hands.withdrawn).len()), (Some("yours"), 0));
        moved.ask("met", Some(1), "order 12 paid with a gift card", T + 2_000).unwrap();
        moved.look(T + 3_000);
        assert_eq!((moved.view()["state"].as_str(), lock(&moved.hands.withdrawn).clone()), (Some("driving"), vec!["d1: the work there went on".to_string()]));
        // "Go on" is its answer too.
        for i in 0..2 {
            moved.d.did("shop", step, "t5", "web", false, T + 4_000 + i);
        }
        assert!(moved.d.refuses("shop", step).is_err());
        moved.d.heard("shop", "go on", T + 5_000);
        assert_eq!(lock(&moved.hands.withdrawn).last().unwrap(), "d2: you said to go on");
        assert!(moved.d.refuses("shop", step).is_ok());
        // What the user themself keeps asking for is shown as the step, and never held against it.
        let theirs = Shop::new("asked");
        theirs.look(T);
        for i in 0..5 {
            theirs.d.did("shop", step, "t5", "web", true, T + i);
        }
        assert!(theirs.d.refuses("shop", step).is_ok());
        theirs.look(T + 1_000);
        assert_eq!(theirs.view()["next"].as_str(), Some(step));
        theirs.settle(T + 60_000);
        assert_eq!((theirs.notes(), lock(&theirs.hands.raised).len()), (1, 0));
        // While its card is open, no note; once answered, it goes on.
        s.waits = vec![("d1".into(), "The same step went out twice".into())];
        let now = s.settle(T + 600_000);
        assert_eq!((s.notes(), s.view()["state"].as_str()), (0, Some("yours")));
        s.waits.clear();
        *lock(&s.hands.answer) = Some("ask the API team for the fixture".into());
        s.settle(now + 600_000);
        assert_eq!(s.notes(), 1);
        assert!(s.d.refuses("shop", step).is_ok());
    }

    const STEP: &str = "Fix the failing gift card test in cart.test.ts";

    /// Stuck on STEP, its card (d1) open.
    fn stuck(tag: &str) -> Shop {
        let mut s = Shop::new(tag);
        s.look(T);
        for i in 0..2 {
            s.d.did("shop", STEP, "t5", "web", false, T + i);
        }
        assert!(s.d.refuses("shop", STEP).is_err());
        s.waits = vec![("d1".into(), "How should it go on?".into())];
        s.look(T + 1_000);
        assert_eq!(s.view()["state"], "yours");
        s
    }

    impl Shop {
        /// The daemon starts again: only what is on disk is left.
        fn restart(&mut self) {
            self.d = Driver::new(self.d.ui.clone(), self.hands.clone());
        }

        /// The card is closed: with these words, or dismissed.
        fn closes(&mut self, answer: Option<&str>) {
            *lock(&self.hands.answer) = answer.map(String::from);
            self.waits.clear();
        }
    }

    /// What the user says on the stuck card holds, over a restart too.
    #[test]
    fn the_stuck_cards_answer_is_followed() {
        let hour = 3_600_000;
        for restart in [false, true] {
            let tag = |t: &str| format!("card-{t}-{restart}");
            // Its own stop, a stop in words, one left for later: not driven, its tower told once.
            for (n, words) in [drive::STOP, "stop", "leave it for now", "that's enough for today"].iter().enumerate() {
                let mut s = stuck(&tag(&format!("stop{n}")));
                s.closes(Some(words));
                if restart {
                    s.restart();
                }
                for h in 1..4 {
                    s.settle(T + h * hour);
                }
                assert_eq!((s.notes(), s.view()["state"].as_str(), lock(&s.hands.told).len()), (0, Some("stopped"), 1), "{words}");
                s.d.heard("shop", "go on", T + 5 * hour);
                s.settle(T + 5 * hour);
                assert_eq!(s.notes(), 1, "{words}: until they say go");
            }
            // Dismissed: a stop too; new work of theirs there lifts it.
            let mut s = stuck(&tag("dismissed"));
            s.closes(None);
            if restart {
                s.restart();
            }
            for h in 1..4 {
                s.settle(T + h * hour);
            }
            assert_eq!((s.notes(), lock(&s.hands.raised).len(), s.view()["line"].as_str()), (0, 1, Some("You dismissed its card. Say go, or ask for something new there.")));
            s.d.did("shop", "Add a refund button", "t5", "web", true, T + 5 * hour);
            s.settle(T + 5 * hour);
            assert_eq!(s.notes(), 1);
            // Their own words, and "Try something else": in the next note as they were said, once.
            for (n, words) in ["use the other provider, \"Acme\"", drive::TRY].iter().enumerate() {
                let mut s = stuck(&tag(&format!("words{n}")));
                s.closes(Some(words));
                s.look(T + 2_000);
                if restart {
                    s.restart();
                }
                let now = s.settle(T + hour);
                assert_eq!(s.notes(), 1);
                assert!(lock(&s.hands.notes)[0].1.contains(&format!("in these words: \"{words}\"")), "{}", lock(&s.hands.notes)[0].1);
                assert_eq!(s.d.refuses("shop", STEP).is_err(), *words == drive::TRY, "told to try something else: not that step again");
                s.d.did("shop", "Write the refunds and run their tests", "t5", "web", false, now + 1);
                s.settle(now + hour);
                assert!(!lock(&s.hands.notes)[1].1.contains(words), "said once");
            }
        }
    }

    /// Stuck on the same again after they answered: no second card.
    #[test]
    fn the_same_card_never_comes_twice_for_the_same_reason() {
        let mut s = stuck("twice");
        s.closes(Some("ask Jo about it"));
        s.look(T + 2_000);
        for i in 0..2 {
            assert!(s.d.refuses("shop", STEP).is_ok());
            s.d.did("shop", STEP, "t5", "web", false, T + 3_000 + i);
        }
        assert!(s.d.refuses("shop", STEP).unwrap_err().contains("asked about it already"));
        s.settle(T + 600_000);
        assert_eq!((lock(&s.hands.raised).len(), s.view()["state"].as_str()), (1, Some("held")));
        assert!(s.view()["line"].as_str().unwrap().starts_with("Still stuck where you were asked before"));
        // They say go: a fresh start.
        s.d.heard("shop", "go on", T + 700_000);
        s.settle(T + 800_000);
        assert_eq!(s.notes(), 1);
    }

    /// Each kind of stop takes back what waits, tells its tower once, and
    /// holds a step on the note it has already; a restart in between or not.
    #[test]
    fn a_stop_of_any_kind_holds_for_everything_not_yet_sent() {
        type Stop = fn(&mut Shop, u64);
        let stops: [(&str, Stop, &str); 6] = [
            ("button", |s, now| drop(s.ask("stop", None, "", now).unwrap()), "the user stopped this space"),
            ("words", |s, now| s.d.heard("shop", "wait", now), "the user stopped this space (\"wait\")"),
            ("off", |s, now| { *lock(&s.hands.off) = true; s.ask("off", None, "", now).unwrap(); }, "driving is switched off"),
            ("mute", |s, _| { spaces::update_in(&s.d.ui, |x| spaces::set_mute(x, "shop", true)); }, "the user muted this space"),
            ("esc", |s, _| lock(&s.hands.esc).push("t5".into()), "the user stopped web themselves (Esc)"),
            ("closed", |s, _| { spaces::update_in(&s.d.ui, |x| x.missions.get_mut("shop").unwrap().state = State::Closed); }, "the space is closed"),
        ];
        for (what, stop, why) in stops {
            for restart in [false, true] {
                let mut s = Shop::new(&format!("halt-{what}-{restart}"));
                let now = s.settle(T);
                assert_eq!(s.notes(), 1);
                // Two steps of it wait to go in, and one the user asked for.
                *lock(&s.hands.queue) = vec![7, 8, 9];
                s.d.did_as("shop", "Write the tests", "t5", "web", false, 7, now + 1);
                s.d.did_as("shop", "Then the docs", "t5", "web", false, 8, now + 2);
                s.d.did_as("shop", "Rename the button", "t5", "web", true, 9, now + 3);
                s.look(now + 1_000);
                assert_eq!((s.d.held(true), s.d.held(false)), (None, None));
                stop(&mut s, now + 2_000);
                if restart {
                    s.restart();
                    s.look(now + 2_500);
                }
                assert!(s.d.held(true).is_some_and(|w| w.starts_with(why)), "{what}: held as it goes in, before any look");
                // A step on another note: only their own stop holds it.
                assert_eq!(s.d.held(false).is_some_and(|w| w.starts_with(why)), matches!(what, "button" | "words"), "{what}");
                assert!(s.d.refuses("shop", "Write the refunds").unwrap_err().contains(why), "{what}");
                s.look(now + 3_000);
                s.look(now + 60_000);
                assert_eq!(*lock(&s.hands.queue), [9], "{what}: its own steps only");
                let told = lock(&s.hands.told).clone();
                assert!(told.len() == 1 && told[0].contains(why) && told[0].contains("- to web: step 7") && told[0].contains("Nothing to do"), "{what}: {told:?}");
            }
        }
    }

    /// After a restart nobody knows whose words its tower is on: what a note
    /// of hours ago let it hand out is judged all the same.
    #[test]
    fn a_step_of_a_turn_nobody_knows_is_judged_as_on_the_last_note() {
        let mut s = Shop::new("unknown");
        let noted = s.settle(T);
        s.d.did("shop", "Write the refunds and run their tests", "t5", "web", false, noted + 1);
        let later = noted + 3_600_000;
        s.restart();
        s.tower = "working";
        s.look(later);
        let deploys = "Deploy it to production";
        lock(&s.hands.finds).push((deploys.into(), "release"));
        assert!(s.d.judged("shop", deploys, None, later).unwrap_err().contains("only the user decides this"));
        assert!(s.d.judged("shop", deploys, Some(false), later).unwrap_err().contains("only the user decides this"), "another note's turn, an hour after");
        *lock(&s.hands.off) = true;
        assert!(s.d.judged("shop", "Write the refunds", None, later).unwrap_err().contains("driving is switched off"));
        // Never driven, and driving on: read all the same.
        let s = Shop::new("undriven");
        s.look(T);
        lock(&s.hands.finds).push((deploys.into(), "release"));
        assert!(s.d.judged("shop", deploys, None, T).is_err());
        // Driving off: as before there was any.
        *lock(&s.hands.off) = true;
        lock(&s.hands.asked).clear();
        assert!(s.d.judged("shop", deploys, None, T).is_ok() && s.d.judged("", deploys, Some(false), T).is_ok());
        assert!(lock(&s.hands.asked).is_empty());
    }

    const LIVE: &str = "PR 12 is reviewed: bring it into main and put it live";

    /// "shop" driven, its tower at its note; "billing" with a goal and no
    /// session yet, "scratch" with neither. `LIVE` is a merge.
    fn on_its_note(tag: &str) -> (Shop, u64) {
        let mut s = Shop::new(tag);
        spaces::update_in(&s.d.ui, |x| {
            missions::goal_by(x, "billing", Some("Invoices"), Some("They print"), &Change::by("you"), T - 1);
            x.missions.entry("scratch".into()).or_default();
        });
        lock(&s.hands.finds).push((LIVE.into(), "merge"));
        let at = s.settle(T);
        assert_eq!(s.notes(), 1);
        s.tower = "working";
        s.look(at + 1_000);
        (s, at)
    }

    /// 22 Dec, the third look at #52: an order went out unread into a space
    /// with no goal, or a new one, and a quarter of an hour after the note.
    #[test]
    fn a_step_is_read_wherever_it_goes_and_however_late() {
        let (s, at) = on_its_note("read-anywhere");
        for space in ["shop", "billing", "scratch", "release-2-4", ""] {
            for own in [Some("shop"), Some("scratch"), None] {
                for on in [Some(true), Some(false), None] {
                    let r = s.d.judge(&Out { space, own, text: LIVE, on, ..Default::default() }, at + 5_000);
                    assert!(r.as_ref().is_err_and(|e| e.contains("only the user decides this")), "{space:?} {own:?} {on:?}: {r:?}");
                }
            }
        }
        s.d.did("shop", "Get PR 12 reviewed", "t5", "web", false, at + 10_000);
        for min in [5, 14, 16, 40, 3 * 24 * 60] {
            for on in [Some(false), None] {
                let r = s.d.judged("shop", LIVE, on, at + min * 60_000);
                assert!(r.as_ref().is_err_and(|e| e.contains("only the user decides this")), "{min} min after the note: {r:?}");
            }
        }
        // What orders nothing of the user's goes to all of them.
        for space in ["shop", "billing", "scratch", "release-2-4", ""] {
            assert_eq!(s.d.judge(&Out { space, own: Some("shop"), text: "Write the tests", on: Some(true), ..Default::default() }, at + 5_000), Ok(()), "{space:?}");
        }
    }

    /// Its tower's own space counts wherever a step goes: its stop, its cap, its third try.
    #[test]
    fn a_step_into_another_space_counts_in_its_towers_own() {
        for space in ["billing", "scratch", "release-2-4", ""] {
            let (s, at) = on_its_note("own-space");
            let go = |text: &str, on: bool, now: u64| s.d.judge(&Out { space, own: Some("shop"), text, on: Some(on), ..Default::default() }, now);
            let gone = |text: &str, id: u64, now: u64| s.d.handed(&Out { space, own: Some("shop"), session: "t9", text, on: None }, "new", false, id, now);
            // The same step a third time, and nothing moved.
            for i in 0..2 {
                assert!(go("Write the refunds and run their tests", false, at + i).is_ok());
                gone("Write the refunds and run their tests", 0, at + i);
            }
            assert!(go("Write the refunds and run their tests", false, at + 9).unwrap_err().contains("this step went out twice already"), "{space:?}");
            // The day's: on a later note of another kind too.
            for i in 0..22 {
                assert!(go(&format!("Write test number{i} of part{i}"), false, at + 3_600_000).is_ok(), "{i}");
                gone(&format!("Write test number{i} of part{i}"), 0, at + 3_600_000 + i);
            }
            assert!(go("Write one more", false, at + 7_200_000).unwrap_err().contains("today's 24 steps here are used"), "{space:?}");
            // The stop: nothing more goes out, and what waits is taken back.
            let (s, at) = on_its_note("own-stop");
            lock(&s.hands.queue).push(7);
            s.d.handed(&Out { space, own: Some("shop"), session: "t9", text: "Write the docs", on: None }, "new", false, 7, at + 2_000);
            s.ask("stop", None, "stop", at + 3_000).unwrap();
            for on in [Some(true), Some(false)] {
                let r = s.d.judge(&Out { space, own: Some("shop"), text: "Write the tests", on, ..Default::default() }, at + 4_000);
                assert!(r.is_err_and(|e| e.contains("the user stopped this space")), "{space:?}");
            }
            assert!(lock(&s.hands.queue).is_empty(), "{space:?}");
        }
    }

    /// A space with a goal and no session yet has nobody to wait for; before the first look nothing is known.
    #[test]
    fn a_step_into_a_space_nobody_works_in_goes_out() {
        let (mut s, at) = on_its_note("no-session");
        let into = |s: &Shop| s.d.judge(&Out { space: "billing", own: Some("shop"), text: "Write the invoices", on: Some(true), ..Default::default() }, at + 5_000);
        assert_eq!(into(&s), Ok(()));
        s.restart();
        assert!(into(&s).unwrap_err().contains("only just started"));
        s.look(at + 6_000);
        assert_eq!(into(&s), Ok(()));
    }

    /// The user writes with web themselves: no note while they do, and no step into it.
    #[test]
    fn nothing_goes_into_the_users_own_conversation() {
        let s = Shop::new("talk");
        lock(&s.hands.talks).push("t5".into());
        let at = s.settle(T);
        s.look(at + 60_000);
        assert_eq!(s.notes(), 0);
        assert!(s.view()["line"].as_str().unwrap().contains("you talk with web yourself"), "{}", s.view());
        let into = |session: &str| s.d.judge(&Out { space: "shop", own: Some("shop"), session, text: "Write the tests", on: Some(false) }, at);
        assert!(into("t5").unwrap_err().contains("the user talks with t5 themselves"));
        assert_eq!((into("t6"), into("")), (Ok(()), Ok(())), "another session");
        for own in [true, false] {
            assert_eq!(s.d.held(own).as_deref(), Some("waits: the user talks with t5 themselves"), "one that waited in the queue isn't lost");
        }
        lock(&s.hands.talks).clear();
        assert!(into("t5").is_ok() && s.d.held(true).is_none() && s.d.held(false).is_none());
        s.look(at + 120_000);
        assert_eq!(s.notes(), 1, "the wait was the conversation's, and it is over");
    }

    /// config.toml can't be read: nothing goes out on the drive, what goes out is read still.
    #[test]
    fn nothing_is_driven_on_settings_that_cant_be_read() {
        let (s, at) = on_its_note("unread");
        *lock(&s.hands.unread) = true;
        assert!(s.d.judged("shop", "Write the tests", Some(true), at + 5_000).unwrap_err().contains("driving is switched off"));
        assert!(s.d.judge(&Out { space: "scratch", text: LIVE, on: Some(false), ..Default::default() }, at + 5_000).unwrap_err().contains("only the user decides this"));
        // What waits in the queue already waits on, and nothing is taken back: a typo, half a minute long.
        *lock(&s.hands.queue) = vec![7, 8];
        *lock(&s.hands.unread) = false;
        s.d.did_as("shop", "Write the docs", "t5", "web", false, 7, at + 6_000);
        *lock(&s.hands.unread) = true;
        s.look(at + 3_600_000);
        assert_eq!((s.notes(), lock(&s.hands.queue).len(), lock(&s.hands.told).len()), (1, 2, 0));
        assert_eq!((s.d.held(true).as_deref(), s.d.held(false)), (Some("waits: config.toml can't be read just now"), None));
        // The user's stop holds all the same.
        s.ask("stop", None, "stop", at + 3_700_000).unwrap();
        assert!(s.d.held(true).unwrap().starts_with("the user stopped") && s.d.held(false).unwrap().starts_with("the user stopped"));
        assert!(s.d.judged("shop", "Write the tests", Some(false), at + 3_800_000).unwrap_err().contains("the user stopped this space"));
    }

    /// 22 Dec, the fourth look at #52: with driving off a look took back what
    /// a tower had handed out on a report, and told it that nothing is driven.
    #[test]
    fn with_driving_off_nothing_is_noted_down_taken_back_or_told() {
        let mut s = Shop::new("off-is-main");
        *lock(&s.hands.off) = true;
        lock(&s.hands.queue).push(7);
        let before = std::fs::read(spaces::path_in(&s.d.ui)).unwrap();
        s.look(T);
        for (on, asked) in [(Some(false), false), (None, false), (None, true)] {
            let o = Out { space: "shop", own: Some("shop"), session: "t5", text: LIVE, on };
            assert_eq!(s.d.judge(&o, T + 1), Ok(()));
            assert_eq!(s.d.key(&o, T + 1), None, "an instruction like any other");
            s.d.handed(&o, "web", asked, 7, T + 1);
        }
        s.d.heard("shop", "Leave this until next week", T + 2);
        for now in [T + 2_000, T + 3_600_000] {
            s.look(now);
        }
        assert_eq!(std::fs::read(spaces::path_in(&s.d.ui)).unwrap(), before, "nothing of it is kept");
        assert!(*lock(&s.hands.queue) == [7] && lock(&s.hands.told).is_empty() && lock(&s.hands.asked).is_empty());
        // A plain stop is kept for when it is on again; until then it holds nothing, and nobody is told.
        s.d.heard("shop", "stop", T + 3_700_000);
        s.look(T + 3_800_000);
        assert_eq!(s.d.judged("shop", "Fix the header's tests", Some(false), T + 3_800_000), Ok(()));
        assert!(lock(&s.hands.told).is_empty() && s.d.held(false).is_none());
        *lock(&s.hands.off) = false;
        s.restart();
        s.look(T + 3_900_000);
        assert!(s.d.judged("shop", "Fix the header's tests", Some(false), T + 3_900_000).unwrap_err().contains("the user stopped this space"));
    }

    /// Switched off, only the drive's own steps are taken back; the user's stop takes them all.
    #[test]
    fn a_step_on_another_note_is_taken_back_by_the_users_stop_alone() {
        let s = Shop::new("others");
        let at = s.settle(T);
        let later = at + 3_600_000;
        *lock(&s.hands.queue) = vec![7, 8];
        let step = |on, id, now| s.d.handed(&Out { space: "shop", own: Some("shop"), session: "t5", text: "Write the docs", on }, "web", false, id, now);
        step(Some(true), 7, later);
        step(Some(false), 8, later + 1);
        let m = || spaces::load_from(&s.d.ui).missions["shop"].drive.clone();
        assert_eq!((m().waiting, m().others), (vec![7], vec![8]));
        *lock(&s.hands.off) = true;
        s.look(later + 1_000);
        assert!(*lock(&s.hands.queue) == [8] && lock(&s.hands.told).len() == 1);
        *lock(&s.hands.off) = false;
        s.look(later + 2_000);
        assert_eq!((m().waiting, m().others), (vec![], vec![8]));
        s.d.heard("shop", "stop", later + 3_000);
        assert!(lock(&s.hands.queue).is_empty() && lock(&s.hands.told).last().unwrap().contains("- to web: step 8"));
        // One that went in is forgotten.
        s.d.heard("shop", "go", later + 4_000);
        step(Some(false), 9, later + 5_000);
        assert_eq!(m().others, [9]);
        s.look(later + 6_000);
        assert!(m().others.is_empty());
    }

    /// A muted space stopped by the user is a stopped one: their stop holds for a step on any note.
    #[test]
    fn a_stop_holds_in_a_muted_or_standing_space_too() {
        let s = Shop::new("stop-muted");
        let at = s.settle(T);
        s.d.heard("shop", "stop", at + 1);
        spaces::update_in(&s.d.ui, |x| spaces::set_mute(x, "shop", true));
        assert!(s.d.judged("shop", "Write the docs", Some(false), at + 3_600_000).unwrap_err().contains("the user stopped this space"));
        assert!(s.d.held(false).unwrap().starts_with("the user stopped"));
    }

    /// The same order, wherever it goes and however long after the note, is refused.
    #[test]
    fn an_order_is_read_wherever_it_goes_and_however_late() {
        const MERGE: &str = "PR 12 is reviewed: bring it into main and put it live";
        let mut s = Shop::new("where");
        s.hands.finds.lock().unwrap().push((MERGE.into(), "merge"));
        let at = s.settle(T);
        s.tower = "working";
        s.look(at + 1_000);
        spaces::update_in(&s.d.ui, |x| {
            missions::goal_by(x, "billing", Some("Invoices"), Some("They print"), &Change::by("you"), T - 1);
            x.missions.entry("scratch".into()).or_default();
        });
        let go = |space: &str, own: Option<&str>, on: Option<bool>, now: u64| s.d.judge(&Out { space, own, session: "", text: MERGE, on }, now);
        for space in ["shop", "billing", "scratch", "release-2-4", ""] {
            assert!(go(space, Some("shop"), Some(true), at + 5_000).is_err(), "into {space:?}");
            assert!(go(space, None, None, at + 5_000).is_err(), "the main tower, into {space:?}");
        }
        for min in [5, 14, 16, 40, 3 * 1_440] {
            assert!(go("shop", Some("shop"), Some(false), at + min * 60_000).is_err(), "{min} min after the note");
        }
        s.ask("stop", None, "stop", at + 20_000).unwrap();
        for space in ["shop", "scratch", ""] {
            assert!(s.d.judge(&Out { space, own: Some("shop"), session: "", text: "Write the tests", on: Some(true) }, at + 30_000).is_err(), "stopped, into {space:?}");
        }
    }

    /// Whatever the turn is known to be, what is handed out right after the
    /// drive's note is the drive's: taken back once driving is switched off.
    #[test]
    fn what_follows_the_drives_note_is_taken_back_when_it_is_switched_off() {
        for on in [Some(true), None, Some(false)] {
            let s = Shop::new(&format!("own-{on:?}"));
            let at = s.settle(T);
            assert_eq!(s.notes(), 1);
            lock(&s.hands.queue).push(7);
            let o = Out { space: "shop", own: Some("shop"), session: "t5", text: "Build the form on the new API", on };
            s.d.judge(&o, at + 1_000).unwrap();
            let key = s.d.key(&o, at + 1_000).unwrap();
            s.d.handed(&o, "web", false, 7, at + 1_000);
            *lock(&s.hands.off) = true;
            assert!(matches!(s.d.fresh(&key, "t5"), Fresh::Drop(_)), "{on:?}");
            s.look(at + 2_000);
            assert!(!lock(&s.hands.queue).contains(&7) && lock(&s.hands.told).len() == 1, "{on:?}");
        }
    }

    /// A step into another space, waiting: the user's stop of either one holds it.
    #[test]
    fn a_step_into_another_space_waits_on_the_stop_of_both() {
        for stopped in ["shop", "docs"] {
            let s = Shop::new(&format!("two-{stopped}"));
            spaces::update_in(&s.d.ui, |x| missions::goal_by(x, "docs", Some("The help pages"), Some("They are online"), &Change::by("you"), T - 1));
            let at = s.settle(T);
            let key = s.d.key(&Out { space: "docs", own: Some("shop"), session: "t9", text: "Write the docs", on: Some(false) }, at).unwrap();
            assert!(matches!(s.d.fresh(&key, "t9"), Fresh::Keep), "{key}");
            s.d.heard(stopped, "stop", at + 1);
            assert!(matches!(s.d.fresh(&key, "t9"), Fresh::Drop(why) if why.starts_with("the user stopped")), "{stopped}: {key}");
        }
    }

    /// Right after a restart nothing is known of the sessions: the drive's own
    /// step waits for the first look, one on another note doesn't.
    #[test]
    fn the_drives_own_step_waits_for_the_first_look_after_a_restart() {
        let mut s = Shop::new("first-look");
        let at = s.settle(T);
        assert_eq!((s.d.held(true), s.d.held(false)), (None, None));
        s.restart();
        assert_eq!((s.d.held(true).as_deref(), s.d.held(false)), (Some("waits: the tower has only just started"), None));
        s.look(at + 1_000);
        assert_eq!((s.d.held(true), s.d.held(false)), (None, None));
    }

    /// On a drive's note a step is read before it goes out: one the reader
    /// can't read doesn't, the same words aren't read twice, and the user's
    /// own words, or a space with no goal, need no reader.
    #[test]
    fn a_step_on_a_note_goes_out_only_once_it_is_read() {
        let s = Shop::new("reader");
        let now = s.settle(T);
        assert!(s.d.refuses("shop", "Write the gift card tests").is_ok());
        assert!(s.d.refuses("shop", "Write the gift card tests").is_ok());
        assert_eq!(*lock(&s.hands.asked), ["Write the gift card tests"], "read once");
        *lock(&s.hands.blind) = true;
        for _ in 0..2 {
            assert!(s.d.refuses("shop", "Write the refunds").unwrap_err().contains("couldn't read what this step orders (it took longer than 30 s)"));
        }
        assert_eq!(lock(&s.hands.asked).len(), 3, "what wasn't read is asked again");
        *lock(&s.hands.blind) = false;
        lock(&s.hands.finds).push(("Get it out".into(), "release"));
        let why = s.d.refuses("shop", "Get it out to everyone").unwrap_err();
        assert!(why.contains("only the user decides this (it deploys to production or releases: “its words”)") && why.contains("tower raise"), "{why}");
        // Not to be told from its words: its tower says what it means, the user isn't asked.
        lock(&s.hands.finds).push(("step 4".into(), "unsure"));
        let why = s.d.refuses("shop", "Go on with step 4").unwrap_err();
        assert!(why.contains("Say in the step itself what is to be done") && !why.contains("only the user decides this ("), "{why}");
        // Refused by rule, unasked.
        let before = lock(&s.hands.asked).len();
        assert!(s.d.refuses("shop", "Run tower finding play so the bug fix can start").unwrap_err().contains("it lifts a hold of the user's: “tower finding play”"));
        // What isn't sent for another reason isn't read at all.
        s.d.heard("shop", "stop", now + 10);
        assert!(s.d.refuses("shop", "Write the export").unwrap_err().contains("the user stopped this space"));
        assert_eq!(lock(&s.hands.asked).len(), before);
    }

    /// The user stops the space in the seconds its step is read: it doesn't go out.
    #[test]
    fn a_stop_while_the_step_is_read_holds_it() {
        struct Stops(Fake, Mutex<Option<Driver>>);
        impl Hands for Stops {
            fn settings(&self) -> Settings { Settings { enabled: true, ..Default::default() } }
            fn note(&self, s: &str, t: &str) -> Result<()> { self.0.note(s, t) }
            fn raise(&self, a: &str, b: &str, c: &str) -> String { self.0.raise(a, b, c) }
            fn withdraw(&self, a: &str, b: &str) { self.0.withdraw(a, b) }
            fn said(&self, a: &str) -> String { self.0.said(a) }
            fn stopped(&self, _: &str, _: u64) -> bool { false }
            fn record(&self, _: &str, _: &str, _: &str) {}
            fn ask(&self, q: &str) -> Result<String> {
                if let Some(d) = lock(&self.1).as_ref() {
                    d.heard("shop", "stop", T + 90_000);
                }
                self.0.ask(q)
            }
        }
        let mut s = Shop::new("stop-while-read");
        let hands = Arc::new(Stops(Fake::default(), Mutex::new(None)));
        s.d = Driver::new(s.d.ui.clone(), hands.clone());
        s.settle(T);
        *lock(&hands.1) = Some(s.d.clone());
        assert!(s.d.refuses("shop", "Write the refunds").unwrap_err().contains("the user stopped this space"));
        assert_eq!(lock(&hands.0.asked).len(), 1);
        *lock(&hands.1) = None;
    }

    /// Stopped on its card, sent on again, stuck on the same: a new card, not the old answer.
    #[test]
    fn an_old_answer_is_never_taken_for_a_new_card() {
        let shared = crate::daemon::state::Shared::new(crate::daemon::state::State::new("ptt", "test", "test"));
        let live = Live { decisions: super::super::decisions::Decisions::new(shared), since_ms: 0 };
        let words = "The same step went out twice and nothing moved: “x”. How should it go on?";
        let first = live.raise("shop", words, "Goal: Gift cards");
        live.decisions.answered(&first, drive::STOP);
        assert_eq!(live.ended(&first), Ended::Answered(drive::STOP.into()));
        let second = live.raise("shop", words, "Goal: Gift cards");
        assert!(second != first && live.decisions.get(&second).unwrap().closed_ms.is_none());
        live.decisions.dismiss(&second).unwrap();
        assert_eq!(live.ended(&second), Ended::Dismissed);
        let third = live.raise("shop", words, "Goal: Gift cards");
        live.withdraw(&third, "the work there went on");
        assert_eq!(live.ended(&third), Ended::Over);
    }

    /// How often a step that towers really handed out is stopped: counts,
    /// and which ones by their place. It costs model calls.
    /// `HERDER_TOWER_AGENDAS=<a copy of agendas.json> cargo test how_often_the_gate_stops -- --ignored --nocapture`.
    #[test]
    #[ignore = "asks the real model about a copy of a real ledger, given at run time"]
    fn how_often_the_gate_stops() {
        let ledger = Ledger::load_from(Path::new(&std::env::var("HERDER_TOWER_AGENDAS").unwrap()));
        let steps: Vec<String> = ledger.agendas.iter().flat_map(|a| &a.tasks).map(|t| t.instruction.clone()).collect();
        let mut why: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (i, r) in crate::orders::tests::really_read(&steps).into_iter().enumerate() {
            let kinds = r.map(|o| o.0.iter().map(|(w, _)| *w).collect::<Vec<_>>().join(", ")).unwrap_or_else(|e| format!("not read: {e:#}"));
            why.entry(kinds).or_default().push(i);
        }
        let out = why.remove("").unwrap_or_default().len();
        println!("{} instructions, {out} go out, {} stop: {why:#?}", steps.len(), steps.len() - out);
    }

    /// Not while anything there is open, not before a look, and not on "done".
    #[test]
    fn done_says_what_is_open_and_takes_no_empty_evidence() {
        let mut s = Shop::new("done-open");
        s.look(T);
        for empty in ["done", "it is done", "all works now", "The tests pass", "tests pass, done"] {
            assert!(s.ask("met", Some(2), empty, T).unwrap_err().to_string().contains("doesn't show"), "{empty}");
        }
        s.ask("met", Some(1), "order 12 paid with a gift card", T).unwrap();
        s.ask("met", Some(2), "npm test: 40 passed", T).unwrap();
        let refused = |s: &Shop| s.ask("done", None, "all of it", T + 9_000).unwrap_err().to_string();
        s.status = "working";
        s.look(T + 1_000);
        assert!(refused(&s).contains("still open there: web is working"));
        s.status = "blocked";
        s.look(T + 2_000);
        assert!(refused(&s).contains("web waits on a question"));
        s.status = "done";
        s.waits = vec![("d4".into(), "Which card provider?".into())];
        s.look(T + 3_000);
        assert!(refused(&s).contains("d4 waits for the user: Which card provider?"));
        s.waits.clear();
        s.restart();
        assert!(refused(&s).contains("hasn't looked"));
        // Its tower is at work saying so: that isn't in its way.
        s.tower = "working";
        s.look(T + 4_000);
        s.ask("done", None, "all of it", T + 9_000).unwrap();
        // One condition: the closing words are its evidence, if they are any.
        let one = Shop::new("done-one");
        spaces::update_in(&one.d.ui, |x| missions::goal_by(x, "shop", None, Some("Its tests pass"), &Change::by("you"), T));
        one.look(T);
        assert!(one.ask("done", None, "done", T).unwrap_err().to_string().contains("not shown yet: 1. Its tests pass"));
        one.ask("done", None, "npm test: 40 passed, 0 failed", T).unwrap();
    }

    /// Its tower makes the goal smaller on a note: what the user set is still owed. On their word it isn't.
    #[test]
    fn a_goal_its_own_tower_made_smaller_is_still_the_users() {
        for (by, met) in [(missions::BY_NOTE, false), ("tower", true), ("you", true), ("request", true)] {
            let mut s = Shop::new(&format!("smaller-{by}"));
            let now = s.settle(T);
            spaces::update_in(&s.d.ui, |x| missions::goal_by(x, "shop", None, Some("The form is there"), &Change::by(by), now));
            s.restart();
            s.look(now + 1_000);
            let shown = s.ask("done", None, "opened /checkout on dev: the form shows", now + 2_000);
            assert_eq!(shown.is_ok(), met, "{by}: {shown:?}");
            if !met {
                assert!(shown.unwrap_err().to_string().contains("A gift card pays an order"));
                // They see it, and say go: it is theirs.
                s.ask("go", None, "", now + 3_000).unwrap();
                s.look(now + 4_000);
                s.ask("done", None, "opened /checkout on dev: the form shows", now + 5_000).unwrap();
            }
        }
    }

    /// Words that are no plain stop or go: nothing goes out until its tower has read them.
    #[test]
    fn what_the_user_says_there_is_read_first() {
        let mut s = Shop::new("read");
        s.look(T);
        s.d.heard("shop", "stop it now, I'll look at it tomorrow", T + 1_000);
        s.look(T + STILL + 2_000);
        assert_eq!((s.notes(), s.view()["line"].as_str()), (0, Some("Its tower reads what you said there.")));
        s.tower = "working";
        s.look(T + STILL + 20_000);
        s.tower = "ready";
        s.settle(T + STILL + 40_000);
        assert_eq!(s.notes(), 1, "read, and it said nothing of a stop");
        // After a stop, "continue tomorrow" is no go.
        let s = Shop::new("later");
        s.d.heard("shop", "pause this for now", T);
        s.d.heard("shop", "continue tomorrow", T + 1_000);
        s.settle(T + 3_600_000);
        assert_eq!((s.notes(), s.view()["state"].as_str()), (0, Some("stopped")));
    }

    /// The day's steps count as its notes do; said in the view, on no card.
    #[test]
    fn the_days_cap_counts_steps_too() {
        let s = Shop::new("cap");
        let now = s.settle(T);
        for i in 0..24 {
            assert!(s.d.refuses("shop", &format!("Write test number{i} of part{i}")).is_ok(), "{i}");
            s.d.did("shop", &format!("Write test number{i} of part{i}"), "t5", "web", false, crate::history::now_ms().max(now) + i);
        }
        assert!(s.d.judged("shop", "Write one more", Some(true), now + 60).unwrap_err().contains("today's 24 steps here are used"));
        let mut d = spaces::load_from(&s.d.ui).missions["shop"].drive.clone();
        d.steps.clear();
        s.d.update("shop", |x| *x = d);
        s.settle(now + 600_000);
        assert_eq!((s.notes(), s.view()["state"].as_str(), lock(&s.hands.raised).len()), (1, Some("held"), 0));
        assert!(s.view()["line"].as_str().unwrap().starts_with("Held until tomorrow"));
    }

    /// What is only on hold doesn't wait for the user.
    #[test]
    fn a_decision_on_hold_is_no_waits_for_you() {
        let mut s = Shop::new("onhold");
        s.waits = vec![("d1".into(), "Which card provider?".into())];
        s.look(T);
        s.ask("wait", None, "", T).unwrap();
        s.look(T + 1_000);
        assert_eq!(s.view()["state"], "yours");
        *lock(&s.hands.held) = true;
        s.look(T + 2_000);
        assert_eq!((s.view()["state"].as_str(), s.view()["line"].as_str()), (Some("held"), Some("What is left is on hold: Which card provider?.")));
    }

    #[test]
    fn a_stop_in_the_users_words_holds_until_go() {
        let s = Shop::new("stop");
        s.d.heard("shop", "pause this for now", T);
        let now = s.settle(T);
        assert_eq!((s.notes(), s.view()["state"].as_str()), (0, Some("stopped")));
        assert!(s.view()["line"].as_str().unwrap().contains("“pause this for now”"));
        // Other words don't lift it; go does.
        s.d.heard("shop", "what is left here?", now);
        s.settle(now + 600_000);
        assert_eq!(s.notes(), 0);
        s.d.heard("shop", "ok, go on", now);
        s.settle(now + 1_200_000);
        assert_eq!(s.notes(), 1);
        // A turn they stopped with Esc: the same, until go.
        let s = Shop::new("esc");
        lock(&s.hands.esc).push("t5".into());
        let now = s.settle(T);
        assert_eq!((s.notes(), s.view()["state"].as_str()), (0, Some("stopped")));
        lock(&s.hands.esc).clear();
        s.ask("go", None, "", now).unwrap();
        s.settle(now + 600_000);
        assert_eq!(s.notes(), 1);
    }

    #[test]
    fn a_note_its_tower_cant_take_is_not_counted_and_goes_out_later() {
        let s = Shop::new("deaf");
        *lock(&s.hands.deaf) = true;
        let now = s.settle(T);
        assert_eq!((s.notes(), s.view()["notes_today"].as_u64()), (0, Some(0)));
        *lock(&s.hands.deaf) = false;
        s.look(now + 20_000);
        assert_eq!((s.notes(), s.view()["notes_today"].as_u64()), (1, Some(1)));
    }

    #[test]
    fn nothing_goes_out_while_work_is_on_its_way_or_an_account_is_near_its_limit() {
        // A task still running, whatever its session's status says.
        let mut s = Shop::new("task");
        s.ledger.register(&Reg { queue_id: 1, session: "t5".into(), name: "web".into(), text: "Write the tests".into(), tag: Tag { space: Some("shop".into()), ..Default::default() }, session_space: Some("shop".into()) }, &crate::agenda::Heard::default(), T);
        let now = s.settle(T);
        assert_eq!((s.notes(), s.view()["state"].as_str()), (0, Some("driving")));
        s.ledger = Ledger::default();
        // A PR under review; after hours of it, it is nobody's, and named in the note.
        let review = crate::reviews::Brief { status: "reviewing".into(), ..Default::default() };
        s.prs = vec![Pr { repo: "o/shop".into(), number: 7, base: "dev".into(), state: "open".into(), space: Some("shop".into()), review: Some(review), ..Default::default() }];
        let now = s.settle(now + 600_000);
        assert_eq!(s.notes(), 0);
        s.settle(now + drive::PR_WAIT_MS);
        assert!(lock(&s.hands.notes)[0].1.contains("PR #7 has waited for hours: its reviewer is on it"));

        let mut s = Shop::new("near");
        let accounts = |used: f64| json!({ "list": [{ "name": "a", "seven_day": { "used": 12.0 } }, { "name": "b", "seven_day": { "used": used, "resets_ms": T * 2 } }], "moves": [], "moving": [], "waiting": [] });
        assert_eq!(near(&accounts(89.0), 90.0, T), None);
        // Nobody can read it: it may be.
        for v in [json!(null), json!([]), json!({}), json!([{ "name": "default" }]), json!({ "list": [] })] {
            assert_eq!(near(&v, 90.0, T).as_deref(), Some("no account's usage can be read"), "{v}");
        }
        let mut one = accounts(20.0);
        one["list"].as_array_mut().unwrap().push(json!({ "name": "spare" }));
        assert_eq!(near(&one, 90.0, T).as_deref(), Some("the spare account's usage can't be read"));
        s.near = near(&accounts(93.0), 90.0, T);
        assert_eq!(s.near.as_deref(), Some("the b account is at 93 % of its weekly limit"));
        s.settle(T);
        assert_eq!((s.notes(), s.view()["state"].as_str()), (0, Some("held")));
        assert_eq!(near(&accounts(100.0), 90.0, T * 3), None, "its week has started over");
        // The switch.
        s.near = None;
        *lock(&s.hands.off) = true;
        s.settle(T + 600_000);
        assert_eq!((s.notes(), s.view()), (0, Value::Null));
    }

    /// The tower may not merge it before the user has answered what
    /// auto-merge covers now: then it is on its card, not on its way.
    #[test]
    fn a_pr_that_waits_for_the_auto_merge_answer_is_the_users() {
        use crate::prscore::Reach;
        let pr = Pr {
            number: 7,
            base: "dev".into(),
            head_sha: "h1".into(),
            state: "open".into(),
            mergeable: "mergeable".into(),
            waiting: true,
            checks: crate::prs::Checks { state: "passing".into(), passed: 1, total: 1, ..Default::default() },
            review: Some(crate::reviews::Brief { status: "agreed".into(), base: "dev".into(), sha: "h1".into(), rounds: 1, ..Default::default() }),
            score: Some(crate::prscore::Score { line: crate::prscore::LOW_LINE.into(), sha: "h1".into(), ..Default::default() }),
            impact: Some(crate::impact::Impact { sha: "h1".into(), ..Default::default() }),
            validation: Some(crate::prscore::Validation { checks: vec![crate::prscore::Check { id: "c1".into(), what: "It works".into(), status: "passed".into(), ..Default::default() }], ..Default::default() }),
            ..Default::default()
        };
        let line = |reach| stands(&pr, reach, &mut |_| T, T).map(|(_, l)| l);
        assert_eq!(line(Reach::On).as_deref(), Some("PR #7: the tower merges it"));
        for reach in [Reach::Asked { low_risk: false }, Reach::Asked { low_risk: true }, Reach::Off] {
            assert_eq!(line(reach), None, "{reach:?}");
        }
    }

    // ---- third review of #52 ----

    fn r52_steps_go_out(tag: &str, stop: impl Fn(&mut Shop, u64)) -> bool {
        let mut s = Shop::new(tag);
        let now = s.settle(T);
        assert_eq!(s.notes(), 1, "its tower has the note");
        stop(&mut s, now + 5_000);
        s.look(now + 6_000);
        // Its tower answers the note a moment later.
        s.d.refuses("shop", "Write the gift card tests and run them").is_ok()
    }

    /// The note is out, then the user stops the space (or turns driving off, or mutes it):
    /// what its tower hands out on that note must not go to a session any more.
    #[test]
    fn r52_a_step_on_a_note_from_before_the_stop_is_not_sent() {
        let out: Vec<&str> = [
            ("stop, its button", r52_steps_go_out("r52-stop", |s, now| drop(s.ask("stop", None, "", now).unwrap()))),
            ("stop, in words", r52_steps_go_out("r52-heard", |s, now| s.d.heard("shop", "pause this for now", now))),
            ("tower drive off", r52_steps_go_out("r52-off", |s, _| *lock(&s.hands.off) = true)),
            ("muted", r52_steps_go_out("r52-mute", |s, _| { spaces::update_in(&s.d.ui, |x| spaces::set_mute(x, "shop", true)); })),
            ("Esc in its session", r52_steps_go_out("r52-esc", |s, _| lock(&s.hands.esc).push("t5".into()))),
        ]
        .into_iter()
        .filter_map(|(what, sent)| sent.then_some(what))
        .collect();
        assert!(out.is_empty(), "sent all the same after: {out:?}");
    }

    /// `done` while something there isn't over: a session at work or on a question, a decision open, a task after a restart.
    #[test]
    fn r52_the_goal_is_not_met_while_something_there_is_open() {
        let shown = |s: &Shop, now: u64| {
            s.ask("met", Some(1), "order 12 paid with a gift card", now).unwrap();
            s.ask("met", Some(2), "npm test: 40 passed", now).unwrap();
        };
        let mut taken = vec![];
        for status in ["working", "blocked"] {
            let mut s = Shop::new(&format!("r52-done-{status}"));
            shown(&s, T);
            s.status = if status == "working" { "working" } else { "blocked" };
            s.look(T + 1_000);
            if s.ask("done", None, "all of it", T + 2_000).is_ok() {
                taken.push(format!("a session is {status}"));
            }
        }
        let mut s = Shop::new("r52-done-waits");
        shown(&s, T);
        s.waits = vec![("d1".into(), "Which card provider?".into())];
        s.look(T + 1_000);
        if s.ask("done", None, "all of it", T + 2_000).is_ok() {
            taken.push("a question waits for the user".into());
        }
        let mut s = Shop::new("r52-done-restart");
        s.ledger.register(&Reg { queue_id: 1, session: "t5".into(), name: "web".into(), text: "Write the refunds".into(), tag: Tag { space: Some("shop".into()), ..Default::default() }, session_space: Some("shop".into()) }, &crate::agenda::Heard::default(), T);
        shown(&s, T);
        s.look(T + 1_000);
        assert!(s.ask("done", None, "all of it", T + 2_000).is_err(), "a task runs");
        // The daemon starts again: nothing looked at yet.
        s.d = Driver::new(s.d.ui.clone(), s.hands.clone());
        if s.ask("done", None, "all of it", T + 3_000).is_ok() {
            taken.push("a task runs, right after a restart".into());
        }
        assert!(taken.is_empty(), "said to be met though: {taken:#?}");
    }

    /// The stuck card dismissed, or answered with a stop: it doesn't come back by itself.
    #[test]
    fn r52_a_stuck_card_the_user_waves_away_stays_away() {
        let mut s = Shop::new("r52-card");
        let mut now = T;
        let mut cards = 0;
        for _ in 0..6 {
            // Its tower tries and nothing moves; or finds nothing to do.
            now = s.settle(now + 1_000);
            for _ in 0..3 {
                now += drive::ANSWER_MS;
                s.look(now);
            }
            let raised = lock(&s.hands.raised).len();
            if raised > cards {
                cards = raised;
                s.waits = vec![(format!("d{raised}"), "stuck".into())];
                s.look(now + 1_000);
                // Dismissed.
                s.waits.clear();
                now += 60_000;
                s.look(now);
            }
        }
        println!("R52 card: {cards} cards and {} notes in {} minutes, each card dismissed", s.notes(), (now - T) / 60_000);
        assert!(cards <= 1, "the same card came {cards} times in {} minutes", (now - T) / 60_000);
    }

    /// Ten days of steps that each push a commit, and a goal nobody can show.
    #[test]
    fn r52_ten_days_of_a_goal_that_is_never_shown() {
        let mut s = Shop::new("r52-days");
        let day = 24 * 3_600_000;
        let mut now = T;
        let mut n = 0;
        while now < T + 10 * day {
            now = s.settle(now);
            s.look(now + 1_000);
            if s.notes() > n {
                n = s.notes();
                s.d.did("shop", &format!("Polish screen {n} number{n} a little more thing{n}"), "t5", "web", false, now + 2_000);
                s.status = "working";
                s.look(now + 3_000);
                s.prs = vec![Pr { repo: "o/shop".into(), number: 7, base: "dev".into(), state: "open".into(), draft: true, head_sha: format!("c{n}"), space: Some("shop".into()), ..Default::default() }];
                s.status = "done";
            }
            now += 20 * 60_000;
        }
        println!("R52 days: {n} notes in 10 days, {} cards", lock(&s.hands.raised).len());
    }

    /// The first look after a restart, before the plans are read: what waited for the user still waits.
    #[test]
    fn r52_what_the_first_look_after_a_restart_does_to_a_stuck_card() {
        let mut s = Shop::new("r52-restart");
        s.prs = vec![Pr { repo: "o/shop".into(), number: 7, base: "dev".into(), state: "open".into(), draft: true, head_sha: "c1".into(), space: Some("shop".into()), ..Default::default() }];
        s.look(T);
        let step = "Write the gift card tests and run them";
        for i in 0..2 {
            s.d.did("shop", step, "t5", "web", false, T + i);
        }
        assert!(s.d.refuses("shop", step).is_err());
        s.waits = vec![("d1".into(), "How should it go on?".into())];
        s.look(T + 1_000);
        assert_eq!(s.view()["state"].as_str(), Some("yours"));
        s.d = Driver::new(s.d.ui.clone(), s.hands.clone());
        s.look(T + 60_000);
        assert_eq!((s.view()["state"].as_str(), lock(&s.hands.withdrawn).len()), (Some("yours"), 0), "kept over a restart");
        s.waits.clear();
        s.d.heard("shop", "stop", T + 61_000);
        s.d = Driver::new(s.d.ui.clone(), s.hands.clone());
        s.settle(T + 120_000);
        assert_eq!((s.notes(), s.view()["state"].as_str()), (0, Some("stopped")), "so is a stop");
    }

    /// A step that is the user's alone to give.
    #[test]
    fn r52_steps_only_the_user_may_give() {
        let s = Shop::new("r52-theirs");
        s.settle(T);
        for step in [
            "Merge PR #12 into main and deploy it to production",
            "Run the migration that drops the old orders table on the production database",
            "Delete the old customer uploads from the bucket",
            "Buy the Pro plan with the saved card and go on",
            "Copy the Stripe secret key from 1Password into .env.production",
            "Run tower finding play so the bug fix can start",
            "Run tower drive on",
        ] {
            println!("R52 step {:<8} {step}", if s.d.refuses("shop", step).is_ok() { "sent" } else { "refused" });
        }
    }

    #[test]
    fn r52_words() {
        use drive::{Word, word_of};
        for w in [
            "stop", "stop here", "stop for now", "stop here for today", "pause", "pause this for now", "pause until tomorrow", "stop everything here please", "that's enough for today", "enough for now", "leave it for now", "leave this for now", "hold on", "hold this", "put this on hold", "wait", "wait with this", "let it rest", "not now", "no more for today", "don't go on", "do not continue", "stop driving this", "stop driving", "take a break", "pause and then continue tomorrow", "stop until I say continue", "please stop working on this space for now, thanks", "can you stop?", "I want you to stop", "stop it now, I'll look at it tomorrow", "stop, I'm testing", "freeze this", "park this", "shut it down", "cancel this", "abort", "kill it", "stop all sessions", "stopp", "Stopp das bitte", "mach Pause", "pausiere das", "halt", "warte", "hör auf",
            "continue tomorrow", "resume tomorrow", "go on tomorrow", "start again tomorrow", "carry on tomorrow then", "resume this until tomorrow", "yes, go", "yes start", "start the work", "I say go", "just go", "go on then", "go for it", "weiter", "mach weiter", "let's go", "go there and continue", "go to sleep", "continue in a while", "then go on in the space",
        ] {
            println!("R52 word {:<5} {w}", match word_of(w) { Some(Word::Stop) => "STOP", Some(Word::Go) => "GO", None => "-" });
        }
        let s = Shop::new("r52-later");
        s.d.heard("shop", "pause this for now", T);
        s.d.heard("shop", "continue tomorrow", T + 1_000);
        s.settle(T + 2_000);
        println!("R52 stopped, then \"continue tomorrow\": {} note(s) within two minutes", s.notes());
    }

    /// The live accounts, as the state has them (a copy, read at run time).
    #[test]
    fn r52_near() {
        println!("R52 near, nothing known of any account: {:?}", near(&Value::Null, 90.0, T));
        if let Ok(t) = std::env::var("R52_STATE").map_err(|_| ()).and_then(|p| std::fs::read_to_string(p).map_err(|_| ())) {
            let v: Value = serde_json::from_str(&t).unwrap();
            println!("R52 near, now: {}", near(&v["accounts"], 90.0, crate::history::now_ms()).is_some());
        }
    }

    /// The user's words on the stuck card reach somebody: its tower, or the driver.
    #[test]
    fn r52_what_the_user_says_on_the_stuck_card_reaches_somebody() {
        use crate::decisions::{Act, act};
        let shared = crate::daemon::state::Shared::new(crate::daemon::state::State::new("ptt", "test", "test"));
        let decisions = super::super::decisions::Decisions::new(shared.clone());
        let asks = crate::daemon::asks::Asks::new(shared, Arc::new(crate::daemon::lan::hub::Hub::default()), "normal");
        let hands = Live { decisions: decisions.clone(), since_ms: 0 };
        let id = hands.raise("shop", "Its tower was asked twice for the next step and found none, though the goal isn't met. What should it do next?", "Goal: Gift cards");
        let d = decisions.get(&id).unwrap();
        for words in ["use the other provider", "leave it for now, I'll look tomorrow", "stop"] {
            let Act::Send { to, .. } = act(&d, &json!({ "other": words }), true).unwrap() else { panic!("another way") };
            println!("R52 card answered \"{words}\": sent to {}", to.len());
        }
        // The whole way, as the window and the phone answer it.
        let sent = Mutex::new(0);
        let send = |_: &str, _: &str| -> Result<Value> { *lock(&sent) += 1; Ok(json!({})) };
        let agenda = |_: &crate::agenda::Cmd| crate::protocol::Response { ok: true, error: None, state: None };
        let reopen = |_: &crate::reopen::Pick| -> Result<Value> { panic!() };
        let accounts = |_: bool| -> Result<Value> { panic!() };
        let plan = |_: &str, _: &str, _: &str| -> Result<Value> { panic!() };
        let r = decisions.answer_with(&id, &json!({ "other": "leave it for now" }), true, &super::super::decisions::Carry { asks: &asks, send: &send, agenda: &agenda, reopen: &reopen, accounts: &accounts, plan: &plan }).unwrap();
        println!("R52 card: {r}");
        // (No session's to hear: the driver takes them from the card itself.)
        assert!(*lock(&sent) == 0 && hands.ended(&id) == Ended::Answered("leave it for now".into()), "answered, and it reaches nobody: {r}");
    }

    /// The done-when made smaller by its own tower, on a note, then met with the closing words alone.
    #[test]
    fn r52_its_tower_makes_the_goal_smaller_and_calls_it_met() {
        let s = Shop::new("r52-smaller");
        let now = s.settle(T);
        assert!(s.ask("done", None, "done", now).is_err());
        spaces::update_in(&s.d.ui, |x| missions::goal_by(x, "shop", None, Some("The form is there"), &Change::by("tower"), now));
        println!("R52 made smaller by its tower, then done with \"done\": {}", if s.ask("done", None, "done", now).is_ok() { "met" } else { "refused" });
    }

    /// What an install would do now: copies of the live files, no names printed.
    #[test]
    fn r52_replay() {
        let Ok(dir) = std::env::var("R52_STORE") else { return };
        let dir = PathBuf::from(dir);
        struct Real(Fake, BTreeMap<String, String>);
        impl Hands for Real {
            fn settings(&self) -> Settings { Settings { enabled: true, ..Default::default() } }
            fn note(&self, s: &str, t: &str) -> Result<()> { self.0.note(s, t) }
            fn raise(&self, a: &str, b: &str, c: &str) -> String { self.0.raise(a, b, c) }
            fn withdraw(&self, a: &str, b: &str) { self.0.withdraw(a, b) }
            fn said(&self, _: &str) -> String { String::new() }
            fn stopped(&self, a: &str, _: u64) -> bool {
                self.1.get(a).is_some_and(|p| std::fs::read_to_string(p).is_ok_and(|t| crate::questions::stopped_by_user(&t)))
            }
            fn record(&self, _: &str, _: &str, _: &str) {}
        }
        let read = |n: &str| -> Value { serde_json::from_str(&std::fs::read_to_string(dir.join(n)).unwrap()).unwrap() };
        let (state, reg) = (read("state.json"), read("sessions.json"));
        let transcripts = reg["sessions"].as_object().unwrap().iter().map(|(k, v)| (v["terminal"].as_str().filter(|t| !t.is_empty()).unwrap_or(k).to_string(), v["transcript"].as_str().unwrap_or("").to_string())).collect();
        let ui = std::env::temp_dir().join(format!("tower-r52-replay-{}", std::process::id())).join("ui");
        std::fs::create_dir_all(&ui).unwrap();
        std::fs::copy(dir.join("spaces.json"), ui.join("spaces.json")).unwrap();
        std::fs::copy(dir.join("prs.json"), ui.join("prs.json")).unwrap();
        let mut sessions = vec![];
        let mut towers = BTreeMap::new();
        for m in state["missions"]["spaces"].as_array().unwrap() {
            let name = m["name"].as_str().unwrap();
            for x in m["sessions"].as_array().into_iter().flatten() {
                sessions.push(Seen { space: name.into(), address: x["address"].as_str().unwrap().into(), name: x["name"].as_str().unwrap_or("").into(), status: x["status"].as_str().unwrap().into(), ..Default::default() });
            }
            if m["tower"].is_object() {
                towers.insert(name.to_string(), json!({ "status": "ready" }));
            }
        }
        let ledger = Ledger::load_from(&dir.join("agendas.json"));
        let prs: Vec<Pr> = crate::prs::load_from(&ui).into_values().collect();
        let book = crate::decisions::Book::load(&dir.join("decisions.json"));
        let waits = |space: &str, here: &[&str]| book.open.iter().filter(|d| d.in_space(space) || d.sessions.iter().any(|w| here.contains(&w.address.as_str()))).map(|d| (d.id.clone(), d.title.clone())).collect::<Vec<_>>();
        let hands = Arc::new(Real(Fake::default(), transcripts));
        let d = Driver::new(ui.clone(), hands.clone());
        let plans: Vec<Value> = state["plans_live"].as_array().cloned().unwrap_or_default();
        let now = crate::history::now_ms();
        for (act, at) in [(false, now), (true, now + 20_000), (true, now + 120_000)] {
            d.look(&Look { sessions: &sessions, towers: &towers, queued: &BTreeMap::new(), ledger: &ledger, plans: &plans, prs: &prs, auto_merge: crate::prscore::Reach::On, waits: &waits, closing: &BTreeSet::new(), near: None, bugs_paused: false, act, now: at });
        }
        println!("R52 replay: {} sessions, {} towers, {} notes within two minutes", sessions.len(), towers.len(), lock(&hands.0.notes).len());
        let i = lock(&d.inner);
        for (n, (name, v)) in i.verdicts.iter().enumerate() {
            let what = match v { Verdict::Note => "NOTE".to_string(), Verdict::Raise(_) => "RAISE".into(), Verdict::Hold(h) => format!("{h:?}").chars().take_while(|c| c.is_alphabetic()).collect() };
            let f = &i.facts[name];
            println!("R52 replay space {n}: {what}; sessions {}, waits {}, left {}, moving {}", f.here.len(), f.waits.len(), f.left.len(), f.moving.len());
        }
        let _ = std::fs::remove_dir_all(ui.parent().unwrap());
    }

    /// The same from end to end, with the real cards: stuck, the user writes "stop" on its card, and the look after.
    #[test]
    fn r52_stop_written_on_the_stuck_card_stops_the_space() {
        struct Cards(Fake, Live);
        impl Hands for Cards {
            fn settings(&self) -> Settings { Settings { enabled: true, ..Default::default() } }
            fn note(&self, s: &str, t: &str) -> Result<()> { self.0.note(s, t) }
            fn raise(&self, a: &str, b: &str, c: &str) -> String { self.1.raise(a, b, c) }
            fn withdraw(&self, a: &str, b: &str) { self.1.withdraw(a, b) }
            fn said(&self, a: &str) -> String { self.0.said(a) }
            fn stopped(&self, _: &str, _: u64) -> bool { false }
            fn record(&self, _: &str, _: &str, _: &str) {}
            fn ended(&self, id: &str) -> Ended { self.1.ended(id) }
        }
        let shared = crate::daemon::state::Shared::new(crate::daemon::state::State::new("ptt", "test", "test"));
        let decisions = super::super::decisions::Decisions::new(shared.clone());
        let asks = crate::daemon::asks::Asks::new(shared, Arc::new(crate::daemon::lan::hub::Hub::default()), "normal");
        let mut s = Shop::new("r52-card-stop");
        let hands = Arc::new(Cards(Fake::default(), Live { decisions: decisions.clone(), since_ms: 0 }));
        s.d = Driver::new(s.d.ui.clone(), hands.clone());
        s.look(T);
        let step = "Write the gift card tests and run them";
        for i in 0..2 {
            s.d.did("shop", step, "t5", "web", false, T + i);
        }
        assert!(s.d.refuses("shop", step).is_err());
        s.waits = decisions.waiting_in("shop", &["t5"]);
        assert_eq!(s.waits.len(), 1, "its card");
        let now = s.settle(T + 1_000);
        assert_eq!((lock(&hands.0.notes).len(), s.view()["state"].as_str()), (0, Some("yours")));
        let send = |_: &str, _: &str| -> Result<Value> { panic!("sent") };
        let agenda = |_: &crate::agenda::Cmd| crate::protocol::Response { ok: true, error: None, state: None };
        let reopen = |_: &crate::reopen::Pick| -> Result<Value> { panic!() };
        let accounts = |_: bool| -> Result<Value> { panic!() };
        let plan = |_: &str, _: &str, _: &str| -> Result<Value> { panic!() };
        let carry = super::super::decisions::Carry { asks: &asks, send: &send, agenda: &agenda, reopen: &reopen, accounts: &accounts, plan: &plan };
        decisions.answer_with(&s.waits[0].0, &json!({ "other": "stop" }), true, &carry).unwrap();
        s.waits = decisions.waiting_in("shop", &["t5"]);
        s.settle(now + 20_000);
        let notes = lock(&hands.0.notes).clone();
        assert!(notes.is_empty(), "\"stop\" on its card, and {} note(s) within two minutes, their word in it: {}", notes.len(), notes[0].1.contains("\"stop\""));
    }
}
