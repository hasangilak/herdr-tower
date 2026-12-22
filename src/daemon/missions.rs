//! The missions in the daemon (see `crate::missions`): every 20 seconds, and
//! at once when a session starts or ends or a `tower space` command changed
//! something, it looks at Herdr's sessions, moves each space's mission
//! (`missions::step`, kept in `spaces.json`), does what a move asks for, and
//! publishes the missions in the state (`missions`).
//!
//! What a move asks for:
//! - quiet: what was open for the user there is over (not its merges), and
//!   a line goes into the record;
//! - archived, closed: its merges are over too;
//! - ready: the brain is asked once for a closing report (a `[space]` note,
//!   through the radar's outbox, so it waits for a brain that's away);
//! - ready and left alone for `[spaces] auto_close_hours`: closed, as
//!   `tower space close` does it.
//!
//! After each look, a finding's bug space whose fix is merged into dev and
//! where nothing works or waits on the user is closed (`crate::merged`,
//! `[findings] close_when_merged`): once it has stayed so for
//! `merged::CLOSE_AFTER_MS`, one a look; a merge looks at once (`merged`).
//!
//! And after each look, the bug spaces' line (`crate::findings`): once they
//! have had room for `ROOM_MS` (a bug space closed, quiet, ready or
//! archived, or the cap raised), the first finding in line opens its space,
//! one a look, in a thread of its own. The line goes into the missions as
//! they are published (`findings`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use serde_json::Value;

use super::state::{Shared, lock};
use crate::history::{self, Entry};
use crate::missions::{self, Effect, Sources, State};
use crate::spaces;

#[derive(Clone)]
pub struct Missions {
    shared: Shared,
    decisions: super::decisions::Decisions,
    agendas: super::agendas::Agendas,
    /// Hands a note to the brain (through the radar's outbox).
    tell: Arc<dyn Fn(crate::agenda::Note) + Send + Sync>,
    wake: Arc<(Mutex<bool>, Condvar)>,
    /// One look at a time.
    turn: Arc<Mutex<()>>,
    /// Each session's `hc get` (its labels), read again after `FULL_MS`.
    full: Arc<Mutex<HashMap<String, (u64, Value)>>>,
    /// The sessions as last seen: shown while Herdr can't be asked.
    last: Arc<Mutex<Vec<missions::Seen>>>,
    /// The spaces whose sessions went missing from the last look, carried
    /// once (`missions::carry_missing`): a second look without them decides.
    missed: Arc<Mutex<std::collections::BTreeSet<String>>>,
    /// When Herdr last answered a look (None: not yet in this run).
    looked: Arc<Mutex<Option<u64>>>,
    /// Each space's active time, from the history's status lines (`crate::active`).
    active: Arc<Mutex<crate::active::Tracker>>,
    /// Each space's and session's brief, its versions (`crate::briefs`).
    briefs: Arc<Mutex<crate::briefs::History>>,
    /// How long a space that went quiet keeps what was open there: its
    /// last session may have moved to another space's tab, its decisions
    /// going with it once its conversation goes on there (`Decisions::carry_over`).
    quiet_grace_ms: u64,
    /// The bug spaces' line: `false` asks whether a finding waits and may
    /// open now (`findings::due`), `true` opens the first (`findings::open_next`):
    /// whether one opened. (Tests have their own, or none.)
    findings: Arc<dyn Fn(bool) -> bool + Send + Sync>,
    /// Since when the line has had room, look after look.
    room_since: Arc<Mutex<Option<u64>>>,
    /// A finding's space is opening (one at a time).
    opening: Arc<AtomicBool>,
    /// The bug spaces closed once their fix is merged, as the looks follow them.
    merged: Arc<Mutex<MergedWatch>>,
    /// How a bug space whose fix is merged is closed (`missions::close_named`,
    /// never forced). (Tests have their own.)
    close: Arc<dyn Fn(&str) -> anyhow::Result<Value> + Send + Sync>,
    /// The findings and the PRs, as they are now (tests have their own).
    fixes: Arc<dyn Fn() -> (crate::findings::Book, Vec<crate::prs::Pr>) + Send + Sync>,
    /// `[findings] close_when_merged`, as the config reads now (tests: on, unless turned off).
    close_on: Arc<AtomicBool>,
    /// Each space with a goal driven to it (`crate::drive`).
    driver: super::drive::Driver,
}

/// The bug spaces whose fix is merged (`crate::merged`), look after look.
#[derive(Debug, Default)]
struct MergedWatch {
    /// Since when each has been ready to close.
    since: BTreeMap<String, u64>,
    /// What was last said of each (said again once it changes).
    said: BTreeMap<String, String>,
    /// The spaces a merge just touched: what the next look finds is said.
    due: BTreeSet<String>,
}

impl MergedWatch {
    /// One look's verdicts (each bug space, its findings, its verdict):
    /// the one to close now (the first that has been ready to close for
    /// `CLOSE_AFTER_MS`), and the lines to log (what changed, and what a
    /// merge just touched).
    fn step(&mut self, verdicts: Vec<(String, Vec<String>, crate::merged::Verdict)>, now: u64) -> (Option<(String, Vec<String>)>, Vec<String>) {
        use crate::merged::{CLOSE_AFTER_MS, Verdict};
        // Those no longer the tower's to close (closed, standing, ...) are let go.
        self.since.retain(|k, _| verdicts.iter().any(|(s, _, _)| s == k));
        self.said.retain(|k, _| verdicts.iter().any(|(s, _, _)| s == k));
        let (mut close, mut lines) = (None, vec![]);
        for (space, findings, v) in verdicts {
            let due = self.due.iter().any(|d| d.eq_ignore_ascii_case(&space));
            let line = match v {
                Verdict::Close(prs) => {
                    let since = *self.since.entry(space.clone()).or_insert(now);
                    if close.is_none() && now.saturating_sub(since) >= CLOSE_AFTER_MS {
                        close = Some((space.clone(), prs.clone()));
                    }
                    format!("its fix is merged into dev ({}) and nothing there works or waits: it closes once that has held {} s", prs.join(", "), CLOSE_AFTER_MS / 1000)
                }
                Verdict::Hold(why) => {
                    self.since.remove(&space);
                    format!("stays open: {why}")
                }
            };
            if due || self.said.get(&space) != Some(&line) {
                lines.push(format!("{space} ({}): {line}", findings.join(", ")));
                self.said.insert(space, line);
            }
        }
        self.due.clear();
        (close, lines)
    }
}

/// A session's labels are read again this long after they were read.
const FULL_MS: u64 = 30_000;

/// The line's first finding opens once the bug spaces have had room this
/// long, over two looks at least: a space ready for one look, then at work
/// again, lets none in.
pub const ROOM_MS: u64 = 40_000;

/// The line as the daemon runs it (`Missions::findings`).
fn findings_line(open: bool) -> bool {
    if !open {
        return crate::findings::due();
    }
    match crate::findings::open_next() {
        Ok(Some(v)) => {
            eprintln!("[missions] {} waited in line and opened its space: {}", v["id"].as_str().unwrap_or("?"), v["space"].as_str().unwrap_or("?"));
            true
        }
        Ok(None) => false,
        Err(e) => {
            eprintln!("[missions] the first finding in line didn't open: {e:#}");
            false
        }
    }
}

static RUNNING: OnceLock<Missions> = OnceLock::new();

/// Something changed (a session started or ended): look now.
pub fn kick() {
    if let Some(m) = RUNNING.get() {
        let (lock, cv) = &*m.wake;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }
}

/// What drives the spaces (None: the daemon isn't up).
pub fn driver() -> Option<super::drive::Driver> {
    RUNNING.get().map(|m| m.driver.clone())
}

/// A PR was merged: the next look comes now, and says what it finds of
/// the PR's space, should it be a bug space (`Missions::close_merged`).
pub fn merged(pr: &crate::prs::Pr) {
    if let Some(m) = RUNNING.get() {
        if let Some(space) = pr.space.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            lock(&m.merged).due.insert(space.to_string());
        }
        kick();
    }
}

/// A line for the record about a space.
fn record(space: &str, status: &str, text: String) {
    // Tests never write the history.
    if cfg!(test) {
        return;
    }
    let entry = Entry { kind: "space".into(), space: Some(space.into()), status: Some(status.into()), text, record: true, ..Default::default() };
    history::later(move || history::append(entry));
}

impl Missions {
    pub fn new(shared: Shared, decisions: super::decisions::Decisions, agendas: super::agendas::Agendas, tell: impl Fn(crate::agenda::Note) + Send + Sync + 'static) -> Missions {
        Missions {
            driver: super::drive::Driver::new(crate::config::ui_dir(), Arc::new(super::drive::Live { decisions: decisions.clone(), since_ms: crate::history::now_ms() })),
            shared,
            decisions,
            agendas,
            tell: Arc::new(tell),
            wake: Arc::new((Mutex::new(false), Condvar::new())),
            turn: Arc::default(),
            full: Arc::default(),
            last: Arc::default(),
            missed: Arc::default(),
            looked: Arc::default(),
            // (Tests never read the user's history.)
            active: Arc::new(Mutex::new(crate::active::Tracker::at(if cfg!(test) { std::path::PathBuf::from("/nonexistent/history.jsonl") } else { crate::history::path() }))),
            briefs: Arc::new(Mutex::new(if cfg!(test) { crate::briefs::History::default() } else { crate::briefs::History::load(crate::config::state_dir().join("briefs.json")) })),
            // (Tests see what a quiet space closes at once.)
            quiet_grace_ms: if cfg!(test) { 0 } else { crate::reopen::GRACE_MS },
            // (Tests never open a space: none waits.)
            findings: Arc::new(|open| !cfg!(test) && findings_line(open)),
            room_since: Arc::default(),
            opening: Arc::default(),
            merged: Arc::default(),
            // (Tests never close a real space.)
            close: Arc::new(|space| if cfg!(test) { anyhow::bail!("tests close no space") } else { missions::close_named(space, false, false) }),
            close_on: Arc::new(AtomicBool::new(true)),
            // (Tests never read the user's findings or PRs.)
            fixes: Arc::new(|| match cfg!(test) {
                true => Default::default(),
                false => (crate::findings::load_from(&crate::findings::path()), crate::prs::daemon().map(|p| p.list()).unwrap_or_default()),
            }),
        }
    }

    /// With the findings and PRs from `fixes`, and bug spaces closed by `close` (tests).
    #[cfg(test)]
    pub fn with_fixes(
        mut self,
        fixes: impl Fn() -> (crate::findings::Book, Vec<crate::prs::Pr>) + Send + Sync + 'static,
        close: impl Fn(&str) -> anyhow::Result<Value> + Send + Sync + 'static,
    ) -> Missions {
        (self.fixes, self.close) = (Arc::new(fixes), Arc::new(close));
        self
    }

    /// Driven by `d` (tests).
    #[cfg(test)]
    pub fn with_driver(mut self, d: super::drive::Driver) -> Missions {
        self.driver = d;
        self
    }

    pub fn driver(&self) -> &super::drive::Driver {
        &self.driver
    }

    /// With the line run by `f` (tests).
    #[cfg(test)]
    pub fn with_findings(mut self, f: impl Fn(bool) -> bool + Send + Sync + 'static) -> Missions {
        self.findings = Arc::new(f);
        self
    }

    /// After a look: the line's first finding opens its space once the bug
    /// spaces have had room for `ROOM_MS`, one a look, in a thread of its own
    /// (it launches a space, which takes a while, and asks the daemon things).
    fn next_finding(&self, now: u64) {
        if self.opening.load(Ordering::SeqCst) {
            return;
        }
        let mut since = lock(&self.room_since);
        if !(self.findings)(false) {
            *since = None;
            return;
        }
        let from = *since.get_or_insert(now);
        if now.saturating_sub(from) < ROOM_MS || self.opening.swap(true, Ordering::SeqCst) {
            return;
        }
        // The next waits for room as long again.
        *since = None;
        let (line, opening) = (self.findings.clone(), self.opening.clone());
        thread::spawn(move || {
            let opened = line(true);
            opening.store(false, Ordering::SeqCst);
            if opened {
                kick();
            }
        });
    }

    pub fn start(&self) {
        let _ = RUNNING.set(self.clone());
        let me = self.clone();
        thread::Builder::new()
            .name("missions".into())
            .spawn(move || {
                // The radar's first look, and the decisions the last run left, come first.
                thread::sleep(Duration::from_secs(10));
                loop {
                    me.round();
                    let (m, cv) = &*me.wake;
                    let woken = m.lock().unwrap_or_else(|e| e.into_inner());
                    let mut woken = cv.wait_timeout_while(woken, Duration::from_secs(20), |w| !*w).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0);
                    *woken = false;
                }
            })
            .ok();
    }

    /// `tower missions`: the missions as they are now. It looks first,
    /// unless a look is under way (then: as the state has them).
    pub fn now(&self) -> Value {
        if let Ok(_turn) = self.turn.try_lock() {
            return self.look();
        }
        self.shared.with(|s| s.missions.clone())
    }

    fn round(&self) {
        let _turn = lock(&self.turn);
        self.look();
    }

    /// One look at Herdr's sessions, then the missions follow.
    fn look(&self) -> Value {
        let now = history::now_ms();
        // (A file that doesn't read keeps the hours it last had: never 24 for a 0.)
        let auto_close_hours = crate::config::Config::live().spaces.auto_close_hours;
        let get = |address: &str| {
            if let Some((at, t)) = lock(&self.full).get(address)
                && now.saturating_sub(*at) < FULL_MS
            {
                return Some(t.clone());
            }
            let t = crate::hc::get(address)?;
            lock(&self.full).insert(address.to_string(), (now, t.clone()));
            Some(t)
        };
        let sessions = missions::scan(&get, &|address| super::sessions::registry().get(address).map(|s| s.said).filter(|s| !s.is_empty()));
        // Terminals that are gone are forgotten.
        if let Some(list) = &sessions {
            lock(&self.full).retain(|a, _| list.iter().any(|x| &x.address == a));
        }
        let seen = sessions.clone();
        // What is open, kept in case a restart closes it, and offered back when one did (`crate::reopen`).
        if let (Some(r), Some(list)) = (super::reopen::get(), &seen) {
            r.look(list, &get);
        }
        let view = self.settle(sessions, &crate::config::ui_dir(), now, auto_close_hours);
        // The spaces' own brains follow: started with a space's first session, stopped with its last.
        // (Not while Herdr can't be asked: nothing is known of who is there.)
        match (super::brains::get(), seen) {
            (Some(brains), Some(list)) => {
                brains.round(&list, &spaces::load_from(&crate::config::ui_dir()), &view);
                self.shared.with(|s| s.missions.clone())
            }
            _ => view,
        }
    }

    /// The missions after one look (`sessions`: every live session in a
    /// space; None: Herdr couldn't be asked, so the missions keep the
    /// sessions they had and nothing moves): move them, act on what moved,
    /// publish them.
    fn settle(&self, sessions: Option<Vec<missions::Seen>>, ui: &Path, now: u64, auto_close_hours: u64) -> Value {
        let asked = sessions.is_some();
        let sessions = match sessions {
            Some(mut list) => {
                let mut last = lock(&self.last);
                missions::carry_missing(&mut list, &last, &mut lock(&self.missed));
                *last = list.clone();
                list
            }
            None => lock(&self.last).clone(),
        };
        let decisions = self.shared.with(|s| s.decisions.clone());
        let threads: BTreeMap<String, usize> = self.shared.with(|s| s.threads.iter().map(|(k, v)| (k.clone(), v.len())).collect());
        let ledger = self.agendas.ledger();
        let towers = super::brains::towers();
        // What the history added since the last look (status changes), and each space's active time from it.
        let tracker = {
            let mut t = lock(&self.active);
            t.read();
            t
        };
        let working: HashMap<String, bool> = sessions.iter().map(|x| (x.address.clone(), x.status == "working")).collect();
        let jobs: Vec<(String, u64)> =
            sessions.iter().flat_map(|x| super::running::jobs_of(&x.address).into_iter().map(|j| (x.address.clone(), j.since_ms)).collect::<Vec<_>>()).collect();
        let day = missions::day_start(now);
        let active_of = |space: &str, opened: u64| tracker.of(space, opened, day, now, &|a: &str| working.get(a).copied(), &jobs);
        // What waits for its sessions in the send queue, and the live plans' stages.
        let waiting = super::sendq::waiting_counts();
        let plans = self.shared.with(|s| s.plans_live.clone());
        // The open PRs (under review, checks running, waiting for a merge), but those whose merge card the user holds.
        let held = self.decisions.held_merge_prs();
        let prs: Vec<crate::prs::Pr> = crate::prs::daemon().map(|p| p.list()).unwrap_or_default().into_iter().filter(|p| (p.open() || crate::into_dev::owing(p)) && !held.iter().any(|k| k.eq_ignore_ascii_case(&p.key()))).collect();
        let src = Sources { sessions: Some(&sessions), decisions: &decisions, ledger: &ledger, threads: &threads, towers: &towers, now, auto_close_hours, active: Some(&active_of), waiting: Some(&waiting), plans: &plans, prs: &prs };
        // The first look of this run, or the first in a while (the Mac slept, Herdr
        // couldn't be asked, the clock moved): what wasn't watched isn't a space left alone.
        let away = asked && missions::was_away(lock(&self.looked).replace(now), now);
        // (Tests drive only with a driver of their own.)
        // (With config.toml unreadable just now nothing is driven, and no space is ready for that.)
        let drives = self.driver.settings().enabled;
        let effects = match asked {
            true => spaces::update_in(ui, |s| {
                if away {
                    missions::after_away(s, now, auto_close_hours);
                }
                let mut facts = src.facts(s);
                for (name, f) in facts.iter_mut() {
                    f.driven = drives && !spaces::muted_in(s, name) && towers.keys().any(|t| t.eq_ignore_ascii_case(name));
                }
                missions::step(s, &facts, now, auto_close_hours)
            }),
            false => vec![],
        };
        for e in &effects {
            self.act(e, ui, now);
        }
        // What the tower gave each session, with what its hooks say.
        for x in sessions.iter().filter(|x| x.worktree.is_some() || x.port.is_some()) {
            super::sessions::registry().place(&x.address, x.worktree.as_deref(), x.branch.as_deref(), x.port);
        }
        let s = spaces::load_from(ui);
        // A closed or archived space keeps nothing in front of the user.
        for (name, _) in s.missions.iter().filter(|(_, m)| m.state == State::Closed || m.archived_ms.is_some()) {
            self.decisions.space_over(name, true);
        }
        // Those that stopped short of their goal: their tower is asked for the next step.
        if asked {
            let all = crate::prs::daemon().map(|p| p.list()).unwrap_or_default();
            let closing: BTreeSet<String> = lock(&self.merged).since.keys().cloned().collect();
            let accounts = self.shared.with(|s| s.accounts.clone());
            let waits = |space: &str, here: &[&str]| self.decisions.waiting_in(space, here);
            self.driver.look(&super::drive::Look {
                sessions: &sessions,
                towers: &towers,
                queued: &waiting,
                ledger: &ledger,
                plans: &plans,
                prs: &all,
                auto_merge: if cfg!(test) { crate::prscore::Reach::Off } else { super::auto_merge_reach() },
                waits: &waits,
                closing: &closing,
                near: super::drive::near(&accounts, self.driver.settings().usage_stop, now),
                bugs_paused: !cfg!(test) && crate::findings::load_from(&crate::findings::path()).paused,
                act: !away,
                now,
            });
        }
        // As it stands after all that.
        let decisions = self.shared.with(|s| s.decisions.clone());
        let mut view = missions::view(&s, &Sources { decisions: &decisions, ..src });
        for m in view["spaces"].as_array_mut().into_iter().flatten() {
            if let Some(d) = m["name"].as_str().and_then(|n| self.driver.view(&s, n)) {
                m["drive"] = d;
            }
        }
        // Where each space and session is at, in a few sentences.
        self.brief(&mut view, &ledger, &decisions, now);
        // The bug spaces' line: its first opens when there has been room a while
        // (not while Herdr can't be asked, nor at the first look after a while away).
        if asked && !away {
            self.next_finding(now);
        }
        if let Some(line) = crate::findings::line_now() {
            view["findings"] = line;
        }
        self.shared.update(|st| (st.missions, st.drive) = (view.clone(), self.driver.settings().drives()));
        // A bug space whose fix is merged, nothing at work or waiting there: closed (one a look).
        if asked && !away {
            self.close_merged(&sessions, ui, now);
        }
        view
    }

    /// The bug spaces whose fix is merged into dev and where nothing works
    /// or waits on the user (`crate::merged`): the first that has stayed so
    /// for `merged::CLOSE_AFTER_MS` is closed, as `tower space close`
    /// closes it (never forced). What holds the others is said once it
    /// changes, and at once after a merge (`merged`).
    fn close_merged(&self, sessions: &[missions::Seen], ui: &Path, now: u64) {
        // (Tests never read the user's config.)
        let on = if cfg!(test) { self.close_on.load(Ordering::SeqCst) } else { crate::config::Config::live().findings.close_when_merged };
        if !on {
            *lock(&self.merged) = MergedWatch::default();
            return;
        }
        let (book, prs) = (self.fixes)();
        let s = spaces::load_from(ui);
        let bugs = crate::merged::bug_spaces(&book, &s);
        let verdicts = if bugs.is_empty() {
            vec![]
        } else {
            let waiting = super::sendq::waiting_counts();
            let mut here: BTreeMap<String, Vec<crate::merged::Here>> = BTreeMap::new();
            for x in sessions {
                let jobs = super::running::jobs_of(&x.address);
                here.entry(x.space.clone()).or_default().push(crate::merged::Here {
                    address: x.address.clone(),
                    name: x.name.clone(),
                    status: x.status.clone(),
                    job: crate::running::main_job(&jobs).map(|j| j.what.clone()),
                    queued: waiting.get(&x.address).copied().unwrap_or(0),
                });
            }
            let decisions = self.shared.with(|s| s.decisions.clone());
            let ledger = self.agendas.ledger();
            let tasks = |space: &str, here: &[&str]| ledger.in_flight(space, here);
            let towers = super::brains::towers();
            // (Tests never read the user's config.)
            let on = !cfg!(test) && crate::config::Config::live().prs.asks_for_prod();
            let (line, releases) = self.shared.with(|s| (s.missions["findings"].clone(), s.releases.clone()));
            let asked = |p: &crate::prs::Pr| super::prod_ask::settling(on, &line, &releases, p, now);
            let look = crate::merged::Look { book: &book, spaces: &s, prs: &prs, here: &here, decisions: &decisions, tasks: &tasks, towers: &towers, asked: &asked };
            bugs.into_iter().map(|(space, findings)| (space.clone(), findings, crate::merged::verdict(&look, &space))).collect()
        };
        let (close, lines) = lock(&self.merged).step(verdicts, now);
        for l in lines {
            eprintln!("[missions] {l}");
        }
        let Some((space, prs)) = close else { return };
        match (self.close)(&space) {
            Ok(v) => {
                let line = crate::merged::closed_line(&prs, &v);
                eprintln!("[missions] {space}: {line}");
                record(&space, "fixed", line);
                self.decisions.space_over(&space, true);
                let mut w = lock(&self.merged);
                (w.since.remove(&space), w.said.remove(&space));
                drop(w);
                // The look after it sees it closed (and the line its room).
                kick();
            }
            Err(e) => {
                eprintln!("[missions] {space} wasn't closed, though its fix is merged: {e:#}");
                // Not again before it has held as long once more.
                lock(&self.merged).since.insert(space, now);
            }
        }
    }

    /// Each space's and each of its sessions' brief (`crate::briefs`), into
    /// the missions as they are published: composed from the agenda, the
    /// decisions, the PRs and the release track, a version kept when what
    /// one says changes.
    fn brief(&self, view: &mut Value, ledger: &crate::agenda::Ledger, decisions: &[Value], now: u64) {
        use crate::briefs;
        let tasks: Vec<&crate::agenda::Task> = ledger.agendas.iter().flat_map(|a| a.tasks.iter()).collect();
        let prs = crate::prs::daemon().map(|p| p.list()).unwrap_or_default();
        let releases = self.shared.with(|s| s.releases.clone());
        let progress: HashMap<String, (String, Vec<String>)> = progress_lines(&self.shared);
        let mut hist = lock(&self.briefs);
        let mut keys = std::collections::HashSet::new();
        for m in view["spaces"].as_array_mut().into_iter().flatten() {
            let name = m["name"].as_str().unwrap_or("").to_string();
            let in_space = |t: &&crate::agenda::Task| t.space.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&name));
            let waits_on = |addr: &str| -> Vec<String> {
                decisions
                    .iter()
                    .filter(|d| d["sessions"].as_array().is_some_and(|ss| ss.iter().any(|s| s["address"] == addr)))
                    .filter_map(|d| d["title"].as_str().map(String::from))
                    .collect()
            };
            let mut session_briefs: Vec<(String, briefs::SessionBrief, bool)> = vec![];
            for x in m["sessions"].as_array_mut().into_iter().flatten() {
                let addr = x["address"].as_str().unwrap_or("").to_string();
                let sname = x["name"].as_str().unwrap_or("").to_string();
                let status = x["status"].as_str().unwrap_or("").to_string();
                let mut b = briefs::session(&briefs::SessionFacts {
                    status: &status,
                    said: x["said"].as_str(),
                    tasks: tasks.iter().copied().filter(|t| t.session == addr).collect(),
                    waits_on: waits_on(&addr),
                    progress: progress.get(&addr).map(|(l, _)| l.as_str()).filter(|l| !l.is_empty()),
                    upcoming: progress.get(&addr).map(|(_, u)| u.clone()).unwrap_or_default(),
                    job: x["job"]["line"].as_str(),
                    now,
                });
                let key = format!("session:{addr}");
                (b.history, b.changed_ms) = hist.note(&key, &briefs::session_stable(&b), &b.text, now);
                keys.insert(key);
                x["brief"] = serde_json::to_value(&b).unwrap_or_default();
                // At work: its turn, or a job it left running.
                let busy = status == "working" || x["job"]["line"].as_str().is_some_and(|l| !l.is_empty());
                session_briefs.push((sname, b, busy));
            }
            let pr_risks: Vec<String> = prs
                .iter()
                .filter(|p| p.open() && !p.draft && p.space.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&name)))
                .filter_map(|p| {
                    let n = p.number;
                    match () {
                        _ if crate::fixes::line(p).is_some() => crate::fixes::line(p).map(|l| format!("PR #{n}: {}", l.trim_end_matches('.'))),
                        _ if p.mergeable == "conflicting" => Some(format!("PR #{n} has conflicts with {}", p.base)),
                        _ if p.checks.state == "failing" => Some(format!("PR #{n}'s checks fail")),
                        _ if p.impact.as_ref().is_some_and(|i| i.breaks()) => Some(format!("PR #{n} breaks what others use")),
                        _ => None,
                    }
                })
                .collect();
            let space_waits: Vec<String> = decisions
                .iter()
                .filter(|d| d["space"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(&name)))
                .filter_map(|d| d["title"].as_str().map(String::from))
                .collect();
            // Its release track in a line ("prod 14:20 · 1 on dev"), as the state has it.
            let track = releases
                .as_object()
                .and_then(|all| all.iter().find(|(k, _)| k.eq_ignore_ascii_case(&name)).map(|(_, v)| v.clone()))
                .and_then(|v| serde_json::from_value::<crate::releases::Track>(v).ok())
                .filter(|t| !t.repos.is_empty());
            let release = track.as_ref().map(|t| t.summary(now)).filter(|s| !s.is_empty());
            // A dev that is held keeps every PR there from going in: before what one PR has.
            let held = track.iter().flat_map(|t| &t.repos).filter_map(|r| Some(r.held.as_ref()?.line(&format!("{} of {}", r.dev, r.repo), now)));
            let pr_risks = held.chain(pr_risks).collect();
            let mut b = briefs::space(&briefs::SpaceFacts {
                goal: m["goal"].as_str().unwrap_or(""),
                state: m["state"].as_str().unwrap_or("open"),
                standing: m["standing"].as_bool().unwrap_or(false),
                sessions: session_briefs.iter().map(|(n, b, w)| (n.clone(), b, *w)).collect(),
                tasks: tasks.iter().copied().filter(in_space).collect(),
                waits: space_waits,
                pr_risks,
                release,
                now,
            });
            let key = format!("space:{name}");
            (b.history, b.changed_ms) = hist.note(&key, &briefs::space_stable(&b), &b.text, now);
            keys.insert(key);
            m["brief"] = serde_json::to_value(&b).unwrap_or_default();
        }
        hist.keep_only(&keys);
        hist.save();
    }

    fn act(&self, effect: &Effect, ui: &Path, now: u64) {
        match effect {
            Effect::Quiet(space) => {
                record(space, "quiet", format!("{space} is quiet: no session left there."));
                if self.quiet_grace_ms == 0 {
                    let closed = self.decisions.space_over(space, false);
                    eprintln!("[missions] {space} is quiet: no session left ({closed} decision(s) over)");
                    return;
                }
                // What was open there is over once it has stayed quiet a while (what moved on with its
                // session to another space is that space's by then).
                eprintln!("[missions] {space} is quiet: no session left (what was open there closes in {} s if it stays so)", self.quiet_grace_ms / 1000);
                let (decisions, space, ui, wait) = (self.decisions.clone(), space.clone(), ui.to_path_buf(), self.quiet_grace_ms);
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(wait));
                    if spaces::load_from(&ui).missions.get(&space).is_some_and(|m| m.state == State::Quiet) {
                        let closed = decisions.space_over(&space, false);
                        eprintln!("[missions] {space} stayed quiet: {closed} decision(s) over");
                    }
                });
            }
            Effect::Archived(space) => {
                self.decisions.space_over(space, true);
                eprintln!("[missions] {space} was quiet for a day: archived");
            }
            Effect::Reopened(space) => eprintln!("[missions] {space} is open again"),
            Effect::Ready(space) => {
                eprintln!("[missions] {space} is ready to close: every request there is finished");
                // Said and asked once for its goal: ready again after a small
                // request or a question there is no news, and its report (filed
                // or asked for) stands (a new goal asks again).
                let note = spaces::update_in(ui, |s| {
                    let goal = s.agendas.get(space).cloned().unwrap_or_default();
                    let m = s.missions.get_mut(space)?;
                    if m.report_asked_ms > 0 || !m.report.is_empty() {
                        return None;
                    }
                    m.report_asked_ms = now;
                    Some(missions::report_note(space, &goal, &m.done_when))
                });
                if note.is_some() {
                    record(space, "ready", format!("{space} is ready to close: every request there is finished."));
                }
                if let Some(msg) = note {
                    (self.tell)(crate::agenda::Note { space: Some(space.clone()), msg, ..Default::default() });
                }
            }
            Effect::AutoClose(space) => match missions::close_named(space, false, false) {
                Ok(v) => {
                    eprintln!("[missions] {space} was ready and left alone: closed ({v})");
                    self.decisions.space_over(space, true);
                }
                Err(e) => {
                    eprintln!("[missions] {space} wasn't closed by itself: {e:#}");
                    // Not again at once: after its hours, or with the day's archive.
                    spaces::update_in(ui, |s| {
                        if let Some(m) = s.missions.get_mut(space) {
                            match m.state {
                                State::Quiet => m.archived_ms = Some(now),
                                _ => m.idle_since_ms = Some(now),
                            }
                        }
                    });
                }
            },
        }
    }
}

/// Each working session's live progress line and its task list's items
/// still to do, by address, when the tower has them (the state's agents'
/// `progress`: step N of M, time in, last update; `items`), for its
/// brief's "now" and "next".
fn progress_lines(shared: &Shared) -> HashMap<String, (String, Vec<String>)> {
    let agents = serde_json::to_value(shared.with(|s| s.agents.clone())).unwrap_or_default();
    agents
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            let p = &a["progress"];
            let line = p["line"].as_str().or_else(|| p.as_str()).unwrap_or("").trim().to_string();
            // Its own task list's items still to do: what's next.
            // Its task list's open items (from its progress while it works, else its list).
            let items = if p["items"].is_array() { &p["items"] } else { &a["tasks"]["items"] };
            let upcoming: Vec<String> =
                items.as_array().into_iter().flatten().filter(|i| i["status"] == "pending").filter_map(|i| i["subject"].as_str().map(String::from)).collect();
            (!line.is_empty() || !upcoming.is_empty()).then(|| (a["address"].as_str().unwrap_or("").to_string(), (line, upcoming)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agenda::{Ledger, Reg, Tag, TaskEv};
    use crate::decisions::Raise;
    use crate::missions::Seen;

    const HOUR: u64 = 3_600_000;

    fn seen(space: &str, address: &str, status: &str) -> Seen {
        Seen { space: space.into(), address: address.into(), name: address.into(), status: status.into(), ..Default::default() }
    }

    /// 22 Dec: a space was ready the moment its one request was finished, though what counts as
    /// done wasn't met. Driven, it is ready once each done-when is shown; one that was ready stays so.
    #[test]
    fn a_driven_space_is_ready_only_once_its_done_when_is_shown() {
        let mut s = spaces::Spaces::default();
        missions::goal_by(&mut s, "shop", Some("Gift cards"), Some("They pay an order"), &missions::Change::by("you"), 1_000);
        let facts = |driven: bool, finished: usize| BTreeMap::from([("shop".to_string(), missions::Facts { sessions: vec![crate::hc::SessionStatus::Done], finished_requests: finished, driven, ..Default::default() })]);
        let state = |s: &spaces::Spaces| s.missions["shop"].state;
        missions::step(&mut s, &facts(true, 1), 2_000, 24);
        assert_eq!(state(&s), State::Open, "its request is finished, its goal isn't");
        s.missions.get_mut("shop").unwrap().drive.finish("Gift cards", "They pay an order", "order 12 paid with one", &[], 3_000).unwrap();
        missions::step(&mut s, &facts(true, 0), 3_000, 24);
        assert_eq!(state(&s), State::Ready, "shown to be met, with no request of its own");
        // Its goal is asked for more: open again, and driven. Not driven (off, muted, no tower): as it always was.
        missions::goal_by(&mut s, "shop", None, Some("They pay an order; refunds work"), &missions::Change::by("you"), 4_000);
        s.missions.get_mut("shop").unwrap().report = "They pay an order.".into();
        missions::step(&mut s, &facts(true, 1), 4_000, 24);
        assert_eq!((state(&s), s.missions["shop"].report.as_str()), (State::Open, ""), "the report was of the smaller goal");
        missions::step(&mut s, &facts(false, 1), 5_000, 24);
        assert_eq!(state(&s), State::Ready);
        // Met and ready, and the user says "drive it again": open and driven, its proofs to be shown anew.
        let m = s.missions.get_mut("shop").unwrap();
        (m.state, m.report) = (State::Ready, "Done.".into());
        for n in 1..=2 {
            m.drive.show("Gift cards", "They pay an order; refunds work", n, "order 12 paid, refund 3 went back", 5_000).unwrap();
        }
        m.drive.finish("Gift cards", "They pay an order; refunds work", "all of it", &[], 5_000).unwrap();
        m.reopen_ready();
        m.drive.go(5_500);
        assert!(m.report.is_empty() && m.drive.met.is_empty() && !m.drive.is_finished("Gift cards", "They pay an order; refunds work"));
        missions::step(&mut s, &facts(true, 1), 5_600, 24);
        assert_eq!(state(&s), State::Open);
        missions::step(&mut s, &facts(false, 1), 5_700, 24);
        // One that was ready before the tower drove (nothing said its goal was met) stays ready.
        s.missions.get_mut("shop").unwrap().drive = Default::default();
        missions::step(&mut s, &facts(true, 0), 6_000, 24);
        assert_eq!(state(&s), State::Ready);
    }

    fn pr(n: u64, session: &str, space: &str) -> crate::prs::Pr {
        crate::prs::Pr {
            repo: "o/app".into(),
            number: n,
            base: "dev".into(),
            state: "open".into(),
            mergeable: "mergeable".into(),
            session: session.into(),
            space: Some(space.into()),
            waiting: true,
            found_ms: 1_000,
            ..Default::default()
        }
    }

    /// The daemon's missions over a throwaway state folder, and the notes they hand the brain.
    fn missions(name: &str, ledger: &Ledger) -> (Missions, Shared, std::path::PathBuf, Arc<Mutex<Vec<String>>>) {
        let dir = std::env::temp_dir().join(format!("tower-missions-daemon-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        ledger.save_to(&dir.join("agendas.json")).unwrap();
        let shared = Shared::new(super::super::state::State::new("ptt", "test", "test"));
        let decisions = super::super::decisions::Decisions::new(shared.clone());
        let told: Arc<Mutex<Vec<String>>> = Arc::default();
        let notes = told.clone();
        let m = Missions::new(shared.clone(), decisions, super::super::agendas::Agendas::at(dir.join("agendas.json")), move |n| lock(&notes).push(n.msg));
        (m, shared, dir.join("ui"), told)
    }

    /// A finding's bug space whose fix is merged into dev closes by itself
    /// once nothing there has worked or waited for `CLOSE_AFTER_MS`, one a
    /// look; one with an open PR, a working session or a card for the user
    /// stays, as does any space no finding was spun out to.
    #[test]
    fn a_bug_space_closes_by_itself_once_its_fix_is_merged_and_nothing_there_works_or_waits() {
        use crate::merged::CLOSE_AFTER_MS;
        const FIXED: &str = "Shop › bug-cart";
        const ALSO: &str = "Shop › bug-coupon";
        const OPEN_PR: &str = "Shop › bug-tax";
        const BUSY: &str = "Shop › bug-ship";
        const NOT_A_FINDING: &str = "Docs › bug-like";
        let book = crate::findings::Book {
            findings: [("f1", FIXED), ("f2", ALSO), ("f3", OPEN_PR), ("f4", BUSY)]
                .iter()
                .map(|(id, to)| crate::findings::Finding { id: id.to_string(), state: "spun-out".into(), spun_to: to.to_string(), ..Default::default() })
                .collect(),
            ..Default::default()
        };
        let merged = |n: u64, space: &str| crate::prs::Pr { state: "merged".into(), waiting: false, ..pr(n, "", space) };
        let prs = vec![merged(1, FIXED), merged(2, FIXED), merged(3, ALSO), merged(4, OPEN_PR), pr(5, "", OPEN_PR), merged(6, BUSY), merged(7, NOT_A_FINDING)];
        let (m, _shared, ui, _) = missions("merged", &Ledger::default());
        let closed: Arc<Mutex<Vec<String>>> = Arc::default();
        let (c, ui2) = (closed.clone(), ui.clone());
        let m = m.with_fixes(
            move || (book.clone(), prs.clone()),
            move |space| {
                lock(&c).push(space.to_string());
                // As the real close does: its mission is closed.
                spaces::update_in(&ui2, |s| s.missions.get_mut(space).unwrap().state = State::Closed);
                Ok(serde_json::json!({ "sessions_ended": [{ "address": "t1" }], "tower_ended": [] }))
            },
        );
        let all = |fixed: &str| vec![seen(FIXED, "t1", fixed), seen(ALSO, "t2", "idle"), seen(OPEN_PR, "t3", "idle"), seen(BUSY, "t4", "working"), seen(NOT_A_FINDING, "t5", "idle")];
        let now = 100 * HOUR;
        // The first look of a run is a look after a while away: nothing closes.
        m.settle(Some(all("working")), &ui, now, 0);
        assert!(lock(&closed).is_empty());
        // Its session still works: it stays; the other merged one starts its minute.
        m.settle(Some(all("working")), &ui, now + 20_000, 0);
        assert_eq!(lock(&m.merged).said.get(FIXED).map(String::as_str), Some("stays open: t1 is working"));
        // Herdr can't be asked: nothing moves.
        m.settle(None, &ui, now + 20_000 + CLOSE_AFTER_MS, 0);
        assert!(lock(&closed).is_empty());
        // Its session idle now: ready to close, not yet closed (a session told of the merge reads idle for a moment).
        m.settle(Some(all("idle")), &ui, now + 30_000 + CLOSE_AFTER_MS, 0);
        assert_eq!(*lock(&closed), [ALSO.to_string()], "the other has held a minute: it goes first, alone");
        m.settle(Some(all("idle")), &ui, now + 40_000 + CLOSE_AFTER_MS, 0);
        assert_eq!(lock(&closed).len(), 1);
        // Working again within the minute: its minute starts over.
        m.settle(Some(all("working")), &ui, now + 50_000 + CLOSE_AFTER_MS, 0);
        m.settle(Some(all("idle")), &ui, now + 60_000 + CLOSE_AFTER_MS, 0);
        m.settle(Some(all("idle")), &ui, now + 60_000 + 2 * CLOSE_AFTER_MS - 1, 0);
        assert_eq!(lock(&closed).len(), 1);
        m.settle(Some(all("idle")), &ui, now + 60_000 + 2 * CLOSE_AFTER_MS, 0);
        assert_eq!(*lock(&closed), [ALSO.to_string(), FIXED.to_string()]);
        // Looks on: the space with an open PR, the one at work and the space no finding made stay.
        for i in 1..=10 {
            m.settle(Some(all("idle")), &ui, now + 60_000 + 2 * CLOSE_AFTER_MS + i * 20_000, 0);
        }
        assert_eq!(lock(&closed).len(), 2);
        let said = lock(&m.merged).said.clone();
        assert_eq!(said.get(OPEN_PR).map(String::as_str), Some("stays open: o/app#5 is still open"));
        assert_eq!(said.get(BUSY).map(String::as_str), Some("stays open: t4 is working"));
        assert!(!said.contains_key(NOT_A_FINDING) && !said.contains_key(FIXED), "{said:?}");
    }

    #[test]
    fn a_card_for_the_user_or_the_switch_off_keeps_a_merged_bug_space_open() {
        use crate::merged::CLOSE_AFTER_MS;
        const FIXED: &str = "Shop › bug-cart";
        let book = crate::findings::Book {
            findings: vec![crate::findings::Finding { id: "f1".into(), state: "spun-out".into(), spun_to: FIXED.into(), ..Default::default() }],
            ..Default::default()
        };
        let prs = vec![crate::prs::Pr { state: "merged".into(), waiting: false, ..pr(1, "", FIXED) }];
        let (m, shared, ui, _) = missions("merged-card", &Ledger::default());
        let closed: Arc<Mutex<Vec<String>>> = Arc::default();
        let c = closed.clone();
        let m = m.with_fixes(move || (book.clone(), prs.clone()), move |space| {
            lock(&c).push(space.to_string());
            anyhow::bail!("\"{space}\" isn't closed: t1 is working")
        });
        shared.update(|s| s.decisions = vec![serde_json::json!({ "state": "open", "space": FIXED, "title": "Deploy it to dev?" })]);
        let looks = |at: u64| m.settle(Some(vec![seen(FIXED, "t1", "idle")]), &ui, at, 0);
        let now = 100 * HOUR;
        for at in [now, now + 20_000, now + 20_000 + CLOSE_AFTER_MS, now + 40_000 + CLOSE_AFTER_MS] {
            looks(at);
        }
        assert!(lock(&closed).is_empty());
        assert_eq!(lock(&m.merged).said.get(FIXED).map(String::as_str), Some("stays open: a card waits for the user there: Deploy it to dev?"));
        // The card answered: its minute, then the close; refused by the close itself, it waits a minute more.
        shared.update(|s| s.decisions.clear());
        looks(now + 3 * CLOSE_AFTER_MS);
        looks(now + 4 * CLOSE_AFTER_MS);
        assert_eq!(lock(&closed).len(), 1);
        looks(now + 4 * CLOSE_AFTER_MS + 20_000);
        assert_eq!(lock(&closed).len(), 1);
        looks(now + 5 * CLOSE_AFTER_MS);
        assert_eq!(lock(&closed).len(), 2);
        // A merge says what it finds at once, though nothing changed.
        lock(&m.merged).due.insert(FIXED.to_lowercase());
        let (_, lines) = lock(&m.merged).step(vec![(FIXED.into(), vec!["f1".into()], crate::merged::Verdict::Hold("t1 is working".into()))], now);
        let (_, again) = lock(&m.merged).step(vec![(FIXED.into(), vec!["f1".into()], crate::merged::Verdict::Hold("t1 is working".into()))], now);
        assert_eq!((lines.len(), again.len()), (1, 0));
        // Switched off: nothing is followed, nothing closes, though it would.
        assert!(crate::config::Config::default().findings.close_when_merged, "on by default");
        spaces::update_in(&ui, |s| s.missions.get_mut(FIXED).unwrap().state = State::Ready);
        m.close_on.store(false, Ordering::SeqCst);
        for i in 0..6 {
            looks(now + 6 * CLOSE_AFTER_MS + i * 20_000);
        }
        assert_eq!(lock(&closed).len(), 2);
        assert!(lock(&m.merged).since.is_empty());
        // On again: its minute, then the close.
        m.close_on.store(true, Ordering::SeqCst);
        looks(now + 9 * CLOSE_AFTER_MS);
        looks(now + 10 * CLOSE_AFTER_MS);
        assert_eq!(lock(&closed).len(), 3);
    }

    /// The bug spaces' line: its first finding opens once there has been
    /// room over two looks and `ROOM_MS`, one at a time, never while Herdr
    /// can't be asked or at the first look after a while away.
    #[test]
    fn the_first_finding_in_line_opens_once_the_bug_spaces_have_had_room_a_while() {
        use std::sync::atomic::AtomicUsize;
        let room = Arc::new(AtomicBool::new(false));
        let opened = Arc::new(AtomicUsize::new(0));
        let (r, o) = (room.clone(), opened.clone());
        let (m, _shared, ui, _) = missions("line", &Ledger::default());
        let m = m.with_findings(move |open| {
            if open {
                o.fetch_add(1, Ordering::SeqCst);
                r.store(false, Ordering::SeqCst);
                true
            } else {
                r.load(Ordering::SeqCst)
            }
        });
        let looks = |at: u64| m.settle(Some(vec![seen("Shop", "t1", "working")]), &ui, at, 0);
        let now = 100 * HOUR;
        let wait = || {
            for _ in 0..200 {
                if !m.opening.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
        };
        // The first look of a run is a look after a while away: nothing opens, whatever the room.
        room.store(true, Ordering::SeqCst);
        looks(now);
        assert!(lock(&m.room_since).is_none());
        // Room on the next look: noted, not yet opened (a space ready for one look lets none in).
        looks(now + 20_000);
        wait();
        assert_eq!(opened.load(Ordering::SeqCst), 0);
        // Herdr can't be asked: nothing moves.
        m.settle(None, &ui, now + 70_000, 0);
        wait();
        assert_eq!(opened.load(Ordering::SeqCst), 0);
        // Room for ROOM_MS: the first opens, once.
        looks(now + 20_000 + ROOM_MS);
        wait();
        assert_eq!(opened.load(Ordering::SeqCst), 1);
        // The line is full again: nothing more, and the wait starts over.
        looks(now + 30_000 + ROOM_MS);
        wait();
        assert_eq!(opened.load(Ordering::SeqCst), 1);
        assert!(lock(&m.room_since).is_none());
        // Room that comes and goes between looks starts its wait again.
        room.store(true, Ordering::SeqCst);
        looks(now + 200_000);
        room.store(false, Ordering::SeqCst);
        looks(now + 220_000);
        room.store(true, Ordering::SeqCst);
        looks(now + 200_000 + ROOM_MS);
        wait();
        assert_eq!(opened.load(Ordering::SeqCst), 1, "the room was gone a look in between");
        let _ = std::fs::remove_dir_all(ui.parent().unwrap());
    }

    /// The brief of a space says that its dev is held, and why, before what else is at risk there.
    #[test]
    fn a_held_dev_stands_in_the_brief_of_its_space() {
        use serde_json::json;
        let (m, shared, ui, _) = missions("held-brief", &Ledger::default());
        let now = crate::history::now_ms();
        let of = |held: Option<crate::dev_health::Hold>| {
            let t = crate::releases::Track { space: "shop".into(), repos: vec![crate::releases::RepoTrack { repo: "o/app".into(), dev: "dev".into(), prod: "main".into(), held, ..Default::default() }], checked_ms: now };
            shared.update(|s| s.releases = json!({ "Shop": t.view(now) }));
            let mut v = json!({ "spaces": [{ "name": "shop", "goal": "Gift cards", "state": "open", "sessions": [] }, { "name": "blog", "goal": "Posts", "state": "open", "sessions": [] }] });
            m.brief(&mut v, &Ledger::default(), &[], now);
            assert_eq!(v["spaces"][1]["brief"]["risks"], json!([]), "another space's");
            v["spaces"][0]["brief"].clone()
        };
        let at = crate::releases::when(now, now);
        let b = of(Some(crate::dev_health::Hold { since_ms: now, why: "#12 broke it (Deploy fails)".into() }));
        assert_eq!(b["risks"], json!([format!("dev of o/app has been held since {at}, because #12 broke it (Deploy fails)")]));
        assert!(b["stage"].as_str().unwrap().contains(&format!("dev held since {at}")) && b["text"].as_str().unwrap().contains("because #12 broke it"), "{b}");
        assert_eq!(of(None)["risks"], json!([]));
        let _ = std::fs::remove_dir_all(ui.parent().unwrap());
    }

    #[test]
    fn a_space_going_quiet_clears_what_was_open_there_but_its_merge() {
        let (m, shared, ui, told) = missions("quiet", &Ledger::default());
        let now = 100 * HOUR;
        // Held news from the space, not read yet.
        spaces::update_in(&ui, |s| {
            s.read_ms.insert("Shop".into(), 5);
        });
        let raised = m.decisions.raise(Raise { detail: String::new(), space: Some("Shop".into()), who: None, why: "design".into(), text: "Tabs or a sidebar?".into(), options: vec![] }).0.id;
        m.decisions.sync_prs(&[pr(88, "t1", "Shop")]);
        let v = m.settle(Some(vec![seen("Shop", "t1", "working"), seen("Docs", "t7", "idle")]), &ui, now, 24);
        // First sight: both are missions, open; the one that needs the user first.
        assert_eq!(v["spaces"].as_array().unwrap().iter().map(|x| (x["name"].as_str().unwrap(), x["state"].as_str().unwrap(), x["needs"].as_u64().unwrap())).collect::<Vec<_>>(), [("Shop", "open", 2), ("Docs", "open", 0)]);
        assert_eq!(shared.get().missions, v, "the state carries them");
        assert_eq!(shared.json()["missions"]["spaces"][0]["sessions"][0]["address"], "t1");
        // Herdr can't be asked: nothing moves, and the missions keep their sessions.
        let blind = m.settle(None, &ui, now + 1_000, 24);
        // (The active figures carry when they were made: a second later.)
        let undated = |mut v: serde_json::Value| {
            for s in v["spaces"].as_array_mut().into_iter().flatten() {
                s.as_object_mut().map(|o| o.remove("active"));
            }
            v
        };
        assert_eq!(undated(blind), undated(v.clone()));
        // Shop's last session goes. Missing from one look, it is carried that once (a live
        // session Herdr reads a moment without its status never makes its space quiet).
        let v = m.settle(Some(vec![seen("Docs", "t7", "idle")]), &ui, now + 40_000, 24);
        assert!(v["quiet"].as_array().is_none_or(|q| q.is_empty()) && v["spaces"][0]["state"] == "open", "{}", v["quiet"]);
        // Gone the next look too: quiet.
        let v = m.settle(Some(vec![seen("Docs", "t7", "idle")]), &ui, now + 60_000, 24);
        assert_eq!((v["quiet"].clone(), v["spaces"][1]["name"].as_str(), v["spaces"][1]["state"].as_str()), (serde_json::json!(["Shop"]), Some("Shop"), Some("quiet")));
        let s = spaces::load_from(&ui);
        assert_eq!((s.missions["Shop"].state, s.missions["Shop"].quiet_since_ms, s.read_ms["Shop"]), (State::Quiet, Some(now + 60_000), now + 60_000), "its held news is read");
        // What was raised there is over; the PR that waits is still the user's.
        assert_eq!(m.decisions.get(&raised).map(|d| d.state), Some(crate::decisions::State::Stopped));
        let open: Vec<String> = shared.get().decisions.iter().map(|d| d["kind"].as_str().unwrap().to_string()).collect();
        assert_eq!(open, ["merge"]);
        assert_eq!(v["spaces"][1]["needs"], 1);
        // A day quiet: archived, out of the missions, and its merge goes too.
        let v = m.settle(Some(vec![seen("Docs", "t7", "idle")]), &ui, now + 60_000 + missions::ARCHIVE_MS, 24);
        assert_eq!(v["spaces"].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap()).collect::<Vec<_>>(), ["Docs"]);
        assert_eq!(v["quiet"], serde_json::json!([]));
        assert!(shared.get().decisions.is_empty());
        assert!(lock(&told).is_empty(), "nothing of this is told to the brain");
        let _ = std::fs::remove_dir_all(ui.parent().unwrap());
    }

    /// 2026-11-30: a launched bug space was resolved while its session
    /// worked. The close dropped its request and ended the session before it
    /// marked the space closed; the look in between told the brain the space
    /// "looks finished" and asked for a closing report.
    #[test]
    fn a_space_being_closed_isnt_told_as_finished() {
        let now = 100 * HOUR;
        let space = "app \u{203a} bug-rate-limit";
        // Its launch request, handed to its session t9.
        let mut l = Ledger::default();
        let a = l.open("Fix: the smoke suite reports the chat rate limit as failures", "", "launch", 0, &[space.to_string()], now);
        let tag = Tag { agenda: Some(a.clone()), space: Some(space.into()), ..Default::default() };
        l.register(&Reg { queue_id: 1, session: "t9".into(), name: "app".into(), text: "fix it".into(), tag, session_space: None }, &Default::default(), now).unwrap();
        let (m, _shared, ui, told) = missions("closing", &l);
        let agendas = ui.parent().unwrap().join("agendas.json");
        spaces::update_in(&ui, |s| {
            s.agendas.insert(space.into(), "Fix: the smoke suite reports the chat rate limit as failures".into());
            s.missions.insert(space.into(), missions::Mission::born(now - 6 * 60_000));
        });
        let v = m.settle(Some(vec![seen(space, "t9", "working")]), &ui, now, 0);
        assert_eq!(v["spaces"][0]["state"], "open");
        // The user's Resolve: under way, then its request dropped with it, as `close_as` does.
        let t = now + 5 * 60_000;
        spaces::update_in(&ui, |s| missions::closing_in(s, space, t));
        l.close(&a, true, "its space was closed", t + 50).unwrap();
        l.save_to(&agendas).unwrap();
        let m = Missions { agendas: super::super::agendas::Agendas::at(agendas.clone()), ..m };
        // Its session is ended: Herdr shows it idle for a look, then not at all.
        let v = m.settle(Some(vec![seen(space, "t9", "idle")]), &ui, t + 70, 0);
        assert_eq!(v["spaces"][0]["state"], "open", "{}", v["spaces"][0]);
        m.settle(Some(vec![]), &ui, t + 20_000, 0);
        m.settle(Some(vec![]), &ui, t + 40_000, 0);
        assert!(lock(&told).is_empty(), "nothing told: {:?}", lock(&told));
        let s = spaces::load_from(&ui);
        assert_eq!((s.missions[space].ready_since_ms, s.missions[space].report_asked_ms), (None, 0));
        // Closed: out of the missions, still nothing told.
        spaces::update_in(&ui, |s| {
            let x = s.missions.get_mut(space).unwrap();
            (x.state, x.closed_ms, x.archived_ms, x.closing_ms) = (State::Closed, Some(t + 8_000), Some(t + 8_000), None);
        });
        let v = m.settle(Some(vec![]), &ui, t + 60_000, 0);
        assert_eq!(v["closed_today"], serde_json::json!([space]));
        assert!(lock(&told).is_empty());
        let _ = std::fs::remove_dir_all(ui.parent().unwrap());
    }

    #[test]
    fn a_ready_space_asks_the_brain_once_for_its_closing_report() {
        let now = 100 * HOUR;
        // One request about Shop, handed out after the mission began, its only task verified.
        let mut l = Ledger::default();
        let a = l.open("Ship the checkout", "", "user", 0, &["Shop".to_string()], now);
        let tag = Tag { agenda: Some(a), space: Some("Shop".into()), ..Default::default() };
        let task = l.register(&Reg { queue_id: 1, session: "t1".into(), name: "web".into(), text: "ship it".into(), tag, session_space: None }, &Default::default(), now).unwrap().task;
        let (m, shared, ui, told) = missions("ready", &l);
        spaces::update_in(&ui, |s| {
            s.agendas.insert("Shop".into(), "Ship the checkout".into());
            s.missions.insert("Shop".into(), missions::Mission { done_when: "it is live".into(), ..missions::Mission::born(now - HOUR) });
        });
        // Its task still runs: open.
        let v = m.settle(Some(vec![seen("Shop", "t1", "working")]), &ui, now, 24);
        assert_eq!((v["spaces"][0]["state"].as_str(), v["spaces"][0]["requests"][0]["done"].as_u64(), v["spaces"][0]["requests"][0]["total"].as_u64()), (Some("open"), Some(0), Some(1)));
        assert!(lock(&told).is_empty());
        // Verified: every request is finished and nothing waits for the user.
        l.apply(&task, TaskEv::Verify { how: "checked".into() }, now + 60_000).unwrap();
        l.save_to(&ui.parent().unwrap().join("agendas.json")).unwrap();
        let m = Missions { agendas: super::super::agendas::Agendas::at(ui.parent().unwrap().join("agendas.json")), ..m };
        let v = m.settle(Some(vec![seen("Shop", "t1", "idle")]), &ui, now + 120_000, 24);
        assert_eq!((v["spaces"][0]["state"].as_str(), v["spaces"][0]["ready_since_ms"].as_u64(), v["spaces"][0]["auto_close_ms"].as_u64()), (Some("ready"), Some(now + 120_000), Some(now + 120_000 + 24 * HOUR)));
        let notes = lock(&told).clone();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].starts_with("[space] \"Shop\" looks finished") && notes[0].contains("tower space report \"Shop\"") && notes[0].contains("Done when: \"it is live\""), "{}", notes[0]);
        // Looked at again: asked once.
        m.settle(Some(vec![seen("Shop", "t1", "idle")]), &ui, now + 180_000, 24);
        assert_eq!(lock(&told).len(), 1);
        // The report is written (`tower space report`): the mission shows it.
        spaces::update_in(&ui, |s| s.missions.get_mut("Shop").unwrap().report = "The checkout is live.".into());
        let v = m.settle(Some(vec![seen("Shop", "t1", "idle")]), &ui, now + 240_000, 24);
        assert_eq!(v["spaces"][0]["report"], "The checkout is live.");
        // search-llm, 15 Nov: after its report was filed, the space went open
        // and ready again (a question, a small request), and each time the
        // report was dropped and the note came again: three times. Now a
        // decision there opens it, the report stays, and settled again it is
        // ready without a second note; the brief shows the report throughout.
        let mut t = now + 300_000;
        for round in 0..3 {
            let d = m.decisions.raise(Raise { detail: String::new(), space: Some("Shop".into()), who: None, why: "deploy".into(), text: format!("Deploy it ({round})?"), options: vec![] }).0.id;
            let v = m.settle(Some(vec![seen("Shop", "t1", "idle")]), &ui, t, 24);
            assert_eq!((v["spaces"][0]["state"].as_str(), v["spaces"][0]["report"].as_str(), v["spaces"][0]["needs"].as_u64()), (Some("open"), Some("The checkout is live."), Some(1)));
            m.decisions.answered(&d, "yes");
            let v = m.settle(Some(vec![seen("Shop", "t1", "idle")]), &ui, t + 60_000, 24);
            assert_eq!((v["spaces"][0]["state"].as_str(), v["spaces"][0]["report"].as_str()), (Some("ready"), Some("The checkout is live.")));
            assert_eq!(spaces::load_from(&ui).missions["Shop"].report, "The checkout is live.", "kept where `tower space report` writes it (the brief reads it there)");
            t += 120_000;
        }
        assert_eq!(lock(&told).len(), 1, "the ready note went out once: {:?}", lock(&told));
        // Closed (`tower space close`): out of the missions, in today's closed ones.
        spaces::update_in(&ui, |s| {
            let x = s.missions.get_mut("Shop").unwrap();
            (x.state, x.closed_ms, x.archived_ms) = (State::Closed, Some(now + 400_000), Some(now + 400_000));
        });
        m.decisions.sync_prs(&[pr(90, "t1", "Shop")]);
        let v = m.settle(Some(vec![]), &ui, now + 420_000, 24);
        assert_eq!((v["spaces"].as_array().map(Vec::len), v["closed_today"].clone()), (Some(0), serde_json::json!(["Shop"])));
        assert!(shared.get().decisions.is_empty(), "a closed space keeps nothing in front of the user, its merge neither");
        let _ = std::fs::remove_dir_all(ui.parent().unwrap());
    }
}
