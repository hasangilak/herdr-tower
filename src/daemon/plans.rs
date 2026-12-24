//! The plans in the daemon (see `crate::plans`): kept in `plans.json` (the
//! state folder) across restarts, the open one shown in `state.json`
//! (`plan`), each with its planner: a Claude Code terminal the daemon
//! starts, follows and ends.
//!
//! - `new` closes the plan that is open (one at a time), writes the new
//!   one's folder and starts its planner on a thread of its own (the
//!   answer doesn't wait for it); its first-run folder question is the
//!   tower's to answer (`brain::settle`).
//! - What the user says is kept in the plan's thread and queued to the
//!   planner as a quiet note (`sendq::add_note`: it waits for the
//!   planner's turn to end, and is no task); the planner's answers come
//!   back through `tower plan say`.
//! - Every couple of seconds the open plan's planner is looked at (a live
//!   plan's every ten): a dialog in its terminal (`blocked`, for the
//!   window's "Show in Herdr"), at work, at rest, or gone (a plan it hadn't
//!   published yet fails). Each plan has a planner of its own.
//! - A live plan's findings go to its planner; without one, one is started
//!   for them when it may be, and what none takes waits for the user's next
//!   request, as one summary (`crate::plan_findings`).
//! - `close` ends the planner (`hc kill`, the terminal removed).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::sendq::SendQueue;
use super::state::{Shared, lock};
use crate::plan_findings::{self as rules, Facts};
use crate::plans::{self, Book, Form, Plan, Who};
use crate::protocol::{Request, Response};
use crate::{brain, config, hc};

/// How often the open plan's planner is looked at.
const LOOK: Duration = Duration::from_secs(2);
/// A live plan's planner at rest this long is ended: the next finding starts one again.
const RESTS_MS: u64 = 30 * 60_000;
/// And this long when another plan waits for its planner's turn and nothing is left for this one.
const MAKES_ROOM_MS: u64 = 60_000;
/// A question with the brain this long without its word goes to the user.
const BRAIN_MS: u64 = 2 * 60_000;

/// A PR's planned checks as the tower has them, by its key.
pub type PrChecks = Arc<dyn Fn(&str) -> Option<crate::prscore::Validation> + Send + Sync>;
/// A plan's checks for the PR that took one of its predictions: (the PR's
/// key, the prediction `p7#3`, the checks it plans now).
pub type PlannedChecks = Arc<dyn Fn(&str, &str, crate::prscore::Validation) + Send + Sync>;

/// The PR store's door for a late link (`plans::Book::late_link`): the PRs
/// of a space that took no prediction (open or merged), and one that takes
/// its prediction now (its key, the plan's `p3#2`, the checks it plans).
#[derive(Clone)]
pub struct PrDoor {
    pub unmatched: Arc<dyn Fn(&str) -> Vec<plans::Unmatched> + Send + Sync>,
    pub link: PlannedChecks,
}
/// Hands a note to the tower's brain: whether it took it.
pub type BrainNote = Arc<dyn Fn(&str) -> bool + Send + Sync>;
/// The critic: one headless call with its prompt, its answer back.
pub type CriticCall = Arc<dyn Fn(&str) -> Result<String> + Send + Sync>;
/// The agenda tasks of a plan, by stage: (stage, `{id, title, state, session}`).
pub type StageTasks = Arc<dyn Fn(&str) -> Vec<(String, Value)> + Send + Sync>;

/// What the plans ask of the world beside them, so tests have their own:
/// what says whether a plan may have a planner, starting one (its
/// address), Herdr's word on a terminal, ending one, and a note to one.
#[derive(Clone)]
pub struct World {
    pub facts: Arc<dyn Fn(&Plan) -> Facts + Send + Sync>,
    /// Of the facts, how its space stands alone (the accounts run a program).
    pub space: Arc<dyn Fn(&Plan) -> Facts + Send + Sync>,
    pub start: Arc<dyn Fn(&Plan) -> Result<String> + Send + Sync>,
    pub look: Arc<dyn Fn(&str) -> hc::Lookup + Send + Sync>,
    pub stop: Arc<dyn Fn(&str) + Send + Sync>,
    pub tell: Arc<dyn Fn(&str, &str) -> Result<()> + Send + Sync>,
    /// Starts a plan's planner again in the terminal it had, where Herdr kept only a shell.
    /// Whether it goes on in its own conversation (else: as a new one).
    pub back: Arc<dyn Fn(&Plan, &str) -> Result<bool> + Send + Sync>,
    /// Something waits in the queue for a terminal (an answer of the user's, say).
    pub waits: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// What the user runs in a terminal a planner had.
    pub users: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    /// What stands on the screen of one that doesn't get through its start, for the user.
    pub stuck: Arc<dyn Fn(&str) -> String + Send + Sync>,
}

impl World {
    fn real(sendq: SendQueue) -> World {
        let (first, queue) = (sendq.clone(), sendq.clone());
        World {
            facts: Arc::new(facts_of),
            space: Arc::new(|p| rules::space_facts(&crate::spaces::load(), space_of(p))),
            start: Arc::new(run_planner),
            look: Arc::new(hc::lookup),
            stop: Arc::new(|a: &str| {
                brain::stop(a);
            }),
            tell: Arc::new(move |a: &str, note: &str| sendq.add_note(a, note).map(|_| ())),
            back: Arc::new(move |p: &Plan, a: &str| {
                let own = planner_back(p, a)?;
                if let Some(note) = goes_on(p).filter(|_| own) {
                    first.add_note_first(a, &note)?;
                }
                Ok(own)
            }),
            waits: Arc::new(move |a: &str| queue.items().iter().any(|i| i.session == a && !matches!(i.state(), super::sendq::ItemState::Parked(_)))),
            users: Arc::new(|a: &str| brain::start::users_program(&brain::start::Real { make: &|| bail!("not made here") }, a)),
            stuck: Arc::new(brain::stuck_at),
        }
    }

    /// Tests start no planner in the user's Herdr, and end none.
    fn none() -> World {
        World { facts: Arc::new(|_| Facts::default()), space: Arc::new(|_| Facts::default()), start: Arc::new(|_| bail!("no planner runs in a test")), look: Arc::new(hc::lookup), stop: Arc::new(|_| ()), tell: Arc::new(|_, _| bail!("no planner runs in a test")), back: Arc::new(|_, _| bail!("no planner runs in a test")), waits: Arc::new(|_| false), users: Arc::new(|_| None), stuck: Arc::new(|a| format!("something in {a}")) }
    }
}

/// How the space, the account and the user's word on `p` stand now.
fn facts_of(p: &Plan) -> Facts {
    let Some(spaces) = crate::spaces::last_known(&config::ui_dir()) else { return Facts { unknown: true, ..Default::default() } };
    let mut f = rules::space_facts(&spaces, space_of(p));
    // (The accounts are asked only when nothing else says no: that runs a program.)
    if rules::waits(p, &f, now()).is_none() {
        account_facts(p, &mut f);
    }
    f
}

/// The account a planner of `p` would run on, how full its fullest window is, and whether it is out.
fn account_facts(p: &Plan, f: &mut Facts) {
    let (list, usage) = crate::accounts::list_with_usage().unwrap_or_default();
    f.account = planner_account(p, &list);
    if let Some(a) = &f.account {
        let left = |w: &&crate::accounts::Window| w.resets_ms.is_none_or(|r| r > now());
        f.used = usage.get(a).into_iter().flat_map(|u| [&u.five_hour, &u.seven_day]).flatten().filter(left).map(|w| w.used).fold(0.0, f64::max);
        f.out = !crate::failover::usable(a);
    }
}

/// The account a planner of `p` runs on: its own when it was given one, else the first not at its limit.
fn planner_account(p: &Plan, list: &[crate::accounts::Account]) -> Option<String> {
    Some(p.account.clone()).filter(|a| !a.trim().is_empty()).or_else(|| crate::accounts::default_of(list))
}

/// The space `p` is the plan of.
fn space_of(p: &Plan) -> &str {
    p.launched.as_deref().or_else(|| p.draft["space"].as_str()).unwrap_or("").trim()
}

#[derive(Clone)]
pub struct Plans {
    book: Arc<Mutex<Book>>,
    path: PathBuf,
    shared: Shared,
    sendq: SendQueue,
    /// One start or end of a planner at a time (they share a name).
    hands: Arc<Mutex<()>>,
    /// The user's queue: a plan's questions that are theirs become cards there.
    decisions: Option<super::decisions::Decisions>,
    /// The PRs' checks, for a stage's state (none: no PR has opened).
    pr_checks: Option<PrChecks>,
    /// Where a revised prediction's checks go: the PR that took it.
    planned_checks: Option<PlannedChecks>,
    pr_door: Option<PrDoor>,
    /// The brain, for the questions it may answer itself.
    brain: Option<BrainNote>,
    /// How long the brain has before a question goes to the user.
    brain_ms: u64,
    /// The critic that reads a draft before its questions go out (none: they go at once).
    critic: Option<CriticCall>,
    /// The agenda's tasks of each stage.
    stage_tasks: Option<StageTasks>,
    /// The last Handoff block read from each session, so one is read once.
    handoffs: Arc<Mutex<std::collections::BTreeMap<String, String>>>,
    world: World,
    /// The plans a planner is being started for.
    starting: Arc<Mutex<std::collections::BTreeSet<String>>>,
    /// The plans whose planner is started again where a shell was left (`comes_back`).
    back: Arc<Mutex<std::collections::BTreeMap<String, Back>>>,
    /// The urgent findings on their way to the tower (`p1/f3`).
    saying: Arc<Mutex<std::collections::BTreeSet<String>>>,
}

/// How starting a planner again went so far: tries that came to nothing, not
/// before when the next one is, whether one is under way, and since when it
/// was started, if that went well.
#[derive(Default)]
struct Back {
    failed: u32,
    next_ms: u64,
    busy: bool,
    since_ms: u64,
    /// Since when its shell isn't at its prompt (`brain::start::NotYet`).
    waits_ms: Option<u64>,
}

impl Back {
    /// The user is told that nothing is typed for it since `since`: after
    /// minutes, or at once when they were told of it already, for a program
    /// there that is over by now.
    fn tells(&self, since: u64, now: u64) -> bool {
        self.failed >= crate::brains::TELL_AFTER || now.saturating_sub(since) >= crate::brains::STARTING_MS
    }

    /// Whether it runs, by what it says (`word`; at a question of Claude Code's
    /// it is on its way still), and whether it was started minutes ago.
    fn stands(&self, word: Option<&str>, now: u64) -> (bool, bool) {
        (word.is_some_and(|w| w != "blocked"), now.saturating_sub(self.since_ms) >= crate::brains::STARTING_MS)
    }
}

static RUNNING: std::sync::OnceLock<Plans> = std::sync::OnceLock::new();

/// Plan `p`'s planner takes one of the `AT_ONCE` places. (One at rest that
/// waits for the user doesn't, for days maybe: a draft's, or a live plan's
/// with a change or a question of its with them.)
fn runs(p: &Plan) -> bool {
    p.is_open() && p.address.is_some() && !(matches!(p.planner.as_str(), "idle" | "done") && (p.status != plans::Status::Live || p.waits_for_word()))
}

/// No planner is started for a plan now: why, and whether only its `turn` hasn't come.
#[derive(Debug)]
struct Not {
    why: String,
    turn: bool,
}

/// Findings the user is about to be told of: (the plan, the findings).
pub type Waiting = Vec<(String, Vec<String>)>;

/// The planner whose shell stands in `address` is started at the next look
/// (`brains::start_here`). False: no plan misses one there.
pub fn start_now(address: &str) -> bool {
    let Some(me) = RUNNING.get() else { return false };
    let Some(id) = lock(&me.book).plans.iter().find(|p| p.is_open() && p.address.as_deref() == Some(address)).map(|p| p.id.clone()) else { return false };
    let known = lock(&me.back).get_mut(&id).map(|b| (b.next_ms, b.waits_ms) = (0, None)).is_some();
    if known {
        super::brains::planner_down(&plans::planner_name(&id), None, None);
    }
    known
}

/// What waits for the user of the plans' findings, for the line that goes
/// with their request (asked in `space`, or of the tower): `Plans::waiting`.
pub fn waiting(space: Option<&str>) -> Option<(String, Waiting)> {
    RUNNING.get()?.waiting(space)
}

/// The tower has it: the user is told with its answer.
pub fn told(w: &Waiting) {
    if let Some(p) = RUNNING.get() {
        p.told(w);
    }
}

fn now() -> u64 {
    crate::history::now_ms()
}

impl Plans {
    pub fn path() -> PathBuf {
        config::state_dir().join("plans.json")
    }

    /// The plans as the last run left them.
    pub fn open(shared: Shared, sendq: SendQueue) -> Plans {
        Plans::at(Self::path(), shared, sendq)
    }

    pub fn at(path: PathBuf, shared: Shared, sendq: SendQueue) -> Plans {
        let mut book: Book = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        // The first run that collects findings: those before it were told as they came.
        if book.collects_ms == 0 {
            book.collects_ms = now();
        }
        // A planner that ran before this was written down counts as at rest from now on.
        for p in book.plans.iter_mut().filter(|p| p.address.is_some() && p.stands_ms == 0) {
            p.stands_ms = now();
        }
        let world = if cfg!(test) { World::none() } else { World::real(sendq.clone()) };
        let plans = Plans { book: Arc::new(Mutex::new(book)), path, shared, sendq, hands: Arc::default(), decisions: None, pr_checks: None, planned_checks: None, pr_door: None, brain: None, brain_ms: BRAIN_MS, critic: None, stage_tasks: None, handoffs: Arc::default(), world, starting: Arc::default(), back: Arc::default(), saying: Arc::default() };
        plans.publish(&lock(&plans.book));
        plans
    }

    /// With the user's queue, the PRs' checks and the brain: questions are
    /// routed, stages see their PRs.
    pub fn wired(mut self, decisions: super::decisions::Decisions, pr_checks: PrChecks, brain: BrainNote) -> Plans {
        (self.decisions, self.pr_checks, self.brain) = (Some(decisions), Some(pr_checks), Some(brain));
        self.publish(&lock(&self.book));
        self
    }

    /// With the PR store's door for checks: a PR that took a prediction
    /// gets the checks the plan gives it now, after every revision.
    pub fn giving_checks(mut self, f: PlannedChecks) -> Plans {
        self.planned_checks = Some(f);
        self
    }

    /// With the PR store's door for PRs found before their plan predicted them.
    pub fn linking(mut self, door: PrDoor) -> Plans {
        self.pr_door = Some(door);
        self
    }

    /// The PRs of plan `p`'s space that took no prediction take one this
    /// revision adds for them (`Book::late_link`), with its checks. Not at
    /// the start: older plans keep the PRs they have (the PR store is
    /// asked outside the plans' lock: it calls in here).
    fn late_link(&self, p: &Plan) {
        let Some(door) = &self.pr_door else { return };
        let Some(space) = p.launched.as_deref().filter(|s| !s.trim().is_empty()) else { return };
        let unmatched = (door.unmatched)(space);
        if unmatched.is_empty() {
            return;
        }
        let linked = {
            let mut b = lock(&self.book);
            let linked = b.late_link(&p.id, &unmatched, now());
            if !linked.is_empty() {
                self.save(&b);
                self.publish(&b);
            }
            linked
        };
        for (key, x) in linked {
            eprintln!("[plans] {}: {key}, found before PR {} was predicted, is PR {} now", p.id, x.n, x.n);
            (door.link)(&key, &format!("{}#{}", p.id, x.n), x.validation());
        }
    }

    /// Each opened PR of plan `p` gets the checks its prediction plans
    /// now (`PlannedChecks`): a revision that added one after the PR
    /// opened would leave it unreportable there.
    fn give_checks(&self, p: &Plan) {
        let Some(f) = &self.planned_checks else { return };
        for x in &p.prs {
            if let Some(k) = &x.pr {
                f(k, &format!("{}#{}", p.id, x.n), x.validation());
            }
        }
    }

    /// At the start: every plan's opened PRs get the checks their
    /// predictions plan (one revised while the tower ran an older build).
    pub fn give_all_checks(&self) {
        let plans: Vec<Plan> = lock(&self.book).plans.iter().filter(|p| p.prs.iter().any(|x| x.pr.is_some())).cloned().collect();
        for p in &plans {
            self.give_checks(p);
        }
    }

    /// With a critic, and the agenda's tasks of each stage.
    pub fn reviewed(mut self, critic: CriticCall, stage_tasks: StageTasks) -> Plans {
        (self.critic, self.stage_tasks) = (Some(critic), Some(stage_tasks));
        self.publish(&lock(&self.book));
        self
    }

    /// How long the brain has before a question goes to the user (tests).
    #[cfg(test)]
    pub fn brain_within(mut self, ms: u64) -> Plans {
        self.brain_ms = ms;
        self
    }


    #[cfg(test)]
    fn in_world(mut self, w: World) -> Plans {
        self.world = w;
        self
    }

    /// Follows the plans' planners from now on.
    pub fn start(&self) {
        let _ = RUNNING.set(self.clone());
        let me = self.clone();
        let _ = thread::Builder::new().name("plans".into()).spawn(move || {
            // Cards an older tower left on questions a revision dropped or renumbered: as the plans are now.
            let plans: Vec<Plan> = lock(&me.book).plans.iter().filter(|p| p.status != plans::Status::Closed).cloned().collect();
            for p in &plans {
                me.follow_cards(p);
            }
            let mut n: u64 = 0;
            loop {
                me.look(false);
                // Every 10 s: a stage that became done, and each stage's tasks as they move.
                if n % 5 == 0 {
                    me.look(true);
                    me.follow_stages();
                    let b = lock(&me.book);
                    if !b.live().is_empty() {
                        me.publish(&b);
                    }
                }
                // Every minute: findings no planner has, and whether one may be started for them.
                if n % 30 == 15 {
                    me.revise_waiting();
                }
                n += 1;
                thread::sleep(LOOK);
            }
        });
    }

    fn save(&self, b: &Book) {
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension(format!("json.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, serde_json::to_vec_pretty(b).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }

    fn publish(&self, b: &Book) {
        let view = b.current().map(|p| self.view_of(p));
        let live: Vec<Value> = b.live().into_iter().map(|p| self.view_of(p)).collect();
        // Nothing moved: the state isn't written again.
        let now_s = self.shared.get();
        if now_s.plan == view && now_s.plans_live == live {
            return;
        }
        self.shared.update(|s| {
            s.plan = view;
            s.plans_live = live;
        });
    }

    /// A plan as the windows and the phone get it: with where its stages
    /// stand, and each stage's agenda tasks.
    fn view_of(&self, p: &Plan) -> Value {
        let none = |_: &str| None;
        let mut v = match &self.pr_checks {
            Some(f) => p.view_with(&|k| f(k)),
            None => p.view_with(&none),
        };
        let tasks = self.stage_tasks.as_ref().map(|f| f(&p.id)).unwrap_or_default();
        if let Some(stages) = v["stages"].as_array_mut() {
            for st in stages.iter_mut() {
                let id = st["id"].as_str().unwrap_or("").to_string();
                st["tasks"] = Value::Array(tasks.iter().filter(|(s, _)| *s == id).map(|(_, t)| t.clone()).collect());
            }
        }
        v
    }

    /// Where each stage of `id` stands now, as its view says.
    fn states_of(&self, p: &Plan) -> Vec<(String, plans::StageState)> {
        let none = |_: &str| None;
        match &self.pr_checks {
            Some(f) => p.stage_states(&|k| f(k)),
            None => p.stage_states(&none),
        }
    }

    /// The stages that just became done, of every open or live plan: a
    /// spike's findings go to whoever revises the plan (the stages after it
    /// wait for that), and the brain hears which stage may start.
    pub fn follow_stages(&self) {
        let plans: Vec<Plan> = lock(&self.book).plans.iter().filter(|p| p.is_open() && !p.stages.is_empty()).cloned().collect();
        let mut changed = false;
        for p in plans {
            let states = self.states_of(&p);
            let (done, now_p) = {
                let mut b = lock(&self.book);
                let seen = b.get(&p.id).map(|x| x.stage_seen.clone()).unwrap_or_default();
                let done = b.stage_moves(&p.id, &states);
                let after = b.get(&p.id).cloned().unwrap_or_default();
                changed |= after.stage_seen != seen;
                (done, after)
            };
            for sid in done {
                let st = now_p.stages.iter().find(|s| s.id == sid).cloned().unwrap_or_default();
                eprintln!("[plans] {} stage {sid} ({}) is done", p.id, st.kind);
                let next: Vec<String> = now_p.stages.iter().filter(|s| s.after.contains(&sid)).map(|s| format!("{} ({})", s.id, s.title)).collect();
                if st.kind == "spike" {
                    self.spike_done(&now_p, &st);
                }
                if let Some(brain) = &self.brain {
                    let waits = if st.kind == "spike" { " once the plan takes in what the spike found (the planner revises it, or says nothing changes)" } else { "" };
                    let note = format!(
                        "[plan-stage] {} {sid} done: {} ({}), every check passed with evidence. {} Tell the user in a sentence, and send the next stage's work from the plan when it may start{waits}.",
                        p.id,
                        st.title,
                        st.done_when.trim_end_matches('.'),
                        if next.is_empty() { "No stage waits for it.".to_string() } else { format!("Next: {}.", next.join(", ")) }
                    );
                    let brain = brain.clone();
                    thread::spawn(move || brain(&note));
                }
            }
        }
        if changed {
            let b = lock(&self.book);
            self.save(&b);
            self.publish(&b);
        }
    }

    /// A spike is done: what it found (its checks' evidence, its findings)
    /// goes to whoever revises the plan, before the build stages start.
    fn spike_done(&self, p: &Plan, st: &plans::Stage) {
        // Each check by its id, and its evidence once (several checks often carry the same).
        let mut evidence: Vec<(Vec<String>, String)> = vec![];
        for (w, c) in st.checks() {
            let proof = crate::launch::clip_words(c.proof.trim(), 240);
            match evidence.iter_mut().find(|(_, p)| *p == proof) {
                Some((ids, _)) => ids.push(format!("{w} {}", c.id)),
                None => evidence.push((vec![format!("{w} {}", c.id)], proof)),
            }
        }
        let found: Vec<String> = evidence.iter().map(|(ids, p)| format!("{}: {p}", ids.join(", "))).collect();
        let text = crate::launch::clip_words(
            &format!("Spike {} ({}) is done. {}. Take in what it found before the stages after it start: revise the plan, or say nothing changes with `tower plan keep {} --why \"…\"`.", st.id, st.title, found.join("; "), p.id),
            1_500,
        );
        // (The store's lock is let go before it is taken again to save.)
        let found = lock(&self.book).finding(&p.id, "other", &text, &st.id, "", "", now());
        if let Ok(f) = found {
            let b = lock(&self.book);
            self.save(&b);
            drop(b);
            self.tell_reviser(p, &f);
        }
    }

    /// The end of a session's turn: a Handoff block in it, for a plan's
    /// stage, feeds what it found into the plan (once per block).
    pub fn handoff(&self, session: &str, said: &str) -> Option<Value> {
        let h = plans::parse_handoff(said)?;
        // (The first one read of a session may be one the last run read too.)
        let first = {
            let mut seen = lock(&self.handoffs);
            let key = said.chars().rev().take(2_000).collect::<String>();
            if seen.get(session) == Some(&key) {
                return None;
            }
            seen.insert(session.to_string(), key).is_none()
        };
        let known = lock(&self.book).get(&h.plan).is_some_and(|p| p.is_open() && p.stages.iter().any(|s| s.id.eq_ignore_ascii_case(&h.stage)));
        if !known {
            eprintln!("[plans] {session}: a Handoff for {} {} the tower doesn't have", h.plan, h.stage);
            return None;
        }
        let mut found: Vec<(String, String)> = h.findings.clone();
        if !h.uncertain.is_empty() {
            found.push(("risk".into(), format!("Uncertain: {}", h.uncertain)));
        }
        if h.status == "failed" {
            found.push(("other".into(), format!("Task {} failed: {}", h.task, if h.left.is_empty() { &h.done } else { &h.left })));
        }
        if h.status == "blocked" && !h.needs.is_empty() {
            found.push(("other".into(), format!("Task {} is blocked: needs {}", h.task, h.needs)));
        }
        let (mut ids, mut folded) = (vec![], vec![]);
        for (kind, text) in found {
            // One that repeats a finding, or only points at it, goes to that one.
            let parts = match lock(&self.book).get(&h.plan) {
                Some(p) if p.findings.iter().any(|f| f.text == text && (f.revision.is_none() || (first && f.session == session))) => continue,
                Some(p) => rules::read_line(p, &text),
                None => continue,
            };
            for part in parts {
                match part {
                    rules::Part::File(text) => match self.found(&h.plan, &kind, &text, &h.stage, "", session) {
                        Ok(v) => ids.push(v["finding"]["id"].clone()),
                        Err(e) => eprintln!("[plans] {session}: a Handoff finding not kept: {e:#}"),
                    },
                    rules::Part::Fold { id, text } => {
                        self.fold(&h.plan, &id, &text, session);
                        folded.push(id);
                    }
                }
            }
        }
        eprintln!("[plans] {session}: Handoff {} for {} {} ({}): {} finding(s){}", h.task, h.plan, h.stage, h.status, ids.len(), if folded.is_empty() { String::new() } else { format!(", said again: {}", folded.join(", ")) });
        Some(json!({ "plan": h.plan, "stage": h.stage, "task": h.task, "status": h.status, "findings": ids, "folded": folded }))
    }

    /// The critic reads a draft that has its stages, once it is published:
    /// its gaps go to the planner, and the plan's questions go out after.
    fn criticise(&self, id: &str) {
        let Some(critic) = self.critic.clone() else { return };
        let Some(p) = lock(&self.book).get(id).cloned().filter(|p| p.critic.is_none() && !p.stages.is_empty() && p.status != plans::Status::Live) else { return };
        let _ = self.change(|b| b.criticised(id, "reading", vec![], "", now()));
        let me = self.clone();
        let id = id.to_string();
        thread::spawn(move || {
            let md = std::fs::read_to_string(p.plan_md()).unwrap_or_default();
            let out = critic(&plans::critic_prompt(&p, &md)).and_then(|o| plans::parse_critic(&o));
            match out {
                Ok(gaps) => {
                    eprintln!("[plans] {id}: the critic found {} gap(s)", gaps.len());
                    let p = me.change(|b| b.criticised(&id, "done", gaps.clone(), "", now()));
                    if let (Ok(p), false) = (p, gaps.is_empty())
                        && let Some(address) = p.address.clone().filter(|_| !cfg!(test))
                    {
                        let _ = me.sendq.add_note(&address, &plans::critic_note(&p, &gaps, &config::tower_bin().display().to_string()));
                    }
                }
                Err(e) => {
                    eprintln!("[plans] {id}: the critic couldn't read it: {e:#}");
                    let _ = me.change(|b| b.criticised(&id, "failed", vec![], &format!("{e:#}"), now()));
                }
            }
            // Its questions go out now (the planner's revision, if any, keeps their answers).
            me.route(&id);
        });
    }

    /// One change to the store: kept and shown.
    fn change(&self, f: impl FnOnce(&mut Book) -> Result<Plan>) -> Result<Plan> {
        let p = {
            let mut b = lock(&self.book);
            let p = f(&mut b)?;
            self.save(&b);
            self.publish(&b);
            p
        };
        self.follow_cards(&p);
        Ok(p)
    }

    /// The plan's question cards follow its questions (a revision renumbers
    /// or drops them): each card asks what the plan asks now, or is over.
    fn follow_cards(&self, p: &Plan) {
        let Some(d) = &self.decisions else { return };
        if p.status == plans::Status::Closed {
            return;
        }
        let questions: Vec<(String, Option<String>)> = p.questions.iter().map(|q| (q.id.clone(), q.card.clone())).collect();
        d.plan_follow(&p.id, &questions);
    }

    /// The planners, as Herdr has them now: of the plan being written, or
    /// (`live`) of every live plan. (Only the newest plan's was looked at
    /// once: another's that had ended still counted as at work, for days.)
    fn look(&self, live: bool) {
        let list: Vec<(String, String)> = lock(&self.book).plans.iter().filter(|p| p.is_open() && (p.status == plans::Status::Live) == live).filter_map(|p| Some((p.id.clone(), p.address.clone()?))).collect();
        for (id, address) in list {
            self.look_at(&id, &address);
        }
        self.none_missed();
    }

    /// A plan that is over, or whose planner is gone, misses none any more:
    /// the card for those that don't start says nothing of it (`planner_down`).
    fn none_missed(&self) {
        let has: Vec<String> = lock(&self.book).plans.iter().filter(|p| p.is_open() && p.address.is_some()).map(|p| p.id.clone()).collect();
        let over: Vec<String> = lock(&self.back).iter().filter(|(id, b)| !b.busy && !has.contains(id)).map(|(id, _)| id.clone()).collect();
        for id in over {
            lock(&self.back).remove(&id);
            super::brains::planner_down(&plans::planner_name(&id), None, None);
        }
    }

    /// Every place is taken, and a plan that may have a planner waits for one.
    fn crowded(&self) -> bool {
        let none: Vec<Plan> = {
            let b = lock(&self.book);
            if b.plans.iter().filter(|p| runs(p)).count() < rules::AT_ONCE {
                return false;
            }
            b.live().into_iter().filter(|p| p.address.is_none() && p.open_findings().next().is_some()).cloned().collect()
        };
        none.iter().any(|p| rules::waits(p, &(self.world.facts)(p), now()).is_none())
    }

    /// The planner of plan `id` isn't in `address` any more, and the terminal
    /// is: Herdr kept a shell there, after a restart of the Mac. One that has
    /// something to do, waits for the user, or has something waiting for it in
    /// the queue (their answers, say) is started again there. False: it has
    /// nothing to do, and is gone, as one that rested.
    fn comes_back(&self, id: &str, address: &str) -> bool {
        // (The tower is moving it to another account: it uses that shell itself.)
        if super::brains::held(address) {
            return true;
        }
        let Some(p) = lock(&self.book).get(id).cloned().filter(|p| p.address.as_deref() == Some(address)) else { return true };
        let wanted = p.status != plans::Status::Live || p.waits_for_word() || p.open_findings().next().is_some() || (self.world.waits)(address) || p.has_word(now());
        if !wanted || super::watch::test_daemon() {
            return false;
        }
        {
            let mut back = lock(&self.back);
            let b = back.entry(id.to_string()).or_default();
            // It was started again, and is a shell again already: that came to nothing.
            if !b.busy && std::mem::take(&mut b.since_ms) > 0 {
                b.failed += 1;
                b.next_ms = now() + crate::brains::backoff_ms(b.failed);
                if b.failed >= crate::brains::TELL_AFTER {
                    super::brains::planner_down(&plans::planner_name(id), Some("it ends again soon after it is started"), None);
                }
            }
            if b.busy || now() < b.next_ms {
                return true;
            }
            (b.busy, b.next_ms) = (true, now() + crate::brains::backoff_ms(b.failed + 1));
        }
        eprintln!("[plans] {id}: its planner doesn't run, and its terminal ({address}) is there: starting it again");
        let (me, id, address) = (self.clone(), id.to_string(), address.to_string());
        let work = move || {
            let _hands = lock(&me.hands);
            let began = now();
            let r = (me.world.back)(&p, &address);
            let mut back = lock(&me.back);
            let b = back.entry(id.clone()).or_default();
            b.busy = false;
            let waits = b.waits_ms.take();
            match r {
                // Nothing was typed: no try, and again soon.
                Err(ref e) if let Some(n) = e.downcast_ref::<brain::start::NotYet>() => {
                    let since = *b.waits_ms.insert(waits.unwrap_or_else(now));
                    b.next_ms = now() + crate::brains::AGAIN_MS;
                    eprintln!("[plans] {id}: the planner isn't started yet: {n}");
                    if b.tells(since, now()) {
                        super::brains::planner_down(&plans::planner_name(&id), Some(&format!("{}: {n}", crate::brains::NOT_TYPED)), n.left.as_deref());
                    }
                }
                Ok(own) => {
                    // (`back` waits a minute for it: the user isn't to be told so much later.)
                    b.since_ms = began;
                    drop(back);
                    eprintln!("[plans] {id}: the planner runs again ({address}), {}", if own { "in its own conversation" } else { "as a new one" });
                    if !own {
                        me.began_anew(&p, &address);
                    }
                }
                Err(e) => {
                    b.failed += 1;
                    // (What the user runs there: looked at again soon after it is over.)
                    if e.is::<brain::start::Theirs>() {
                        b.next_ms = now() + crate::brains::look_again_ms(b.failed);
                    }
                    eprintln!("[plans] {id}: the planner didn't start again: {e:#}");
                    if b.failed >= crate::brains::TELL_AFTER {
                        super::brains::planner_down(&plans::planner_name(&id), Some(&format!("{e:#}")), None);
                    }
                }
            }
        };
        if cfg!(test) { work() } else { drop(thread::spawn(work)) }
        true
    }

    /// The planner of `p`, started again, has no conversation from before: the
    /// tower hears so. (Its first task has the findings that wait.)
    fn began_anew(&self, p: &Plan, address: &str) {
        let given: Vec<String> = p.open_findings().map(|f| f.id.clone()).collect();
        if p.status == plans::Status::Live && !given.is_empty() {
            let _ = self.change(|b| {
                b.given(&p.id, &given, now());
                Ok(b.get(&p.id).cloned().unwrap_or_default())
            });
        }
        if let Some(brain) = &self.brain {
            brain(&anew_note(p, address));
        }
    }

    /// A planner that was started again says how it stands (`word`), or nothing
    /// yet: the card about it goes, or comes once that takes minutes.
    fn came_up(&self, id: &str, address: &str, word: Option<&str>) {
        let name = plans::planner_name(id);
        let (runs, long) = {
            let mut back = lock(&self.back);
            let Some(b) = back.get(id).filter(|b| !b.busy) else { return };
            let (runs, long) = b.stands(word, now());
            // (It stays known for a while: one that ends again soon isn't started again and again.)
            if runs && long {
                back.remove(id);
            }
            (runs, long)
        };
        if runs {
            super::brains::planner_down(&name, None, None);
        } else if long {
            super::brains::planner_down(&name, Some(&format!("it has been starting for minutes: {}", (self.world.stuck)(address))), None);
        }
    }

    fn look_at(&self, id: &str, address: &str) {
        let word = match (self.world.look)(address) {
            // Live, and only a shell (or the user's own program) in it.
            hc::Lookup::Found(t) if brain::inside::inside(&t).absent() == Some(true) && t["state"].as_str().is_none_or(|s| s == "live") => match self.comes_back(id, address) {
                true => "starting".into(),
                false => "gone".into(),
            },
            hc::Lookup::Found(t) if t["state"].as_str().is_none_or(|s| s == "live") => {
                self.came_up(id, address, hc::status_word(&t).as_deref());
                hc::status_word(&t).unwrap_or_else(|| "starting".into())
            }
            hc::Lookup::Found(_) | hc::Lookup::Gone => "gone".into(),
            hc::Lookup::Unreachable(_) => return,
        };
        // A live plan's planner that has rested a while goes: a program each, and nothing to do.
        // (Not while a change or a question of its waits for the user: what they say is for it. Nor while
        // something waits in the queue for it.)
        // One that hangs (at work or at a prompt for an hour, with a finding it doesn't take in) goes too, as failed.
        let queued = (self.world.waits)(address);
        let (rested, done, hangs) = {
            let b = lock(&self.book);
            b.get(id).map_or((false, false, false), |p| {
                let rests = p.status == plans::Status::Live && p.planner == word && matches!(word.as_str(), "idle" | "done") && !p.waits_for_word() && !queued;
                // (Since it stands so, or since the last word it got: that may wait in its queue still.)
                let long = |ms: u64| rests && now().saturating_sub(p.stands_ms.max(p.word_ms)) >= ms;
                (long(RESTS_MS), long(MAKES_ROOM_MS) && p.open_findings().next().is_none(), p.status == plans::Status::Live && word != "gone" && rules::hangs(p, now()))
            })
        };
        let rested = rested || (done && self.crowded());
        let word = if rested || hangs {
            eprintln!("[plans] {id}: its planner ({address}) {}: ended", if hangs { "had a finding for an hour and didn't take it in" } else { "is at rest" });
            (self.world.stop)(address);
            "gone".to_string()
        } else {
            word
        };
        let mut b = lock(&self.book);
        // (Another planner's by now: that one is looked at next time.)
        if b.get(id).is_none_or(|p| p.address.as_deref() != Some(address)) {
            return;
        }
        if b.seen(id, &word, now()) {
            if hangs {
                let _ = b.failed(id, "it had them for an hour and didn't take them in", now());
            }
            self.save(&b);
            self.publish(&b);
            if word == "gone" {
                eprintln!("[plans] {id}: the planner ({address}) is gone");
            }
        }
    }

    /// A `plan` request (see `Request::Plan`).
    pub fn request(&self, req: &Request) -> Response {
        let Request::Plan { action, id, form, ticket, draft, text, url, who, launched, prs, body } = req else { return Response::err("not a plan request") };
        let id = id.trim();
        let id = (!id.is_empty()).then_some(id);
        let done = |r: Result<Value>| match r {
            Ok(v) => Response { ok: true, error: None, state: Some(v) },
            Err(e) => Response::err(format!("{e:#}")),
        };
        let view = |r: Result<Plan>| done(r.map(|p| p.view()));
        match action.as_str() {
            "new" => {
                let account = body.as_ref().and_then(|b| b["account"].as_str()).unwrap_or("").to_string();
                view(Form::parse(form).and_then(|f| self.new_plan(f, ticket, draft.clone().unwrap_or_default(), &account)))
            }
            "say" => view(self.pick_id(id).and_then(|id| {
                let who = if who.trim().is_empty() { Ok(Who::User) } else { Who::parse(who) };
                who.and_then(|w| self.say(&id, w, text))
            })),
            "draft" => view(self.pick_id(id).and_then(|id| self.revise(&id, draft.clone().unwrap_or_default()))),
            "prs" => view(self.pick_id(id).and_then(|id| self.predict(&id, prs.clone().unwrap_or_default()))),
            "published" => {
                let r = self.pick_id(id).and_then(|id| self.change(|b| b.published(&id, url, now())));
                if let Ok(p) = &r {
                    self.criticise(&p.id);
                }
                view(r)
            }
            "keep" => done(self.pick_id(id).and_then(|id| {
                let findings: Vec<String> = body.as_ref().and_then(|b| b["findings"].as_array()).into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
                let r = self.change(|b| b.keep(&id, text, &findings, now()).map(|_| b.get(&id).cloned().unwrap_or_default()))?;
                Ok(json!({ "plan": id, "revision": r.revisions.last(), "version": r.version }))
            })),
            "pause" | "go" => view(self.pick_id(id).and_then(|id| self.change(|b| b.pause(&id, action == "pause", now())))),
            "failed" => view(self.pick_id(id).and_then(|id| self.change(|b| b.failed(&id, text, now())))),
            "close" => view(self.pick_id(id).and_then(|id| self.close(&id, launched.as_deref()))),
            "stages" => done(self.pick_id(id).and_then(|id| self.structure(&id, body.clone().unwrap_or_default())).map(|p| self.view_of(&p))),
            "answer" => {
                let b = body.clone().unwrap_or_default();
                let by = if b["by"].as_str().is_some_and(|w| w.trim().eq_ignore_ascii_case("tower")) { "tower" } else { "you" };
                done(self.pick_id(id).and_then(|id| self.answer(&id, b["question"].as_str().unwrap_or(""), b["answer"].as_str().unwrap_or(""), by)))
            }
            "ask" => {
                let q = body.as_ref().and_then(|b| b["question"].as_str()).unwrap_or("").to_string();
                done(self.pick_id(id).and_then(|id| self.ask_user(&id, &q, "the tower's brain says it is the user's")))
            }
            "check" => {
                let b = body.clone().unwrap_or_default();
                let w = |k: &str| b[k].as_str().unwrap_or("").to_string();
                done(self.pick_id(id).and_then(|id| self.check(&id, &w("stage"), &w("check"), &w("status"), &w("evidence"), &w("by"))))
            }
            "finding" => {
                let b = body.clone().unwrap_or_default();
                let w = |k: &str| b[k].as_str().unwrap_or("").to_string();
                done(self.pick_id(id).and_then(|id| self.found(&id, &w("kind"), &w("text"), &w("stage"), &w("assumption"), &w("session"))))
            }
            "assume" => {
                let b = body.clone().unwrap_or_default();
                let w = |k: &str| b[k].as_str().unwrap_or("").to_string();
                let holds = match w("status").to_lowercase().as_str() {
                    "holds" | "hold" | "ok" | "true" => Ok(true),
                    "broken" | "wrong" | "false" => Ok(false),
                    other => Err(anyhow::anyhow!("an assumption holds or is broken, not {other:?}")),
                };
                done(holds.and_then(|holds| self.pick_id(id).and_then(|id| self.assume(&id, &w("assumption"), holds, &w("evidence"), &w("session")))))
            }
            "revise" => {
                let b = body.clone().unwrap_or_default();
                let findings: Vec<String> = b["findings"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
                let by = if who.trim().is_empty() { "planner" } else { who.as_str() };
                done(self.pick_id(id).and_then(|id| self.revise_structure(&id, &b["structure"], text, &findings, by)))
            }
            "show" | "" => done(lock(&self.book).pick(id).map(|p| self.view_of(p))),
            "list" => done(Ok(json!({ "plans": lock(&self.book).plans.iter().rev().map(|p| self.view_of(p)).collect::<Vec<_>>() }))),
            other => Response::err(format!("plan is new, say, draft, prs, stages, answer, ask, check, finding, assume, revise, keep, pause, go, published, failed, show, close or list, not {other:?}")),
        }
    }

    /// `id`, or the open plan's.
    fn pick_id(&self, id: Option<&str>) -> Result<String> {
        Ok(lock(&self.book).pick(id)?.id.clone())
    }

    /// A new plan: the open one is closed, the new one's planner started.
    fn new_plan(&self, form: Form, ticket: &str, draft: Value, account: &str) -> Result<Plan> {
        plans::check_draft(&draft)?;
        if ticket.trim().is_empty() {
            bail!("the plan has no ticket");
        }
        let (plan, ended) = {
            let mut b = lock(&self.book);
            let (mut plan, ended) = b.add(form, ticket, draft, |id| plans::plans_dir().join(id), now());
            if !account.trim().is_empty() {
                plan.account = account.trim().to_string();
                if let Some(p) = b.plans.iter_mut().find(|p| p.id == plan.id) {
                    p.account = plan.account.clone();
                }
            }
            self.save(&b);
            self.publish(&b);
            (plan, ended)
        };
        eprintln!("[plans] {} ({}) for \"{}\"", plan.id, plan.form.word(), plan.draft["space"].as_str().unwrap_or(""));
        let me = self.clone();
        let p = plan.clone();
        thread::spawn(move || me.start_planner(&p, &ended));
        Ok(plan)
    }

    /// Starts `p`'s planner, once those of the plans it `ended` are gone.
    fn start_planner(&self, p: &Plan, ended: &[Plan]) {
        let _hands = lock(&self.hands);
        for e in ended {
            if let Some(a) = &e.address {
                brain::stop(a);
            }
        }
        // A planner of this plan left from before (finished, or of a run that stopped) has the new one's name.
        // (Never what the user runs in the shell that was left there.)
        let name = plans::planner_name(&p.id);
        let users = (self.world.users)(&name);
        if users.is_none() {
            (self.world.stop)(&name);
        }
        let live = p.status == plans::Status::Live;
        let started = match users {
            Some(program) => Err(anyhow::anyhow!("{program} runs in its terminal, {name}: close it there first")),
            None => (self.world.start)(p),
        };
        match started {
            Ok(address) => {
                eprintln!("[plans] {}: the planner runs ({address})", p.id);
                let started = self.change(|b| {
                    let given: Vec<String> = p.open_findings().map(|f| f.id.clone()).collect();
                    // (Its first task lists them.)
                    if live && !given.is_empty() {
                        b.given(&p.id, &given, now());
                    }
                    b.started(&p.id, &address, now())
                });
                if started.is_err() {
                    // Closed while it started: it goes again.
                    (self.world.stop)(&address);
                    return;
                }
                if cfg!(test) {
                    return;
                }
                // A tab of its own in Herdr: the user watches it, and may type to it.
                match show_planner(p, &address) {
                    Ok(Some(t)) => eprintln!("[plans] {}: the planner's tab \"{}\" is in {}", p.id, t.name, t.space_name),
                    Ok(None) => eprintln!("[plans] {}: Herdr's window isn't open: the planner runs without a tab", p.id),
                    Err(e) => eprintln!("[plans] {}: the planner runs without a tab: {e:#}", p.id),
                }
                brain::settle(&address);
            }
            Err(e) => {
                eprintln!("[plans] {}: the planner didn't start: {e:#}", p.id);
                // (A live plan stays live: its next planner is tried later.)
                let _ = self.change(|b| if live { b.not_started(&p.id, &format!("it didn't start: {e:#}"), now()) } else { b.failed(&p.id, &format!("the planner didn't start: {e:#}"), now()) });
            }
        }
    }

    /// A line of the chat. The user's goes to the planner (queued until its turn is over).
    fn say(&self, id: &str, who: Who, text: &str) -> Result<Plan> {
        if who == Who::User {
            let p = lock(&self.book).get(id).cloned().ok_or_else(|| anyhow::anyhow!("no plan {id}"))?;
            if !p.is_open() {
                bail!("plan {id} is closed");
            }
            let Some(address) = p.address.clone() else {
                bail!("the planner isn't running{}: Plan again", if p.planner == "starting" { " yet" } else { "" });
            };
            if text.trim().is_empty() {
                bail!("nothing to say");
            }
            let prompt = plans::chat_prompt(&p, text, &config::tower_bin().display().to_string());
            self.sendq.add_note(&address, &prompt).map_err(|e| anyhow::anyhow!("couldn't reach the planner: {e:#}"))?;
        }
        self.change(|b| b.say(id, who, text, now()))
    }

    /// The planner's revised draft: kept, and in its folder too.
    fn revise(&self, id: &str, draft: Value) -> Result<Plan> {
        let p = self.change(|b| b.set_draft(id, draft, now()))?;
        let _ = crate::save::whole(PathBuf::from(&p.dir).join("draft.json"), serde_json::to_string_pretty(&p.draft).unwrap_or_default());
        Ok(p)
    }

    /// The PRs the planner predicts: checked against the plan's draft, scored, kept.
    fn predict(&self, id: &str, v: Value) -> Result<Plan> {
        let repos = {
            let b = lock(&self.book);
            plans::repos_of(&b.get(id).ok_or_else(|| anyhow::anyhow!("no plan {id}"))?.draft)
        };
        let prs = crate::prscore::check(&v, &repos)?;
        let p = self.change(|b| b.set_prs(id, prs, now()))?;
        eprintln!("[plans] {id}: {} PR(s) predicted, {} needing review", p.prs.len(), p.prs.iter().filter(|x| x.score.needs_review).count());
        // The PRs already open take the checks as they are now (not the plan's own lock: the store calls in here).
        self.give_checks(&p);
        // And a PR found before this revision predicted it takes its prediction.
        self.late_link(&p);
        Ok(p)
    }

    /// The planner's stages, assumptions and questions: kept, and each new
    /// open question routed (`route`).
    fn structure(&self, id: &str, v: Value) -> Result<Plan> {
        let p = self.change(|b| b.set_structure(id, &v, now()))?;
        let _ = crate::save::whole(PathBuf::from(&p.dir).join("stages.json"), serde_json::to_string_pretty(&v).unwrap_or_default());
        eprintln!("[plans] {id}: {} stage(s), {} assumption(s), {} question(s) ({} open)", p.stages.len(), p.assumptions.len(), p.questions.len(), p.open_questions().len());
        // With a critic, a draft's questions wait for its read (the user sees the plan once, with only the real questions).
        if self.critic.is_none() || p.critic.over() || p.status == plans::Status::Live {
            self.route(id);
        } else if p.url.is_some() {
            self.criticise(id);
        }
        Ok(lock(&self.book).get(id).cloned().unwrap_or(p))
    }

    /// Each question just written goes where it is answered: the user's
    /// queue when the planner says it is theirs, or the tower's rules do
    /// (`questions::must_escalate`: secrets, deploys, deletes, prod data,
    /// money); else the brain, which answers what is routine (the 90/10
    /// rule) and hands on the rest, and the user gets it when the brain
    /// says nothing in time.
    pub fn route(&self, id: &str) {
        let routed = self.route_each(id);
        // The planner hears where each of its new questions went, so it never reads an older "none open" as now.
        if routed.is_empty() || cfg!(test) {
            return;
        }
        let Some((address, open)) = lock(&self.book).get(id).and_then(|p| Some((p.address.clone()?, p.open_questions().len()))) else { return };
        let note = format!("[plan {id}] Your questions went out: {}. {open} question{} open now; you'll be told each answer.", routed.join("; "), if open == 1 { " is" } else { "s are" });
        let _ = self.sendq.add_note(&address, &note);
    }

    /// Routes each question just written (see `route`): where each went, in words.
    fn route_each(&self, id: &str) -> Vec<String> {
        let mut routed = vec![];
        let (fresh, space) = {
            let b = lock(&self.book);
            let Some(p) = b.get(id) else { return routed };
            (p.questions.iter().filter(|q| q.status == plans::Q_OPEN).cloned().collect::<Vec<_>>(), p.draft["space"].as_str().unwrap_or("").to_string())
        };
        for q in fresh {
            let rule = crate::questions::must_escalate(&q.as_set(id));
            if q.theirs || rule.is_some() || self.brain.is_none() {
                let why = if q.theirs { "the planner says it is yours".to_string() } else { rule.map(|r| format!("the tower's rule: {r}")).unwrap_or_else(|| "no brain to weigh it".into()) };
                match self.ask_user(id, &q.id, &why) {
                    Ok(_) => routed.push(format!("{} to the user's queue", q.id)),
                    Err(e) => eprintln!("[plans] {id} {}: couldn't ask the user: {e:#}", q.id),
                }
                continue;
            }
            if self.change(|b| b.question_at(id, &q.id, plans::Q_WITH_TOWER, None, now()).map(|_| b.get(id).cloned().unwrap_or_default())).is_err() {
                continue;
            }
            let note = plans::question_note(id, &space, &q, &config::tower_bin().display().to_string());
            if let Some(brain) = &self.brain {
                let (brain, note) = (brain.clone(), note.clone());
                thread::spawn(move || brain(&note));
            }
            eprintln!("[plans] {id} {}: with the brain: {}", q.id, q.text);
            routed.push(format!("{} to the tower's brain (the user's queue if it isn't routine)", q.id));
            // No word in time: the user's.
            let (me, id, qid, wait) = (self.clone(), id.to_string(), q.id.clone(), self.brain_ms);
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(wait));
                let still = lock(&me.book).get(&id).and_then(|p| p.questions.iter().find(|x| x.id == qid).map(|x| x.status == plans::Q_WITH_TOWER)).unwrap_or(false);
                if still && let Err(e) = me.ask_user(&id, &qid, "no word from the tower's brain in time") {
                    eprintln!("[plans] {id} {qid}: couldn't ask the user: {e:#}");
                }
            });
        }
        routed
    }

    /// A question goes to the user's queue as a card (why: what sent it there).
    pub fn ask_user(&self, id: &str, q: &str, why: &str) -> Result<Value> {
        let (x, space) = {
            let b = lock(&self.book);
            let p = b.get(id).ok_or_else(|| anyhow::anyhow!("no plan {id}"))?;
            let x = p.questions.iter().find(|x| x.id.eq_ignore_ascii_case(q.trim())).cloned().ok_or_else(|| anyhow::anyhow!("plan {id} has no question {q:?}"))?;
            (x, p.draft["space"].as_str().map(String::from))
        };
        if !x.is_open() {
            bail!("{} of plan {id} is answered already: {}", x.id, x.answer);
        }
        let Some(decisions) = &self.decisions else { bail!("the tower has no queue to ask in") };
        let ask = plans::card_of(id, space.as_deref(), &x);
        let (card, told) = decisions.plan_question(ask);
        self.change(|b| b.question_at(id, &x.id, plans::Q_ASKED, Some(&card), now()).map(|_| b.get(id).cloned().unwrap_or_default()))?;
        eprintln!("[plans] {id} {}: asked the user ({card}): {why}", x.id);
        Ok(json!({ "plan": id, "question": x.id, "card": card, "told": told, "why": why }))
    }

    /// A question answered (`by`: `you` or `tower`): written into the
    /// plan, its card closed, and the planner told to put it in the plan
    /// and its artifact.
    pub fn answer(&self, id: &str, q: &str, answer: &str, by: &str) -> Result<Value> {
        let x = self.change(|b| b.answer(id, q, answer, by, now()).map(|_| b.get(id).cloned().unwrap_or_default()))?;
        let qx = x.questions.iter().find(|y| y.id.eq_ignore_ascii_case(q.trim())).cloned().unwrap_or_default();
        if let Some(d) = &self.decisions {
            d.plan_answered(id, &qx.id, &qx.answer);
        }
        eprintln!("[plans] {id} {}: answered by {by}: {}", qx.id, qx.answer);
        if let Some(address) = x.address.clone().filter(|_| x.is_open() && !cfg!(test)) {
            let note = plans::answered_note(&x, &qx, &config::tower_bin().display().to_string());
            if let Err(e) = self.sendq.add_note(&address, &note) {
                eprintln!("[plans] {id}: couldn't tell the planner: {e:#}");
            }
        }
        Ok(json!({ "plan": id, "question": qx.id, "answer": qx.answer, "by": qx.by, "open_questions": x.open_questions().len() }))
    }

    /// A finding on a plan: kept, and told to whoever revises the plan.
    fn found(&self, id: &str, kind: &str, text: &str, stage: &str, assumption: &str, session: &str) -> Result<Value> {
        let mut f = None;
        let p = self.change(|b| {
            f = Some(b.finding(id, kind, text, stage, assumption, session, now())?);
            Ok(b.get(id).cloned().unwrap_or_default())
        })?;
        let f = f.expect("set above");
        eprintln!("[plans] {id} {}: {} ({})", f.id, f.text, f.kind);
        let to = self.tell_reviser(&p, &f);
        Ok(json!({ "plan": id, "finding": f, "told": to, "version": p.version }))
    }

    /// An assumption checked; a broken one is a finding, told as one.
    fn assume(&self, id: &str, a: &str, holds: bool, evidence: &str, session: &str) -> Result<Value> {
        let mut out = None;
        let p = self.change(|b| {
            out = Some(b.assume(id, a, holds, evidence, session, now())?);
            Ok(b.get(id).cloned().unwrap_or_default())
        })?;
        let (x, f) = out.expect("set above");
        let told = f.as_ref().map(|f| self.tell_reviser(&p, f));
        Ok(json!({ "plan": id, "assumption": x, "finding": f, "told": told }))
    }

    /// Who revises the plan for a finding: its planner when it runs; else a
    /// planner started for it, when one may be (`plan_findings::waits`).
    /// Else it waits for the user's next request (`waiting`). An urgent one
    /// goes to the brain as well, at once.
    fn tell_reviser(&self, p: &Plan, f: &plans::Finding) -> String {
        // The plan as it is now, with the finding in it (a planner started for it reads its findings from it).
        let fresh = lock(&self.book).get(&p.id).cloned();
        let p = fresh.as_ref().unwrap_or(p);
        let planner = if self.give(p, f) {
            Some("the planner")
        } else {
            match self.start_for(&p.id) {
                Ok(()) => Some("a planner started for it"),
                Err(Not { why, turn }) => {
                    eprintln!("[plans] {} {}: {} ({why})", p.id, f.id, if turn { "its planner comes later" } else { "no planner now" });
                    turn.then_some("a planner, when it is its turn")
                }
            }
        };
        match (planner, self.urgent_now(&p.id)) {
            (Some(who), true) => format!("{who}, and the brain"),
            (Some(who), false) => who.into(),
            (None, true) => "the brain".into(),
            (None, false) if self.brain.is_none() => "nobody".into(),
            (None, false) => "the user, with their next request".into(),
        }
    }

    /// The urgent findings of plan `id` the tower hasn't heard of go to the
    /// brain, whoever has them beside it, also one a revision took in by
    /// now. Each is told once it is taken (the brain may stand at a question
    /// of its own): until then the look every minute tries again. A muted
    /// space's stays untold to the user: they find it there. Whether any goes.
    fn urgent_now(&self, id: &str) -> bool {
        let Some(brain) = self.brain.clone() else { return false };
        // Chosen and claimed under one lock: two threads never say the same one.
        let list: Vec<(plans::Finding, &str)> = {
            let mut saying = lock(&self.saying);
            let b = lock(&self.book);
            let Some(p) = b.get(id) else { return false };
            let due = |f: &&plans::Finding| f.at_ms >= b.collects_ms && f.urgent_ms.is_none() && f.told_ms.is_none() && !saying.contains(&format!("{id}/{}", f.id));
            let list: Vec<_> = p.findings.iter().filter(due).filter_map(|f| Some((f.clone(), rules::urgent(&f.text)?))).collect();
            saying.extend(list.iter().map(|(f, _)| format!("{id}/{}", f.id)));
            list
        };
        if list.is_empty() {
            return false;
        }
        let (me, id) = (self.clone(), id.to_string());
        thread::spawn(move || {
            for (f, why) in list {
                me.say_urgent(&id, &f.id, why, &brain);
                lock(&me.saying).remove(&format!("{id}/{}", f.id));
            }
        });
        true
    }

    /// One urgent finding to the brain, and kept as told when it took it.
    fn say_urgent(&self, id: &str, f: &str, why: &str, brain: &BrainNote) {
        let Some(p) = lock(&self.book).get(id).cloned() else { return };
        let Some(f) = p.findings.iter().find(|x| x.id == f) else { return };
        let with = match () {
            _ if f.revision.is_some() => "The plan took it in",
            _ if p.address.is_some() || lock(&self.starting).contains(id) => "Its planner has it too",
            _ => "No planner has it",
        };
        let muted = (self.world.space)(&p).muted;
        eprintln!("[plans] {id} {}: urgent, to the tower", f.id);
        if !brain(&rules::urgent_note(&p, f, why, with, muted)) {
            return;
        }
        let ids = std::slice::from_ref(&f.id);
        let _ = self.change(|b| {
            b.urged(id, ids, now());
            if !muted {
                b.told(id, ids, now());
            }
            Ok(b.get(id).cloned().unwrap_or_default())
        });
    }

    /// Finding `f` to the planner of `p`, when it has one that can be told.
    fn give(&self, p: &Plan, f: &plans::Finding) -> bool {
        let Some(address) = &p.address else { return false };
        match (self.world.tell)(address, &plans::finding_note(p, f, &config::tower_bin().display().to_string())) {
            Ok(()) => {
                let _ = self.change(|b| {
                    b.given(&p.id, std::slice::from_ref(&f.id), now());
                    Ok(b.get(&p.id).cloned().unwrap_or_default())
                });
                true
            }
            Err(e) => {
                eprintln!("[plans] {}: couldn't tell its planner: {e:#}", p.id);
                // Ended, and not seen yet: known now.
                self.look_at(&p.id, address);
                false
            }
        }
    }

    /// Why no planner may be started for plan `id` yet, others being at
    /// it (`starting`: those on their way): they start one at a time, the
    /// next when the one before has taken its findings in, has ended, waits
    /// for the user's word, or had an hour for them; and `AT_ONCE` run at most.
    fn turn(&self, id: &str, starting: &std::collections::BTreeSet<String>) -> Option<String> {
        if let Some(x) = starting.iter().find(|x| *x != id) {
            return Some(format!("the planner of {x} is being started"));
        }
        let b = lock(&self.book);
        let run: Vec<&Plan> = b.plans.iter().filter(|p| p.id != id && runs(p)).collect();
        if let Some(p) = run.iter().find(|p| p.status == plans::Status::Live && !p.waits_for_word() && p.open_findings().any(|f| rules::held(p, f, now()))) {
            return Some(format!("the planner of {} is at work on its findings", p.id));
        }
        (run.len() >= rules::AT_ONCE).then(|| format!("{} other planners run", run.len()))
    }

    /// A planner for the live plan `id`, started for the findings none has.
    fn start_for(&self, id: &str) -> std::result::Result<(), Not> {
        let no = |why: &str| Err(Not { why: why.to_string(), turn: false });
        let Some(p) = lock(&self.book).get(id).cloned() else { return no("no such plan") };
        if p.status != plans::Status::Live {
            return no("it isn't live");
        }
        if p.address.is_some() {
            return no("its planner runs");
        }
        if p.open_findings().next().is_none() {
            return no("no finding is open");
        }
        if lock(&self.starting).contains(id) {
            return Ok(());
        }
        if super::watch::test_daemon() {
            return no("a test tower starts none by itself");
        }
        // (No try of it: the look every minute starts it once there is room.)
        if let Some(why) = crate::disk::hold() {
            return Err(Not { why, turn: true });
        }
        let facts = (self.world.facts)(&p);
        if let Some(why) = rules::waits(&p, &facts, now()) {
            return no(&why);
        }
        {
            // One at a time: whoever puts it in the set starts it.
            let mut starting = lock(&self.starting);
            if starting.contains(id) {
                return Ok(());
            }
            if let Some(why) = self.turn(id, &starting) {
                return Err(Not { why, turn: true });
            }
            starting.insert(id.to_string());
        }
        let p = match self.change(|b| b.trying(id, now())) {
            Ok(p) => p,
            Err(e) => {
                lock(&self.starting).remove(id);
                return no(&format!("{e:#}"));
            }
        };
        eprintln!("[plans] {id}: a planner is started for its findings (try {})", p.tries.n);
        let (me, id) = (self.clone(), id.to_string());
        thread::spawn(move || {
            me.start_planner(&p, &[]);
            lock(&me.starting).remove(&id);
        });
        Ok(())
    }

    /// The live plans with findings no planner has: one is started, for the
    /// first that may have it (an urgent finding's before the others', then
    /// the one that waits longest). A planner that runs and couldn't be told
    /// of one (Herdr didn't answer) is told now. An urgent one the brain
    /// couldn't take goes to it again.
    fn revise_waiting(&self) {
        let ids: Vec<String> = lock(&self.book).plans.iter().map(|p| p.id.clone()).collect();
        for id in ids {
            self.urgent_now(&id);
        }
        self.end_unasked();
        let (none, untold) = {
            let b = lock(&self.book);
            let mut none: Vec<&Plan> = b.plans.iter().filter(|p| p.status == plans::Status::Live && p.address.is_none() && p.open_findings().next().is_some()).collect();
            none.sort_by_key(|p| (!p.open_findings().any(|f| f.at_ms >= b.collects_ms && rules::urgent(&f.text).is_some()), p.open_findings().map(|f| f.at_ms).min()));
            let none: Vec<String> = none.into_iter().map(|p| p.id.clone()).collect();
            let of = |p: &&Plan| -> Vec<(Plan, plans::Finding)> { p.open_findings().filter(|f| f.at_ms >= b.collects_ms && f.planner_ms.is_none()).map(|f| ((*p).clone(), f.clone())).collect() };
            (none, b.plans.iter().filter(|p| p.is_open() && p.address.is_some()).flat_map(|p| of(&p)).collect::<Vec<_>>())
        };
        for id in none {
            let _ = self.start_for(&id);
        }
        for (p, f) in untold {
            self.give(&p, &f);
        }
    }

    /// A live plan's planner at rest that waits for the user's word on a plan
    /// whose space is closed: the card is gone with the space, so the word
    /// never comes, and the planner goes too. (Not when the space is only
    /// archived: its card is still up.)
    fn end_unasked(&self) {
        let rests = |p: &&Plan| p.status == plans::Status::Live && p.waits_for_word() && matches!(p.planner.as_str(), "idle" | "done");
        let list: Vec<(Plan, String)> = lock(&self.book).plans.iter().filter(rests).filter_map(|p| Some((p.clone(), p.address.clone()?))).collect();
        for (p, address) in list {
            let f = (self.world.space)(&p);
            if f.space == Some(crate::missions::State::Closed) && !f.archived {
                eprintln!("[plans] {}: its space is closed, and its planner ({address}) waits for a word: ended", p.id);
                (self.world.stop)(&address);
                self.look_at(&p.id, &address);
            }
        }
    }

    /// What `session` said again of finding `f`: kept there.
    fn fold(&self, id: &str, f: &str, text: &str, session: &str) {
        let done = self.change(|b| {
            b.also(id, f, text, session, now())?;
            Ok(b.get(id).cloned().unwrap_or_default())
        });
        if let Err(e) = done {
            eprintln!("[plans] {id}: what {session} said again of {f} isn't kept: {e:#}");
        }
    }

    /// The findings the user wasn't told of and no planner takes, as the
    /// line that goes with their request, and which they are. Asked of the
    /// tower: of every live plan whose space isn't muted. Asked in `space`:
    /// of its plan, muted or not.
    pub fn waiting(&self, space: Option<&str>) -> Option<(String, Waiting)> {
        let (starting, saying) = (lock(&self.starting).clone(), lock(&self.saying).clone());
        let (list, from) = {
            let b = lock(&self.book);
            let from = b.collects_ms;
            // (One on its way takes them. A live plan's that the last run left "starting" isn't.)
            let on_its_way = |p: &Plan| if p.status == plans::Status::Live { starting.contains(&p.id) } else { p.planner == "starting" };
            let of = |p: &&Plan| p.is_open() && !on_its_way(p) && space.is_none_or(|s| space_of(p).eq_ignore_ascii_case(s.trim())) && p.address.is_none() && !rules::untold(p, from, true).is_empty();
            (b.plans.iter().rev().filter(of).cloned().collect::<Vec<_>>(), from)
        };
        let tower = config::tower_bin().display().to_string();
        let (mut lines, mut which) = (vec![], vec![]);
        for p in &list {
            let facts = (self.world.facts)(p);
            // (None: a planner takes them within the minute. Before its launch a plan's planner is the user's to start.)
            // (One whose planner waits for its turn, and has for a while, isn't kept from the user.)
            let long = |p: &Plan| rules::untold(p, from, false).iter().any(|f| now().saturating_sub(f.at_ms) >= rules::TAKES_MS);
            let why = if p.status == plans::Status::Live { rules::waits(p, &facts, now()).or_else(|| self.turn(&p.id, &starting).filter(|_| long(p))) } else { Some("its planner has ended".into()) };
            let Some(why) = why else { continue };
            // (Whether anybody still asks there isn't known: told once it is.)
            if facts.unknown {
                continue;
            }
            // (Nobody asks in a closed space: what is left there is told here, once.)
            let over = matches!(facts.space, None | Some(crate::missions::State::Closed));
            if facts.muted && space.is_none() && !over {
                continue;
            }
            // (An urgent one on its way to the tower this moment comes with that note.)
            let waiting: Vec<&plans::Finding> = rules::untold(p, from, over).into_iter().filter(|f| !saying.contains(&format!("{}/{}", p.id, f.id))).collect();
            if waiting.is_empty() {
                continue;
            }
            lines.push(rules::summary(p, &waiting, &why, &tower));
            which.push((p.id.clone(), waiting.iter().map(|f| f.id.clone()).collect()));
        }
        (!lines.is_empty()).then(|| (lines.join(" "), which))
    }

    /// The user was told of these.
    pub fn told(&self, w: &Waiting) {
        let mut b = lock(&self.book);
        for (id, ids) in w {
            b.told(id, ids, now());
        }
        self.save(&b);
        self.publish(&b);
    }

    /// A revision of a plan's structure: small, applied (and new questions
    /// routed); big, a card in the user's queue with what changes.
    fn revise_structure(&self, id: &str, v: &Value, why: &str, findings: &[String], by: &str) -> Result<Value> {
        let r = self.change(|b| b.revise(id, v, why, findings, by, now()).map(|_| b.get(id).cloned().unwrap_or_default()))?;
        let rev = r.revisions.last().cloned().unwrap_or_default();
        eprintln!("[plans] {id}: revision {} ({}, {}): {}", rev.n, rev.size, rev.status, rev.changes.join("; "));
        if rev.status == "applied" {
            self.route(id);
            return Ok(json!({ "plan": id, "revision": rev, "version": r.version, "said": format!("Applied by itself (a small change): the plan is version {} now. Put it in plan.md and republish with what changed.", r.version) }));
        }
        let Some(decisions) = &self.decisions else { bail!("the tower has no queue to ask in") };
        let (card, _) = decisions.plan_question(plans::revision_card(&r, &rev));
        let _ = self.change(|b| {
            b.revision_card(id, rev.n, &card);
            Ok(b.get(id).cloned().unwrap_or_default())
        });
        Ok(json!({ "plan": id, "revision": rev, "card": card, "version": r.version, "said": "A big change: it is a card in the user's queue, applied only on their yes. You'll be told their word." }))
    }

    /// A plan's card answered by the user: a question (`q1`), or a big
    /// revision (`rev:2`: applied when they chose to apply it).
    pub fn from_card(&self, id: &str, what: &str, answer: &str) -> Result<Value> {
        let Some(n) = what.strip_prefix("rev:").and_then(|n| n.parse::<u32>().ok()) else {
            return self.answer(id, what, answer, "you");
        };
        let Some(apply) = plans::applies(answer) else { bail!("say \"apply it\" or \"keep the plan as it is\" (what else you write goes to the planner)") };
        let p = self.change(|b| b.decide_revision(id, n, apply, now()).map(|_| b.get(id).cloned().unwrap_or_default()))?;
        eprintln!("[plans] {id}: revision {n} {}", if apply { "applied by the user" } else { "kept out by the user" });
        if apply {
            self.route(id);
        }
        if let Some(address) = p.address.clone().filter(|_| !cfg!(test)) {
            let note = plans::revision_note(id, n, apply, p.version, answer);
            let _ = self.sendq.add_note(&address, &note);
        }
        Ok(json!({ "plan": id, "revision": n, "applied": apply, "version": p.version }))
    }

    /// A stage's check reported.
    fn check(&self, id: &str, stage: &str, check: &str, status: &str, evidence: &str, by: &str) -> Result<Value> {
        let mut c = None;
        let p = self.change(|b| {
            c = Some(b.check(id, stage, check, status, evidence, by, now())?);
            Ok(b.get(id).cloned().unwrap_or_default())
        })?;
        let v = self.view_of(&p);
        let st = v["stages"].as_array().into_iter().flatten().find(|s| s["id"].as_str().is_some_and(|x| x.eq_ignore_ascii_case(stage.trim()))).cloned().unwrap_or_default();
        Ok(json!({ "plan": id, "stage": st["id"], "state": st["state"], "check": c, "progress": v["progress"] }))
    }

    /// The prediction a PR just found is, in the plan its space was
    /// launched with: (the plan's id, the prediction), marked as opened.
    /// `files`: what it changes at its head (empty: GitHub couldn't say).
    pub fn match_pr(&self, pr: &crate::prs::Pr, files: &[String]) -> Option<(String, crate::prscore::Predicted)> {
        let mut b = lock(&self.book);
        let found = b.match_pr(pr.space.as_deref().unwrap_or(""), &pr.repo, &pr.base, &pr.title, files, &pr.key(), now())?;
        self.save(&b);
        self.publish(&b);
        Some(found)
    }

    /// `tower plan remap`: the plan's predicted PR `n` is the real PR `key`
    /// (`plans::Book::remap_pr`). The prediction, and the PR it had before.
    /// `free_only`: a prediction another PR has already is refused (a session's `--predicted`).
    pub fn remap(&self, id: &str, n: u32, key: &str, free_only: bool) -> Result<(crate::prscore::Predicted, Option<String>)> {
        let mut b = lock(&self.book);
        let r = b.remap_pr(id, n, key, free_only, now())?;
        self.save(&b);
        self.publish(&b);
        Ok(r)
    }

    /// `tower plan remap <id> <n> none`: the prediction lets its PR go (`plans::Book::unmap_pr`).
    pub fn unmap(&self, id: &str, n: u32) -> Result<Option<String>> {
        let mut b = lock(&self.book);
        let r = b.unmap_pr(id, n, now())?;
        self.save(&b);
        self.publish(&b);
        Ok(r)
    }

    /// Closed, and its planner ended.
    fn close(&self, id: &str, launched: Option<&str>) -> Result<Plan> {
        let p = self.change(|b| b.close(id, launched, now()))?;
        eprintln!("[plans] {id} closed{}", launched.map(|s| format!(": launched as {s}")).unwrap_or_default());
        // Closed for good: its cards still in the queue are over.
        if p.status == plans::Status::Closed
            && let Some(d) = &self.decisions
        {
            let n = d.plan_over(id);
            if n > 0 {
                eprintln!("[plans] {id}: {n} card(s) of it out of the queue");
            }
        }
        // (A test never ends a terminal: Herdr's are the user's.)
        if cfg!(test) {
            return Ok(p);
        }
        let me = self.clone();
        let (address, id) = (p.address.clone(), p.id.clone());
        thread::spawn(move || {
            let _hands = lock(&me.hands);
            if let Some(a) = address {
                brain::stop(&a);
            }
            // One still called so, of this plan (it started meanwhile), or of an older tower's.
            brain::stop(&plans::planner_name(&id));
            if hc::get(plans::PLANNER).is_some_and(|t| t["labels"][plans::LABEL_PLAN].as_str() == Some(id.as_str())) {
                brain::stop(plans::PLANNER);
            }
        });
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::state::State;

    fn draft() -> Value {
        json!({ "space": "msg-translation", "goal": "Translate support messages", "sessions": [{ "repo": "/w/eyz/eyz-customer-support", "why": "the inbox" }] })
    }

    fn ask(action: &str, id: &str) -> Request {
        Request::Plan { action: action.into(), id: id.into(), form: String::new(), ticket: String::new(), draft: None, text: String::new(), url: String::new(), who: String::new(), launched: None, prs: None, body: None }
    }

    /// A world of its own for the plans: what it says and what was done in it.
    #[derive(Default)]
    struct Fake {
        facts: Mutex<Facts>,
        /// Starting a planner fails, with this.
        fails: Mutex<Option<String>>,
        /// How long `back` waits for a planner, in ms.
        waits_ms: Mutex<u64>,
        started: Mutex<Vec<String>>,
        stopped: Mutex<Vec<String>>,
        told: Mutex<Vec<(String, String)>>,
        /// The planners started again where a shell was left.
        back: Mutex<Vec<String>>,
        /// One started again there begins anew: its conversation is gone.
        anew: Mutex<bool>,
        /// The terminals something waits for in the queue.
        queued: Mutex<Vec<String>>,
        /// How each terminal stands (none: it is gone; `shell`: Herdr kept only that; `runs x`: the user's).
        stands: Mutex<std::collections::BTreeMap<String, String>>,
        /// The terminals whose screen was read for the card.
        read: Mutex<Vec<String>>,
    }

    impl Fake {
        fn world(self: &Arc<Self>) -> World {
            let (k, q, a, b, c, d, e, s, f, u) = (self.clone(), self.clone(), self.clone(), self.clone(), self.clone(), self.clone(), self.clone(), self.clone(), self.clone(), self.clone());
            World {
                facts: Arc::new(move |_| lock(&a.facts).clone()),
                space: Arc::new(move |_| Facts { account: None, used: 0.0, out: false, ..lock(&s.facts).clone() }),
                start: Arc::new(move |p| {
                    lock(&b.started).push(p.id.clone());
                    if let Some(why) = lock(&b.fails).clone() {
                        bail!("{why}");
                    }
                    let address = format!("planner-of-{}", p.id);
                    lock(&b.stands).insert(address.clone(), "working".into());
                    Ok(address)
                }),
                look: Arc::new(move |t| match lock(&c.stands).get(t) {
                    Some(w) if w == "shell" || w.starts_with("runs ") => {
                        let (fg, pid) = w.strip_prefix("runs ").map_or((vec!["/bin/zsh", "-l"], 7), |p| (vec![p], 8));
                        hc::Lookup::Found(json!({ "address": t, "state": "live", "pid": 7, "argv": ["/bin/zsh", "-l"], "foreground": { "argv": fg, "pid": pid }, "status": null }))
                    }
                    Some(w) => hc::Lookup::Found(json!({ "address": t, "state": "live", "status": { "app": "claude-code", "state": w } })),
                    None => hc::Lookup::Gone,
                }),
                stop: Arc::new(move |t| {
                    if lock(&d.stands).remove(t).is_some() {
                        lock(&d.stopped).push(t.to_string());
                    }
                }),
                tell: Arc::new(move |t, note| {
                    if !lock(&e.stands).contains_key(t) {
                        bail!("no session {t}");
                    }
                    lock(&e.told).push((t.to_string(), note.to_string()));
                    Ok(())
                }),
                back: Arc::new(move |p, t| {
                    lock(&f.back).push(format!("{} in {t}", p.id));
                    thread::sleep(Duration::from_millis(*lock(&f.waits_ms)));
                    if let Some(why) = lock(&f.fails).clone() {
                        if why.contains("is busy") {
                            return Err(brain::start::NotYet::new(why).into());
                        }
                        if why.contains(" runs in ") {
                            return Err(brain::start::Theirs(why).into());
                        }
                        bail!("{why}");
                    }
                    lock(&f.stands).insert(t.to_string(), "idle".into());
                    Ok(!*lock(&f.anew))
                }),
                waits: Arc::new(move |t| lock(&q.queued).iter().any(|x| x == t)),
                users: Arc::new(move |t| lock(&u.stands).get(t).and_then(|w| w.strip_prefix("runs ")).map(String::from)),
                stuck: Arc::new(move |t| {
                    lock(&k.read).push(t.to_string());
                    "it asks something".into()
                }),
            }
        }

        fn started(&self) -> Vec<String> {
            lock(&self.started).clone()
        }
    }

    /// Live plans `p1`, `p2`, … launched as these spaces, in a fake world
    /// whose spaces are open; and what the brain hears.
    fn live_plans(name: &str, spaces: &[&str]) -> (Plans, Arc<Fake>, Arc<Mutex<Vec<String>>>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("tower-plans-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shared = Shared::new(State::new("off", "test", "test"));
        let notes: Arc<Mutex<Vec<String>>> = Arc::default();
        let heard = notes.clone();
        let brain: BrainNote = Arc::new(move |t: &str| {
            heard.lock().unwrap().push(t.to_string());
            true
        });
        let fake = Arc::new(Fake::default());
        *lock(&fake.facts) = Facts { space: Some(crate::missions::State::Open), account: Some("work".into()), used: 20.0, ..Default::default() };
        let plans = Plans::at(dir.join("plans.json"), shared.clone(), SendQueue::open()).wired(super::super::decisions::Decisions::new(shared), Arc::new(|_: &str| None), brain).in_world(fake.world());
        let v = plain_structure();
        for (i, space) in spaces.iter().enumerate() {
            let id = format!("p{}", i + 1);
            plans
                .change(|b| {
                    b.add(Form::Page, "A ticket", draft(), |id| dir.join(id), 5);
                    b.set_structure(&id, &v, 5)?;
                    b.close(&id, Some(space), 5)
                })
                .unwrap();
        }
        (plans, fake, notes, dir)
    }

    /// The stages with no pull request and no question of theirs.
    fn plain_structure() -> Value {
        let mut v = structure_of();
        v["questions"] = json!([]);
        for s in v["stages"].as_array_mut().unwrap() {
            s.as_object_mut().unwrap().remove("prs");
        }
        v
    }

    /// The Mac restarted, and Herdr kept only a shell in each planner's terminal.
    #[test]
    fn a_planner_whose_terminal_is_only_a_shell_is_started_again_there() {
        let (plans, fake, _, dir) = live_plans("shells", &["Shop", "Docs"]);
        let draft_id = plans.change(|b| Ok(b.add(Form::Page, "Another", draft(), |id| dir.join(id), 5).0)).unwrap().id;
        let at = |id: &str| format!("planner-of-{id}");
        for id in ["p1", "p2", &draft_id] {
            plans.change(|b| b.started(id, &at(id), 6)).unwrap();
            lock(&plans.book).seen(id, "idle", 7);
            lock(&fake.stands).insert(at(id), "shell".into());
        }
        // The first has a finding it didn't take in; the second has nothing to do; the third is a draft of the user's.
        plans.change(|b| b.finding("p1", "other", "the export has no limit", "", "", "t5", 8).map(|_| b.get("p1").cloned().unwrap())).unwrap();
        let word = |id: &str| lock(&plans.book).get(id).map(|p| (p.planner.clone(), p.address.is_some())).unwrap();
        for id in ["p1", "p2", &draft_id] {
            plans.look_at(id, &at(id));
        }
        assert_eq!(*lock(&fake.back), [format!("p1 in {}", at("p1")), format!("{draft_id} in {}", at(&draft_id))]);
        assert!(lock(&fake.stopped).is_empty() && fake.started().is_empty(), "in its own terminal, and none beside it");
        assert_eq!(word("p1"), ("starting".into(), true));
        assert_eq!(word("p2"), ("gone".into(), false), "as one that rested");
        plans.look_at("p1", &at("p1"));
        assert_eq!((word("p1"), lock(&fake.back).len()), (("idle".into(), true), 2), "it runs, and isn't started twice");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_planner_that_does_not_start_again_is_tried_with_pauses() {
        let (plans, fake, _, dir) = live_plans("shell-fails", &["Shop"]);
        plans.change(|b| b.started("p1", "tw-pl", 6)).unwrap();
        plans.change(|b| b.finding("p1", "other", "the export has no limit", "", "", "t5", 8).map(|_| b.get("p1").cloned().unwrap())).unwrap();
        lock(&fake.stands).insert("tw-pl".into(), "shell".into());
        *lock(&fake.fails) = Some("no program".into());
        for _ in 0..3 {
            plans.look_at("p1", "tw-pl");
        }
        assert_eq!(lock(&fake.back).len(), 1, "not at every look");
        lock(&plans.back).get_mut("p1").unwrap().next_ms = 0;
        plans.look_at("p1", "tw-pl");
        assert_eq!((lock(&fake.back).len(), lock(&plans.back)["p1"].failed), (2, 2));
        assert_eq!(lock(&plans.book).get("p1").unwrap().address.as_deref(), Some("tw-pl"), "not given up");
        plans.look(true);
        assert!(lock(&plans.back).contains_key("p1"));
        // The plan is over: its planner isn't missed any more, and no card says so.
        plans.change(|b| b.close("p1", None, 9)).unwrap();
        plans.look(true);
        assert!(lock(&plans.back).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The user answered every question of a live plan, and the Mac restarted before its planner had the answers:
    /// nothing else is open there, and still they are for it.
    #[test]
    fn a_planner_with_answers_in_its_queue_comes_back_for_them() {
        let (plans, fake, notes, dir) = live_plans("queued", &["Shop"]);
        plans.change(|b| b.started("p1", "tw-pl", 6)).unwrap();
        let stands = |w: &str| drop(lock(&fake.stands).insert("tw-pl".into(), w.into()));
        lock(&plans.book).seen("p1", "idle", 7);
        assert!(!plan_of(&plans, "p1").waits_for_word() && plan_of(&plans, "p1").open_findings().next().is_none());
        *lock(&fake.queued) = vec!["tw-pl".into()];
        stands("shell");
        plans.look_at("p1", "tw-pl");
        assert_eq!((lock(&fake.back).len(), plan_of(&plans, "p1").address.as_deref()), (1, Some("tw-pl")));
        assert!(notes.lock().unwrap().is_empty(), "it goes on in its own conversation: nothing to say");
        // An answer just given is in the plan a moment before it is in the queue.
        let (just, _, _, other) = live_plans("just-answered", &["Shop"]);
        just.change(|b| b.started("p1", "tw-pl", 6)).unwrap();
        lock(&just.book).plans[0].word_ms = now();
        assert!(just.comes_back("p1", "tw-pl"));
        lock(&just.book).plans[0].word_ms = now() - plans::WORD_COMES_MS;
        assert!(!just.comes_back("p1", "tw-pl"));
        let _ = std::fs::remove_dir_all(other);
        // At rest for hours, it isn't ended as long as they wait; then it is.
        plans.look_at("p1", "tw-pl");
        later(&plans, 10 * RESTS_MS);
        plans.look_at("p1", "tw-pl");
        assert!(lock(&fake.stopped).is_empty());
        lock(&fake.queued).clear();
        plans.look_at("p1", "tw-pl");
        assert_eq!(*lock(&fake.stopped), ["tw-pl"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_planner_that_begins_anew_is_told_of_once_and_has_its_findings() {
        let (plans, fake, notes, dir) = live_plans("anew", &["Shop"]);
        plans.change(|b| b.started("p1", "tw-pl", 6)).unwrap();
        plans.change(|b| b.finding("p1", "other", "the export has no limit", "", "", "t5", 8).map(|_| b.get("p1").cloned().unwrap())).unwrap();
        lock(&fake.stands).insert("tw-pl".into(), "shell".into());
        *lock(&fake.anew) = true;
        for _ in 0..3 {
            plans.look_at("p1", "tw-pl");
        }
        let said = notes.lock().unwrap().clone();
        assert!(said.len() == 1 && said[0].starts_with("[plan p1] ") && said[0].contains("(tw-pl)"), "{said:?}");
        assert!(plan_of(&plans, "p1").open_findings().all(|f| f.planner_ms.is_some()), "its first task lists them: not told again");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_planner_that_ends_again_soon_is_not_started_over_and_over() {
        let (plans, fake, _, dir) = live_plans("ends-again", &["Shop"]);
        plans.change(|b| b.started("p1", "tw-pl", 6)).unwrap();
        *lock(&fake.queued) = vec!["tw-pl".into()];
        let stands = |w: &str| drop(lock(&fake.stands).insert("tw-pl".into(), w.into()));
        for n in 1..=3 {
            stands("shell");
            plans.look_at("p1", "tw-pl");
            assert_eq!(lock(&fake.back).len(), n);
            // It says that it is there, and ends.
            plans.look_at("p1", "tw-pl");
            stands("shell");
            plans.look_at("p1", "tw-pl");
            assert_eq!(lock(&fake.back).len(), n, "after a pause only");
            assert_eq!(lock(&plans.back)["p1"].failed, n as u32);
            lock(&plans.back).get_mut("p1").unwrap().next_ms = 0;
        }
        // (Nothing yet, or a question that only its start brings up: on its way, and told of after minutes.)
        let b = Back { since_ms: 1_000, ..Default::default() };
        assert_eq!([None, Some("blocked"), Some("idle")].map(|w| b.stands(w, 2_000)), [(false, false), (false, false), (true, false)]);
        assert_eq!(b.stands(Some("blocked"), 1_000 + crate::brains::STARTING_MS), (false, true));
        // At one for minutes: its screen is read for what that is.
        plans.look_at("p1", "tw-pl");
        stands("blocked");
        plans.look_at("p1", "tw-pl");
        assert!(lock(&fake.read).is_empty(), "it was only just started");
        lock(&plans.back).get_mut("p1").unwrap().since_ms -= crate::brains::STARTING_MS;
        plans.look_at("p1", "tw-pl");
        assert_eq!(*lock(&fake.read), ["tw-pl"]);
        lock(&plans.back).get_mut("p1").unwrap().since_ms += crate::brains::STARTING_MS;
        stands("idle");
        // One that stays is no longer watched for it.
        plans.look_at("p1", "tw-pl");
        lock(&plans.back).get_mut("p1").unwrap().since_ms -= crate::brains::STARTING_MS;
        plans.look_at("p1", "tw-pl");
        assert!(lock(&plans.back).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// After a restart of the Mac every kept shell runs its profile at once: that is no start that failed.
    #[test]
    fn a_planner_whose_shell_is_busy_is_looked_at_again_and_nothing_counts() {
        let (plans, fake, _, dir) = live_plans("busy-shell", &["Shop"]);
        plans.change(|b| b.started("p1", "tw-pl", 6)).unwrap();
        *lock(&fake.queued) = vec!["tw-pl".into()];
        lock(&fake.stands).insert("tw-pl".into(), "shell".into());
        *lock(&fake.fails) = Some("the shell in tw-pl is busy".into());
        let mut since: Option<u64> = None;
        for n in 1..=5 {
            let before = now();
            plans.look_at("p1", "tw-pl");
            let mut back = lock(&plans.back);
            let b = back.get_mut("p1").unwrap();
            assert_eq!((lock(&fake.back).len(), b.failed), (n, 0));
            assert!(b.next_ms >= before + crate::brains::AGAIN_MS && b.next_ms <= now() + crate::brains::AGAIN_MS);
            assert!(b.waits_ms.is_some() && since.is_none_or(|s| b.waits_ms == Some(s)), "since the first look");
            // (That was a minute ago.)
            since = Some(before - 60_000);
            b.waits_ms = since;
            b.next_ms = 0;
        }
        let told = |failed: u32, since: u64| Back { failed, ..Default::default() }.tells(since, crate::brains::STARTING_MS + 5);
        assert!(told(0, 5) && !told(0, 6) && told(crate::brains::TELL_AFTER, 6) && !told(crate::brains::TELL_AFTER - 1, 6));
        // The user runs something there: looked at again within a minute for as long as it runs, however long.
        for (why, longest) in [("vim runs in tw-pl", 60_000), ("it didn't start", crate::brains::BACKOFF_MAX_MS)] {
            *lock(&fake.fails) = Some(why.into());
            (lock(&plans.back).get_mut("p1").unwrap().failed, lock(&plans.back).get_mut("p1").unwrap().next_ms) = (20, 0);
            let before = now();
            plans.look_at("p1", "tw-pl");
            let (failed, next) = { let b = &lock(&plans.back)["p1"]; (b.failed, b.next_ms) };
            assert!(failed == 21 && next >= before + longest && next <= now() + longest, "{why}: {}", next - before);
        }
        *lock(&plans.back) = Default::default();
        // At its prompt: started, and nothing is left of it. (The three minutes until the user is told count from then
        // on, not from the end of the minute that it is waited for.)
        (*lock(&fake.fails), *lock(&fake.waits_ms)) = (None, 40);
        let before = now();
        plans.look_at("p1", "tw-pl");
        let since = lock(&plans.back)["p1"].since_ms;
        assert!(lock(&plans.back)["p1"].waits_ms.is_none() && lock(&plans.back)["p1"].failed == 0);
        assert!(since >= before && now() - since >= 40, "since it was begun");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The terminal of a planner that comes up: what each look finds (the last one stays), and the keys pressed there.
    struct Comes {
        looks: std::cell::RefCell<Vec<(Value, String)>>,
        keys: std::cell::RefCell<Vec<&'static str>>,
        waited: std::cell::Cell<u64>,
    }

    impl Comes {
        fn new(looks: &[(Value, &str)]) -> Comes {
            Comes { looks: std::cell::RefCell::new(looks.iter().map(|(t, s)| (t.clone(), s.to_string())).collect()), keys: Default::default(), waited: Default::default() }
        }
    }

    impl Sees for Comes {
        fn get(&self, _: &str) -> hc::Lookup {
            hc::Lookup::Found(self.looks.borrow()[0].0.clone())
        }
        fn screen(&self, _: &str) -> String {
            self.looks.borrow()[0].1.clone()
        }
        fn press(&self, a: &str, due: &dyn Fn(&str) -> Option<Vec<&'static str>>) {
            self.keys.borrow_mut().extend(due(&self.screen(a)).unwrap_or_default());
        }
        fn sleep(&self, ms: u64) {
            self.waited.set(self.waited.get() + ms);
            if self.looks.borrow().len() > 1 {
                self.looks.borrow_mut().remove(0);
            }
        }
    }

    #[test]
    fn a_long_conversation_goes_on_whole_and_nothing_waits_for_the_user() {
        use brain::inside::tests::{brain, shell, starting};
        let asks = |on: &str| {
            let at = |l: &str| if l == on { "❯" } else { " " };
            format!("  This session is 5d old and 240k tokens.\n\n  {} 1. Resume from summary (instant, recommended)\n  {} 2. Resume full session as-is\n", at("summary"), at("full"))
        };
        let h = Comes::new(&[(starting(), ""), (brain("blocked"), &asks("summary")), (brain("blocked"), &asks("full")), (brain("idle"), "")]);
        assert!(comes(&h, "t1", Some("c-1")).unwrap());
        assert_eq!(*h.keys.borrow(), ["down", "enter"]);
        // It says nothing for a minute: on its way still, and not started a second time.
        let h = Comes::new(&[(starting(), "")]);
        assert!(comes(&h, "t1", Some("c-1")).unwrap() && h.keys.borrow().is_empty() && h.waited.get() >= COMES_MS);
        // It ended, and doesn't say that its conversation is missing: that is kept.
        let h = Comes::new(&[(starting(), ""), (shell(), "error: the update is not finished")]);
        assert!(comes(&h, "t1", Some("c-1")).unwrap_err().to_string().contains("ended as soon as it was started"));
    }

    #[test]
    fn a_planner_begins_anew_only_when_its_conversation_is_gone() {
        use brain::inside::tests::{brain, shell, starting};
        let tries = |looks: &[(Value, &str)], id: Option<&str>| {
            let (h, starts) = (Comes::new(looks), std::cell::RefCell::new(vec![]));
            let r = back_with(&|id| Ok(starts.borrow_mut().push(id.map(String::from))), &h, "t1", id).map_err(|e| e.to_string());
            (r, starts.into_inner())
        };
        let own = Some("c-1".to_string());
        assert_eq!(tries(&[(starting(), ""), (brain("idle"), "")], Some("c-1")), (Ok(true), vec![own.clone()]));
        // (Broken by a narrow terminal.)
        let gone = "No conversation found with ses\nsion ID: c-1\n➜  p1";
        assert_eq!(tries(&[(shell(), gone), (starting(), gone), (brain("idle"), "")], Some("c-1")).1, [own.clone(), None], "in the same terminal, with its first task");
        assert_eq!(tries(&[(shell(), "No conversation found with session ID: c-2")], Some("c-1")).1, [own.clone()], "another's");
        // It says so and ends before anybody saw it run: the start itself comes to nothing.
        let quick = |screen: &str, e: fn() -> anyhow::Error| {
            let (h, starts) = (Comes::new(&[(shell(), screen), (brain("idle"), "")]), std::cell::RefCell::new(vec![]));
            let start = |id: Option<&str>| {
                starts.borrow_mut().push(id.map(String::from));
                if id.is_some() { Err(e()) } else { Ok(h.sleep(1)) }
            };
            let r = back_with(&start, &h, "t1", Some("c-1"));
            (r.is_ok_and(|own| !own), starts.into_inner().len())
        };
        assert_eq!(quick(gone, || anyhow::anyhow!("it ended as soon as it was started")), (true, 2));
        assert_eq!(quick("Killed: 9", || anyhow::anyhow!("it ended as soon as it was started")), (false, 1));
        assert_eq!(quick(gone, || brain::start::NotYet::new("the shell is busy").into()), (false, 1), "nothing was typed: what stands there is from before");
        assert_eq!(quick(gone, || brain::start::Theirs("vim runs there".into()).into()), (false, 1), "nor over what the user runs");
        let (r, starts) = tries(&[(shell(), "Killed: 9")], Some("c-1"));
        assert!(r.is_err() && starts == [own], "for another reason: it is tried again with its conversation");
        assert_eq!(tries(&[(brain("idle"), "")], None), (Ok(false), vec![None]));
        let p = Plan { id: "p1".into(), version: 7, ..Default::default() };
        assert!(anew_note(&p, "t1").starts_with("[plan p1] ") && anew_note(&p, "t1").contains("version 7"));
    }

    #[test]
    fn a_new_planner_never_ends_what_the_user_runs_in_its_terminal() {
        let (plans, fake, _, dir) = live_plans("users", &["Shop"]);
        let name = plans::planner_name("p1");
        lock(&fake.stands).insert(name.clone(), "runs vim".into());
        let p = lock(&plans.book).get("p1").cloned().unwrap();
        plans.start_planner(&p, &[]);
        assert!(fake.started().is_empty() && lock(&fake.stopped).is_empty());
        assert!(lock(&plans.book).get("p1").unwrap().tries.why.contains("vim runs in its terminal"));
        // A shell only: it makes room, as a planner that has ended does.
        lock(&fake.stands).insert(name.clone(), "shell".into());
        plans.start_planner(&p, &[]);
        assert_eq!((fake.started(), lock(&fake.stopped).clone()), (vec!["p1".to_string()], vec![name]));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_planner_started_again_goes_on_with_its_conversation() {
        let t = |id: &str| json!({ "address": "t1", "labels": { "tower.session": id } });
        let argv = || ["env", "TOWER_PLAN=p1", "claude", "-n", "x", "Read instructions.md; `it's` all there"].map(String::from).to_vec();
        assert_eq!(conversation_of(&t("c-1"), None).as_deref(), Some("c-1"));
        assert_eq!(conversation_of(&t("c-1"), Some("/nonexistent/c-1.jsonl")), None, "its file is gone: a new one");
        assert_eq!(conversation_of(&json!({ "address": "t1" }), None), None);
        assert_eq!(with_conversation(argv(), Some("c-1"))[2..], ["claude", "-n", "x", "--resume", "c-1"]);
        assert_eq!(with_conversation(argv(), None), argv());
        // Its first task, typed into a shell, is one word there: nothing of it is run.
        let run = |dir: &str, argv: &[&str]| {
            let line = planner_line(dir, &argv.iter().map(|a| a.to_string()).collect::<Vec<_>>());
            let out = std::process::Command::new("/bin/sh").args(["-c", &format!("{line}\nprintf ' (the shell is there)'")]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        assert_eq!(run("/tmp", &["printf", "%s", "two\nlines, `echo ran` $(echo ran) it's"]), "two\nlines, `echo ran` $(echo ran) it's", "and the shell ends with it");
        // One that fails leaves the shell, and with it what waits for the planner.
        assert_eq!(run("/tmp", &["false"]), " (the shell is there)");
        assert_eq!(run("/nonexistent", &["printf", "ran"]), " (the shell is there)");
        // It is told to go on only when it was at something.
        let mut p = Plan { id: "p1".into(), status: plans::Status::Ready, ..Default::default() };
        assert!(goes_on(&p).is_none());
        p.status = plans::Status::Writing;
        assert!(goes_on(&p).is_some_and(|n| n.starts_with("[plan p1] ")));
    }

    /// Waits for `f`: what runs on a thread of its own.
    fn soon(what: &str, f: impl Fn() -> bool) {
        for _ in 0..500 {
            if f() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("never: {what}");
    }

    /// The planner of plan `id` runs.
    fn up(plans: &Plans, id: &str) {
        soon("the planner", || plan_of(plans, id).address.is_some() && lock(&plans.starting).is_empty());
    }

    /// Time goes by for all the plans know.
    fn later(plans: &Plans, ms: u64) {
        let back = |t: &mut u64| *t = t.saturating_sub(ms);
        let mut b = lock(&plans.book);
        back(&mut b.collects_ms);
        for p in b.plans.iter_mut() {
            back(&mut p.stands_ms);
            back(&mut p.word_ms);
            back(&mut p.tries.at_ms);
            p.revisions.iter_mut().for_each(|r| back(&mut r.at_ms));
            for f in p.findings.iter_mut() {
                back(&mut f.at_ms);
                f.planner_ms.iter_mut().for_each(back);
            }
        }
    }

    fn told_to(plans: &Plans, id: &str, text: &str) -> String {
        plans.found(id, "risk", text, "", "", "t5").unwrap()["told"].as_str().unwrap().to_string()
    }

    fn plan_of(plans: &Plans, id: &str) -> Plan {
        lock(&plans.book).get(id).cloned().unwrap()
    }

    #[test]
    fn each_live_plan_has_its_own_planner_and_every_one_is_followed() {
        let (plans, fake, notes, dir) = live_plans("own", &["recipes", "kitchen"]);
        assert_eq!(told_to(&plans, "p1", "The importer drops recipes with no photo"), "a planner started for it");
        soon("p1's planner", || plan_of(&plans, "p1").address.is_some() && lock(&plans.starting).is_empty());
        assert!(plan_of(&plans, "p1").findings[0].planner_ms.is_some(), "its first task lists it");
        plans.change(|b| b.keep("p1", "fine as it is", &[], now()).map(|_| b.get("p1").cloned().unwrap())).unwrap();
        // Another plan's planner, done with its findings, is no reason to wait, and isn't ended for this one.
        assert_eq!(told_to(&plans, "p2", "The oven has no timer"), "a planner started for it");
        soon("p2's planner", || plan_of(&plans, "p2").address.is_some() && lock(&plans.starting).is_empty());
        assert_eq!((fake.started(), lock(&fake.stopped).clone()), (vec!["p1".to_string(), "p2".into()], vec![]));
        // The next finding goes to the planner that runs.
        assert_eq!(told_to(&plans, "p1", "Two recipes share a name"), "the planner");
        assert_eq!(lock(&fake.told).iter().map(|(t, n)| (t.as_str(), n.contains("Finding f2") && n.contains("plan keep p1"))).collect::<Vec<_>>(), [("planner-of-p1", true)]);
        // The older plan's planner ends: seen, though a newer plan has one.
        lock(&fake.stands).remove("planner-of-p1");
        plans.look(true);
        let p1 = plan_of(&plans, "p1");
        assert_eq!((p1.address, p1.planner.as_str(), plan_of(&plans, "p2").planner.as_str()), (None, "gone", "working"));
        // Its next one waits for p2's to be done with its finding: no note, and nothing for the user.
        plans.revise_waiting();
        assert!(notes.lock().unwrap().is_empty() && plans.waiting(None).is_none() && fake.started().len() == 2);
        plans.change(|b| b.keep("p2", "fine as it is", &[], now()).map(|_| b.get("p2").cloned().unwrap())).unwrap();
        plans.revise_waiting();
        soon("p1's next", || plan_of(&plans, "p1").address.is_some() && lock(&plans.starting).is_empty());
        assert_eq!(fake.started(), ["p1", "p2", "p1"]);
        assert_eq!(plans::planner_name("p12"), "tower-planner-p12");
        assert!(plans::is_planner("tower-planner-p12") && plans::is_planner("tower-planner") && !plans::is_planner("tower-planner-space") && !plans::is_planner("tower-planner-p"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_planner_for_findings_waits_for_room_on_the_disk() {
        let (plans, fake, _, dir) = live_plans("room", &["recipes"]);
        crate::disk::tests::LEFT.set(Some(8.5));
        assert_eq!(told_to(&plans, "p1", "The importer drops recipes with no photo"), "a planner, when it is its turn");
        plans.revise_waiting();
        assert!(fake.started().is_empty() && lock(&plans.starting).is_empty() && plan_of(&plans, "p1").tries.n == 0, "no try of it");
        crate::disk::tests::LEFT.set(None);
        plans.revise_waiting();
        soon("p1's planner", || plan_of(&plans, "p1").address.is_some() && lock(&plans.starting).is_empty());
        assert_eq!(fake.started(), ["p1"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn at_most_one_planner_per_plan_is_started_at_a_time() {
        let (mut plans, fake, _, dir) = live_plans("one", &["recipes"]);
        // One that takes its time to start.
        let go = Arc::new(Mutex::new(false));
        let (slow, f) = (go.clone(), fake.clone());
        plans.world.start = Arc::new(move |p| {
            lock(&f.started).push(p.id.clone());
            while !*lock(&slow) {
                std::thread::sleep(Duration::from_millis(5));
            }
            lock(&f.stands).insert("late".into(), "working".into());
            Ok("late".into())
        });
        for i in 0..4 {
            assert_eq!(told_to(&plans, "p1", &format!("Thing {i} is slow")), "a planner started for it");
            plans.revise_waiting();
        }
        soon("the start", || !fake.started().is_empty());
        assert_eq!(fake.started().len(), 1);
        assert_eq!(plans.waiting(None), None, "a planner is on its way");
        *lock(&go) = true;
        soon("the planner", || plan_of(&plans, "p1").address.is_some() && lock(&plans.starting).is_empty());
        // Those that came after its first task was written are told to it.
        plans.revise_waiting();
        assert_eq!(fake.started().len(), 1);
        assert!(plan_of(&plans, "p1").findings.iter().all(|f| f.planner_ms.is_some()));
        assert_eq!(lock(&fake.told).len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_muted_spaces_findings_wait_until_the_user_asks_there() {
        let (plans, fake, notes, dir) = live_plans("muted", &["recipes"]);
        lock(&fake.facts).muted = true;
        assert_eq!(told_to(&plans, "p1", "The importer drops recipes with no photo"), "the user, with their next request");
        assert_eq!(told_to(&plans, "p1", "Two recipes share a name"), "the user, with their next request");
        // An urgent one is the tower's to act on, never told to the user.
        assert_eq!(told_to(&plans, "p1", "The nightly job deletes the uploads"), "the brain");
        soon("the note", || !notes.lock().unwrap().is_empty());
        assert!(notes.lock().unwrap()[0].starts_with("[plan-finding] p1 f3 ") && notes.lock().unwrap()[0].contains("say nothing to the user"));
        plans.revise_waiting();
        assert!(fake.started().is_empty(), "no planner in a muted space");
        // (Said once, however long it stays open.)
        plans.change(|b| {
            b.plans[0].findings.iter_mut().for_each(|f| f.at_ms -= 2 * rules::TAKES_MS);
            b.collects_ms -= 2 * rules::TAKES_MS;
            Ok(b.plans[0].clone())
        }).unwrap();
        plans.revise_waiting();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(notes.lock().unwrap().len(), 1);
        // Asked of the tower, or in another space: nothing.
        assert_eq!((plans.waiting(None), plans.waiting(Some("kitchen"))), (None, None));
        // Asked there: all three in one line, once.
        let (note, which) = plans.waiting(Some("Recipes")).unwrap();
        assert!(note.contains("has 3 findings") && note.contains("(its space is muted). f3 (risk)"), "{note}");
        plans.told(&which);
        assert_eq!(plans.waiting(Some("recipes")), None);
        // Heard again: the next one is the main tower's to tell, and a planner may start.
        assert_eq!(told_to(&plans, "p1", "The list is slow"), "the user, with their next request");
        lock(&fake.facts).muted = false;
        lock(&fake.facts).used = 95.0;
        assert!(plans.waiting(None).unwrap().0.contains("has 1 finding "));
        plans.revise_waiting();
        assert!(fake.started().is_empty(), "nor on an account near its limit");
        lock(&fake.facts).used = 20.0;
        lock(&fake.facts).space = Some(crate::missions::State::Closed);
        plans.revise_waiting();
        assert!(fake.started().is_empty(), "nor in a closed space");
        // Muted when it was closed: nobody asks there any more, so what is left is told with the next request to the tower, once.
        lock(&fake.facts).muted = true;
        let (note, which) = plans.waiting(None).unwrap();
        assert!(note.contains("has 1 finding ") && note.contains("(its space is closed)"), "{note}");
        plans.told(&which);
        assert_eq!(plans.waiting(None), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An urgent finding was a started planner's alone, and nobody's when that
    /// one failed or took it in without a change: the user heard of it with
    /// their next request, hours later, or never.
    #[test]
    fn an_urgent_finding_goes_to_the_tower_at_once_whoever_has_it() {
        for (how, told, with) in [
            ("no planner", "the brain", "No planner has it"),
            ("started for it", "a planner started for it, and the brain", "Its planner has it too"),
            ("its planner runs", "the planner, and the brain", "Its planner has it too"),
            ("another's turn", "a planner, when it is its turn, and the brain", "No planner has it"),
            ("muted", "the brain", "No planner has it"),
        ] {
            let (plans, fake, notes, dir) = live_plans(&format!("urgent-{}", how.replace([' ', '\''], "-")), &["recipes", "kitchen"]);
            match how {
                "no planner" => lock(&fake.facts).out = true,
                "muted" => lock(&fake.facts).muted = true,
                "its planner runs" | "another's turn" => {
                    let id = if how == "its planner runs" { "p1" } else { "p2" };
                    told_to(&plans, id, "The importer drops recipes with no photo");
                    up(&plans, id);
                }
                _ => {}
            }
            assert_eq!(told_to(&plans, "p1", "Production fails for every second import"), told);
            soon(how, || !notes.lock().unwrap().is_empty() && lock(&plans.saying).is_empty());
            // Once, whatever becomes of its planner; and one the plan took in is no news again.
            for _ in 0..3 {
                plans.look(true);
                plans.revise_waiting();
                soon("the start", || lock(&plans.starting).is_empty());
            }
            plans.change(|b| b.keep("p1", "nothing in the plan changes", &[], now()).map(|_| b.plans[0].clone())).unwrap();
            plans.revise_waiting();
            std::thread::sleep(Duration::from_millis(50));
            let said = notes.lock().unwrap().clone();
            assert!(said.len() == 1 && said[0].contains(&format!("urgent: production is in trouble. {with}. ")), "{how}: {said:?}");
            let f = plan_of(&plans, "p1").findings.last().unwrap().clone();
            assert_eq!((f.urgent_ms.is_some(), f.told_ms.is_some(), said[0].contains("Tell the user now")), (true, how != "muted", how != "muted"), "{how}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The tower stands at a question of its own and can't take the note: it
    /// was marked as told before it was sent, and never said again.
    #[test]
    fn an_urgent_finding_the_tower_cant_take_is_tried_again_until_it_does() {
        let (plans, fake, _, dir) = live_plans("cant", &["recipes"]);
        let (takes, tried): (Arc<Mutex<bool>>, Arc<Mutex<Vec<String>>>) = Default::default();
        let (t, n) = (takes.clone(), tried.clone());
        let mut plans = plans;
        plans.brain = Some(Arc::new(move |note: &str| {
            lock(&n).push(note.to_string());
            *lock(&t)
        }));
        told_to(&plans, "p1", "Production fails for every second import");
        let still = |n: usize| soon("the note", || lock(&tried).len() == n && lock(&plans.saying).is_empty());
        still(1);
        up(&plans, "p1");
        // (Meanwhile the user's request may have it: only what nobody has yet.)
        assert_eq!(plan_of(&plans, "p1").findings[0].urgent_ms, None);
        plans.revise_waiting();
        still(2);
        // Its planner took it in, and the plan's space is closed since: the tower hasn't heard of it all the same.
        plans.change(|b| b.keep("p1", "nothing in the plan changes", &[], now()).map(|_| b.plans[0].clone())).unwrap();
        plans.change(|b| b.close("p1", None, now())).unwrap();
        *lock(&takes) = true;
        plans.revise_waiting();
        still(3);
        assert!(lock(&tried)[2].contains("The plan took it in. Tell the user now"), "{:?}", lock(&tried));
        plans.revise_waiting();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(lock(&tried).len(), 3, "taken: that is all");
        assert_eq!(fake.started(), ["p1"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Told twice, two narrow ways: with the user's request and then at once,
    /// and by two threads that both found it untold.
    #[test]
    fn an_urgent_finding_is_said_once_however_it_comes() {
        let (mut plans, fake, notes, dir) = live_plans("twice", &["recipes", "kitchen"]);
        // The tower had it with the user's request.
        lock(&fake.facts).out = true;
        plans.change(|b| b.finding("p2", "risk", "Production fails for every second import", "", "", "t5", now()).map(|_| b.plans[1].clone())).unwrap();
        let (note, which) = plans.waiting(None).unwrap();
        assert!(note.contains("Production"), "{note}");
        plans.told(&which);
        plans.revise_waiting();
        std::thread::sleep(Duration::from_millis(50));
        assert!(notes.lock().unwrap().is_empty(), "the tower had it");
        // Eight at once, while the note takes its time: one note, and no summary has it meanwhile.
        plans.change(|b| b.finding("p1", "risk", "The nightly job deletes the uploads", "", "", "t5", now()).map(|_| b.plans[0].clone())).unwrap();
        let (go, heard) = (Arc::new(Mutex::new(false)), notes.clone());
        let g = go.clone();
        plans.brain = Some(Arc::new(move |t: &str| {
            heard.lock().unwrap().push(t.to_string());
            while !*lock(&g) {
                std::thread::sleep(Duration::from_millis(5));
            }
            true
        }));
        let all: Vec<_> = (0..8)
            .map(|_| {
                let p = plans.clone();
                std::thread::spawn(move || p.urgent_now("p1"))
            })
            .collect();
        assert_eq!(all.into_iter().map(|t| t.join().unwrap()).filter(|x| *x).count(), 1);
        soon("the note", || !notes.lock().unwrap().is_empty());
        assert_eq!(plans.waiting(None), None, "it is on its way");
        *lock(&go) = true;
        soon("the end", || lock(&plans.saying).is_empty());
        plans.revise_waiting();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!((notes.lock().unwrap().len(), plans.waiting(None)), (1, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A planner that never ends its turn stopped every other plan's for good,
    /// and what it had was told to nobody.
    #[test]
    fn a_planner_that_hangs_has_an_hour_and_then_the_others_get_theirs() {
        for word in ["working", "blocked"] {
            let (plans, fake, _, dir) = live_plans(&format!("hangs-{word}"), &["recipes", "kitchen"]);
            told_to(&plans, "p1", "The importer drops recipes with no photo");
            up(&plans, "p1");
            lock(&fake.stands).insert("planner-of-p1".into(), word.into());
            told_to(&plans, "p2", "The oven has no timer");
            let looks = || {
                plans.look(true);
                plans.revise_waiting();
                soon("the start", || lock(&plans.starting).is_empty());
            };
            looks();
            later(&plans, rules::HOLDS_MS - 60_000);
            looks();
            assert_eq!((fake.started(), lock(&fake.stopped).len()), (vec!["p1".to_string()], 0), "{word}: it has its hour");
            // It changed the plan for another finding meanwhile: it is at work, and has an hour from then.
            plans.change(|b| b.finding("p1", "risk", "Two recipes share a name", "", "", "t5", now()).map(|_| b.plans[0].clone())).unwrap();
            plans.change(|b| b.keep("p1", "nothing in the plan changes", &["f2".into()], now()).map(|_| b.plans[0].clone())).unwrap();
            later(&plans, 120_000);
            looks();
            assert!(lock(&fake.stopped).is_empty(), "{word}");
            later(&plans, rules::HOLDS_MS);
            looks();
            assert_eq!((fake.started(), lock(&fake.stopped).clone()), (vec!["p1".to_string(), "p2".into()], vec!["planner-of-p1".to_string()]), "{word}");
            let p = plan_of(&plans, "p1");
            assert_eq!((p.address, p.planner.as_str(), p.tries.n, p.findings[0].planner_ms), (None, "gone", 1, None));
            // Its finding is the user's with their next request; its next planner comes an hour later.
            let (note, _) = plans.waiting(None).unwrap();
            assert!(note.contains("(p1) has 1 finding ") && note.contains("it had them for an hour and didn't take them in"), "{note}");
            assert!(!note.contains("(p2)"));
            let _ = std::fs::remove_dir_all(&dir);
        }
        // Herdr doesn't answer, so it can't be ended: it doesn't hold the others up either.
        let (mut plans, fake, _, dir) = live_plans("hangs-unseen", &["recipes", "kitchen"]);
        told_to(&plans, "p1", "The importer drops recipes with no photo");
        up(&plans, "p1");
        plans.world.look = Arc::new(|_| hc::Lookup::Unreachable("no answer".into()));
        told_to(&plans, "p2", "The oven has no timer");
        assert_eq!(plans.turn("p2", &Default::default()).as_deref(), Some("the planner of p1 is at work on its findings"));
        later(&plans, rules::HOLDS_MS);
        plans.look(true);
        assert_eq!((plans.turn("p2", &Default::default()), lock(&fake.stopped).len()), (None, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A planner whose question or change waits for the user is left alone,
    /// however long; their word gives it its time again. It was ended by the
    /// look after that word, before it had read it.
    #[test]
    fn a_planner_has_its_time_from_the_users_word_on() {
        for what in ["question", "apply", "no", "say"] {
            for word in ["idle", "working"] {
                let (plans, fake, _, dir) = live_plans(&format!("word-{what}-{word}"), &["recipes"]);
                told_to(&plans, "p1", "The importer drops recipes with no photo");
                told_to(&plans, "p1", "Two recipes share a name");
                up(&plans, "p1");
                plans.revise_waiting();
                lock(&fake.stands).insert("planner-of-p1".into(), word.into());
                plans.look(true);
                let v = plain_structure();
                if what != "say" {
                    plans.change(|b| {
                        let p = &mut b.plans[0];
                        if what == "question" {
                            p.questions.push(plans::Question { id: "q9".into(), text: "Which photo?".into(), status: plans::Q_ASKED.into(), ..Default::default() });
                        } else {
                            p.revisions.push(plans::Revision { n: 1, status: "proposed".into(), findings: vec!["f1".into()], proposed: v, ..Default::default() });
                        }
                        Ok(p.clone())
                    }).unwrap();
                    // (f2 is open all the time, and was given to it long ago.)
                    later(&plans, 3 * rules::HOLDS_MS);
                    plans.look(true);
                    plans.revise_waiting();
                    assert!(lock(&fake.stopped).is_empty(), "{what} {word}: it waits for the word");
                } else {
                    later(&plans, if word == "idle" { RESTS_MS } else { rules::HOLDS_MS } - 1_000);
                }
                match what {
                    "question" => drop(plans.answer("p1", "q9", "the first one", "you").unwrap()),
                    "apply" => drop(plans.from_card("p1", "rev:1", "Apply it").unwrap()),
                    "no" => drop(plans.from_card("p1", "rev:1", "Keep the plan").unwrap()),
                    _ => {
                        plans.change(|b| b.say("p1", Who::User, "Take the first photo", now())).unwrap();
                        later(&plans, 2_000);
                    }
                }
                plans.look(true);
                assert!(lock(&fake.stopped).is_empty(), "{what} {word}: ended before it read it");
                later(&plans, if word == "idle" { RESTS_MS } else { rules::HOLDS_MS });
                plans.look(true);
                assert_eq!(*lock(&fake.stopped), ["planner-of-p1"], "{what} {word}");
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }

    /// Two live plans' planners at rest that wait for the user's word kept
    /// both places, for days.
    #[test]
    fn planners_that_wait_for_the_users_word_take_no_place() {
        let (plans, fake, _, dir) = live_plans("places", &["a", "b", "c"]);
        for id in ["p1", "p2"] {
            told_to(&plans, id, "The importer drops recipes with no photo");
            plans.revise_waiting();
            up(&plans, id);
            plans.change(|b| {
                let p = b.plans.iter_mut().find(|p| p.id == id).unwrap();
                p.revisions.push(plans::Revision { n: 1, status: "proposed".into(), findings: vec!["f1".into()], ..Default::default() });
                Ok(p.clone())
            }).unwrap();
        }
        assert_eq!(told_to(&plans, "p3", "The oven has no timer"), "a planner, when it is its turn", "both are at work still");
        for id in ["p1", "p2"] {
            lock(&fake.stands).insert(format!("planner-of-{id}"), "idle".into());
        }
        plans.look(true);
        plans.revise_waiting();
        up(&plans, "p3");
        assert_eq!((fake.started(), lock(&fake.stopped).len()), (vec!["p1".to_string(), "p2".into(), "p3".into()], 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A change waits for the user's word, and its space is closed: the card
    /// goes with the space, and what was in the change was never told.
    #[test]
    fn a_finding_in_a_change_that_waited_when_its_space_closed_is_told() {
        for (muted, archived) in [(false, false), (true, false), (false, true), (true, true)] {
            let (plans, fake, _, dir) = live_plans(&format!("proposed-{muted}-{archived}"), &["recipes"]);
            told_to(&plans, "p1", "The importer drops recipes with no photo");
            up(&plans, "p1");
            lock(&fake.stands).insert("planner-of-p1".into(), "idle".into());
            plans.look(true);
            plans.change(|b| {
                b.plans[0].revisions.push(plans::Revision { n: 1, status: "proposed".into(), findings: vec!["f1".into()], ..Default::default() });
                Ok(b.plans[0].clone())
            }).unwrap();
            lock(&fake.facts).muted = muted;
            plans.revise_waiting();
            assert_eq!((plans.waiting(None), lock(&fake.stopped).len()), (None, 0), "it waits for the word");
            (lock(&fake.facts).space, lock(&fake.facts).archived) = (Some(crate::missions::State::Closed), archived);
            plans.revise_waiting();
            // An archived space's card is still up: its planner stays for the answer.
            assert_eq!(lock(&fake.stopped).len(), usize::from(!archived));
            if archived {
                assert_eq!(plans.waiting(None), None);
                lock(&fake.stands).clear();
                plans.look(true);
            }
            let (note, which) = plans.waiting(None).unwrap();
            assert!(note.contains("(p1) has 1 finding ") && note.contains("(its space is closed)"), "{note}");
            plans.told(&which);
            assert_eq!(plans.waiting(None), None);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Six live plans with findings, right after an update: six planners
    /// started in one look, each a whole program on the same account.
    #[test]
    fn planners_start_one_after_the_other_and_two_run_at_most() {
        let (plans, fake, notes, dir) = live_plans("turns", &["a", "b", "c", "d", "e", "f"]);
        lock(&fake.facts).out = true;
        for i in 1..=6 {
            told_to(&plans, &format!("p{i}"), "The importer drops recipes with no photo");
        }
        lock(&fake.facts).out = false;
        let still = || lock(&plans.starting).is_empty();
        let looks = || {
            for _ in 0..3 {
                plans.look(true);
                plans.revise_waiting();
                soon("the start", still);
            }
        };
        looks();
        assert_eq!(fake.started(), ["p1"], "the others wait while it is at work");
        assert_eq!(told_to(&plans, "p2", "The oven has no timer"), "a planner, when it is its turn");
        // They wait for their turn: not the user's yet, but not for long.
        assert_eq!(plans.waiting(None), None);
        plans.change(|b| {
            b.plans.iter_mut().skip(1).flat_map(|p| p.findings.iter_mut()).for_each(|f| f.at_ms -= rules::TAKES_MS);
            b.collects_ms -= rules::TAKES_MS;
            Ok(b.plans[0].clone())
        }).unwrap();
        let (note, _) = plans.waiting(None).unwrap();
        assert!(note.contains("(p2) has 2 findings") && note.contains("(the planner of p1 is at work on its findings)") && !note.contains("(p1)"), "{note}");
        // It took them in: the next one starts; then two run, and that is all.
        let takes = |id: &str| plans.change(|b| b.keep(id, "fine as it is", &[], now()).map(|_| b.get(id).cloned().unwrap())).unwrap();
        takes("p1");
        looks();
        assert_eq!(fake.started(), ["p1", "p2"]);
        takes("p2");
        looks();
        assert_eq!(fake.started().len(), 2, "two run");
        // One with nothing left to do makes room, sooner than when nobody waits.
        lock(&fake.stands).insert("planner-of-p1".into(), "idle".into());
        looks();
        assert_eq!(fake.started().len(), 2, "it rests since now");
        plans.change(|b| {
            b.plans[0].stands_ms -= MAKES_ROOM_MS;
            Ok(b.plans[0].clone())
        }).unwrap();
        // (Not for plans that can't have one now, as in a muted space.)
        lock(&fake.facts).muted = true;
        looks();
        assert!(lock(&fake.stopped).is_empty(), "nobody can take its place");
        lock(&fake.facts).muted = false;
        looks();
        assert_eq!((lock(&fake.stopped).clone(), fake.started()), (vec!["planner-of-p1".to_string()], vec!["p1".to_string(), "p2".into(), "p3".into()]));
        // A draft's planner takes a place while it works, not while it waits for the user.
        takes("p3");
        plans.change(|b| {
            (b.plans[1].status, b.plans[1].planner) = (plans::Status::Ready, "idle".into());
            Ok(b.plans[1].clone())
        }).unwrap();
        assert_eq!(plans.turn("p4", &Default::default()), None);
        plans.change(|b| {
            b.plans[1].planner = "working".into();
            Ok(b.plans[1].clone())
        }).unwrap();
        assert_eq!(plans.turn("p4", &Default::default()).as_deref(), Some("2 other planners run"));
        // An urgent finding's planner is the next.
        lock(&fake.facts).out = true;
        told_to(&plans, "p6", "Two customers were charged twice for one order");
        soon("the note", || notes.lock().unwrap().len() == 1);
        lock(&fake.facts).out = false;
        lock(&fake.stands).clear();
        looks();
        assert_eq!(fake.started().last().map(String::as_str), Some("p6"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_no_planner_takes_is_told_once_with_the_next_request_and_an_urgent_one_at_once() {
        let (plans, fake, notes, dir) = live_plans("once", &["recipes", "kitchen"]);
        lock(&fake.facts).out = true;
        for t in ["The importer drops recipes with no photo", "Two recipes share a name"] {
            assert_eq!(told_to(&plans, "p1", t), "the user, with their next request");
        }
        told_to(&plans, "p2", "The oven has no timer");
        assert!(fake.started().is_empty() && notes.lock().unwrap().is_empty());
        assert_eq!(told_to(&plans, "p1", "Production fails for every second import"), "the brain");
        soon("the note", || !notes.lock().unwrap().is_empty());
        assert!(notes.lock().unwrap()[0].contains("Tell the user now"));
        let (note, which) = plans.waiting(None).unwrap();
        assert!(note.contains("(p1) has 2 findings") && note.contains("(p2) has 1 finding ") && note.contains("the work account has no usage left") && !note.contains("Production"), "{note}");
        // Not told until the tower has the request (it may fail to take it).
        assert!(plans.waiting(None).is_some());
        plans.told(&which);
        assert_eq!(plans.waiting(None), None);
        // Kept across a restart.
        let again = Plans::at(dir.join("plans.json"), Shared::new(State::new("off", "test", "test")), SendQueue::open()).in_world(fake.world());
        assert_eq!(again.waiting(None), None);
        assert_eq!(notes.lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_planner_that_fails_is_not_started_again_and_again() {
        let (plans, fake, _, dir) = live_plans("fails", &["recipes"]);
        *lock(&fake.fails) = Some("no terminal".into());
        told_to(&plans, "p1", "The importer drops recipes with no photo");
        soon("the failure", || plan_of(&plans, "p1").planner == "gone" && lock(&plans.starting).is_empty());
        let p = plan_of(&plans, "p1");
        assert_eq!((p.status, p.tries.n, p.tries.why.as_str()), (plans::Status::Live, 1, "it didn't start: no terminal"), "the plan stays live");
        for i in 0..5 {
            assert_eq!(told_to(&plans, "p1", &format!("Thing {i} is slow")), "the user, with their next request");
            plans.revise_waiting();
        }
        assert_eq!(fake.started().len(), 1);
        assert!(plans.waiting(None).unwrap().0.contains("its last planner didn't manage (it didn't start: no terminal)"));
        // The planner's own word that it can't leaves the plan live too.
        assert!(plans.request(&{
            let mut r = ask("failed", "p1");
            if let Request::Plan { text, .. } = &mut r {
                *text = "no terminal".into();
            }
            r
        }).ok);
        assert_eq!((plan_of(&plans, "p1").status, plan_of(&plans, "p1").tries.n), (plans::Status::Live, 1));
        // An hour later: one more try, and that one works.
        *lock(&fake.fails) = None;
        let earlier = |ms: u64| {
            plans.change(|b| {
                let p = b.plans.iter_mut().find(|p| p.id == "p1").unwrap();
                p.tries.at_ms -= ms;
                Ok(p.clone())
            }).unwrap()
        };
        earlier(3_600_000);
        plans.revise_waiting();
        soon("the second", || plan_of(&plans, "p1").address.is_some() && lock(&plans.starting).is_empty());
        assert_eq!((fake.started().len(), plan_of(&plans, "p1").tries.n), (2, 2));
        // It ends without taking them in: the next one waits longer.
        lock(&fake.stands).clear();
        plans.look(true);
        earlier(3_600_000);
        plans.revise_waiting();
        assert_eq!(fake.started().len(), 2);
        earlier(5 * 3_600_000);
        plans.revise_waiting();
        soon("the third", || plan_of(&plans, "p1").address.is_some() && lock(&plans.starting).is_empty());
        // It takes them in: none is open, and the tries start over.
        let mut keep = ask("keep", "p1");
        if let Request::Plan { text, body, .. } = &mut keep {
            (*text, *body) = ("the importer is right".into(), Some(json!({ "findings": [] })));
        }
        assert!(plans.request(&keep).ok);
        let p = plan_of(&plans, "p1");
        assert!(p.open_findings().next().is_none() && p.tries.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_planner_at_rest_is_ended_and_the_next_finding_starts_one() {
        let (plans, fake, _, dir) = live_plans("rests", &["recipes"]);
        told_to(&plans, "p1", "The importer drops recipes with no photo");
        soon("the planner", || plan_of(&plans, "p1").address.is_some() && lock(&plans.starting).is_empty());
        // Only what it was given is kept: one that comes in now stays open.
        plans.change(|b| {
            b.finding("p1", "risk", "Two recipes share a name", "", "", "t5", now())?;
            b.keep("p1", "fine as it is", &[], now())?;
            Ok(b.get("p1").cloned().unwrap())
        }).unwrap();
        assert_eq!(plan_of(&plans, "p1").open_findings().map(|f| f.id.clone()).collect::<Vec<_>>(), ["f2"]);
        // What a planner has when its plan is launched is open again: that planner ends.
        plans.change(|b| {
            b.given("p1", &["f2".into()], now());
            b.close("p1", Some("recipes"), now())?;
            assert!(b.get("p1").unwrap().findings[1].planner_ms.is_none());
            b.started("p1", "planner-of-p1", now())
        }).unwrap();
        plans.change(|b| b.keep("p1", "fine too", &["f2".into()], now()).map(|_| b.get("p1").cloned().unwrap())).unwrap();
        lock(&fake.stands).insert("planner-of-p1".into(), "idle".into());
        plans.look(true);
        plans.look(true);
        assert!(lock(&fake.stopped).is_empty(), "it rests since now");
        // Its big change waits for the user's word: it stays for that, however long.
        let mut big = plain_structure();
        big["stages"][1]["done_when"] = json!("Every recipe has a language");
        assert_eq!(plans.revise_structure("p1", &big, "Recipes have a language", &[], "planner").unwrap()["revision"]["status"], "proposed");
        plans.change(|b| {
            b.plans[0].stands_ms -= RESTS_MS;
            Ok(b.plans[0].clone())
        }).unwrap();
        plans.look(true);
        assert!(lock(&fake.stopped).is_empty(), "the user's word is for it");
        let n = plan_of(&plans, "p1").revisions.last().unwrap().n;
        plans.change(|b| b.decide_revision("p1", n, true, now()).map(|_| b.get("p1").cloned().unwrap())).unwrap();
        plans.look(true);
        assert!(lock(&fake.stopped).is_empty(), "it hasn't read the word yet");
        later(&plans, RESTS_MS);
        plans.look(true);
        assert_eq!((lock(&fake.stopped).clone(), plan_of(&plans, "p1").address), (vec!["planner-of-p1".to_string()], None));
        plans.revise_waiting();
        assert_eq!(fake.started().len(), 1, "nothing is open");
        assert_eq!(told_to(&plans, "p1", "The list is slow"), "a planner started for it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_planner_that_is_ended_leaves_the_others_and_its_findings_are_open_again() {
        let (plans, fake, _, dir) = live_plans("names", &["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k"]);
        // p11 has one from the older tower, under the name they shared.
        lock(&fake.stands).insert("tower-planner".into(), "working".into());
        plans.change(|b| b.started("p11", "tower-planner", now())).unwrap();
        told_to(&plans, "p1", "The importer drops recipes with no photo");
        soon("p1's", || plan_of(&plans, "p1").address.is_some() && lock(&plans.starting).is_empty());
        assert_eq!(told_to(&plans, "p11", "Two recipes share a name"), "the planner");
        plans.look(true);
        assert!(lock(&fake.stopped).is_empty(), "{:?}", lock(&fake.stopped));
        // p1's rests for long and is ended: p11's stays.
        lock(&fake.stands).insert("planner-of-p1".into(), "idle".into());
        plans.look(true);
        plans.change(|b| {
            b.plans[0].stands_ms -= RESTS_MS;
            Ok(b.plans[0].clone())
        }).unwrap();
        plans.look(true);
        assert_eq!(*lock(&fake.stopped), ["planner-of-p1"]);
        assert_eq!(plan_of(&plans, "p11").address.as_deref(), Some("tower-planner"));
        assert_eq!(plan_of(&plans, "p1").open_findings().filter(|f| f.planner_ms.is_none()).count(), 1, "what it left is open again");
        // Restarted: nothing is started twice, and the user hears of it.
        let again = Plans::at(dir.join("plans.json"), Shared::new(State::new("off", "test", "test")), SendQueue::open()).in_world(fake.world());
        again.look(true);
        again.revise_waiting();
        assert_eq!(fake.started(), ["p1"], "its next one is tried an hour later");
        assert!(again.waiting(None).is_some_and(|(n, _)| n.contains("didn't manage")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_paused_plan_has_no_planner_started_until_it_goes_on() {
        let (plans, fake, _, dir) = live_plans("paused", &["recipes"]);
        assert!(plans.request(&ask("pause", "p1")).ok);
        assert_eq!(told_to(&plans, "p1", "The importer drops recipes with no photo"), "the user, with their next request");
        assert!(plans.waiting(None).unwrap().0.contains("(the user paused it)"));
        assert!(plans.request(&ask("go", "p1")).ok);
        plans.revise_waiting();
        soon("the planner", || fake.started() == ["p1"] && lock(&plans.starting).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_that_waits_for_the_users_word_starts_no_planner_for_its_findings() {
        let (plans, fake, _, dir) = live_plans("proposed", &["recipes"]);
        lock(&fake.facts).muted = true;
        told_to(&plans, "p1", "Recipes have a language");
        lock(&fake.facts).muted = false;
        let mut big = plain_structure();
        big["stages"][1]["done_when"] = json!("Every recipe has a language");
        let r = plans.revise_structure("p1", &big, "Recipes have a language", &["f1".into()], "planner").unwrap();
        assert_eq!(r["revision"]["status"], "proposed");
        plans.revise_waiting();
        assert!(fake.started().is_empty() && plans.waiting(None).is_none());
        // Turned down: open again, and its planner knows not to ask the same.
        plans.from_card("p1", "rev:1", "Keep the plan as it is").unwrap();
        assert!(plans::first_task(&plan_of(&plans, "p1"), "tower").contains("The user said no to a change for f1 (\"Recipes have a language\")"));
        plans.revise_waiting();
        soon("the planner", || fake.started() == ["p1"] && lock(&plans.starting).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_handoffs_repeats_go_to_the_findings_they_repeat() {
        let (plans, fake, _, dir) = live_plans("folds", &["recipes"]);
        told_to(&plans, "p1", "Replaces the commands in s2 p1: the script takes one kitchen by default");
        soon("the planner", || plan_of(&plans, "p1").address.is_some() && lock(&plans.starting).is_empty());
        let said = |doubt: &str, line: &str| format!("Handoff a9.1 · plan p1 · stage s2\nStatus: done\nDone: it\nUncertain: {doubt}\nFindings: {line}\nNeeds: nothing\nNext: nothing");
        let out = plans.handoff("t5", &said("whether the index is built now", "other: f1, the script takes one kitchen")).unwrap();
        assert_eq!((out["findings"].clone(), out["folded"].clone()), (json!(["f2"]), json!(["f1"])));
        let out = plans.handoff("t5", &said("Whether the index is built now.", "none new")).unwrap();
        assert_eq!((out["findings"].clone(), out["folded"].clone()), (json!([]), json!(["f2"])));
        let p = plan_of(&plans, "p1");
        assert_eq!(p.findings.len(), 2);
        assert_eq!((p.findings[0].also[0].session.as_str(), p.findings[0].also[0].text.as_str()), ("t5", "f1, the script takes one kitchen"), "its words are kept");
        // A plain repeat costs the planner no turn: it heard of f2 alone.
        assert!(matches!(&lock(&fake.told)[..], [(_, n)] if n.contains("Finding f2")));
        // With a word more it is a finding, and the planner's.
        let out = plans.handoff("t6", &said("none", "other: f1, one kitchen goes out without a warning")).unwrap();
        assert_eq!((out["findings"].clone(), out["folded"].clone()), (json!(["f3"]), json!([])));
        assert_eq!(lock(&fake.told).len(), 2);
        // The plan took them in. Found again, in its words or the very same: filed.
        plans.change(|b| b.keep("p1", "fine as it is", &[], now()).map(|_| b.get("p1").cloned().unwrap())).unwrap();
        let out = plans.handoff("t6", &said("none", "other: f1: the script takes one kitchen")).unwrap();
        assert_eq!(out["findings"], json!(["f4"]));
        plans.change(|b| b.keep("p1", "fine as it is", &[], now()).map(|_| b.get("p1").cloned().unwrap())).unwrap();
        let again = said("nothing", "other: f1, one kitchen goes out without a warning");
        assert_eq!(plans.handoff("t6", &again).unwrap()["findings"], json!(["f5"]));
        // But the turn an older run read too, read again after a restart, isn't.
        plans.change(|b| b.keep("p1", "fine as it is", &[], now()).map(|_| b.get("p1").cloned().unwrap())).unwrap();
        lock(&plans.handoffs).clear();
        assert_eq!(plans.handoff("t6", &again).unwrap()["findings"], json!([]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_an_older_tower_told_one_by_one_is_not_told_again() {
        let (plans, fake, _, dir) = live_plans("older", &["recipes"]);
        lock(&fake.facts).out = true;
        told_to(&plans, "p1", "The importer drops recipes with no photo");
        drop(plans);
        // As the store was before: no `collects_ms`.
        let file = dir.join("plans.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("collects_ms");
        std::fs::write(&file, v.to_string()).unwrap();
        std::thread::sleep(Duration::from_millis(3));
        let plans = Plans::at(file, Shared::new(State::new("off", "test", "test")), SendQueue::open()).in_world(fake.world());
        assert_eq!(plans.waiting(None), None);
        told_to(&plans, "p1", "Two recipes share a name");
        assert!(plans.waiting(None).unwrap().0.contains("has 1 finding "));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What holds each live plan's planner back now, by the user's own
    /// spaces and accounts (read only): `HERDER_TOWER_REPLAY_PLANS=<plans.json>
    /// cargo test --release what_holds_each_live_plan_back -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads the user's own spaces and accounts"]
    fn what_holds_each_live_plan_back() {
        let book: Book = serde_json::from_str(&std::fs::read_to_string(std::env::var("HERDER_TOWER_REPLAY_PLANS").expect("set HERDER_TOWER_REPLAY_PLANS")).unwrap()).unwrap();
        for p in book.live() {
            let mut f = facts_of(p);
            if f.account.is_none() {
                account_facts(p, &mut f);
            }
            println!("{}: {} open, planner {:?}: {} ({f:?})", p.id, p.open_findings().count(), p.address, rules::waits(p, &f, now()).unwrap_or_else(|| "one may start".into()));
        }
    }

    #[test]
    fn a_plan_is_kept_across_a_restart_and_shown_in_the_state() {
        let dir = std::env::temp_dir().join(format!("tower-plans-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("plans.json");
        let shared = Shared::new(State::new("off", "test", "test"));
        let plans = Plans::at(path.clone(), shared.clone(), SendQueue::open());
        assert!(shared.get().plan.is_none(), "no plan: none in the state");
        // (Its planner isn't started here: the book is written as `new` writes it.)
        plans.change(|b| Ok(b.add(Form::Whiteboard, "The ticket", draft(), |id| dir.join(id), 1).0)).unwrap();
        plans.change(|b| b.started("p1", "t9", 2)).unwrap();
        std::fs::create_dir_all(dir.join("p1")).unwrap();
        assert_eq!(shared.get().plan.as_ref().unwrap()["status"], "writing");
        // The planner reports: an answer, a published link, a revised draft.
        let mut say = ask("say", "p1");
        if let Request::Plan { text, who, .. } = &mut say {
            (*text, *who) = ("The inbox service starts first.".into(), "planner".into());
        }
        assert!(plans.request(&say).ok);
        let mut published = ask("published", "p1");
        if let Request::Plan { url, .. } = &mut published {
            *url = "https://claude.ai/artifact/wb".into();
        }
        let r = plans.request(&published);
        assert!(r.ok, "{:?}", r.error);
        let mut revised = ask("draft", "");
        if let Request::Plan { draft: d, .. } = &mut revised {
            let mut v = draft();
            v["space"] = "msg-translate".into();
            *d = Some(v);
        }
        assert!(plans.request(&revised).ok, "no id: the open plan");
        // The planner's predicted PRs: scored and shown; one for a repo the draft hasn't is refused.
        let mut predicted = ask("prs", "p1");
        if let Request::Plan { prs, .. } = &mut predicted {
            *prs = Some(json!({ "prs": [
                { "repo": "eyz-customer-support", "title": "Translations table", "files": ["db/migrations/0042_translations.sql"], "migration": true,
                  "checks": [{ "what": "It applies and rolls back", "how": "npm run db:migrate && npm run db:rollback", "evidence": "the output" }],
                  "edge_cases": [{ "case": "Rows exist on rollback", "checks": ["c1"] }], "outside": "nothing outside reads the table yet" },
                { "repo": "/w/eyz/eyz-customer-support", "title": "Translate button styling", "files": ["src/ui/Button.tsx"],
                  "checks": [{ "what": "The button looks as designed", "how": "open it on dev", "evidence": "a screenshot" }],
                  "edge_cases": [{ "case": "A narrow screen", "check": "c1" }], "outside": "only this repo uses the button" },
            ]}));
        }
        let r = plans.request(&predicted);
        assert!(r.ok, "{:?}", r.error);
        let shown = shared.get().plan.unwrap();
        assert_eq!((shown["prs"][0]["score"]["needs_review"].as_bool(), shown["prs"][1]["score"]["needs_review"].as_bool()), (Some(true), Some(false)));
        let mut wrong = ask("prs", "p1");
        if let Request::Plan { prs, .. } = &mut wrong {
            *prs = Some(json!([{ "repo": "elsewhere", "title": "x" }]));
        }
        assert!(plans.request(&wrong).error.unwrap().contains("isn't one of the draft's"));
        let state = shared.get().plan.unwrap();
        assert_eq!((state["status"].as_str(), state["url"].as_str(), state["revision"].as_u64()), (Some("ready"), Some("https://claude.ai/artifact/wb"), Some(1)));
        assert_eq!((state["thread"][0]["from"].as_str(), state["draft"]["space"].as_str()), (Some("planner"), Some("msg-translate")));
        assert!(std::fs::read_to_string(dir.join("p1/draft.json")).unwrap().contains("msg-translate"), "the planner's folder has it too");
        // A restart: the same plan, from plans.json.
        let again = Plans::at(path.clone(), Shared::new(State::new("off", "test", "test")), SendQueue::open());
        let shown = again.request(&ask("show", ""));
        assert_eq!(shown.state.unwrap()["url"], "https://claude.ai/artifact/wb");
        // Closed: out of the state, still listed.
        let mut close = ask("close", "p1");
        if let Request::Plan { launched, .. } = &mut close {
            *launched = Some("msg-translate".into());
        }
        assert!(again.request(&close).ok);
        assert!(again.shared.get().plan.is_none());
        let list = again.request(&ask("list", "")).state.unwrap();
        assert_eq!((list["plans"][0]["status"].as_str(), list["plans"][0]["launched"].as_str()), (Some("closed"), Some("msg-translate")));
        // What can't be: a plan with no draft, an unknown action, the user's words with no planner.
        let mut bad = ask("new", "");
        if let Request::Plan { form, ticket, draft: d, .. } = &mut bad {
            (*form, *ticket, *d) = ("page".into(), "T".into(), Some(json!({})));
        }
        assert!(!again.request(&bad).ok);
        assert!(!again.request(&ask("launch", "p1")).ok);
        assert!(again.request(&ask("show", "")).error.unwrap().contains("no plan is open"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A realistic multi-PR task: translate support messages, across the
    /// API and the dashboard. Its plan has a spike first, two build stages
    /// and a release, three PRs, and four questions.
    fn translation_plan(plans: &Plans, dir: &std::path::Path) {
        let draft = json!({ "space": "msg-translation", "goal": "Translate support messages", "sessions": [
            { "repo": "/w/eyz/eyz-customer-support-api", "why": "the messages and the translation endpoint" },
            { "repo": "/w/eyz/eyz-customer-support-dashboard", "why": "the inbox's translate toggle" } ] });
        plans.change(|b| Ok(b.add(Form::Page, "Translate support messages into the agent's language", draft, |id| dir.join(id), 1).0)).unwrap();
        std::fs::create_dir_all(dir.join("p1")).unwrap();
        let mut predicted = ask("prs", "p1");
        if let Request::Plan { prs, .. } = &mut predicted {
            *prs = Some(translation_prs());
        }
        let r = plans.request(&predicted);
        assert!(r.ok, "{:?}", r.error);
    }

    /// The translation plan's three PRs, as its planner first predicts them.
    fn translation_prs() -> Value {
        json!({ "prs": [
                { "repo": "eyz-customer-support-api", "title": "Translations table", "files": ["db/migrations/0042_translations.sql"], "migration": true,
                  "checks": [{ "what": "It applies and rolls back", "how": "npm run db:migrate && npm run db:rollback", "evidence": "the output" }],
                  "edge_cases": [{ "case": "Rows exist on rollback", "checks": ["c1"] }], "outside": "nothing reads the table yet" },
                { "repo": "eyz-customer-support-api", "title": "POST /messages/:id/translate", "files": ["src/routes/translate.ts"], "after": [1],
                  "checks": [{ "what": "It translates and caches", "how": "npm test -- translate.spec.ts", "evidence": "the test output" }],
                  "edge_cases": [{ "case": "The provider times out", "checks": ["c1"] }], "outside": "only the dashboard will call it" },
                { "repo": "eyz-customer-support-dashboard", "title": "Translate toggle in the inbox", "files": ["src/inbox/Message.tsx"], "after": [2],
                  "checks": [{ "what": "The toggle shows the translation", "how": "open /inbox on dev and toggle a German message", "evidence": "a screenshot" }],
                  "edge_cases": [{ "case": "A message already in English", "checks": ["c1"] }], "outside": "a new component" } ] })
    }

    #[test]
    fn a_revision_gives_the_pr_that_opened_already_its_new_checks() {
        let dir = std::env::temp_dir().join(format!("tower-plans-checks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let given: Arc<Mutex<Vec<(String, String, Vec<String>)>>> = Arc::default();
        let g = given.clone();
        let planned_checks: PlannedChecks = Arc::new(move |k: &str, planned: &str, v: crate::prscore::Validation| {
            g.lock().unwrap().push((k.into(), planned.into(), v.checks.iter().map(|c| format!("{} {}", c.id, c.what)).collect()));
        });
        let plans = Plans::at(dir.join("plans.json"), Shared::new(State::new("off", "test", "test")), SendQueue::open()).giving_checks(planned_checks);
        translation_plan(&plans, &dir);
        assert!(lock(&given).is_empty(), "no PR opened yet");
        // PR 3 opened as #5, with the one check it had then.
        plans.remap("p1", 3, "eyz/eyz-customer-support-dashboard#5", false).unwrap();
        // The planner revises: PR 3 checks more (c2), after the PR opened.
        let mut v = translation_prs();
        v["prs"][2]["checks"].as_array_mut().unwrap().push(json!({ "what": "The toggle fits a small screen", "how": "open /inbox at 1280x720", "evidence": "a screenshot" }));
        let mut revised = ask("prs", "p1");
        if let Request::Plan { prs, .. } = &mut revised {
            *prs = Some(v);
        }
        let r = plans.request(&revised);
        assert!(r.ok, "{:?}", r.error);
        let want = ("eyz/eyz-customer-support-dashboard#5".to_string(), "p1#3".to_string(), vec!["c1 The toggle shows the translation".to_string(), "c2 The toggle fits a small screen".to_string()]);
        assert_eq!(*lock(&given), [want.clone()], "only the PR that opened, with the checks as revised");
        // At the start, the same again (the store keeps it when nothing changed).
        plans.give_all_checks();
        assert_eq!(lock(&given).last(), Some(&want));
        assert_eq!(lock(&given).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The planner's revision predicts a PR the tower found before it (and
    /// names it): through the PR store's door, that PR takes the prediction
    /// and its checks. One its words don't name is left as it is.
    #[test]
    fn a_revision_that_names_a_pr_found_before_it_gives_that_pr_its_prediction() {
        let dir = std::env::temp_dir().join(format!("tower-plans-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let linked: Arc<Mutex<Vec<(String, String, Vec<String>)>>> = Arc::default();
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let (l, a) = (linked.clone(), asked.clone());
        let found = |key: &str, title: &str| plans::Unmatched { key: key.into(), space: "caption-lanes".into(), repo: "acme/web".into(), base: "dev".into(), title: title.into() };
        let unmatched = vec![found("acme/web#5", "Player: the caption fade toggle"), found("acme/web#6", "Player: caption fade toggle styles")];
        let door = PrDoor {
            unmatched: Arc::new(move |space: &str| {
                a.lock().unwrap().push(space.to_string());
                unmatched.clone()
            }),
            link: Arc::new(move |k: &str, planned: &str, v: crate::prscore::Validation| l.lock().unwrap().push((k.into(), planned.into(), v.checks.iter().map(|c| format!("{} {}", c.id, c.what)).collect()))),
        };
        let plans = Plans::at(dir.join("plans.json"), Shared::new(State::new("off", "test", "test")), SendQueue::open()).linking(door);
        let draft = json!({ "space": "caption-lanes", "goal": "Captions follow speakers", "sessions": [{ "repo": "/w/acme/web", "why": "the player" }] });
        plans.change(|b| Ok(b.add(Form::Page, "Captions follow speakers", draft, |id| dir.join(id), 1).0)).unwrap();
        std::fs::create_dir_all(dir.join("p1")).unwrap();
        let prs = |changes: &str| {
            json!({ "prs": [
                { "repo": "web", "title": "Caption lanes per speaker", "files": ["src/player/lanes.ts"],
                  "checks": [{ "what": "Each speaker gets a lane", "how": "npm test -- lanes.test.ts", "evidence": "the test output" }],
                  "edge_cases": [{ "case": "One speaker only", "checks": ["c1"] }], "outside": "nothing else draws captions" },
                { "repo": "web", "title": "The caption fade toggle in the player", "changes": changes, "files": ["src/player/fade.ts"], "after": [1],
                  "checks": [{ "what": "The toggle turns the fade off", "how": "open the player on dev and toggle it", "evidence": "a screenshot" }],
                  "edge_cases": [{ "case": "No captions", "checks": ["c1"] }], "outside": "a new setting" } ] })
        };
        let revise = |v: Value| {
            let mut r = ask("prs", "p1");
            if let Request::Plan { prs, .. } = &mut r {
                *prs = Some(v);
            }
            let r = plans.request(&r);
            assert!(r.ok, "{:?}", r.error);
        };
        revise(prs("A toggle for the fade."));
        assert!(lock(&asked).is_empty(), "not launched yet: no space's PRs to ask for");
        plans.change(|b| {
            let p = b.plans.iter_mut().find(|p| p.id == "p1").unwrap();
            p.launched = Some("caption-lanes".into());
            Ok(p.clone())
        })
        .unwrap();
        // A revision that names no PR: nothing taken.
        revise(prs("A toggle for the fade."));
        assert_eq!((lock(&asked).clone(), lock(&linked).len()), (vec!["caption-lanes".to_string()], 0));
        // One that names #5 in PR 2's words: #5 takes it, and #6 (its words don't name it) doesn't.
        revise(prs("web #5: the toggle, opened before this revision."));
        assert_eq!(*lock(&linked), [("acme/web#5".to_string(), "p1#2".to_string(), vec!["c1 The toggle turns the fade off".to_string()])]);
        let b = lock(&plans.book);
        assert_eq!(b.get("p1").unwrap().prs[1].pr.as_deref(), Some("acme/web#5"));
        drop(b);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A PR is its prediction by the files it has now: two it moved don't count twice against it.
    /// Its score goes by where they were, too.
    #[test]
    fn a_pr_that_moves_files_is_still_its_prediction() {
        use crate::prs::tests::{fake_gh, serve};
        let gh = fake_gh("plans-moved");
        let dir = gh.parent().unwrap().to_path_buf();
        let plans = Plans::at(dir.join("plans.json"), Shared::new(State::new("off", "test", "test")), SendQueue::open());
        let draft = json!({ "space": "caption-lanes", "goal": "Captions follow speakers", "sessions": [{ "repo": "/w/acme/web", "why": "the player" }] });
        plans.change(|b| Ok(b.add(Form::Page, "Captions follow speakers", draft, |id| dir.join(id), 1).0)).unwrap();
        std::fs::create_dir_all(dir.join("p1")).unwrap();
        let mut r = ask("prs", "p1");
        if let Request::Plan { prs, .. } = &mut r {
            *prs = Some(json!({ "prs": [{ "repo": "web", "title": "Caption lanes per speaker", "files": ["src/player/lanes.ts", "src/player/fade.ts"],
                "checks": [{ "what": "Each speaker gets a lane", "how": "npm test -- lanes.test.ts", "evidence": "the test output" }],
                "edge_cases": [{ "case": "One speaker only", "checks": ["c1"] }], "outside": "nothing else draws captions" }] }));
        }
        assert!(plans.request(&r).ok);
        plans.change(|b| {
            let p = b.plans.iter_mut().find(|p| p.id == "p1").unwrap();
            p.launched = Some("caption-lanes".into());
            Ok(p.clone())
        })
        .unwrap();
        serve(&gh, 7, "OPEN", json!([]), "h1");
        let moved = |old: &str, new: &str| json!({ "filename": new, "previous_filename": old, "status": "renamed" });
        let files = [moved("src/auth/lanes.ts", "src/player/lanes.ts"), moved("src/old/fade.ts", "src/player/fade.ts"), json!({ "filename": "src/tidy.ts", "status": "modified" })];
        std::fs::write(dir.join("names-7.json"), json!({ "files": files }).to_string()).unwrap();
        // (Its title says nothing the plan does: only its files show it.)
        let pr = crate::prs::Pr { repo: "acme/web".into(), number: 7, base: "dev".into(), title: "Tidy up".into(), space: Some("caption-lanes".into()), state: "open".into(), ..Default::default() };
        let found = super::super::score_found(&plans, &gh, &pr, &[]);
        let score = found.score.unwrap();
        assert_eq!((score.planned.as_deref(), found.validation.map(|v| v.checks.len())), (Some("p1#1"), Some(1)));
        assert!(score.flags.contains(&"auth".to_string()), "{score:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn structure_of() -> Value {
        json!({
            "stages": [
                { "id": "s1", "title": "Provider spike", "kind": "spike", "done_when": "We know the provider's latency and cost for 1,000 messages",
                  "post": [{ "id": "c1", "what": "p95 latency under 800 ms", "how": "node scripts/spike-latency.js --n 1000", "evidence": "its p50/p95 output" }] },
                { "id": "s2", "title": "The API translates", "kind": "build", "after": ["s1"], "prs": [1, 2], "done_when": "POST /messages/:id/translate returns and caches a translation on dev",
                  "pre": [{ "id": "p1", "what": "The provider's key is in dev's secrets", "how": "aws secretsmanager describe-secret --secret-id dev/translate", "evidence": "its ARN" }],
                  "post": [{ "id": "c1", "what": "The endpoint answers on dev", "how": "curl -X POST https://api-dev/messages/42/translate", "evidence": "the JSON reply" }] },
                { "id": "s3", "title": "The inbox shows it", "kind": "build", "after": ["s2"], "prs": [3], "done_when": "An agent toggles a German message to English in the inbox on dev",
                  "post": [{ "id": "c1", "what": "The toggle works on dev", "how": "open /inbox on dev", "evidence": "a screenshot" }] },
                { "id": "s4", "title": "Release", "kind": "release", "after": ["s3"], "done_when": "dev is promoted to main and the toggle works on prod",
                  "post": [{ "id": "c1", "what": "It works on prod", "how": "open /inbox on prod", "evidence": "a screenshot" }] }
            ],
            "assumptions": [{ "id": "a1", "text": "Messages carry a language code", "check": "select count(*) from messages where lang is null", "by": "s2" }],
            "questions": [
                { "id": "q1", "text": "Cache translations for 30 days or forever?", "why": "storage against cost", "options": [{ "label": "30 days", "why": "bounded storage" }, { "label": "Forever", "why": "no repeat cost" }], "recommended": 0 },
                { "id": "q2", "text": "Which languages first?", "why": "the dashboard's language list", "options": [{ "label": "German and French" }, { "label": "All the provider has" }], "recommended": 0, "theirs": true, "stage": "s3" },
                { "id": "q3", "text": "Put the provider's API key in prod's secrets now?", "options": [{ "label": "Yes, now" }, { "label": "At release" }], "recommended": 1 },
                { "id": "q4", "text": "Name the toggle 'Translate' or 'Show in English'?", "options": [{ "label": "Translate" }, { "label": "Show in English" }], "recommended": 0 }
            ]
        })
    }

    /// p6 (2026-11-19): a version dropped q2, whose answer it had worked in,
    /// a later one listed it again (a new card), the next dropped it again,
    /// and its card answered "plan p6 has no question q2".
    #[test]
    fn the_planner_is_launched_by_its_name_and_shown_in_a_tab_of_its_own() {
        let p = Plan { id: "p7".into(), dir: "/w/plans/p7".into(), draft: json!({ "space": "watchlist-filter" }), ..Default::default() };
        let argv = vec!["claude".to_string(), "--append-system-prompt".into(), "x".into()];
        let args = planner_run_args(&p, &argv, "/bin/zsh");
        let at = |flag: &str| args.iter().position(|a| a == flag).map(|i| args[i + 1].as_str());
        // By its name, with its role and plan: the tower reads it, sends it notes and stops it by these.
        assert_eq!((at("--name"), at("--cwd")), (Some("tower-planner-p7"), Some("/w/plans/p7")));
        assert!(args.contains(&"--bg".to_string()) && args.contains(&"--no-parent".to_string()));
        let labels: Vec<&str> = args.iter().enumerate().filter(|(i, _)| *i > 0 && args[i - 1] == "--label").map(|(_, a)| a.as_str()).collect();
        assert_eq!(labels, ["tower.role=planner", "tower.plan=p7"]);
        assert!(crate::brain::brain_of(&json!({ "name": plans::planner_name("p7"), "labels": { "herdr.space": "sp1", "where": "M5 Pro / planner: watchlist-filter" } })).is_some(), "in a tab still the tower's own, never a session of the space");
        // Its tab: in the space planned when Herdr has it, else a space of its own (see `drive`).
        let w = |id: &str, name: &str, active: bool| crate::spaces::Window { id: id.into(), name: name.into(), folder: String::new(), machine: None, active };
        let windows = vec![w("sp1", "M5 Pro", true), w("sp2", "sandbox", false)];
        let t = plans::planner_tab("watchlist-filter", "t9", "/w/plans/p7", &windows).unwrap();
        assert_eq!((t.space, t.space_name.as_str(), t.name.as_str(), t.address.as_str(), t.dir.as_str()), (None, "planner: watchlist-filter", "planner: watchlist-filter", "t9", "/w/plans/p7"));
        let t = plans::planner_tab("Sandbox", "t9", "/w/plans/p7", &windows).unwrap();
        assert_eq!((t.space.as_deref(), t.space_name.as_str(), t.name.as_str()), (Some("sp2"), "sandbox", "planner: Sandbox"));
        // Herdr's window isn't open: no tab (it runs as before).
        assert!(plans::planner_tab("x", "t9", "/w/plans/p7", &[]).is_none());
        assert_eq!(plans::planner_tab_name(""), "planner");
        // Where a terminal's tab is, in `herdr-app ls`.
        let ls = json!({ "spaces": [
            { "id": "sp1", "tabs": [{ "id": "tb1", "terminals": [{ "terminal": "t1" }] }] },
            { "id": "sp2", "tabs": [{ "id": "tb2", "terminals": [] }, { "id": "adopt:tb:t9", "terminals": [{ "terminal": "t8" }, { "terminal": "t9" }] }] },
        ]});
        assert_eq!(plans::tab_of(&ls, "t9"), Some(("sp2".into(), "adopt:tb:t9".into())));
        assert_eq!(plans::tab_of(&ls, "t7"), None);
    }

    /// Herdr, as far as the planner's tab goes (as probed, 2026-12-18): a
    /// running terminal labelled `herdr.space=<id>` is adopted as a tab of
    /// that space a moment later, the window left as it is; `space.new
    /// --focus false` leaves the window as it is; a space goes with its last
    /// tab; `terminal.park` takes the tab away (the terminal runs on).
    struct FakeHerdr {
        shown: String,
        /// (space id, tab ids).
        spaces: Vec<(String, Vec<String>)>,
        calls: Vec<String>,
        /// The planner's `herdr.space` label.
        label: Option<String>,
        /// Where Herdr put the planner's tab (seen after `adopt_after` looks).
        tab: Option<(String, String)>,
        looks: std::cell::Cell<usize>,
        adopt_after: usize,
        /// Herdr never adopts it.
        adopt_never: bool,
        /// Herdr adopts it into this space instead.
        adopt_into: Option<String>,
        new_says_space: bool,
        label_fails: bool,
        rename_fails: bool,
        parked: bool,
    }

    impl FakeHerdr {
        fn new(shown: &str) -> FakeHerdr {
            let spaces = vec![(shown.to_string(), vec!["tb-work".to_string()]), ("sp2".into(), vec!["tb-other".into()])];
            FakeHerdr {
                shown: shown.into(),
                spaces,
                calls: vec![],
                label: None,
                tab: None,
                looks: Default::default(),
                adopt_after: 0,
                adopt_never: false,
                adopt_into: None,
                new_says_space: true,
                label_fails: false,
                rename_fails: false,
                parked: false,
            }
        }

        fn tabs(&self, space: &str) -> Option<Vec<String>> {
            self.spaces.iter().find(|(id, _)| id == space).map(|(_, t)| t.clone())
        }

        fn close(&mut self, tab: &str) {
            for (_, tabs) in self.spaces.iter_mut() {
                tabs.retain(|t| t != tab);
            }
            self.spaces.retain(|(_, tabs)| !tabs.is_empty());
            if self.tab.as_ref().is_some_and(|(_, t)| t == tab) {
                self.tab = None;
            }
        }

        /// Nothing moved the window, nor gave the planner a tab by showing a space.
        fn window_untouched(&self) -> bool {
            !self.calls.iter().any(|c| c.starts_with("space.select") || c.starts_with("terminal.keep") || c.starts_with("tab.select"))
        }
    }

    impl plans::PlannerHands for FakeHerdr {
        fn herdr(&mut self, args: &[String]) -> Result<Value> {
            self.calls.push(args.join(" "));
            let arg = |flag: &str| args.iter().position(|a| a == flag).map(|i| args[i + 1].clone()).unwrap_or_default();
            match args[0].as_str() {
                "space.new" => {
                    self.spaces.push(("sp-made".into(), vec!["tb-shell".into()]));
                    assert_eq!(arg("--focus"), "false", "the window is left as it is");
                    Ok(if self.new_says_space { json!({ "space": "sp-made", "tab": "tb-shell", "terminal": "t-shell" }) } else { json!({ "tab": "tb-shell" }) })
                }
                "space.select" => {
                    self.shown = arg("--id");
                    Ok(json!({ "ok": true }))
                }
                "tab.rename" if self.rename_fails => bail!("no such tab"),
                "terminal.park" => {
                    if let Some((_, tab)) = self.tab.clone() {
                        self.close(&tab);
                    }
                    self.parked = true;
                    Ok(json!({ "pending": true }))
                }
                "tab.close" => {
                    self.close(&arg("--id"));
                    Ok(json!({ "ok": true }))
                }
                _ => Ok(json!({ "ok": true })),
            }
        }

        fn label(&mut self, address: &str, kv: &str) -> Result<()> {
            self.calls.push(format!("label {address} {kv}"));
            if self.label_fails {
                bail!("no terminal {address}");
            }
            let (k, v) = kv.split_once('=').unwrap();
            assert_eq!(k, plans::LABEL_HERDR_SPACE);
            if v.is_empty() {
                self.label = None;
                return Ok(());
            }
            self.label = Some(v.to_string());
            let into = self.adopt_into.clone().unwrap_or_else(|| v.to_string());
            if !self.adopt_never
                && let Some((_, tabs)) = self.spaces.iter_mut().find(|(id, _)| *id == into)
            {
                let tab = format!("adopt:tb:{address}");
                tabs.push(tab.clone());
                self.tab = Some((into, tab));
            }
            Ok(())
        }

        fn tab_of(&self, _address: &str) -> Option<(String, String)> {
            self.looks.set(self.looks.get() + 1);
            self.tab.clone().filter(|_| self.looks.get() > self.adopt_after)
        }

        fn pause(&self) {}
    }

    /// 2026-12-18: a plan for a new space had its planner's tab put in the
    /// space the window showed, an existing space of other work; and giving
    /// a tab showed the space it went in for a while, where keys typed
    /// meanwhile could go.
    #[test]
    fn a_new_spaces_planner_gets_a_space_of_its_own_never_the_one_the_window_shows() {
        let w = |id: &str, name: &str, active: bool| crate::spaces::Window { id: id.into(), name: name.into(), folder: String::new(), machine: None, active };
        let windows = vec![w("sp-work", "billing-report", true), w("sp2", "sandbox", false)];
        let t = plans::planner_tab("recipe-search", "t9", "/w/plans/p3", &windows).unwrap();
        let drive = |h: &mut FakeHerdr| plans::drive(&t, h, 3);
        let work = Some(vec!["tb-work".to_string()]);
        let mut h = FakeHerdr::new("sp-work");
        let notes = drive(&mut h).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(h.tab, Some(("sp-made".into(), "adopt:tb:t9".into())), "its tab in the space made for it: {:?}", h.calls);
        assert_eq!(h.tabs("sp-work"), work, "the space the user looks at is as it was");
        assert_eq!(h.tabs("sp-made"), Some(vec!["adopt:tb:t9".to_string()]), "its shell closed: the space goes with the planner's tab");
        assert!(h.window_untouched() && h.shown == "sp-work", "never shown for it: {:?}", h.calls);
        assert_eq!(
            h.calls,
            [
                "space.new --name planner: recipe-search --focus false --folder /w/plans/p3",
                "label t9 herdr.space=sp-made",
                "tab.rename --id adopt:tb:t9 --name planner: recipe-search",
                "tab.close --id tb-shell --confirmed true",
            ]
        );
        // Herdr adopts it a moment later: looked for again.
        let mut h = FakeHerdr::new("sp-work");
        h.adopt_after = 2;
        drive(&mut h).unwrap();
        assert_eq!((h.tab.clone().map(|t| t.0), h.looks.get()), (Some("sp-made".into()), 3));
        // Never: the label off, the space made for it gone.
        let mut h = FakeHerdr::new("sp-work");
        h.adopt_never = true;
        assert!(drive(&mut h).is_err());
        assert_eq!((h.looks.get(), h.label.clone(), h.tabs("sp-made"), h.tabs("sp-work")), (3, None, None, work.clone()), "{:?}", h.calls);
        // In another space (the one the user looks at): taken away again.
        let mut h = FakeHerdr::new("sp-work");
        h.adopt_into = Some("sp-work".into());
        assert!(drive(&mut h).is_err());
        assert!(h.parked && h.tab.is_none() && h.label.is_none(), "{:?}", h.calls);
        assert_eq!((h.tabs("sp-work"), h.tabs("sp-made")), (work.clone(), None));
        // Herdr made a space but didn't say which: its shell closed, no label.
        let mut h = FakeHerdr::new("sp-work");
        h.new_says_space = false;
        assert!(drive(&mut h).is_err());
        assert!(h.tabs("sp-made").is_none() && h.label.is_none() && !h.calls.iter().any(|c| c.starts_with("label")), "{:?}", h.calls);
        // The label can't be set: the space made for it goes.
        let mut h = FakeHerdr::new("sp-work");
        h.label_fails = true;
        assert!(drive(&mut h).is_err());
        assert!(h.tabs("sp-made").is_none() && h.tab.is_none(), "{:?}", h.calls);
        // The rename fails: its tab stays, and that is said.
        let mut h = FakeHerdr::new("sp-work");
        h.rename_fails = true;
        assert_eq!(drive(&mut h).unwrap().len(), 1);
        assert_eq!(h.tabs("sp-made"), Some(vec!["adopt:tb:t9".to_string()]));
        // A plan for a space there is: its tab there, no space made, nothing closed.
        let t = plans::planner_tab("sandbox", "t9", "/w/plans/p3", &windows).unwrap();
        let mut h = FakeHerdr::new("sp-work");
        plans::drive(&t, &mut h, 3).unwrap();
        assert_eq!(h.calls, ["label t9 herdr.space=sp2", "tab.rename --id adopt:tb:t9 --name planner: sandbox"]);
        assert_eq!((h.tabs("sp2"), h.shown.as_str()), (Some(vec!["tb-other".to_string(), "adopt:tb:t9".to_string()]), "sp-work"));
        let mut h = FakeHerdr::new("sp-work");
        h.adopt_never = true;
        assert!(plans::drive(&t, &mut h, 3).is_err());
        assert_eq!((h.label.clone(), h.tabs("sp2")), (None, Some(vec!["tb-other".to_string()])), "the space planned is left as it was");
    }

    #[test]
    fn a_card_follows_its_question_across_versions_and_goes_when_the_question_does() {
        use crate::daemon::decisions::{Carry, Decisions};
        let dir = std::env::temp_dir().join(format!("tower-plans-follow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shared = Shared::new(State::new("off", "test", "test"));
        let decisions = Decisions::new(shared.clone());
        let brain: BrainNote = Arc::new(|_: &str| true);
        let plans = Plans::at(dir.join("plans.json"), shared.clone(), SendQueue::open()).wired(decisions.clone(), Arc::new(|_: &str| None), brain).brain_within(60_000);
        translation_plan(&plans, &dir);
        let q = |id: &str, text: &str| json!({ "id": id, "text": text, "options": [{ "label": "Yes, now" }, { "label": "At release" }], "theirs": true });
        let (cache, langs, key) = ("Cache translations for 30 days or forever?", "Which languages first?", "Put the provider's API key in prod's secrets now?");
        let version = |questions: Vec<Value>| {
            let mut v = structure_of();
            v["questions"] = json!(questions);
            let mut st = ask("stages", "p1");
            if let Request::Plan { body, .. } = &mut st {
                *body = Some(v);
            }
            let r = plans.request(&st);
            assert!(r.ok, "{:?}", r.error);
            shared.get().plan.unwrap()
        };
        let card_of = |v: &Value, id: &str| v["questions"].as_array().unwrap().iter().find(|x| x["id"] == id).and_then(|x| x["card"].as_str()).map(String::from);
        let open_keys = || -> Vec<String> {
            let mut k: Vec<String> = decisions.list(None, false)["decisions"].as_array().unwrap().iter().map(|d| decisions.get(d["id"].as_str().unwrap()).unwrap().key).collect();
            k.sort();
            k
        };
        let asks = crate::daemon::asks::Asks::new(shared.clone(), Arc::new(crate::daemon::lan::hub::Hub::default()), "normal");
        let send = |_: &str, _: &str| -> Result<Value> { panic!("nothing is sent to a session") };
        let agenda = |_: &crate::agenda::Cmd| crate::protocol::Response { ok: true, error: None, state: None };
        let reopen = |_: &crate::reopen::Pick| -> Result<Value> { panic!("no reopen") };
        let accounts = |_: bool| -> Result<Value> { panic!("no accounts") };
        let planned = |plan: &str, what: &str, a: &str| plans.from_card(plan, what, a);
        let carry = Carry { asks: &asks, send: &send, agenda: &agenda, reopen: &reopen, accounts: &accounts, plan: &planned };

        // Version 1: three questions, each the user's: three cards.
        let v1 = version(vec![q("q1", cache), q("q2", langs), q("q3", key)]);
        assert_eq!(open_keys(), ["plan:p1:q1", "plan:p1:q2", "plan:p1:q3"]);
        let (c1, c2, c3) = (card_of(&v1, "q1").unwrap(), card_of(&v1, "q2").unwrap(), card_of(&v1, "q3").unwrap());
        // The user answers q2 on its card.
        decisions.answer_with(&c2, &json!({ "choice": 0 }), true, &carry).unwrap();
        assert_eq!(open_keys(), ["plan:p1:q1", "plan:p1:q3"]);

        // Version 2: q2 worked in and dropped, q3 renumbered as q2. Its card follows it; nothing new is asked.
        let v2 = version(vec![q("q1", cache), q("q2", key)]);
        assert_eq!(card_of(&v2, "q2").as_deref(), Some(c3.as_str()), "the API key question keeps its card");
        assert_eq!(open_keys(), ["plan:p1:q1", "plan:p1:q2"]);
        assert_eq!(decisions.get(&c3).unwrap().key, "plan:p1:q2");

        // Version 3: the languages question back as q5 (its answer kept: no card), q1 gone for good.
        let v3 = version(vec![q("q2", key), q("q5", langs)]);
        let q5 = v3["questions"].as_array().unwrap().iter().find(|x| x["id"] == "q5").unwrap().clone();
        assert_eq!((q5["status"].as_str(), q5["answer"].as_str()), (Some("answered"), Some("Yes, now")), "answered before: not asked again");
        assert_eq!(open_keys(), ["plan:p1:q2"], "q1's card is over with it");
        let gone = decisions.get(&c1).unwrap();
        assert_eq!((gone.state, gone.answer.as_str()), (crate::decisions::State::Stopped, "the plan no longer asks it"));

        // The moved card's answer lands on the question it asks now.
        let v = decisions.answer_with(&c3, &json!({ "choice": 1 }), true, &carry).unwrap();
        assert_eq!((v["state"].as_str(), v["plan"]["question"].as_str(), v["plan"]["answer"].as_str()), (Some("answered"), Some("q2"), Some("At release")));
        let shown = shared.get().plan.unwrap();
        let q2 = shown["questions"].as_array().unwrap().iter().find(|x| x["id"] == "q2").unwrap().clone();
        assert_eq!((q2["text"].as_str(), q2["status"].as_str()), (Some(key), Some("answered")));
        assert!(open_keys().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plans_questions_are_answered_through_the_tower_and_written_back_and_a_stage_is_done_only_when_its_checks_pass() {
        use crate::daemon::decisions::{Carry, Decisions};
        let dir = std::env::temp_dir().join(format!("tower-plans-v2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shared = Shared::new(State::new("off", "test", "test"));
        let decisions = Decisions::new(shared.clone());
        let notes: Arc<Mutex<Vec<String>>> = Arc::default();
        let heard = notes.clone();
        let brain: BrainNote = Arc::new(move |t: &str| {
            heard.lock().unwrap().push(t.to_string());
            true
        });
        // PR 1 opened as #7, all its checks passed; PR 2 as #8, one check not reported yet.
        let pr_checks: PrChecks = Arc::new(|key: &str| {
            let c = |status: &str| crate::prscore::Check { id: "c1".into(), status: status.into(), ..Default::default() };
            match key {
                "eyz/api#7" => Some(crate::prscore::Validation { checks: vec![c(crate::prscore::PASSED)], edge_cases: vec![] }),
                "eyz/api#8" => Some(crate::prscore::Validation { checks: vec![c(crate::prscore::PLANNED)], edge_cases: vec![] }),
                _ => None,
            }
        });
        let plans = Plans::at(dir.join("plans.json"), shared.clone(), SendQueue::open()).wired(decisions.clone(), pr_checks, brain).brain_within(300);
        translation_plan(&plans, &dir);

        // A stage that waits for one after it, or names a PR the plan hasn't, is refused.
        let mut bad = ask("stages", "p1");
        if let Request::Plan { body, .. } = &mut bad {
            let mut v = structure_of();
            v["stages"][1]["prs"] = json!([9]);
            *body = Some(v);
        }
        assert!(plans.request(&bad).error.unwrap().contains("no PR 9"));

        // The structure: q2 is the user's (the planner says so), q3 by the tower's rule (prod, secrets);
        // q1 and q4 go to the brain.
        let mut st = ask("stages", "p1");
        if let Request::Plan { body, .. } = &mut st {
            *body = Some(structure_of());
        }
        let r = plans.request(&st);
        assert!(r.ok, "{:?}", r.error);
        let shown = shared.get().plan.unwrap();
        let status = |v: &Value, q: usize| v["questions"][q]["status"].as_str().unwrap_or("").to_string();
        assert_eq!((status(&shown, 0), status(&shown, 1), status(&shown, 2), status(&shown, 3)), ("with-tower".into(), "asked".into(), "asked".into(), "with-tower".into()));
        assert_eq!(shown["open_questions"], 4);
        let queue = decisions.list(None, false);
        let mut cards: Vec<&str> = queue["decisions"].as_array().unwrap().iter().map(|d| d["title"].as_str().unwrap()).collect();
        cards.sort();
        assert_eq!(cards, ["Put the provider's API key in prod's secrets now?", "Which languages first?"]);
        let q2_card = shown["questions"][1]["card"].as_str().unwrap().to_string();
        let d = decisions.get(&q2_card).unwrap();
        assert_eq!((d.why.as_str(), d.space.as_deref(), d.options.iter().filter(|o| o.pick).map(|o| o.label.as_str()).collect::<Vec<_>>()), ("plan", Some("msg-translation"), vec!["German and French"]));
        assert!(d.detail.contains("It holds up stage s3"));
        let mut waited = 0;
        while notes.lock().unwrap().len() < 2 && waited < 100 {
            std::thread::sleep(Duration::from_millis(20));
            waited += 1;
        }
        let mut said = notes.lock().unwrap().clone();
        said.sort();
        assert_eq!(said.len(), 2, "q1 and q4 to the brain");
        assert!(said[0].starts_with("[plan-question] p1 q1 ") && said[0].contains("\"recommended\":\"30 days\"") && said[0].contains("plan answer p1 q1"));

        // The brain answers q1 as routine: written back, no card.
        let mut a1 = ask("answer", "p1");
        if let Request::Plan { body, .. } = &mut a1 {
            *body = Some(json!({ "question": "q1", "answer": "30 days: the planner's pick, storage stays bounded", "by": "tower" }));
        }
        let r = plans.request(&a1);
        assert!(r.ok, "{:?}", r.error);
        // The user answers q2 on its card (Mac or phone): written into the plan, the card closed.
        let asks = crate::daemon::asks::Asks::new(shared.clone(), Arc::new(crate::daemon::lan::hub::Hub::default()), "normal");
        let send = |_: &str, _: &str| -> Result<Value> { panic!("nothing is sent to a session") };
        let agenda = |_: &crate::agenda::Cmd| crate::protocol::Response { ok: true, error: None, state: None };
        let reopen = |_: &crate::reopen::Pick| -> Result<Value> { panic!("no reopen") };
        let accounts = |_: bool| -> Result<Value> { panic!("no accounts") };
        let planned = |plan: &str, q: &str, a: &str| plans.answer(plan, q, a, "you");
        let carry = Carry { asks: &asks, send: &send, agenda: &agenda, reopen: &reopen, accounts: &accounts, plan: &planned };
        let v = decisions.answer_with(&q2_card, &json!({ "choice": 0 }), true, &carry).unwrap();
        assert_eq!((v["state"].as_str(), v["plan"]["answer"].as_str()), (Some("answered"), Some("German and French")));
        // q3 in the user's own words.
        let q3_card = shared.get().plan.unwrap()["questions"][2]["card"].as_str().unwrap().to_string();
        decisions.answer_with(&q3_card, &json!({ "other": "At release, and I'll add it myself" }), true, &carry).unwrap();
        // q4: no word from the brain in time: the user's card.
        let mut waited = 0;
        while status(&shared.get().plan.unwrap(), 3) != "asked" && waited < 50 {
            std::thread::sleep(Duration::from_millis(50));
            waited += 1;
        }
        let shown = shared.get().plan.unwrap();
        assert_eq!(status(&shown, 3), "asked", "the brain said nothing in time");
        assert_eq!(shown["open_questions"], 1);
        // Launch waits for it.
        assert!(plans::no_open_questions("p1", &shown).unwrap_err().to_string().contains("q4 (Name the toggle"));
        // The brain hands it on instead of answering after all: no second card; then the CLI answers it.
        let mut a4 = ask("answer", "p1");
        if let Request::Plan { body, .. } = &mut a4 {
            *body = Some(json!({ "question": "q4", "answer": "Show in English" }));
        }
        assert!(plans.request(&a4).ok);
        let shown = shared.get().plan.unwrap();
        let answered: Vec<(String, String, String)> = shown["questions"].as_array().unwrap().iter().map(|q| (q["id"].as_str().unwrap().into(), q["by"].as_str().unwrap().into(), q["answer"].as_str().unwrap().into())).collect();
        assert_eq!(
            answered,
            [
                ("q1".to_string(), "tower".to_string(), "30 days: the planner's pick, storage stays bounded".to_string()),
                ("q2".into(), "you".into(), "German and French".into()),
                ("q3".into(), "you".into(), "At release, and I'll add it myself".into()),
                ("q4".into(), "you".into(), "Show in English".into())
            ]
        );
        assert_eq!(decisions.list(None, false)["count"], 0, "every card closed with its answer");
        assert!(plans::no_open_questions("p1", &shown).is_ok());
        // A rewrite of the stages keeps the answers.
        assert!(plans.request(&st).ok);
        assert_eq!(shared.get().plan.unwrap()["open_questions"], 0);

        // Stages: s1 active; done only once its check passed with evidence.
        let stage = |n: usize| shared.get().plan.unwrap()["stages"][n]["state"].as_str().unwrap().to_string();
        assert_eq!((stage(0), stage(1), stage(2), stage(3)), ("active".into(), "waiting".into(), "waiting".into(), "waiting".into()));
        let check = |sid: &str, c: &str, status: &str, ev: &str| {
            let mut r = ask("check", "p1");
            if let Request::Plan { body, .. } = &mut r {
                *body = Some(json!({ "stage": sid, "check": c, "status": status, "evidence": ev }));
            }
            plans.request(&r)
        };
        assert!(check("s1", "c1", "passed", "").error.unwrap().contains("give its evidence"), "no evidence, no pass");
        assert!(check("s1", "c9", "passed", "x").error.unwrap().contains("no planned check"));
        let r = check("s1", "c1", "passed", "p50 310 ms, p95 640 ms over 1,000 messages");
        let v = r.state.unwrap();
        assert_eq!((v["state"].as_str(), v["progress"]["done"].as_u64()), (Some("done"), Some(1)));
        // s2: its pre-check first; then its own check passed, but PR 2's checks haven't: not done.
        assert_eq!(stage(1), "ready");
        check("s2", "p1", "passed", "arn:aws:secretsmanager:eu-central-1:dev/translate");
        assert_eq!(stage(1), "active");
        check("s2", "c1", "passed", "{\"text\":\"Hello\"}");
        assert_eq!(stage(1), "active", "its PRs haven't opened");
        plans
            .change(|b| {
                let p = b.plans.iter_mut().find(|p| p.id == "p1").unwrap();
                (p.prs[0].pr, p.prs[1].pr) = (Some("eyz/api#7".into()), Some("eyz/api#8".into()));
                Ok(p.clone())
            })
            .unwrap();
        assert_eq!(stage(1), "active", "PR #8's check isn't reported yet");
        // A failed check: failing.
        check("s3", "c1", "failed", "the toggle shows the original text");
        assert_eq!(stage(2), "failing");
        let shown = shared.get().plan.unwrap();
        assert_eq!((shown["progress"]["stages"].as_u64(), shown["progress"]["done"].as_u64(), shown["progress"]["at"].as_u64()), (Some(4), Some(1), Some(2)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_critic_reads_the_draft_before_its_questions_go_out_a_spike_feeds_a_revision_and_handoffs_feed_findings() {
        use crate::daemon::decisions::Decisions;
        let dir = std::env::temp_dir().join(format!("tower-plans-s3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shared = Shared::new(State::new("off", "test", "test"));
        let decisions = Decisions::new(shared.clone());
        let notes: Arc<Mutex<Vec<String>>> = Arc::default();
        let heard = notes.clone();
        let brain: BrainNote = Arc::new(move |t: &str| {
            heard.lock().unwrap().push(t.to_string());
            true
        });
        let read: Arc<Mutex<Vec<String>>> = Arc::default();
        let prompts = read.clone();
        let critic: CriticCall = Arc::new(move |prompt: &str| {
            prompts.lock().unwrap().push(prompt.to_string());
            Ok(r#"{"gaps": ["Stage s3's check needs a named message id", "Nobody checks the provider's EU data residency"]}"#.into())
        });
        let tasks: StageTasks = Arc::new(|plan: &str| if plan == "p1" { vec![("s2".into(), json!({ "id": "a9.1", "title": "The endpoint", "state": "running", "session": "t5" }))] } else { vec![] });
        let plans = Plans::at(dir.join("plans.json"), shared.clone(), SendQueue::open()).wired(decisions.clone(), Arc::new(|_: &str| None), brain).reviewed(critic, tasks).brain_within(60_000);
        translation_plan(&plans, &dir);
        std::fs::write(dir.join("p1/plan.md"), "# Plan · msg-translation\n\nThe stages, the questions.").unwrap();
        // The stages before the plan is published: its questions wait for the critic.
        let mut st = ask("stages", "p1");
        if let Request::Plan { body, .. } = &mut st {
            *body = Some(structure_of());
        }
        assert!(plans.request(&st).ok);
        let status = |q: usize| shared.get().plan.unwrap()["questions"][q]["status"].as_str().unwrap_or("").to_string();
        assert_eq!((status(0), status(1)), ("open".into(), "open".into()), "nothing goes out before the critic reads it");
        assert_eq!(decisions.list(None, false)["count"], 0);
        // Published: the critic reads it, its gaps are kept, then the questions go out.
        let mut published = ask("published", "p1");
        if let Request::Plan { url, .. } = &mut published {
            *url = "https://claude.ai/artifact/plan".into();
        }
        assert!(plans.request(&published).ok);
        let mut waited = 0;
        while status(1) != "asked" && waited < 100 {
            std::thread::sleep(Duration::from_millis(20));
            waited += 1;
        }
        let shown = shared.get().plan.unwrap();
        assert_eq!((shown["critic"]["status"].as_str(), shown["critic"]["gaps"].as_array().map(Vec::len)), (Some("done"), Some(2)));
        assert!(read.lock().unwrap()[0].contains("\"done_when\": \"We know the provider's latency and cost for 1,000 messages\"") && read.lock().unwrap()[0].contains("The stages, the questions."));
        assert_eq!((status(0), status(1)), ("with-tower".into(), "asked".into()), "after the critic, as before");
        // Read once: published again, no second read.
        assert!(plans.request(&published).ok);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(read.lock().unwrap().len(), 1);
        // Each stage shows its agenda tasks.
        assert_eq!(shared.get().plan.unwrap()["stages"][1]["tasks"][0]["id"], "a9.1");

        // Launched; the spike's checks pass: it is done, and the build stage waits until its findings are taken in.
        for q in ["q1", "q2", "q3", "q4"] {
            plans.answer("p1", q, "ok", "you").unwrap();
        }
        let mut close = ask("close", "p1");
        if let Request::Plan { launched, .. } = &mut close {
            *launched = Some("msg-translation".into());
        }
        assert!(plans.request(&close).ok);
        plans.follow_stages();
        let check = |sid: &str, c: &str| {
            let mut r = ask("check", "p1");
            if let Request::Plan { body, .. } = &mut r {
                *body = Some(json!({ "stage": sid, "check": c, "status": "passed", "evidence": "p95 640 ms" }));
            }
            assert!(plans.request(&r).ok);
        };
        check("s1", "c1");
        check("s2", "p1");
        plans.follow_stages();
        let live = |n: usize| shared.get().plans_live[0]["stages"][n]["state"].as_str().unwrap_or("").to_string();
        assert_eq!((live(0), live(1)), ("done".into(), "waiting".into()), "s2 waits for the spike's findings to be taken in");
        let v = shared.get().plans_live[0].clone();
        assert_eq!(v["spikes_pending"], json!(["s1"]));
        assert!(v["findings"][0]["text"].as_str().unwrap().starts_with("Spike s1 (Provider spike) is done. post c1: p95 640 ms. Take in what it found"));
        let mut waited = 0;
        while !notes.lock().unwrap().iter().any(|n| n.starts_with("[plan-stage] p1 s1 done")) && waited < 100 {
            std::thread::sleep(Duration::from_millis(20));
            waited += 1;
        }
        assert!(notes.lock().unwrap().iter().any(|n| n.starts_with("[plan-stage] p1 s1 done: Provider spike") && n.contains("Next: s2 (The API translates)")));
        // The planner says nothing changes: s2 goes on.
        let mut keep = ask("keep", "p1");
        if let Request::Plan { text, .. } = &mut keep {
            *text = "640 ms is within the 800 ms budget".into();
        }
        assert!(plans.request(&keep).ok);
        assert_eq!(live(1), "active");
        assert_eq!(shared.get().plans_live[0]["revisions"][0]["status"], "kept");

        // A session's turn ends with a Handoff block: its findings and what is uncertain become the plan's findings, once.
        let said = "Done with the endpoint.\n\nHandoff a9.1 · plan p1 · stage s2\nStatus: partial\nDone: the endpoint\nEvidence: 6 tests passed\nLeft: the backfill\nUncertain: the provider's rate limit at 50 rps\nFindings:\n- split-pr: the backfill is a PR of its own\nNeeds: nothing\nNext: the backfill PR";
        let out = plans.handoff("t5", said).unwrap();
        assert_eq!(out["findings"].as_array().map(Vec::len), Some(2));
        assert!(plans.handoff("t5", said).is_none(), "read once");
        let f: Vec<(String, String, String)> = shared.get().plans_live[0]["findings"].as_array().unwrap().iter().skip(1).map(|f| (f["kind"].as_str().unwrap().into(), f["text"].as_str().unwrap().into(), f["session"].as_str().unwrap().into())).collect();
        assert_eq!(f, [("split-pr".to_string(), "the backfill is a PR of its own".to_string(), "t5".to_string()), ("risk".into(), "Uncertain: the provider's rate limit at 50 rps".into(), "t5".into())]);
        assert!(plans.handoff("t6", "Handoff x · plan p9 · stage s1\nStatus: done").is_none(), "a plan the tower doesn't have");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_live_plan_is_revised_from_findings_small_changes_by_themselves_big_ones_on_the_users_word() {
        use crate::daemon::decisions::{Carry, Decisions};
        let dir = std::env::temp_dir().join(format!("tower-plans-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shared = Shared::new(State::new("off", "test", "test"));
        let decisions = Decisions::new(shared.clone());
        let notes: Arc<Mutex<Vec<String>>> = Arc::default();
        let heard = notes.clone();
        let brain: BrainNote = Arc::new(move |t: &str| {
            heard.lock().unwrap().push(t.to_string());
            true
        });
        let plans = Plans::at(dir.join("plans.json"), shared.clone(), SendQueue::open()).wired(decisions.clone(), Arc::new(|_: &str| None), brain).brain_within(60_000);
        translation_plan(&plans, &dir);
        let mut st = ask("stages", "p1");
        if let Request::Plan { body, .. } = &mut st {
            let mut v = structure_of();
            v["questions"] = json!([]);
            *body = Some(v);
        }
        assert!(plans.request(&st).ok);
        // Launched: the plan stays, live, as its space's.
        let mut close = ask("close", "p1");
        if let Request::Plan { launched, .. } = &mut close {
            *launched = Some("msg-translation".into());
        }
        assert!(plans.request(&close).ok);
        let state = shared.get();
        assert!(state.plan.is_none(), "no plan being written");
        assert_eq!((state.plans_live.len(), state.plans_live[0]["status"].as_str(), state.plans_live[0]["version"].as_u64()), (1, Some("live"), Some(1)));

        // A session finds an assumption wrong: the assumption is broken, the finding kept and told.
        let mut wrong = ask("assume", "p1");
        if let Request::Plan { body, .. } = &mut wrong {
            *body = Some(json!({ "assumption": "a1", "status": "broken", "evidence": "1,204 messages have no lang: imported tickets", "session": "t5" }));
        }
        let r = plans.request(&wrong);
        assert!(r.ok, "{:?}", r.error);
        let v = r.state.unwrap();
        assert_eq!((v["assumption"]["status"].as_str(), v["finding"]["id"].as_str(), v["finding"]["kind"].as_str(), v["told"].as_str()), (Some("broken"), Some("f1"), Some("assumption-wrong"), Some("the user, with their next request")));
        assert!(!notes.lock().unwrap().iter().any(|n| n.starts_with("[plan-finding]")), "no note of its own");
        assert!(plans.waiting(None).unwrap().0.contains("f1 (assumption-wrong): 1,204 messages have no lang"));
        // And a PR that has to split.
        let mut split = ask("finding", "p1");
        if let Request::Plan { body, .. } = &mut split {
            *body = Some(json!({ "kind": "split-pr", "text": "The endpoint and the language backfill are two PRs", "stage": "s2" }));
        }
        assert_eq!(plans.request(&split).state.unwrap()["finding"]["id"], "f2");

        // A small revision: s2 gets a check for the backfill. Applied by itself, version 2, f2 taken in.
        let revise = |v: Value, why: &str, findings: &[&str]| {
            let mut r = ask("revise", "p1");
            if let Request::Plan { body, text, .. } = &mut r {
                *body = Some(json!({ "structure": v, "findings": findings }));
                *text = why.into();
            }
            plans.request(&r)
        };
        let mut v = structure_of();
        v["questions"] = json!([]);
        v["stages"][1]["post"].as_array_mut().unwrap().push(json!({ "id": "c2", "what": "Every message has a language", "how": "select count(*) from messages where lang is null", "evidence": "0" }));
        let r = revise(v.clone(), "The backfill gets its own check", &["f2"]);
        assert!(r.ok, "{:?}", r.error);
        let out = r.state.unwrap();
        assert_eq!((out["revision"]["size"].as_str(), out["revision"]["status"].as_str(), out["version"].as_u64()), (Some("small"), Some("applied"), Some(2)));
        assert_eq!(out["revision"]["changes"][0], "Stage s2 gets a post check c2: Every message has a language");
        let live = shared.get().plans_live[0].clone();
        assert_eq!((live["findings"][1]["revision"].as_u64(), live["stages"][1]["post"].as_array().map(Vec::len)), (Some(1), Some(2)));
        assert!(revise(v.clone(), "again", &[]).error.unwrap().contains("nothing changes"));

        // A big one: s2's done-when grows with the backfill (f1). A card with the diff; nothing applied yet.
        let mut big = v.clone();
        big["stages"][1]["done_when"] = json!("The endpoint answers on dev and every message has a language");
        let out = revise(big.clone(), "Imported tickets have no language: backfill them first", &["f1"]).state.unwrap();
        assert_eq!((out["revision"]["size"].as_str(), out["revision"]["status"].as_str(), out["version"].as_u64()), (Some("big"), Some("proposed"), Some(2)));
        let card = out["card"].as_str().unwrap().to_string();
        let d = decisions.get(&card).unwrap();
        assert_eq!(d.title, "Change the plan: Imported tickets have no language: backfill them first?");
        assert!(d.detail.contains("version 2 → 3") && d.detail.contains("Stage s2 is done when: The endpoint answers on dev and every message has a language") && d.detail.contains("From finding f1"), "{}", d.detail);
        assert!(revise(v.clone(), "another", &[]).error.unwrap().contains("one at a time"));
        assert_eq!(shared.get().plans_live[0]["stages"][1]["done_when"], "POST /messages/:id/translate returns and caches a translation on dev");
        // The user applies it on the card: version 3.
        let asks = crate::daemon::asks::Asks::new(shared.clone(), Arc::new(crate::daemon::lan::hub::Hub::default()), "normal");
        let send = |_: &str, _: &str| -> Result<Value> { panic!("nothing is sent to a session") };
        let agenda = |_: &crate::agenda::Cmd| crate::protocol::Response { ok: true, error: None, state: None };
        let reopen = |_: &crate::reopen::Pick| -> Result<Value> { panic!("no reopen") };
        let accounts = |_: bool| -> Result<Value> { panic!("no accounts") };
        let planned = |plan: &str, what: &str, a: &str| plans.from_card(plan, what, a);
        let carry = Carry { asks: &asks, send: &send, agenda: &agenda, reopen: &reopen, accounts: &accounts, plan: &planned };
        plans.change(|b| {
            b.plans[0].spikes_pending = vec!["s1".into()];
            Ok(b.plans[0].clone())
        })
        .unwrap();
        let v3 = decisions.answer_with(&card, &json!({ "choice": 0 }), true, &carry).unwrap();
        assert!(shared.get().plans_live[0]["spikes_pending"].as_array().is_none_or(|a| a.is_empty()), "a big revision applied takes the spike in");
        assert_eq!((v3["plan"]["applied"].as_bool(), v3["plan"]["version"].as_u64()), (Some(true), Some(3)));
        let live = shared.get().plans_live[0].clone();
        assert_eq!((live["version"].as_u64(), live["stages"][1]["done_when"].as_str(), live["revisions"][1]["status"].as_str()), (Some(3), Some("The endpoint answers on dev and every message has a language"), Some("applied")));
        assert_eq!(live["findings"][0]["revision"], 2);
        // Another big one (dropping s4's check), kept out by the user: the plan stays at version 3.
        let mut drop = big.clone();
        drop["stages"][3]["post"][0]["id"] = json!("c9");
        let out = revise(drop, "Release check by hand", &[]).state.unwrap();
        let card = out["card"].as_str().unwrap().to_string();
        let kept = decisions.answer_with(&card, &json!({ "choice": 1 }), true, &carry).unwrap();
        assert_eq!((kept["plan"]["applied"].as_bool(), kept["plan"]["version"].as_u64()), (Some(false), Some(3)));
        assert_eq!(shared.get().plans_live[0]["revisions"][2]["status"], "rejected");
        assert_eq!(decisions.list(None, false)["count"], 0);
        // Republished (the planner revised its page): still live; a live planner's first task names the findings that wait.
        let mut again = ask("published", "p1");
        if let Request::Plan { url, .. } = &mut again {
            *url = "https://claude.ai/artifact/plan".into();
        }
        assert!(plans.request(&again).ok);
        assert_eq!(shared.get().plans_live[0]["status"], "live");
        plans.found("p1", "risk", "The provider throttles at 50 rps", "s2", "", "t5").unwrap();
        let p = lock(&plans.book).get("p1").cloned().unwrap();
        assert!(plans::first_task(&p, "/bin/tower").contains("Findings waiting: f3 (risk): The provider throttles at 50 rps"), "{}", plans::first_task(&p, "/bin/tower"));
        // Closed for good: a card of it still in the queue is over.
        let mut fresh_q = v.clone();
        fresh_q["questions"] = json!([{ "id": "q9", "text": "Which reviewer?", "theirs": true }]);
        revise(fresh_q, "A reviewer to name", &[]);
        assert_eq!(decisions.list(None, false)["count"], 1, "its question went out");
        // A new plan being written leaves the live one live.
        plans.change(|b| Ok(b.add(Form::Page, "Another", draft(), |id| dir.join(id), 9).0)).unwrap();
        assert_eq!((shared.get().plans_live.len(), shared.get().plan.unwrap()["id"].as_str()), (1, Some("p2")));
        assert!(plans.request(&ask("close", "p1")).ok);
        assert_eq!(decisions.list(None, false)["count"], 0, "closing the plan takes its cards out");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Starts the planner of `p` in a hidden Herdr terminal: its folder written
/// first. Returns its address.
/// Herdr, as `plans::drive` drives it for the planner's tab.
struct RealHands;

impl plans::PlannerHands for RealHands {
    fn herdr(&mut self, args: &[String]) -> Result<Value> {
        let o = std::process::Command::new(config::herdr_app_bin()).arg("do").args(args).stdin(std::process::Stdio::null()).output()?;
        let v: Value = serde_json::from_slice(&o.stdout).unwrap_or_default();
        match v.get("error") {
            Some(e) => bail!("herdr-app {}: {}", args.first().map(String::as_str).unwrap_or(""), e.as_str().unwrap_or("")),
            None => Ok(v),
        }
    }

    fn label(&mut self, address: &str, kv: &str) -> Result<()> {
        let out = hc::run(&["label", address, kv])?;
        if out.code != 0 {
            bail!("hc label: {}{}", out.stderr.trim(), out.stdout.trim());
        }
        Ok(())
    }

    fn tab_of(&self, address: &str) -> Option<(String, String)> {
        let out = std::process::Command::new(config::herdr_app_bin()).arg("ls").stdin(std::process::Stdio::null()).output().ok()?;
        plans::tab_of(&serde_json::from_slice(&out.stdout).ok()?, address)
    }

    fn pause(&self) {
        thread::sleep(Duration::from_millis(250));
    }
}

/// Gives the planner's hidden terminal a tab (`plans::planner_tab`), once
/// it runs. Herdr is driven by its own commands and the terminal's labels,
/// never by keys, and the window is never moved for it: the planner's
/// name, labels and address stay as they were, so the tower reads and
/// writes it as before.
fn show_planner(p: &Plan, address: &str) -> Result<Option<plans::PlannerTab>> {
    let planned = p.draft["space"].as_str().unwrap_or("");
    // All of Herdr's spaces: one planned may be a planner's own (never taken: see `planner_tab`).
    let Some(t) = plans::planner_tab(planned, address, &p.dir, &crate::spaces::windows_all()) else { return Ok(None) };
    // Herdr adopts the terminal a moment after the label (and knows it a moment after `hc run`): 5 s at most.
    for note in plans::drive(&t, &mut RealHands, 20)? {
        eprintln!("[plans] {}: {note}", p.id);
    }
    Ok(Some(t))
}

/// The planner's `hc run`: a terminal called `tower-planner-p7` (the name the
/// tower knows its own by: never a session of a space, never introduced),
/// labelled with its role and plan, in its folder and the user's login
/// shell, started in the background: `show_planner` gives it its tab.
fn planner_run_args(p: &Plan, argv: &[String], shell: &str) -> Vec<String> {
    let labels = [format!("{}=planner", plans::LABEL_ROLE), format!("{}={}", plans::LABEL_PLAN, p.id)];
    crate::brain::hc_run_args(&plans::planner_name(&p.id), &p.dir, argv, &labels, shell)
}

/// The command line of `p`'s planner, its folder written first; `env`: more
/// for its environment. Its first task is the last word.
fn planner_argv(p: &Plan, env: &[(String, String)]) -> Result<Vec<String>> {
    let cfg = config::Config::live();
    let tower = config::tower_bin().display().to_string();
    plans::write_folder(p, &tower)?;
    // Its own account when it was given one, else the first not at its limit.
    let account = planner_account(p, &crate::accounts::list().unwrap_or_default());
    let cca = crate::accounts::cca_bin().map(|c| c.to_string_lossy().into_owned());
    plans::argv(p, &cfg, cca.as_deref().filter(|_| account.is_some()), account.as_deref(), &tower, &[plans::tower_env(), env.to_vec()].concat())
}

/// Starts `p`'s planner again in `address`, where Herdr kept only a shell:
/// with the conversation it had there, else as a new one with the plan's
/// first task. Whether it goes on in its own.
fn planner_back(p: &Plan, address: &str) -> Result<bool> {
    let hc::Lookup::Found(t) = hc::lookup(address) else { bail!("its terminal ({address}) isn't there") };
    let _alone = brain::start::alone(hc::name(&t).unwrap_or(address))?;
    let conversation = conversation_of(&t, super::sessions::registry().get(address).map(|s| s.transcript).as_deref());
    // (It may go on under another account than it began on.)
    let (k, v) = crate::accounts::NO_ACCOUNT_DIALOG.split_once('=').unwrap_or_default();
    let argv = planner_argv(p, &[(k.into(), v.into())])?;
    let none = || bail!("its terminal ({address}) isn't there");
    let start = |id: Option<&str>| brain::start::start(&brain::start::Real { make: &none }, address, &planner_line(&p.dir, &with_conversation(argv.clone(), id))).map(|_| ());
    back_with(&start, &Herdrs, address, conversation.as_deref())
}

/// What is typed into the shell a planner's terminal was left with. Not in
/// the shell's place, as a session's is (`failover::resume_line`): Herdr ends
/// a terminal whose program ends, and one that fails at its start would take
/// along what waits in the queue for it. Only a planner that ends well ends it.
fn planner_line(dir: &str, argv: &[String]) -> String {
    let cmd = argv.iter().map(|a| crate::reopen::quote(a)).collect::<Vec<_>>().join(" ");
    format!("cd {} && {cmd} && exit", crate::reopen::quote(dir))
}

/// `start`s a planner with `conversation`, and as a new one when Claude Code
/// says that there is none: only then, for one that ends for another reason
/// has its conversation still. Whether it goes on in its own.
fn back_with(start: &dyn Fn(Option<&str>) -> Result<()>, h: &dyn Sees, address: &str, conversation: Option<&str>) -> Result<bool> {
    if let Some(id) = conversation {
        let up = match start(Some(id)) {
            // (It says so and ends in less than a second: over before anybody saw it run.)
            Err(e) if !brain::start::not_typed(&e) && no_conversation(&h.screen(address), id) => false,
            r => r.and_then(|()| comes(h, address, Some(id)))?,
        };
        if up {
            return Ok(true);
        }
        eprintln!("[plans] {address}: Claude Code has no conversation {id}: a new one");
    }
    start(None)?;
    comes(h, address, None)?;
    Ok(false)
}

/// The terminal of a planner that comes up: Herdr's, or a test's.
trait Sees {
    fn get(&self, address: &str) -> hc::Lookup;
    fn screen(&self, address: &str) -> String;
    /// Presses what `due` finds on its screen, once nobody else is at it.
    fn press(&self, address: &str, due: &dyn Fn(&str) -> Option<Vec<&'static str>>);
    fn sleep(&self, ms: u64);
}

struct Herdrs;

impl Sees for Herdrs {
    fn get(&self, address: &str) -> hc::Lookup {
        hc::lookup(address)
    }

    fn screen(&self, address: &str) -> String {
        hc::run(&["read", address]).ok().filter(|o| o.code == 0).map(|o| o.stdout).unwrap_or_default()
    }

    fn press(&self, address: &str, due: &dyn Fn(&str) -> Option<Vec<&'static str>>) {
        // (Not free yet: at the next look.)
        let Ok(_typing) = hc::typing_within(address, hc::SOON) else { return };
        if let Ok(Some(keys)) = hc::once_free(address, hc::SOON, due) {
            let _ = hc::run(&[&["keys", address][..], &keys].concat());
        }
    }

    fn sleep(&self, ms: u64) {
        thread::sleep(Duration::from_millis(ms));
    }
}

/// How long a planner that is started again is waited for.
const COMES_MS: u64 = 60_000;

/// Waits for the planner just started in `address` to say how it stands, and
/// answers what Claude Code asks only because it is started again: the folder
/// is the tower's own, and a long conversation goes on whole, not from a
/// summary. (One that takes longer is still on its way: `came_up`.) False:
/// Claude Code has no conversation `id`. An error: it ended for another reason.
fn comes(h: &dyn Sees, address: &str, id: Option<&str>) -> Result<bool> {
    let due = |screen: &str| crate::restart::resume_key(screen).map(|k| vec![k]).or_else(|| brain::trust_keys(screen, true));
    let mut waited = 0;
    while waited < COMES_MS {
        match h.get(address) {
            hc::Lookup::Found(t) if brain::inside::inside(&t).absent() == Some(true) => {
                if id.is_some_and(|id| no_conversation(&h.screen(address), id)) {
                    return Ok(false);
                }
                bail!("it ended as soon as it was started (`hc read {address}` shows what it said)");
            }
            hc::Lookup::Found(t) if hc::status_word(&t).is_some_and(|w| w != "blocked") => return Ok(true),
            hc::Lookup::Gone => bail!("its terminal ({address}) ended as it started"),
            _ => h.press(address, &due),
        }
        h.sleep(700);
        waited += 700;
    }
    Ok(true)
}

/// Claude Code said that it has no conversation `id` (it ends then). A narrow terminal breaks the line anywhere.
fn no_conversation(screen: &str, id: &str) -> bool {
    let run = |s: &str| s.split_whitespace().collect::<String>();
    run(screen).contains(&run(&format!("No conversation found with session ID: {id}")))
}

/// What the main tower hears of a planner that began anew.
fn anew_note(p: &Plan, address: &str) -> String {
    format!(
        "[plan {}] After a restart its planner ({address}) couldn't go on in its conversation: Claude Code doesn't have that any more. A new one started in the same terminal, with the plan as it stands (version {}); what waited for it goes in still. Nothing for you to do; tell the user if they talked something over with the planner that isn't in the plan.",
        p.id, p.version
    )
}

/// The conversation a planner had in the terminal `t`, when it can be resumed
/// (`transcript`: its file, when the tower knows it).
fn conversation_of(t: &Value, transcript: Option<&str>) -> Option<String> {
    let id = t["labels"][crate::reopen::LABEL_SESSION].as_str().map(str::trim).filter(|s| !s.is_empty())?;
    transcript.filter(|f| !f.is_empty()).is_none_or(|f| std::path::Path::new(f).exists()).then(|| id.to_string())
}

/// A planner's command line that goes on with a conversation, instead of its first task.
fn with_conversation(mut argv: Vec<String>, conversation: Option<&str>) -> Vec<String> {
    if let Some(id) = conversation {
        argv.pop();
        argv.extend(["--resume".into(), id.into()]);
    }
    argv
}

/// What a planner that was in the middle of something hears as it is started
/// again (None: it only waited).
fn goes_on(p: &Plan) -> Option<String> {
    let had = p.findings.iter().any(|f| f.revision.is_none() && f.planner_ms.is_some());
    (p.status == plans::Status::Writing || had)
        .then(|| format!("[plan {}] Herdr was restarted, and you were started again in this conversation. Go on where you stopped; if you were done, say so in a line.", p.id))
}

fn run_planner(p: &Plan) -> Result<String> {
    let argv = planner_argv(p, &[])?;
    let args = planner_run_args(p, &argv, &crate::accounts::login_shell());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = hc::run(&args)?;
    if out.code != 0 {
        bail!("hc run: {}{}", out.stderr.trim(), out.stdout.trim());
    }
    let v: Value = serde_json::from_str(out.stdout.trim()).unwrap_or_default();
    Ok(v["address"].as_str().map(String::from).unwrap_or_else(|| plans::planner_name(&p.id)))
}
