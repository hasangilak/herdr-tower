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
use crate::drive::{self, Drive, Facts, Here, Hold, Settings, Space, Verdict};
use crate::hc::SessionStatus;
use crate::missions::{self, Seen, State};
use crate::prs::Pr;
use crate::prscore::Path as Merge;
use crate::spaces::{self, Spaces};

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
    /// `[prs] auto_merge`.
    pub auto_merge: bool,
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
/// runs on it (work moves on to the others when one runs out).
pub fn near(accounts: &Value, stop: f64, now: u64) -> Option<String> {
    let board = crate::usage::of_state(&json!({ "accounts": accounts }))?;
    board.list.iter().find_map(|l| {
        if l.out_until_ms.is_some_and(|t| t > now) {
            return Some(format!("the {} account is out of usage", l.name));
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
fn stands(p: &Pr, auto: bool, since: &mut dyn FnMut(&str) -> u64, now: u64) -> Option<(bool, String)> {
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
        f.here.push(Here { address: x.address.clone(), name: x.name.clone(), status: SessionStatus::parse(&x.status), job: job.map(|j| j.line.clone()), said: hands.said(&x.address) });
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
            if let Some(r) = m.drive.raised.as_ref().filter(|r| r.mark != f.mark && f.waits.iter().any(|(id, _)| *id == r.id)) {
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
            let esc = || {
                if let Some(known) = lock(&self.inner).esc.get(name) {
                    return known.clone();
                }
                let who = f.here.iter().find(|h| self.hands.stopped(&h.address, m.drive.go_ms)).map(|h| h.name.clone());
                lock(&self.inner).esc.insert(name.clone(), who.clone());
                who
            };
            let v = drive::verdict(&space, &mut d, &f, &set, still, &esc, l.now);
            if d != m.drive {
                // (Unless a command changed it meanwhile: the next look sees it whole.)
                self.update(name, |now| {
                    if *now == m.drive {
                        *now = d.clone();
                    }
                });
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
        let Inner { still, esc, facts, verdicts, said, waiting } = &mut *inner;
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
            Verdict::Raise(words) => {
                self.raise(space, d, words);
            }
            Verdict::Hold(_) => {}
        }
    }

    /// It is stuck: the user's word is asked for, once.
    fn raise(&self, space: &Space, d: &Drive, words: &str) {
        let steps: Vec<String> = d.steps.iter().rev().take(4).map(|s| format!("- to {}: {}", s.name, s.text)).collect();
        let detail = format!("Goal: {}\nDone when: {}\n\nThe latest steps:\n{}", space.goal, space.done_when, if steps.is_empty() { "- none".into() } else { steps.join("\n") });
        let id = self.hands.raise(&space.name, words, &detail);
        let mark = lock(&self.inner).facts.get(&space.name).map(|f| f.mark.clone()).unwrap_or_default();
        self.update(&space.name, |d| d.raised = Some(drive::Raised { id, mark }));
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

    /// A brain's instruction on a note of the tower's (never on the user's
    /// words): `Err` when it is the same step a third time with nothing
    /// moved, which is raised to the user instead.
    pub fn refuses(&self, space: &str, text: &str) -> Result<(), String> {
        let s = spaces::load_from(&self.ui);
        let Some((name, m)) = missions::of(&s, space) else { return Ok(()) };
        let sp = space_of(&s, name, m);
        if !self.hands.settings().enabled || sp.goal.is_empty() || sp.standing {
            return Ok(());
        }
        let Some(f) = lock(&self.inner).facts.get(name).cloned() else { return Ok(()) };
        if !m.drive.refuses(text, &f) {
            return Ok(());
        }
        if m.drive.raised.is_none() {
            self.raise(&sp, &m.drive, &format!("The same step went out twice and nothing moved: “{}”. How should it go on?", crate::briefs::clip(text, 200)));
        }
        Err("not sent: this step went out twice already and nothing moved since. It is raised to the user; go on with another step, or another approach, if there is one".into())
    }

    /// A brain handed out `text`: on a note of the tower's, or (`asked`) on the user's words.
    pub fn handed(&self, space: &str, text: &str, session: &str, name: &str, asked: bool, now: u64) {
        let s = spaces::load_from(&self.ui);
        let Some((key, m)) = missions::of(&s, space) else { return };
        if missions::goal_of(&s, key).is_empty() || m.standing {
            return;
        }
        let mark = lock(&self.inner).facts.get(key).map(|f| f.mark.clone()).unwrap_or_default();
        self.update(key, |d| d.handed(text, session, name, &mark, asked, now));
        // (What the user asked for is in the record as their request.)
        if !asked {
            self.hands.record(key, "drive-step", &format!("{name}: {text}"));
        }
    }

    /// The user's words to a space's tower: a plain stop or go is kept at
    /// once, whatever its tower makes of it.
    pub fn heard(&self, space: &str, words: &str, now: u64) {
        let s = spaces::load_from(&self.ui);
        let Some((key, m)) = missions::of(&s, space) else { return };
        match drive::word_of(words) {
            Some(drive::Word::Stop) if !missions::goal_of(&s, key).is_empty() && !m.standing => {
                self.update(key, |d| d.stop(words, now));
                eprintln!("[drive] {key}: stopped by the user: {words}");
            }
            Some(drive::Word::Go) if m.drive.stopped.is_some() || m.drive.raised.is_some() => {
                self.unraise(&m.drive, "you said to go on");
                self.update(key, |d| d.go(now));
                eprintln!("[drive] {key}: the user says go");
            }
            _ => {}
        }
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
            return Ok(json!({ "enabled": set.enabled, "spaces": rows }));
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
        let f = lock(&self.inner).facts.get(&name).cloned().unwrap_or_default();
        let done_when = m.done_when.clone();
        let say = |r: Option<Result<String, String>>| -> Result<String> { r.context("the space is gone")?.map_err(|e| anyhow::anyhow!(e.replace("<space>", &name))) };
        let next = match action {
            "met" => {
                let n = item.context("tower drive met <space> <number> \"<evidence>\"")?;
                let it = say(self.update(&name, |d| d.show(&goal, &done_when, n, text, now)))?;
                self.hands.record(&name, "drive-met", &format!("{it}: {}", text.trim()));
                let left = drive::items(&goal, &done_when).len() - self.update(&name, |d| drive::items(&goal, &done_when).iter().filter(|i| d.evidence(i).is_some()).count()).unwrap_or(0);
                match left {
                    0 => format!("Kept. Every done-when is shown: tower drive done \"{name}\" \"<one line>\" once nothing else is open there."),
                    n => format!("Kept. {n} still to show."),
                }
            }
            "done" => {
                let open: Vec<String> = f.moving.iter().chain(&f.left).cloned().collect();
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
                self.update(&name, |d| d.stop(text, now));
                self.hands.record(&name, "drive-stopped", text.trim());
                format!("Not driven until the user says go: tower drive go \"{name}\"")
            }
            "go" => {
                self.unraise(&m.drive, "you said to go on");
                // Ready to close, and they want more of it: open again, or the look would leave it alone.
                if m.state == State::Ready && !done_when.trim().is_empty() {
                    spaces::update_in(&self.ui, |s| s.missions.get_mut(&name).map(|m| m.reopen_ready()));
                }
                self.update(&name, |d| d.go(now));
                lock(&self.inner).esc.remove(&name);
                self.hands.record(&name, "drive-go", text.trim());
                "Driven again.".to_string()
            }
            _ => bail!("tower drive on|off|status [<space>] | met <space> <number> \"<evidence>\" | done <space> \"<one line>\" | wait <space> | stop <space> \"<the user's words>\" | go <space>"),
        };
        let now_has = spaces::load_from(&self.ui);
        let mut v = json!({ "space": name, "next": next });
        if let Some(m) = now_has.missions.get(&name) {
            v["items"] = json!(drive::items(&goal, &done_when).iter().map(|i| json!({ "text": i, "met": m.drive.evidence(i).is_some() })).collect::<Vec<_>>());
        }
        Ok(v)
    }
}

/// `Hands`, as the daemon has them.
pub struct Live {
    pub decisions: super::decisions::Decisions,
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
        let (raised, ..) = self.decisions.raise(crate::decisions::Raise { space: Some(space.into()), who: None, why: "waiting".into(), text: text.into(), detail: detail.into(), options: vec![] });
        eprintln!("[drive] {space}: raised ({}): {text}", raised.id);
        raised.id
    }

    fn withdraw(&self, id: &str, why: &str) {
        self.decisions.over(id, why);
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
    }

    impl Hands for Fake {
        fn settings(&self) -> Settings {
            Settings { enabled: !*lock(&self.off), ..Default::default() }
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
                auto_merge: true,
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
        s.d.handed("shop", "Write the gift card tests and run them", "t5", "web", false, T + STILL + 50_000);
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
            s.d.handed("shop", step, "t5", "web", false, T + i);
        }
        let why = s.d.refuses("shop", step).unwrap_err();
        assert!(why.contains("not sent") && why.contains("raised"), "{why}");
        assert!(s.d.refuses("shop", step).is_err());
        assert_eq!(lock(&s.hands.raised).len(), 1, "one card, however often it is tried");
        // Stuck, and then it moves (a done-when shown), or its goal is met: nobody has to answer the card.
        let mut moved = Shop::new("moved");
        moved.look(T);
        for i in 0..2 {
            moved.d.handed("shop", step, "t5", "web", false, T + i);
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
            moved.d.handed("shop", step, "t5", "web", false, T + 4_000 + i);
        }
        assert!(moved.d.refuses("shop", step).is_err());
        moved.d.heard("shop", "go on", T + 5_000);
        assert_eq!(lock(&moved.hands.withdrawn).last().unwrap(), "d2: you said to go on");
        assert!(moved.d.refuses("shop", step).is_ok());
        // What the user themself keeps asking for is shown as the step, and never held against it.
        let theirs = Shop::new("asked");
        theirs.look(T);
        for i in 0..5 {
            theirs.d.handed("shop", step, "t5", "web", true, T + i);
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
        s.settle(now + 600_000);
        assert_eq!(s.notes(), 1);
        assert!(s.d.refuses("shop", step).is_ok());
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
}
