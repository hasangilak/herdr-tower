//! The agenda ledger in the daemon (see `crate::agenda`): held in memory,
//! written to `agendas.json` after every change, and moved by a reconciler
//! that looks every 20 seconds (and at once when a hook fires or a task
//! registers) at what the send queue, Herdr, the agents' hooks and the
//! question cards say about each open task.
//!
//! What it has to say goes to the brain through the radar's outbox, like a
//! watch's report: it waits for a brain that's away (said out loud once
//! meanwhile), and a space out of focus marks it, as work the user asked for.
//!
//! A task that failed: at a quiet level (`tell`) the tower sends it once
//! more by itself (unless `[agenda] retry_failed = false` in config.toml);
//! one that failed again after a retry is the user's to decide
//! (`decisions`, kind `failed`).
//!
//! Whether a task the tower handed out is finished is read in its session's
//! last message (`crate::reading`), by a thread of its own that nobody waits
//! for (unless `[agenda] read_claims = false`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use serde_json::json;

use crate::agenda::{self, Action, Facts, FailedTask, Heard, HookFact, Ledger, Live, Probe, Reg, TaskEv};
use crate::hc;
use crate::protocol::Response;
use crate::reading::{self, Says, ToRead};

/// What the reconciler reads and acts through (set once at the daemon's start).
#[derive(Clone)]
pub struct Ctx {
    pub sendq: super::sendq::SendQueue,
    pub watches: super::watch::Watches,
    pub asks: super::asks::Asks,
    pub shared: super::state::Shared,
    pub decisions: super::decisions::Decisions,
}

/// What a session's message says of its task (`reading::read`; tests give their own).
type Reader = Arc<dyn Fn(&ToRead) -> anyhow::Result<(Says, String)> + Send + Sync>;

#[derive(Clone)]
pub struct Agendas {
    ledger: Arc<Mutex<Ledger>>,
    path: PathBuf,
    wake: Arc<(Mutex<bool>, Condvar)>,
    ctx: Arc<OnceLock<Ctx>>,
    reader: Reader,
    /// The reader is at it: one message at a time.
    reading: Arc<AtomicBool>,
}

static RUNNING: OnceLock<Agendas> = OnceLock::new();

/// What is still open, for the brain's `[radar]` line (None: nothing, or no daemon here).
pub fn radar_note() -> Option<String> {
    RUNNING.get()?.lock().radar_note()
}

/// The user answered `session`'s question on a card with words of their own
/// (`questions::users_words`), and the tower typed them in: like what they
/// type in its terminal, their request there (an agenda of origin
/// `terminal`, and in the record), unless it only answers ("yes", "2").
/// `at_ms`: as they went in, before the turn they begin.
pub fn answered_on_card(session: &str, words: &str, at_ms: u64) {
    let Some(words) = crate::introduce::users_task(words) else { return };
    let session = session.to_string();
    std::thread::spawn(move || {
        let Some(agendas) = RUNNING.get() else { return };
        let t = crate::hc::get(&session);
        let (name, space) = t.as_ref().map(|t| (crate::hc::spoken_name(t), crate::spaces::space_of(t))).unwrap_or_default();
        let r = agendas.typed(agenda::Typed {
            session: session.clone(),
            name: name.clone(),
            created_ms: t.as_ref().and_then(crate::hc::created_ms),
            space: space.clone(),
            words: words.clone(),
            at_ms,
        });
        crate::history::append(crate::history::Entry {
            kind: "request".into(),
            text: words,
            source: Some(format!("answer:{session}")),
            session: Some(session),
            name: Some(name).filter(|n| !n.is_empty()),
            space,
            agenda: Some(r.agenda),
            record: true,
            ..Default::default()
        });
    });
}

/// The tower that gave `session` its work saw to what it asked at the end of
/// its turn, and nothing of it is left open: its task waits for nobody any more.
pub fn seen_to(session: &str) {
    let Some(agendas) = RUNNING.get() else { return };
    let said = super::sessions::registry().get(session).map(|s| s.said).unwrap_or_default();
    let mut l = agendas.lock();
    if l.seen_to(session, &said, now_ms()) {
        agendas.save(&l);
    }
}

/// What the user has `session` on: the instruction of its unfinished task,
/// unless that is a message from another session (`Task::is_message`).
pub fn users_task_of(session: &str) -> Option<String> {
    let l = RUNNING.get()?.lock();
    l.unfinished_users_on(session).map(|t| t.instruction.clone())
}

/// What the user last asked `session` for, done or not: the newest task on
/// it that is no message from another session and passes `is_request`.
pub fn users_last_task_of(session: &str, is_request: impl Fn(&str) -> bool) -> Option<String> {
    let l = RUNNING.get()?.lock();
    l.latest_users_on(session, is_request).map(|t| t.instruction.clone())
}

/// What was asked of `session` lately: the instruction of the task it is
/// on, or was until a minute ago (None: nothing, or no daemon here).
pub fn working_on(session: &str) -> Option<String> {
    let l = RUNNING.get()?.lock();
    l.at_work_on(session, now_ms(), 60_000).map(|t| t.instruction.clone())
}

fn now_ms() -> u64 {
    crate::history::now_ms()
}

impl Agendas {
    pub fn open() -> Agendas {
        Self::or_aside(agenda::path())
    }

    /// `at`, with a file that can't be read put aside whole, and another one in its place at once: told once then.
    fn or_aside(path: PathBuf) -> Agendas {
        let lost = crate::kept::or_aside::<Ledger>(&path, "the tasks it follows for you");
        let a = Self::at(path);
        if lost {
            a.save(&a.lock());
        }
        a
    }

    pub fn at(path: PathBuf) -> Agendas {
        Agendas {
            ledger: Arc::new(Mutex::new(Ledger::load_from(&path))),
            path,
            wake: Arc::new((Mutex::new(false), Condvar::new())),
            ctx: Arc::new(OnceLock::new()),
            // (Tests never ask the model: `covered::ask_in`.)
            reader: Arc::new(reading::read),
            reading: Arc::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, l: &Ledger) {
        if let Err(e) = l.save_to(&self.path) {
            eprintln!("[agenda] {e:#}");
        }
    }

    /// The ledger as it stands (for the missions: each space's requests).
    pub fn ledger(&self) -> Ledger {
        self.lock().clone()
    }

    /// The reconciler, from now on.
    pub fn start(&self, ctx: Ctx) {
        let _ = self.ctx.set(ctx);
        let _ = RUNNING.set(self.clone());
        let me = self.clone();
        thread::Builder::new()
            .name("agendas".into())
            .spawn(move || {
                // The radar's and the queue's own look at what the last run left comes first.
                thread::sleep(Duration::from_secs(6));
                {
                    let l = me.lock();
                    let open = l.open_agendas();
                    if !open.is_empty() {
                        let tasks: usize = open.iter().map(|a| a.unfinished().len()).sum();
                        eprintln!("[agenda] {} open agenda(s), {tasks} unfinished task(s), from before", open.len());
                    }
                }
                let mut round: u64 = 0;
                loop {
                    me.tick(round);
                    round += 1;
                    let (m, cv) = &*me.wake;
                    let woken = m.lock().unwrap_or_else(|e| e.into_inner());
                    let mut woken =
                        cv.wait_timeout_while(woken, Duration::from_secs(20), |w| !*w).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0);
                    *woken = false;
                }
            })
            .ok();
    }

    /// Something happened (a hook, a registration): look now.
    pub fn kick(&self) {
        let (m, cv) = &*self.wake;
        *m.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }

    /// The user's latest request, as the daemon heard it.
    fn heard(&self) -> Heard {
        match self.ctx.get() {
            Some(c) => c.shared.with(|s| Heard { text: s.heard.clone(), at_ms: s.heard_ms, space: s.heard_space.clone() }),
            None => Heard::default(),
        }
    }

    /// A task for what the send queue took on (`tower queue`, `dispatch`, `start`).
    pub fn register(&self, mut reg: Reg) -> Option<agenda::Registered> {
        if reg.queue_id == 0 || reg.text.trim().is_empty() {
            return None;
        }
        // The real tower and a test one never follow each other's sessions.
        let session = (!reg.session.is_empty()).then(|| hc::get(&reg.session)).flatten();
        if session.as_ref().is_some_and(super::watch::left_alone) {
            return None;
        }
        // What goes to a brain (the main one, a space's own) is no task of anyone's.
        if reg.session == crate::brain::name() || super::brains::is_brain_address(&reg.session) {
            return None;
        }
        // Its session's space, as Herdr says: where the task is, and what it may join.
        if reg.session_space.is_none() {
            reg.session_space = session.as_ref().and_then(crate::spaces::space_of);
        }
        let heard = self.heard();
        let (r, request) = {
            let mut l = self.lock();
            let r = l.register(&reg, &heard, now_ms())?;
            self.save(&l);
            // A request of the user's handed out into a space: it may add to what that space is for.
            let request = l.request_in_space(&r, session.as_ref().and_then(crate::spaces::space_of).as_deref());
            (r, request)
        };
        if let Some((space, words, at_ms)) = request {
            super::goals::heard(&space, &words, at_ms, "a dispatch into it");
        }
        eprintln!("[agenda] #{} is {} in {} ({})", reg.queue_id, r.task, r.agenda, r.how);
        self.kick();
        Some(r)
    }

    /// The user typed a request in a session's own terminal: an agenda of
    /// its own (origin `terminal`), or more of the one typed there before.
    /// Kept, never told to a brain.
    pub fn typed(&self, t: agenda::Typed) -> agenda::Registered {
        let r = {
            let mut l = self.lock();
            let r = l.typed(&t, now_ms());
            self.save(&l);
            r
        };
        eprintln!("[agenda] {}: typed in its terminal: {} in {} ({})", t.session, r.task, r.agenda, r.how);
        self.kick();
        r
    }

    /// One round: facts for every open task, moves, re-prompts, news.
    fn tick(&self, round: u64) {
        let Some(ctx) = self.ctx.get() else { return };
        let now = now_ms();
        let (probes, wants_jobs) = {
            let l = self.lock();
            (l.probes(now), l.wants_jobs(now, 15 * 60_000))
        };
        // The history only now and then (it can be large), while a new task has no job yet.
        let jobs: Vec<(String, String, u64)> = if wants_jobs && round.is_multiple_of(3) {
            crate::history::jobs(&crate::history::load()).into_iter().filter(|j| now.saturating_sub(j.started) < 3_600_000).map(|j| (j.session, j.id, j.started)).collect()
        } else {
            vec![]
        };
        let mut facts = if probes.is_empty() { BTreeMap::new() } else { gather(ctx, &probes) };
        let quiet = crate::tell::level().quiet();
        // `[agenda]`, read each round: switching it needs no restart.
        let cfg = crate::config::Config::live().agenda;
        let retry = retries(quiet, &cfg);
        facts.values_mut().for_each(|f| f.reads = cfg.read_claims);
        // Who may hear a last word now: asked of Herdr here, not with the ledger locked. (One that
        // comes up only in this round waits for the next.)
        let owed = self.lock().last_words(now);
        let free: BTreeSet<Option<String>> = owed.into_iter().filter(|s| !super::brains::talking(s.as_deref(), now)).collect();
        let (actions, failures, notes) = {
            let mut l = self.lock();
            let before = l.clone();
            let actions = l.step(&facts, now);
            l.attach_jobs(&jobs);
            // Before the news: a failure the tower handles itself isn't told as one.
            let failures = l.failures(retry, now);
            let notes = l.news_while(now, &|space| !free.contains(&space.map(String::from)));
            let pruned = l.prune(now);
            if pruned > 0 {
                eprintln!("[agenda] {pruned} settled agenda(s) older than a month dropped");
            }
            if *l != before {
                self.save(&l);
            }
            (actions, failures, notes)
        };
        for a in actions {
            self.reprompt(ctx, a);
        }
        for f in failures {
            self.failed(ctx, f, quiet);
        }
        for n in notes {
            eprintln!("[agenda] telling the brain: {}", agenda::clip(&n.msg, 200));
            ctx.watches.tell_agenda(n);
        }
        // A failure's decision is over once its task is sent again, verified or dropped.
        let still = self.lock().failed_twice();
        ctx.decisions.sync_failed(&still);
        if cfg.read_claims {
            self.read_soon();
        }
    }

    /// The messages that wait to be read, on a thread of their own (one at
    /// most): the reconciler goes on meanwhile.
    fn read_soon(&self) {
        if !self.lock().has_to_read(now_ms()) || self.reading.swap(true, Ordering::SeqCst) {
            return;
        }
        /// Free again however the thread ends.
        struct Free(Arc<AtomicBool>);
        impl Drop for Free {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let (me, free) = (self.clone(), Free(self.reading.clone()));
        let _ = thread::Builder::new().name("agenda-reader".into()).spawn(move || {
            let _free = free;
            me.read_due(&|| crate::config::Config::live().agenda.read_claims);
        });
    }

    /// Reads each message that waits for it, one after another, while `on`.
    /// The ledger is free while the model reads.
    fn read_due(&self, on: &dyn Fn() -> bool) {
        while on() {
            let Some(r) = self.lock().next_to_read(now_ms()) else { return };
            let got = (self.reader)(&r);
            match &got {
                Ok((says, why)) => eprintln!("[agenda] {}: read in its last message: {says:?} ({why})", r.task),
                Err(e) => eprintln!("[agenda] {}: its last message couldn't be read: {e:#}", r.task),
            }
            let state = {
                let mut l = self.lock();
                let state = l.was_read(&r, got, now_ms());
                self.save(&l);
                state
            };
            if state == Some(agenda::TaskState::Verified) {
                self.kick();
            }
        }
    }

    /// A task failed. The first time, the tower sends it once more by itself
    /// (a quiet level only); again after a retry, it is the user's to decide.
    fn failed(&self, ctx: &Ctx, f: FailedTask, quiet: bool) {
        let now = now_ms();
        match f {
            FailedTask::Retry { task, session, text, why } => {
                // Settled meanwhile (the brain said it's done, or dropped it): nothing to send.
                if self.lock().task(&task).is_none_or(|t| t.state != agenda::TaskState::Failed) {
                    return;
                }
                // Its address has another terminal now: the tower sends nothing of this task in there by itself.
                let given = self.lock().task(&task).and_then(|t| t.created_ms);
                let there = match look(&session) {
                    Live::Here { created_ms, .. } => created_ms,
                    _ => None,
                };
                if let Some(stranger) = agenda::another_terminal(&session, given, there) {
                    eprintln!("[agenda] {task} failed, and isn't sent again: {stranger}");
                    let mut l = self.lock();
                    l.retry_unsent(&task, &stranger);
                    self.save(&l);
                    return;
                }
                // Other words than the first time: the queue takes the same instruction again for a retry of its own.
                let again = format!("That didn't work ({}). Try it once more: {text}", agenda::clip(why.trim_end_matches('.'), 200));
                match ctx.sendq.add(&session, &again, &[]) {
                    Ok((added, address, name)) => {
                        let id = match added {
                            super::sendq::Added::Sent { id } | super::sendq::Added::Queued { id, .. } => id,
                        };
                        let note = {
                            let mut l = self.lock();
                            l.requeue(&task, id, &again, now);
                            self.save(&l);
                            let t = l.task(&task).cloned().unwrap_or_default();
                            agenda::Note {
                                session: address.clone(),
                                name: name.clone(),
                                space: t.space.clone(),
                                msg: format!(
                                    "[agenda] {task} \"{}\" on {address} ({name}) failed ({}), so the tower sent it once more by itself (#{id}). Nothing to do: if it fails again, the tower puts it to the user as a decision.",
                                    t.title,
                                    agenda::clip(&why, 200)
                                ),
                                speech: String::new(),
                            }
                        };
                        eprintln!("[agenda] {task} failed: sent once more to {address} as #{id}");
                        ctx.watches.tell_agenda(note);
                    }
                    Err(e) => {
                        eprintln!("[agenda] {task} failed, and couldn't be sent again: {e:#}");
                        let mut l = self.lock();
                        l.retry_unsent(&task, &format!("{e:#}"));
                        self.save(&l);
                        drop(l);
                        self.kick();
                    }
                }
            }
            FailedTask::Decide { task, title, session, name, space, why } => {
                // A session that has ended is still what it is about, but nobody waits there.
                let live = !session.is_empty() && hc::get(&session).is_some_and(|t| t["state"] == "live");
                let who = live.then(|| crate::decisions::Who::new(&session, &name));
                let (raised, d, told) =
                    ctx.decisions.failed(crate::decisions::Failure { task: task.clone(), title: title.clone(), space: space.clone(), who, why: why.clone() });
                {
                    let mut l = self.lock();
                    l.decided(&task, quiet, now);
                    self.save(&l);
                }
                eprintln!("[agenda] {task} failed again after a retry: the user's to decide ({})", raised.id);
                if told {
                    let line = crate::decisions::said(&name, &format!("{}. Try it again, or drop it?", d.title), None);
                    ctx.watches.raise(&session, &line);
                }
                if quiet {
                    ctx.watches.tell_agenda(agenda::Note {
                        session: session.clone(),
                        name: name.clone(),
                        space,
                        msg: format!(
                            "[agenda] {task} \"{title}\" on {session} ({name}) failed again after a retry: {}. The tower has put it to the user as a decision ({}): try it again, or drop it. Don't raise it again, and don't requeue it yourself.",
                            agenda::clip(&why, 300),
                            raised.id
                        ),
                        speech: String::new(),
                    });
                }
            }
        }
    }

    /// The session never took its instruction: it goes in once more, through the queue.
    fn reprompt(&self, ctx: &Ctx, a: Action) {
        let Action::Reprompt { task, session, text } = a;
        let now = now_ms();
        match ctx.sendq.add(&session, &text, &[]) {
            Ok((added, address, name)) => {
                let id = match added {
                    super::sendq::Added::Sent { id } | super::sendq::Added::Queued { id, .. } => id,
                };
                let note = {
                    let mut l = self.lock();
                    l.reprompted(&task, id, now);
                    self.save(&l);
                    let t = l.task(&task).cloned().unwrap_or_default();
                    agenda::Note {
                        session: address.clone(),
                        name: name.clone(),
                        space: t.space.clone(),
                        msg: format!(
                            "[agenda] {task} \"{}\": {address} ({name}) hadn't taken its instruction {} min after it went in, so the tower sent it again (#{id}). Nothing to tell the user unless it stalls.",
                            t.title,
                            agenda::REPROMPT_MS / 60_000
                        ),
                        speech: String::new(),
                    }
                };
                eprintln!("[agenda] {task}: sent again to {address} as #{id}");
                ctx.watches.tell_agenda(note);
            }
            Err(e) => {
                let mut l = self.lock();
                let _ = l.apply(&task, TaskEv::Stall { why: format!("it never took the instruction, and sending it again failed: {e:#}") }, now);
                // Told once by the next round's news, so it isn't sent again.
                if let Some(t) = l.agendas.iter_mut().flat_map(|a| a.tasks.iter_mut()).find(|t| t.id == task) {
                    t.reprompts += 1;
                }
                self.save(&l);
            }
        }
    }

    /// `tower agenda …` (and `tower job done|failed`, as `judge`). An answer of the user's that waits for a task
    /// this drops isn't sent, and they hear that.
    pub fn request(&self, c: &agenda::Cmd) -> Response {
        self.done(c, false)
    }

    /// `request`, for what the user does themselves on a card, and for Undo: what goes with a task they drop
    /// is no news to them.
    pub fn by_the_user(&self, c: &agenda::Cmd) -> Response {
        self.done(c, true)
    }

    fn done(&self, c: &agenda::Cmd, by_the_user: bool) -> Response {
        let ok = |v: serde_json::Value| Response { ok: true, error: None, state: Some(v) };
        let now = now_ms();
        if c.action == "requeue" {
            return match self.requeue(c, now) {
                Ok(v) => ok(v),
                Err(e) => Response::err(format!("{e:#}")),
            };
        }
        let heard = self.heard();
        let acted = {
            let mut l = self.lock();
            match agenda::act(&mut l, c, &heard, now) {
                Ok(a) => {
                    if a.changed {
                        self.save(&l);
                    }
                    a
                }
                Err(e) => return Response::err(format!("{e:#}")),
            }
        };
        // Dropped work leaves the queue too, so it doesn't go in after all.
        let mut value = acted.value;
        if let Some(ctx) = self.ctx.get() {
            let (mut left, mut theirs) = (vec![], vec![]);
            for id in &acted.cancel {
                match ctx.sendq.cancel(*id) {
                    Err(e) => left.push(format!("#{id}: {e:#}")),
                    Ok(super::sendq::Item { card: Some(card), text, .. }) if !by_the_user => {
                        ctx.decisions.dropped(&card, &text);
                        theirs.push(format!("#{id} was the user's answer to card {card}. It isn't sent, and they were told"));
                    }
                    Ok(_) => {}
                }
            }
            if !theirs.is_empty() {
                value["the_users_answer"] = json!(theirs);
            }
            if !left.is_empty() {
                value["not_cancelled"] = json!(left);
            }
        }
        if acted.changed {
            self.kick();
        }
        ok(value)
    }

    /// `tower agenda requeue <task> [<session>]`: its instruction (or its latest follow-up) again.
    fn requeue(&self, c: &agenda::Cmd, now: u64) -> anyhow::Result<serde_json::Value> {
        let Some(ctx) = self.ctx.get() else { anyhow::bail!("the reconciler isn't running yet") };
        let (task, session, text) = {
            let l = self.lock();
            let agenda::Target::Task(id) = l.resolve(&c.target)? else {
                anyhow::bail!("requeue takes a task (a3.2), not an agenda: `tower agenda show {}` lists its tasks", c.target)
            };
            let t = l.task(&id).cloned().unwrap_or_default();
            let session = if c.session.trim().is_empty() { t.session.clone() } else { c.session.trim().to_string() };
            if session.is_empty() {
                anyhow::bail!("{id} never had a session: give one (`tower agenda requeue {id} <session>`)");
            }
            let text = if c.text.trim().is_empty() { t.followups.last().cloned().unwrap_or(t.instruction.clone()) } else { c.text.trim().to_string() };
            // No session named: the one it had, and only while that address is still that terminal.
            if c.session.trim().is_empty() {
                let there = match look(&session) {
                    Live::Here { created_ms, .. } => created_ms,
                    _ => None,
                };
                if let Some(stranger) = agenda::another_terminal(&session, t.created_ms, there) {
                    anyhow::bail!("{id} isn't sent again: {stranger}. Name the session it should go to (`tower agenda requeue {id} <session>`), or drop it");
                }
            }
            (id, session, text)
        };
        let (added, address, name) = ctx.sendq.add_for_card(&session, &text, &c.card, c.asked_ms)?;
        let (id, sent) = match added {
            super::sendq::Added::Sent { id } => (id, true),
            super::sendq::Added::Queued { id, .. } => (id, false),
        };
        {
            let mut l = self.lock();
            l.requeue(&task, id, if c.text.trim().is_empty() { "" } else { &text }, now);
            self.save(&l);
        }
        self.kick();
        Ok(json!({ "task": task, "queue_id": id, "session": address, "name": name, "sent": sent }))
    }
}

/// Whether a task that just failed is sent to its session once more by the
/// tower itself: at a quiet level (`tell`), unless `[agenda] retry_failed`
/// is off. Then nothing is sent again unasked: the brain hears of the
/// failure in the ledger's note and raises it, or requeues it itself.
fn retries(quiet: bool, cfg: &crate::config::Agenda) -> bool {
    quiet && cfg.retry_failed
}

/// What Herdr says about a session now.
fn look(session: &str) -> Live {
    match hc::lookup(session) {
        hc::Lookup::Found(t) if t["state"] == "live" => Live::Here {
            status: hc::status(&t),
            created_ms: hc::created_ms(&t),
            turn: hc::turn(&t),
            name: hc::spoken_name(&t),
            space: crate::spaces::space_of(&t),
        },
        hc::Lookup::Found(_) => Live::Exited,
        hc::Lookup::Gone => Live::Gone,
        hc::Lookup::Unreachable(_) => Live::Unreachable,
    }
}

/// Nothing to judge while its session moves to another account, waits for
/// one or is restarted on an update, or while a job it started runs (its
/// turn's end isn't the work's; the tower is told when the job ends or goes quiet).
fn left_unjudged(session: &str) -> bool {
    session.is_empty() || super::failover::holds(session) || super::restart::holds(session) || super::running::holds(session)
}

/// The facts for each probed task: one look per session, outside the ledger's lock.
fn gather(ctx: &Ctx, probes: &[Probe]) -> BTreeMap<String, Facts> {
    let mut lives: BTreeMap<String, Live> = BTreeMap::new();
    let questions = ctx.asks.list();
    let mut out = BTreeMap::new();
    for p in probes {
        let queue = p.queue_id.map(|id| ctx.sendq.fact(id)).unwrap_or_default();
        let session = match &queue {
            agenda::QueueFact::Delivered { session, .. } => session.clone(),
            agenda::QueueFact::Waiting { session, .. } if !session.is_empty() => session.clone(),
            _ => p.session.clone(),
        };
        if left_unjudged(&session) {
            out.insert(p.task.clone(), Facts { queue, ..Default::default() });
            continue;
        }
        let live = lives.entry(session.clone()).or_insert_with(|| look(&session)).clone();
        let hook = super::sessions::registry().get(&session).map(|s| HookFact {
            state: s.state,
            event: s.event,
            event_ms: s.event_ms,
            prompt_ms: s.prompt_ms,
            said: s.said,
            said_ms: s.said_ms,
            notice: s.notice,
            started_ms: s.started_ms,
        });
        let question = questions.iter().find(|q| q.session == session).map(|q| {
            if !q.title.trim().is_empty() { q.title.clone() } else { q.tabs.first().map(|t| t.question.clone()).unwrap_or_default() }
        });
        let working = matches!(&live, Live::Here { status: hc::SessionStatus::Working, .. });
        let screen = (p.look && working)
            .then(|| hc::screen(&session).ok().filter(|o| o.code == 0).map(|o| agenda::screen_hash(&o.stdout)))
            .flatten();
        out.insert(p.task.clone(), Facts { queue, live: Some(live), hook, question, screen, ..Default::default() });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::retries;
    use crate::agenda::{FailedTask, Ledger, Reg, Tag, TaskEv};

    #[test]
    fn an_agenda_that_cant_be_read_is_kept_whole_and_told_once() {
        let dir = std::env::temp_dir().join(format!("herder-tower-agenda-aside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        crate::kept::tests::put_aside_once::<super::Ledger>(&dir.join("agendas.json"), |p| drop(super::Agendas::or_aside(p)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        crate::kept::tests::stays_until_put_aside::<super::Ledger>(&dir.join("agendas.json"), |p| Ledger::default().save_to(p));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A task is dropped, or closed with its request, and the user's "try again, but …" still waits for its
    /// session: it isn't sent, and they hear so once, in their words. Not when they dropped it themselves, on a
    /// card or by undoing what was opened for them.
    #[test]
    fn the_users_words_that_go_with_a_dropped_task_are_said() {
        use crate::daemon::{asks, decisions, sendq, state, watch};
        use std::sync::{Arc, Mutex};
        let dir = std::env::temp_dir().join(format!("herder-tower-agenda-dropped-{}", std::process::id()));
        for (n, (action, by_user, text, told)) in [
            ("abandon", false, "The user says: leave the small boats out", Some("What you wrote on \"\"Count the oars\" failed after a retry: it stopped\" didn't go in: its task was dropped before it was sent.\n\nYou wrote: \"leave the small boats out\"")),
            ("close", false, "The user says: leave the small boats out", Some("What you wrote on")),
            ("abandon", false, crate::decisions::ONCE_MORE, Some("Your answer to \"\"Count the oars\" failed after a retry: it stopped\" didn't go in: its task was dropped before it was sent.\n\nYour answer: \"Try again\"")),
            ("abandon", true, "The user says: leave the small boats out", None),
            ("undo", true, "The user says: leave the small boats out", None),
            ("abandon", false, "", None),
        ]
        .into_iter()
        .enumerate()
        {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let a = super::Agendas::at(dir.join("agendas.json"));
            let (asks, _, _) = asks::tests::deciding(|| crate::tell::Level::Decisions);
            let shared = state::Shared::new(state::State::new("ptt", "test", "test"));
            let d = decisions::Decisions::at(shared.clone(), dir.join("decisions.json"));
            let user = Arc::new(Mutex::new(vec![]));
            let u = user.clone();
            d.on_back(move |_, line| u.lock().unwrap().push(line.to_string()));
            let q = sendq::SendQueue::at(dir.join("queue.json"));
            assert!(a.ctx.set(super::Ctx { sendq: q.clone(), watches: watch::Watches::for_test(), asks, shared, decisions: d.clone() }).is_ok());
            let card = d.failed(crate::decisions::Failure { task: "a1.1".into(), title: "Count the oars".into(), space: None, who: None, why: "it stopped".into() }).1.id;
            let now = super::now_ms();
            // (An instruction of the tower's own is nobody's answer.)
            let id = if text.is_empty() { q.waits_for("t5", "Count the oars.", "") } else { q.waits_for("t5", text, &card) };
            let (request, task) = {
                let mut l = a.lock();
                let request = l.open("get the harbour ready", "", "user", 0, &[], now);
                let reg = Reg { queue_id: id, session: "t5".into(), name: "oars".into(), text: "Count the oars".into(), tag: Tag { agenda: Some(request.clone()), ..Default::default() }, session_space: None };
                (request, l.register(&reg, &Default::default(), now).unwrap().task)
            };
            if action == "undo" {
                use crate::daemon::{acts, missions};
                let (watches, missions) = (watch::Watches::for_test(), missions::Missions::new(a.ctx.get().unwrap().shared.clone(), d.clone(), a.clone(), |_| {}));
                let hands = acts::Real { sendq: &q, agendas: &a, watches: &watches, decisions: &d, missions: &missions };
                crate::acts::Hands::forget(&hands, &crate::acts::Opened { address: "t5".into(), task: Some(task.clone()), ..Default::default() });
                assert_eq!((user.lock().unwrap().len(), q.items().len(), a.lock().task(&task).unwrap().state), (0, 0, crate::agenda::TaskState::Abandoned), "{n}");
                continue;
            }
            let c = crate::agenda::Cmd { action: action.into(), target: if action == "close" { request } else { task }, force: true, text: "not needed".into(), ..Default::default() };
            let r = if by_user { a.by_the_user(&c) } else { a.request(&c) };
            assert!(r.ok && q.items().is_empty(), "{n}: {:?}", r.error);
            let user = user.lock().unwrap().clone();
            assert_eq!(user.len(), usize::from(told.is_some()), "{n}: {user:?}");
            assert!(user.iter().all(|line| line.starts_with(told.unwrap())), "{n}: {user:?}");
            assert_eq!(d.written().len(), user.len(), "{n}: and the record has a line");
            assert_eq!(r.state.unwrap()["the_users_answer"].to_string().contains(&format!("answer to card {card}")), told.is_some(), "{n}: whoever dropped it reads that");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reading holds nothing up: the ledger is free while the model reads,
    /// one message is read at a time, and turned off nothing is.
    #[test]
    fn a_session_that_is_restarted_is_not_judged() {
        super::super::restart::hold_in_test("ag1", true);
        assert!(super::left_unjudged("ag1") && !super::left_unjudged("ag2"));
        super::super::restart::hold_in_test("ag1", false);
        assert!(!super::left_unjudged("ag1"));
    }

    #[test]
    fn messages_are_read_one_by_one_with_the_ledger_free() {
        use crate::agenda::{Facts, HookFact, Live, QueueFact, TaskState};
        use crate::hc::SessionStatus;
        use crate::reading::{Says, ToRead};
        use std::sync::{Arc, Mutex};

        assert!(crate::config::Config::default().agenda.read_claims, "on unless the user says otherwise");
        let off: crate::config::Config = toml::from_str("[agenda]\nread_claims = false\n").unwrap();
        assert!(!off.agenda.read_claims && off.agenda.retry_failed);

        let dir = std::env::temp_dir().join(format!("herder-tower-agenda-reader-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut a = super::Agendas::at(dir.join("agendas.json"));
        let now = super::now_ms();
        let tasks: Vec<String> = {
            let mut l = a.lock();
            let agenda = l.open("get the harbour ready", "", "user", 0, &[], now);
            (1..=3u64)
                .map(|i| {
                    let reg = Reg { queue_id: i, session: format!("t{i}"), name: format!("s{i}"), text: format!("Paint shed {i}"), tag: Tag { agenda: Some(agenda.clone()), ..Default::default() }, session_space: None };
                    let task = l.register(&reg, &Default::default(), now).unwrap().task;
                    let queue = QueueFact::Delivered { session: format!("t{i}"), at_ms: now, turn_before: Some(1), taken: true, finished: false, next_ms: None };
                    let live = Live::Here { status: SessionStatus::Idle, created_ms: Some(1), turn: Some(2), name: format!("s{i}"), space: None };
                    let hook = HookFact { state: SessionStatus::Done, event: "stop".into(), event_ms: now + 9, prompt_ms: now + 1, said: format!("Shed {i} is painted."), said_ms: now + 9, ..Default::default() };
                    l.step(&[(task.clone(), Facts { queue, live: Some(live), hook: Some(hook), reads: true, ..Default::default() })].into(), now + 10);
                    task
                })
                .collect()
        };
        let read: Arc<Mutex<Vec<String>>> = Arc::default();
        let (seen, ledger) = (read.clone(), a.ledger.clone());
        a.reader = Arc::new(move |r: &ToRead| {
            assert!(ledger.try_lock().is_ok(), "the ledger waits for the model");
            seen.lock().unwrap().push(r.said.clone());
            match r.said.as_str() {
                "Shed 1 is painted." => Ok((Says::Finished, "painted".into())),
                "Shed 2 is painted." => anyhow::bail!("no answer"),
                _ => Ok((Says::Part, "the door".into())),
            }
        });
        a.read_due(&|| false);
        assert!(read.lock().unwrap().is_empty(), "switched off: nothing is read");
        a.read_due(&|| true);
        assert_eq!(*read.lock().unwrap(), ["Shed 1 is painted.", "Shed 2 is painted.", "Shed 3 is painted."]);
        a.read_due(&|| true);
        assert_eq!(read.lock().unwrap().len(), 3, "each once, the unanswered one only later");
        // On disk, as after every change.
        let kept = Ledger::load_from(&a.path);
        let states: Vec<TaskState> = tasks.iter().map(|t| kept.task(t).unwrap().state).collect();
        assert_eq!(states, [TaskState::Verified, TaskState::DoneClaimed, TaskState::DoneClaimed]);
        assert_eq!(kept.task(&tasks[2]).unwrap().claim_line(), "a part is still to come: the door");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `[agenda] retry_failed = false`: a failed task is not sent again by
    /// the tower; the brain hears of it from the ledger's note instead.
    #[test]
    fn the_retry_of_a_failed_task_can_be_turned_off() {
        let on = crate::config::Config::default();
        assert!(on.agenda.retry_failed, "on unless the user says otherwise");
        let off: crate::config::Config = toml::from_str("[agenda]\nretry_failed = false\n").unwrap();
        assert!(!off.agenda.retry_failed);
        assert!(retries(true, &on.agenda) && !retries(false, &on.agenda), "never while the tower tells everything");
        assert!(!retries(true, &off.agenda) && !retries(false, &off.agenda));
        // A task that just failed.
        let now = 1_000_000;
        let mut l = Ledger::default();
        let a = l.open("fix the login", "", "user", 0, &[], now);
        let reg = Reg { queue_id: 1, session: "t5".into(), name: "api".into(), text: "fix the login".into(), tag: Tag { agenda: Some(a), ..Default::default() }, session_space: None };
        let task = l.register(&reg, &Default::default(), now).unwrap().task;
        l.apply(&task, TaskEv::Fail { why: "the tests fail".into() }, now).unwrap();
        // On: the tower sends it once more.
        assert!(matches!(l.failures(retries(true, &on.agenda), now + 1_000).as_slice(), [FailedTask::Retry { task: t, .. }] if *t == task));
        // Off: nothing is sent again, and it is no decision either (it wasn't retried)...
        assert!(l.failures(retries(true, &off.agenda), now + 1_000).is_empty());
        // ... so the ledger's note tells the brain, once its grace has passed.
        let notes = l.news(now + crate::agenda::GRACE_TROUBLE_MS);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].msg.starts_with("[agenda] ") && notes[0].msg.contains("failed"), "{}", notes[0].msg);
        // Tried again by hand and failed again: the user's to decide, as always.
        l.requeue(&task, 2, "", now + 60_000);
        l.apply(&task, TaskEv::Fail { why: "still failing".into() }, now + 120_000).unwrap();
        assert!(matches!(l.failures(retries(true, &off.agenda), now + 121_000).as_slice(), [FailedTask::Decide { task: t, .. }] if *t == task));
    }
}
